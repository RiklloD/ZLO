//! The balancing laboratory: many matches without a picture, what they add up
//! to, and candidates for a change side by side over the same matches.
//!
//! The game brings a command that plays (`simulate` in `zlo/game.json`) and
//! prints one JSON object per match (`guide simulate`). Everything said here
//! is about bots: whether it is fun is for a person to feel.

use std::collections::BTreeMap;
use std::time::Duration;

use ironclaw_product_contracts::games::GameCaller;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::error::{Answer, GameError, args};
use crate::project::{self, Manifest, now_ms};
use crate::run;
use crate::{Found, Inner};

const MAX_RUNS: u64 = 200_000;
const RUNS_WITHIN: Duration = Duration::from_secs(1_800);
const MAX_CANDIDATES: usize = 8;
const BARS: usize = 16;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Simulate {
    runs: Option<u64>,
    seed: Option<u64>,
    title: String,
    question: String,
    params: Map<String, Value>,
    /// Each is `{"name", "params", "note"?}`: played over the same seeds as the
    /// game as it stands.
    candidates: Vec<Candidate>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Candidate {
    name: String,
    note: String,
    params: Map<String, Value>,
}

pub(crate) fn all(found: &Found) -> Answer {
    Ok(json!({"labs": list(&found.dir)}))
}

/// The laboratory's reports, newest first, without their numbers.
pub(crate) fn list(dir: &std::path::Path) -> Vec<Value> {
    let Ok(entries) = std::fs::read_dir(dir.join(project::FOLDER).join("labs")) else {
        return Vec::new(); // silent-ok: a game nothing was simulated of has no such folder
    };
    let mut labs: Vec<Value> = entries
        .flatten()
        .filter_map(|e| {
            let name = format!("labs/{}", e.file_name().to_string_lossy());
            let lab: Value = project::read(dir, &name).ok().flatten()?; // silent-ok: one that cannot be read is left out
            Some(json!({
                "id": lab["id"], "title": lab["title"], "question": lab["question"],
                "wall": lab["wall"], "runs": lab["runs"],
                "candidates": lab["results"].as_array().map_or(0, Vec::len),
                "headline": lab["headline"],
            }))
        })
        .collect();
    labs.sort_by_key(|l| std::cmp::Reverse(l["wall"].as_i64().unwrap_or(0)));
    labs
}

pub(crate) fn one(found: &Found, raw: &Value) -> Answer {
    let id = raw["lab"].as_str().unwrap_or_default();
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(GameError::invalid(
            "lab is required: an id from action=labs",
        ));
    }
    let lab: Option<Value> = project::read(&found.dir, &format!("labs/{id}.json"))?;
    lab.map(|lab| json!({"lab": lab}))
        .ok_or_else(|| GameError::not_found(format!("No report {id}.")))
}

impl Inner {
    pub(crate) async fn simulate(&self, caller: &GameCaller, found: &Found, raw: &Value) -> Answer {
        let a: Simulate = args(raw)?;
        let manifest = Manifest::read(&found.dir)?;
        let line = manifest
            .simulate
            .or_else(|| {
                found
                    .dir
                    .join("zlo/headless.mjs")
                    .is_file()
                    .then(|| crate::moments::SIM.to_string())
            })
            .ok_or_else(|| {
                GameError::new(
                    "no_simulation",
                    "This game cannot be played without a picture yet. Put its rules behind \
                     zlo/headless.mjs, or name a command as `simulate` in zlo/game.json \
                     (guide simulate).",
                )
            })?;
        self.allowed(caller, found, &[&line], raw)?;
        let runs = a.runs.unwrap_or(1_000).clamp(1, MAX_RUNS);
        let seed = a.seed.unwrap_or(1);
        if a.candidates.len() > MAX_CANDIDATES {
            return Err(GameError::invalid(format!(
                "at most {MAX_CANDIDATES} candidates at once"
            )));
        }
        let mut lines = vec![Candidate {
            name: "as it is".into(),
            note: String::new(),
            params: a.params.clone(),
        }];
        for mut candidate in a.candidates {
            // What holds for all of them, and then its own.
            let mut params = a.params.clone();
            params.extend(std::mem::take(&mut candidate.params));
            candidate.params = params;
            if candidate.name.trim().is_empty() {
                candidate.name = format!("candidate {}", lines.len());
            }
            lines.push(candidate);
        }
        let mut results = Vec::new();
        for candidate in &lines {
            self.with_session(found.id(), |s| {
                s.log(
                    "zlo",
                    format!("simulating {runs} matches: {}", candidate.name),
                );
            });
            self.touch(found.id());
            let matches = play(&line, &found.dir, runs, seed, &candidate.params).await?;
            let mut summary = summary(&matches);
            summary["name"] = json!(candidate.name);
            summary["note"] = json!(candidate.note);
            summary["params"] = json!(candidate.params);
            results.push(summary);
        }
        if let Some((first, rest)) = results.split_first_mut() {
            for other in rest {
                other["against"] = against(first, other);
            }
        }
        let id = project::id("lab");
        let lab = json!({
            "id": id,
            "title": if a.title.trim().is_empty() { "Simulation" } else { a.title.trim() },
            "question": a.question,
            "wall": now_ms(),
            "build": crate::moments::build_of(&found.dir).await,
            "runs": runs,
            "seed": seed,
            "headline": headline(&results),
            "results": results,
            "caution": "These are bots. A balanced game can still be boring: play what looks best.",
        });
        project::write(&found.dir, &format!("labs/{id}.json"), &lab)?;
        self.touch_project(found.id());
        Ok(json!({"lab": lab}))
    }
}

async fn play(
    line: &str,
    dir: &std::path::Path,
    runs: u64,
    seed: u64,
    params: &Map<String, Value>,
) -> Result<Vec<Value>, GameError> {
    let folder = project::local(dir)?;
    // In a file: what a value holds is never read by a shell.
    let given = folder.join(format!("{}.json", project::id("params")));
    project::write_json(&given, params)?;
    let name = format!(
        "zlo/local/{}",
        given.file_name().unwrap_or_default().to_string_lossy()
    );
    let line = format!("{line} --runs {runs} --seed {seed} --params {name}");
    let done = run::to_the_end(&line, dir, RUNS_WITHIN).await;
    if let Err(error) = std::fs::remove_file(&given) {
        tracing::debug!(%error, "the file with a simulation's numbers was left behind");
    }
    let done = done?;
    let matches: Vec<Value> = done
        .out
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(Value::is_object)
        .collect();
    if done.code != 0 || matches.is_empty() {
        return Err(GameError::new(
            "simulation_broke",
            format!("`{line}` ended with {}:\n{}", done.code, done.tail()),
        ));
    }
    Ok(matches)
}

/// The spread of a number over all matches.
fn spread(mut values: Vec<f64>) -> Value {
    values.retain(|v| v.is_finite());
    values.sort_by(f64::total_cmp);
    let (Some(first), Some(last)) = (values.first().copied(), values.last().copied()) else {
        return Value::Null;
    };
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    let wide = (last - first) / BARS as f64;
    let mut bars = vec![0u64; if wide > 0.0 { BARS } else { 1 }];
    for v in &values {
        let ix = if wide > 0.0 {
            ((v - first) / wide) as usize
        } else {
            0
        };
        let last = bars.len() - 1;
        bars[ix.min(last)] += 1;
    }
    json!({
        "n": values.len(), "mean": round(mean), "min": round(first), "max": round(last),
        "p10": round(at(&values, 0.1)), "p50": round(at(&values, 0.5)), "p90": round(at(&values, 0.9)),
        "bars": bars,
    })
}

/// The value `part` of the way through sorted `values`.
pub(crate) fn at(values: &[f64], part: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let place = part * (values.len() - 1) as f64;
    let (low, high) = (place.floor() as usize, place.ceil() as usize);
    values[low] + (values[high] - values[low]) * (place - low as f64)
}

pub(crate) fn round(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

/// How often something won, and between which shares its true one lies (95 %,
/// Wilson): a pick seen twice says little.
#[derive(Default, Clone)]
struct Won {
    seen: u64,
    won: f64,
}

impl Won {
    fn view(&self, name: &str, of: f64) -> Value {
        let n = self.seen as f64;
        let share = self.won / n.max(1.0);
        let z = 1.96_f64;
        let middle = (share + z * z / (2.0 * n)) / (1.0 + z * z / n);
        let half = z * ((share * (1.0 - share) + z * z / (4.0 * n)) / n).sqrt() / (1.0 + z * z / n);
        json!({
            "name": name, "seen": self.seen, "pick_rate": round(n / of.max(1.0)),
            "win_rate": round(share), "low": round((middle - half).max(0.0)),
            "high": round((middle + half).min(1.0)),
        })
    }
}

/// What the matches add up to.
///
/// A match is `{"winner": <side index or name, null for a draw>, "sides":
/// [{"name"?, "picks": [names], ...numbers}], ...numbers and words}`. Everything
/// but `winner` and `sides` is optional and added up by its kind.
fn summary(matches: &[Value]) -> Value {
    let total = matches.len() as f64;
    let mut numbers: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    let mut words: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
    let mut seats: BTreeMap<usize, Won> = BTreeMap::new();
    let mut picks: BTreeMap<String, Won> = BTreeMap::new();
    let mut pairs: BTreeMap<(String, String), Won> = BTreeMap::new();
    let mut winning: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    let mut losing: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    let mut draws = 0u64;
    let mut played_sides = 0u64;
    for m in matches {
        let Some(fields) = m.as_object() else {
            continue;
        };
        for (key, value) in fields {
            if matches!(key.as_str(), "winner" | "sides" | "seed") {
                continue;
            }
            if let Some(n) = value.as_f64() {
                numbers.entry(key.clone()).or_default().push(n);
            } else if let Some(word) = value.as_str() {
                *words
                    .entry(key.clone())
                    .or_default()
                    .entry(word.into())
                    .or_default() += 1;
            } else if let Some(yes) = value.as_bool() {
                numbers
                    .entry(key.clone())
                    .or_default()
                    .push(f64::from(u8::from(yes)));
            }
        }
        let sides = m["sides"].as_array().map(Vec::as_slice).unwrap_or_default();
        let winner = m["winner"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .or_else(|| {
                let name = m["winner"].as_str()?;
                sides.iter().position(|s| s["name"] == name)
            });
        if winner.is_none() && !sides.is_empty() {
            draws += 1;
        }
        for (seat, side) in sides.iter().enumerate() {
            played_sides += 1;
            let won = match winner {
                Some(w) => f64::from(u8::from(w == seat)),
                None => 0.5,
            };
            let count = |entry: &mut Won| {
                entry.seen += 1;
                entry.won += won;
            };
            count(seats.entry(seat).or_default());
            let mut own: Vec<String> = side["picks"]
                .as_array()
                .map(|p| p.iter().map(word_of).collect())
                .unwrap_or_default();
            own.sort();
            own.dedup();
            for (i, pick) in own.iter().enumerate() {
                count(picks.entry(pick.clone()).or_default());
                for other in &own[i + 1..] {
                    count(pairs.entry((pick.clone(), other.clone())).or_default());
                }
            }
            for (key, value) in side.as_object().into_iter().flatten() {
                if let Some(n) = value.as_f64() {
                    let sorted = if won > 0.5 { &mut winning } else { &mut losing };
                    sorted.entry(key.clone()).or_default().push(n);
                }
            }
        }
    }
    let sides = played_sides as f64;
    let mut pick_views: Vec<Value> = picks
        .iter()
        .map(|(name, won)| won.view(name, sides))
        .collect();
    by(&mut pick_views, "win_rate");
    // A pair says something of its own where it wins more than its parts do.
    let mut pair_views: Vec<Value> = pairs
        .iter()
        .filter(|(_, won)| won.seen >= 20)
        .map(|((a, b), won)| {
            let alone = |name: &str| {
                picks
                    .get(name)
                    .map_or(0.5, |w| w.won / (w.seen as f64).max(1.0))
            };
            let mut view = won.view(&format!("{a} + {b}"), sides);
            let together = won.won / (won.seen as f64).max(1.0);
            view["synergy"] = json!(round(together - alone(a).max(alone(b))));
            view
        })
        .collect();
    by(&mut pair_views, "synergy");
    pair_views.truncate(12);
    let fair = if seats.is_empty() {
        0.0
    } else {
        1.0 / seats.len() as f64
    };
    let spreads = |sorted: BTreeMap<String, Vec<f64>>| {
        sorted
            .into_iter()
            .map(|(name, values)| (name, spread(values)))
            .collect::<Map<String, Value>>()
    };
    json!({
        "matches": matches.len(),
        "draws": round(draws as f64 / total.max(1.0)),
        "seats": seats.iter().map(|(seat, won)| {
            let mut view = won.view(&format!("seat {}", seat + 1), total);
            view["advantage"] = json!(round(won.won / (won.seen as f64).max(1.0) - fair));
            view
        }).collect::<Vec<_>>(),
        "picks": pick_views,
        "pairs": pair_views,
        "numbers": spreads(numbers),
        "winners": spreads(winning),
        "losers": spreads(losing),
        "words": words,
        "warnings": warnings(&pick_views, fair, matches.len()),
    })
}

fn word_of(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_string)
}

fn by(views: &mut [Value], key: &str) {
    views.sort_by(|a, b| {
        b[key]
            .as_f64()
            .unwrap_or(0.0)
            .total_cmp(&a[key].as_f64().unwrap_or(0.0))
    });
}

/// What stands out enough to be said, and is more than chance.
fn warnings(picks: &[Value], fair: f64, matches: usize) -> Vec<Value> {
    let mut out = Vec::new();
    for pick in picks {
        let get = |key: &str| pick[key].as_f64().unwrap_or(0.0);
        let name = pick["name"].as_str().unwrap_or_default();
        if get("low") > fair + 0.05 {
            out.push(json!({"kind": "dominant", "name": name,
                "text": format!("{name} wins {:.0} % of its matches", get("win_rate") * 100.0)}));
        } else if get("high") < fair - 0.05 {
            out.push(json!({"kind": "weak", "name": name,
                "text": format!("{name} wins only {:.0} %", get("win_rate") * 100.0)}));
        }
        if get("pick_rate") < 0.02 && picks.len() > 4 {
            out.push(json!({"kind": "unused", "name": name,
                "text": format!("{name} is hardly ever picked")}));
        }
    }
    if matches < 200 {
        out.push(json!({"kind": "few", "text": format!("{matches} matches say little: run more")}));
    }
    out
}

/// What a candidate changed, against the game as it stands.
fn against(before: &Value, now: &Value) -> Value {
    let rates = |of: &Value| -> BTreeMap<String, f64> {
        of["picks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| Some((p["name"].as_str()?.to_string(), p["win_rate"].as_f64()?)))
            .collect()
    };
    let (a, b) = (rates(before), rates(now));
    let mut picks: Vec<Value> = b
        .iter()
        .filter_map(|(name, rate)| {
            let by = rate - a.get(name)?;
            (by.abs() >= 0.005).then(|| json!({"name": name, "by": round(by)}))
        })
        .collect();
    by(&mut picks, "by");
    let means: Map<String, Value> = now["numbers"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, spread)| {
            let by = spread["mean"].as_f64()? - before["numbers"][name]["mean"].as_f64()?;
            Some((name.clone(), json!(round(by))))
        })
        .collect();
    // The same seeds and the same result to the digit: its numbers are not the game's.
    let nothing = ["picks", "winners", "losers", "numbers", "words"]
        .iter()
        .all(|part| now[*part] == before[*part]);
    json!({
        "changed_nothing": nothing,
        "picks": picks,
        "numbers": means,
        "unevenness": {"before": round(unevenness(&a)), "now": round(unevenness(&b))},
    })
}

/// How far win rates lie apart: 0 where every pick wins as often.
fn unevenness(rates: &BTreeMap<String, f64>) -> f64 {
    if rates.is_empty() {
        return 0.0;
    }
    let mean = rates.values().sum::<f64>() / rates.len() as f64;
    (rates.values().map(|r| (r - mean).powi(2)).sum::<f64>() / rates.len() as f64).sqrt()
}

fn headline(results: &[Value]) -> String {
    let Some(first) = results.first() else {
        return String::new();
    };
    let best = results
        .iter()
        .skip(1)
        .filter_map(|r| {
            Some((
                r["name"].as_str()?,
                r["against"]["unevenness"]["now"].as_f64()?,
            ))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1));
    let before = results
        .get(1)
        .and_then(|r| r["against"]["unevenness"]["before"].as_f64());
    let idle: Vec<&str> = results
        .iter()
        .filter(|r| r["against"]["changed_nothing"] == true)
        .filter_map(|r| r["name"].as_str())
        .collect();
    if !idle.is_empty() {
        return format!(
            "{} changed nothing: are its numbers named as the game names them (action=params)?",
            idle.join(" and ")
        );
    }
    match (best, before) {
        (Some((name, now)), Some(before)) if now < before => {
            format!("{name} is the most even ({before:.3} → {now:.3})")
        }
        (Some(_), _) => "No candidate is more even than the game as it is".into(),
        _ => first["warnings"][0]["text"]
            .as_str()
            .unwrap_or("Nothing stands out")
            .to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 400 matches: `rogue` wins whatever its seat is, `cook` never does.
    fn matches(rogue: bool) -> Vec<Value> {
        (0..400u64)
            .map(|i| {
                let seat = i % 2;
                let mut picks = [json!(["knight"]), json!(["cook"])];
                if rogue {
                    picks[0] = json!(["rogue", "knight"]);
                }
                if seat == 1 {
                    picks.reverse();
                }
                json!({"winner": seat, "turns": 10 + i % 5, "map": if i % 4 == 0 { "ice" } else { "sand" },
                    "sides": [{"picks": picks[0], "gold": 3}, {"picks": picks[1], "gold": 2}]})
            })
            .collect()
    }

    #[test]
    fn a_pick_that_always_wins_is_called_dominant_and_the_seat_is_not() {
        let s = summary(&matches(true));
        assert_eq!(s["picks"][0]["win_rate"], 1.0);
        let kinds: Vec<&str> = s["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|w| w["kind"].as_str())
            .collect();
        assert!(
            kinds.contains(&"dominant") && kinds.contains(&"weak"),
            "{kinds:?}"
        );
        assert_eq!(s["seats"][0]["advantage"], 0.0);
        assert_eq!(s["numbers"]["turns"]["p50"], 12.0);
        assert_eq!(s["words"]["map"]["ice"], 100);
    }

    #[test]
    fn a_candidate_is_measured_against_the_game_as_it_stands() {
        let (before, now) = (summary(&matches(true)), summary(&matches(false)));
        let diff = against(&before, &now);
        // A pick that is gone is no change of its rate.
        assert!(
            diff["picks"]
                .as_array()
                .unwrap()
                .iter()
                .all(|p| p["name"] != "rogue")
        );
        assert_eq!(diff["numbers"]["turns"], 0.0);
        assert_eq!(diff["changed_nothing"], false);
        assert_eq!(against(&before, &before)["changed_nothing"], true);
    }

    #[test]
    fn a_draw_is_half_a_win_for_both() {
        let s = summary(&[json!({"winner": null, "sides": [{"picks": ["a"]}, {"picks": ["b"]}]})]);
        assert_eq!(s["draws"], 1.0);
        assert_eq!(s["picks"][0]["win_rate"], 0.5);
    }
}
