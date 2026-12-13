//! Option-backed ranges (port of `shared/options.ts`).
//!
//! A range bet on an options-backed expiry is covered by a call condor, so the house book is just "net calls held
//! per strike". Arithmetic follows the TypeScript operation for operation so the two agree to the last bit wherever
//! no transcendental function is involved.

use serde::{Deserialize, Serialize};

use crate::model::{MAX_PROB, MIN_PROB};
use crate::types::{OptBook, OptCurve, Rejected, Side, Venue};

/// Call quantity per strike, per $1 of payout.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Leg {
    pub k: f64,
    pub q: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct RangeShape {
    pub lo: f64,
    pub hi: f64,
    pub wl: f64,
    pub wh: f64,
    pub legs: Vec<Leg>,
}

/// Index of listed strike `k` (within a relative 1e-9).
fn idx(strikes: &[f64], k: f64) -> Option<usize> {
    strikes.iter().position(|&s| (s - k).abs() <= 1e-9 * k.max(1.0))
}

/// Builds the condor for [lo, hi]. Both edges must be listed strikes with a strike beyond each.
pub fn range_shape(strikes: &[f64], lo: f64, hi: f64) -> Option<RangeShape> {
    let i = idx(strikes, lo)?;
    let j = idx(strikes, hi)?;
    if i < 1 || j + 1 >= strikes.len() || j <= i {
        return None;
    }
    let wl = strikes[i] - strikes[i - 1];
    let wh = strikes[j + 1] - strikes[j];
    Some(RangeShape {
        lo,
        hi,
        wl,
        wh,
        legs: vec![
            Leg { k: strikes[i - 1], q: 1.0 / wl },
            Leg { k: lo, q: -1.0 / wl },
            Leg { k: hi, q: -1.0 / wh },
            Leg { k: strikes[j + 1], q: 1.0 / wh },
        ],
    })
}

/// Snaps [l, h] to listed strikes that leave a strike beyond each edge, as `range_shape` needs. None with < 4 strikes.
pub fn snap_to_strikes(strikes: &[f64], l: f64, h: f64) -> Option<(f64, f64)> {
    let n = strikes.len();
    if n < 4 {
        return None;
    }
    let near = |v: f64, from: usize, to: usize| {
        (from..=to).min_by(|&a, &b| (strikes[a] - v).abs().total_cmp(&(strikes[b] - v).abs())).unwrap_or(from)
    };
    let i = near(l, 1, n - 3);
    let j = near(h, i + 1, n - 2);
    Some((strikes[i], strikes[j]))
}

/// Fraction of the payout an "in" bet returns at settlement price `s`.
pub fn in_fraction(lo: f64, hi: f64, wl: f64, wh: f64, s: f64) -> f64 {
    if s >= lo && s <= hi {
        return 1.0;
    }
    // Hard-edged ranges (wl = wh = 0) pay nothing outside.
    if if s < lo { wl <= 0.0 } else { wh <= 0.0 } {
        return 0.0;
    }
    if s < lo {
        return (1.0 - (lo - s) / wl).max(0.0);
    }
    (1.0 - (s - hi) / wh).max(0.0)
}

pub fn side_fraction(side: Side, lo: f64, hi: f64, wl: f64, wh: f64, s: f64) -> f64 {
    match side {
        Side::In => in_fraction(lo, hi, wl, wh, s),
        Side::Out => 1.0 - in_fraction(lo, hi, wl, wh, s),
    }
}

/// Call mark at a listed strike, or NaN if `k` isn't listed (callers only pass listed strikes).
pub fn call_at(c: &OptCurve, k: f64) -> f64 {
    idx(&c.strikes, k).map_or(f64::NAN, |i| c.call[i])
}

/// Market value of $1 of payout on `side`. For "in", the condor; for "out", 1 minus it (no discounting).
pub fn range_value(c: &OptCurve, shape: &RangeShape, side: Side) -> f64 {
    let v = shape.legs.iter().fold(0.0, |a, l| a + l.q * call_at(c, l.k));
    let vin = v.clamp(0.0, 1.0);
    match side {
        Side::In => vin,
        Side::Out => 1.0 - vin,
    }
}

/* ---------- house book: liability at every settlement price that matters ---------- */

/// Settlement prices where the house liability can be largest. Liabilities are piecewise linear with kinks only at
/// listed strikes, so checking every strike plus one point beyond each end finds the exact max.
pub fn book_grid(strikes: &[f64]) -> Vec<f64> {
    let (Some(&lo), Some(&hi)) = (strikes.first(), strikes.last()) else {
        return Vec::new();
    };
    let mut g = Vec::with_capacity(strikes.len() + 2);
    g.push(lo / 2.0);
    g.extend_from_slice(strikes);
    g.push(hi * 1.5);
    g
}

/// Liability vector for one bet on `grid`.
pub fn bet_liability(grid: &[f64], side: Side, lo: f64, hi: f64, wl: f64, wh: f64, payout: f64) -> Vec<f64> {
    grid.iter().map(|&s| payout * side_fraction(side, lo, hi, wl, wh, s)).collect()
}

/// Worst-case house loss at settlement: max over the grid of (liability − hedge payoff), less the cash the series
/// holds. Positive means the house can lose that much on this expiry.
pub fn worst_loss(liab: &[f64], hedge: &[f64], cash: f64, extra_liab: Option<&[f64]>, extra_cash: f64) -> f64 {
    let mut w = f64::NEG_INFINITY;
    for i in 0..liab.len() {
        let extra = extra_liab.and_then(|e| e.get(i)).copied().unwrap_or(0.0);
        w = w.max(liab[i] + extra - hedge[i]);
    }
    w - cash - extra_cash
}

/// `worst_loss` of a book as it stands.
pub fn book_worst_loss(b: &OptBook) -> f64 {
    worst_loss(&b.liab, &b.hedge, b.cash, None, 0.0)
}

/* ---------- inventory skew ---------- */

/// Skew per unit of worst-case loss a bet adds (as a fraction of the series limit), at an empty book.
pub const SKEW_PER_LIMIT: f64 = 0.03;
/// Most a risky bet's multiplier is cut.
pub const SKEW_MAX: f64 = 0.1;
/// Most a risk-reducing bet's multiplier is improved.
pub const SKEW_BONUS_MAX: f64 = 0.015;

/// Multiplier factor for a bet that moves the house's worst-case loss from `before` to `after`. The charge is the
/// added risk times (1 + how much of the limit is used before and after), so it rises as the book gets lopsided.
pub fn skew_factor(before: f64, after: f64, limit: f64) -> f64 {
    let l = limit.max(1.0);
    let used = |w: f64| w.max(0.0) / l;
    let raw = SKEW_PER_LIMIT * ((after - before) / l) * (1.0 + used(before) + used(after));
    1.0 - raw.clamp(-SKEW_BONUS_MAX, SKEW_MAX)
}

/* ---------- what the hedge really costs ---------- */

/// Cost of trading `legs` as a taker, per $1 of payout: buy at the ask, sell at the bid, plus the venue fee on every
/// contract. Positive means the house pays. None when a leg has no quote on the side it needs.
#[allow(clippy::neg_cmp_op_on_partial_ord)] // `!(px > 0)` also treats NaN as no quote.
pub fn trade_cost(c: &OptCurve, legs: &[Leg]) -> Option<f64> {
    let mut cost = 0.0;
    for &Leg { k, q } in legs {
        let i = idx(&c.strikes, k)?;
        let px = if q > 0.0 { c.ask[i] } else { c.bid[i] };
        if !(px > 0.0) {
            return None;
        }
        cost += q * px + q.abs() * c.fee[i];
    }
    Some(cost)
}

fn flip(legs: &[Leg]) -> Vec<Leg> {
    legs.iter().map(|l| Leg { k: l.k, q: -l.q }).collect()
}

/// What it costs the house to hedge $1 of payout on `side` the moment it takes the bet.
pub fn hedge_price(c: &OptCurve, shape: &RangeShape, side: Side) -> Option<f64> {
    let (cost, base) = match side {
        Side::In => (trade_cost(c, &shape.legs)?, 0.0),
        Side::Out => (trade_cost(c, &flip(&shape.legs))?, 1.0),
    };
    Some((base + cost).clamp(0.0, 1.0))
}

/// What unwinding that hedge returns per $1 of payout (sell the condor back for "in", buy it back for "out").
pub fn unwind_value(c: &OptCurve, shape: &RangeShape, side: Side) -> Option<f64> {
    let (cost, base) = match side {
        Side::In => (trade_cost(c, &flip(&shape.legs))?, 0.0),
        Side::Out => (trade_cost(c, &shape.legs)?, 1.0),
    };
    Some((base - cost).clamp(0.0, 1.0))
}

/* ---------- quote at hedge cost (strike-edged ranges with ramps) ---------- */

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct OptQuote {
    /// Price per $1 of payout the user is charged: the hedge price (no fee on top).
    pub prob: f64,
    pub mult: f64,
    /// Mid-market value per $1 of payout.
    pub mid: f64,
    /// Hedge price − mid: crossing the spread plus venue fees.
    pub hedge_cost: f64,
    pub skew: f64,
    pub shape: RangeShape,
}

/// Quotes a strike-edged range at what it costs to hedge: multiplier = 1 / hedge price × inventory skew.
pub fn opt_quote(
    curve: &OptCurve,
    book: Option<&OptBook>,
    side: Side,
    lo: f64,
    hi: f64,
    stake: f64,
) -> Result<OptQuote, Rejected> {
    let Some(shape) = range_shape(&curve.strikes, lo, hi) else {
        return Err(Rejected::new(
            0.0,
            "Range edges must be listed strikes, with at least one strike beyond each edge.",
        ));
    };
    let mid = range_value(curve, &shape, side);
    let Some(price) = hedge_price(curve, &shape, side) else {
        let venue = if curve.venue == Venue::Derive { "Derive" } else { "The venue" };
        let what = if side == Side::In { "ask" } else { "bid" };
        return Err(Rejected::new(
            mid,
            format!("{venue} has no {what} on one of this range's strikes, so it can't be hedged. Move or widen it."),
        ));
    };
    if price < MIN_PROB {
        return Err(Rejected::new(
            price,
            match side {
                Side::In => "This range costs under 1% to hedge. Widen it or move it closer to the forward.",
                Side::Out => "This range covers almost every outcome. Narrow it to bet outside.",
            },
        ));
    }
    if price > MAX_PROB {
        return Err(Rejected::new(
            price,
            match side {
                Side::In => "Hedging this range costs over 95% of its payout, so it would pay under 1.05×. Narrow it.",
                Side::Out => {
                    "Settling outside this range is almost certain once hedging costs are counted. Widen the range or move it closer to the forward."
                }
            },
        ));
    }
    let base = 1.0 / price;
    let mut skew = 1.0;
    if let Some(book) = book.filter(|b| !b.grid.is_empty()) {
        let payout = stake.max(0.0) * base;
        let extra = bet_liability(&book.grid, side, lo, hi, shape.wl, shape.wh, payout);
        skew = skew_factor(
            book_worst_loss(book),
            worst_loss(&book.liab, &book.hedge, book.cash, Some(&extra), stake),
            book.limit,
        );
    }
    Ok(OptQuote { prob: price, mult: base * skew, mid, hedge_cost: price - mid, skew, shape })
}

/// Early-close value of a strike-edged bet: what unwinding its hedge returns. None when it can't be unwound.
pub fn opt_mark_value(c: &OptCurve, side: Side, lo: f64, hi: f64, payout: f64) -> Option<f64> {
    let shape = range_shape(&c.strikes, lo, hi)?;
    Some(payout * unwind_value(c, &shape, side)?)
}

/* ---------- market-implied distribution ---------- */

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct DensityPoint {
    pub k: f64,
    pub f: f64,
}

/// Risk-neutral density implied by call prices: a butterfly's price divided by its width squared, one value per
/// interior strike.
pub fn implied_density(c: &OptCurve) -> Vec<DensityPoint> {
    let (ks, call) = (&c.strikes, &c.call);
    (1..ks.len().saturating_sub(1))
        .map(|i| {
            let (k0, k1, k2) = (ks[i - 1], ks[i], ks[i + 1]);
            let s1 = (call[i] - call[i - 1]) / (k1 - k0);
            let s2 = (call[i + 1] - call[i]) / (k2 - k1);
            DensityPoint { k: k1, f: ((s2 - s1) / ((k2 - k0) / 2.0)).max(0.0) }
        })
        .collect()
}

/// Nearest listed strike to `v` (the first one on a tie). NaN if there are no strikes.
pub fn nearest_strike(strikes: &[f64], v: f64) -> f64 {
    let Some(&first) = strikes.first() else {
        return f64::NAN;
    };
    let mut best = first;
    for &k in strikes {
        if (k - v).abs() < (best - v).abs() {
            best = k;
        }
    }
    best
}

/// Strike `n` places away from `k` (clamped to the list).
pub fn step_strike(strikes: &[f64], k: f64, n: i64) -> f64 {
    let Some(i) = idx(strikes, nearest_strike(strikes, k)) else {
        return f64::NAN;
    };
    let j = (i as i64 + n).clamp(0, strikes.len() as i64 - 1);
    strikes[j as usize]
}

/// Series key used by the client and the bets table for an options-backed expiry.
pub fn opt_series_key(expiry: i64) -> String {
    format!("opt:{expiry}")
}

/// The expiry in an options-backed series key, or None for a practice series key (or a malformed one).
pub fn parse_opt_series(key: &str) -> Option<i64> {
    key.strip_prefix("opt:")?.parse().ok()
}

/// Market-implied chance of settling below a price, as a smooth monotone curve. At the midpoint between two strikes
/// the chance of finishing above is the call spread's price per unit width (−dC/dK); between those points the curve
/// is a monotone cubic (Fritsch–Carlson), so the implied density is smooth instead of a staircase. Flat beyond the
/// ends.
#[derive(Clone, Debug, PartialEq)]
pub struct ImpliedCdf {
    xs: Vec<f64>,
    ys: Vec<f64>,
    h: Vec<f64>,
    m: Vec<f64>,
}

impl ImpliedCdf {
    pub fn new(c: &OptCurve) -> Self {
        let ks = &c.strikes;
        let mut xs = Vec::new();
        let mut ys: Vec<f64> = Vec::new();
        for i in 0..ks.len().saturating_sub(1) {
            let above = ((c.call[i] - c.call[i + 1]) / (ks[i + 1] - ks[i])).clamp(0.0, 1.0);
            xs.push((ks[i] + ks[i + 1]) / 2.0);
            let prev = ys.last().copied().unwrap_or(0.0);
            ys.push(prev.max(1.0 - above));
        }
        let n = xs.len();
        if n < 2 {
            return Self { xs, ys, h: Vec::new(), m: Vec::new() };
        }
        let h: Vec<f64> = (0..n - 1).map(|i| xs[i + 1] - xs[i]).collect();
        let d: Vec<f64> = (0..n - 1).map(|i| (ys[i + 1] - ys[i]) / h[i]).collect();
        let m = (0..n)
            .map(|i| {
                if i == 0 {
                    return d[0];
                }
                if i == n - 1 {
                    return d[n - 2];
                }
                if d[i - 1] * d[i] <= 0.0 {
                    return 0.0;
                }
                let w1 = 2.0 * h[i] + h[i - 1];
                let w2 = h[i] + 2.0 * h[i - 1];
                (w1 + w2) / (w1 / d[i - 1] + w2 / d[i])
            })
            .collect();
        Self { xs, ys, h, m }
    }

    fn seg(&self, p: f64) -> usize {
        let n = self.xs.len();
        let mut i = 0;
        while i < n - 2 && self.xs[i + 1] < p {
            i += 1;
        }
        i
    }

    /// Market-implied chance of settling below `p`.
    pub fn at(&self, p: f64) -> f64 {
        let (xs, ys, h, m) = (&self.xs, &self.ys, &self.h, &self.m);
        let n = xs.len();
        if n < 2 {
            return 0.5;
        }
        if p <= xs[0] {
            return ys[0];
        }
        if p >= xs[n - 1] {
            return ys[n - 1];
        }
        let i = self.seg(p);
        let t = (p - xs[i]) / h[i];
        let t2 = t * t;
        let t3 = t2 * t;
        let y = (2.0 * t3 - 3.0 * t2 + 1.0) * ys[i]
            + (t3 - 2.0 * t2 + t) * h[i] * m[i]
            + (-2.0 * t3 + 3.0 * t2) * ys[i + 1]
            + (t3 - t2) * h[i] * m[i + 1];
        y.clamp(0.0, 1.0)
    }

    /// Market-implied density at `p` (the slope of `at`).
    pub fn slope(&self, p: f64) -> f64 {
        let (xs, ys, h, m) = (&self.xs, &self.ys, &self.h, &self.m);
        let n = xs.len();
        if n < 2 || p <= xs[0] || p >= xs[n - 1] {
            return 0.0;
        }
        let i = self.seg(p);
        let t = (p - xs[i]) / h[i];
        let t2 = t * t;
        (((6.0 * t2 - 6.0 * t) / h[i]) * ys[i]
            + (3.0 * t2 - 4.0 * t + 1.0) * m[i]
            + ((-6.0 * t2 + 6.0 * t) / h[i]) * ys[i + 1]
            + (3.0 * t2 - 2.0 * t) * m[i + 1])
            .max(0.0)
    }
}

/* ======================================================================================================
 * Range product (hard edges, any range). The user sees one thing: "pays stake × multiplier if the price
 * settles inside [lo, hi]" (or outside). The house covers it with options behind the scenes:
 *   inside  → the condor on the listed strikes just outside the range (pays at least as much as the bet
 *             at every price, so the house is never short);
 *   outside → $1 cash minus the condor on the strikes just inside the range (or cash alone when the range
 *             is too narrow to fit one).
 * Users are quoted at the market's fair value with no fee: the house nets bets against each other and only
 * hedges what's left over.
 * ====================================================================================================== */

/// Four strikes of a condor: 0 below k1, rising to 1 at k2, flat to k3, falling to 0 at k4. k2 may equal k3.
pub type Condor = [f64; 4];

/// Call legs per $1 of payout for a condor (legs at the same strike merged, in first-seen order).
pub fn condor_legs([k1, k2, k3, k4]: Condor) -> Vec<Leg> {
    let mut legs: Vec<Leg> = Vec::with_capacity(4);
    let mut add = |k: f64, q: f64| match legs.iter_mut().find(|l| l.k == k) {
        Some(l) => l.q += q,
        None => legs.push(Leg { k, q }),
    };
    add(k1, 1.0 / (k2 - k1));
    add(k2, -1.0 / (k2 - k1));
    add(k3, -1.0 / (k4 - k3));
    add(k4, 1.0 / (k4 - k3));
    legs.retain(|l| l.q.abs() > 1e-15);
    legs
}

/// Smallest condor on listed strikes that pays ≥ 1 everywhere in [lo, hi]. None if the strikes don't reach.
pub fn outer_condor(strikes: &[f64], lo: f64, hi: f64) -> Option<Condor> {
    let i = strikes.iter().rposition(|&k| k <= lo + 1e-9)?;
    let j = strikes.iter().position(|&k| k >= hi - 1e-9)?;
    if i < 1 || j + 2 > strikes.len() || hi <= lo {
        return None;
    }
    Some([strikes[i - 1], strikes[i], strikes[j], strikes[j + 1]])
}

/// Largest condor on listed strikes that pays ≤ 1 inside [lo, hi] and 0 outside it. None if none fits.
pub fn inner_condor(strikes: &[f64], lo: f64, hi: f64) -> Option<Condor> {
    let i = strikes.iter().position(|&k| k >= lo - 1e-9)?;
    let j = strikes.iter().rposition(|&k| k <= hi + 1e-9)?;
    if (j as i64) - (i as i64) < 2 {
        return None;
    }
    Some([strikes[i], strikes[i + 1], strikes[j - 1], strikes[j]])
}

/// The condor the house holds for a bet (+1 for inside, −1 for outside, which also holds $1 per $1 of payout).
pub fn range_hedge(strikes: &[f64], side: Side, lo: f64, hi: f64) -> Option<Condor> {
    match side {
        Side::In => outer_condor(strikes, lo, hi),
        Side::Out => inner_condor(strikes, lo, hi),
    }
}

fn condor_mid(c: &OptCurve, k: Option<Condor>) -> f64 {
    k.map_or(0.0, |k| condor_legs(k).iter().fold(0.0, |a, l| a + l.q * call_at(c, l.k)))
}

/// True when [lo, hi] can be priced and covered on this curve.
pub fn in_range_of_strikes(c: &OptCurve, lo: f64, hi: f64) -> bool {
    let n = c.strikes.len();
    n >= 2 && hi > lo && lo >= c.strikes[1] && hi <= c.strikes[n - 2]
}

/// Market fair value of $1 paid if the price settles inside [lo, hi] (or outside): the implied chance of landing
/// there, kept between what the inner and outer condors are worth (so it can never disagree with the hedges).
pub fn range_fair(c: &OptCurve, side: Side, lo: f64, hi: f64) -> f64 {
    range_fair_with(c, &ImpliedCdf::new(c), side, lo, hi)
}

/// `range_fair` with a prebuilt `ImpliedCdf` for the same curve (saves rebuilding it for every range).
pub fn range_fair_with(c: &OptCurve, cdf: &ImpliedCdf, side: Side, lo: f64, hi: f64) -> f64 {
    let floor = condor_mid(c, inner_condor(&c.strikes, lo, hi)).max(0.0);
    let outer = condor_mid(c, outer_condor(&c.strikes, lo, hi));
    // JavaScript's `outer || 1`: no outer condor (0) or an unpriceable one (NaN) caps at 1.
    let cap = if outer == 0.0 || outer.is_nan() { 1.0 } else { outer }.min(1.0);
    // Clamped to [0, 1]: noisy marks can price the outer condor below zero, which would make the cap negative.
    let pin = (cdf.at(hi) - cdf.at(lo)).max(floor).min(cap).clamp(0.0, 1.0);
    match side {
        Side::In => pin,
        Side::Out => 1.0 - pin,
    }
}

/// Cost per $1 of payout if the house hedged this one bet by itself, as a taker. None when a leg has no quote.
pub fn standalone_hedge_cost(c: &OptCurve, side: Side, lo: f64, hi: f64) -> Option<f64> {
    let k = range_hedge(&c.strikes, side, lo, hi);
    match side {
        Side::In => trade_cost(c, &condor_legs(k?)),
        Side::Out => match k {
            None => Some(1.0),
            Some(k) => Some(1.0 + trade_cost(c, &flip(&condor_legs(k)))?),
        },
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct RangeQuote {
    pub prob: f64,
    pub mult: f64,
    pub skew: f64,
    #[cfg_attr(feature = "ts", ts(type = "[number, number, number, number] | null"))]
    pub hedge: Option<Condor>,
    pub hedge_cost: Option<f64>,
}

/// Multiplier = 1 ÷ fair value × inventory skew (no fee).
pub fn range_quote(
    curve: &OptCurve,
    book: Option<&OptBook>,
    side: Side,
    lo: f64,
    hi: f64,
    stake: f64,
) -> Result<RangeQuote, Rejected> {
    if !in_range_of_strikes(curve, lo, hi) {
        let reason = if hi <= lo || curve.strikes.len() < 2 {
            "The upper bound must be above the lower bound.".to_string()
        } else {
            let n = curve.strikes.len();
            format!(
                "Keep the range between {} and {} for this expiry.",
                crate::fmt::locale_number(curve.strikes[1]),
                crate::fmt::locale_number(curve.strikes[n - 2]),
            )
        };
        return Err(Rejected::new(0.0, reason));
    }
    let prob = range_fair(curve, side, lo, hi);
    if prob < MIN_PROB {
        return Err(Rejected::new(
            prob,
            match side {
                Side::In => "This range is under 1% likely. Widen it or move it closer to the price.",
                Side::Out => "This range covers almost every outcome. Narrow it to bet outside.",
            },
        ));
    }
    if prob > MAX_PROB {
        return Err(Rejected::new(
            prob,
            match side {
                Side::In => "This range is almost certain, so it would pay under 1.05×. Narrow it.",
                Side::Out => {
                    "Settling outside this range is almost certain. Widen the range or move it closer to the price."
                }
            },
        ));
    }
    let base = 1.0 / prob;
    let mut skew = 1.0;
    if let Some(book) = book.filter(|b| !b.grid.is_empty()) {
        let payout = stake.max(0.0) * base;
        let mut grid: Vec<f64> = book.grid.iter().copied().chain(edge_points(lo, hi)).collect();
        grid.sort_by(|a, b| a.total_cmp(b));
        grid.dedup();
        let at = |arr: &[f64]| grid.iter().map(|&s| interp_at(&book.grid, arr, s)).collect::<Vec<_>>();
        let (liab, hedge) = (at(&book.liab), at(&book.hedge));
        let extra = bet_liability(&grid, side, lo, hi, 0.0, 0.0, payout);
        skew = skew_factor(
            worst_loss(&liab, &hedge, book.cash, None, 0.0),
            worst_loss(&liab, &hedge, book.cash, Some(&extra), stake),
            book.limit,
        );
    }
    Ok(RangeQuote {
        prob,
        mult: base * skew,
        skew,
        hedge: range_hedge(&curve.strikes, side, lo, hi),
        hedge_cost: standalone_hedge_cost(curve, side, lo, hi),
    })
}

/// Early-close value: fair value of the remaining payout.
pub fn range_mark_value(c: &OptCurve, side: Side, lo: f64, hi: f64, payout: f64) -> f64 {
    payout * range_fair(c, side, lo, hi)
}

/// Points just inside and outside a hard range edge, where a liability can jump.
pub fn edge_points(lo: f64, hi: f64) -> [f64; 4] {
    let e = |x: f64| (x.abs() * 1e-9).max(1e-9);
    [lo - e(lo), lo, hi, hi + e(hi)]
}

/// A book vector at price `s`. Exact at grid points, linear between them.
fn interp_at(grid: &[f64], v: &[f64], s: f64) -> f64 {
    let last = grid.len() - 1;
    if s <= grid[0] {
        return v[0];
    }
    if s >= grid[last] {
        return v[last];
    }
    let mut i = 1;
    while grid[i] < s {
        i += 1;
    }
    let t = (s - grid[i - 1]) / (grid[i] - grid[i - 1]);
    v[i - 1] + t * (v[i] - v[i - 1])
}
