//! Where a profile stands: what the note is written from, and where it shows.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ironclaw_host_api::ids::ThreadId;
use ironclaw_orchestrator::dates::Dated;
use ironclaw_orchestrator::decisions::DecisionRecord;
use ironclaw_orchestrator::handoff::{HANDOFF_SEP, strip_context};
use ironclaw_orchestrator::model::{ProfileId, now_ms};
use ironclaw_orchestrator::outcomes::OutcomeRecord;
use ironclaw_orchestrator::profiles::ProfileOwner;
use ironclaw_product_contracts::mission::OutcomeSource;
use ironclaw_product_contracts::profiles::ProfileSettings;
use ironclaw_product_contracts::surface::{
    ProductSurface, ProductSurfaceCaller, ProductSurfaceError, ProductSurfaceInvokeRequest,
    ProductSurfaceInvokeResponse, ProductSurfaceQueryPage, ProductSurfaceQueryRequest,
    ProductSurfaceStreamRequest, ProductSurfaceStreamResponse,
};
use ironclaw_product_contracts::task_models::{TASK_COMPLETE_COMMAND_ID, TaskCompletionRequest};
use serde_json::json;

use super::ahead;
use super::mission_tests::{query_map, scope, setup};
use super::standing::{Standings, hand_over};
use super::surface::OrchestratedProductSurface;

/// The surface with a background model that answers `answer`.
struct WithModel {
    inner: Arc<OrchestratedProductSurface>,
    answer: Mutex<Option<String>>,
    asked: Mutex<Vec<String>>,
}

#[async_trait]
impl ProductSurface for WithModel {
    async fn invoke(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceInvokeRequest,
    ) -> Result<ProductSurfaceInvokeResponse, ProductSurfaceError> {
        if request.operation_id.as_str() != TASK_COMPLETE_COMMAND_ID {
            return self.inner.invoke(caller, request).await;
        }
        let ask: TaskCompletionRequest = serde_json::from_value(request.input).unwrap();
        self.asked.lock().unwrap().push(ask.prompt);
        let text = self.answer.lock().unwrap().clone();
        Ok(ProductSurfaceInvokeResponse {
            output: json!({ "text": text }),
        })
    }

    async fn query(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceQueryRequest,
    ) -> Result<ProductSurfaceQueryPage, ProductSurfaceError> {
        self.inner.query(caller, request).await
    }

    async fn stream_events(
        &self,
        caller: ProductSurfaceCaller,
        request: ProductSurfaceStreamRequest,
    ) -> Result<ProductSurfaceStreamResponse, ProductSurfaceError> {
        self.inner.stream_events(caller, request).await
    }
}

#[tokio::test]
async fn a_profile_says_where_it_stands_from_what_came_of_its_work() {
    let (_dir, _db, engine, _catalog, hints, surface) = setup().await;
    let store = engine.store();
    let owner = ProfileOwner::from(&scope());
    let thesis = ProfileId::new("thesis").unwrap();
    let settings = ProfileSettings {
        display_name: "Thesis".into(),
        about: Some("Energy in older buildings".into()),
        ..ProfileSettings::default()
    };
    store
        .create_profile(&owner, &thesis, &settings)
        .await
        .unwrap();
    for (id, text) in [("draft", "Chapter 3 is drafted."), ("data", "")] {
        let id = ThreadId::new(id).unwrap();
        engine.ensure_thread(&id, &scope(), None).await.unwrap();
        store.set_thread_profile(&id, &thesis).await.unwrap();
        if text.is_empty() {
            store
                .set_turn_running(&id, Some("r2"), now_ms())
                .await
                .unwrap();
            continue;
        }
        let outcome = OutcomeRecord {
            thread_id: id,
            run_id: "r1".into(),
            text: text.into(),
            source: OutcomeSource::TaskModel,
            created_at: now_ms(),
            made: None,
            changed: None,
            next: Vec::new(),
        };
        assert!(store.record_outcome(&outcome).await.unwrap());
    }

    let citation = DecisionRecord {
        id: 0,
        thread_id: ThreadId::new("draft").unwrap(),
        question: "Which citation style?".into(),
        answer: "APA 7".into(),
        decided_at: now_ms(),
    };
    store.record_decision("gate", &citation).await.unwrap();

    // Far enough ahead to stay so.
    let day = ahead::kept(ahead::today() + chrono::Days::new(40));
    let exam = Dated::new(&day, "Defence, 14:00").unwrap();
    let draft = store.thread(&citation.thread_id).await.unwrap().unwrap();
    let named = day.rsplit('-').next().unwrap();
    let said = format!("The defence is on the {named}. of that month, at 14:00.");
    for said in ["No day in here.", &said] {
        ahead::note(&engine, &draft, std::slice::from_ref(&exam), (None, said)).await;
    }

    let surface = Arc::new(surface);
    let model = Arc::new(WithModel {
        inner: Arc::clone(&surface),
        answer: Mutex::new(None),
        asked: Mutex::default(),
    });
    let shared: Arc<dyn ProductSurface> = model.clone();
    let notes = Standings::new(
        Arc::downgrade(&engine),
        Arc::downgrade(&shared),
        Some(hints),
    );
    // No model for it: nothing is said, and nothing made up.
    assert!(!notes.write(&owner, &thesis).await.unwrap());
    assert_eq!(
        query_map(&surface)
            .await
            .profiles
            .iter()
            .filter(|p| p.standing.is_some())
            .count(),
        0
    );

    let answer = "Stands: Chapter 3 is drafted; the data is being checked.\nNext: Draw the figures";
    *model.answer.lock().unwrap() = Some(answer.into());
    assert_eq!(notes.fill_in().await, 1);
    let asked = model.asked.lock().unwrap().last().cloned().unwrap();
    for part in [
        "Thesis: Energy in older buildings",
        "Chapter 3 is drafted.",
        "Under way now",
        "Which citation style? APA 7",
        "in 5 weeks): Defence, 14:00",
        "<today>",
    ] {
        assert!(asked.contains(part), "{part} in {asked}");
    }
    let map = query_map(&surface).await;
    let seat = map
        .profiles
        .iter()
        .find(|p| p.profile_id == "thesis")
        .unwrap();
    let stands = seat.standing.clone().unwrap();
    assert_eq!(
        stands.text,
        "Chapter 3 is drafted; the data is being checked."
    );
    assert_eq!(stands.next, ["Draw the figures"]);
    assert_eq!(seat.dates.len(), 1);
    assert_eq!(seat.dates[0].what, "Defence, 14:00");
    assert_eq!(seat.dates[0].thread_id.as_deref(), Some("draft"));
    assert_eq!(notes.fill_in().await, 0, "it is not behind any more");

    // Work that begins there is told, once, and nobody is shown it as the
    // person's words.
    let (figures, tax) = (ThreadId::new("figures"), ThreadId::new("tax"));
    for (id, on, told) in [(figures.unwrap(), "thesis", 1), (tax.unwrap(), "tax", 0)] {
        engine.ensure_thread(&id, &scope(), None).await.unwrap();
        for _ in 0..2 {
            hand_over(&engine, &owner, &id, on).await;
        }
        let waiting = store.pending_next_message(&id).await.unwrap();
        assert_eq!(waiting.len(), told, "{on}");
        for note in waiting.iter().filter_map(|t| t.handoff.as_deref()) {
            assert!(note.contains("the data is being checked."), "{note}");
            assert!(note.contains("- Which citation style? APA 7 ("), "{note}");
            assert!(note.contains(&format!("- {day} (")), "{note}");
            let whole = format!("{note}{HANDOFF_SEP}Draw the figures.");
            assert_eq!(strip_context(&whole), Some("Draw the figures."));
        }
    }

    // The note before is what the next one starts from.
    assert!(notes.write(&owner, &thesis).await.unwrap());
    let asked = model.asked.lock().unwrap().last().cloned().unwrap();
    assert!(
        asked.contains("<note_before") && asked.contains("being checked."),
        "{asked}"
    );
}
