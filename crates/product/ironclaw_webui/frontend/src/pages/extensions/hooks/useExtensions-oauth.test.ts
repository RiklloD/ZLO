import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "vitest";
import vm from "node:vm";
import type { DynamicTestOptions } from "../../../test-support/dynamic-test-types";
import { productAuthOAuthEventsSource } from "../../../lib/product-auth-oauth-events.vm-inline";
import { moduleSourceForVm } from "../../../lib/vm-inline-source";

// The origin-independent flow-status poll is fire-and-forget: the interval
// callback kicks off `fetchOauthFlowStatus(...)` without awaiting it, so the
// completion runs on a microtask after the synchronous interval returns. Yield
// to the event loop so those microtasks drain before asserting.
function flushAsyncWork() {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

function useExtensionsOauthSourceForTest() {
  const extensionActions = readFileSync(
    new URL("../lib/extension-actions.ts", import.meta.url),
    "utf8",
  ).replaceAll("export function ", "function ");
  return `${extensionActions}\n${productAuthOAuthEventsSource()}\n${moduleSourceForVm(new URL("./useExtensions.ts", import.meta.url))}\nglobalThis.__testExports = { extensionListItemIsConfigured, useExtensionSetup, useOauthSetup, useSetupSubmit, useHostedMcpAuthSelection };`;
}

const hookContext = (overrides: DynamicTestOptions = {}): vm.Context => ({
  globalThis: {},
  useQuery: () => ({ data: {}, isLoading: false }),
  Error,
  fetchExtensionRegistry: () => {},
  fetchExtensionSetup: () => {},
  fetchExtensions: () => {},
  fetchOauthFlowStatus: () => Promise.resolve(null),
  installExtension: () => {},
  removeExtension: () => {},
  ...overrides,
});

test("OAuth completion uses the canonical three-state lifecycle predicate", () => {
  const context: vm.Context = hookContext();
  vm.runInNewContext(useExtensionsOauthSourceForTest(), context);
  const { extensionListItemIsConfigured } = context.globalThis.__testExports;

  assert.equal(extensionListItemIsConfigured({ installation_state: "active" }), true);
  assert.equal(extensionListItemIsConfigured({ installation_state: "setup_needed" }), false);
  assert.equal(extensionListItemIsConfigured({}), false);
});

test("useExtensionSetup derives hosted MCP auth recovery from the typed setup blocker", () => {
  const context: vm.Context = hookContext({
    useQuery: () => ({
      data: {
        blockers: [
          { kind: "setup", ref_id: "hosted_mcp_auth_selection_required" },
        ],
      },
      isLoading: false,
      error: null,
    }),
  });
  vm.runInNewContext(useExtensionsOauthSourceForTest(), context);

  const setup = context.globalThis.__testExports.useExtensionSetup({ id: "linear" });
  assert.equal(setup.hostedMcpAuthSelectionRequired, true);
});

test("useExtensionSetup preserves the authoritative setup phase, blockers, fields, and onboarding", () => {
  const response = {
    phase: "setup_needed",
    blockers: [
      { kind: "runtime", ref_id: "internal-runtime-diagnostic" },
      { kind: "credential", ref_id: "internal-credential-handle" },
    ],
    secrets: [],
    fields: [{ name: "public_url", prompt: "Public webhook URL" }],
    onboarding: { setup_url: "https://example.test/setup" },
  };
  const context: vm.Context = hookContext({ useQuery: () => ({ data: response, isLoading: false, error: null }) });
  vm.runInNewContext(useExtensionsOauthSourceForTest(), context);

  const setup = context.globalThis.__testExports.useExtensionSetup({ id: "example" });

  assert.equal(setup.phase, "setup_needed");
  assert.deepEqual(JSON.parse(JSON.stringify(setup.blockers)), response.blockers);
  assert.deepEqual(JSON.parse(JSON.stringify(setup.fields)), response.fields);
  assert.deepEqual(JSON.parse(JSON.stringify(setup.onboarding)), response.onboarding);
});

function loadLocalizedMutationHooks({ startExtensionOauth, submitExtensionSetup }) {
  const mutationConfigs = [];
  const context: vm.Context = hookContext({
    Date,
    Promise,
    React: {
      useCallback: (fn) => fn,
      useEffect: () => {},
      useRef: (initial) => ({ current: initial }),
      useState: (initial) => [typeof initial === "function" ? initial() : initial, () => {}],
    },
    URL,
    startExtensionOauth,
    submitExtensionSetup,
    useMutation: (config) => {
      mutationConfigs.push(config);
      return { isPending: false, mutate: () => {}, error: null };
    },
    useQueryClient: () => ({
      getQueryData: () => null,
      invalidateQueries: () => {},
    }),
    useT: () => (key) => `localized:${key}`,
    window: {
      clearInterval: () => {},
      setInterval: () => 1,
    },
  });
  vm.runInNewContext(useExtensionsOauthSourceForTest(), context);
  return { context, mutationConfigs };
}

test("extension setup fallbacks use translated client-generated errors", async () => {
  const { context, mutationConfigs } = loadLocalizedMutationHooks({
    startExtensionOauth: () => Promise.resolve({ success: false }),
    submitExtensionSetup: () => Promise.resolve({ success: false }),
  });

  context.globalThis.__testExports.useSetupSubmit({ id: "slack" });
  context.globalThis.__testExports.useOauthSetup({ id: "slack" });

  await assert.rejects(
    mutationConfigs[0].mutationFn({ secrets: {}, fields: {} }),
    { message: "localized:extensions.setupFailed" },
  );
  await assert.rejects(
    mutationConfigs[1].mutationFn({ secret: null, popup: null }),
    { message: "localized:extensions.oauthSetupFailed" },
  );
});

test("OAuth setup rejects an insecure authorization URL with translated copy", async () => {
  const { context, mutationConfigs } = loadLocalizedMutationHooks({
    startExtensionOauth: () =>
      Promise.resolve({ success: true, authorization_url: "http://provider.example/authorize" }),
    submitExtensionSetup: () => Promise.resolve({ success: true }),
  });

  context.globalThis.__testExports.useOauthSetup({ id: "slack" });

  await assert.rejects(
    mutationConfigs[0].mutationFn({ secret: null, popup: null }),
    { message: "localized:extensions.oauthInvalidAuthorizationUrl" },
  );
});

test("hosted MCP auth selection submits one selection and refreshes setup state", async () => {
  const invalidations = [];
  const selections = [];
  const mutationConfigs = [];
  const saved = [];
  let selectionResponse: DynamicTestOptions = { success: true };
  const context: vm.Context = hookContext({
    React: {
      useCallback: (fn) => fn,
      useEffect: () => {},
      useRef: (initial) => ({ current: initial }),
      useState: (initial) => [typeof initial === "function" ? initial() : initial, () => {}],
    },
    selectHostedMcpAuth: (packageRef, authSelection, options) => {
      selections.push({ packageRef, authSelection, options });
      return Promise.resolve(selectionResponse);
    },
    startExtensionOauth: () => {},
    submitExtensionSetup: () => {},
    useMutation: (config) => {
      mutationConfigs.push(config);
      return { isPending: false, mutate: () => {}, mutateAsync: () => {} };
    },
    useQueryClient: () => ({
      invalidateQueries: ({ queryKey }) => invalidations.push(queryKey),
    }),
    useT: () => (key) => key,
    window: { clearInterval: () => {}, setInterval: () => 1 },
  });
  vm.runInNewContext(useExtensionsOauthSourceForTest(), context);

  context.globalThis.__testExports.useHostedMcpAuthSelection(
    { kind: "extension", id: "linear" },
    (result) => saved.push(result),
  );
  assert.equal(mutationConfigs.length, 1);

  await mutationConfigs[0].mutationFn({
    authSelection: { kind: "no_auth" },
    clientActionId: "select-auth-action",
  });
  assert.deepEqual(JSON.parse(JSON.stringify(selections)), [
    {
      packageRef: { kind: "extension", id: "linear" },
      authSelection: { kind: "no_auth" },
      options: { clientActionId: "select-auth-action" },
    },
  ]);

  const result = { success: true };
  mutationConfigs[0].onSuccess(result);
  assert.deepEqual(JSON.parse(JSON.stringify(invalidations)), [
    ["extensions"],
    ["extension-setup", "linear"],
  ]);
  assert.deepEqual(saved, [result]);

  selectionResponse = {
    success: true,
    message: "Hosted MCP rejected unauthenticated access; choose OAuth or Bearer token.",
    blockers: [
      { kind: "setup", ref_id: "hosted_mcp_auth_selection_required" },
    ],
  };
  await assert.rejects(
    mutationConfigs[0].mutationFn({
      authSelection: { kind: "no_auth" },
      clientActionId: "select-no-auth-again",
    }),
    {
      message: "Hosted MCP rejected unauthenticated access; choose OAuth or Bearer token.",
    },
    "a rejected no-auth choice remains in setup and surfaces the safe reason",
  );
});

/** `getQueryData` answers for `key` from `entries["key/parts"]()`, else null. */
const cachedQueries = (entries: Record<string, () => unknown>) => () => ({
  getQueryData: (queryKey) => entries[queryKey.join("/")]?.() ?? null,
  invalidateQueries: () => {},
});

const slackSetup = (provided = true) => ({
  secrets: [{ name: "slack_oauth", provider: "slack", provided }],
});

/** The hook's world with recorded state updates, watcher intervals and storage. */
function oauthSetupHarness() {
  const stateUpdates = [];
  const intervals = [];
  const storage = new Map();
  const popup = { closed: false, location: { href: "about:blank" } };
  const mutation: DynamicTestOptions = {};
  let stateIndex = 0;
  const context: vm.Context = hookContext({
    Date,
    Promise,
    React: {
      useCallback: (fn) => fn,
      useEffect: () => {},
      useRef: (initial) => ({ current: initial }),
      useState: (initial) => {
        const index = stateIndex++;
        return [
          typeof initial === "function" ? initial() : initial,
          (value) => stateUpdates.push({ index, value }),
        ];
      },
    },
    URL,
    startExtensionOauth: () => {},
    submitExtensionSetup: () => {},
    useMutation: (config) => {
      Object.assign(mutation, config);
      return { isPending: false, mutate: () => {}, error: null };
    },
    useQueryClient: cachedQueries({}),
    useT: () => (key) => key,
    window: {
      addEventListener: () => {},
      clearInterval: () => {},
      localStorage: {
        getItem: (key) => storage.get(key) ?? null,
        setItem: (key, value) => storage.set(key, String(value)),
      },
      open: () => popup,
      removeEventListener: () => {},
      setInterval: (callback) => {
        intervals.push(callback);
        return intervals.length;
      },
    },
  });
  return { context, intervals, mutation, popup, stateUpdates, storage };
}

test("useOauthSetup exposes the popup-watcher phase as authorizing", () => {
  const { context, intervals, mutation, popup, stateUpdates } = oauthSetupHarness();
    vm.runInNewContext(useExtensionsOauthSourceForTest(), context);

  const result = context.globalThis.__testExports.useOauthSetup({ id: "slack" });
  assert.equal(result.isAuthorizing, false);

  mutation.onSuccess({
    res: { authorization_url: "https://slack.com/oauth/v2/authorize" },
    popup,
  });

  assert.deepEqual(stateUpdates, [{ index: 0, value: true }]);
  popup.closed = true;
  intervals[0]();
  assert.deepEqual(stateUpdates, [
    { index: 0, value: true },
    { index: 0, value: false },
  ]);
});

test("useOauthSetup waits for the matching Slack OAuth callback when reconnecting an existing token", () => {
  const { context, intervals, mutation, popup, stateUpdates, storage } = oauthSetupHarness();
  let configuredCount = 0;
    context.useQueryClient = cachedQueries({ "extension-setup/slack": () => slackSetup() });
  vm.runInNewContext(useExtensionsOauthSourceForTest(), context);

  context.globalThis.__testExports.useOauthSetup(
    { id: "slack" },
    {
      onConfigured: () => {
        configuredCount += 1;
      },
    },
  );

  mutation.onSuccess(
    {
      res: {
        authorization_url: "https://slack.com/oauth/v2/authorize",
        flow_id: "flow-new",
      },
      popup,
    },
    {
      secret: {
        provider: "slack",
        provided: true,
      },
    },
  );

  intervals[0]();
  assert.equal(configuredCount, 0);

  // A completion from a DIFFERENT extension's flow (e.g. another tab) must not
  // satisfy this modal while it is still waiting on its own callback.
  storage.set(
    "ironclaw:product-auth:oauth-complete",
    JSON.stringify({
      type: "ironclaw:product-auth:oauth-complete",
      status: "completed",
      flowId: "flow-other",
    }),
  );
  intervals[0]();
  assert.equal(configuredCount, 0);

  storage.set(
    "ironclaw:product-auth:oauth-complete",
    JSON.stringify({
      type: "ironclaw:product-auth:oauth-complete",
      status: "completed",
      flowId: "flow-new",
    }),
  );
  intervals[0]();

  assert.equal(configuredCount, 1);
  assert.deepEqual(stateUpdates, [
    { index: 0, value: true },
    { index: 0, value: false },
  ]);
});

test("useOauthSetup does not treat persisted first-time OAuth credentials as active", () => {
  const { context, intervals, mutation, popup, stateUpdates } = oauthSetupHarness();
  let configuredCount = 0;
  let setupSecretProvided = false;
  let extensionState = {
    package_ref: { id: "slack" },
    installation_state: "setup_needed",
  };
    context.useQueryClient = cachedQueries({
    "extension-setup/slack": () => slackSetup(setupSecretProvided),
    extensions: () => ({ extensions: [extensionState] }),
  });
  vm.runInNewContext(useExtensionsOauthSourceForTest(), context);

  context.globalThis.__testExports.useOauthSetup(
    { id: "slack" },
    {
      onConfigured: () => {
        configuredCount += 1;
      },
    },
  );

  mutation.onSuccess(
    {
      res: {
        authorization_url: "https://slack.com/oauth/v2/authorize",
        flow_id: "flow-new",
      },
      popup,
    },
    {
      secret: {
        provider: "slack",
        provided: false,
      },
    },
  );

  setupSecretProvided = true;
  intervals[0]();
  assert.equal(
    configuredCount,
    0,
    "credential persistence alone must not complete setup while installation_state is setup_needed",
  );

  extensionState = {
    package_ref: { id: "slack" },
    installation_state: "active",
  };
  intervals[0]();

  assert.equal(configuredCount, 1);
  assert.deepEqual(stateUpdates, [
    { index: 0, value: true },
    { index: 0, value: false },
  ]);
});

test("useOauthSetup keeps polling reconnect after Slack closes the OAuth popup", () => {
  const { context, intervals, mutation, popup, stateUpdates } = oauthSetupHarness();
  let configuredCount = 0;
  let extensionState = {
    package_ref: { id: "slack" },
    installation_state: "setup_needed",
  };
    context.useQueryClient = cachedQueries({
    "extension-setup/slack": () => slackSetup(),
    extensions: () => ({ extensions: [extensionState] }),
  });
  vm.runInNewContext(useExtensionsOauthSourceForTest(), context);

  context.globalThis.__testExports.useOauthSetup(
    { id: "slack" },
    {
      onConfigured: () => {
        configuredCount += 1;
      },
    },
  );

  mutation.onSuccess(
    {
      res: {
        authorization_url: "https://slack.com/oauth/v2/authorize",
        flow_id: "flow-new",
      },
      popup,
    },
    {
      secret: {
        provider: "slack",
        provided: true,
      },
    },
  );

  popup.closed = true;
  intervals[0]();
  assert.equal(configuredCount, 0);

  extensionState = {
    package_ref: { id: "slack" },
    installation_state: "active",
  };
  intervals[0]();

  assert.equal(configuredCount, 1);
  assert.deepEqual(stateUpdates, [
    { index: 0, value: true },
    { index: 0, value: false },
  ]);
});

test("useOauthSetup surfaces a flow-matched failure signal as a retryable error and stops the watcher", () => {
  const { context, intervals, mutation, popup, stateUpdates, storage } = oauthSetupHarness();
  let configuredCount = 0;
    vm.runInNewContext(useExtensionsOauthSourceForTest(), context);

  context.globalThis.__testExports.useOauthSetup(
    { id: "slack" },
    {
      onConfigured: () => {
        configuredCount += 1;
      },
    },
  );

  mutation.onSuccess(
    {
      res: {
        authorization_url: "https://slack.com/oauth/v2/authorize",
        flow_id: "flow-fails",
      },
      popup,
    },
    {},
  );

  // The callback popup reported a FAILURE for this exact flow and closed.
  storage.set(
    "ironclaw:product-auth:oauth-complete",
    JSON.stringify({
      type: "ironclaw:product-auth:oauth-complete",
      status: "failed",
      flowId: "flow-fails",
    }),
  );
  intervals[0]();

  assert.equal(configuredCount, 0, "a failed flow must not report configured");
  // isAuthorizing (first useState) flips true -> false: the watcher stopped.
  assert.ok(
    stateUpdates.some((update) => update.index === 0 && update.value === false),
    "the watcher must stop on a flow-matched failure",
  );
  // authError (second useState) carries the retryable error for the modal.
  assert.ok(
    stateUpdates.some(
      (update) =>
        update.index === 1 &&
        typeof update.value === "string" &&
        update.value === "extensions.oauthFailed",
    ),
    "a flow-matched failure must surface a retryable error",
  );

  // A failure for a DIFFERENT flow must not disturb a fresh watcher.
  const before = stateUpdates.length;
  mutation.onSuccess(
    {
      res: {
        authorization_url: "https://slack.com/oauth/v2/authorize",
        flow_id: "flow-second",
      },
      popup,
    },
    {},
  );
  storage.set(
    "ironclaw:product-auth:oauth-complete",
    JSON.stringify({
      type: "ironclaw:product-auth:oauth-complete",
      status: "failed",
      flowId: "flow-other",
    }),
  );
  intervals.at(-1)();
  assert.ok(
    !stateUpdates
      .slice(before)
      .some(
        (update) =>
          update.index === 1 &&
          typeof update.value === "string" &&
          update.value === "extensions.oauthFailed",
      ),
    "a foreign flow's failure must not error this watcher",
  );
});

test("useOauthSetup reconnect ignores the pre-flow configured snapshot and waits for a fresh signal", () => {
  const { context, intervals, mutation, popup, stateUpdates, storage } = oauthSetupHarness();
  let configuredCount = 0;
  // The caller is ALREADY connected: a true reconnect. The extensions cache
  // reports configured before the OAuth flow even starts, so "configured" is
  // not evidence that THIS flow completed — the old watcher completed on the
  // first poll tick while the user was still on Slack's consent screen.
  const extensionState = {
    package_ref: { id: "slack" },
    installation_state: "active",
  };
    context.useQueryClient = cachedQueries({
    "extension-setup/slack": () => slackSetup(),
    extensions: () => ({ extensions: [extensionState] }),
  });
  vm.runInNewContext(useExtensionsOauthSourceForTest(), context);

  context.globalThis.__testExports.useOauthSetup(
    { id: "slack" },
    {
      onConfigured: () => {
        configuredCount += 1;
      },
    },
  );

  mutation.onSuccess(
    {
      res: {
        authorization_url: "https://slack.com/oauth/v2/authorize",
        flow_id: "flow-new",
      },
      popup,
    },
    {
      secret: {
        provider: "slack",
        provided: true,
      },
    },
  );

  // Stale pre-flow "configured" must not complete the reconnect — the user is
  // still authorizing in the popup.
  intervals[0]();
  intervals[0]();
  assert.equal(configuredCount, 0);

  // The flow-id-matched callback signal is what proves THIS flow completed.
  storage.set(
    "ironclaw:product-auth:oauth-complete",
    JSON.stringify({
      type: "ironclaw:product-auth:oauth-complete",
      status: "completed",
      flowId: "flow-new",
    }),
  );
  intervals[0]();
  assert.equal(configuredCount, 1);
  assert.deepEqual(stateUpdates, [
    { index: 0, value: true },
    { index: 0, value: false },
  ]);
});

test("useOauthSetup ignores a stale OAuth callback when the flow response carried no flow id", () => {
  const { context, intervals, mutation, popup, stateUpdates, storage } = oauthSetupHarness();
  let configuredCount = 0;
    vm.runInNewContext(useExtensionsOauthSourceForTest(), context);

  context.globalThis.__testExports.useOauthSetup(
    { id: "slack" },
    {
      onConfigured: () => {
        configuredCount += 1;
      },
    },
  );

  // Another tab already wrote a completion for a DIFFERENT flow before this flow
  // even starts. The backend omitted `flow_id` on this flow's start response, so
  // the watcher's `flowId` is null — the exact case the old code treated as a
  // wildcard match.
  storage.set(
    "ironclaw:product-auth:oauth-complete",
    JSON.stringify({
      type: "ironclaw:product-auth:oauth-complete",
      status: "completed",
      flowId: "flow-from-another-tab",
    }),
  );

  mutation.onSuccess(
    {
      res: { authorization_url: "https://slack.com/oauth/v2/authorize" },
      popup,
    },
    {},
  );

  // The initial storage read on watcher start must NOT treat the stale cross-tab
  // completion as this flow's completion.
  assert.equal(configuredCount, 0);

  // Neither must a subsequent poll — nor a completion carrying no flow id at all.
  intervals[0]();
  assert.equal(configuredCount, 0);

  storage.set(
    "ironclaw:product-auth:oauth-complete",
    JSON.stringify({
      type: "ironclaw:product-auth:oauth-complete",
      status: "completed",
    }),
  );
  intervals[0]();
  assert.equal(configuredCount, 0);

  // The watcher is still authorizing — it never falsely completed.
  assert.deepEqual(stateUpdates, [{ index: 0, value: true }]);
});

test("useOauthSetup completes reconnect from the origin-independent flow-status poll when no browser signal arrives", async () => {
  const { context, intervals, mutation, popup, stateUpdates, storage } = oauthSetupHarness();
  let configuredCount = 0;
  const flowStatusCalls = [];
    context.fetchOauthFlowStatus = (flowId, invocationId) => {
    flowStatusCalls.push({ flowId, invocationId });
    return Promise.resolve({ status: "completed" });
  };
  context.useQueryClient = cachedQueries({ "extension-setup/slack": () => slackSetup() });
  vm.runInNewContext(useExtensionsOauthSourceForTest(), context);

  context.globalThis.__testExports.useOauthSetup(
    { id: "slack" },
    {
      onConfigured: () => {
        configuredCount += 1;
      },
    },
  );

  mutation.onSuccess(
    {
      res: {
        authorization_url: "https://slack.com/oauth/v2/authorize",
        flow_id: "flow-new",
        callback_scope: { invocation_id: "invocation-new" },
      },
      popup,
    },
    {
      secret: {
        provider: "slack",
        provided: true,
      },
    },
  );

  // No storage/BroadcastChannel signal is ever written. The poll fires on the
  // interval tick and resolves on a microtask.
  intervals[0]();
  await flushAsyncWork();

  assert.equal(configuredCount, 1, "the flow-status poll must complete the reconnect");
  // The poll must carry the flow id AND the invocation id the start response
  // minted, so the caller-scoped backend can locate its own flow.
  assert.deepEqual(flowStatusCalls[0], {
    flowId: "flow-new",
    invocationId: "invocation-new",
  });
  assert.deepEqual(stateUpdates, [
    { index: 0, value: true },
    { index: 0, value: false },
  ]);
});

test("useOauthSetup translates expired and canceled flow-status failures", async () => {
  const { context, intervals, mutation, popup, stateUpdates } = oauthSetupHarness();
  let configuredCount = 0;
  let flowStatus = "expired";
    context.fetchOauthFlowStatus = () => Promise.resolve({ status: flowStatus });
  context.useQueryClient = cachedQueries({ "extension-setup/slack": () => slackSetup() });
  vm.runInNewContext(useExtensionsOauthSourceForTest(), context);

  context.globalThis.__testExports.useOauthSetup(
    { id: "slack" },
    {
      onConfigured: () => {
        configuredCount += 1;
      },
    },
  );

  mutation.onSuccess(
    {
      res: {
        authorization_url: "https://slack.com/oauth/v2/authorize",
        flow_id: "flow-fails",
        callback_scope: { invocation_id: "invocation-fails" },
      },
      popup,
    },
    {
      secret: {
        provider: "slack",
        provided: true,
      },
    },
  );

  intervals[0]();
  await flushAsyncWork();

  assert.equal(configuredCount, 0, "an expired flow must not report configured");
  assert.ok(
    stateUpdates.some((update) => update.index === 0 && update.value === false),
    "the watcher must stop on an expired flow-status poll",
  );
  assert.ok(
    stateUpdates.some(
      (update) =>
        update.index === 1 &&
        typeof update.value === "string" &&
        update.value === "extensions.oauthExpired",
    ),
    "an expired flow-status poll must surface a retryable error",
  );

  flowStatus = "canceled";
  mutation.onSuccess(
    {
      res: {
        authorization_url: "https://slack.com/oauth/v2/authorize",
        flow_id: "flow-canceled",
        callback_scope: { invocation_id: "invocation-canceled" },
      },
      popup,
    },
    {
      secret: {
        provider: "oauth_test_provider",
        provided: true,
      },
    },
  );

  intervals.at(-1)();
  await flushAsyncWork();

  assert.ok(
    stateUpdates.some(
      (update) => update.index === 1 && update.value === "extensions.oauthCanceled",
    ),
    "a canceled flow-status poll must surface translated retryable copy",
  );
});

test("useOauthSetup ignores flow A status after flow B becomes current", async () => {
  const { context, intervals, mutation, popup, stateUpdates } = oauthSetupHarness();
  const starts = [];
  let configuredCount = 0;
  let resolveFlowAStatus;
  const flowAStatus = new Promise((resolve) => {
    resolveFlowAStatus = resolve;
  });
  const popupA = {
    closed: false,
    close() {
      this.closed = true;
    },
    location: { href: "about:blank" },
  };
  const popupB = {
    closed: false,
    close() {
      this.closed = true;
    },
    location: { href: "about:blank" },
  };
    context.fetchOauthFlowStatus = (flowId) =>
    flowId === "flow-a" ? flowAStatus : Promise.resolve({ status: "completed" });
  context.startExtensionOauth = () =>
    new Promise((resolve) => {
      starts.push(resolve);
    });
  context.window.open = () => popupA;
  vm.runInNewContext(useExtensionsOauthSourceForTest(), context);
  context.globalThis.__testExports.useOauthSetup(
    { id: "slack" },
    {
      onConfigured: () => {
        configuredCount += 1;
      },
    },
  );

  const variablesA = { secret: { provided: true }, popup: popupA };
  const startA = mutation.mutationFn(variablesA);
  starts.shift()({
    authorization_url: "https://slack.com/oauth/v2/authorize",
    flow_id: "flow-a",
  });
  mutation.onSuccess(await startA, variablesA);
  intervals[0]();

  const variablesB = { secret: { provided: true }, popup: popupB };
  const startB = mutation.mutationFn(variablesB);
  starts.shift()({
    authorization_url: "https://slack.com/oauth/v2/authorize",
    flow_id: "flow-b",
  });
  mutation.onSuccess(await startB, variablesB);

  resolveFlowAStatus({ status: "completed" });
  await flushAsyncWork();
  assert.equal(configuredCount, 0, "flow A must not complete flow B's watcher");
  assert.equal(popupB.closed, false, "flow A must not close flow B's popup");

  intervals[1]();
  await flushAsyncWork();
  assert.equal(configuredCount, 1, "flow B can still complete normally");
  assert.ok(
    !stateUpdates.some(
      (update) => update.index === 1 && typeof update.value === "string",
    ),
    "flow A must not stamp an error onto flow B",
  );
});

test("useOauthSetup still times out when a matched failure signal cannot reach durable status", async () => {
  const { context, intervals, mutation, popup, stateUpdates, storage } = oauthSetupHarness();
  let now = 0;
  context.Date = { now: () => now };
  context.fetchOauthFlowStatus = () => Promise.reject(new Error("status unavailable"));
  vm.runInNewContext(useExtensionsOauthSourceForTest(), context);
  context.globalThis.__testExports.useOauthSetup({ id: "slack" });
  mutation.onSuccess(
    {
      res: {
        authorization_url: "https://slack.com/oauth/v2/authorize",
        flow_id: "flow-pending-cleanup",
        callback_scope: { invocation_id: "invocation-pending-cleanup" },
      },
      popup,
    },
    {},
  );
  storage.set(
    "ironclaw:product-auth:oauth-complete",
    JSON.stringify({
      type: "ironclaw:product-auth:oauth-complete",
      status: "failed",
      flowId: "flow-pending-cleanup",
    }),
  );

  now = 10 * 60 * 1000 + 1;
  intervals[0]();
  await flushAsyncWork();

  assert.ok(
    stateUpdates.some((update) => update.index === 0 && update.value === false),
    "the watcher must stop after its bounded timeout",
  );
  assert.ok(
    stateUpdates.some(
      (update) =>
        update.index === 1 &&
        typeof update.value === "string" &&
        update.value === "extensions.oauthTimedOut",
    ),
    "a persistent status outage must surface a retryable timeout",
  );
});
