//! What holds for all work of a profile: the person's own words ("the club's
//! texts are in German"), and what they answered when an agent asked. Every
//! agent there is told. The profile's page lists them
//! (`pages/profiles/holds.rs`); here is what they are over all computers,
//! and how one is added or taken back.

use zlo_client::mission::MissionKeepRequest;

use super::live::{self, Request, Who};
use crate::state::State;

/// One of them, on every computer that keeps it.
#[derive(Clone, Debug, PartialEq)]
pub struct Holding {
    /// Where, and its id there.
    on: Vec<(Who, String)>,
    pub text: String,
    /// What an agent asked, when it is an answer.
    pub question: Option<String>,
    pub at: i64,
    /// It holds in every profile.
    pub everywhere: bool,
}

impl Holding {
    pub fn key(&self) -> &str {
        self.on.first().map_or("", |(_, id)| id)
    }
}

/// What holds in `profile`: the person's words in the order they were said,
/// then their answers, the latest first. `None` when no computer that can be
/// seen has the profile.
pub fn all(s: &State, profile: &str) -> Option<Vec<Holding>> {
    let mut out: Vec<Holding> = Vec::new();
    let mut seen = false;
    for who in live::sources(s) {
        let map = live::map_of(s, &who);
        let mut profiles = map.into_iter().flat_map(|map| &map.profiles);
        let Some(there) = profiles.find(|p| p.profile_id == profile) else {
            continue;
        };
        seen = true;
        for word in &there.holds {
            let mut known = out.iter_mut();
            let known = known.find(|x| {
                x.text == word.text
                    && x.question == word.question
                    && x.everywhere == word.everywhere
            });
            if let Some(known) = known {
                known.on.push((who.clone(), word.id.clone()));
                continue;
            }
            out.push(Holding {
                on: vec![(who.clone(), word.id.clone())],
                text: word.text.clone(),
                question: word.question.clone(),
                at: word.at,
                everywhere: word.everywhere,
            });
        }
    }
    out.sort_by_key(|x| match x.question {
        None => (0, x.at),
        Some(_) => (1, -x.at),
    });
    seen.then_some(out)
}

/// It holds no longer, on any computer.
pub fn drop_word(s: &mut State, of: &Holding) {
    for (on, id) in &of.on {
        live::forget_word(s, on, id);
        let change = MissionKeepRequest::Drop { id: id.clone() };
        live::send(
            s,
            Request::Kept {
                on: on.clone(),
                change,
            },
        );
    }
}

/// `profiles-holds`: what holds in the profile `id`.
pub fn scene(s: &mut State, id: &str) {
    use zlo_client::mission::{HeldWord, MissionMap};
    let word = |id: &str, text: &str, question: Option<&str>, days: i64, everywhere| HeldWord {
        id: id.into(),
        text: text.into(),
        question: question.map(str::to_string),
        at: s.mission.now_ms() - days * 86_400_000,
        everywhere,
    };
    let mut profile = super::fixtures::profile(id, id, 0, Vec::new());
    profile.holds = vec![
        word(
            "w-short",
            "Keep answers short, the reason after the point.",
            None,
            21,
            true,
        ),
        word(
            "w-german",
            "Everything that goes out is in German, with \u{201c}Sie\u{201d}.",
            None,
            9,
            false,
        ),
        word(
            "decision-4",
            "The one in Rue du Lac",
            Some("Which office should the lease be signed for?"),
            3,
            false,
        ),
    ];
    let map = MissionMap {
        profiles: vec![profile],
        ..MissionMap::default()
    };
    live::lay_out(s, map);
}

/// `text` holds in `profile` from now on, on every computer that has it.
pub fn hold(s: &mut State, profile: &str, text: &str) {
    let has = |who: &Who| {
        let map = live::map_of(s, who);
        let mut profiles = map.into_iter().flat_map(|map| &map.profiles);
        profiles.any(|p| p.profile_id == profile)
    };
    let on: Vec<Who> = live::answering(s).into_iter().filter(has).collect();
    for on in on {
        let change = MissionKeepRequest::Rule {
            profile_id: Some(profile.to_string()),
            text: text.to_string(),
        };
        live::send(s, Request::Kept { on, change });
    }
}
