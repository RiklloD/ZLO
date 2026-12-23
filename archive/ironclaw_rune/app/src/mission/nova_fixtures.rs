//! Nova's scenes: one for each thing it can be saying.

use ironclaw_host_api::failure::summary::reborn_failure_summary_for_category;
use rune::Tx;
use zlo_client::mission::{MapProjectState, MapTaskState, MissionMap};
use zlo_client::transcript::Row;

use super::fixtures::{answered, day, day_busy, profile, said, scene};
use super::model::NodeId;
use super::{asking, bar, live, queue, rest, talk};
use crate::state::State;

const THREAD: &str = "nova-thread";

/// A quiet day: work under way, one result, nothing to decide.
pub(super) fn calm() -> MissionMap {
    let mut map = day();
    map.attention.clear();
    let mut told = false;
    for profile in &mut map.profiles {
        for project in &mut profile.projects {
            let news = project.state == MapProjectState::CompleteUnread;
            if news && std::mem::replace(&mut told, true) {
                project.state = MapProjectState::CompleteRead;
            }
            for task in &mut project.tasks {
                if matches!(task.state, MapTaskState::NewResult | MapTaskState::NeedsYou) {
                    task.state = MapTaskState::Done;
                }
            }
        }
    }
    map
}

/// Nothing at work, everything read.
pub(super) fn still() -> MissionMap {
    let mut map = calm();
    for profile in &mut map.profiles {
        profile
            .projects
            .retain(|p| !matches!(p.state, MapProjectState::Open | MapProjectState::Planning));
        for project in &mut profile.projects {
            project.state = MapProjectState::CompleteRead;
            for task in &mut project.tasks {
                task.state = MapTaskState::Done;
            }
        }
    }
    map
}

fn with(s: &mut State, map: MissionMap) {
    scene(s, map);
    s.mission.rig.still();
}

/// The conversation open over `map`, with `rows` in it.
pub(super) fn talking(s: &mut State, mut map: MissionMap, rows: Vec<Row>, live: bool) {
    map.nova_thread_id = Some(THREAD.into());
    scene(s, map);
    talk::open(s, &mut Tx::default());
    if let Some(chat) = s.chat.as_mut() {
        crate::chat::fixtures::fill(chat, rows, live);
        chat.composer.focused = false;
    }
    s.mission.rig.still();
}

const BRIEFING: &str = "Three things since two o'clock.\n\n- **ZLO** found the cold start: 1.1 s of it is the skill index, rebuilt on every launch. It needs your call on which build to ship.\n- **Thesis** finished the chapter 3 draft, 4,100 words. Two citations still need page numbers.\n- **Research** has run the same backtest 31 times, so something is stuck.";

fn exchange() -> Vec<Row> {
    vec![
        said("msg:1", "What happened while I was away?"),
        answered("msg:2", BRIEFING),
        said("msg:3", "Is anything late?"),
        answered(
            "msg:4",
            "One thing. The sponsor emails for Tech Club are due Friday and nobody is on them. Twelve are drafted, so sending them is about an hour of work. I can start that now.",
        ),
    ]
}

/// `mission-talk`: two questions answered.
pub fn talk(s: &mut State) {
    talking(s, day(), exchange(), false);
}

/// `mission-talk-busy`: the answer is still to come.
pub fn talk_busy(s: &mut State) {
    let mut rows = exchange();
    rows.push(said(
        "msg:5",
        "Yes, start it, and tell me what Research is stuck on.",
    ));
    talking(s, day(), rows, true);
}

/// `mission-talk-first`: nothing was ever said to Nova.
pub fn talk_first(s: &mut State) {
    scene(s, day());
    talk::open(s, &mut Tx::default());
    s.mission.rig.still();
}

/// `mission-error`: the words did not reach Nova.
pub fn talk_failed(s: &mut State) {
    talking(s, day(), exchange(), false);
    s.mission.talk.waiting = Some("Yes, start it.".into());
    s.mission.talk.failed = Some("ZLO's engine isn't answering.".into());
    s.mission.rig.still();
}

/// `mission-talk-no-account`: nothing here can answer.
pub fn talk_no_account(s: &mut State) {
    no_account(s, false);
}

/// The same, the run itself `retryable` or not.
pub(super) fn no_account(s: &mut State, retryable: bool) {
    let mut rows = exchange();
    rows.push(said("u9", "What is waiting on me right now?"));
    rows.push(Row::RunNotice {
        key: "notice:r9".into(),
        run_id: "r9".into(),
        text: reborn_failure_summary_for_category(Some("model_not_configured")).into(),
        failed: true,
        retryable,
    });
    talking(s, day(), rows, false);
}

/// `mission-talk-fold`: the camera went to what Nova named.
pub fn fold(s: &mut State) {
    talk(s);
    talk::probe_go(s, BRIEFING, &NodeId::Profile("thesis".into()));
    s.mission.rig.still();
}

/// `mission-listen`: the line open for ZLO, nothing typed.
pub fn listen(s: &mut State) {
    with(s, calm());
    bar::pick(s, "zlo");
    s.mission.rig.still();
}

/// `mission-listen-long`: a goal of some length for ZLO.
pub fn listen_long(s: &mut State) {
    listen(s);
    bar::focus(
        s,
        "Measure what the skill index costs on a cold start with a warm disk and with an empty cache, then try the lazy build behind a flag. If it saves more than half a second, ship it to me first and keep the old path for a week. Write down what you measured and how, so that the next person can repeat it without asking.",
    );
    s.mission.rig.still();
}

/// `mission-listen-who`: choosing whom the words are for.
pub fn listen_who(s: &mut State) {
    listen(s);
    bar::choose(s);
    s.mission.rig.still();
}

/// The MacBook is linked and asleep; what is written for ZLO starts there.
fn on_the_macbook(s: &mut State) {
    const MACBOOK: &str = "macbook";
    super::live::stand_in(s, MACBOOK, "MacBook Pro", true, calm());
    s.mission.bar.place = Some(MACBOOK.into());
}

/// `mission-listen-on`: choosing the computer the work starts on.
pub fn listen_on(s: &mut State) {
    listen(s);
    on_the_macbook(s);
    bar::focus(s, "Back up the photos folder");
    bar::choose_place(s);
    s.mission.rig.still();
}

/// `mission-later`: two projects wait for the MacBook, in Activity.
pub fn later(s: &mut State) {
    with(s, calm());
    on_the_macbook(s);
    for (profile, words) in [
        ("zlo", "Back up the photos folder"),
        ("thesis", "Render the figures on the big screen"),
    ] {
        let start = zlo_client::mission::MissionStartRequest {
            profile_id: profile.into(),
            prompt: words.into(),
            ..Default::default()
        };
        super::held::keep_start(s, "macbook".into(), &start);
    }
    s.mission.bar.place = None;
    super::desk::show(s, super::desk::Place::Activity, &mut Tx::default());
    super::say(
        s,
        "Thesis starts on it as soon as MacBook Pro is back.".into(),
        &mut Tx::default(),
    );
    s.mission.rig.still();
}

/// A question that can be answered from here, first among several.
fn asking() -> MissionMap {
    let mut map = day_busy();
    for item in &mut map.attention {
        item.run_id = Some("run".into());
    }
    map
}

/// `mission-ask-many`: a question with a recommended answer, one of three.
pub fn ask_many(s: &mut State) {
    with(s, asking());
}

/// `mission-ask-approval`: approvals, stacked: no numbers, nothing lit.
pub fn ask_approval(s: &mut State) {
    scene(s, asking());
    queue::spot_on(s, "gate-bash-0");
    s.mission.rig.still();
}

/// `mission-ask-change`: an edit, with what it would do to the file.
pub fn ask_change(s: &mut State) {
    let mut map = asking();
    let mut up = None;
    for item in &mut map.attention {
        if item.source_ref == "gate-bash-0" {
            item.tool_name = Some("Edit".into());
            item.question = "Change src/water.py".into();
            item.approval = Some(zlo_client::approval_prompt::ApprovalAsk {
                question: "Change this file?".into(),
                exactly: Some("src/water.py".into()),
                change: Some(
                    "-     return sum(beds) * rate\n+     litres = sum(beds) * rate\n\
                     +     # A wet day needs no water, and never less than none.\n\
                     +     return round(max(litres, 0.0), 1)"
                        .into(),
                ),
            });
            up = Some(item.clone());
        }
    }
    map.attention
        .retain(|a| !a.source_ref.starts_with("gate-bash"));
    map.attention.extend(up);
    scene(s, map);
    queue::spot_on(s, "gate-bash-0");
    s.mission.rig.still();
}

/// `mission-ask-write`: the question answered in the person's own words.
pub fn ask_write(s: &mut State) {
    scene(s, asking());
    if let Some(up) = queue::spotlight(s) {
        asking::write(s, up.id(), &mut Tx::default());
    }
    bar::focus(s, "Say it is in May, and that the day follows.");
    s.mission.rig.still();
}

/// `mission-ask-answered`: the moment after an answer.
pub fn ask_answered(s: &mut State) {
    scene(s, asking());
    queue::take_number(s, 1, &mut Tx::default());
    asking::linger(s);
    s.mission.rig.still();
}

/// `mission-rest`: work under way and one result.
pub fn rest(s: &mut State) {
    with(s, calm());
}

/// Ten tasks of the calm day stopped, and there are results as well.
pub(super) fn stopped() -> MissionMap {
    let mut map = calm();
    let more = (0..10).map(|n| {
        let mut t = super::fixtures::task(
            &format!("stopped-{n}"),
            &format!("Check source {}", n + 1),
            MapTaskState::Broken,
        );
        t.last_activity_at -= n * 60_000;
        t
    });
    let at = map.profiles[1].profile_id.clone();
    if let Some(project) = map.profiles[1].projects.first_mut() {
        for t in more {
            let titles = (project.title.as_str(), t.title.as_str());
            let item = super::fixtures::stop(&at, &project.project_id, titles, &t);
            map.attention.push(item);
            project.tasks.push(t);
        }
    }
    map
}

/// `mission-rest-broken`: what stopped comes before what is new. Seen from
/// another planet: at the overview Nova asks about it instead.
pub fn rest_broken(s: &mut State) {
    with(s, stopped());
    super::focus_profile(s, "zlo");
    s.mission.rig.still();
}

/// `mission-rest-point`: the pointer on a planet, which the words answer.
pub fn rest_point(s: &mut State) {
    with(s, calm());
    s.mission.hover = Some(NodeId::Profile("zlo".into()));
    s.mission.rig.still();
}

/// A calm day where profiles say where they stand.
pub(super) fn standing() -> MissionMap {
    noted(calm())
}

/// `map` with where three of its profiles stand.
fn noted(mut map: MissionMap) -> MissionMap {
    let notes: [(&str, &str, &[&str]); 3] = [
        (
            "club",
            "The spring launch page is up; the programme has one open evening.",
            &["Write to the three speakers for the open evening"],
        ),
        (
            "thesis",
            "Chapter 3 is drafted and reads well; the method chapter still lacks its figures. \
             The interviews are booked for January.",
            &[
                "Draw the three figures of the method chapter",
                "Prepare the questions for the January interviews",
                "Ask the supervisor for a date in February",
            ],
        ),
        (
            "homelab",
            "Backups run every night and were restored once as a test. Nothing is open.",
            &[],
        ),
    ];
    for (id, text, next) in notes {
        if let Some(profile) = map.profiles.iter_mut().find(|p| p.profile_id == id) {
            profile.standing = Some(zlo_client::mission::ProfileStanding {
                text: text.into(),
                next: next.iter().map(|step| (*step).to_string()).collect(),
                written_at: super::fixtures::NOW - 25 * 60_000,
            });
        }
    }
    map
}

/// `mission-stands`: where the thesis stands, and what could come next.
pub fn stands(s: &mut State) {
    with(s, standing());
    super::focus_profile(s, "thesis");
    s.mission.rig.still();
}

/// `mission-could-come`: nothing going on, and what could.
pub fn could_come(s: &mut State) {
    with(s, noted(still()));
}

/// `mission-stands-point`: the same of a planet the pointer is on.
pub fn stands_point(s: &mut State) {
    with(s, standing());
    s.mission.hover = Some(NodeId::Profile("homelab".into()));
    s.mission.rig.still();
}

/// `mission-rest-still`: nothing going on.
pub fn rest_still(s: &mut State) {
    with(s, still());
}

/// `mission-first-day-…`: ZLO set up in a garden with nothing in it yet.
pub fn first_day(s: &mut State, step: fn(&mut State)) {
    step(s);
    let map = MissionMap {
        profiles: vec![profile("default", "Default", 0, Vec::new())],
        ..MissionMap::default()
    };
    with(s, map);
}

/// `mission-mute`: setup put off, and no account to think with.
pub fn mute(s: &mut State) {
    first_day(s, crate::onboarding::fixtures::agents);
    s.onboarding.decision = crate::onboarding::Decision::App;
    s.onboarding.agents.catalog = Some(Vec::new());
    if let Some(llm) = s.pages.providers.llm.as_mut() {
        llm.active = None;
    }
}

/// `mission-rest-next`: nothing goes on, and something is to run later.
pub fn rest_next(s: &mut State) {
    with(s, still());
    super::desk::scenes::routines(s);
}

/// `mission-rest-away`: back after an absence.
pub fn rest_away(s: &mut State) {
    scene(s, calm());
    s.mission.rest = rest::Rest::after([]);
    s.mission.rig.still();
}

/// `mission-rest-offline`: the gateway stopped answering.
pub fn rest_offline(s: &mut State) {
    scene(s, calm());
    s.mission.live.trouble = Some("ZLO's engine isn't answering.".into());
    s.mission.rig.still();
}

/// `mission-rest-empty`: no profiles yet, and nothing being written.
pub fn rest_empty(s: &mut State) {
    with(s, MissionMap::default());
}

/// `mission-refused`: a goal that did not start.
pub fn refused(s: &mut State) {
    scene(s, calm());
    s.mission.toast = Some(super::Toast {
        text: "That didn't start. ZLO's engine ran into a problem.".into(),
        undo: false,
        retry: Some(Box::new(live::Request::NovaThread)),
        until: None,
    });
    s.mission.rig.still();
}

/// `mission-begun`: a goal just went to ZLO.
pub fn begun(s: &mut State) {
    scene(s, calm());
    s.mission.toast = Some(super::Toast {
        text: "ZLO is starting on it.".into(),
        undo: false,
        retry: None,
        until: None,
    });
    s.mission.rig.still();
}
