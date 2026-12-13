//! Live prices and candles for every market. Each market streams from every source in its config at once (Coinbase,
//! Kraken, Hyperliquid, and Derive's index price) and takes its price from the first source that is still ticking,
//! so a dropped feed fails over within seconds and fails back once it recovers. Nothing is simulated: a market with
//! no live source shows as offline. History is backfilled at boot from the first source with a candle API, or from
//! the database if every venue refuses.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use pricing::markets::AssetConfig;
use pricing::types::{Candle, PriceSource};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

use crate::app::{App, Shared, now_ms};

/// Candle sizes kept in memory (seconds). Matches the chart granularity of each expiry series.
pub const GRANS: [i64; 5] = [60, 300, 900, 3600, 21600];
const KEEP: usize = 420;
/// A source counts as up if it ticked this recently. A higher-priority source that's up always wins.
const FRESH_MS: i64 = 15_000;
const COINBASE_REST: &str = "https://api.exchange.coinbase.com";
const COINBASE_WS: &str = "wss://ws-feed.exchange.coinbase.com";
const KRAKEN_REST: &str = "https://api.kraken.com/0/public";
const KRAKEN_WS: &str = "wss://ws.kraken.com/v2";
const HL_INFO: &str = "https://api.hyperliquid.xyz/info";
const HL_WS: &str = "wss://api.hyperliquid.xyz/ws";
/// How often Derive's perp tickers (which carry its index prices) are polled.
const DERIVE_POLL: Duration = Duration::from_secs(2);

pub struct MarketState {
    /// The source the price currently comes from.
    pub source: PriceSource,
    pub price: f64,
    pub last_tick: i64,
    pub series: HashMap<i64, Vec<Candle>>,
    /// Each source's last price, and when it arrived (local clock).
    seen: HashMap<PriceSource, (f64, i64)>,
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

    /// Puts backfilled candles behind whatever has streamed in since boot.
    fn install(&mut self, gran: i64, mut rows: Vec<Candle>) {
        let live = self.series.remove(&gran).unwrap_or_default();
        if let Some(first) = live.first() {
            rows.retain(|c| c.t < first.t);
        }
        rows.extend(live);
        self.series.insert(gran, tail(rows));
    }
}

impl Market {
    pub fn new(cfg: &'static AssetConfig) -> Self {
        let series = GRANS.iter().map(|&g| (g, Vec::new())).collect();
        let source = cfg.feeds.first().map_or(PriceSource::Coinbase, |f| f.source);
        Self { cfg, state: Mutex::new(MarketState { source, price: 0.0, last_tick: 0, series, seen: HashMap::new() }) }
    }

    pub fn lock(&self) -> std::sync::MutexGuard<'_, MarketState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Records a tick directly, whatever its source (tests).
    #[cfg(test)]
    pub fn tick(&self, price: f64, ts: i64) {
        self.lock().tick(price, ts);
    }

    /// A price from `src`. It moves the market only if `src` is the best source that's up right now.
    pub fn offer(&self, src: PriceSource, price: f64, ts: i64) {
        if !(price > 0.0) {
            return;
        }
        let now = now_ms();
        let mut s = self.lock();
        s.seen.insert(src, (price, now));
        let best =
            self.cfg.feeds.iter().map(|f| f.source).find(|f| s.seen.get(f).is_some_and(|&(_, t)| now - t < FRESH_MS));
        if best != Some(src) {
            return;
        }
        if s.source != src {
            println!("[feed] {}: price now from {src:?} (was {:?})", self.cfg.sym, s.source);
            s.source = src;
        }
        s.tick(price, ts);
    }

    /// The last price `src` sent, if any.
    fn seen(&self, src: PriceSource) -> Option<f64> {
        self.lock().seen.get(&src).map(|&(p, _)| p)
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

fn tail(mut v: Vec<Candle>) -> Vec<Candle> {
    if v.len() > KEEP {
        v.drain(..v.len() - KEEP);
    }
    v
}

/// Roll candles up into `gran`-second buckets (for venues without that size).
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

fn num(v: &Value) -> f64 {
    v.as_str().and_then(|s| s.parse::<f64>().ok()).or_else(|| v.as_f64()).unwrap_or(0.0)
}

fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default()
}

/// Runs a streaming session forever, reconnecting with backoff (reset once a session has lasted a minute).
async fn keep_alive<F, Fut>(name: &'static str, mut session: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = anyhow_lite::Result<()>>,
{
    let mut backoff = 1u64;
    loop {
        let started = now_ms();
        if let Err(e) = session().await {
            eprintln!("[feed] {name}: {e}");
        }
        if now_ms() - started > 60_000 {
            backoff = 1;
        }
        eprintln!("[feed] {name} disconnected, retrying in {backoff}s");
        tokio::time::sleep(Duration::from_secs(backoff)).await;
        backoff = (backoff * 2).min(30);
    }
}

/// Markets streaming from `src`, keyed by their name there.
fn by_product(markets: &[Arc<Market>], src: PriceSource) -> HashMap<&'static str, Arc<Market>> {
    markets.iter().filter_map(|m| Some((m.cfg.product(src)?, m.clone()))).collect()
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

async fn coinbase_session(by: &HashMap<&'static str, Arc<Market>>) -> anyhow_lite::Result<()> {
    let (mut ws, _) = tokio_tungstenite::connect_async(COINBASE_WS).await?;
    let products: Vec<&str> = by.keys().copied().collect();
    let sub = json!({ "type": "subscribe", "product_ids": products, "channels": ["ticker"] });
    ws.send(Message::text(sub.to_string())).await?;
    println!("[feed] Coinbase connected ({})", products.join(", "));
    while let Some(msg) = ws.next().await {
        let Message::Text(txt) = msg? else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&txt) else { continue };
        if v["type"] != "ticker" {
            continue;
        }
        let Some(m) = v["product_id"].as_str().and_then(|p| by.get(p)) else { continue };
        let ts = v["time"]
            .as_str()
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
            .map_or_else(now_ms, |d| d.timestamp_millis());
        m.offer(PriceSource::Coinbase, num(&v["price"]), ts);
    }
    Ok(())
}

/* ---------- Kraken ---------- */

/// Kraken OHLC rows ([time, open, high, low, close, vwap, volume, count]), oldest first. Kraken keeps only the
/// latest 720 of each size.
async fn kraken_candles(app: &App, pair: &str, minutes: i64, since: Option<i64>) -> anyhow_lite::Result<Vec<Candle>> {
    let mut url = format!("{KRAKEN_REST}/OHLC?pair={pair}&interval={minutes}");
    if let Some(s) = since {
        url += &format!("&since={s}");
    }
    let res = app.http.get(&url).timeout(Duration::from_secs(8)).send().await?;
    if !res.status().is_success() {
        return Err(format!("Kraken OHLC {pair}: HTTP {}", res.status()).into());
    }
    let v: Value = res.json().await?;
    if let Some(e) = v["error"].as_array().and_then(|e| e.first()) {
        return Err(format!("Kraken OHLC {pair}: {e}").into());
    }
    let rows = v["result"]
        .as_object()
        .and_then(|r| r.iter().find(|(k, _)| *k != "last"))
        .and_then(|(_, rows)| rows.as_array())
        .ok_or_else(|| format!("Kraken OHLC {pair}: unexpected response"))?;
    Ok(rows
        .iter()
        .map(|r| Candle { t: r[0].as_i64().unwrap_or(0), o: num(&r[1]), h: num(&r[2]), l: num(&r[3]), c: num(&r[4]) })
        .collect())
}

/// Kraken's interval (minutes) for a candle size, and whether it has to be rolled up from that.
fn kraken_interval(gran: i64) -> (i64, bool) {
    match gran {
        60 | 300 | 900 | 3600 => (gran / 60, false),
        _ => (60, true),
    }
}

async fn kraken_session(by: &HashMap<&'static str, Arc<Market>>) -> anyhow_lite::Result<()> {
    let (mut ws, _) = tokio_tungstenite::connect_async(KRAKEN_WS).await?;
    let pairs: Vec<&str> = by.keys().copied().collect();
    let sub = json!({ "method": "subscribe", "params": { "channel": "ticker", "symbol": pairs } });
    ws.send(Message::text(sub.to_string())).await?;
    println!("[feed] Kraken connected ({})", pairs.join(", "));
    while let Some(msg) = ws.next().await {
        let Message::Text(txt) = msg? else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&txt) else { continue };
        if v["channel"] != "ticker" {
            continue;
        }
        for d in v["data"].as_array().into_iter().flatten() {
            let Some(m) = d["symbol"].as_str().and_then(|p| by.get(p)) else { continue };
            m.offer(PriceSource::Kraken, num(&d["last"]), now_ms());
        }
    }
    Ok(())
}

/* ---------- Hyperliquid (main perps, and trade.xyz's HIP-3 perps for stocks, indices and commodities) ---------- */

async fn hl_candles(app: &App, coin: &str, interval: &str, start: i64, end: i64) -> anyhow_lite::Result<Vec<Candle>> {
    let body = json!({ "type": "candleSnapshot", "req": { "coin": coin, "interval": interval, "startTime": start, "endTime": end } });
    let res = app.http.post(HL_INFO).json(&body).timeout(Duration::from_secs(8)).send().await?;
    if !res.status().is_success() {
        return Err(format!("Hyperliquid candles {coin} {interval}: HTTP {}", res.status()).into());
    }
    let data: Value = res.json().await?;
    let arr = data.as_array().ok_or_else(|| format!("Hyperliquid candles {coin} {interval}: unexpected response"))?;
    Ok(arr
        .iter()
        .map(|r| Candle {
            t: r["t"].as_i64().unwrap_or(0) / 1000,
            o: num(&r["o"]),
            h: num(&r["h"]),
            l: num(&r["l"]),
            c: num(&r["c"]),
        })
        .collect())
}

/// Hyperliquid's interval for a candle size, and whether it has to be rolled up from that (it has no 6h).
fn hl_interval(gran: i64) -> (&'static str, bool) {
    match gran {
        60 => ("1m", false),
        300 => ("5m", false),
        900 => ("15m", false),
        3600 => ("1h", false),
        _ => ("1h", true),
    }
}

/// Current mids for every coin on the dexes `coins` trade on (the main dex, and HIP-3 dexes like `xyz`).
async fn hl_mids(app: &App, coins: &[&str]) -> HashMap<String, f64> {
    let mut dexes: Vec<&str> = coins.iter().map(|c| c.split_once(':').map_or("", |(d, _)| d)).collect();
    dexes.sort_unstable();
    dexes.dedup();
    let mut out = HashMap::new();
    for dex in dexes {
        let body = json!({ "type": "allMids", "dex": dex });
        let Ok(res) = app.http.post(HL_INFO).json(&body).timeout(Duration::from_secs(8)).send().await else { continue };
        let Ok(v) = res.json::<Value>().await else { continue };
        for (coin, px) in v.as_object().into_iter().flatten() {
            out.insert(coin.clone(), num(px));
        }
    }
    out
}

async fn hl_session(app: &App, by: &HashMap<&'static str, Arc<Market>>) -> anyhow_lite::Result<()> {
    let (ws, _) = tokio_tungstenite::connect_async(HL_WS).await?;
    let (mut tx, mut rx) = ws.split();
    let coins: Vec<&str> = by.keys().copied().collect();
    // allMids on a HIP-3 dex only pushes every ~15s; bbo streams on every top-of-book change.
    for coin in &coins {
        let sub = json!({ "method": "subscribe", "subscription": { "type": "bbo", "coin": coin } });
        tx.send(Message::text(sub.to_string())).await?;
    }
    println!("[feed] Hyperliquid connected ({})", coins.join(", "));
    // bbo only pushes on a change, so a quiet book (oil on a Sunday) would send nothing. Start from the current mids.
    let mids = hl_mids(app, &coins).await;
    for (coin, m) in by {
        if let Some(&p) = mids.get(*coin) {
            m.offer(PriceSource::Hyperliquid, p, now_ms());
        }
    }
    // Hyperliquid drops idle sockets after 60s. A pong also proves the socket is alive, so a quiet book (weekend
    // gold) re-stamps its last price instead of going stale and handing the market to a backup.
    let mut ping = tokio::time::interval(Duration::from_secs(10));
    ping.tick().await;
    loop {
        tokio::select! {
            _ = ping.tick() => tx.send(Message::text(r#"{"method":"ping"}"#)).await?,
            msg = rx.next() => {
                let Some(msg) = msg else { return Ok(()) };
                let Message::Text(txt) = msg? else { continue };
                let Ok(v) = serde_json::from_str::<Value>(&txt) else { continue };
                match v["channel"].as_str() {
                    Some("pong") => {
                        let now = now_ms();
                        for m in by.values() {
                            if let Some(p) = m.seen(PriceSource::Hyperliquid) {
                                m.offer(PriceSource::Hyperliquid, p, now);
                            }
                        }
                    }
                    Some("bbo") => {
                        let d = &v["data"];
                        let (bid, ask) = (num(&d["bbo"][0]["px"]), num(&d["bbo"][1]["px"]));
                        if !(bid > 0.0 && ask > 0.0) { continue; }
                        let Some(m) = d["coin"].as_str().and_then(|c| by.get(c)) else { continue };
                        m.offer(PriceSource::Hyperliquid, (bid + ask) / 2.0, d["time"].as_i64().unwrap_or_else(now_ms));
                    }
                    _ => {}
                }
            }
        }
    }
}

/* ---------- Derive (index prices, the ones its options settle on) ---------- */

async fn run_derive(app: Shared, by: HashMap<&'static str, Arc<Market>>) {
    println!("[feed] Derive index polling ({})", by.keys().copied().collect::<Vec<_>>().join(", "));
    // The streams get a head start, so the market doesn't open on the backup and then flip to its primary.
    tokio::time::sleep(Duration::from_secs(10)).await;
    let mut iv = tokio::time::interval(DERIVE_POLL);
    let mut failing = false;
    loop {
        iv.tick().await;
        match crate::options::venues::derive(&app, "public/get_tickers", json!({ "instrument_type": "perp" })).await {
            Ok(r) => {
                failing = false;
                for (cur, m) in &by {
                    let t = &r["tickers"][format!("{cur}-PERP")];
                    m.offer(PriceSource::Derive, num(&t["I"]), t["t"].as_i64().unwrap_or_else(now_ms));
                }
            }
            // Logged once per outage, not every poll.
            Err(e) if !failing => {
                failing = true;
                eprintln!("[feed] Derive index: {e}");
            }
            Err(_) => {}
        }
    }
}

/* ---------- history ---------- */

/// Candles of `gran` seconds starting in [start, end) (Unix seconds) from `src`, oldest first. Coinbase returns at
/// most 300 per call, Hyperliquid keeps the latest 5000 of each size and Kraken the latest 720. Derive has no candle
/// API.
async fn source_candles(
    app: &App,
    src: PriceSource,
    product: &str,
    gran: i64,
    start: i64,
    end: i64,
) -> anyhow_lite::Result<Vec<Candle>> {
    let rows = match src {
        PriceSource::Coinbase => {
            let q = format!("granularity={gran}&start={}&end={}", iso(start * 1000), iso((end - gran) * 1000));
            coinbase_candles(app, product, &q).await?
        }
        PriceSource::Kraken => {
            let (minutes, roll) = kraken_interval(gran);
            let rows = kraken_candles(app, product, minutes, Some(start - 1)).await?;
            if roll { roll_up(&rows, gran) } else { rows }
        }
        PriceSource::Hyperliquid => {
            let (iv, roll) = hl_interval(gran);
            let rows = hl_candles(app, product, iv, start * 1000, end * 1000 - 1).await?;
            if roll { roll_up(&rows, gran) } else { rows }
        }
        PriceSource::Derive => return Err("Derive has no candle history".into()),
    };
    Ok(rows.into_iter().filter(|c| c.t >= start && c.t < end && c.c > 0.0).collect())
}

/// Candles of `gran` seconds starting in [start, end) from the first of the market's sources that has them.
pub async fn venue_candles(app: &App, m: &Market, gran: i64, start: i64, end: i64) -> anyhow_lite::Result<Vec<Candle>> {
    let mut last_err: anyhow_lite::Error = format!("{}: no source with candle history", m.cfg.sym).into();
    for f in m.cfg.feeds.iter().filter(|f| f.source != PriceSource::Derive) {
        match source_candles(app, f.source, f.product, gran, start, end).await {
            Ok(rows) if !rows.is_empty() => return Ok(rows),
            Ok(_) => {}
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

/// Look up a settlement price after downtime: the open of the 1-minute candle starting at `ts`.
pub async fn fetch_price_at(app: &App, m: &Market, ts: i64) -> Option<f64> {
    let t = ts.div_euclid(1000);
    let rows = venue_candles(app, m, 60, t, t + 60).await.ok()?;
    rows.iter().find(|r| r.t == t).map(|r| r.o)
}

/// The last `KEEP` candles of every size from one source.
async fn backfill_from(app: &App, src: PriceSource, product: &str) -> anyhow_lite::Result<Vec<(i64, Vec<Candle>)>> {
    let now = now_ms() / 1000;
    let mut out = Vec::new();
    for g in GRANS {
        let rows = match src {
            PriceSource::Coinbase => coinbase_candles(app, product, &format!("granularity={g}")).await?,
            PriceSource::Kraken => {
                let (minutes, roll) = kraken_interval(g);
                let rows = kraken_candles(app, product, minutes, None).await?;
                if roll { roll_up(&rows, g) } else { rows }
            }
            _ => source_candles(app, src, product, g, now - KEEP as i64 * g, now + g).await?,
        };
        out.push((g, tail(rows)));
    }
    if !out[0].1.last().is_some_and(|c| c.c > 0.0) {
        return Err(format!("{src:?} {product}: no recent candles").into());
    }
    Ok(out)
}

async fn stored_history(app: &App, sym: &str) -> Vec<(i64, Vec<Candle>)> {
    let mut out = Vec::new();
    for g in GRANS {
        let now = now_ms() / 1000;
        if let Ok(rows) = crate::history::stored(&app.db.pool, sym, g, now + g, KEEP as i64).await {
            out.push((g, rows));
        }
    }
    out
}

/// Fills one market's chart history: from its first source with candles (two tries each), else from the database.
async fn backfill(app: &App, m: &Market) {
    let mut sets = None;
    'feeds: for f in m.cfg.feeds.iter().filter(|f| f.source != PriceSource::Derive) {
        for attempt in 0..2 {
            match backfill_from(app, f.source, f.product).await {
                Ok(s) => {
                    sets = Some(s);
                    break 'feeds;
                }
                Err(e) => {
                    eprintln!("[feed] {} history from {:?} (try {}): {e}", m.cfg.sym, f.source, attempt + 1);
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
            }
        }
    }
    let sets = match sets {
        Some(s) => s,
        None => {
            eprintln!("[feed] {}: no venue history, using what the database has", m.cfg.sym);
            stored_history(app, m.cfg.sym).await
        }
    };
    let mut s = m.lock();
    if s.price == 0.0
        && let Some(c) = sets.first().and_then(|(_, rows)| rows.last())
    {
        // Shown until the first live tick; the market stays offline until then.
        s.price = c.c;
    }
    for (g, rows) in sets {
        s.install(g, rows);
    }
}

pub async fn start_feeds(app: &Shared) {
    if app.cfg.feeds_off {
        println!("[feed] FEEDS_OFF: not connecting to any price feed");
        return;
    }
    let markets = &app.markets;
    let coinbase = by_product(markets, PriceSource::Coinbase);
    if !coinbase.is_empty() {
        tokio::spawn(keep_alive("Coinbase", move || {
            let by = coinbase.clone();
            async move { coinbase_session(&by).await }
        }));
    }
    let kraken = by_product(markets, PriceSource::Kraken);
    if !kraken.is_empty() {
        tokio::spawn(keep_alive("Kraken", move || {
            let by = kraken.clone();
            async move { kraken_session(&by).await }
        }));
    }
    let hl = by_product(markets, PriceSource::Hyperliquid);
    if !hl.is_empty() {
        let app = app.clone();
        tokio::spawn(keep_alive("Hyperliquid", move || {
            let (app, by) = (app.clone(), hl.clone());
            async move { hl_session(&app, &by).await }
        }));
    }
    let derive = by_product(markets, PriceSource::Derive);
    if !derive.is_empty() {
        tokio::spawn(run_derive(app.clone(), derive));
    }
    // One market at a time: firing every market's candle requests at once trips Hyperliquid's rate limit.
    let app = app.clone();
    tokio::spawn(async move {
        for m in &app.markets {
            backfill(&app, m).await;
        }
        println!("[feed] price history loaded");
    });
}

/// A minimal boxed-error result, so the feed code can use `?` across reqwest, serde and string errors.
pub mod anyhow_lite {
    pub type Error = Box<dyn std::error::Error + Send + Sync>;
    pub type Result<T> = std::result::Result<T, Error>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use pricing::markets::asset_by_sym;

    #[test]
    fn best_live_source_wins_and_fails_over() {
        let m = Market::new(asset_by_sym("BTC").unwrap());
        let now = now_ms();
        // Only a backup is up: it sets the price.
        m.offer(PriceSource::Kraken, 100.0, now);
        assert_eq!((m.source(), m.price()), (PriceSource::Kraken, 100.0));
        // The primary comes up and takes over; the backup's ticks are then ignored.
        m.offer(PriceSource::Coinbase, 101.0, now);
        m.offer(PriceSource::Kraken, 99.0, now);
        assert_eq!((m.source(), m.price()), (PriceSource::Coinbase, 101.0));
        // The primary goes quiet past FRESH_MS: the next backup tick takes over.
        m.lock().seen.insert(PriceSource::Coinbase, (101.0, now - FRESH_MS - 1));
        m.offer(PriceSource::Kraken, 98.0, now);
        assert_eq!((m.source(), m.price()), (PriceSource::Kraken, 98.0));
        // A source the market doesn't list never moves it.
        let gold = Market::new(asset_by_sym("XAU").unwrap());
        gold.offer(PriceSource::Coinbase, 1.0, now);
        assert_eq!(gold.price(), 0.0);
    }

    #[test]
    fn backfill_goes_behind_live_candles() {
        let m = Market::new(asset_by_sym("BTC").unwrap());
        m.tick(105.0, 600_500);
        let old = (0..10).map(|i| Candle { t: i * 60, o: 1.0, h: 1.0, l: 1.0, c: 1.0 }).collect();
        m.lock().install(60, old);
        let c = m.candles(60);
        assert_eq!(c.len(), 11);
        assert_eq!(c.last().unwrap().c, 105.0);
    }
}
