//! Asking the person's open app for its preferences
//! (`ironclaw_product_contracts::app_settings`): the question goes out as a
//! mission hint, the answer comes back through a command of its own.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use ironclaw_host_api::ids::{TenantId, UserId};
use ironclaw_product_contracts::app_settings::{
    AppSettingChange, AppSettingsAnswer, AppSettingsAsk,
};
use ironclaw_product_contracts::surface::{ProductSurfaceCaller, ProductSurfaceError};
use tokio::sync::{Mutex, oneshot};

use crate::mission_hints::MissionHintBus;

/// How long the app has to answer. It is on the other end of an open stream;
/// one that says nothing by then is older, asleep or no desktop app at all.
const ANSWER_WAIT: Duration = Duration::from_secs(3);
/// Most preferences taken from one answer.
const MOST_SETTINGS: usize = 200;

struct Waiting {
    who: (TenantId, UserId),
    answer: oneshot::Sender<AppSettingsAnswer>,
}

/// The questions that wait for the app.
#[derive(Clone, Default)]
pub(crate) struct AppAsks {
    waiting: Arc<StdMutex<HashMap<String, Waiting>>>,
    /// One question at a time: the stream puts what comes within a moment
    /// into one frame, which has room for one.
    turn: Arc<Mutex<()>>,
}

impl std::fmt::Debug for AppAsks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppAsks").finish_non_exhaustive()
    }
}

impl AppAsks {
    fn waiting(&self) -> std::sync::MutexGuard<'_, HashMap<String, Waiting>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Takes a question back when nobody waits for it any more.
struct Asked<'a>(&'a AppAsks, String);

impl Drop for Asked<'_> {
    fn drop(&mut self) {
        self.0.waiting().remove(&self.1);
    }
}

impl MissionHintBus {
    /// Ask `caller`'s open app, and wait a moment for its answer.
    pub async fn ask_app(
        &self,
        caller: &ProductSurfaceCaller,
        change: Option<AppSettingChange>,
    ) -> Result<AppSettingsAnswer, ProductSurfaceError> {
        let asks = self.app_asks();
        let _turn = asks.turn.lock().await;
        if !self.is_watched() {
            return Err(ProductSurfaceError::service_unavailable(true));
        }
        let ask_id = uuid::Uuid::new_v4().to_string();
        let (answer, answered) = oneshot::channel();
        let who = (caller.tenant_id.clone(), caller.user_id.clone());
        asks.waiting()
            .insert(ask_id.clone(), Waiting { who, answer });
        let _asked = Asked(asks, ask_id.clone());
        self.notify_app_settings(caller, AppSettingsAsk { ask_id, change });
        match tokio::time::timeout(ANSWER_WAIT, answered).await {
            Ok(Ok(answer)) => Ok(answer),
            Ok(Err(_)) | Err(_) => {
                tracing::debug!("the app did not answer about its settings");
                Err(ProductSurfaceError::service_unavailable(true))
            }
        }
    }

    /// `caller`'s app answered. One nobody waits for (it came too late, or a
    /// second app answered as well) changes nothing.
    pub fn app_answered(&self, caller: &ProductSurfaceCaller, mut answer: AppSettingsAnswer) {
        let mut waiting = self.app_asks().waiting();
        let theirs = waiting
            .get(&answer.ask_id)
            .is_some_and(|w| w.who.0 == caller.tenant_id && w.who.1 == caller.user_id);
        if !theirs {
            return;
        }
        answer.settings.truncate(MOST_SETTINGS);
        if let Some(waiting) = waiting.remove(&answer.ask_id)
            && waiting.answer.send(answer).is_err()
        {
            tracing::debug!("the app answered as the question was given up");
        }
    }
}
