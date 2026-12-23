//! Usage, opened in the column: each plan, how much of each of its limits is
//! used, and when that resets. A tick on the bar stands where even
//! spending would be by now.

use rune::{El, col, el, row, text};
use rune_kit::Kit;
use zlo_client::usage::{ProviderUsage, UsageStatus, UsageWindow};

use super::bell::{head, whole};
use super::parts::{self, GUTTER};
use crate::design::motion;
use crate::mission::{optics, pane, words};
use crate::pages::usage;
use crate::state::{Page, State};

/// A limit this far used is worth a look.
const NEAR: f64 = 80.;
const BAR: f32 = 3.;

/// The share of a window that has gone by.
fn gone(w: &UsageWindow, now: i64) -> Option<f64> {
    let length = i64::from(w.window_minutes?) * 60_000;
    let left = w.resets_at? - now;
    (length > 0).then(|| 1. - (left as f64 / length as f64).clamp(0., 1.))
}

/// "Resets in 2 h 14 min", after what is worth a warning.
fn until(w: &UsageWindow, now: i64) -> Option<String> {
    let resets = match w.resets_at? {
        at if at > now => format!("resets in {}", words::span(now, at)),
        _ => "resetting now".into(),
    };
    let ahead = gone(w, now).is_some_and(|gone| w.used_percent > gone * 100. + 5.);
    Some(match w.used_percent {
        used if used >= 99.5 => format!("Used up, {resets}"),
        used if used >= 90. => format!("Almost used up, {resets}"),
        _ if ahead => format!("Going fast, {resets}"),
        _ => crate::mission::phrase::capital(&resets),
    })
}

fn window(s: &State, provider: &str, w: &UsageWindow, now: i64) -> El {
    let p = &s.palette;
    let used = w.used_percent.clamp(0., 100.);
    let near = used >= NEAR;
    let mut bar = el().w_full().h(BAR).radius(BAR / 2.).fill(optics::wash(p));
    bar = bar.child(
        el().key("fill")
            .h(BAR)
            .w_frac(used as f32 / 100.)
            .min_w(if used > 0. { BAR } else { 0. })
            .radius(BAR / 2.)
            .fill(if near { p.text } else { p.text.alpha(0.5) })
            .motion(motion::slide()),
    );
    if let Some(gone) = gone(w, now) {
        bar = bar.child(
            row()
                .pin(Some(0.), Some(-3.), Some(0.), None)
                .h(BAR + 6.)
                .child(el().w_frac(gone as f32))
                .child(el().w(1.5).h(BAR + 6.).radius(1.).fill(p.text_faint)),
        );
    }
    col()
        .key(format!("mc-limit-{provider}-{}", w.id))
        .w_full()
        .gap(6.)
        .label(format!("{}: {used:.0}% used", w.label))
        .child(
            row()
                .w_full()
                .items_baseline()
                .child(
                    el().grow(1.).min_w(0.).child(
                        text(w.label.clone())
                            .font(optics::line())
                            .color(p.text_muted)
                            .truncate(),
                    ),
                )
                .child(
                    text(format!("{used:.0}%"))
                        .font(optics::lead())
                        .color(if near {
                            p.text
                        } else {
                            p.text.mix(p.text_muted, 0.4)
                        }),
                ),
        )
        .child(bar)
        .children(until(w, now).map(|words| {
            text(words)
                .font(optics::small())
                .color(p.text_faint)
                .w_full()
                .wrap()
        }))
}

fn plan(s: &State, provider: &ProviderUsage, now: i64) -> El {
    let p = &s.palette;
    let ids = vec![provider.provider.clone()];
    let mut name = row()
        .w_full()
        .gap(9.)
        .center_y()
        .child(parts::engine(s, &ids, 16.))
        .child(
            el().shrink().min_w(0.).child(
                text(provider.label.clone())
                    .font(optics::name())
                    .color(p.text)
                    .truncate(),
            ),
        );
    if let Some(plan) = &provider.plan {
        name = name.child(
            text(crate::mission::phrase::capital(plan))
                .font(optics::line())
                .color(p.text_faint),
        );
    }
    col()
        .key(format!("mc-plan-{}-{}", provider.provider, provider.label))
        .w_full()
        .px(GUTTER)
        .gap(16.)
        .role("group")
        .label(provider.label.clone())
        .child(name)
        .children(
            provider
                .windows
                .iter()
                .map(|w| window(s, &provider.provider, w, now)),
        )
}

/// Why a provider says nothing, when the person can do something about it.
fn silent(provider: &ProviderUsage) -> Option<String> {
    let label = &provider.label;
    match provider.status {
        UsageStatus::Unauthorized => Some(format!("{label} wants you to sign in again.")),
        UsageStatus::RateLimited => Some(format!("{label} is not answering for a while.")),
        UsageStatus::Error => Some(format!("{label} could not be read.")),
        UsageStatus::Ok | UsageStatus::NotConfigured => None,
    }
}

pub fn view(s: &State, _k: &Kit) -> El {
    let p = &s.palette;
    let now = s.mission.now_ms();
    let state = &s.pages.usage;
    let plans: &[ProviderUsage] = usage::report(s).map_or(&[], |r| r.providers.as_slice());
    let mut list = col().w_full().gap(28.);
    let live = plans.iter().filter(|x| !x.windows.is_empty());
    if live.clone().count() == 0 {
        let said = if let Some(why) = &state.error {
            crate::mission::phrase::plain(why)
        } else if state.report.is_none() {
            "Reading your plans".into()
        } else {
            "None of your plans says how much of it is used.".into()
        };
        list = list.child(parts::note(s, said));
    }
    for provider in live {
        list = list.child(plan(s, provider, now));
    }
    let silent: Vec<String> = plans
        .iter()
        .filter(|x| x.windows.is_empty())
        .filter_map(silent)
        .collect();
    if !silent.is_empty() {
        list = list.child(
            col().w_full().px(GUTTER).gap(4.).children(
                silent
                    .into_iter()
                    .map(|x| text(x).font(optics::line()).color(p.text_faint).wrap()),
            ),
        );
    }
    list = list.child(whole(s, "mc-usage-page", "Cost and tokens", Page::Usage));
    let acts = vec![
        pane::sign_button(
            s,
            "mc-usage-again",
            &crate::icons::REFRESH_CW,
            "Read it again",
        )
        .on_press(|s: &mut State| usage::refresh(s, true)),
    ];
    col()
        .key("mc-usage")
        .w_full()
        .h_full()
        .min_h(0.)
        .child(head(s, "Usage", acts))
        .child(parts::scroll("mc-usage-scroll", list))
}
