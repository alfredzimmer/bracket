//! Properties that must hold for any range on any curve (curves taken from the parity fixtures).

use std::sync::LazyLock;

use pricing::model;
use pricing::options::{self as o, ImpliedCdf};
use pricing::types::{OptCurve, Side};
use proptest::prelude::*;

static CURVES: LazyLock<Vec<OptCurve>> = LazyLock::new(|| {
    let raw = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/parity.json")).unwrap();
    let fx: serde_json::Value = serde_json::from_str(&raw).unwrap();
    fx["curves"].as_array().unwrap().iter().map(|c| serde_json::from_value(c["curve"].clone()).unwrap()).collect()
});

/// A curve and a range inside its priceable strikes (fractions of the way from strikes[1] to strikes[n-2]).
fn curve_and_range() -> impl Strategy<Value = (usize, f64, f64)> {
    (0..CURVES.len(), 0.0..1.0f64, 0.0..1.0f64).prop_map(|(i, a, b)| {
        let ks = &CURVES[i].strikes;
        let (lo, hi) = (ks[1], ks[ks.len() - 2]);
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        (i, lo + (hi - lo) * a, lo + (hi - lo) * b)
    })
}

proptest! {
    #[test]
    fn fair_values_are_probabilities_and_sides_add_to_one((i, lo, hi) in curve_and_range()) {
        prop_assume!(hi > lo);
        let c = &CURVES[i];
        let pin = o::range_fair(c, Side::In, lo, hi);
        let pout = o::range_fair(c, Side::Out, lo, hi);
        prop_assert!((0.0..=1.0).contains(&pin));
        prop_assert!((pin + pout - 1.0).abs() < 1e-12);
    }

    #[test]
    fn implied_cdf_is_monotone_and_bounded(i in 0..50usize, a in 0.0..1.0f64, b in 0.0..1.0f64) {
        let c = &CURVES[i % CURVES.len()];
        let cdf = ImpliedCdf::new(c);
        let (k0, k1) = (c.strikes[0] * 0.8, c.strikes[c.strikes.len() - 1] * 1.2);
        let (p, q) = (k0 + (k1 - k0) * a.min(b), k0 + (k1 - k0) * a.max(b));
        prop_assert!(cdf.at(p) <= cdf.at(q) + 1e-12);
        prop_assert!((0.0..=1.0).contains(&cdf.at(p)));
        prop_assert!(cdf.slope(p) >= 0.0);
    }

    #[test]
    fn wider_ranges_are_never_less_likely((i, lo, hi) in curve_and_range(), grow in 0.0..1.0f64) {
        prop_assume!(hi > lo);
        let c = &CURVES[i];
        let cdf = ImpliedCdf::new(c);
        let top = c.strikes[c.strikes.len() - 2];
        let hi2 = hi + (top - hi) * grow;
        prop_assert!(cdf.at(hi2) - cdf.at(lo) >= cdf.at(hi) - cdf.at(lo) - 1e-12);
    }

    #[test]
    fn accepted_quotes_pay_within_skew_bounds((i, lo, hi) in curve_and_range(), stake in 1.0..10_000.0f64, out in any::<bool>()) {
        let c = &CURVES[i];
        let side = if out { Side::Out } else { Side::In };
        if let Ok(q) = o::range_quote(c, None, side, lo, hi, stake) {
            prop_assert!((model::MIN_PROB..=model::MAX_PROB).contains(&q.prob));
            prop_assert!((q.mult * q.prob - 1.0).abs() < 1e-12, "no book means no skew");
        }
    }

    #[test]
    fn skew_stays_within_its_caps(before in -1e5..1e5f64, delta in -1e5..1e5f64, limit in 0.0..1e5f64) {
        let s = o::skew_factor(before, before + delta, limit);
        prop_assert!((1.0 - o::SKEW_MAX..=1.0 + o::SKEW_BONUS_MAX).contains(&s));
    }

    #[test]
    fn model_sides_add_to_one(spot in 1.0..1e5f64, lo in 0.5..1.0f64, w in 0.0..0.5f64, vol in 0.05..1.5f64, ms in 0.0..4e9f64) {
        let s = model::sigma(vol, ms);
        let (lo, hi) = (spot * lo, spot * (lo + w));
        let total = model::win_prob(Side::In, spot, lo, hi, s) + model::win_prob(Side::Out, spot, lo, hi, s);
        prop_assert!((total - 1.0).abs() < 1e-12);
    }
}
