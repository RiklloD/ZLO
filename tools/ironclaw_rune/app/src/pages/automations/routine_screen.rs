//! A routine's "Allow reading the screen (computer use)" switch: the same
//! opt-in a schedule's form has, for a trigger made in a chat. On declares
//! the attached engine's reading tools for its runs, off clears them; the
//! backend answers with the routine as stored, which is what the switch
//! shows. Only the person flips it: the model's routine tools never write
//! screen reads, and a change to a routine's prompt or schedule clears them.

use rune::{El, col, row};
use rune_kit::Kit;
use zlo_client::product_wire::RebornAutomationInfo;
use zlo_client::schedules::ComputerUseReads;

use super::form::{screen_note, stale_note};
use crate::jobs;
use crate::pages::common::{SM, label, para, switch};
use crate::state::State;

const LABEL: &str = "Allow reading the screen (computer use)";

/// The engine a routine's stored reads name when it is not the one
/// attached now (its runs cannot read until the switch goes off and on).
pub(crate) fn stale_engine(reads: &[String], offer: Option<&ComputerUseReads>) -> Option<String> {
    let engine = reads
        .first()?
        .strip_prefix("computer_use.")?
        .split_once('.')?
        .0;
    (offer.map(|o| o.engine.as_str()) != Some(engine)).then(|| engine.to_string())
}

/// The switch row under a routine card; nothing while no engine is attached
/// and the routine reads nothing (there is nothing to turn on or off).
pub(super) fn screen_line(s: &State, k: &Kit, a: &RebornAutomationInfo) -> Option<El> {
    let this = &s.pages.automations;
    let offer = this.computer_use.as_ref();
    let on = !a.computer_use_reads.is_empty();
    if offer.is_none() && !on {
        return None;
    }
    let id = a.automation_id.clone();
    let busy = this.busy.contains(&id);
    let toggle = switch(k, on, busy, LABEL, move |s: &mut State| {
        set(s, id.clone(), !on)
    });
    let note = match stale_engine(&a.computer_use_reads, offer) {
        Some(stored) => stale_note(&stored, offer.map(|o| o.engine.as_str())),
        None => screen_note(offer.map(|o| o.engine.as_str()), on),
    };
    let muted = s.palette.text_muted;
    Some(
        row()
            .key(format!("screen-{}", a.automation_id))
            .gap(8.)
            .items_start()
            .child(col().child(toggle))
            .child(
                col()
                    .gap(2.)
                    .grow(1.0)
                    .min_w(0.)
                    .child(label(LABEL, SM, 400., s.palette.text))
                    .child(para(note, SM, muted)),
            ),
    )
}

fn set(s: &mut State, id: String, enabled: bool) {
    let this = &mut s.pages.automations;
    if !this.busy.insert(id.clone()) {
        return;
    }
    let job_id = id.clone();
    jobs::run(
        s,
        "automations",
        move |c| async move { c.set_automation_screen_reads(&job_id, enabled).await },
        move |s, result, tx| {
            tx.animated();
            let this = &mut s.pages.automations;
            this.busy.remove(&id);
            match result {
                Ok(resp) => {
                    if let Some(updated) = resp.automation
                        && let Some(row) = this.items.iter_mut().find(|a| a.automation_id == id)
                    {
                        *row = updated;
                    }
                    this.error = None;
                }
                Err(e) => this.error = Some(e.to_string()),
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(engine: &str) -> ComputerUseReads {
        ComputerUseReads {
            engine: engine.to_string(),
            reads: vec![format!("computer_use.{engine}.get_window_state")],
        }
    }

    #[test]
    fn a_declaration_for_another_engine_is_stale() {
        let reads = vec!["computer_use.cua-driver.get_window_state".to_string()];
        assert_eq!(stale_engine(&reads, Some(&offer("cua-driver"))), None);
        assert_eq!(
            stale_engine(&reads, Some(&offer("open-computer-use"))),
            Some("cua-driver".to_string())
        );
        assert_eq!(stale_engine(&reads, None), Some("cua-driver".to_string()));
        assert_eq!(
            stale_engine(&[], None),
            None,
            "nothing declared, nothing stale"
        );
    }
}
