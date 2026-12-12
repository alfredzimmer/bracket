//! Spot prices and candles for every asset: Coinbase (crypto), Hyperliquid trade.xyz perps (gold, NVDA, oil, EUR),
//! or a simulated random walk when a live source is unavailable.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use pricing::markets::AssetConfig;
use pricing::types::{Candle, PriceSource};
use rand::Rng;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

use crate::app::{App, Shared, now_ms};

/// Candle sizes kept in memory (seconds). Matches the chart granularity of each expiry series.
pub const GRANS: [i64; 5] = [60, 300, 900, 3600, 21600];
const KEEP: usize = 420;
const YEAR_MS: f64 = 365.0 * 24.0 * 3_600_000.0;
const COINBASE_REST: &str = "https://api.exchange.coinbase.com";
const COINBASE_WS: &str = "wss://ws-feed.exchange.coinbase.com";
const HL_INFO: &str = "https://api.hyperliquid.xyz/info";
const HL_WS: &str = "wss://api.hyperliquid.xyz/ws";

fn gauss(rng: &mut impl Rng) -> f64 {
    let mut u = 0.0;
    while u == 0.0 {
        u = rng.random::<f64>();
    }
    (-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * rng.random::<f64>()).cos()
}

pub struct MarketState {
    pub source: PriceSource,
    pub price: f64,
    pub last_tick: i64,
    pub series: HashMap<i64, Vec<Candle>>,
}

pub struct Market {
    pub cfg: &'static AssetConfig,
    pub state: Mutex<MarketState>,
}

impl MarketState {
    fn tick(&mut self, price: f64, ts: i64) {
        if !(price > 0.0) {
            return;
        }
        self.price = price;
        self.last_tick = self.last_tick.max(ts);
        let sec = ts.div_euclid(1000);
        for g in GRANS {
            let arr = self.series.entry(g).or_default();
            let bucket = sec - sec.rem_euclid(g);
            match arr.last_mut() {
                Some(last) if last.t == bucket => {
                    last.h = last.h.max(price);
                    last.l = last.l.min(price);
                    last.c = price;
                }
                Some(last) if bucket <= last.t => {}
                _ => {
                    arr.push(Candle { t: bucket, o: price, h: price, l: price, c: price });
                    if arr.len() > KEEP {
                        let n = arr.len() - KEEP;
                        arr.drain(..n);
                    }
                }
            }
        }
    }
}

impl Market {
    pub fn new(cfg: &'static AssetConfig) -> Self {
        let series = GRANS.iter().map(|&g| (g, Vec::new())).collect();
        Self { cfg, state: Mutex::new(MarketState { source: cfg.source, price: 0.0, last_tick: 0, series }) }
    }

    pub fn lock(&self) -> std::sync::MutexGuard<'_, MarketState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn tick(&self, price: f64, ts: i64) {
        self.lock().tick(price, ts);
    }

    pub fn price(&self) -> f64 {
        self.lock().price
    }

    pub fn source(&self) -> PriceSource {
        self.lock().source
    }

    pub fn live(&self, now: i64, stale_ms: i64) -> bool {
        let s = self.lock();
        s.price > 0.0 && now - s.last_tick < stale_ms
    }

    pub fn change_24h(&self, now: i64) -> f64 {
        let s = self.lock();
        let arr = &s.series[&900];
        let target = now / 1000 - 86_400;
        let r = arr.iter().take_while(|c| c.t <= target).last().or(arr.first());
        r.map_or(0.0, |r| s.price / r.c - 1.0)
    }

    /// First traded price at or after `ts` (the open of the 1-minute candle starting then), if we have it.
    pub fn price_at(&self, ts: i64) -> Option<f64> {
        let t = ts.div_euclid(60_000) * 60;
        self.lock().series[&60].iter().find(|c| c.t == t).map(|c| c.o)
    }

    pub fn candles(&self, gran: i64) -> Vec<Candle> {
        self.lock().series.get(&gran).cloned().unwrap_or_default()
    }
}

/* ---------- simulated markets ---------- */

fn simulate_history(m: &Market, end: i64, end_price: f64) {
    // Walk backward from the current price so history ends exactly where live ticks start.
    let mut rng = rand::rng();
    let horizon = KEEP as i64 * GRANS[GRANS.len() - 1] * 1000;
    let mut pts = Vec::new();
    let mut p = end_price;
    let mut t = end;
    while t > end - horizon {
        pts.push((t, p));
        let dt = if t > end - 8 * 3_600_000 { 5_000 } else { 60_000 };
        p *= (-m.cfg.vol * (dt as f64 / YEAR_MS).sqrt() * gauss(&mut rng)).exp();
        t -= dt;
    }
    let mut s = m.lock();
    for &(t, p) in pts.iter().rev() {
        s.tick(p, t);
    }
}

fn start_sim(m: Arc<Market>, price: f64) {
    m.lock().source = PriceSource::Sim;
    simulate_history(&m, now_ms(), price);
    let step_sd = m.cfg.vol * (1000.0 / YEAR_MS).sqrt();
    tokio::spawn(async move {
        let mut iv = tokio::time::interval(Duration::from_secs(1));
        loop {
            iv.tick().await;
            let z = gauss(&mut rand::rng());
            let p = m.price() * (step_sd * z).exp();
            m.tick(p, now_ms());
        }
    });
}

pub async fn save_sim_state(app: &App) {
    let now = now_ms();
    for m in &app.markets {
        let (src, price) = {
            let s = m.lock();
            (s.source, s.price)
        };
        if src == PriceSource::Sim && price > 0.0 {
            let _ = sqlx::query(
                "INSERT INTO sim_state (sym, price, updated_at) VALUES ($1, $2, $3)
                 ON CONFLICT (sym) DO UPDATE SET price = excluded.price, updated_at = excluded.updated_at",
            )
            .bind(m.cfg.sym)
            .bind(price)
            .bind(now)
            .execute(&app.db.pool)
            .await;
        }
    }
}

/* ---------- Coinbase ---------- */

async fn coinbase_candles(app: &App, product: &str, query: &str) -> anyhow_lite::Result<Vec<Candle>> {
    let url = format!("{COINBASE_REST}/products/{product}/candles?{query}");
    let res = app.http.get(&url).timeout(Duration::from_secs(8)).send().await?;
    if !res.status().is_success() {
        return Err(format!("Coinbase candles {product}: HTTP {}", res.status()).into());
    }
    // Rows are [time, low, high, open, close, volume], newest first.
    let rows: Vec<Vec<f64>> = res.json().await?;
    let mut out: Vec<Candle> = rows
        .iter()
        .filter(|r| r.len() >= 5)
        .map(|r| Candle { t: r[0] as i64, l: r[1], h: r[2], o: r[3], c: r[4] })
        .collect();
    out.reverse();
    Ok(out)
}

async fn backfill_coinbase(app: &App, m: &Market) -> anyhow_lite::Result<()> {
    let product = m.cfg.product.unwrap_or_default();
    let mut sets = Vec::new();
    for g in GRANS {
        sets.push(coinbase_candles(app, product, &format!("granularity={g}")).await?);
    }
    let mut s = m.lock();
    s.price = sets[0].last().map_or(0.0, |c| c.c);
    for (g, rows) in GRANS.into_iter().zip(sets) {
        s.series.insert(g, rows);
    }
    Ok(())
}

fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default()
}

async fn fetch_coinbase_price_at(app: &App, m: &Market, ts: i64) -> Option<f64> {
    let q = format!("granularity=60&start={}&end={}", iso(ts), iso(ts + 60_000));
    let rows = coinbase_candles(app, m.cfg.product?, &q).await.ok()?;
    rows.iter().find(|r| r.t * 1000 == ts).map(|r| r.o)
}

async fn run_coinbase(live: Vec<Arc<Market>>) {
    let by: HashMap<&str, Arc<Market>> = live.iter().filter_map(|m| Some((m.cfg.product?, m.clone()))).collect();
    let products: Vec<&str> = by.keys().copied().collect();
    let mut backoff = 1u64;
    loop {
        match tokio_tungstenite::connect_async(COINBASE_WS).await {
            Ok((mut ws, _)) => {
                let sub = json!({ "type": "subscribe", "product_ids": products, "channels": ["ticker"] });
                if ws.send(Message::text(sub.to_string())).await.is_ok() {
                    backoff = 1;
                    println!("[feed] Coinbase connected ({})", products.join(", "));
                    while let Some(Ok(msg)) = ws.next().await {
                        let Message::Text(txt) = msg else { continue };
                        let Ok(v) = serde_json::from_str::<Value>(&txt) else { continue };
                        if v["type"] != "ticker" {
                            continue;
                        }
                        let Some(m) = v["product_id"].as_str().and_then(|p| by.get(p)) else { continue };
                        let price = v["price"].as_str().and_then(|p| p.parse().ok()).unwrap_or(0.0);
                        let ts = v["time"]
                            .as_str()
                            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                            .map_or_else(now_ms, |d| d.timestamp_millis());
                        m.tick(price, ts);
                    }
                }
            }
            Err(e) => eprintln!("[feed] Coinbase: {e}"),
        }
        eprintln!("[feed] Coinbase disconnected, retrying in {backoff}s");
        tokio::time::sleep(Duration::from_secs(backoff)).await;
        backoff = (backoff * 2).min(30);
    }
}

/* ---------- Hyperliquid (trade.xyz perps for gold, NVDA, oil, EUR) ---------- */

async fn hl_candles(app: &App, coin: &str, interval: &str, start: i64, end: i64) -> anyhow_lite::Result<Vec<Candle>> {
    let body = json!({ "type": "candleSnapshot", "req": { "coin": coin, "interval": interval, "startTime": start, "endTime": end } });
    let res = app.http.post(HL_INFO).json(&body).timeout(Duration::from_secs(8)).send().await?;
    if !res.status().is_success() {
        return Err(format!("Hyperliquid candles {coin} {interval}: HTTP {}", res.status()).into());
    }
    let data: Value = res.json().await?;
    let arr = data.as_array().ok_or_else(|| format!("Hyperliquid candles {coin} {interval}: unexpected response"))?;
    let f = |v: &Value| v.as_str().and_then(|s| s.parse::<f64>().ok()).or_else(|| v.as_f64()).unwrap_or(0.0);
    Ok(arr
        .iter()
        .map(|r| Candle {
            t: r["t"].as_i64().unwrap_or(0) / 1000,
            o: f(&r["o"]),
            h: f(&r["h"]),
            l: f(&r["l"]),
            c: f(&r["c"]),
        })
        .collect())
}

/// Roll candles up into `gran`-second buckets (Hyperliquid has no 6h interval).
fn roll_up(rows: &[Candle], gran: i64) -> Vec<Candle> {
    let mut out: Vec<Candle> = Vec::new();
    for r in rows {
        let t = r.t - r.t.rem_euclid(gran);
        match out.last_mut() {
            Some(last) if last.t == t => {
                last.h = last.h.max(r.h);
                last.l = last.l.min(r.l);
                last.c = r.c;
            }
            _ => out.push(Candle { t, ..*r }),
        }
    }
    out
}

fn tail(mut v: Vec<Candle>) -> Vec<Candle> {
    if v.len() > KEEP {
        v.drain(..v.len() - KEEP);
    }
    v
}

async fn backfill_hl(app: &App, m: &Market) -> anyhow_lite::Result<()> {
    let coin = m.cfg.product.unwrap_or_default();
    let now = now_ms();
    let iv = [(60, "1m"), (300, "5m"), (900, "15m"), (3600, "1h")];
    let mut sets = Vec::new();
    for (g, i) in iv {
        sets.push(hl_candles(app, coin, i, now - KEEP as i64 * g * 1000, now).await?);
    }
    let long = hl_candles(app, coin, "1h", now - KEEP as i64 * 21600 * 1000, now).await?;
    let price = sets[0].last().map_or(0.0, |c| c.c);
    if !(price > 0.0) {
        return Err(format!("Hyperliquid {coin}: no recent candles").into());
    }
    let mut s = m.lock();
    for ((g, _), rows) in iv.into_iter().zip(sets) {
        s.series.insert(g, tail(rows));
    }
    s.series.insert(21600, tail(roll_up(&long, 21600)));
    s.price = price;
    s.last_tick = now;
    Ok(())
}

async fn fetch_hl_price_at(app: &App, m: &Market, ts: i64) -> Option<f64> {
    let rows = hl_candles(app, m.cfg.product?, "1m", ts, ts + 60_000).await.ok()?;
    rows.iter().find(|r| r.t * 1000 == ts).map(|r| r.o)
}

async fn run_hl(live: Vec<Arc<Market>>) {
    let by: HashMap<&str, Arc<Market>> = live.iter().filter_map(|m| Some((m.cfg.product?, m.clone()))).collect();
    let coins: Vec<&str> = by.keys().copied().collect();
    let mut backoff = 1u64;
    loop {
        match tokio_tungstenite::connect_async(HL_WS).await {
            Ok((ws, _)) => {
                let (mut tx, mut rx) = ws.split();
                let mut ok = true;
                // allMids on a HIP-3 dex only pushes every ~15s; bbo streams on every top-of-book change.
                for coin in &coins {
                    let sub = json!({ "method": "subscribe", "subscription": { "type": "bbo", "coin": coin } });
                    ok &= tx.send(Message::text(sub.to_string())).await.is_ok();
                }
                if ok {
                    backoff = 1;
                    println!("[feed] Hyperliquid connected ({})", coins.join(", "));
                    // Hyperliquid drops idle sockets after 60s. A pong also proves the socket is alive, so a quiet
                    // book (weekend gold) re-stamps its last price instead of going stale.
                    let mut ping = tokio::time::interval(Duration::from_secs(15));
                    ping.tick().await;
                    loop {
                        tokio::select! {
                            _ = ping.tick() => {
                                if tx.send(Message::text(r#"{"method":"ping"}"#)).await.is_err() { break; }
                            }
                            msg = rx.next() => {
                                let Some(Ok(msg)) = msg else { break };
                                let Message::Text(txt) = msg else { continue };
                                let Ok(v) = serde_json::from_str::<Value>(&txt) else { continue };
                                match v["channel"].as_str() {
                                    Some("pong") => {
                                        let now = now_ms();
                                        for m in by.values() {
                                            let p = m.price();
                                            if p > 0.0 { m.tick(p, now); }
                                        }
                                    }
                                    Some("bbo") => {
                                        let d = &v["data"];
                                        let px = |i: usize| d["bbo"][i]["px"].as_str().and_then(|s| s.parse::<f64>().ok());
                                        let (Some(bid), Some(ask)) = (px(0), px(1)) else { continue };
                                        let Some(m) = d["coin"].as_str().and_then(|c| by.get(c)) else { continue };
                                        m.tick((bid + ask) / 2.0, d["time"].as_i64().unwrap_or_else(now_ms));
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
            Err(e) => eprintln!("[feed] Hyperliquid: {e}"),
        }
        eprintln!("[feed] Hyperliquid disconnected, retrying in {backoff}s");
        tokio::time::sleep(Duration::from_secs(backoff)).await;
        backoff = (backoff * 2).min(30);
    }
}

/// Candles of `gran` seconds starting in [start, end) (Unix seconds) from the market's venue, oldest first. At most
/// 300 per call for Coinbase; Hyperliquid only keeps the latest 5000 of each size.
pub async fn venue_candles(app: &App, m: &Market, gran: i64, start: i64, end: i64) -> anyhow_lite::Result<Vec<Candle>> {
    let rows = match m.source() {
        PriceSource::Coinbase => {
            let q = format!("granularity={gran}&start={}&end={}", iso(start * 1000), iso((end - gran) * 1000));
            coinbase_candles(app, m.cfg.product.unwrap_or_default(), &q).await?
        }
        PriceSource::Hyperliquid => {
            let coin = m.cfg.product.unwrap_or_default();
            let (iv, roll) = match gran {
                60 => ("1m", false),
                300 => ("5m", false),
                900 => ("15m", false),
                3600 => ("1h", false),
                _ => ("1h", true),
            };
            let rows = hl_candles(app, coin, iv, start * 1000, end * 1000 - 1).await?;
            if roll { roll_up(&rows, gran) } else { rows }
        }
        PriceSource::Sim => Vec::new(),
    };
    Ok(rows.into_iter().filter(|c| c.t >= start && c.t < end && c.c > 0.0).collect())
}

/// Look up a settlement price after downtime, for markets that have a history API.
pub async fn fetch_price_at(app: &App, m: &Market, ts: i64) -> Option<f64> {
    match m.source() {
        PriceSource::Coinbase => fetch_coinbase_price_at(app, m, ts).await,
        PriceSource::Hyperliquid => fetch_hl_price_at(app, m, ts).await,
        PriceSource::Sim => None,
    }
}

pub async fn start_feeds(app: &Shared) {
    let mut tasks = Vec::new();
    for m in &app.markets {
        let (app, m) = (app.clone(), m.clone());
        tasks.push(tokio::spawn(async move {
            if m.cfg.source == PriceSource::Sim || app.cfg.sim_only {
                return (m, false);
            }
            let r = match m.cfg.source {
                PriceSource::Coinbase => backfill_coinbase(&app, &m).await,
                _ => backfill_hl(&app, &m).await,
            };
            if let Err(e) = &r {
                eprintln!("[feed] {}: {:?} backfill failed, simulating instead. {e}", m.cfg.sym, m.cfg.source);
            }
            (m, r.is_ok())
        }));
    }
    let (mut coinbase, mut hl) = (Vec::new(), Vec::new());
    for t in tasks {
        let Ok((m, live)) = t.await else { continue };
        if live {
            if m.cfg.source == PriceSource::Coinbase {
                coinbase.push(m)
            } else {
                hl.push(m)
            }
            continue;
        }
        let saved: Option<f64> = sqlx::query_scalar("SELECT price FROM sim_state WHERE sym = $1")
            .bind(m.cfg.sym)
            .fetch_optional(&app.db.pool)
            .await
            .ok()
            .flatten();
        start_sim(m.clone(), saved.unwrap_or(m.cfg.seed));
    }
    if !coinbase.is_empty() {
        tokio::spawn(run_coinbase(coinbase));
    }
    if !hl.is_empty() {
        tokio::spawn(run_hl(hl));
    }
    let app = app.clone();
    tokio::spawn(async move {
        let mut iv = tokio::time::interval(Duration::from_secs(10));
        loop {
            iv.tick().await;
            save_sim_state(&app).await;
        }
    });
}

/// A minimal boxed-error result, so the feed code can use `?` across reqwest, serde and string errors.
pub mod anyhow_lite {
    pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
}
