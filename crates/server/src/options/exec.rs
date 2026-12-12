//! What it costs to actually trade a set of call legs on a venue: buy at the ask, sell at the bid, plus fees.
//! Each leg trades the out-of-the-money option at its strike; a put stands in for a call by put–call parity
//! (call = put + one unit of the underlying), and the underlying leg goes through the perp.

use pricing::options::Leg;
use pricing::types::Venue;

use super::venues::{Chain, Quote, yyyymmdd};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InstType {
    C,
    P,
    Perp,
}

impl InstType {
    pub fn as_str(self) -> &'static str {
        match self {
            InstType::C => "C",
            InstType::P => "P",
            InstType::Perp => "PERP",
        }
    }
    pub fn parse(s: &str) -> Self {
        match s {
            "C" => InstType::C,
            "P" => InstType::P,
            _ => InstType::Perp,
        }
    }
}

/// Taker fee per contract: Derive charges min(0.03% of index, 12.5% of premium). Hypercall charges 0 for now.
pub fn fee_per_contract(ch: &Chain, premium: f64) -> f64 {
    if ch.venue == Venue::Derive { (0.0003 * ch.fwd).min(0.125 * premium) } else { 0.0 }
}

/// Flat fee per order (Derive's base fee).
pub fn base_fee(v: Venue) -> f64 {
    if v == Venue::Derive { 0.5 } else { 0.0 }
}

/// Perp taker fee rate (Derive).
pub const PERP_FEE: f64 = 0.0003;

pub fn otm_type(ch: &Chain, k: f64) -> InstType {
    if k >= ch.fwd { InstType::C } else { InstType::P }
}

/// The raw quote of the C or P at strike k.
pub fn quote_at(ch: &Chain, k: f64, t: InstType) -> Option<Quote> {
    let row = ch.rows.iter().find(|r| r.k == k)?;
    if t == InstType::C { row.c } else { row.p }
}

/// Converts a put price into the equivalent call price at the same strike (C = P + F − K).
pub fn to_call_equiv(ch: &Chain, k: f64, t: InstType, px: f64) -> f64 {
    if t == InstType::C { px } else { px + ch.fwd - k }
}

#[derive(Clone, Copy, Debug)]
pub struct LegsCost {
    /// Value at marks, per unit of legs.
    pub mark: f64,
    /// Cost to put the legs on as a taker; None if any leg lacks the quote it needs.
    pub exec: Option<f64>,
    /// Per-contract fees (excludes the flat per-order fee).
    pub fee: f64,
}

/// Cost of acquiring `legs` (q > 0 buys, q < 0 sells), in the same units as q × call price.
pub fn legs_cost(ch: &Chain, legs: &[Leg]) -> LegsCost {
    let (mut mark, mut exec, mut fee) = (0.0, Some(0.0), 0.0);
    for &Leg { k, q } in legs {
        let t = otm_type(ch, k);
        let Some(qt) = quote_at(ch, k, t) else { return LegsCost { mark: f64::NAN, exec: None, fee: 0.0 } };
        mark += q * to_call_equiv(ch, k, t, qt.mark);
        let px = if q > 0.0 { qt.ask } else { qt.bid };
        exec = exec.and_then(|e| (px > 0.0).then(|| e + q * to_call_equiv(ch, k, t, px)));
        fee += q.abs() * fee_per_contract(ch, qt.mark);
    }
    LegsCost { mark, exec, fee }
}

fn strike_name(k: f64) -> String {
    let s = if k.fract() == 0.0 { format!("{}", k as i64) } else { format!("{k}") };
    s.replace('.', "_")
}

/// The venue's instrument name, e.g. BTC-20261213-48000-C (gold is XAUT on Derive).
pub fn instrument_name(sym: &str, expiry: i64, k: f64, t: InstType) -> String {
    format!("{}-{}-{}-{}", pricing::markets::venue_currency(sym), yyyymmdd(expiry), strike_name(k), t.as_str())
}

pub fn perp_name(sym: &str) -> String {
    format!("{}-PERP", pricing::markets::venue_currency(sym))
}
