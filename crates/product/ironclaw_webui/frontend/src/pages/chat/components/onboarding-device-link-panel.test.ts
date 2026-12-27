import assert from "node:assert/strict";
import { test } from "vitest";
import vm from "node:vm";

import type { VmComponentProps } from "../../../lib/vm-component-harness";
import { moduleSourceForVm } from "../../../lib/vm-inline-source";
import { componentProps, findComponent } from "../../../lib/vm-component-harness";

function sourceForTest() {
  return `${moduleSourceForVm(new URL("./onboarding-device-link-panel.tsx", import.meta.url))}\nglobalThis.__testExports = { OnboardingDeviceLinkPanel };`;
}

test("device-link onboarding resolves the declared provider and resumes chat on completion", async () => {
  const notifications = [];
  function DeviceLinkPanel() {}
  const context: vm.Context = {
    DeviceLinkPanel,
    deviceLinkSetupSecret: (secrets) =>
      secrets.find((secret) => secret?.setup?.kind === "device_link") || null,
    globalThis: {},
    html: (strings, ...values) => ({ strings: Array.from(strings), values }),
    notifyChannelConnected: async (payload) => notifications.push(payload),
    useExtensionSetup: () => ({
      secrets: [
        { provider: "telegram-user", setup: { kind: "device_link" } },
      ],
      isLoading: false,
      error: null,
    }),
    useT: () => (key) => key,
  };
  vm.runInNewContext(sourceForTest(), context);
  const rendered = context.globalThis.__testExports.OnboardingDeviceLinkPanel({
    onboarding: { extensionName: "telegram" },
    displayName: "Telegram",
    errorMessage: "Link failed.",
  });

  const panel = findComponent(rendered, DeviceLinkPanel);
  assert.ok(panel);
  const props = componentProps(panel, DeviceLinkPanel);
  assert.equal(props.provider, "telegram-user");
  assert.equal(props.extensionName, "telegram");
  assert.equal(props.displayName, "Telegram");
  await props.onCompleted();
  assert.deepEqual(JSON.parse(JSON.stringify(notifications)), [
    { channel: "telegram", source: "chat-device-link" },
  ]);
});
