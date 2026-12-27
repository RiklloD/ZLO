//! List prices, ported from t3code (MIT, `apps/server/src/usage/usagePricing.ts`):
//! LiteLLM's public `model_prices_and_context_window.json`, with cache read
//! and write rates (5-minute and 1-hour writes), fast and ultrafast speeds,
//! and long-context tiers. A bare model name takes the model maker's own
//! price over a cloud's or a reseller's.

use std::collections::HashMap;

use serde_json::{Map, Value};

use super::{Record, Speed, Totals};

/// LiteLLM's price file through jsDelivr's mirror of its repository.
pub(super) const PRICES_HOST: &str = "cdn.jsdelivr.net";
pub(super) const PRICES_URL: &str =
    "https://cdn.jsdelivr.net/gh/BerriAI/litellm@main/model_prices_and_context_window.json";

/// LiteLLM prefixes for the model makers' own APIs.
const FIRST_PARTY: &[&str] = &[
    "anthropic",
    "deepseek",
    "gemini",
    "meta",
    "mistral",
    "openai",
    "xai",
];

/// Synthetic messages are unbilled; bare family names are ambiguous.
const UNPRICEABLE: &[&str] = &[
    "<synthetic>",
    "synthetic",
    "opus",
    "sonnet",
    "haiku",
    "fable",
];

/// Dollars per token.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct TokenRates {
    pub(super) input: f64,
    pub(super) output: f64,
    pub(super) cache_read: f64,
    pub(super) cache_write: f64,
    /// Cache writes with a 1-hour TTL; the 5-minute rate when unpublished.
    pub(super) cache_write_1h: f64,
}

#[derive(Debug, Clone, PartialEq)]
struct SpeedRates {
    standard: TokenRates,
    fast: Option<TokenRates>,
    ultrafast: Option<TokenRates>,
}

/// A model's rates; a request whose prompt exceeds a tier's threshold bills
/// every token at that tier.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ModelRate {
    base: SpeedRates,
    /// `(threshold tokens, rates)`, by descending threshold.
    tiers: Vec<(u64, SpeedRates)>,
}

pub(super) type RateTable = HashMap<String, ModelRate>;

fn number(entry: &Map<String, Value>, key: &str) -> Option<f64> {
    entry.get(key)?.as_f64().filter(|n| n.is_finite())
}

/// Missing cache rates fall back to input pricing (scaled like the standard
/// rate's when one is given), and a missing 1-hour write to the 5-minute one.
fn token_rates(
    entry: &Map<String, Value>,
    suffix: &str,
    standard: Option<&TokenRates>,
    output_fallback: Option<f64>,
) -> Option<TokenRates> {
    let input = number(entry, &format!("input_cost_per_token{suffix}"))?;
    let output = number(entry, &format!("output_cost_per_token{suffix}")).or(output_fallback)?;
    let cache = |name: &str, pick: fn(&TokenRates) -> f64, fallback: f64| {
        number(entry, &format!("{name}{suffix}")).unwrap_or_else(|| match standard {
            Some(s) if s.input > 0. => pick(s) / s.input * input,
            _ => fallback,
        })
    };
    let cache_write = cache("cache_creation_input_token_cost", |r| r.cache_write, input);
    Some(TokenRates {
        input,
        output,
        cache_read: cache("cache_read_input_token_cost", |r| r.cache_read, input),
        cache_write,
        cache_write_1h: cache(
            "cache_creation_input_token_cost_above_1hr",
            |r| r.cache_write_1h,
            cache_write,
        ),
    })
}

fn scale(rates: &TokenRates, multiple: f64) -> TokenRates {
    TokenRates {
        input: rates.input * multiple,
        output: rates.output * multiple,
        cache_read: rates.cache_read * multiple,
        cache_write: rates.cache_write * multiple,
        cache_write_1h: rates.cache_write_1h * multiple,
    }
}

fn speed_rates(entry: &Map<String, Value>, standard: TokenRates, suffix: &str) -> SpeedRates {
    let multiple = entry
        .get("provider_specific_entry")
        .and_then(Value::as_object)
        .and_then(|s| number(s, "fast"))
        .filter(|m| *m > 0.);
    SpeedRates {
        fast: match multiple {
            Some(m) => Some(scale(&standard, m)),
            None => token_rates(entry, &format!("{suffix}_priority"), Some(&standard), None),
        },
        ultrafast: token_rates(entry, &format!("{suffix}_ultrafast"), Some(&standard), None),
        standard,
    }
}

/// `input_cost_per_token_above_<N>k_tokens[_priority|_ultrafast]`.
fn tier_threshold(key: &str) -> Option<&str> {
    let rest = key.strip_prefix("input_cost_per_token_above_")?;
    let (digits, tail) = rest.split_once("k_tokens")?;
    let valid = (1..=7).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit());
    (valid && matches!(tail, "" | "_priority" | "_ultrafast")).then_some(digits)
}

fn tiers(entry: &Map<String, Value>, base: &TokenRates) -> Vec<(u64, SpeedRates)> {
    let mut thresholds: Vec<&str> = entry.keys().filter_map(|k| tier_threshold(k)).collect();
    thresholds.sort_unstable();
    thresholds.dedup();
    let mut tiers: Vec<(u64, SpeedRates)> = thresholds
        .into_iter()
        .filter_map(|t| {
            let suffix = format!("_above_{t}k_tokens");
            let standard =
                token_rates(entry, &suffix, Some(base), Some(base.output)).unwrap_or(*base);
            let tokens = t.parse::<u64>().ok()? * 1000;
            Some((tokens, speed_rates(entry, standard, &suffix)))
        })
        .collect();
    tiers.sort_by_key(|t| std::cmp::Reverse(t.0));
    tiers
}

/// Only Bedrock's base id gives a bare alias; regional ids carry markups.
fn bedrock_base(key: &str) -> &str {
    key.strip_prefix("anthropic.").unwrap_or(key)
}

pub(super) fn bare(key: &str) -> &str {
    key.rsplit('/').next().unwrap_or(key)
}

/// Models missing an input or output rate are dropped (half a price would
/// under-report).
pub(super) fn parse(body: &[u8]) -> RateTable {
    let mut table = RateTable::new();
    let Ok(Value::Object(document)) = serde_json::from_slice::<Value>(body) else {
        tracing::debug!("price table did not parse");
        return table;
    };
    for (name, raw) in &document {
        let Some(entry) = raw.as_object() else {
            continue;
        };
        let Some(standard) = token_rates(entry, "", None, None) else {
            continue;
        };
        let key = name.trim().to_lowercase();
        if key.is_empty() {
            continue;
        }
        table.insert(
            key,
            ModelRate {
                tiers: tiers(entry, &standard),
                base: speed_rates(entry, standard, ""),
            },
        );
    }
    // A bare alias for prefixed ids: the maker's own price wins; resellers
    // agreeing with each other merge; disagreeing ones leave it unpriced.
    let mut keys: Vec<&String> = table.keys().collect();
    keys.sort();
    let mut aliases: HashMap<String, (Option<ModelRate>, bool)> = HashMap::new();
    for key in keys {
        let alias = if key.contains('/') {
            bare(key)
        } else {
            bedrock_base(key)
        };
        if alias.is_empty() || alias == key || table.contains_key(alias) {
            continue;
        }
        let first_party = key
            .split_once('/')
            .is_some_and(|(prefix, _)| FIRST_PARTY.contains(&prefix));
        let rate = table.get(key).cloned();
        match aliases.get_mut(alias) {
            None => {
                aliases.insert(alias.to_string(), (rate, first_party));
            }
            Some(held) if first_party && !held.1 => *held = (rate, first_party),
            Some((held_rate, held_first)) if *held_first == first_party => {
                *held_rate = match (held_rate.take(), rate) {
                    (Some(a), Some(b)) => merge(a, b),
                    _ => None,
                };
            }
            Some(_) => {}
        }
    }
    for (alias, (rate, _)) in aliases {
        if let Some(rate) = rate {
            table.insert(alias, rate);
        }
    }
    table
}

/// Resellers often omit speed and context tiers, so a missing one fills from
/// the other listing instead of conflicting.
fn merge_speeds(a: SpeedRates, b: &SpeedRates) -> Option<SpeedRates> {
    let fast = a.fast.or(b.fast);
    let ultrafast = a.ultrafast.or(b.ultrafast);
    (a.standard == b.standard && fast == b.fast.or(fast) && ultrafast == b.ultrafast.or(ultrafast))
        .then_some(SpeedRates {
            standard: a.standard,
            fast,
            ultrafast,
        })
}

fn merge(a: ModelRate, b: ModelRate) -> Option<ModelRate> {
    let tiers = if a.tiers.is_empty() {
        b.tiers.clone()
    } else if b.tiers.is_empty() {
        a.tiers.clone()
    } else if a.tiers.len() != b.tiers.len() {
        return None;
    } else {
        a.tiers
            .iter()
            .zip(&b.tiers)
            .map(|((ta, ra), (tb, rb))| {
                (ta == tb)
                    .then(|| merge_speeds(ra.clone(), rb).map(|r| (*ta, r)))
                    .flatten()
            })
            .collect::<Option<Vec<_>>>()?
    };
    Some(ModelRate {
        base: merge_speeds(a.base, &b.base)?,
        tiers,
    })
}

/// A bracketed variant (`claude-opus-5-5[1m]`) prices at the base model.
pub(super) fn lookup<'a>(table: &'a RateTable, model: &str) -> Option<&'a ModelRate> {
    let key = model.trim().to_lowercase();
    let key = key.split('[').next().unwrap_or(&key);
    let name = bare(key);
    if name.is_empty() || UNPRICEABLE.contains(&name) {
        return None;
    }
    table.get(key)
}

/// The rates one request bills at: the tier its prompt reaches, at its
/// speed; a tier without that speed keeps the base tier's rate for it.
fn rates_at(rate: &ModelRate, speed: Speed, totals: &Totals) -> TokenRates {
    let prompt = totals.uncached + totals.cached + totals.cache_write;
    let tier = rate.tiers.iter().find(|(t, _)| prompt > *t).map(|(_, r)| r);
    let pick = |r: &SpeedRates| match speed {
        Speed::Standard => None,
        Speed::Fast => r.fast,
        Speed::Ultrafast => r.ultrafast,
    };
    if speed == Speed::Standard {
        return tier.unwrap_or(&rate.base).standard;
    }
    tier.and_then(pick)
        .or_else(|| pick(&rate.base))
        .unwrap_or(tier.unwrap_or(&rate.base).standard)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CostSource {
    ModelPriced,
    ProviderReported,
    Unpriced,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Priced {
    pub(super) cost: f64,
    pub(super) savings: f64,
    pub(super) source: CostSource,
}

/// A record's cost: its list price, or what the provider reported for it.
/// Reasoning tokens are part of output and are not charged twice.
pub(super) fn price(table: Option<&RateTable>, record: &Record) -> Priced {
    let reported = record.reported_cost.filter(|c| c.is_finite());
    let rate = table.and_then(|t| {
        record
            .rate_model
            .as_deref()
            .and_then(|m| lookup(t, m))
            .or_else(|| lookup(t, &record.model))
    });
    let Some(rate) = rate else {
        return match reported {
            Some(cost) => Priced {
                cost,
                savings: 0.,
                source: CostSource::ProviderReported,
            },
            None => Priced {
                cost: 0.,
                savings: 0.,
                source: CostSource::Unpriced,
            },
        };
    };
    let t = &record.totals;
    let r = rates_at(rate, record.speed, t);
    let savings = t.cached as f64 * (r.input - r.cache_read);
    let one_hour = record.cache_write_1h.min(t.cache_write);
    let list = t.uncached as f64 * r.input
        + t.cached as f64 * r.cache_read
        + (t.cache_write - one_hour) as f64 * r.cache_write
        + one_hour as f64 * r.cache_write_1h
        + t.output as f64 * r.output;
    match reported {
        Some(cost) => Priced {
            cost,
            savings,
            source: CostSource::ProviderReported,
        },
        None => Priced {
            cost: list,
            savings,
            source: CostSource::ModelPriced,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn record(model: &str, totals: Totals) -> Record {
        Record {
            at_ms: 0,
            model: model.into(),
            rate_model: None,
            session: Arc::from(""),
            totals,
            cache_write_1h: 0,
            speed: Speed::Standard,
            reported_cost: None,
            dedupe: None,
        }
    }

    #[test]
    fn makers_prices_win_bare_names_and_tiers_speeds_and_hour_writes_apply() {
        let body = br#"{
            "claude-opus-5-5": {"input_cost_per_token": 5e-6, "output_cost_per_token": 25e-6,
                "cache_read_input_token_cost": 5e-7, "cache_creation_input_token_cost": 6.25e-6,
                "cache_creation_input_token_cost_above_1hr": 1e-5,
                "provider_specific_entry": {"fast": 2}},
            "gemini/gemini-4-neon": {"input_cost_per_token": 3e-6, "output_cost_per_token": 15e-6,
                "cache_read_input_token_cost": 1.5e-7,
                "input_cost_per_token_above_200k_tokens": 6e-6},
            "reseller/gemini-4-neon": {"input_cost_per_token": 1e-6, "output_cost_per_token": 1e-6},
            "a/m": {"input_cost_per_token": 1e-6, "output_cost_per_token": 1e-6},
            "b/m": {"input_cost_per_token": 2e-6, "output_cost_per_token": 1e-6},
            "half": {"input_cost_per_token": 1e-6}
        }"#;
        let table = parse(body);
        let neon = lookup(&table, "gemini-4-neon").unwrap();
        assert!(
            (neon.base.standard.input - 3e-6).abs() < 1e-15,
            "the maker wins"
        );
        assert!(
            lookup(&table, "m").is_none(),
            "disagreeing resellers: unpriced"
        );
        assert!(lookup(&table, "half").is_none());
        assert!(lookup(&table, "opus").is_none());
        assert!(lookup(&table, "claude-opus-5-5[1m]").is_some());

        // A 300k prompt bills at the long-context tier, output keeps its rate.
        let long = record(
            "gemini-4-neon",
            Totals {
                uncached: 300_000,
                output: 10,
                ..Totals::default()
            },
        );
        let p = price(Some(&table), &long);
        assert!(
            (p.cost - (300_000. * 6e-6 + 10. * 15e-6)).abs() < 1e-9,
            "{}",
            p.cost
        );

        // One-hour cache writes at their own rate; fast doubles everything.
        let mut opus = record(
            "claude-opus-5-5",
            Totals {
                cache_write: 1000,
                ..Totals::default()
            },
        );
        opus.cache_write_1h = 400;
        let p = price(Some(&table), &opus);
        assert!((p.cost - (600. * 6.25e-6 + 400. * 1e-5)).abs() < 1e-12);
        opus.speed = Speed::Fast;
        let fast = price(Some(&table), &opus);
        assert!((fast.cost - 2. * p.cost).abs() < 1e-12);
    }
}
