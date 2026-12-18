//! Ephemeral UX marks on Mission Control attention items (`orch_attention_marks`).
//!
//! The attention queue itself is derived on read from the five live gate stores
//! (never mirrored here). This table stores ONLY what cannot be derived:
//! when the person saw an item (`seen_at`, which stops the amber ping) and when
//! Nova escalated/nudged them about it (`nudged_at`). Rows for closed gates are
//! harmless and kept.

use std::collections::HashMap;

use ironclaw_product_contracts::mission::{AttentionKind, AttentionMarkAction};
use libsql::Value;

use crate::error::OrchestratorError;
use crate::model::Millis;
use crate::profiles::ProfileOwner;
use crate::store::{Cols, Store, s};

type Result<T> = std::result::Result<T, OrchestratorError>;

pub(crate) const ATTENTION_MARKS_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS orch_attention_marks (
  tenant_id TEXT NOT NULL,
  user_id TEXT NOT NULL,
  kind TEXT NOT NULL,
  source_ref TEXT NOT NULL,
  seen_at INTEGER,
  nudged_at INTEGER,
  PRIMARY KEY (tenant_id, user_id, kind, source_ref)
);
"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttentionMark {
    pub kind: AttentionKind,
    pub source_ref: String,
    pub seen_at: Option<Millis>,
    pub nudged_at: Option<Millis>,
}

fn parse_kind(raw: &str) -> Result<AttentionKind> {
    match raw {
        "approval" => Ok(AttentionKind::Approval),
        "cli_approval" => Ok(AttentionKind::CliApproval),
        "sign_in" => Ok(AttentionKind::SignIn),
        "question" => Ok(AttentionKind::Question),
        "secret" => Ok(AttentionKind::Secret),
        "link_computer" => Ok(AttentionKind::LinkComputer),
        "check_failed" => Ok(AttentionKind::CheckFailed),
        "broken" => Ok(AttentionKind::Broken),
        other => Err(OrchestratorError::Corrupt(format!(
            "unknown attention kind {other:?}"
        ))),
    }
}

impl Store {
    /// Record `seen_at` or `nudged_at` for an attention item. First timestamp
    /// is preserved on repeated marks.
    pub async fn mark_attention(
        &self,
        owner: &ProfileOwner,
        kind: AttentionKind,
        source_ref: &str,
        action: AttentionMarkAction,
        now: Millis,
    ) -> Result<()> {
        let (seen, nudged) = match action {
            AttentionMarkAction::Seen => (Value::Integer(now), Value::Null),
            AttentionMarkAction::Nudged => (Value::Null, Value::Integer(now)),
        };
        self.exec(
            "INSERT INTO orch_attention_marks \
             (tenant_id, user_id, kind, source_ref, seen_at, nudged_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT(tenant_id, user_id, kind, source_ref) DO UPDATE SET \
               seen_at = COALESCE(orch_attention_marks.seen_at, excluded.seen_at), \
               nudged_at = COALESCE(orch_attention_marks.nudged_at, excluded.nudged_at)",
            vec![
                s(owner.tenant_id.as_str()),
                s(owner.user_id.as_str()),
                s(kind.as_str()),
                s(source_ref),
                seen,
                nudged,
            ],
        )
        .await?;
        Ok(())
    }

    /// All attention marks for `owner`, keyed by `(kind, source_ref)`.
    pub async fn attention_marks_for_owner(
        &self,
        owner: &ProfileOwner,
    ) -> Result<HashMap<(AttentionKind, String), AttentionMark>> {
        let rows = self
            .rows(
                "SELECT kind, source_ref, seen_at, nudged_at \
                 FROM orch_attention_marks \
                 WHERE tenant_id = ?1 AND user_id = ?2",
                vec![s(owner.tenant_id.as_str()), s(owner.user_id.as_str())],
                |r| {
                    let mut c = Cols::new(r);
                    Ok(AttentionMark {
                        kind: parse_kind(&c.text()?)?,
                        source_ref: c.text()?,
                        seen_at: c.oint()?,
                        nudged_at: c.oint()?,
                    })
                },
            )
            .await?;
        Ok(rows
            .into_iter()
            .map(|m| ((m.kind, m.source_ref.clone()), m))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use ironclaw_host_api::ids::{TenantId, UserId};

    use super::*;
    use crate::tests::harness;

    #[tokio::test]
    async fn attention_marks_preserve_first_seen_and_nudged_timestamps() {
        let h = harness().await;
        let store = h.engine.store();
        let owner = ProfileOwner {
            tenant_id: TenantId::new("t1").unwrap(),
            user_id: UserId::new("u1").unwrap(),
        };

        store
            .mark_attention(
                &owner,
                AttentionKind::Question,
                "call-1",
                AttentionMarkAction::Seen,
                1_000,
            )
            .await
            .unwrap();
        store
            .mark_attention(
                &owner,
                AttentionKind::Question,
                "call-1",
                AttentionMarkAction::Seen,
                2_000,
            )
            .await
            .unwrap();
        store
            .mark_attention(
                &owner,
                AttentionKind::Question,
                "call-1",
                AttentionMarkAction::Nudged,
                3_000,
            )
            .await
            .unwrap();

        let marks = store.attention_marks_for_owner(&owner).await.unwrap();
        let mark = marks
            .get(&(AttentionKind::Question, "call-1".into()))
            .unwrap();
        assert_eq!(mark.seen_at, Some(1_000));
        assert_eq!(mark.nudged_at, Some(3_000));
    }
}
