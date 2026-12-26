import { createHash } from "node:crypto";
import assert from "node:assert/strict";
import { afterEach, test } from "vitest";

import { stageFiles, toWireAttachment } from "../pages/chat/lib/attachments";
import { replaceBrowserGlobal } from "../test-support/browser-mocks";

import {
  apiFetch,
  cancelRun,
  eventStreamRequest,
  executeChatCommand,
  fetchSession,
  fetchTimeline,
  getSessionChannelExtensionId,
  resolveGate,
  sendMessage,
  setSessionChannelExtensionId,
} from "./api";
import { getNotificationSetupStatus } from "./notification-setup-api";

const originalFetch = globalThis.fetch;
const originalSessionStorage = Object.getOwnPropertyDescriptor(
  globalThis,
  "sessionStorage",
);

function setSessionStorage(): void {
  Object.defineProperty(globalThis, "sessionStorage", {
    configurable: true,
    value: { getItem: () => "", removeItem: () => {}, setItem: () => {} },
  });
}

afterEach(() => {
  globalThis.fetch = originalFetch;
  setSessionChannelExtensionId("");
  if (originalSessionStorage) {
    Object.defineProperty(globalThis, "sessionStorage", originalSessionStorage);
  } else {
    Reflect.deleteProperty(globalThis, "sessionStorage");
  }
});

test("fetchSession rejects malformed success payloads before updating session state", async () => {
  setSessionStorage();
  setSessionChannelExtensionId("existing-channel");
  const responses = [true, {}];
  globalThis.fetch = async () =>
    new Response(JSON.stringify(responses.shift()), {
      status: 200,
      headers: { "content-type": "application/json" },
    });

  await assert.rejects(fetchSession(), /invalid session response/);
  assert.equal(getSessionChannelExtensionId(), "existing-channel");
  await assert.rejects(fetchSession(), /invalid session response/);
  assert.equal(getSessionChannelExtensionId(), "existing-channel");
});

test("thread and run routes reject missing path identifiers before URL construction", async () => {
  let fetchCalled = false;
  globalThis.fetch = async () => {
    fetchCalled = true;
    throw new Error("fetch should not be called");
  };

  assert.throws(() => eventStreamRequest(), /threadId is required/);
  await assert.rejects(fetchTimeline(), /threadId is required/);
  await assert.rejects(
    executeChatCommand({ text: "/help" }),
    /threadId is required/,
  );
  await assert.rejects(cancelRun(), /threadId is required/);
  await assert.rejects(
    resolveGate({ threadId: "thread-1", runId: "run-1" }),
    /gateRef is required/,
  );
  assert.equal(fetchCalled, false);
});

test("apiFetch accepts a JSON record with an own constructor field", async () => {
  setSessionStorage();
  globalThis.fetch = async () =>
    new Response(JSON.stringify({ constructor: "value", result: "ok" }), {
      status: 200,
      headers: { "content-type": "application/json" },
    });

  assert.deepEqual(await apiFetch("/api/webchat/v2/session"), {
    constructor: "value",
    result: "ok",
  });
});

test("notification setup rejects malformed successful responses", async () => {
  setSessionStorage();
  globalThis.fetch = async () =>
    new Response(
      JSON.stringify({
        extension_id: "web-app",
        requires_setup: false,
        enabled: "yes",
      }),
      { status: 200, headers: { "content-type": "application/json" } },
    );

  await assert.rejects(
    getNotificationSetupStatus({ extensionId: "web-app" }),
    /invalid notification setup response/,
  );
});

test("a browser file is streamed only to the submitted thread before its message", async () => {
  setSessionStorage();
  setSessionChannelExtensionId("web-app");
  const chunk = 4 * 1024 * 1024;
  const file = new File([new Uint8Array(chunk), "tail"], "archive.bin");
  const { staged, errors } = await stageFiles([file], {
    limits: { accept: [".png"], chunkBytes: chunk, maxCount: 2, maxFileBytes: 10, maxTotalBytes: 10 },
    existing: [],
    t: (key) => key,
  });
  assert.deepEqual(errors, []);
  assert.equal(staged[0].dataBase64, undefined);
  const requests: string[] = [];
  let id = "";
  let broken = true;
  globalThis.fetch = async (url, init) => {
    const path = String(url);
    requests.push(path);
    const answer = (value: unknown) => new Response(JSON.stringify(value), {
      headers: { "Content-Type": "application/json" },
    });
    if (path.endsWith("/messages")) {
      assert.equal(path, "/api/webchat/v2/channels/web-app/messages");
      const body = JSON.parse(String(init.body));
      assert.equal(body.thread_id, "a/b");
      assert.deepEqual(body.attachments, [{
        filename: "archive.bin", mime_type: "application/octet-stream",
        path: `zlo-upload:${id}:${file.size}`, data_base64: "",
      }]);
      return answer({ outcome: "submitted" });
    }
    id ||= path.split("/").at(-3);
    const offset = Number(path.split("/").at(-2));
    assert.equal(path, `/api/webchat/v2/threads/a%2Fb/uploads/${id}/${offset}/${file.size}`);
    const bytes = new Uint8Array(init.body as ArrayBuffer);
    assert.equal(bytes.length, offset ? 4 : chunk);
    assert.equal(new Headers(init.headers).get("x-zlo-sha256"), createHash("sha256").update(bytes).digest("hex"));
    return answer({ next: broken ? 1 : offset + bytes.length });
  };
  const send = () => sendMessage({ threadId: "a/b", content: "inspect", attachments: staged.map(toWireAttachment) });
  await assert.rejects(send(), /offset/);
  assert.equal(requests.length, 1);
  broken = false;
  // A browser on an HTTP tailnet address can lack SubtleCrypto.
  const restore = replaceBrowserGlobal("crypto", {});
  try {
    await send();
  } finally {
    restore();
  }
  assert.equal(requests.length, 4);
  assert.equal(requests[0], requests[1]);
});
