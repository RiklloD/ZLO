//! Scenario: memory's embedding calls are charged to the caller's usage
//! budget, a cached query embedding is not charged twice, and once the budget
//! is exhausted memory keeps working in a visibly reduced mode — a write is
//! stored in full (searchable by keyword) and a search runs full text only,
//! both successes carrying the model-visible `degraded` note
//! (`MemoryDegradation::EmbeddingBudgetExhausted`) — with no further provider
//! call.
//!
//! Production-shaped chain, reached only through the model-visible memory
//! tools: the native provider on libSQL → composition's real memory-embedder
//! adapter → `ironclaw_loop_host::BudgetedEmbeddingProvider` (the decorator
//! `[embeddings]` builds) over a resource governor → the deterministic
//! `ConceptEmbeddings` double at the provider seam. The runtime-level binding
//! of the budget to the model-call accountant is proven separately
//! (`openai_compat_embeddings::budgeted_embeddings_are_charged_and_refused_with_429_when_exhausted`).

use std::sync::{Arc, Mutex};

use super::reborn_support::group::{HarnessResult, RebornIntegrationGroup};
use super::reborn_support::reply::RebornScriptedReply;
use async_trait::async_trait;
use ironclaw_host_api::resource::ResourceScope;
use ironclaw_host_runtime::{MEMORY_SEARCH_CAPABILITY_ID, MEMORY_WRITE_CAPABILITY_ID};
use ironclaw_llm::embeddings::{
    EmbeddingError, EmbeddingLimits, EmbeddingProvider, EmbeddingRequest, EmbeddingResponse,
};
use ironclaw_llm::testing::embeddings::ConceptEmbeddings;
use ironclaw_loop_host::{
    BudgetSeedingPolicy, BudgetedEmbeddingProvider, EmbeddingBudget, EmbeddingBudgetSlot,
};
use ironclaw_resources::{
    BudgetPeriod, BudgetThresholds, InMemoryResourceGovernor, ResourceAccount, ResourceGovernor,
    ResourceLimits,
};
use rust_decimal::Decimal;
use serde_json::{Value, json};

const FACT: &str = "remember that my car is painted teal-quokka-9";
const MEANING_QUERY: &str = "is my automobile";
const LATE_FACT: &str = "the spare key is under the blue-otter-4 flowerpot";

/// The provider seam: records every call's scope and the tokens it reported
/// (`ConceptEmbeddings` reports one token per whitespace word), which is what
/// the budget must have settled.
struct RecordingProvider {
    inner: ConceptEmbeddings,
    calls: Mutex<Vec<(ResourceScope, u64)>>,
}

impl RecordingProvider {
    fn calls(&self) -> Vec<(ResourceScope, u64)> {
        self.calls.lock().expect("calls").clone()
    }

    fn texts(&self) -> Vec<Vec<String>> {
        self.inner.calls()
    }
}

#[async_trait]
impl EmbeddingProvider for RecordingProvider {
    fn model_name(&self) -> &str {
        self.inner.model_name()
    }

    fn dimension(&self) -> u32 {
        self.inner.dimension()
    }

    fn limits(&self) -> EmbeddingLimits {
        self.inner.limits()
    }

    fn fingerprint(&self) -> String {
        self.inner.fingerprint()
    }

    async fn embed(&self, request: EmbeddingRequest) -> Result<EmbeddingResponse, EmbeddingError> {
        let scope = request.scope.clone();
        let response = self.inner.embed(request).await?;
        self.calls
            .lock()
            .expect("calls")
            .push((scope, response.usage.prompt_tokens));
        Ok(response)
    }
}

pub async fn run() -> HarnessResult<()> {
    let recorder = Arc::new(RecordingProvider {
        inner: ConceptEmbeddings::new(16).with_concept(["car", "automobile"]),
        calls: Mutex::new(Vec::new()),
    });
    let governor = Arc::new(InMemoryResourceGovernor::new());
    let budget = EmbeddingBudgetSlot::default();
    // Fresh accounts are seeded with a $1 user cap on first touch, the way
    // the model-call accountant's seeding does it.
    budget.bind(EmbeddingBudget::standalone(
        Arc::clone(&governor) as Arc<dyn ResourceGovernor>,
        Some(BudgetSeedingPolicy::new(
            Decimal::ONE,
            Decimal::ZERO,
            BudgetPeriod::Rolling24h,
            BudgetThresholds::default(),
        )),
        Decimal::ONE,
    ));
    // $0.001 per token.
    let usd_per_token = Decimal::new(1, 3);
    let provider = Arc::new(BudgetedEmbeddingProvider::new(
        Arc::clone(&recorder) as Arc<dyn EmbeddingProvider>,
        budget,
        usd_per_token,
    ));
    let group = RebornIntegrationGroup::builder()
        .builtin_tools_with_semantic_memory_libsql(provider)
        .await?;

    // 1. Budget room: the write's chunk and the meaning query are embedded and
    //    each call is settled at the tokens the provider reported.
    let written = write(&group, "conv-budget-writer", FACT).await?;
    if written.get("degraded").is_some() {
        return Err(format!("a write within budget is not degraded: {written}").into());
    }
    let hits = search(&group, "conv-budget-meaning", MEANING_QUERY).await?;
    if find(&hits, "teal-quokka-9").is_none() || hits.get("degraded").is_some() {
        return Err(format!("within budget the fact is found by meaning: {hits}").into());
    }
    let calls = recorder.calls();
    let Some((scope, _)) = calls.first() else {
        return Err("no embedding call reached the provider".into());
    };
    let account = ResourceAccount::user(scope.tenant_id.clone(), scope.user_id.clone());
    let reported: u64 = calls.iter().map(|(_, tokens)| tokens).sum();
    let spent = governor.usage_for(&account);
    if spent.input_tokens != reported || spent.usd != Decimal::from(reported) * usd_per_token {
        return Err(format!(
            "every call is charged its reported tokens once: spent {spent:?}, reported {reported} over {} calls",
            calls.len()
        )
        .into());
    }

    // 2. The same query again, within the reuse window: the cached query
    //    embedding answers, nothing reaches the provider, nothing is charged.
    let query_calls = |texts: &[Vec<String>]| {
        texts
            .iter()
            .filter(|batch| batch.iter().any(|text| text == MEANING_QUERY))
            .count()
    };
    let before = recorder.calls().len();
    let hits = search(&group, "conv-budget-cached", MEANING_QUERY).await?;
    if find(&hits, "teal-quokka-9").is_none() {
        return Err(format!("the cached query vector still finds by meaning: {hits}").into());
    }
    if query_calls(&recorder.texts()) != 1 {
        return Err(format!(
            "the repeated query must reuse its embedding: {:?}",
            recorder.texts()
        )
        .into());
    }
    let spent_after_cached = governor.usage_for(&account);
    let reported_after: u64 = recorder.calls().iter().map(|(_, tokens)| tokens).sum();
    if spent_after_cached.input_tokens != reported_after {
        return Err(format!(
            "a cached reply is not charged: spent {spent_after_cached:?}, reported {reported_after} ({} new calls)",
            recorder.calls().len() - before
        )
        .into());
    }

    // 3. The budget runs out: cap the account at what it already spent,
    //    keeping the seeded period (a period change would reset the ledger).
    let seeded = governor
        .account_snapshot(&account)?
        .and_then(|snapshot| snapshot.limits)
        .ok_or("the account was seeded on first touch")?;
    governor.set_limit(
        account.clone(),
        ResourceLimits {
            max_usd: Some(spent_after_cached.usd),
            ..seeded
        },
    )?;
    let calls_at_cap = recorder.calls().len();

    let write = write(&group, "conv-budget-late-writer", LATE_FACT).await?;
    if write["status"] != json!("written")
        || write["degraded"]["reason"] != json!("embedding_budget_exhausted")
    {
        return Err(
            format!("an over-budget write is stored, and says it degraded: {write}").into(),
        );
    }
    let hits = search(&group, "conv-budget-keyword", "blue-otter-4 flowerpot").await?;
    if find(&hits, "blue-otter-4").is_none() {
        return Err(format!("the over-budget write is searchable by keyword: {hits}").into());
    }
    if hits["degraded"]["reason"] != json!("embedding_budget_exhausted") {
        return Err(format!("an over-budget search says it ran full text only: {hits}").into());
    }
    let hits = search(&group, "conv-budget-meaning-late", "my automobile colour").await?;
    if find(&hits, "teal-quokka-9").is_some() {
        return Err(format!("an over-budget search does not match by meaning: {hits}").into());
    }
    if recorder.calls().len() != calls_at_cap {
        return Err("an exhausted budget refuses before the provider".into());
    }
    if governor.usage_for(&account) != spent_after_cached {
        return Err("refused calls charge nothing".into());
    }
    Ok(())
}

async fn write(
    group: &RebornIntegrationGroup,
    conversation: &str,
    content: &str,
) -> HarnessResult<Value> {
    let writer = group
        .thread(conversation)
        .script([
            RebornScriptedReply::tool_call(
                MEMORY_WRITE_CAPABILITY_ID,
                json!({"target": format!("notes/{conversation}.md"), "content": content, "append": false}),
            ),
            RebornScriptedReply::text("saved"),
        ])
        .build()
        .await?;
    writer.submit_turn("save this").await?;
    writer
        .assert_tool_invoked(MEMORY_WRITE_CAPABILITY_ID)
        .await?;
    writer.tool_result_output(MEMORY_WRITE_CAPABILITY_ID).await
}

async fn search(
    group: &RebornIntegrationGroup,
    conversation: &str,
    query: &str,
) -> HarnessResult<Value> {
    let searcher = group
        .thread(conversation)
        .script([
            RebornScriptedReply::tool_call(
                MEMORY_SEARCH_CAPABILITY_ID,
                json!({"query": query, "limit": 5}),
            ),
            RebornScriptedReply::text("searched"),
        ])
        .build()
        .await?;
    searcher.submit_turn("look it up").await?;
    searcher
        .assert_tool_invoked(MEMORY_SEARCH_CAPABILITY_ID)
        .await?;
    searcher
        .tool_result_output(MEMORY_SEARCH_CAPABILITY_ID)
        .await
}

fn find<'a>(output: &'a Value, marker: &str) -> Option<&'a Value> {
    output["results"].as_array()?.iter().find(|result| {
        result["content"]
            .as_str()
            .is_some_and(|content| content.contains(marker))
    })
}
