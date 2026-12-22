//! The first evening: setting ZLO up on the pane beside the garden it is
//! for. The steps are setup's own (`crate::onboarding`); here they stand on
//! the glass everything else is read on, and Nova says what each is about.

use rune::{col, row, text};
use rune_kit::Kit;

use super::optics;
use super::pane::{self, Face, GUTTER};
use crate::onboarding::{self, Step};
use crate::state::{Page, State};

/// Setup is on, and the garden is where the person is.
pub(super) fn here(s: &State) -> bool {
    s.page == Page::Mission && onboarding::wizard_shown(s)
}

/// It is what stands on the pane, and nothing opened over it.
pub(super) fn in_front(s: &State) -> bool {
    here(s) && s.mission.sheet.is_none() && s.mission.ledger.is_none()
}

/// What Nova says beside the step.
pub(super) fn word(s: &State) -> &'static str {
    match s.onboarding.step {
        Step::Connect => "This is where your agents live. First, the computer they will work on.",
        Step::Agents if onboarding::thinks(s) => "They can think now. Add another, or go on.",
        Step::Agents => "Every planet here is an agent. This is what they think with.",
        Step::Memory => "What one of them learns should stay. This is where.",
        Step::Projects if onboarding::nothing_to_import(s) => {
            "Nothing to bring along: it starts here."
        }
        Step::Projects => "And this is what you already have going.",
    }
}

pub(super) fn view(s: &State, k: &Kit) -> Option<Face> {
    if !here(s) {
        return None;
    }
    let p = &s.palette;
    let (steps, actions) = onboarding::step(s, k, GUTTER);
    // Over a small window's whole garden, its foot is the window's.
    let tall = pane::covers(s);
    let steps = if tall { steps.grow(1.) } else { steps };
    let head = pane::head(
        text("Setting up ZLO")
            .key("mc-setup-head")
            .font(optics::word())
            .color(p.text_muted),
        pane::sign_button(s, "mc-setup-close", &crate::icons::CLOSE, "Not now").on_press(
            |s: &mut State, tx: &mut rune::Tx| {
                tx.animated();
                onboarding::close(s);
            },
        ),
    );
    Some(Face {
        key: "setup".into(),
        tall,
        body: col()
            .key("mc-setup")
            .role("group")
            .label("Set up ZLO")
            .w_full()
            .shrink()
            .min_h(0.)
            .child(
                col()
                    .w_full()
                    .px(GUTTER)
                    .pt(18.)
                    .gap(16.)
                    .child(head)
                    .child(onboarding::stepper(s)),
            )
            .child(steps)
            .child(
                row()
                    .key("mc-setup-foot")
                    .w_full()
                    .px(GUTTER)
                    .pt(10.)
                    .pb(20.)
                    .gap(12.)
                    .center_y()
                    .justify_end()
                    .children(actions),
            ),
    })
}
