import assert from "node:assert/strict";
import { test } from "vitest";
import vm from "node:vm";

import { channelConnectionDisplayName } from "../../../lib/channel-connection-events";
import type {
  DynamicTestOptions,
  VmComponentProps,
} from "../../../test-support/dynamic-test-types";
import { moduleSourceForVm } from "../../../lib/vm-inline-source";
import { componentProps, findComponent } from "../../../lib/vm-component-harness";

function sourceForTest() {
  return `${moduleSourceForVm(new URL("./onboarding-pairing-card.tsx", import.meta.url))}\nglobalThis.__testExports = { OnboardingPairingCard };`;
}

function tForTest(key, params: DynamicTestOptions = {}) {
  const values = {
    "common.dismiss": "Dismiss",
    "connection.connecting": "Connecting...",
    "pairing.connectFailedRetry": "Connection failed. Try again.",
    "pairing.connect": "Connect",
    "pairing.connectFromExtensions": `Connect ${params.name} from Extensions.`,
    "pairing.connectTitle": `Connect ${params.name}`,
    "pairing.connectInstructions": `Follow the connection steps for ${params.name} to continue.`,
  };
  return values[key] || key;
}

function renderCard(props, stateValues = []) {
  let stateIndex = 0;
  const updates = [];
  function OnboardingDeviceLinkPanel() {}
  const context: vm.Context = {
    Button() {},
    OnboardingDeviceLinkPanel,
    PairingWebCodePanel() {},
    channelConnectionDisplayName,
    globalThis: {},
    html: (strings, ...values) => ({ strings: Array.from(strings), values }),
    React: {
      lazy: () => OnboardingDeviceLinkPanel,
      Suspense() {},
      useState: (initial) => {
        const index = stateIndex++;
        return [
          stateValues[index] ?? initial,
          (value) => updates.push({ index, value }),
        ];
      },
    },
    useT: () => tForTest,
  };
  vm.runInNewContext(sourceForTest(), context);
  return {
    Button: context.Button,
    OnboardingDeviceLinkPanel,
    PairingWebCodePanel: context.PairingWebCodePanel,
    rendered: context.globalThis.__testExports.OnboardingPairingCard(props),
    updates,
  };
}

test("device_link renders the lazy link flow inline", () => {
  const view = renderCard({
    onboarding: {
      extensionName: "telegram",
      strategy: "device_link",
      instructions: "Link your Telegram account here.",
      threadId: "thread-1",
    },
  });

  const panel = findComponent(view.rendered, view.OnboardingDeviceLinkPanel);
  assert.ok(panel, "device-link onboarding must host the shared flow in chat");
  const panelProps = componentProps(panel, view.OnboardingDeviceLinkPanel);
  assert.deepEqual(
    {
      extensionName: panelProps.onboarding.extensionName,
      displayName: panelProps.displayName,
    },
    {
      extensionName: "telegram",
      displayName: "Telegram",
    },
  );
  assert.doesNotMatch(
    JSON.stringify(view.rendered),
    /from Extensions/,
    "the inline flow must not send the user to another page",
  );
});

test("web_generated_code renders the generic host-issued code panel", () => {
  const view = renderCard({
    onboarding: {
      extensionName: "acme-messenger",
      strategy: "web_generated_code",
      instructions: "Open Acme with the generated link.",
    },
  });
  const panel = findComponent(view.rendered, view.PairingWebCodePanel);
  assert.ok(panel);
  assert.deepEqual(componentProps(panel, view.PairingWebCodePanel), {
    compact: true,
    extensionId: "acme-messenger",
    displayName: "Acme Messenger",
  });
  assert.ok(!JSON.stringify(view.rendered).includes("<input"));
});

test("oauth renders the generic configure action and keeps it busy after start", async () => {
  let started = 0;
  const view = renderCard(
    {
      onboarding: { extensionName: "workspace-chat", strategy: "oauth" },
      onConfigure: async () => {
        started += 1;
      },
    },
    ["", false, null],
  );
  const button = findComponent(view.rendered, view.Button);
  await componentProps(button, view.Button).onClick();
  assert.equal(started, 1);
  assert.deepEqual(
    view.updates.filter(({ index }) => index === 1).map(({ value }) => value),
    [true],
  );
});

test("admin-managed channels show guidance without a credential input", () => {
  const view = renderCard({
    onboarding: {
      extensionName: "tenant-channel",
      strategy: "admin_managed_channels",
      instructions: "Ask an administrator to enable this channel.",
    },
  });
  const body = JSON.stringify(view.rendered);
  assert.match(body, /Ask an administrator/);
  assert.match(body, /Connect Tenant Channel from Extensions/);
  assert.ok(!body.includes("<input"));
});
