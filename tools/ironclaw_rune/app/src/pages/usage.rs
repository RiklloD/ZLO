//! Usage, after t3code's page: Limits shows subscription windows per provider
//! (Claude CLI logins, Codex, Z.ai, Antigravity, Muse Code) as bars with reset
//! countdowns and a pace marker; Cost and Tokens show what the coding CLIs
//! spent over a period (`history.rs`, with `compactions.rs`). The provider
//! logic behind
//! both is `ironclaw_usage`.
//!
//! ## Shared with the status bar (area B)
//!
//! Both this page and the workspace status bar read the usage, so one
//! request feeds both. It is [`UsageState`] in
//! `s.pages.usage`, and the status bar uses these accessors:
//!
//! - [`report`]`(s) -> Option<&UsageReport>`: the last subscription report.
//! - [`peak`]`(s) -> Option<(&ProviderUsage, &UsageWindow)>`: the busiest
//!   live window across providers.
//! - [`refresh`]`(s, force)`: fetch unless the last answer is younger than a
//!   minute (`force` skips that). Safe to call from a status poll.
//! - [`level_color`]`(p, pct)`, [`short_countdown`]`(ms)`, [`countdown`]`(ms)`.

mod compactions;
mod history;
#[cfg(test)]
mod motion_tests;

use crate::pages::common::controls::{header_with, rule, styled};
use crate::pages::common::ts::{body_semibold, sm, sm_medium, xs, xs_medium};
use crate::pages::common::{empty_state, error_line, page_body, refresh_busy};
use std::time::{Duration, Instant};

use rune::{Color, Cx, El, SpringPair, TextStyle, Transition, col, el, row};
use rune_kit::{Kit, RollingText};
use zlo_client::usage::{ProviderUsage, UsageHistory, UsageReport, UsageStatus, UsageWindow};

use self::history::MORPH;
pub use self::history::Metric;
use crate::design::{self, Palette, motion};
use crate::jobs;
use crate::state::State;

/// The gateway polls each provider at most once a minute; asking more often
/// only returns its cache.
const MIN_REFRESH: Duration = Duration::from_secs(60);

/// t3code's periods.
const PERIODS: [(u32, &str); 4] = [(1, "24h"), (7, "7d"), (30, "30d"), (90, "90d")];

const METRICS: [(Metric, &str); 3] = [
    (Metric::Limits, "Limits"),
    (Metric::Cost, "Cost"),
    (Metric::Tokens, "Tokens"),
];

/// The usage report plus the page's metric and period.
pub struct UsageState {
    pub report: Option<UsageReport>,
    pub error: Option<String>,
    fetched: Option<Instant>,
    in_flight: bool,
    /// Token history for the period in `history.0` (days).
    pub history: Option<(u32, UsageHistory)>,
    pub history_error: Option<String>,
    history_fetched: Option<(u32, Instant)>,
    history_in_flight: bool,
    /// t3code's metric switch: Limits, Cost or Tokens.
    metric: Metric,
    /// The Cost and Tokens period, in days.
    days: u32,
}

impl Default for UsageState {
    fn default() -> Self {
        Self {
            report: None,
            error: None,
            fetched: None,
            in_flight: false,
            history: None,
            history_error: None,
            history_fetched: None,
            history_in_flight: false,
            metric: Metric::Limits,
            days: 30,
        }
    }
}

/// The last subscription report, for the status bar.
pub fn report(s: &State) -> Option<&UsageReport> {
    s.pages.usage.report.as_ref()
}

/// The busiest live window across providers, for the status bar.
pub fn peak(s: &State) -> Option<(&ProviderUsage, &UsageWindow)> {
    report(s)?
        .providers
        .iter()
        .flat_map(|p| p.windows.iter().map(move |w| (p, w)))
        .max_by(|a, b| a.1.used_percent.total_cmp(&b.1.used_percent))
}

/// Fetch the report unless the last answer is younger than a minute
/// (`force` skips that, for the Refresh button).
pub fn refresh(s: &mut State, force: bool) {
    fetch_report(s, force, false);
}

/// [`refresh`]; `shown` lands the answer animated, for a fetch the person
/// asked for on this page (opening it, Refresh), so bars glide to their new
/// lengths and figures roll. A status-bar poll passes `false` and lands at
/// once.
fn fetch_report(s: &mut State, force: bool, shown: bool) {
    let u = &mut s.pages.usage;
    let fresh = u.fetched.is_some_and(|at| at.elapsed() < MIN_REFRESH);
    if u.in_flight || (fresh && !force) {
        return;
    }
    u.in_flight = true;
    jobs::run_if(
        s,
        "usage",
        |c| async move { c.usage_report().await },
        move |s, result, tx| {
            let u = &mut s.pages.usage;
            u.in_flight = false;
            u.fetched = Some(Instant::now());
            let (report, error) = match result {
                Ok(report) => (Some(report), None),
                Err(e) => (u.report.take(), Some(e.to_string())),
            };
            // The status bar's poll mostly reads the same report back:
            // nothing the bar or page draws changed, so no view run.
            let changed = u.report != report || u.error != error;
            u.report = report;
            u.error = error;
            if changed && shown {
                tx.animated();
            }
            changed || shown
        },
    );
}

/// Fetch `days` of token history unless that period was read within the
/// minute (`force` skips that). A scan reads transcripts from disk, so it is
/// never polled, and every scan answers something the person did on this
/// page (opened it, picked a period, pressed Refresh): the answer lands
/// animated, so the chart morphs to the new period and the first one fades
/// in over its placeholder.
pub fn refresh_history(s: &mut State, days: u32, force: bool) {
    let u = &mut s.pages.usage;
    let fresh = u
        .history_fetched
        .is_some_and(|(d, at)| d == days && at.elapsed() < MIN_REFRESH);
    if u.history_in_flight || (fresh && !force) {
        return;
    }
    u.history_in_flight = true;
    jobs::run(
        s,
        "usage",
        move |c| async move { c.usage_history(days).await },
        move |s, result, tx| {
            tx.animated();
            let u = &mut s.pages.usage;
            u.history_in_flight = false;
            u.history_fetched = Some((days, Instant::now()));
            match result {
                Ok(history) => {
                    u.history = Some((days, history));
                    u.history_error = None;
                }
                Err(e) => u.history_error = Some(e.to_string()),
            }
        },
    );
}

/// The page became visible: load on first visit, refresh after.
pub fn opened(s: &mut State) {
    let (metric, days) = (s.pages.usage.metric, s.pages.usage.days);
    match metric {
        Metric::Limits => fetch_report(s, false, true),
        _ => refresh_history(s, days, false),
    }
}

fn set_metric(s: &mut State, metric: Metric) {
    s.pages.usage.metric = metric;
    opened(s);
}

fn set_days(s: &mut State, days: u32) {
    s.pages.usage.days = days;
    opened(s);
}

/// The period control's way in and out as the person leaves and enters
/// Limits: it slides in from the metric switch's side and fades, leaving
/// faster.
fn period_slide() -> Transition {
    Transition::opacity()
        .combined(Transition::offset(-12.0, 0.0))
        .springs(SpringPair::with_exit_ratio(motion::slide(), 0.6))
}

/// `options`' labels and the index of `current` among them, for
/// `kit::segmented`.
fn segments<T: PartialEq>(options: &[(T, &'static str)], current: T) -> (Vec<&'static str>, usize) {
    let labels = options.iter().map(|(_, l)| *l).collect();
    let ix = options.iter().position(|(v, _)| *v == current).unwrap_or(0);
    (labels, ix)
}

pub fn view(s: &State, _cx: &mut Cx<State>, k: &Kit, _layer: &mut Vec<El>) -> El {
    let p = &s.palette;
    let u = &s.pages.usage;
    let (metric, days) = (u.metric, u.days);
    let (metric_labels, metric_ix) = segments(&METRICS, metric);
    // The header keeps the height the old pill switch gave it (12 pt text,
    // 4 pt padding, 2 pt inset), so the page below does not move.
    let mut actions =
        row()
            .h(xs().line_px() + 12.0)
            .gap(8.0)
            .center_y()
            .child(design::kit::segmented(
                s,
                "usage-metric",
                &metric_labels,
                metric_ix,
                false,
                |s, ix| {
                    if let Some((m, _)) = METRICS.get(ix) {
                        set_metric(s, *m);
                    }
                },
            ));
    if metric != Metric::Limits {
        let (period_labels, period_ix) = segments(&PERIODS, days);
        actions = actions.child(
            design::kit::segmented(
                s,
                "usage-period",
                &period_labels,
                period_ix,
                false,
                |s, ix| {
                    if let Some((d, _)) = PERIODS.get(ix) {
                        set_days(s, *d);
                    }
                },
            )
            .transition(period_slide()),
        );
    }
    let loading = match metric {
        Metric::Limits => u.in_flight,
        _ => u.history_in_flight,
    };
    actions = actions.child(refresh_busy(
        k,
        "usage-refresh",
        loading,
        move |s: &mut State| {
            let (metric, days) = (s.pages.usage.metric, s.pages.usage.days);
            match metric {
                Metric::Limits => fetch_report(s, true, true),
                _ => refresh_history(s, days, true),
            }
        },
    ));

    let mut page = col().w_full().child(header_with(p, "Usage", vec![actions]));
    if metric != Metric::Limits {
        if let Some(e) = &u.history_error {
            page = page.child(error_line(p, e).key("usage-history-error"));
        }
        // One identity for Cost and Tokens (and every period), so the
        // chart's bars, shares and rows morph between them instead of the
        // view being rebuilt; the placeholder fades out under it.
        let body = match (&u.history, &u.history_error) {
            (Some((d, history)), _) => {
                history::view(s, k, history, metric, u.history_in_flight || *d != days)
                    .key("usage-history")
                    .transition(motion::fade())
            }
            (None, Some(_)) => el().key("usage-history-none"),
            (None, None) => {
                empty_state(p, "Reading the CLIs' transcripts…").key("usage-history-wait")
            }
        };
        return page_body("usage-page", page.child(body));
    }
    if let Some(e) = &u.error {
        page = page.child(error_line(p, e).key("usage-error"));
    }
    let body = match (&u.report, &u.error) {
        (None, None) => empty_state(p, "Loading usage…").key("usage-limits-wait"),
        (None, Some(_)) => el().key("usage-limits-none"),
        (Some(report), _) if report.providers.is_empty() => {
            empty_state(p, "No providers to show.").key("usage-limits-empty")
        }
        (Some(report), _) => {
            // One panel, a row per provider: the ones with windows first,
            // the ones without after them.
            let (live, idle): (Vec<_>, Vec<_>) = report
                .providers
                .iter()
                .partition(|pr| !pr.windows.is_empty());
            let now = chrono::Utc::now().timestamp_millis();
            let mut c = col()
                .key("usage-limits")
                .w_full()
                .radius(design::PANEL_RADIUS)
                .border(1.0, p.border)
                .fill(p.surface_card)
                .transition(motion::fade());
            for (ix, pr) in live.into_iter().chain(idle).enumerate() {
                if ix > 0 {
                    c = c.child(rule(p).key(format!("usage-rule-{}", pr.provider)));
                }
                c = c.child(provider_row(s, k, pr, now));
            }
            c
        }
    };
    page_body("usage-page", page.child(body))
}

fn status_text(status: UsageStatus) -> Option<&'static str> {
    match status {
        UsageStatus::Ok => None,
        UsageStatus::NotConfigured => Some("Not set up"),
        UsageStatus::Unauthorized => Some("Sign-in needed"),
        UsageStatus::RateLimited => Some("Rate limited"),
        UsageStatus::Error => Some("Unavailable"),
    }
}

/// A reading older than this is flagged: limits move within minutes.
const STALE_MS: i64 = 30 * 60 * 1000;

/// Limit windows per line of a provider's row.
const COLUMNS: usize = 3;

/// A provider's logo ids: its own id, which the brand table reads.
fn logo(s: &State, provider: &ProviderUsage, size: f32) -> El {
    design::brands::provider_logo(s, &[provider.provider.as_str()], size)
}

/// The width of a provider row's name column.
const NAME_W: f32 = 190.0;

/// The least its limits are given beside it: with less they go under it.
const WINDOWS_W: f32 = 300.0;

/// One provider: logo, name, plan and freshness on the left, a grid of its
/// limit windows on the right (or why there are none).
fn provider_row(s: &State, k: &Kit, provider: &ProviderUsage, now: i64) -> El {
    let p = &s.palette;
    let live = !provider.windows.is_empty();
    let stale = provider.fetched_at.is_some_and(|at| now - at > STALE_MS);
    let name_ink = if live { p.text } else { p.text_muted };
    let mut name = row()
        .gap(8.0)
        .center_y()
        .child(logo(s, provider, 18.0))
        .child(styled(provider.label.clone(), body_semibold(), name_ink));
    if let Some(plan) = &provider.plan {
        name = name.child(
            el().px(6.0)
                .py(1.0)
                .radius(5.0)
                .fill(p.surface_raised)
                .child(styled(plan.clone(), xs_medium(), p.text_muted)),
        );
    }
    let mut left = col().w(NAME_W).gap(6.0).child(name);
    // Under the name, in line with it (past the logo).
    let mut notes = col().pl(26.0).gap(2.0);
    if live {
        match provider.fetched_at {
            Some(at) if stale => {
                notes = notes.child(
                    styled(
                        format!("Updated {}, may be out of date", jobs::ago(from_millis(at))),
                        xs(),
                        p.warning,
                    )
                    .wrap(),
                );
            }
            Some(at) => {
                notes = notes.child(styled(
                    format!("Updated {}", jobs::ago(from_millis(at))),
                    xs(),
                    p.text_faint,
                ));
            }
            None => {}
        }
        if let Some(st) = status_text(provider.status) {
            notes = notes.child(styled(st, xs(), p.warning));
        }
        if let Some(detail) = &provider.detail {
            notes = notes.child(styled(detail.clone(), xs(), p.text_muted).wrap());
        }
        left = left.child(notes);
    }
    let right = if live {
        // Rows of COLUMNS cells, so windows line up from provider to provider.
        let mut grid = col().w_full().gap(22.0);
        if let Some(m) = &provider.message {
            grid = grid.child(styled(m.clone(), sm(), p.text_muted).wrap());
        }
        for (ix, chunk) in provider.windows.chunks(COLUMNS).enumerate() {
            let mut line = row().key(format!("windows-{ix}")).w_full().items_start();
            for w in chunk {
                line = line.child(
                    el().key(format!("window-{}", w.id))
                        .w_frac(1.0 / COLUMNS as f32)
                        .pl(28.0)
                        .child(window_tile(p, k, &provider.provider, w, now)),
                );
            }
            grid = grid.child(line);
        }
        el().grow(1.0).flex_basis(WINDOWS_W).min_w(0.0).child(grid)
    } else {
        let why = provider
            .message
            .clone()
            .or_else(|| status_text(provider.status).map(str::to_string))
            .unwrap_or_else(|| "No limits reported.".to_string());
        el().grow(1.0)
            .flex_basis(WINDOWS_W)
            .min_w(0.0)
            .pl(28.0)
            .child(styled(why, sm(), p.text_faint).w_full().wrap())
    };
    row()
        .key(format!("usage-provider-{}", provider.provider))
        .w_full()
        .px(20.0)
        .pt(if live { 20.0 } else { 14.0 })
        .pb(if live { 16.0 } else { 14.0 })
        .flex_wrap()
        .gaps(14.0, 0.0)
        .items_start()
        .child(left)
        .child(right)
}

/// One limit window: its name, the share used as the figure, the meter
/// with the pace tick, then the reset and (only when overspending) the pace.
fn window_tile(p: &Palette, k: &Kit, provider: &str, window: &UsageWindow, now: i64) -> El {
    let pct = window.used_percent.clamp(0., 100.);
    let elapsed = elapsed_share(window, now);
    // Only overspending earns a caption; the tick shows the rest.
    let ahead = elapsed.and_then(|e| ahead_of_pace(pct, e));
    let figure = row()
        .items_end()
        .gap(1.0)
        .child(
            // Keyed per window: a rolling label remembers its last text by key.
            RollingText::new(
                format!("usage-pct-{provider}-{}", window.id),
                format!("{pct:.0}"),
            )
            .font(TextStyle::new(design::styles::rem(30.0), 600.0))
            .color(figure_color(p, pct))
            .value(pct.round())
            .spring(motion::roll())
            .build(k),
        )
        .child(el().pb(5.0).child(styled("%", sm_medium(), p.text_faint)));
    let mut bar = el()
        .key("bar")
        .w_full()
        .h(6.0)
        .radius(3.0)
        .fill(p.surface_raised)
        .child(
            el().key("fill")
                .h_full()
                .w_frac(pct as f32 / 100.)
                .min_w(if pct > 0. { 6.0 } else { 0.0 })
                .radius(3.0)
                .fill(meter_color(p, pct))
                .motion(MORPH),
        );
    // Where even spending would be by now.
    if let Some(e) = elapsed {
        bar = bar.child(
            row()
                .key("pace")
                .absolute(0.0, -3.0)
                .w_full()
                .h(12.0)
                .child(el().key("lead").w_frac(e as f32).motion(MORPH))
                .child(el().w(2.0).h(12.0).radius(1.0).fill(p.text_muted)),
        );
    }
    let mut foot = col().w_full().gap(2.0);
    if let Some(at) = window.resets_at {
        foot = foot.child(styled(sentence(countdown(at)), xs(), p.text_faint).wrap());
    }
    if let Some(caption) = ahead {
        foot = foot.child(styled(caption, xs(), p.warning).wrap());
    }
    let has_foot =
        window.resets_at.is_some() || elapsed.is_some_and(|e| ahead_of_pace(pct, e).is_some());
    col()
        .w_full()
        .child(styled(window.label.clone(), sm(), p.text_muted))
        .child(el().pt(2.0).pb(10.0).child(figure))
        .child(bar)
        .child(if has_foot {
            el().w_full().pt(10.0).child(foot)
        } else {
            el()
        })
}

/// `s` with its first letter in upper case.
fn sentence(s: String) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => s,
    }
}

/// The figure stays in the text colour until a limit nears.
fn figure_color(p: &Palette, pct: f64) -> Color {
    if pct >= 70. {
        level_color(p, pct)
    } else {
        p.text
    }
}

/// The meter's fill: the text colour while there is room, then
/// [`level_color`].
fn meter_color(p: &Palette, pct: f64) -> Color {
    if pct >= 70. {
        level_color(p, pct)
    } else {
        p.text
    }
}

/// Share of the window already gone, from its reset and length.
fn elapsed_share(window: &UsageWindow, now: i64) -> Option<f64> {
    let resets = window.resets_at?;
    let length = f64::from(window.window_minutes?) * 60_000.;
    (length > 0.).then(|| ((length - (resets - now) as f64) / length).clamp(0., 1.))
}

/// t3code's pace verdict, kept only for "ahead": more than 5 points over
/// even spending for the time gone.
fn ahead_of_pace(used_pct: f64, elapsed: f64) -> Option<String> {
    let gap = used_pct - elapsed * 100.;
    (gap > 5.).then(|| format!("{gap:.0}% ahead of pace"))
}

/// Green until 70 %, amber until 90 %, then red.
pub fn level_color(p: &Palette, pct: f64) -> Color {
    // Quiet until it matters: colour only as a limit nears.
    match pct {
        x if x >= 90. => p.danger,
        x if x >= 70. => p.warning,
        _ => p.text_faint,
    }
}

fn from_millis(ms: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp_millis(ms).unwrap_or_else(chrono::Utc::now)
}

/// "2d 4h", "2h 14m", "14m", as t3code prints them; `None` once past.
pub fn short_countdown(resets_at_ms: i64) -> Option<String> {
    let secs = (resets_at_ms - chrono::Utc::now().timestamp_millis()) / 1000;
    match secs {
        s if s <= 0 => None,
        s if s < 3600 => Some(format!("{}m", (s + 59) / 60)),
        s if s < 86_400 => Some(format!("{}h {}m", s / 3600, (s % 3600) / 60)),
        s => Some(format!("{}d {}h", s / 86_400, (s % 86_400) / 3600)),
    }
}

/// "resets in 2h 14m", "resetting".
pub fn countdown(resets_at_ms: i64) -> String {
    short_countdown(resets_at_ms)
        .map(|c| format!("resets in {c}"))
        .unwrap_or_else(|| "resetting".into())
}

// --- fixtures (scenes.rs) ---

/// The Limits view with three live providers and two idle ones.
pub fn fixture_limits(s: &mut State) {
    let now = chrono::Utc::now().timestamp_millis();
    let report = serde_json::json!({ "providers": [
        { "provider": "claude_cli", "label": "Claude (work)", "status": "ok", "plan": "max",
          "fetchedAt": now - 60_000,
          "windows": [
            { "id": "5h", "label": "5-hour", "usedPercent": 72.0, "resetsAt": now + 2 * 3_600_000 + 14 * 60_000, "windowMinutes": 300 },
            { "id": "7d", "label": "Weekly", "usedPercent": 31.0, "resetsAt": now + 4 * 86_400_000, "windowMinutes": 10080 },
            { "id": "7d_fable", "label": "Weekly Fable", "usedPercent": 48.0, "resetsAt": now + 4 * 86_400_000, "windowMinutes": 10080 }
          ] },
        { "provider": "codex", "label": "Codex", "status": "ok", "plan": "plus",
          "fetchedAt": now - 45 * 60_000, "detail": "2 spare resets",
          "windows": [
            { "id": "5h", "label": "5-hour", "usedPercent": 94.0, "resetsAt": now + 20 * 60_000, "windowMinutes": 300 }
          ] },
        { "provider": "zai", "label": "Z.ai", "status": "ok", "fetchedAt": now - 5 * 60_000,
          "windows": [ { "id": "month", "label": "Monthly", "usedPercent": 12.0 } ] },
        { "provider": "antigravity", "label": "Antigravity", "status": "not_configured" },
        { "provider": "muse", "label": "Muse Code", "status": "unauthorized",
          "message": "The token was rejected; sign in to Muse Code again." }
    ]});
    match serde_json::from_value(report) {
        Ok(r) => s.pages.usage.report = Some(r),
        Err(e) => tracing::warn!(error = %e, "usage fixture does not decode"),
    }
    s.pages.usage.fetched = Some(Instant::now());
    design::brands::preload(
        s,
        &["claude_cli", "codex", "zai", "antigravity", "muse"],
        18.,
    );
}

/// The Cost view over 30 days, with idle compactions.
pub fn fixture_history(s: &mut State, metric: Metric) {
    match history::fixture(30) {
        Ok(h) => s.pages.usage.history = Some((30, h)),
        Err(e) => tracing::warn!(error = %e, "usage history fixture does not decode"),
    }
    s.pages.usage.history_fetched = Some((30, Instant::now()));
    s.pages.usage.metric = metric;
    s.pages.usage.days = 30;
}

/// Refresh the shared usage report (the status bar's name for [`refresh`]).
pub fn refresh_report(s: &mut State, force: bool) {
    refresh(s, force);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pace_flags_only_overspending() {
        assert_eq!(ahead_of_pace(60., 0.5), Some("10% ahead of pace".into()));
        assert_eq!(ahead_of_pace(52., 0.5), None);
    }

    #[test]
    fn countdowns_read_like_t3code() {
        let now = chrono::Utc::now().timestamp_millis();
        assert_eq!(short_countdown(now - 1000), None);
        assert_eq!(countdown(now - 1000), "resetting");
        assert_eq!(
            short_countdown(now + 14 * 60_000 + 30_000),
            Some("15m".into())
        );
    }
}
