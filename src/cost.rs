//! Token usage and cost estimation for agent runs.

use serde::{Deserialize, Serialize};

/// Reported token usage and optional pre-computed cost for a run.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub model: Option<String>,
    #[serde(default)]
    pub input_tokens: i64,
    #[serde(default)]
    pub output_tokens: i64,
    #[serde(default)]
    pub cache_read_tokens: i64,
    #[serde(default)]
    pub cost_usd: Option<f64>,
}

/// Per-million-token pricing in USD: `(prefix_or_substring, input, output, cache_read)`.
struct Rate {
    pattern: &'static str,
    input: f64,
    output: f64,
    cache_read: f64,
}

const RATES: &[Rate] = &[
    Rate {
        pattern: "claude-opus-4",
        input: 15.0,
        output: 75.0,
        cache_read: 1.5,
    },
    Rate {
        pattern: "claude-sonnet-4",
        input: 3.0,
        output: 15.0,
        cache_read: 0.3,
    },
    Rate {
        pattern: "claude-haiku-4",
        input: 0.8,
        output: 4.0,
        cache_read: 0.08,
    },
    Rate {
        pattern: "gpt-5",
        input: 1.25,
        output: 10.0,
        cache_read: 0.125,
    },
    Rate {
        pattern: "gpt-4.1",
        input: 2.0,
        output: 8.0,
        cache_read: 0.5,
    },
    Rate {
        pattern: "gpt-4o",
        input: 2.5,
        output: 10.0,
        cache_read: 1.25,
    },
    Rate {
        pattern: "o4-mini",
        input: 1.1,
        output: 4.4,
        cache_read: 0.275,
    },
    Rate {
        pattern: "o3",
        input: 2.0,
        output: 8.0,
        cache_read: 0.5,
    },
    Rate {
        pattern: "gemini-2.5-pro",
        input: 1.25,
        output: 10.0,
        cache_read: 0.125,
    },
    Rate {
        pattern: "gemini-2.5-flash",
        input: 0.3,
        output: 2.5,
        cache_read: 0.03,
    },
    Rate {
        pattern: "gemini-3-pro",
        input: 2.0,
        output: 12.0,
        cache_read: 0.2,
    },
    Rate {
        pattern: "gemini-3-flash",
        input: 0.5,
        output: 3.0,
        cache_read: 0.05,
    },
];

/// Returns the run's USD cost, preferring a valid reported `cost_usd` and otherwise estimating from token counts.
pub fn resolve_cost(usage: &Usage) -> f64 {
    if let Some(cost) = usage.cost_usd
        && cost.is_finite()
        && cost >= 0.0
    {
        return cost;
    }

    let Some(model) = usage.model.as_deref() else {
        return 0.0;
    };
    let Some(rate) = lookup_rate(model) else {
        return 0.0;
    };

    let input = usage.input_tokens.max(0) as f64;
    let output = usage.output_tokens.max(0) as f64;
    let cache_read = usage.cache_read_tokens.max(0) as f64;
    (input * rate.input + output * rate.output + cache_read * rate.cache_read) / 1_000_000.0
}

fn lookup_rate(model: &str) -> Option<&'static Rate> {
    let lower = model.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    RATES
        .iter()
        .find(|rate| lower.starts_with(rate.pattern))
        .or_else(|| RATES.iter().find(|rate| lower.contains(rate.pattern)))
}

#[cfg(test)]
mod tests {
    use super::{Usage, resolve_cost};

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn explicit_valid_cost_usd_wins_over_rate_table() {
        let usage = Usage {
            model: Some("claude-opus-4-5".into()),
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
            cache_read_tokens: 0,
            cost_usd: Some(0.42),
        };
        assert_close(resolve_cost(&usage), 0.42);

        let zero = Usage {
            cost_usd: Some(0.0),
            ..usage
        };
        assert_close(resolve_cost(&zero), 0.0);
    }

    #[test]
    fn invalid_cost_usd_falls_back_to_model_estimate() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.5] {
            let usage = Usage {
                model: Some("claude-sonnet-4".into()),
                input_tokens: 1_000_000,
                output_tokens: 0,
                cache_read_tokens: 0,
                cost_usd: Some(bad),
            };
            assert_close(resolve_cost(&usage), 3.0);
        }
    }

    #[test]
    fn known_models_compute_cost_per_million_tokens() {
        let cases = [
            ("claude-opus-4-20250514", 15.0 + 75.0 + 1.5),
            ("CLAUDE-SONNET-4-5", 3.0 + 15.0 + 0.3),
            ("anthropic/claude-haiku-4-5", 0.8 + 4.0 + 0.08),
            ("gpt-5", 1.25 + 10.0 + 0.125),
            ("gpt-4.1-2025-04-14", 2.0 + 8.0 + 0.5),
            ("openai/gpt-4o", 2.5 + 10.0 + 1.25),
            ("o3-2025-04-16", 2.0 + 8.0 + 0.5),
            ("o4-mini-2025-04-16", 1.1 + 4.4 + 0.275),
            ("gemini-2.5-pro-preview", 1.25 + 10.0 + 0.125),
            ("gemini-2.5-flash", 0.3 + 2.5 + 0.03),
            ("google/gemini-3-pro", 2.0 + 12.0 + 0.2),
            ("gemini-3-flash-preview", 0.5 + 3.0 + 0.05),
        ];

        for (model, expected) in cases {
            let usage = Usage {
                model: Some(model.into()),
                input_tokens: 1_000_000,
                output_tokens: 1_000_000,
                cache_read_tokens: 1_000_000,
                cost_usd: None,
            };
            assert_close(resolve_cost(&usage), expected);
        }
    }

    #[test]
    fn unknown_missing_or_blank_model_returns_zero() {
        for model in [
            None,
            Some("".into()),
            Some("   ".into()),
            Some("mystery-99".into()),
        ] {
            let usage = Usage {
                model,
                input_tokens: 500_000,
                output_tokens: 200_000,
                cache_read_tokens: 100_000,
                cost_usd: None,
            };
            assert_close(resolve_cost(&usage), 0.0);
        }
    }

    #[test]
    fn negative_token_counts_are_clamped_to_zero() {
        let usage = Usage {
            model: Some("claude-sonnet-4".into()),
            input_tokens: -100,
            output_tokens: 1_000_000,
            cache_read_tokens: -50,
            cost_usd: None,
        };
        assert_close(resolve_cost(&usage), 15.0);
    }

    #[test]
    fn usage_deserializes_with_defaulted_counts_and_cost() {
        let usage: Usage = serde_json::from_str(r#"{"model": "gpt-4o"}"#).expect("deserialize");
        assert_eq!(
            usage,
            Usage {
                model: Some("gpt-4o".into()),
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cost_usd: None,
            }
        );
    }
}
