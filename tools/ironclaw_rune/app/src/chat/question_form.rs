//! Question forms: an agent's structured question drawn as a card the person
//! fills in, instead of a raw tool row. One form shape covers every source
//! (Claude's `AskUserQuestion`, Codex's `requestUserInput`, MCP elicitation,
//! Antigravity's questions): answers to press, a line for the person's own
//! words where they are allowed, text and number inputs, yes/no. A single
//! question is answered by the press or the line itself; several are sent
//! together. The answers go through the gate route; "Skip" tells the agent
//! the person declined. Both wait for the stream to close the form, like an
//! approval.

use std::collections::HashMap;

use ironclaw_host_api::agent_plan::{
    QuestionAnswer, QuestionField, QuestionFieldKind, QuestionForm, QuestionValue,
};
use rune::{El, TextEdit, Tx, col, row, text};
use rune_kit::Kit;
use zlo_client::transcript::{QuestionState, Row};

use super::cards::{self, Plate, Weight};
use super::{ChatState, chat_for, flow, orphan_edit, set_error};
use crate::jobs;
use crate::state::State;

/// What the person has filled in so far, per open form.
#[derive(Default)]
pub(crate) struct Drafts {
    by_gate: HashMap<String, Draft>,
}

#[derive(Default)]
struct Draft {
    /// Picked option labels by field id.
    picks: HashMap<String, Vec<String>>,
    bools: HashMap<String, bool>,
    /// Text, number and "Other" inputs by field id.
    inputs: HashMap<String, TextEdit>,
    error: Option<String>,
}

/// Whether `field` takes typed text: a text or number field, or a choice
/// with "Other".
fn takes_text(field: &QuestionField) -> bool {
    matches!(
        field.kind,
        QuestionFieldKind::Text { .. }
            | QuestionFieldKind::Number { .. }
            | QuestionFieldKind::Choice {
                allow_other: true,
                ..
            }
    )
}

/// The answers a draft makes: typed text comes in by field id. Empty fields
/// are left out (the form check decides whether that is allowed).
fn answer_of(
    form: &QuestionForm,
    picks: &HashMap<String, Vec<String>>,
    bools: &HashMap<String, bool>,
    typed: &HashMap<String, String>,
) -> Result<QuestionAnswer, String> {
    let mut answer = QuestionAnswer::default();
    for field in &form.fields {
        let text = typed
            .get(&field.id)
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        let value = match &field.kind {
            QuestionFieldKind::Choice { .. } => {
                let mut chosen = picks.get(&field.id).cloned().unwrap_or_default();
                chosen.extend(text);
                (!chosen.is_empty()).then_some(QuestionValue::Choices(chosen))
            }
            QuestionFieldKind::Text { .. } => text.map(QuestionValue::Text),
            QuestionFieldKind::Number { integer, .. } => match text {
                None => None,
                Some(raw) => {
                    let number = if *integer {
                        raw.parse::<i64>().ok().map(serde_json::Number::from)
                    } else {
                        raw.parse::<f64>()
                            .ok()
                            .and_then(serde_json::Number::from_f64)
                    };
                    match number {
                        Some(n) => Some(QuestionValue::Number(n)),
                        None => return Err(format!("“{}” needs a number", field.label)),
                    }
                }
            },
            QuestionFieldKind::Boolean { default } => bools
                .get(&field.id)
                .copied()
                .or(*default)
                .map(QuestionValue::Bool),
        };
        if let Some(value) = value {
            answer.values.insert(field.id.clone(), value);
        }
    }
    form.check_answer(&answer).map_err(|e| e.to_string())?;
    Ok(answer)
}

/// Make a draft (and its inputs) for every open form; drop drafts of forms
/// that closed. Runs whenever the rows change.
pub(crate) fn sync_drafts(c: &mut ChatState) {
    let open: Vec<(String, QuestionForm)> = c
        .rows
        .iter()
        .filter_map(|row| match &**row {
            Row::Question {
                gate_ref,
                form,
                state: QuestionState::Open | QuestionState::Sending(_),
                ..
            } => Some((gate_ref.clone(), form.clone())),
            _ => None,
        })
        .collect();
    c.questions
        .by_gate
        .retain(|gate, _| open.iter().any(|(g, _)| g == gate));
    for (gate, form) in open {
        if c.questions.by_gate.contains_key(&gate) {
            continue;
        }
        let mut draft = Draft::default();
        for field in form.fields.iter().filter(|f| takes_text(f)) {
            let default = match &field.kind {
                QuestionFieldKind::Text {
                    default: Some(d), ..
                } => d.clone(),
                _ => String::new(),
            };
            draft
                .inputs
                .insert(field.id.clone(), TextEdit::new(default));
        }
        c.questions.by_gate.insert(gate, draft);
    }
}

fn input_edit<'a>(s: &'a mut State, thread: &str, gate: &str, field: &str) -> &'a mut TextEdit {
    match chat_for(s, thread)
        .and_then(|c| c.questions.by_gate.get_mut(gate))
        .and_then(|d| d.inputs.get_mut(field))
    {
        Some(edit) => edit,
        None => orphan_edit(),
    }
}

fn toggle_pick(s: &mut State, thread: &str, gate: &str, field: &QuestionField, label: &str) {
    let multi = matches!(field.kind, QuestionFieldKind::Choice { multi: true, .. });
    let Some(draft) = chat_for(s, thread).and_then(|c| c.questions.by_gate.get_mut(gate)) else {
        return;
    };
    let picks = draft.picks.entry(field.id.clone()).or_default();
    match picks.iter().position(|p| p == label) {
        Some(at) => {
            picks.remove(at);
        }
        None if multi => picks.push(label.to_string()),
        None => *picks = vec![label.to_string()],
    }
    draft.error = None;
}

fn set_bool(s: &mut State, thread: &str, gate: &str, field: &str, value: bool) {
    if let Some(draft) = chat_for(s, thread).and_then(|c| c.questions.by_gate.get_mut(gate)) {
        draft.bools.insert(field.to_string(), value);
        draft.error = None;
    }
}

/// Send the form's answers (`answer`) or dismiss it.
fn send_question(
    s: &mut State,
    thread: &str,
    run: String,
    gate: String,
    form: &QuestionForm,
    answer: bool,
    tx: &mut Tx,
) {
    let Some(c) = chat_for(s, thread) else { return };
    let reply = if answer {
        let Some(draft) = c.questions.by_gate.get_mut(&gate) else {
            return;
        };
        let typed: HashMap<String, String> = draft
            .inputs
            .iter()
            .map(|(id, input)| (id.clone(), input.text.clone()))
            .collect();
        match answer_of(form, &draft.picks, &draft.bools, &typed) {
            Ok(reply) => Some(reply),
            Err(why) => {
                draft.error = Some(why);
                return;
            }
        }
    } else {
        None
    };
    c.transcript.mark_question_sending(&gate, answer);
    super::refresh_rows(s, thread, tx);
    let thread_id = thread.to_string();
    let req = thread_id.clone();
    let gate_ref = gate.clone();
    jobs::run(
        s,
        "chat",
        move |c| async move { c.answer_question(&req, &run, &gate_ref, reply).await },
        move |s, result, tx| {
            if let Err(e) = result
                && let Some(c) = chat_for(s, &thread_id)
            {
                // The person's answer failed: the buttons come back with
                // motion (a reply lands at once otherwise).
                tx.animated();
                c.transcript.clear_question_sending(&gate);
                set_error(s, &thread_id, e.to_string());
                super::refresh_rows(s, &thread_id, tx);
            }
        },
    );
}

/// Whether one press or one line answers the whole form: a single question
/// that takes a single answer. It needs no picking first and no "Send" after.
fn at_once(form: &QuestionForm) -> bool {
    matches!(
        form.fields.as_slice(),
        [field] if !matches!(field.kind, QuestionFieldKind::Choice { multi: true, .. })
    )
}

/// The one answer a press gives, in place of anything typed.
#[derive(Clone)]
enum Pick {
    Label(String),
    Bool(bool),
}

/// Take `pick` on `field`: the whole answer where one press is enough, else
/// a pick to send with the rest.
fn take(s: &mut State, at: &At, field: &QuestionField, pick: &Pick, tx: &mut Tx) {
    if !at.once {
        match pick {
            Pick::Label(label) => toggle_pick(s, &at.thread, &at.gate, field, label),
            Pick::Bool(value) => set_bool(s, &at.thread, &at.gate, &field.id, *value),
        }
        return;
    }
    if let Some(draft) = chat_for(s, &at.thread).and_then(|c| c.questions.by_gate.get_mut(&at.gate))
    {
        draft.error = None;
        if let Some(input) = draft.inputs.get_mut(&field.id) {
            *input = TextEdit::new(String::new());
        }
        match pick {
            Pick::Label(label) => {
                draft.picks.insert(field.id.clone(), vec![label.clone()]);
            }
            Pick::Bool(value) => {
                draft.bools.insert(field.id.clone(), *value);
            }
        }
    }
    at.send(s, true, tx);
}

/// Which form of which thread, for the handlers of its card.
#[derive(Clone)]
struct At {
    thread: String,
    run: String,
    gate: String,
    form: std::rc::Rc<QuestionForm>,
    once: bool,
}

impl At {
    fn send(&self, s: &mut State, answer: bool, tx: &mut Tx) {
        let (run, gate) = (self.run.clone(), self.gate.clone());
        send_question(s, &self.thread, run, gate, &self.form, answer, tx);
    }
}

/// The card for an open (or sending) question. Settled ones fold into their
/// activity group (see `flow`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_question(
    s: &State,
    chat: &ChatState,
    key: &str,
    run_id: &str,
    gate_ref: &str,
    form: &QuestionForm,
    state: QuestionState,
    k: &Kit,
) -> El {
    let p = &s.palette;
    let open = state == QuestionState::Open;
    let draft = chat.questions.by_gate.get(gate_ref);
    let at = At {
        thread: chat.thread_id.clone(),
        run: run_id.to_string(),
        gate: gate_ref.to_string(),
        form: std::rc::Rc::new(form.clone()),
        once: at_once(form),
    };
    let mut card = cards::frame(s, format!("{key}-card"), open)
        .label("Question from the agent")
        .gap(18.);
    // Who asks, when it is not the agent itself.
    if let Some(source) = &form.source {
        card = card.child(
            text(format!("{source} asks"))
                .font(flow::type_at(s, 12., 16., 500.))
                .color(p.text_muted)
                .mb(-10.),
        );
    }
    if let Some(message) = &form.message {
        card = card.child(
            text(message.clone())
                .font(flow::type_at(s, 14., 21., 400.))
                .color(p.text)
                .wrap()
                .selectable(true),
        );
    }
    for (ix, field) in form.fields.iter().enumerate() {
        card = card.child(render_field(s, key, ix, &at, field, draft, open));
    }
    if let Some(error) = draft.and_then(|d| d.error.clone()) {
        card = card.child(
            text(error)
                .key(format!("{key}-error"))
                .font(flow::type_at(s, 12.5, 18., 400.))
                .color(p.danger)
                .wrap()
                .transition(crate::design::motion::reveal()),
        );
    }
    let actions = match state {
        QuestionState::Open => {
            let (answer, skip) = (at.clone(), at.clone());
            cards::plates()
                .children((!at.once).then(|| {
                    Plate::new("Send answers", Weight::Lit)
                        .build(s)
                        .key(format!("{key}-submit"))
                        .on_press(move |s: &mut State, tx: &mut Tx| answer.send(s, true, tx))
                }))
                .child(
                    Plate::new("Skip", Weight::Quiet)
                        .build(s)
                        .key(format!("{key}-dismiss"))
                        .help("The agent goes on without an answer")
                        // Alone, its word stands on the card's edge.
                        .ml(if at.once { -13. } else { 0. })
                        .on_press(move |s: &mut State, tx: &mut Tx| skip.send(s, false, tx)),
                )
        }
        QuestionState::Sending(answered) => cards::taken(
            s,
            if answered {
                "Answered. It goes on in a moment."
            } else {
                "Skipped. It goes on in a moment."
            },
            k,
        ),
        QuestionState::Closed(_) => rune::el(),
    };
    // Keyed by state: the buttons give way to the line in place.
    let phase = match state {
        QuestionState::Open => "open",
        QuestionState::Sending(_) => "sending",
        QuestionState::Closed(_) => "closed",
    };
    card.child(
        actions
            .key(format!("{key}-actions-{phase}"))
            .mt(-8.)
            .transition(rune::Transition::blur_replace()),
    )
}

fn render_field(
    s: &State,
    key: &str,
    ix: usize,
    at: &At,
    field: &QuestionField,
    draft: Option<&Draft>,
    open: bool,
) -> El {
    let p = &s.palette;
    let several = at.form.fields.len() > 1;
    let mut ask = col().gap(3.);
    if several && let Some(header) = &field.header {
        ask = ask.child(
            text(header.clone())
                .font(flow::type_at(s, 12., 16., 400.))
                .color(p.text_faint),
        );
    }
    // The question is what the card is for: it is set to be read first.
    let mut label = field.label.clone();
    let mut spans = Vec::new();
    if several && !field.required {
        let from = label.len();
        label.push_str("  Optional");
        spans.push(rune::Span::new(from, label.len()).color(p.text_faint));
    }
    ask = ask.child(cards::asked(s, label).spans(spans));
    if let Some(description) = &field.description {
        ask = ask.child(cards::about(s, description.clone()));
    }
    let mut column = col().key(format!("{key}-f{ix}")).gap(11.).child(ask);
    // What is there to press: each answer, what it means, and whether it is
    // picked.
    let mut plates: Vec<(Pick, String, Option<String>, bool)> = Vec::new();
    match &field.kind {
        QuestionFieldKind::Choice { options, .. } => {
            let picked = draft.and_then(|d| d.picks.get(&field.id));
            for option in options {
                let on = picked.is_some_and(|x| x.contains(&option.label));
                // Before a press answers, what the agent would take is lit.
                let advised = at.once && open && option.recommended;
                let about = option.description.clone();
                plates.push((
                    Pick::Label(option.label.clone()),
                    option.label.clone(),
                    about.filter(|d| !d.trim().is_empty()),
                    on || advised,
                ));
            }
        }
        QuestionFieldKind::Boolean { default } => {
            let picked = draft.and_then(|d| d.bools.get(&field.id).copied());
            let value = picked.or(default.filter(|_| !at.once));
            for (label, choice) in [("Yes", true), ("No", false)] {
                plates.push((
                    Pick::Bool(choice),
                    label.into(),
                    None,
                    value == Some(choice),
                ));
            }
        }
        QuestionFieldKind::Text { .. } | QuestionFieldKind::Number { .. } => {}
    }
    let choices = !plates.is_empty();
    if choices {
        // Answers that explain themselves stand under each other.
        let mut list = if plates.iter().any(|(_, _, about, _)| about.is_some()) {
            col().w_full().gap(6.)
        } else {
            row().w_full().flex_wrap().gap(8.)
        };
        for (n, (pick, label, about, lit)) in plates.into_iter().enumerate() {
            let weight = if lit { Weight::Lit } else { Weight::Plain };
            let mut one = Plate {
                about: about.as_deref(),
                dim: !open && !lit,
                ..Plate::new(&label, weight)
            }
            .build(s)
            .key(format!("{key}-f{ix}-o{n}"));
            if open {
                let (at, field) = (at.clone(), field.clone());
                one = one.on_press(move |s: &mut State, tx: &mut Tx| {
                    take(s, &at, &field, &pick, tx);
                });
            }
            list = list.child(one);
        }
        column = column.child(list);
        if matches!(field.kind, QuestionFieldKind::Choice { multi: true, .. }) {
            column = column.child(
                text("Pick any that apply")
                    .font(flow::type_at(s, 12., 16., 400.))
                    .color(p.text_faint),
            );
        }
    }
    if let Some(input) = draft.and_then(|d| d.inputs.get(&field.id)) {
        // Once a press has answered, the empty line has nothing more to say.
        if open || !input.text.trim().is_empty() {
            column = column.child(own_words(s, key, ix, at, field, input, open, choices));
        }
    }
    column
}

/// The line for an answer in the person's own words.
#[allow(clippy::too_many_arguments)] // arch-exempt: too_many_args, one row of a form card
fn own_words(
    s: &State,
    key: &str,
    ix: usize,
    at: &At,
    field: &QuestionField,
    input: &TextEdit,
    open: bool,
    choices: bool,
) -> El {
    let hint = match field.kind {
        QuestionFieldKind::Number { .. } => "A number",
        _ if choices => "Or answer in your own words",
        _ => "Your answer",
    };
    let (thread, gate, id) = (at.thread.clone(), at.gate.clone(), field.id.clone());
    let mut edit = cards::writing(s, input, hint)
        .key(format!("{key}-f{ix}-input"))
        .label(field.label.clone())
        .on_edit(rune::edit_access(move |s: &mut State| {
            input_edit(s, &thread, &gate, &id)
        }));
    if !open {
        edit = edit.inert();
    } else if at.once {
        let at = at.clone();
        edit = edit.on_submit(move |s: &mut State, tx: &mut Tx| at.send(s, true, tx));
    }
    // Several answers are sent together, by the card's own button.
    let ready = at.once && open && !input.text.trim().is_empty();
    let send = ready.then(|| {
        let at = at.clone();
        move |s: &mut State, tx: &mut Tx| at.send(s, true, tx)
    });
    cards::line(s, &format!("{key}-f{ix}"), edit, send)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironclaw_host_api::agent_plan::QuestionOption;

    fn form() -> QuestionForm {
        QuestionForm {
            source: None,
            message: None,
            fields: vec![
                QuestionField {
                    id: "db".into(),
                    label: "Database?".into(),
                    header: None,
                    description: None,
                    required: true,
                    kind: QuestionFieldKind::Choice {
                        options: vec![QuestionOption::new("Postgres")],
                        multi: false,
                        allow_other: true,
                        min_items: None,
                        max_items: None,
                    },
                },
                QuestionField {
                    id: "n".into(),
                    label: "Seats".into(),
                    header: None,
                    description: None,
                    required: false,
                    kind: QuestionFieldKind::Number {
                        integer: true,
                        minimum: None,
                        maximum: None,
                    },
                },
                QuestionField {
                    id: "ok".into(),
                    label: "Agree?".into(),
                    header: None,
                    description: None,
                    required: false,
                    kind: QuestionFieldKind::Boolean {
                        default: Some(false),
                    },
                },
            ],
        }
    }

    #[test]
    fn a_draft_becomes_answers_the_form_accepts() {
        let form = form();
        let none: HashMap<String, Vec<String>> = HashMap::new();
        let no_bools: HashMap<String, bool> = HashMap::new();
        let no_text: HashMap<String, String> = HashMap::new();
        assert!(
            answer_of(&form, &none, &no_bools, &no_text).is_err(),
            "the required choice is empty"
        );
        let picks = HashMap::from([("db".to_string(), vec!["Postgres".to_string()])]);
        let typed = HashMap::from([("n".to_string(), " 3 ".to_string())]);
        let answer = answer_of(&form, &picks, &no_bools, &typed).unwrap();
        assert_eq!(
            answer.values["db"],
            QuestionValue::Choices(vec!["Postgres".into()])
        );
        assert_eq!(answer.values["n"], QuestionValue::Number(3.into()));
        assert_eq!(
            answer.values["ok"],
            QuestionValue::Bool(false),
            "default kept"
        );

        let other = HashMap::from([("db".to_string(), "DuckDB".to_string())]);
        let answer = answer_of(&form, &none, &no_bools, &other).unwrap();
        assert_eq!(
            answer.values["db"],
            QuestionValue::Choices(vec!["DuckDB".into()])
        );
        let bad = HashMap::from([
            ("db".to_string(), "x".to_string()),
            ("n".to_string(), "three".to_string()),
        ]);
        assert!(answer_of(&form, &none, &no_bools, &bad).is_err());
    }

    fn drawn(scene: fn(&mut State)) -> rune::Runtime<State> {
        let mut s = super::super::fixtures::test_state();
        scene(&mut s);
        let env = rune::Env::new(true, 1.);
        let mut rt = rune::Runtime::new(s, crate::view, (1280., 1100.), env);
        settle(&mut rt);
        rt
    }

    fn settle(rt: &mut rune::Runtime<State>) {
        for _ in 0..40 {
            rt.frame(1. / 60.);
        }
    }

    fn press(rt: &mut rune::Runtime<State>, key: &str) {
        rt.click(key);
        settle(rt);
    }

    fn key(rt: &mut rune::Runtime<State>, key: rune::Key) {
        rt.key(rune::KeyEvent {
            key,
            mods: rune::Mods::default(),
        });
        settle(rt);
    }

    fn state(rt: &rune::Runtime<State>) -> QuestionState {
        let rows = &rt.state.chat.as_ref().unwrap().rows;
        let state = |row: &std::rc::Rc<Row>| match &**row {
            Row::Question { state, .. } => Some(*state),
            _ => None,
        };
        rows.iter().find_map(state).unwrap()
    }

    fn draft(rt: &rune::Runtime<State>) -> &Draft {
        &rt.state.chat.as_ref().unwrap().questions.by_gate["q1"]
    }

    fn says(rt: &rune::Runtime<State>, what: &str) -> bool {
        rt.elements()
            .iter()
            .any(|e| !e.exiting && e.text.as_deref() == Some(what))
    }

    #[test]
    fn one_question_is_answered_by_the_press_or_the_line_itself() {
        let mut rt = drawn(super::super::fixtures::ask);
        // It waits, so it is not said to be thinking, and nothing else is to
        // be pressed after an answer.
        assert!(says(&rt, "Waiting on you") && !says(&rt, "Thinking"));
        assert!(!says(&rt, "Send answers"));
        press(&mut rt, "question:q1-f0-o1");
        assert_eq!(state(&rt), QuestionState::Sending(true));
        assert_eq!(draft(&rt).picks["store"], ["PostgreSQL"]);

        // In their own words, by the keyboard.
        let mut rt = drawn(super::super::fixtures::ask);
        press(&mut rt, "question:q1-f0-input");
        key(&mut rt, rune::Key::Text("DuckDB".into()));
        assert_eq!(state(&rt), QuestionState::Open);
        key(&mut rt, rune::Key::Enter);
        assert_eq!(state(&rt), QuestionState::Sending(true));
        assert_eq!(draft(&rt).inputs["store"].text, "DuckDB");

        // Or not at all.
        let mut rt = drawn(super::super::fixtures::ask);
        press(&mut rt, "question:q1-dismiss");
        assert_eq!(state(&rt), QuestionState::Sending(false));
    }

    #[test]
    fn several_questions_are_sent_together() {
        let mut rt = drawn(super::super::fixtures::question);
        press(&mut rt, "question:q1-f0-o1");
        assert_eq!(state(&rt), QuestionState::Open, "a press only picks");
        press(&mut rt, "question:q1-f0-o1");
        press(&mut rt, "question:q1-submit");
        assert!(draft(&rt).error.is_some(), "the database is still open");
        press(&mut rt, "question:q1-f0-o0");
        press(&mut rt, "question:q1-submit");
        assert_eq!(state(&rt), QuestionState::Sending(true));
        assert_eq!(draft(&rt).picks["db"], ["PostgreSQL"]);
    }
}
