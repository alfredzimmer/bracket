//! WebAssembly bindings: the browser prices ranges with exactly the code the server uses.
//!
//! `web/src/pricing.ts` wraps these into the same function shapes the frontend used before (`rangeQuote`,
//! `densityFn`, …). Quotes come back as `{ ok: true, … }` or `{ ok: false, prob, reason }` objects; missing values
//! are `null`.

use pricing::markets;
use pricing::model::{self, QuoteInput};
use pricing::options::{self as o, ImpliedCdf};
use pricing::types::{OptBook, OptCurve, Rejected, Side};
use serde::Serialize;
use wasm_bindgen::prelude::*;

pub fn parse_side(s: &str) -> Result<Side, String> {
    match s {
        "in" => Ok(Side::In),
        "out" => Ok(Side::Out),
        _ => Err(format!("side must be \"in\" or \"out\", got {s:?}")),
    }
}

fn side(s: &str) -> Result<Side, JsError> {
    parse_side(s).map_err(|e| JsError::new(&e))
}

fn to_js<T: Serialize + ?Sized>(v: &T) -> JsValue {
    v.serialize(&serde_wasm_bindgen::Serializer::json_compatible()).unwrap_or(JsValue::NULL)
}

/// A quote result as the frontend expects it: `{ ok: true, ...quote }` or `{ ok: false, prob, reason }`.
#[derive(Serialize)]
#[serde(untagged)]
pub enum Tagged<'a, T: Serialize> {
    Ok {
        ok: bool,
        #[serde(flatten)]
        quote: &'a T,
    },
    Err {
        ok: bool,
        #[serde(flatten)]
        rejected: &'a Rejected,
    },
}

pub fn tagged<T: Serialize>(r: &Result<T, Rejected>) -> Tagged<'_, T> {
    match r {
        Ok(quote) => Tagged::Ok { ok: true, quote },
        Err(rejected) => Tagged::Err { ok: false, rejected },
    }
}

/// One option-chain curve, parsed once and kept in WebAssembly memory so repeated pricing (a ladder of rows, a chart
/// of densities) doesn't re-send the chain each call.
#[wasm_bindgen]
pub struct Curve {
    c: OptCurve,
    cdf: ImpliedCdf,
}

#[wasm_bindgen]
impl Curve {
    #[wasm_bindgen(constructor)]
    pub fn new(curve: JsValue) -> Result<Curve, JsError> {
        let c: OptCurve = serde_wasm_bindgen::from_value(curve)?;
        let cdf = ImpliedCdf::new(&c);
        Ok(Curve { c, cdf })
    }

    #[wasm_bindgen(js_name = rangeFair)]
    pub fn range_fair(&self, side_: &str, lo: f64, hi: f64) -> Result<f64, JsError> {
        Ok(o::range_fair_with(&self.c, &self.cdf, side(side_)?, lo, hi))
    }

    #[wasm_bindgen(js_name = rangeMarkValue)]
    pub fn range_mark_value(&self, side_: &str, lo: f64, hi: f64, payout: f64) -> Result<f64, JsError> {
        Ok(payout * o::range_fair_with(&self.c, &self.cdf, side(side_)?, lo, hi))
    }

    /// `book` may be null/undefined (no inventory skew).
    #[wasm_bindgen(js_name = rangeQuote)]
    pub fn range_quote(&self, book: JsValue, side_: &str, lo: f64, hi: f64, stake: f64) -> Result<JsValue, JsError> {
        let book: Option<OptBook> =
            if book.is_null() || book.is_undefined() { None } else { Some(serde_wasm_bindgen::from_value(book)?) };
        Ok(to_js(&tagged(&o::range_quote(&self.c, book.as_ref(), side(side_)?, lo, hi, stake))))
    }

    /// Soft-edged range on listed strikes, priced at what hedging it costs (ask/bid plus fees) × inventory skew.
    #[wasm_bindgen(js_name = optQuote)]
    pub fn opt_quote(&self, book: JsValue, side_: &str, lo: f64, hi: f64, stake: f64) -> Result<JsValue, JsError> {
        let book: Option<OptBook> =
            if book.is_null() || book.is_undefined() { None } else { Some(serde_wasm_bindgen::from_value(book)?) };
        Ok(to_js(&tagged(&o::opt_quote(&self.c, book.as_ref(), side(side_)?, lo, hi, stake))))
    }

    #[wasm_bindgen(js_name = inRangeOfStrikes)]
    pub fn in_range_of_strikes(&self, lo: f64, hi: f64) -> bool {
        o::in_range_of_strikes(&self.c, lo, hi)
    }

    /// Market-implied chance of settling below `p`.
    #[wasm_bindgen(js_name = probBelow)]
    pub fn prob_below(&self, p: f64) -> f64 {
        self.cdf.at(p)
    }

    /// Market-implied density at `p`.
    pub fn density(&self, p: f64) -> f64 {
        self.cdf.slope(p)
    }

    /// Early-close value of a strike-edged bet (what unwinding its hedge returns), or undefined.
    #[wasm_bindgen(js_name = optMarkValue)]
    pub fn opt_mark_value(&self, side_: &str, lo: f64, hi: f64, payout: f64) -> Result<Option<f64>, JsError> {
        Ok(o::opt_mark_value(&self.c, side(side_)?, lo, hi, payout))
    }

    /// Mid value of $1 on a strike-edged range, or undefined if [lo, hi] isn't a valid strike pair.
    #[wasm_bindgen(js_name = rangeValue)]
    pub fn range_value(&self, side_: &str, lo: f64, hi: f64) -> Result<Option<f64>, JsError> {
        let s = side(side_)?;
        Ok(o::range_shape(&self.c.strikes, lo, hi).map(|shape| o::range_value(&self.c, &shape, s)))
    }
}

/* ---------- practice-market model ---------- */

#[wasm_bindgen]
pub fn sigma(vol: f64, ms_left: f64) -> f64 {
    model::sigma(vol, ms_left)
}

#[wasm_bindgen(js_name = probBelow)]
pub fn prob_below(spot: f64, k: f64, s: f64) -> f64 {
    model::prob_below(spot, k, s)
}

#[wasm_bindgen(js_name = probInside)]
pub fn prob_inside(spot: f64, lo: f64, hi: f64, s: f64) -> f64 {
    model::prob_inside(spot, lo, hi, s)
}

#[wasm_bindgen(js_name = winProb)]
pub fn win_prob(side_: &str, spot: f64, lo: f64, hi: f64, s: f64) -> Result<f64, JsError> {
    Ok(model::win_prob(side(side_)?, spot, lo, hi, s))
}

#[wasm_bindgen]
pub fn density(spot: f64, k: f64, s: f64) -> f64 {
    model::density(spot, k, s)
}

#[wasm_bindgen(js_name = modelQuote)]
pub fn model_quote(side_: &str, spot: f64, vol: f64, ms_left: f64, lo: f64, hi: f64) -> Result<JsValue, JsError> {
    let q = model::quote(QuoteInput { side: side(side_)?, spot, vol, ms_left, lo, hi });
    Ok(to_js(&tagged(&q)))
}

#[wasm_bindgen(js_name = niceStep)]
pub fn nice_step(x: f64) -> f64 {
    model::nice_step(x)
}

#[wasm_bindgen(js_name = ladderStep)]
pub fn ladder_step(spot: f64, vol: f64, ms_left: f64) -> f64 {
    model::ladder_step(spot, vol, ms_left)
}

/* ---------- range helpers ---------- */

#[wasm_bindgen(js_name = inFraction)]
pub fn in_fraction(lo: f64, hi: f64, wl: f64, wh: f64, s: f64) -> f64 {
    o::in_fraction(lo, hi, wl, wh, s)
}

/// The condor shape for a strike-edged range, or null.
#[wasm_bindgen(js_name = rangeShape)]
pub fn range_shape(strikes: Vec<f64>, lo: f64, hi: f64) -> JsValue {
    to_js(&o::range_shape(&strikes, lo, hi))
}

/* ---------- markets ---------- */

/// Next settlement time still open in a practice series, or undefined for an unknown key.
#[wasm_bindgen(js_name = nextExpiry)]
pub fn next_expiry(key: &str, now: f64) -> Option<f64> {
    markets::next_expiry(key, now as i64).map(|t| t as f64)
}

#[wasm_bindgen]
pub fn assets() -> JsValue {
    to_js(markets::ASSETS)
}

#[wasm_bindgen]
pub fn series() -> JsValue {
    to_js(&markets::series())
}

#[wasm_bindgen(js_name = cutoffMs)]
pub fn cutoff_ms() -> f64 {
    markets::CUTOFF_MS as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_serialize_with_an_ok_flag() {
        let ok: Result<model::ModelQuote, Rejected> = Ok(model::ModelQuote { prob: 0.25, mult: 4.0 });
        let v = serde_json_value(&tagged(&ok));
        assert_eq!(v, r#"{"ok":true,"prob":0.25,"mult":4.0}"#);
        let err: Result<model::ModelQuote, Rejected> = Err(Rejected::new(0.0, "nope"));
        assert_eq!(serde_json_value(&tagged(&err)), r#"{"ok":false,"prob":0.0,"reason":"nope"}"#);
    }

    #[test]
    fn sides_parse() {
        assert_eq!(parse_side("in"), Ok(Side::In));
        assert_eq!(parse_side("out"), Ok(Side::Out));
        assert!(parse_side("IN").is_err());
    }

    fn serde_json_value<T: Serialize>(v: &T) -> String {
        serde_json::to_string(v).unwrap()
    }
}
