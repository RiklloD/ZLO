//! What a computer-use Stop holds, and for whom.

use ironclaw_host_api::ids::{TenantId, ThreadId};
use ironclaw_product_contracts::computer_use::ComputerUseSession;

/// What a Stop holds: one person's session of a thread (their Stop button),
/// or the whole thread (its run was stopped).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum StopKey {
    Session(ComputerUseSession),
    Thread(TenantId, ThreadId),
}

impl StopKey {
    /// The two Stops that hold `key`.
    pub(crate) fn holding(key: &ComputerUseSession) -> [StopKey; 2] {
        [
            StopKey::Session(key.clone()),
            StopKey::Thread(key.tenant_id.clone(), key.thread_id.clone()),
        ]
    }
}
