//! Hyperliquid perp market data for the trade screen: the L2 order book plus mark, oracle, funding, open interest
//! and volume. Read from Hyperliquid's public info API on request and cached for a couple of seconds, so many
//! viewers cost Hyperliquid one request pair per asset, not one per viewer.
//!
//! BTC and ETH use Hyperliquid's own perps; the S&P 500, Nasdaq 100, NVDA, gold and oil use the trade.xyz perps their
//! prices come from (`xyz:GOLD`, …).

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use pricing::markets::AssetConfig;
use pricing::types::PriceSource;
use serde_json::{Value, json};

use crate::app::{App, now_ms};

const HL_INFO: &str = "https://api.hyperliquid.xyz/info";
const TTL_MS: i64 = 2_000;
const LEVELS: usize = 12;

static CACHE: LazyLock<Mutex<HashMap<&'static str, (i64, Value)>>> = LazyLock::new(Default::default);

/// The Hyperliquid coin for an asset: its own perp for crypto, the trade.xyz perp otherwise.
fn coin(a: &AssetConfig) -> &'static str {
    a.product(PriceSource::Hyperliquid).unwrap_or(a.sym)
}

fn num(v: &Value) -> f64 {
    v.as_str().and_then(|s| s.parse().ok()).or_else(|| v.as_f64()).unwrap_or(0.0)
}

async fn info(app: &App, body: Value) -> Result<Value, String> {
    let res =
        app.http.post(HL_INFO).json(&body).timeout(Duration::from_secs(6)).send().await.map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("HTTP {}", res.status()));
    }
    res.json().await.map_err(|e| e.to_string())
}

fn side(levels: &Value) -> Vec<Value> {
    levels
        .as_array()
        .map(|a| {
            a.iter()
                .take(LEVELS)
                .map(|l| json!({ "px": num(&l["px"]), "sz": num(&l["sz"]), "n": l["n"].as_i64().unwrap_or(0) }))
                .collect()
        })
        .unwrap_or_default()
}

async fn fetch(app: &App, a: &AssetConfig) -> Result<Value, String> {
    let coin = coin(a);
    let ctx_req = match coin.split_once(':') {
        Some((dex, _)) => json!({ "type": "metaAndAssetCtxs", "dex": dex }),
        None => json!({ "type": "metaAndAssetCtxs" }),
    };
    let (book, ctxs) = tokio::join!(info(app, json!({ "type": "l2Book", "coin": coin })), info(app, ctx_req));
    let (book, ctxs) = (book?, ctxs?);

    let names = ctxs[0]["universe"].as_array().ok_or("unexpected meta response")?;
    let i = names.iter().position(|u| u["name"] == coin).ok_or_else(|| format!("{coin} is not listed"))?;
    let c = &ctxs[1][i];
    let mark = num(&c["markPx"]);
    let oi = num(&c["openInterest"]);
    Ok(json!({
        "coin": coin,
        "t": book["time"].as_i64().unwrap_or_else(now_ms),
        "mark": mark,
        "oracle": num(&c["oraclePx"]),
        "mid": num(&c["midPx"]),
        "prevDayPx": num(&c["prevDayPx"]),
        // Hourly funding rate; longs pay shorts when positive.
        "funding": num(&c["funding"]),
        "premium": num(&c["premium"]),
        "oi": oi,
        "oiUsd": oi * mark,
        "dayVolUsd": num(&c["dayNtlVlm"]),
        "maxLeverage": names[i]["maxLeverage"].as_i64().unwrap_or(0),
        "bids": side(&book["levels"][0]),
        "asks": side(&book["levels"][1]),
    }))
}

/// Perp snapshot for one asset, at most `TTL_MS` old.
pub async fn snapshot(app: &App, a: &'static AssetConfig) -> Result<Value, String> {
    let now = now_ms();
    if let Some((t, v)) = CACHE.lock().unwrap().get(a.sym)
        && now - t < TTL_MS
    {
        return Ok(v.clone());
    }
    let v = fetch(app, a).await?;
    CACHE.lock().unwrap().insert(a.sym, (now, v.clone()));
    Ok(v)
}
