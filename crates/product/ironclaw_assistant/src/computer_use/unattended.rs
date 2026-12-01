//! Which computer-use tools a run nobody started by hand may declare: the
//! reading tools ([`ComputerUseToolEffect::Read`]) of the engine attached
//! now, by capability id (`computer_use.<engine>.<tool>`). Acting tools are
//! never admitted to such a run, declared or not, so declaring one is
//! refused outright rather than stored to be silently dropped.
//!
//! One check for every way a declaration is made: a trigger's
//! `allowed_capability_ids` or `computer_use_reads` (composition's trigger
//! preflight; the model's `builtin.trigger_create` refuses screen reads
//! before it), and an orchestrator schedule's `computer_use_reads` (set only
//! by the person on the Automations page, through [`ComputerUseReadCheck`]). The same check runs again when such a run
//! starts, so an engine switched or removed since makes it fail clearly
//! instead of running blind: ids never carry over to another engine, whose
//! tool of the same name may act, and whose approvals and settings differ.

use std::sync::Arc;

use ironclaw_orchestrator::schedule_reads::{DeclaredReadCheck, ReadOffer};
use ironclaw_product_contracts::computer_use::{
    COMPUTER_USE_CAPABILITY_PREFIX, ComputerUseSessions, ComputerUseToolSpec,
};

use super::capability_id;

/// Whether `id` names a computer-use tool at all.
pub fn is_computer_use_id(id: &str) -> bool {
    id.starts_with(COMPUTER_USE_CAPABILITY_PREFIX)
}

/// The capability ids of the reading tools in `tools` (one engine's catalog).
pub fn read_ids(tools: &[ComputerUseToolSpec]) -> Vec<String> {
    tools
        .iter()
        .filter(|tool| tool.reads_only())
        .map(capability_id)
        .collect()
}

/// `Ok` when every computer-use id in `ids` is a reading tool of the engine
/// whose catalog is `tools`; ids that are not computer-use ids are left to
/// their own checks. Otherwise one sentence for the person or the model:
/// which id fails, and what may be declared instead.
pub fn check_unattended_reads<'a>(
    tools: &[ComputerUseToolSpec],
    ids: impl IntoIterator<Item = &'a str>,
) -> Result<(), String> {
    for id in ids.into_iter().filter(|id| is_computer_use_id(id)) {
        let Some(attached) = tools.first() else {
            return Err(format!(
                "{id} cannot be used: no computer-use engine is attached on this computer. \
                 Install one in Settings → Plugins → Computer Use first."
            ));
        };
        match tools.iter().find(|tool| capability_id(tool) == id) {
            Some(tool) if tool.reads_only() => {}
            Some(tool) => {
                return Err(format!(
                    "{id} acts on the screen ({} clicks, types or changes something). A run \
                     nobody started can only read the screen; declare reading tools only: {}.",
                    tool.name,
                    offered(tools)
                ));
            }
            None => {
                let engine = attached.engine.as_deref().unwrap_or("unknown");
                let other_engine = !id
                    .strip_prefix(COMPUTER_USE_CAPABILITY_PREFIX)
                    .is_some_and(|rest| rest.starts_with(&format!("{engine}.")));
                return Err(if other_engine {
                    format!(
                        "{id} belongs to another computer-use engine; the one attached now is \
                         {engine}. Declare its reading tools instead: {}.",
                        offered(tools)
                    )
                } else {
                    format!(
                        "{id} is not a tool of the attached computer-use engine ({engine}). \
                         Its reading tools are: {}.",
                        offered(tools)
                    )
                });
            }
        }
    }
    Ok(())
}

fn offered(tools: &[ComputerUseToolSpec]) -> String {
    let ids = read_ids(tools);
    if ids.is_empty() {
        "none (this engine offers no reading tools)".to_string()
    } else {
        ids.join(", ")
    }
}

/// A schedule's declared reads, checked against this host's attached engine.
pub struct ComputerUseReadCheck(Arc<dyn ComputerUseSessions>);

impl ComputerUseReadCheck {
    pub fn new(sessions: Arc<impl ComputerUseSessions + 'static>) -> Self {
        Self(sessions)
    }
}

impl DeclaredReadCheck for ComputerUseReadCheck {
    fn offer(&self) -> Option<ReadOffer> {
        let tools = self.0.tools();
        let engine = tools.first()?.engine.clone()?;
        Some(ReadOffer {
            engine,
            reads: read_ids(&tools),
        })
    }

    fn check(&self, ids: &[String]) -> Result<(), String> {
        if let Some(id) = ids.iter().find(|id| !is_computer_use_id(id)) {
            return Err(format!(
                "{id} is not a computer-use tool; computer_use_reads lists computer_use.<engine>.<tool> ids"
            ));
        }
        check_unattended_reads(&self.0.tools(), ids.iter().map(String::as_str))
    }
}

#[cfg(test)]
mod tests {
    use ironclaw_product_contracts::computer_use::ComputerUseToolEffect;
    use serde_json::json;

    use super::*;

    fn tool(name: &str, effect: ComputerUseToolEffect) -> ComputerUseToolSpec {
        let mut spec: ComputerUseToolSpec = serde_json::from_value(json!({
            "name": name, "description": name, "inputSchema": {"type": "object"},
            "engine": "cua-driver",
        }))
        .unwrap();
        spec.effect = effect;
        spec
    }

    #[test]
    fn only_reading_tools_of_the_attached_engine_pass() {
        let tools = [
            tool("get_window_state", ComputerUseToolEffect::Read),
            tool("click", ComputerUseToolEffect::Act),
        ];
        assert_eq!(
            read_ids(&tools),
            vec!["computer_use.cua-driver.get_window_state".to_string()]
        );
        let ok = ["computer_use.cua-driver.get_window_state", "builtin.http"];
        assert_eq!(check_unattended_reads(&tools, ok), Ok(()));

        let act = check_unattended_reads(&tools, ["computer_use.cua-driver.click"]).unwrap_err();
        assert!(act.contains("acts on the screen"), "{act}");
        assert!(
            act.contains("computer_use.cua-driver.get_window_state"),
            "{act}"
        );

        let other =
            check_unattended_reads(&tools, ["computer_use.open-computer-use.get_app_state"])
                .unwrap_err();
        assert!(other.contains("another computer-use engine"), "{other}");

        let unknown = check_unattended_reads(&tools, ["computer_use.cua-driver.nope"]).unwrap_err();
        assert!(unknown.contains("not a tool of the attached"), "{unknown}");

        let none =
            check_unattended_reads(&[], ["computer_use.cua-driver.get_window_state"]).unwrap_err();
        assert!(none.contains("Settings → Plugins"), "{none}");
        assert_eq!(check_unattended_reads(&[], ["builtin.http"]), Ok(()));
    }
}
