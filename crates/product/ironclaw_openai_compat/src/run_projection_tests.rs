//! Pure wire mappings of the Responses run projection (moved from
//! composition's `openai_compat_serve` tests with the code, Wave 4C).

use super::*;

use ironclaw_host_api::ids::{AgentId, ProjectId, TenantId, UserId};

#[test]
fn openai_compat_resume_scope_preserves_actor_owner_boundary() {
    let tenant_id = TenantId::new("tenant-resume").expect("tenant");
    let user_id = UserId::new("user-resume").expect("user");
    let agent_id = AgentId::new("agent-resume").expect("agent");
    let project_id = ProjectId::new("project-resume").expect("project");
    let thread_id = ThreadId::new("thread-resume").expect("thread");
    let actor_scope = OpenAiCompatActorScope::new(
        tenant_id.clone(),
        user_id.clone(),
        Some(agent_id.clone()),
        Some(project_id.clone()),
    );

    let scope = openai_compat_run_turn_scope(&actor_scope, thread_id.clone());

    assert_eq!(scope.tenant_id, tenant_id);
    assert_eq!(scope.agent_id, Some(agent_id));
    assert_eq!(scope.project_id, Some(project_id));
    assert_eq!(scope.thread_id, thread_id);
    assert_eq!(scope.explicit_owner_user_id(), Some(&user_id));
}

#[test]
fn external_tool_resume_idempotency_key_is_stable_and_gate_scoped() {
    let gate_ref =
        ironclaw_host_api::turn::TurnGateRef::new("gate:external_tool-call-a").expect("gate ref");
    let same_gate_ref =
        ironclaw_host_api::turn::TurnGateRef::new("gate:external_tool-call-a").expect("gate ref");
    let other_gate_ref =
        ironclaw_host_api::turn::TurnGateRef::new("gate:external_tool-call-b").expect("gate ref");

    let first =
        openai_compat_external_tool_resume_idempotency_key(&gate_ref).expect("idempotency key");
    let second = openai_compat_external_tool_resume_idempotency_key(&same_gate_ref)
        .expect("idempotency key");
    let other = openai_compat_external_tool_resume_idempotency_key(&other_gate_ref)
        .expect("idempotency key");

    assert_eq!(first.as_str(), second.as_str());
    assert_ne!(first.as_str(), other.as_str());
    assert!(first.as_str().starts_with("openai-compat-ext-resume-v1-"));
    assert!(!first.as_str().contains(gate_ref.as_str()));
}

#[test]
fn response_usage_reports_total_input_including_cache_and_breaks_out_cached_tokens() {
    // `cache_read_input_tokens` is a subset of `input_tokens` (here 2000 of the
    // 3000 total were cache hits), so it must NOT be added on top of the total.
    let usage = LoopModelUsage {
        input_tokens: 3_000,
        output_tokens: 500,
        cache_read_input_tokens: 2_000,
        cache_creation_input_tokens: 0,
        ..Default::default()
    };
    let built = OpenAiResponseUsage::from_model_usage(&usage, "gpt-4o");
    // OpenAI `input_tokens` is the total input including the cached subset.
    assert_eq!(built.input_tokens, 3_000);
    assert_eq!(built.output_tokens, 500);
    assert_eq!(built.total_tokens, 3_500);
    assert_eq!(
        built
            .input_tokens_details
            .expect("cached detail")
            .cached_tokens,
        2_000
    );
}

#[test]
fn response_usage_adds_cache_creation_on_top_of_input() {
    // `cache_creation_input_tokens` is a separate write-side count that is NOT
    // part of `input_tokens`, so it is added on top of the total. It is not a
    // cache *read*, so it never populates `input_tokens_details`.
    let usage = LoopModelUsage {
        input_tokens: 1_000,
        output_tokens: 500,
        cache_read_input_tokens: 0,
        cache_creation_input_tokens: 3_000,
        ..Default::default()
    };
    let built = OpenAiResponseUsage::from_model_usage(&usage, "gpt-4o");
    assert_eq!(built.input_tokens, 4_000); // 1000 + 3000
    assert_eq!(built.total_tokens, 4_500);
    assert!(built.input_tokens_details.is_none());
}

#[test]
fn chat_usage_reports_prompt_tokens_including_cache_and_breaks_out_cached_tokens() {
    // Mirrors `response_usage_reports_total_input_including_cache_and_breaks_out_cached_tokens`
    // for the Chat Completions (prepared-turn) usage shape: `cache_read_input_tokens`
    // is a subset of `input_tokens`, so it must NOT be added on top.
    let usage = LoopModelUsage {
        input_tokens: 3_000,
        output_tokens: 500,
        cache_read_input_tokens: 2_000,
        cache_creation_input_tokens: 0,
        ..Default::default()
    };
    let built = OpenAiUsage::from_model_usage(&usage);
    assert_eq!(built.prompt_tokens, 3_000);
    assert_eq!(built.completion_tokens, 500);
    assert_eq!(built.total_tokens, 3_500);
    assert_eq!(
        built
            .prompt_tokens_details
            .expect("cached detail")
            .cached_tokens,
        2_000
    );
}

#[test]
fn chat_usage_adds_cache_creation_on_top_of_prompt_tokens() {
    // Regression for the prepared-chat lane omitting `cache_creation_input_tokens`
    // (unlike the Responses adapter's `response_usage_from_model_usage`): the
    // prompt/total totals must include cache-creation writes, not just
    // `input_tokens`. Uses the shared `total_prompt_tokens_with_cache_creation`
    // chokepoint so both OpenAI-compatible shapes stay consistent.
    let usage = LoopModelUsage {
        input_tokens: 1_000,
        output_tokens: 500,
        cache_read_input_tokens: 0,
        cache_creation_input_tokens: 3_000,
        ..Default::default()
    };
    let built = OpenAiUsage::from_model_usage(&usage);
    assert_eq!(built.prompt_tokens, 4_000); // 1000 + 3000
    assert_eq!(built.total_tokens, 4_500);
    assert!(built.prompt_tokens_details.is_none());
}

#[test]
fn response_cost_prices_input_output_and_discounts_cached_tokens() {
    // gpt-4o rates: input 0.0000025/tok, output 0.00001/tok; OpenAI cache-read
    // discount is 2x (50% off). `input_tokens` is the total (3000), of which
    // 2000 were cache reads, leaving 1000 fresh at the full rate.
    let usage = LoopModelUsage {
        input_tokens: 3_000,
        output_tokens: 500,
        cache_read_input_tokens: 2_000,
        cache_creation_input_tokens: 0,
        ..Default::default()
    };
    let cost = response_cost_from_model_usage(&usage, "gpt-4o");
    assert_eq!(cost.currency, "USD");
    // fresh input = (3000 - 2000) * 0.0000025 = 0.0025 (cache-read is NOT
    // charged again at the full rate here)
    assert_eq!(cost.input_cost_usd, "0.0025");
    // cached = 2000 * 0.0000025 / 2 = 0.0025
    assert_eq!(cost.cached_input_cost_usd, "0.0025");
    // output = 500 * 0.00001 = 0.005
    assert_eq!(cost.output_cost_usd, "0.005");
    // total = 0.0025 + 0.0025 + 0.005 = 0.01
    assert_eq!(cost.total_cost_usd, "0.01");
}

#[test]
fn response_cost_bills_cache_creation_at_full_input_rate() {
    // gpt-4o input rate 0.0000025/tok. cache_creation is a write-side count
    // billed at the full input rate on top of the fresh input; with no
    // cache_read there is no discounted portion.
    let usage = LoopModelUsage {
        input_tokens: 1_000,
        output_tokens: 0,
        cache_read_input_tokens: 0,
        cache_creation_input_tokens: 3_000,
        ..Default::default()
    };
    let cost = response_cost_from_model_usage(&usage, "gpt-4o");
    // billable input = (1000 - 0) + 3000 = 4000 → 4000 * 0.0000025 = 0.01
    assert_eq!(cost.input_cost_usd, "0.01");
    assert_eq!(cost.cached_input_cost_usd, "0");
}

#[test]
fn response_cost_applies_claude_cache_read_discount() {
    // claude-opus-4-6 input rate 0.000005/tok; the Claude cache-read discount is
    // 10x (90% off). `input_tokens` is the total (3000), of which 2000 were
    // cache reads, leaving 1000 fresh.
    let usage = LoopModelUsage {
        input_tokens: 3_000,
        output_tokens: 0,
        cache_read_input_tokens: 2_000,
        cache_creation_input_tokens: 0,
        ..Default::default()
    };
    let cost = response_cost_from_model_usage(&usage, "claude-opus-4-6");
    // fresh input = (3000 - 2000) * 0.000005 = 0.005
    assert_eq!(cost.input_cost_usd, "0.005");
    // cached = 2000 * 0.000005 / 10 = 0.001
    assert_eq!(cost.cached_input_cost_usd, "0.001");
}

#[test]
fn response_cost_falls_back_to_default_rate_for_unknown_model() {
    // Unknown models must not price at zero — the cost table default (~GPT-4o)
    // applies so a new paid model still bills.
    let usage = LoopModelUsage {
        input_tokens: 1_000,
        output_tokens: 0,
        cache_read_input_tokens: 0,
        cache_creation_input_tokens: 0,
        ..Default::default()
    };
    let cost = response_cost_from_model_usage(&usage, "some-brand-new-model-9000");
    // default input rate is 0.0000025 → 1000 * 0.0000025 = 0.0025
    assert_eq!(cost.input_cost_usd, "0.0025");
    assert_eq!(cost.cached_input_cost_usd, "0");
}
