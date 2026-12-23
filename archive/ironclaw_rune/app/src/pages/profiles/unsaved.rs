//! What the editor holds that the profile does not: whether there is any,
//! and the bar under the page that says so. The bar stands in view wherever
//! the page is scrolled, says what went wrong with a save, and asks before
//! the person leaves something unsaved behind.

use rune::{El, col, el, row};
use rune_kit::Kit;

use super::{ProfilesState, resolve_section, save, select};
use crate::design::motion;
use crate::icons;
use crate::pages::common::controls::{Look, floating, press_button, styled};
use crate::pages::common::ts::{sm, sm_medium};
use crate::pages::common::{PAGE_MAX_WIDTH, glyph};
use crate::state::{Page, State};

/// How long "Saved" stays after a save.
const SAID: std::time::Duration = std::time::Duration::from_millis(1800);

/// Where the person goes from the editor.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Leave {
    List,
    /// Another profile's editor.
    Profile(String),
    /// A blank profile.
    New,
    /// Another page of Settings.
    Page(Page),
    /// Out of Settings.
    Settings,
}

/// What the bar says about the form as it stands.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Word {
    /// The person is on the way out with edits: save them first?
    Leaving(Leave),
    /// A save, or an archive, that did not go through.
    Problem(String),
    /// For a moment after a save.
    Saved,
}

impl ProfilesState {
    /// What the bar says, unless the form was edited since.
    pub(super) fn word(&self) -> Option<&Word> {
        let (word, about) = self.said.as_ref()?;
        (*about == self.settings(self.base.as_ref())).then_some(word)
    }

    pub(super) fn say(&mut self, word: Word) {
        self.said = Some((word, self.settings(self.base.as_ref())));
    }

    /// Whether the form holds something its profile (or a blank one) does
    /// not.
    pub(super) fn changed(&self) -> bool {
        self.open && self.settings(self.base.as_ref()) != self.before
    }

    /// The form as it stands is what the profile has.
    pub(super) fn settled(&mut self) {
        self.base = self.selected_profile().map(|p| p.settings.clone());
        self.before = self.settings(self.base.as_ref());
    }

    /// A section saved on its own is no longer an edit.
    pub(super) fn section_settled(&mut self) {
        let section = resolve_section(&self.section.text, &self.known_sections());
        if let Some(base) = self.base.as_mut() {
            base.section = section.clone();
        }
        self.before.section = section;
    }

    fn creating(&self) -> bool {
        self.open && self.selected.is_none()
    }
}

/// Go to `to`, or ask first when that would lose something.
pub(super) fn leave(s: &mut State, to: Leave) {
    let ps = &mut s.pages.profiles;
    if !ps.changed() {
        return go(s, to);
    }
    let here = matches!(&to, Leave::Profile(id) if ps.selected.as_ref() == Some(id));
    ps.menu = None;
    if !here {
        ps.say(Word::Leaving(to));
    }
}

/// Whether the editor keeps the person here to ask about their edits before
/// they go to `page` (`None`: out of Settings).
pub fn asks_before(s: &mut State, page: Option<Page>) -> bool {
    if s.page != Page::Profiles || page == Some(Page::Profiles) || !s.pages.profiles.changed() {
        return false;
    }
    leave(s, page.map_or(Leave::Settings, Leave::Page));
    true
}

/// Esc puts the question away; the edits and the person stay.
pub fn stay(s: &mut State) -> bool {
    let ps = &mut s.pages.profiles;
    let asked = s.page == Page::Profiles && matches!(ps.word(), Some(Word::Leaving(_)));
    if asked {
        ps.said = None;
    }
    asked
}

/// Go to `to`, whatever the form holds.
pub(super) fn go(s: &mut State, to: Leave) {
    match to {
        Leave::Profile(id) => select(s, Some(id)),
        Leave::New => {
            select(s, None);
            // Its name is what is written first.
            s.pages.profiles.name.focused = true;
        }
        Leave::List => close(s),
        Leave::Page(page) => {
            close(s);
            crate::workspace::show(s, page);
        }
        Leave::Settings => {
            close(s);
            crate::workspace::back_to_threads(s);
        }
    }
}

fn close(s: &mut State) {
    select(s, None);
    s.pages.profiles.open = false;
}

/// "Discard": the form as the profile is, and on to where the person was
/// going. A new profile given up goes back to the list.
fn discard(s: &mut State) {
    let ps = &mut s.pages.profiles;
    let to = match (ps.word(), &ps.selected) {
        (Some(Word::Leaving(to)), _) => to.clone(),
        (_, Some(id)) => Leave::Profile(id.clone()),
        (_, None) => Leave::List,
    };
    go(s, to);
}

/// "Saved", for a moment.
pub(super) fn say_saved(s: &mut State) {
    let ps = &mut s.pages.profiles;
    ps.say(Word::Saved);
    let edit = ps.mutation_gen;
    crate::jobs::after(s, SAID, move |s, tx| {
        let ps = &mut s.pages.profiles;
        if ps.mutation_gen == edit && matches!(ps.said, Some((Word::Saved, _))) {
            tx.animated();
            ps.said = None;
        }
    });
}

/// Ctrl+S on the editor. Whether there was one to save.
pub fn save_open(s: &mut State) -> bool {
    let ps = &s.pages.profiles;
    if s.page != Page::Profiles || !ps.open {
        return false;
    }
    if ps.creating() || ps.changed() {
        save(s);
    }
    true
}

/// The bar, while there is something to say or to save.
pub(super) fn bar(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let ps = &s.pages.profiles;
    let (creating, changed) = (ps.creating(), ps.changed());
    let strip = col()
        .key("profile-unsaved")
        .w_full()
        .growth(rune::GrowthSpec::default());
    let word = ps.word();
    if !(creating || changed || ps.saving || word.is_some()) {
        return strip;
    }
    let name = ps.name.text.trim();
    let whose = if name.is_empty() {
        "this profile"
    } else {
        name
    };
    let says: El = match word {
        Some(Word::Problem(problem)) => styled(problem.clone(), sm(), p.danger)
            .w_full()
            .wrap()
            .key("profile-problem"),
        Some(Word::Leaving(_)) => {
            let line = format!("Save your changes to {whose} first?");
            styled(line, sm_medium(), p.text)
                .truncate()
                .key("profile-ask")
        }
        Some(Word::Saved) => row()
            .key("profile-saved")
            .gap(6.)
            .center_y()
            .child(glyph(&icons::CHECK, 14., p.success))
            .child(styled("Saved", sm(), p.text)),
        None => {
            let line = if creating {
                "New profile"
            } else {
                "Not saved yet"
            };
            styled(line, sm(), p.text_muted).key("profile-line")
        }
    };
    let mut buttons = row().gap(8.).center_y();
    if creating || changed {
        let (drop, keep) = match (creating, matches!(word, Some(Word::Leaving(_)))) {
            (true, false) => ("Cancel", "Create profile"),
            (true, true) => ("Discard", "Create profile"),
            (false, _) => ("Discard", "Save"),
        };
        buttons = buttons
            .child(press_button(
                k,
                "profile-cancel",
                drop,
                Look::Ghost,
                None,
                ps.saving,
                discard,
            ))
            .child(
                press_button(
                    k,
                    "profile-save",
                    keep,
                    Look::Primary,
                    None,
                    ps.saving,
                    save,
                )
                .help(zlo_client::mac_or!("Save  ⌘S", "Save  Ctrl+S")),
            );
    }
    let card = row()
        .key("profile-bar")
        .w_full()
        .max_w(PAGE_MAX_WIDTH)
        .min_h(48.)
        .pl(16.)
        .pr(8.)
        .py(8.)
        .gap(12.)
        .center_y()
        .child(el().grow(1.).min_w(0.).child(says))
        .child(buttons);
    strip.child(
        row()
            .key("profile-bar-row")
            .w_full()
            .justify_center()
            .px(40.)
            .pt(8.)
            .pb(16.)
            .transition(motion::reveal())
            .child(floating(k, card)),
    )
}
