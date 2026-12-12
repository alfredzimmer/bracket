//! Practice-market model (port of `shared/pricing.ts`): flat-vol driftless lognormal, no fee.
//!
//! Arithmetic is written in the same order as the TypeScript so results match it bit for bit, apart from the last
//! digit of `exp`/`ln`, which differ between platforms' maths libraries.

use serde::Serialize;

use crate::types::{Rejected, Side};

/// Below this win chance a range is too unlikely to price.
pub const MIN_PROB: f64 = 0.01;
/// Above this win chance the payout would be under ~1.05x.
pub const MAX_PROB: f64 = 0.95;

const YEAR_MS: f64 = 365.0 * 24.0 * 3_600_000.0;

/// JavaScript's `Math.sign`: 0 (keeping its sign) for ±0, NaN for NaN.
pub(crate) fn js_sign(x: f64) -> f64 {
    if x > 0.0 {
        1.0
    } else if x < 0.0 {
        -1.0
    } else {
        x
    }
}

/// Abramowitz–Stegun 7.1.26.
fn erf(x: f64) -> f64 {
    let s = js_sign(x);
    let x = x.abs();
    let t = 1.0 / (1.0 + 0.3275911 * x);
    let y = 1.0
        - ((((1.061405429 * t - 1.453152027) * t + 1.421413741) * t - 0.284496736) * t + 0.254829592)
            * t
            * (-x * x).exp();
    s * y
}

pub fn norm_cdf(z: f64) -> f64 {
    0.5 * (1.0 + erf(z / std::f64::consts::SQRT_2))
}

/// Standard deviation of log-price over the time left.
pub fn sigma(vol: f64, ms_left: f64) -> f64 {
    vol * (ms_left.max(1000.0) / YEAR_MS).sqrt()
}

/// P(settlement price < K) under a driftless lognormal model.
pub fn prob_below(spot: f64, k: f64, s: f64) -> f64 {
    if k <= 0.0 {
        return 0.0;
    }
    norm_cdf(((k / spot).ln() + 0.5 * s * s) / s)
}

pub fn prob_inside(spot: f64, lo: f64, hi: f64, s: f64) -> f64 {
    (prob_below(spot, hi, s) - prob_below(spot, lo, s)).max(0.0)
}

pub fn win_prob(side: Side, spot: f64, lo: f64, hi: f64, s: f64) -> f64 {
    let p = prob_inside(spot, lo, hi, s);
    match side {
        Side::In => p,
        Side::Out => 1.0 - p,
    }
}

/// Probability density of the settlement price at K.
pub fn density(spot: f64, k: f64, s: f64) -> f64 {
    let z = ((k / spot).ln() + 0.5 * s * s) / s;
    (-0.5 * z * z).exp() / (k * s * (2.0 * std::f64::consts::PI).sqrt())
}

/// No platform fee: the multiplier is the fair odds, so payout = stake × multiplier = stake ÷ win chance.
pub fn multiplier(p: f64) -> f64 {
    1.0 / p
}

/// What the pool pays to close a bet early: the bet's fair value.
pub fn mark_value(payout: f64, p: f64) -> f64 {
    payout * p
}

pub fn is_win(side: Side, lo: f64, hi: f64, price: f64) -> bool {
    let inside = price >= lo && price <= hi;
    match side {
        Side::In => inside,
        Side::Out => !inside,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QuoteInput {
    pub side: Side,
    pub spot: f64,
    pub vol: f64,
    pub ms_left: f64,
    pub lo: f64,
    pub hi: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ModelQuote {
    pub prob: f64,
    pub mult: f64,
}

#[allow(clippy::neg_cmp_op_on_partial_ord)] // `!(x > y)` also rejects NaN, as the TypeScript does.
pub fn quote(q: QuoteInput) -> Result<ModelQuote, Rejected> {
    let QuoteInput { side, spot, vol, ms_left, lo, hi } = q;
    if !(lo > 0.0) || !(hi > lo) {
        return Err(Rejected::new(0.0, "The upper bound must be above the lower bound."));
    }
    let prob = win_prob(side, spot, lo, hi, sigma(vol, ms_left));
    if prob < MIN_PROB {
        return Err(Rejected::new(
            prob,
            match side {
                Side::In => "This range is too unlikely to price. Widen it or move it closer to the mark.",
                Side::Out => "This range covers almost every outcome. Narrow it to bet outside.",
            },
        ));
    }
    if prob > MAX_PROB {
        return Err(Rejected::new(
            prob,
            match side {
                Side::In => "This range is almost certain to win, so it would pay under 1.05×. Narrow it.",
                Side::Out => {
                    "Settling outside this range is almost certain. Widen the range or move it closer to the mark."
                }
            },
        ));
    }
    Ok(ModelQuote { prob, mult: multiplier(prob) })
}

pub fn nice_step(x: f64) -> f64 {
    let e = 10f64.powf(x.log10().floor());
    let f = x / e;
    (if f < 1.5 {
        1.0
    } else if f < 3.5 {
        2.5
    } else if f < 7.5 {
        5.0
    } else {
        10.0
    }) * e
}

/// Ladder bucket width: about 0.45σ of the move expected by expiry, rounded to a nice number.
pub fn ladder_step(spot: f64, vol: f64, ms_left: f64) -> f64 {
    nice_step(spot * sigma(vol, ms_left) * 0.45)
}
