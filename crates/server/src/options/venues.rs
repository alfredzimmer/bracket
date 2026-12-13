//! Read-only adapters for Derive and Hypercall public market data. No keys, no orders.
//! Each venue is reduced to the same Chain shape: one expiry, one row per strike, call and put quotes.

use pricing::markets::venue_currency;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::OnceLock;

use pricing::types::{OptCurve, Venue};
use serde_json::{Value, json};

use crate::app::{App, now_ms};
use crate::feed::anyhow_lite::Result;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Quote {
    /// Best bid / ask in USD per contract, 0 when there is none.
    pub bid: f64,
    pub ask: f64,
    pub mark: f64,
    pub iv: f64,
}

#[derive(Clone, Debug, Default)]
pub struct ChainRow {
    pub k: f64,
    pub c: Option<Quote>,
    pub p: Option<Quote>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuoteKind {
    /// Resting order book.
    Firm,
    /// Maker indications that can't be hit directly (Hypercall).
    Indicative,
}

impl QuoteKind {
    pub fn as_str(self) -> &'static str {
        match self {
            QuoteKind::Firm => "firm",
            QuoteKind::Indicative => "indicative",
        }
    }
}

#[derive(Debug)]
pub struct Chain {
    pub venue: Venue,
    pub sym: String,
    /// Expiry, ms.
    pub expiry: i64,
    pub fwd: f64,
    pub rows: Vec<ChainRow>,
    pub quote_kind: QuoteKind,
    /// Smallest tradable size and size increment, in contracts.
    pub min_amount: f64,
    pub amount_step: f64,
    pub updated_at: i64,
    /// The reduced pricing curve, built on first use (see `chains::curve_of`).
    pub curve: OnceLock<Option<Arc<OptCurve>>>,
}

fn num(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(0.0),
        Value::String(s) => s.parse::<f64>().ok().filter(|x| x.is_finite()).unwrap_or(0.0),
        _ => 0.0,
    }
}

/* ---------- Derive ---------- */

const DERIVE: &str = "https://api.derive.xyz/v3";

pub(crate) async fn derive(app: &App, method: &str, params: Value) -> Result<Value> {
    let res = app.http.post(format!("{DERIVE}/{method}")).json(&params).send().await?;
    if !res.status().is_success() {
        return Err(format!("{DERIVE}/{method}: HTTP {}", res.status()).into());
    }
    let mut body: Value = res.json().await?;
    if let Some(err) = body.get("error").filter(|e| !e.is_null()) {
        let msg = err["message"].as_str().map_or_else(|| err.to_string(), str::to_string);
        return Err(format!("Derive {method}: {msg}").into());
    }
    Ok(body["result"].take())
}

#[derive(Clone, Debug)]
pub struct DeriveExpiry {
    pub expiry: i64,
    pub strikes: Vec<f64>,
    pub min_amount: f64,
    pub amount_step: f64,
}

/// Active option expiries for `sym`, with their listed strikes.
pub async fn derive_expiries(app: &App, sym: &str) -> Result<Vec<DeriveExpiry>> {
    let r = derive(
        app,
        "public/get_all_instruments",
        json!({ "instrument_type": "option", "currency": venue_currency(sym), "expired": false, "page_size": 1000 }),
    )
    .await?;
    Ok(parse_derive_instruments(&r))
}

/// Expiries and strikes from a `public/get_all_instruments` result.
pub fn parse_derive_instruments(r: &Value) -> Vec<DeriveExpiry> {
    let mut by: BTreeMap<i64, DeriveExpiry> = BTreeMap::new();
    for i in r["instruments"].as_array().into_iter().flatten() {
        if i["is_active"] != true || i["option_details"].is_null() {
            continue;
        }
        let expiry = (num(&i["option_details"]["expiry"]) * 1000.0) as i64;
        let e = by.entry(expiry).or_insert_with(|| DeriveExpiry {
            expiry,
            strikes: Vec::new(),
            min_amount: num(&i["minimum_amount"]),
            amount_step: num(&i["amount_step"]),
        });
        e.strikes.push(num(&i["option_details"]["strike"]));
    }
    by.into_values()
        .map(|mut e| {
            e.strikes.sort_by(f64::total_cmp);
            e.strikes.dedup();
            e
        })
        .collect()
}

pub fn yyyymmdd(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).map(|d| d.format("%Y%m%d").to_string()).unwrap_or_default()
}

pub async fn derive_chain(app: &App, sym: &str, e: &DeriveExpiry) -> Result<Chain> {
    let r = derive(
        app,
        "public/get_tickers",
        json!({ "instrument_type": "option", "currency": venue_currency(sym), "expiry_date": yyyymmdd(e.expiry) }),
    )
    .await?;
    Ok(parse_derive_tickers(sym, e, &r, now_ms()))
}

/// Builds a chain from a `public/get_tickers` result.
pub fn parse_derive_tickers(sym: &str, e: &DeriveExpiry, r: &Value, now: i64) -> Chain {
    let mut rows: BTreeMap<u64, ChainRow> = BTreeMap::new();
    let mut fwd = 0.0;
    for (name, t) in r["tickers"].as_object().into_iter().flatten() {
        let parts: Vec<&str> = name.split('-').collect();
        let (Some(k_str), Some(cp)) = (parts.get(2), parts.get(3)) else { continue };
        let k = num(&Value::String(k_str.replace('_', ".")));
        let op = &t["option_pricing"];
        if fwd == 0.0 && num(&op["f"]) > 0.0 {
            fwd = num(&op["f"]);
        }
        let qt = Quote { bid: num(&t["b"]), ask: num(&t["a"]), mark: num(&t["M"]), iv: num(&op["i"]) };
        let row = rows.entry(k.to_bits()).or_insert_with(|| ChainRow { k, ..Default::default() });
        if *cp == "C" { row.c = Some(qt) } else { row.p = Some(qt) }
    }
    let mut rows: Vec<ChainRow> = rows.into_values().collect();
    rows.sort_by(|a, b| a.k.total_cmp(&b.k));
    Chain {
        venue: Venue::Derive,
        sym: sym.to_string(),
        expiry: e.expiry,
        fwd,
        rows,
        quote_kind: QuoteKind::Firm,
        min_amount: e.min_amount,
        amount_step: e.amount_step,
        updated_at: now,
        curve: OnceLock::new(),
    }
}

/// Settlement prices Derive has published for `sym`, keyed by expiry (ms).
pub async fn derive_settlements(app: &App, sym: &str) -> Result<HashMap<i64, f64>> {
    let r = derive(app, "public/get_option_settlement_prices", json!({ "currency": venue_currency(sym) })).await?;
    Ok(r["expiries"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|x| ((num(&x["utc_expiry_sec"]) * 1000.0) as i64, num(&x["price"])))
        .collect())
}

/* ---------- Hypercall ---------- */

const HYPERCALL: &str = "https://api.hypercall.xyz";

/// Every listed expiry for `sym`. Hypercall's order book is usually empty, so bid/ask fall back to the makers'
/// indicative quotes, and the chain is marked indicative.
pub async fn hypercall_chains(app: &App, sym: &str) -> Result<Vec<Chain>> {
    let res = app.http.get(format!("{HYPERCALL}/options-summary")).query(&[("currency", sym)]).send().await?;
    if !res.status().is_success() {
        return Err(format!("{HYPERCALL}/options-summary: HTTP {}", res.status()).into());
    }
    let body: Value = res.json().await?;
    struct Acc {
        fwd: f64,
        firm: bool,
        rows: BTreeMap<u64, ChainRow>,
    }
    let mut by: BTreeMap<i64, Acc> = BTreeMap::new();
    for t in body["result"].as_array().into_iter().flatten() {
        let name = t["instrument_name"].as_str().unwrap_or_default();
        let parts: Vec<&str> = name.split('-').collect();
        let (Some(k_str), Some(cp)) = (parts.get(2), parts.get(3)) else { continue };
        let expiry = num(&t["expiration_timestamp"]) as i64;
        let ch = by.entry(expiry).or_insert_with(|| Acc {
            fwd: num(&t["underlying_price"]),
            firm: false,
            rows: BTreeMap::new(),
        });
        let firm = num(&t["bid_price"]) > 0.0 && num(&t["ask_price"]) > 0.0;
        ch.firm |= firm;
        let (bid, ask) = if firm {
            (num(&t["bid_price"]), num(&t["ask_price"]))
        } else {
            (num(&t["indicative_bid_price"]), num(&t["indicative_ask_price"]))
        };
        // mark_price can be a stale last trade far outside the quotes, so use the quote mid, else the model price.
        let mark = if bid > 0.0 && ask > 0.0 { (bid + ask) / 2.0 } else { num(&t["theoretical_price"]) };
        let qt = Quote { bid, ask, mark, iv: num(&t["mark_iv"]) };
        let k = num(&Value::String(k_str.to_string()));
        let row = ch.rows.entry(k.to_bits()).or_insert_with(|| ChainRow { k, ..Default::default() });
        if *cp == "C" { row.c = Some(qt) } else { row.p = Some(qt) }
    }
    let now = now_ms();
    Ok(by
        .into_iter()
        .map(|(expiry, a)| {
            let mut rows: Vec<ChainRow> = a.rows.into_values().collect();
            rows.sort_by(|x, y| x.k.total_cmp(&y.k));
            Chain {
                venue: Venue::Hypercall,
                sym: sym.to_string(),
                expiry,
                fwd: a.fwd,
                rows,
                quote_kind: if a.firm { QuoteKind::Firm } else { QuoteKind::Indicative },
                min_amount: 1e-6,
                amount_step: 1e-6,
                updated_at: now,
                curve: OnceLock::new(),
            }
        })
        .collect())
}
