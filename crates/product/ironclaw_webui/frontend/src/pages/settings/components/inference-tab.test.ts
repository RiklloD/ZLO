import assert from "node:assert/strict";
import { test } from "vitest";

import { matchesSearch } from "../lib/settings-search";
import { runVmModuleForTest } from "../../../test-support/vm-module-harness";
import { component, findComponentNodes } from "../../../lib/vm-component-harness";

function renderInferenceModule() {
  const context = {
    Badge: component("Badge"),
    Card: component("Card"),
    Skeleton: component("Skeleton"),
    ProviderManagement: component("ProviderManagement"),
    ModelSelectionPolicyEditor: component("ModelSelectionPolicyEditor"),
    ModelCapabilityBadges: component("ModelCapabilityBadges"),
    UserModelPreferenceSelector: component("UserModelPreferenceSelector"),
    SettingsSearchEmpty: component("SettingsSearchEmpty"),
    matchesSearch,
    modelEntryFor: (entries, model) => entries.find((entry) => entry.id === model),
    normalizeModelCatalog: (catalog) => ({
      models: catalog.models || [],
      modelEntries: catalog.model_entries || [],
    }),
    useLlmProviders: () => ({
      activeProviderId: "openai",
      selectedModel: "gpt-4.1",
      providers: [{ id: "openai", default_model: "gpt-4.1" }],
      userModelPolicy: {
        provider_id: "openai",
        allowed_models: ["gpt-4.1"],
        model_entries: [
          {
            id: "gpt-4.1",
            input_modalities: ["text", "image"],
            output_modalities: ["text"],
          },
        ],
      },
      hasActiveProvider: true,
    }),
    useT: () => (key) => key,
  };

  const exports = runVmModuleForTest(
    "./inference-tab.tsx",
    ["InferenceTab"],
    context,
    import.meta.url
  );
  return { context, exports };
}

test("Inference tab shows admins provider management, model policy and capability badges", () => {
  const { context, exports } = renderInferenceModule();
  const rendered = exports.InferenceTab({
    isAdmin: true,
    settings: {},
    isLoading: false,
    searchQuery: "",
  });

  assert.equal(
    findComponentNodes(rendered, context.ProviderManagement).length,
    1,
    "LLM provider management should remain visible"
  );
  assert.equal(
    findComponentNodes(rendered, context.ModelSelectionPolicyEditor).length,
    1,
    "admins need a UI to enable the tenant model allowlist"
  );
  assert.equal(
    findComponentNodes(rendered, context.ModelCapabilityBadges).length,
    1,
    "active model summary should show persisted capabilities"
  );
});

test("Inference tab gives non-admin users model preference without provider controls", () => {
  const { context, exports } = renderInferenceModule();
  const rendered = exports.InferenceTab({
    isAdmin: false,
    settings: {},
    isLoading: false,
    searchQuery: "",
  });

  assert.equal(
    findComponentNodes(rendered, context.UserModelPreferenceSelector).length,
    1,
    "ordinary users should receive the caller-scoped model selector"
  );
  assert.equal(
    findComponentNodes(rendered, context.ProviderManagement).length,
    0,
    "ordinary users must not receive operator provider controls"
  );
  assert.equal(
    findComponentNodes(rendered, context.ModelSelectionPolicyEditor).length,
    0,
    "ordinary users must not receive tenant policy controls"
  );
});
