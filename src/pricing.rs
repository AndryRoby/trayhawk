// Model prices for the API-equivalent cost of a transcript. The app never asks the network; the table is compiled in.
// Prices: https://platform.claude.com/docs/en/about-claude/pricing (checked 2026-12-25). USD per million tokens.
// Model IDs checked on https://platform.claude.com/docs/en/about-claude/models/overview and
// https://platform.claude.com/docs/en/about-claude/model-deprecations (same day).
use crate::costs::Usage;

/// USD per million tokens for one model (one row of the price table).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rates {
    pub input: f64,
    pub cache_write_5m: f64,
    pub cache_write_1h: f64,
    pub cache_read: f64,
    pub output: f64,
}

/// A model of the table: standard rates, optional fast mode rates (input, output), the higher rates above a prompt length
/// (Haiku 5.5) and whether the 1.1 multiplier of US-only inference applies (Claude 4.6 and newer).
#[derive(Clone, Copy, Debug)]
pub struct Model {
    pub id: &'static str,
    pub rates: Rates,
    pub fast: Option<(f64, f64)>,
    pub long_prompt: Option<(u64, Rates)>,
    pub geo_us_applies: bool,
}

const fn r(input: f64, cache_write_5m: f64, cache_write_1h: f64, cache_read: f64, output: f64) -> Rates {
    Rates { input, cache_write_5m, cache_write_1h, cache_read, output }
}

const fn m(id: &'static str, rates: Rates, geo_us_applies: bool) -> Model {
    Model { id, rates, fast: None, long_prompt: None, geo_us_applies }
}

const fn fast(model: Model, input: f64, output: f64) -> Model {
    Model { fast: Some((input, output)), ..model }
}

/// Multiplier for inference_geo "us" on models where it applies.
pub const GEO_US: f64 = 1.1;

/// The price table (IDs after `normalize_model`).
pub const MODELS: &[Model] = &[
    fast(m("claude-fable-5-2", r(8.0, 10.0, 16.0, 0.20, 40.0), true), 16.0, 80.0),
    fast(m("claude-mythos-5-2", r(8.0, 10.0, 16.0, 0.20, 40.0), true), 16.0, 80.0),
    m("claude-fable-5-1", r(10.0, 12.50, 20.0, 0.25, 50.0), true),
    m("claude-mythos-5-1", r(10.0, 12.50, 20.0, 0.25, 50.0), true),
    m("claude-fable-5", r(10.0, 12.50, 20.0, 1.0, 50.0), true),
    m("claude-mythos-5", r(10.0, 12.50, 20.0, 1.0, 50.0), true),
    fast(m("claude-opus-5-6", r(4.0, 5.0, 8.0, 0.20, 20.0), true), 8.0, 40.0),
    fast(m("claude-opus-5-5", r(4.0, 5.0, 8.0, 0.20, 20.0), true), 8.0, 40.0),
    fast(m("claude-opus-5", r(5.0, 6.25, 10.0, 0.50, 25.0), true), 10.0, 50.0),
    m("claude-opus-4-8", r(5.0, 6.25, 10.0, 0.50, 25.0), true),
    m("claude-opus-4-7", r(5.0, 6.25, 10.0, 0.50, 25.0), true),
    m("claude-opus-4-6", r(5.0, 6.25, 10.0, 0.50, 25.0), true),
    m("claude-opus-4-5", r(5.0, 6.25, 10.0, 0.50, 25.0), false),
    m("claude-opus-4-1", r(15.0, 18.75, 30.0, 1.50, 75.0), false),
    m("claude-opus-4", r(15.0, 18.75, 30.0, 1.50, 75.0), false),
    m("claude-sonnet-5-6", r(2.0, 2.50, 4.0, 0.10, 10.0), true),
    m("claude-sonnet-5-5", r(2.0, 2.50, 4.0, 0.10, 10.0), true),
    m("claude-sonnet-5", r(2.0, 2.50, 4.0, 0.20, 10.0), true),
    m("claude-sonnet-4-6", r(3.0, 3.75, 6.0, 0.30, 15.0), true),
    m("claude-sonnet-4-5", r(3.0, 3.75, 6.0, 0.30, 15.0), false),
    m("claude-sonnet-4", r(3.0, 3.75, 6.0, 0.30, 15.0), false),
    Model { long_prompt: Some((100_000, r(0.50, 0.625, 1.0, 0.05, 2.50))), ..m("claude-haiku-5-5", r(0.10, 0.125, 0.20, 0.01, 0.50), true) },
    m("claude-haiku-4-5", r(1.0, 1.25, 2.0, 0.10, 5.0), false),
];

/// Model name as it appears in a transcript reduced to a table ID: lower case, no provider prefix
/// ("us.anthropic.", "global.anthropic."), no suffix from "@", "[", "-v1:0" or ":", no trailing date "-YYYYMMDD".
pub fn normalize_model(name: &str) -> String {
    let mut s = name.trim().to_ascii_lowercase();
    if let Some(i) = s.find("claude-") {
        s.drain(..i);
    }
    for cut in ["@", "[", "-v1:0", ":"] {
        if let Some(i) = s.find(cut) {
            s.truncate(i);
        }
    }
    let b = s.as_bytes();
    if b.len() > 9 && b[b.len() - 9] == b'-' && b[b.len() - 8..].iter().all(u8::is_ascii_digit) {
        s.truncate(s.len() - 9);
    }
    s
}

/// The table row for a model name from a transcript, None for an unknown model.
pub fn find_model(name: &str) -> Option<&'static Model> {
    let id = normalize_model(name);
    MODELS.iter().find(|m| m.id == id)
}

/// API price of one request in USD; None for a model outside the table (its tokens are still counted).
/// Fast mode replaces input and output rates and derives the cache rates from the fast input rate (5 min write 1.25x,
/// 1 h write 2x, read with the same ratio as the standard rates). A long prompt on Haiku 5.5 (input + cache) takes
/// the higher row for the whole request. US-only inference multiplies everything by 1.1 on Claude 4.6 and newer.
pub fn cost_usd(model: &str, u: &Usage, is_fast: bool, geo_us: bool) -> Option<f64> {
    let m = find_model(model)?;
    let mut p = m.rates;
    if let Some((limit, long)) = m.long_prompt {
        if u.input + u.cache_read + u.cache_write_5m + u.cache_write_1h > limit {
            p = long;
        }
    }
    if let (true, Some((fin, fout))) = (is_fast, m.fast) {
        let read_ratio = m.rates.cache_read / m.rates.input;
        p = Rates { input: fin, cache_write_5m: 1.25 * fin, cache_write_1h: 2.0 * fin, cache_read: read_ratio * fin, output: fout };
    }
    let mut usd = (u.input as f64 * p.input
        + u.cache_write_5m as f64 * p.cache_write_5m
        + u.cache_write_1h as f64 * p.cache_write_1h
        + u.cache_read as f64 * p.cache_read
        + u.output as f64 * p.output)
        / 1e6;
    if geo_us && m.geo_us_applies {
        usd *= GEO_US;
    }
    Some(usd)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    fn usage(input: u64, output: u64, w5: u64, w1h: u64, read: u64) -> Usage {
        Usage { input, output, cache_write_5m: w5, cache_write_1h: w1h, cache_read: read }
    }

    #[test]
    fn model_names_are_normalized() {
        assert_eq!(normalize_model("claude-opus-4-5-20251101"), "claude-opus-4-5");
        assert_eq!(normalize_model("us.anthropic.claude-sonnet-4-6"), "claude-sonnet-4-6");
        assert_eq!(normalize_model("global.anthropic.claude-haiku-4-5-20251001-v1:0"), "claude-haiku-4-5");
        assert_eq!(normalize_model("Claude-Opus-5-5[1m]"), "claude-opus-5-5");
        assert_eq!(normalize_model("claude-sonnet-4-5@20250929"), "claude-sonnet-4-5");
        assert_eq!(normalize_model("<synthetic>"), "<synthetic>");
        assert!(find_model("claude-opus-4-5-20251101").is_some());
        assert!(find_model("us.anthropic.claude-sonnet-4-6").is_some());
        assert!(find_model("claude-3-7-sonnet-20250219").is_none());
        assert!(find_model("claude-mythos-preview").is_none());
        // every table ID is already normal and unique
        for (i, m) in MODELS.iter().enumerate() {
            assert_eq!(normalize_model(m.id), m.id);
            assert!(MODELS[i + 1..].iter().all(|o| o.id != m.id), "{}", m.id);
        }
    }

    #[test]
    fn cache_writes_are_priced_apart() {
        // Opus 5.5: 1000 tokens written for 5 minutes = 0.005 USD, for 1 hour = 0.008 USD
        assert!(close(cost_usd("claude-opus-5-5", &usage(0, 0, 1000, 0, 0), false, false).unwrap(), 0.005));
        assert!(close(cost_usd("claude-opus-5-6", &usage(1_000_000, 1_000_000, 0, 0, 0), false, false).unwrap(), 24.0));
        assert!(close(cost_usd("claude-opus-5-6", &usage(1_000_000, 1_000_000, 0, 0, 0), true, false).unwrap(), 48.0));
        assert!(close(cost_usd("claude-sonnet-5-6", &usage(1_000_000, 1_000_000, 0, 0, 0), false, false).unwrap(), 12.0));
        assert!(close(cost_usd("claude-opus-5-5", &usage(0, 0, 0, 1000, 0), false, false).unwrap(), 0.008));
        // all kinds at once: 1M each
        let all = cost_usd("claude-opus-5-5", &usage(1_000_000, 1_000_000, 1_000_000, 1_000_000, 1_000_000), false, false).unwrap();
        assert!(close(all, 4.0 + 20.0 + 5.0 + 8.0 + 0.20));
        assert_eq!(cost_usd("claude-3-7-sonnet-20250219", &usage(10, 10, 0, 0, 0), false, false), None);
    }

    #[test]
    fn models_not_on_the_page_have_no_price() {
        for name in ["claude-mythos-preview", "claude-made-up-9"] {
            assert!(find_model(name).is_none(), "{name}");
            assert_eq!(cost_usd(name, &usage(1_000, 1_000, 0, 0, 0), false, false), None, "{name}");
        }
    }

    #[test]
    fn haiku_long_prompt_boundary() {
        let at = usage(40_000, 1_000, 10_000, 0, 50_000); // 100 000 exactly: lower row
        let over = usage(40_001, 1_000, 10_000, 0, 50_000); // 100 001: higher row for the whole request
        let low = cost_usd("claude-haiku-5-5", &at, false, false).unwrap();
        let high = cost_usd("claude-haiku-5-5", &over, false, false).unwrap();
        assert!(close(low, (40_000.0 * 0.10 + 1_000.0 * 0.50 + 10_000.0 * 0.125 + 50_000.0 * 0.01) / 1e6));
        assert!(close(high, (40_001.0 * 0.50 + 1_000.0 * 2.50 + 10_000.0 * 0.625 + 50_000.0 * 0.05) / 1e6));
    }

    #[test]
    fn fast_mode_and_us_inference() {
        let u = usage(1_000_000, 1_000_000, 1_000_000, 1_000_000, 1_000_000);
        // Opus 5.5 fast: input 8, output 40, write 5 min 10, write 1 h 16, read 0.05 x 8 = 0.4
        assert!(close(cost_usd("claude-opus-5-5", &u, true, false).unwrap(), 8.0 + 40.0 + 10.0 + 16.0 + 0.4));
        // a model without fast prices is priced as standard
        assert!(close(cost_usd("claude-sonnet-4-6", &u, true, false).unwrap(), 3.0 + 15.0 + 3.75 + 6.0 + 0.30));
        // US-only inference: 1.1 on 4.6 and newer, not on older models
        let base = cost_usd("claude-sonnet-4-6", &u, false, false).unwrap();
        assert!(close(cost_usd("claude-sonnet-4-6", &u, false, true).unwrap(), base * 1.1));
        let old = cost_usd("claude-sonnet-4-5", &u, false, false).unwrap();
        assert!(close(cost_usd("claude-sonnet-4-5", &u, false, true).unwrap(), old));
    }
}
