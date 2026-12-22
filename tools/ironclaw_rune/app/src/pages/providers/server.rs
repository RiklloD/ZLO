//! A model server of the person's own (Ollama, LM Studio, anything that
//! speaks OpenAI's protocol): its address, then the models it says it has.
//! Pressing one saves the address and runs new threads on it.

use rune::{El, TextEdit, Tx, col, row, text};
use rune_kit::Kit;
use zlo_client::operator_llm::LlmProviderView;

use super::{fail, refresh, st};
use crate::design::motion;
use crate::jobs;
use crate::pages::common::controls::{Look, Size, button_sized, input, spinner_line};
use crate::pages::common::ts::xs;
use crate::pages::common::{error_line, pressable};
use crate::state::State;

/// What came of asking the address.
pub enum Asked {
    /// Nothing asked yet.
    Not,
    Asking,
    Models(Vec<String>),
    /// It gave no list: why, in words. The person may know a name.
    Failed(String),
    /// There was no address to ask.
    Nowhere,
}

/// The open address field.
pub struct Editor {
    pub provider: LlmProviderView,
    pub address: TextEdit,
    /// A model's name, for a server that does not list its own.
    pub model: TextEdit,
    pub asked: Asked,
    /// Numbers the questions: an answer to an older one is dropped.
    seq: u64,
    pub saving: bool,
}

/// Where the server usually listens.
fn usual(id: &str) -> &'static str {
    match id {
        "ollama" => "http://localhost:11434",
        "lmstudio" => "http://localhost:1234/v1",
        _ => "",
    }
}

/// Open the address field of `provider`, on the address it has.
pub fn open(s: &mut State, provider: LlmProviderView) {
    let known = provider.base_url.clone().filter(|url| !url.is_empty());
    let mut address = TextEdit::new(known.as_deref().unwrap_or(usual(&provider.id)));
    address.focused = true;
    let p = st(s);
    p.key_editor = None;
    p.server = Some(Editor {
        provider,
        address,
        model: TextEdit::new(""),
        asked: Asked::Not,
        seq: 0,
        saving: false,
    });
}

/// The address as it is sent: with a scheme, and no slash at its end.
fn tidy(address: &str) -> Option<String> {
    let address = address.trim().trim_end_matches('/');
    if address.is_empty() {
        return None;
    }
    Some(if address.contains("://") {
        address.to_string()
    } else {
        format!("http://{address}")
    })
}

/// Ask the server at the typed address which models it has.
pub fn ask(s: &mut State) {
    let Some(editor) = st(s).server.as_mut() else {
        return;
    };
    let Some(address) = tidy(&editor.address.text) else {
        editor.asked = Asked::Nowhere;
        return;
    };
    editor.address.replace_text(address.clone());
    editor.seq += 1;
    editor.asked = Asked::Asking;
    let seq = editor.seq;
    let mut provider = editor.provider.clone();
    provider.base_url = Some(address.clone());
    jobs::run(
        s,
        "providers",
        move |c| async move { c.list_models(&provider).await },
        move |s, result, tx| {
            // The reply to the person's own press: let it move.
            tx.animated();
            let editor = st(s).server.as_mut();
            let Some(editor) = editor.filter(|e| e.seq == seq) else {
                return;
            };
            editor.asked = match result {
                Ok(r) if r.ok && !r.models.is_empty() => Asked::Models(r.models),
                Ok(r) if r.ok => Asked::Failed("It answers, and lists no models.".into()),
                Ok(_) => Asked::Failed(format!(
                    "No list of models came from {address}. Is the server running?"
                )),
                Err(e) => Asked::Failed(e.to_string()),
            };
        },
    );
}

/// Save the address and run new threads on `model` there.
pub fn choose(s: &mut State, model: String) {
    let model = model.trim().to_string();
    let Some(editor) = st(s).server.as_mut() else {
        return;
    };
    let Some(address) = tidy(&editor.address.text).filter(|_| !editor.saving) else {
        return;
    };
    if model.is_empty() {
        return;
    }
    editor.saving = true;
    let provider = editor.provider.clone();
    let row = format!("provider-{}", provider.id);
    jobs::run(
        s,
        "providers",
        move |c| async move { c.use_model_server(&provider, &address, &model).await },
        move |s, result, tx| {
            tx.animated();
            match result {
                Ok(llm) => {
                    let using = llm.active.as_ref().and_then(|a| a.model.clone());
                    let p = st(s);
                    p.llm = Some(llm);
                    p.server = None;
                    p.adding = None;
                    p.error = None;
                    p.notice = using.map(|model| format!("New threads run on {model}."));
                    refresh(s);
                    // Its card moved up to the connected ones: go with it.
                    tx.scroll_into_view(row);
                }
                Err(e) => {
                    if let Some(editor) = st(s).server.as_mut() {
                        editor.saving = false;
                    }
                    fail(s, e);
                }
            }
        },
    );
}

fn editor(s: &mut State) -> &mut TextEdit {
    // A field only draws while its editor is open; the search field stands
    // in for an edit that lands after it closed.
    let p = st(s);
    match p.server.as_mut() {
        Some(e) => &mut e.address,
        None => &mut p.search,
    }
}

fn model_name(s: &mut State) -> &mut TextEdit {
    let p = st(s);
    match p.server.as_mut() {
        Some(e) => &mut e.model,
        None => &mut p.search,
    }
}

/// The address field, and under it what the server answered.
pub fn view(s: &State, k: &Kit, id: &str) -> Option<El> {
    let p = &s.palette;
    let e = s.pages.providers.server.as_ref();
    let e = e.filter(|e| e.provider.id == id)?;
    let asking = matches!(e.asked, Asked::Asking);
    let mut out = col().key("server").w_full().gap(10.).child(
        row()
            .w_full()
            .gap(8.)
            .center_y()
            .child(
                col().grow(1.).min_w(0.).child(
                    input(&e.address)
                        .placeholder("http://localhost:1234/v1")
                        .label("The server's address")
                        .on_edit(editor)
                        .on_submit(|s: &mut State, _: &mut Tx| ask(s))
                        .build(k)
                        .key("server-address"),
                ),
            )
            .child(
                button_sized("Find models", Look::Primary, Size::Small)
                    .disabled(asking)
                    .on_press(ask)
                    .build(k)
                    .key("server-ask")
                    .press_scale(motion::press()),
            )
            .child(
                button_sized("Cancel", Look::Ghost, Size::Small)
                    .on_press(|s: &mut State| st(s).server = None)
                    .build(k)
                    .key("server-cancel")
                    .press_scale(motion::press()),
            ),
    );
    out = match &e.asked {
        Asked::Not => out,
        Asked::Asking => out.child(spinner_line(p, k, "Asking the server").key("server-asking")),
        Asked::Models(models) => out
            .child(
                text("Press the one new threads should run on.")
                    .font(xs())
                    .color(p.text_muted),
            )
            .child(
                row()
                    .key("server-models")
                    .w_full()
                    .flex_wrap()
                    .gap(4.)
                    .children(models.iter().enumerate().map(|(n, model)| {
                        let pick = model.clone();
                        pressable(
                            button_sized(model.clone(), Look::Outline, Size::Small)
                                .disabled(e.saving)
                                .on_press(move |s: &mut State| choose(s, pick.clone()))
                                .build(k),
                        )
                        .key(format!("server-model-{n}"))
                    })),
            ),
        Asked::Nowhere => {
            out.child(error_line(p, "Type the server's address first.").key("server-nowhere"))
        }
        Asked::Failed(why) => out.child(error_line(p, why).key("server-failed")).child(
            row()
                .w_full()
                .gap(8.)
                .center_y()
                .child(
                    col().grow(1.).min_w(0.).child(
                        input(&e.model)
                            .placeholder("Or type the name of a model it has")
                            .label("A model's name")
                            .on_edit(model_name)
                            .on_submit(|s: &mut State, _: &mut Tx| typed(s))
                            .build(k)
                            .key("server-model-name"),
                    ),
                )
                .child(
                    button_sized("Use it", Look::Outline, Size::Small)
                        .disabled(e.saving || e.model.text.trim().is_empty())
                        .on_press(typed)
                        .build(k)
                        .key("server-use")
                        .press_scale(motion::press()),
                ),
        ),
    };
    Some(out.transition(motion::reveal()))
}

fn typed(s: &mut State) {
    let model = st(s).server.as_ref().map(|e| e.model.text.clone());
    choose(s, model.unwrap_or_default());
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::jobs::harness::Pump;
    use crate::pages::providers::motion_tests::{frames, rect, runtime};
    use crate::test_gateway::{Answer, Gateway};

    const WAIT: Duration = Duration::from_secs(10);

    fn local() -> LlmProviderView {
        serde_json::from_value(serde_json::json!({
            "id": "openai_compatible",
            "description": "Custom OpenAI-compatible endpoint",
            "adapter": "open_ai_completions",
            "default_model": "",
            "builtin": true,
            "active": false,
            "accepts_api_key": true,
            "api_key_required": false,
            "api_key_set": false,
            "can_list_models": true,
        }))
        .expect("a provider")
    }

    fn body(gateway: &Gateway, path: &str) -> serde_json::Value {
        let sent = gateway.bodies_to(path);
        serde_json::from_str(sent.last().expect("one was sent")).expect("json")
    }

    /// The person had no way to say where their own server is: the card
    /// offered a key and a test, and no address.
    #[test]
    fn the_address_lists_its_models_and_one_is_taken() {
        let gateway = Gateway::start(vec![
            Answer::ok(r#"{"ok":true,"message":"","models":["small","large"]}"#),
            Answer::ok(
                r#"{"active":{"provider_id":"openai_compatible","model":"large"},"providers":[]}"#,
            ),
        ]);
        let mut s = crate::chat::fixtures::test_state();
        s.rt.backend = Some(gateway.backend());
        let mut pump = Pump::install(&mut s);
        open(&mut s, local());
        editor(&mut s).replace_text(" box.local:4010/v1/ ");
        ask(&mut s);
        assert!(pump.until(&mut s, WAIT, |s| matches!(
            s.pages.providers.server.as_ref().map(|e| &e.asked),
            Some(Asked::Models(m)) if m.len() == 2
        )));
        let asked = body(&gateway, "/llm/list-models");
        assert_eq!(asked["base_url"], "http://box.local:4010/v1");

        choose(&mut s, "large".into());
        assert!(pump.until(&mut s, WAIT, |s| s.pages.providers.server.is_none()));
        let saved = body(&gateway, "/llm/providers");
        assert_eq!(saved["base_url"], "http://box.local:4010/v1");
        assert_eq!(saved["model"], "large");
        assert_eq!(saved["default_model"], "large");
        assert_eq!(saved["set_active"], true);
        assert_eq!(
            s.pages.providers.notice.as_deref(),
            Some("New threads run on large.")
        );
    }

    #[test]
    fn a_server_that_does_not_answer_is_named() {
        let gateway = Gateway::start(vec![Answer::ok(
            r#"{"ok":false,"message":"could not list models for this provider","models":[]}"#,
        )]);
        let mut s = crate::chat::fixtures::test_state();
        s.rt.backend = Some(gateway.backend());
        let mut pump = Pump::install(&mut s);
        open(&mut s, local());
        ask(&mut s);
        let asked = |s: &State| {
            s.pages.providers.server.as_ref().map(|e| match &e.asked {
                Asked::Failed(why) => why.clone(),
                Asked::Nowhere => "nowhere".into(),
                _ => String::new(),
            })
        };
        assert_eq!(
            asked(&s).as_deref(),
            Some("nowhere"),
            "no address, no question"
        );
        assert!(gateway.paths().is_empty());
        editor(&mut s).replace_text("localhost:9");
        ask(&mut s);
        assert!(pump.until(&mut s, WAIT, |s| {
            asked(s).is_some_and(|why| why.contains("http://localhost:9"))
        }));
    }

    /// The card opens over all the tiles: pressed from one far down the
    /// page, it came up out of sight.
    #[test]
    fn a_tile_far_down_brings_its_card_into_view() {
        let mut rt = runtime(crate::pages::providers::fixtures::providers);
        rt.update(|s, tx| {
            let far = local();
            if let Some(llm) = s.pages.providers.llm.as_mut() {
                llm.providers.push(far.clone());
            }
            tx.scroll_into_view(format!("tile-{}", far.id));
        });
        frames(&mut rt, 90);
        rt.update(|s, tx| crate::pages::providers::open_tile(s, &local(), tx));
        frames(&mut rt, 90);
        let card = rect(&rt, "provider-openai_compatible");
        assert!(card[1] > 0. && card[1] < 700., "{card:?}");
        assert!(
            rt.presented("server-address").is_some(),
            "its address is asked"
        );
    }

    #[test]
    fn an_address_is_taken_as_people_type_it() {
        assert_eq!(tidy("  "), None);
        assert_eq!(
            tidy("localhost:1234/v1/").as_deref(),
            Some("http://localhost:1234/v1")
        );
        assert_eq!(
            tidy(" https://box.local/v1 ").as_deref(),
            Some("https://box.local/v1")
        );
    }
}
