//! What holds in a profile: listed once however many computers keep it, and
//! taken back everywhere.

use zlo_client::mission::{HeldWord, MissionKeepRequest};

use super::super::live::{Request, take};
use super::super::{fixtures, holding};
use super::*;

fn word(id: &str, text: &str, question: Option<&str>, at: i64) -> HeldWord {
    HeldWord {
        id: id.into(),
        text: text.into(),
        question: question.map(str::to_string),
        at,
        everywhere: false,
    }
}

/// The day with `words` holding in the Tech Club.
fn with(words: Vec<HeldWord>) -> MissionMap {
    let mut map = fixtures::day();
    let club = map.profiles.iter_mut().find(|p| p.profile_id == "club");
    club.expect("the day has it").holds = words;
    map
}

fn sent(rt: &Runtime<State>) -> Vec<(Option<String>, MissionKeepRequest)> {
    let sent = rt.state.mission.live.sent.iter();
    sent.filter_map(|r| match r {
        Request::Kept { on, change } => Some((on.clone(), change.clone())),
        _ => None,
    })
    .collect()
}

#[test]
fn a_word_two_computers_keep_is_one_and_goes_from_both() {
    let mut rt = runtime(calm);
    rt.update(|s, _| {
        let german = "The club's texts are in German.";
        let here = vec![
            word("decision-3", "Blue", Some("Which colour?"), 30),
            word("w1", german, None, 10),
        ];
        take(s, None, "Mac", true, with(here));
        let there = vec![
            word("w9", german, None, 11),
            word("w8", "No emoji.", None, 20),
        ];
        take(s, Some("fedora".into()), "fedora", true, with(there));
    });
    let all = holding::all(&rt.state, "club").expect("both have it");
    let said: Vec<&str> = all.iter().map(|x| x.text.as_str()).collect();
    assert_eq!(
        said,
        ["The club's texts are in German.", "No emoji.", "Blue"]
    );
    assert_eq!(holding::all(&rt.state, "nowhere"), None);

    let german = all[0].clone();
    rt.update(move |s, _| holding::drop_word(s, &german));
    let drop = |id: &str| MissionKeepRequest::Drop { id: id.into() };
    let mut gone = sent(&rt);
    gone.sort_by_key(|(on, _)| on.clone());
    assert_eq!(
        gone,
        [(None, drop("w1")), (Some("fedora".into()), drop("w9"))]
    );
    assert_eq!(holding::all(&rt.state, "club").map(|x| x.len()), Some(2));

    rt.update(|s, _| holding::hold(s, "club", "Prices in francs."));
    let rule = MissionKeepRequest::Rule {
        profile_id: Some("club".into()),
        text: "Prices in francs.".into(),
    };
    let kept = sent(&rt);
    assert_eq!(kept.len(), 4);
    assert!(kept[2..].iter().all(|(_, change)| *change == rule));
}
