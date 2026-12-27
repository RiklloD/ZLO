//! What a stretch of play cost: frame times, their spikes and what went on at
//! each, and whether the game keeps to its budgets.

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use ironclaw_product_contracts::games::GameCaller;
use serde_json::{Value, json};

use crate::error::{Answer, GameError};
use crate::lab::{at, round};
use crate::live::{Event, Perf};
use crate::project::Budgets;
use crate::{Found, Inner};

/// What the samples between `from` and `to` (the game's clock) say.
pub(crate) fn report(samples: &[Perf], events: &[Event]) -> Value {
    let mut frames: Vec<f64> = samples
        .iter()
        .flat_map(|s| s.ms.iter().map(|ms| f64::from(*ms)))
        .collect();
    if frames.is_empty() {
        return json!({"frames": 0});
    }
    let mean = frames.iter().sum::<f64>() / frames.len() as f64;
    frames.sort_by(f64::total_cmp);
    let median = at(&frames, 0.5);
    let most = |pick: fn(&Perf) -> Option<f64>| {
        samples
            .iter()
            .filter_map(pick)
            .max_by(f64::total_cmp)
            .map(round)
    };
    let mut marks: BTreeMap<&str, (f64, u64)> = BTreeMap::new();
    for sample in samples {
        for (name, ms) in &sample.marks {
            let entry = marks.entry(name).or_default();
            entry.0 += ms;
            entry.1 += 1;
        }
    }
    let mut parts: Vec<Value> = marks
        .iter()
        .map(|(name, (ms, n))| json!({"name": name, "ms": round(ms / (*n).max(1) as f64)}))
        .collect();
    parts.sort_by(|a, b| {
        b["ms"]
            .as_f64()
            .unwrap_or(0.0)
            .total_cmp(&a["ms"].as_f64().unwrap_or(0.0))
    });
    json!({
        "frames": frames.len(),
        "fps": round(samples.iter().map(|s| s.fps).sum::<f64>() / samples.len().max(1) as f64),
        "frame_ms": {
            "mean": round(mean), "p50": round(median), "p95": round(at(&frames, 0.95)),
            "p99": round(at(&frames, 0.99)), "worst": round(at(&frames, 1.0)),
        },
        "draw_calls": most(|s| s.draws),
        "triangles": most(|s| s.triangles),
        "entities": most(|s| s.entities),
        "memory_mb": most(|s| s.memory_mb),
        "texture_mb": most(|s| s.texture_mb),
        "memory_grew_mb": grew(samples),
        "parts": parts,
        "spikes": spikes(samples, events, median),
        "follows": follows(samples),
    })
}

/// Memory at the end against the beginning, by the lowest of each fifth: a
/// collector's ups and downs are no growth.
fn grew(samples: &[Perf]) -> Option<f64> {
    let held: Vec<f64> = samples.iter().filter_map(|s| s.memory_mb).collect();
    if held.len() < 10 {
        return None;
    }
    let fifth = held.len() / 5;
    let low = |part: &[f64]| part.iter().copied().min_by(f64::total_cmp).unwrap_or(0.0);
    Some(round(
        low(&held[held.len() - fifth..]) - low(&held[..fifth]), // safety: numbers, not text
    ))
}

/// The worst frames, at most eight, and what the game said just before each.
fn spikes(samples: &[Perf], events: &[Event], median: f64) -> Vec<Value> {
    let bar = (median * 2.0).max(median + 6.0);
    let mut worst: Vec<(f64, &Perf)> = samples
        .iter()
        .filter_map(|s| {
            let ms = s.ms.iter().copied().fold(0.0f32, f32::max);
            (f64::from(ms) > bar).then_some((f64::from(ms), s))
        })
        .collect();
    worst.sort_by(|a, b| b.0.total_cmp(&a.0));
    worst.truncate(8);
    worst
        .into_iter()
        .map(|(ms, s)| {
            let near: Vec<Value> = events
                .iter()
                .filter(|e| e.at >= s.at - 400.0 && e.at <= s.at + 20.0)
                .rev()
                .take(6)
                .map(|e| json!({"kind": e.kind, "text": e.text, "at": e.at}))
                .collect();
            json!({
                "at": s.at, "ms": round(ms), "entities": s.entities, "draws": s.draws,
                "marks": s.marks, "events": near,
            })
        })
        .collect()
}

/// What the frame time goes along with: a number near 1 rises with it.
fn follows(samples: &[Perf]) -> Value {
    let of = |pick: fn(&Perf) -> Option<f64>| {
        let pairs: Vec<(f64, f64)> = samples
            .iter()
            .filter(|s| !s.ms.is_empty())
            .filter_map(|s| {
                let mean = s.ms.iter().map(|ms| f64::from(*ms)).sum::<f64>() / s.ms.len() as f64;
                Some((pick(s)?, mean))
            })
            .collect();
        correlation(&pairs).map(round)
    };
    json!({
        "entities": of(|s| s.entities), "draw_calls": of(|s| s.draws),
        "triangles": of(|s| s.triangles), "memory_mb": of(|s| s.memory_mb),
    })
}

fn correlation(pairs: &[(f64, f64)]) -> Option<f64> {
    if pairs.len() < 8 {
        return None;
    }
    let n = pairs.len() as f64;
    let (mx, my) = (
        pairs.iter().map(|p| p.0).sum::<f64>() / n,
        pairs.iter().map(|p| p.1).sum::<f64>() / n,
    );
    let (mut both, mut x, mut y) = (0.0, 0.0, 0.0);
    for (a, b) in pairs {
        both += (a - mx) * (b - my);
        x += (a - mx).powi(2);
        y += (b - my).powi(2);
    }
    // What never changes goes along with nothing.
    (x > 1e-9 && y > 1e-9).then(|| both / (x * y).sqrt())
}

/// Each budget that is set, and whether `report` keeps to it.
pub(crate) fn against_budgets(budgets: &Budgets, report: &Value) -> Vec<Value> {
    let lines = [
        (
            "frame_ms_p95",
            budgets.frame_ms_p95,
            &report["frame_ms"]["p95"],
        ),
        (
            "frame_ms_worst",
            budgets.frame_ms_worst,
            &report["frame_ms"]["worst"],
        ),
        ("draw_calls", budgets.draw_calls, &report["draw_calls"]),
        ("entities", budgets.entities, &report["entities"]),
        ("memory_mb", budgets.memory_mb, &report["memory_mb"]),
        ("texture_mb", budgets.texture_mb, &report["texture_mb"]),
        ("triangles", budgets.triangles, &report["triangles"]),
    ];
    lines
        .into_iter()
        .filter_map(|(name, most, is)| {
            let most = most?;
            let is = is.as_f64();
            Some(json!({
                "name": name, "most": most, "is": is,
                // What was not measured is not kept.
                "holds": is.map(|is| is <= most),
            }))
        })
        .collect()
}

/// The samples from `from` to `to` on the game's clock, heard since `since`,
/// back to where that clock last jumped: before that lies another run of the
/// same seconds.
fn last_run(all: &VecDeque<Perf>, from: f64, to: f64, since: i64) -> Vec<Perf> {
    let mut run: Vec<Perf> = Vec::new();
    for sample in all.iter().rev() {
        let jumped = run.last().is_some_and(|later| sample.at > later.at);
        if jumped || sample.wall < since || sample.at < from {
            break;
        }
        if sample.at <= to {
            run.push(sample.clone());
        }
    }
    run.reverse();
    run
}

impl Inner {
    /// Measures `seconds` of play from now, or a moment played again.
    pub(crate) async fn profile(&self, found: &Found, raw: &Value) -> Answer {
        let client = raw["client"].as_str();
        let clock = |s: &crate::live::Session| s.client(client).map_or(0.0, |c| c.status.at);
        // The game's clock goes back with a moment or on the timeline: what was
        // measured then counts from now, by the clock on the wall.
        let since = crate::project::now_ms();
        let (from, since, replay) = if raw["moment"].is_string() {
            let replayed = self
                .replay(found, &json!({"moment": raw["moment"], "client": client}))
                .await?;
            let moment = crate::moments::load(found, raw["moment"].as_str().unwrap_or_default())?;
            (moment.from, since, replayed["result"].clone())
        } else if let Some(back) = raw["last_seconds"].as_f64() {
            let now = self.with_session(found.id(), |s| clock(s));
            (
                now - back.clamp(1.0, 600.0) * 1_000.0,
                i64::MIN,
                Value::Null,
            )
        } else {
            let from = self.with_session(found.id(), |s| {
                s.client(client)
                    .filter(|c| !c.gone && c.hello.is_some())
                    .map(|c| c.status.at)
            });
            let from = from.ok_or_else(|| {
                GameError::new(
                    "not_running",
                    "The game is not running. action=play starts it.",
                )
            })?;
            let seconds = raw["seconds"].as_f64().unwrap_or(5.0).clamp(1.0, 120.0);
            tokio::time::sleep(Duration::from_secs_f64(seconds)).await;
            (from, since, Value::Null)
        };
        let (samples, events) = self.with_session(found.id(), |s| {
            let to = clock(s) + 1.0;
            let Some(c) = s.client(client) else {
                return (Vec::new(), Vec::new());
            };
            let samples = last_run(&c.perf, from, to, since);
            let begun = samples.first().map_or(i64::MAX, |p| p.wall);
            let events: Vec<Event> = s
                .events
                .iter()
                .filter(|e| e.client == c.id && e.at >= from && e.at <= to)
                // An event is told a moment before the sample it falls into.
                .filter(|e| e.wall >= begun.saturating_sub(1_000).max(since))
                .cloned()
                .collect();
            (samples, events)
        });
        let report = report(&samples, &events);
        let budgets = against_budgets(&found.manifest()?.budgets, &report);
        Ok(json!({"profile": report, "budgets": budgets, "replay": replay}))
    }

    /// Everything a change has to keep: budgets, the design's rules, the
    /// tests made of moments, the game's own tests.
    pub(crate) async fn check(&self, caller: &GameCaller, found: &Found, raw: &Value) -> Answer {
        let manifest = found.manifest()?;
        let mut lines: Vec<&str> = Vec::new();
        if crate::moments::has_tests(found) {
            lines.push(crate::moments::SIM);
        }
        lines.extend(manifest.test.as_deref());
        self.allowed(caller, found, &lines, raw)?;
        let running = self.with_session(found.id(), |s| {
            s.client(raw["client"].as_str())
                .is_some_and(|c| !c.gone && c.perf.len() > 5)
        });
        let budgets = if running {
            let measured = self
                .profile(found, &json!({"last_seconds": 20, "client": raw["client"]}))
                .await?;
            measured["budgets"].clone()
        } else {
            json!([])
        };
        let rules = crate::design::in_doubt(found)?;
        let moments = crate::moments::run_tests(found, None).await?;
        let own = match &manifest.test {
            Some(line) => {
                let done =
                    crate::run::to_the_end(line, &found.dir, Duration::from_secs(600)).await?;
                json!({"passed": done.code == 0, "command": line,
                    "said": if done.code == 0 { String::new() } else { done.tail() }})
            }
            None => Value::Null,
        };
        let holds = budgets
            .as_array()
            .is_none_or(|b| b.iter().all(|x| x["holds"] != false))
            && moments["failed"].as_u64().unwrap_or(0) == 0
            && own["passed"] != false;
        Ok(json!({
            "holds": holds, "budgets": budgets, "measured": running,
            "rules_in_doubt": rules, "moments": moments, "tests": own,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(at: f64, ms: f32, entities: f64) -> Perf {
        Perf {
            at,
            ms: vec![ms; 4],
            entities: Some(entities),
            ..Perf::default()
        }
    }

    #[test]
    fn a_stutter_is_found_with_what_went_on_just_before_it() {
        let mut samples: Vec<Perf> = (0..40)
            .map(|i| sample(f64::from(i) * 100.0, 8.0, 10.0))
            .collect();
        samples[20] = sample(2_000.0, 48.0, 60.0);
        let events = [Event {
            at: 1_900.0,
            kind: "wave".into(),
            text: "30 enemies".into(),
            ..Event::default()
        }];
        let r = report(&samples, &events);
        assert_eq!(r["spikes"].as_array().unwrap().len(), 1);
        assert_eq!(r["spikes"][0]["events"][0]["text"], "30 enemies");
        assert!(r["follows"]["entities"].as_f64().unwrap() > 0.9);
        let budgets = Budgets {
            frame_ms_worst: Some(16.0),
            draw_calls: Some(100.0),
            ..Budgets::default()
        };
        let kept = against_budgets(&budgets, &r);
        assert_eq!(kept[0]["holds"], false);
        assert!(
            kept[1]["holds"].is_null(),
            "nothing measured is nothing kept"
        );
    }
}
