//! Keeps the latest option chain for every (venue, underlying, expiry) in memory, and turns chains into the reduced
//! OptCurve the pricing crate uses. Derive backs the tradable series; Hypercall is polled for research.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use pricing::markets::ASSETS;
use pricing::types::{OptCurve, Venue};

use super::exec::fee_per_contract;
use super::venues::{Chain, DeriveExpiry, derive_chain, derive_expiries, hypercall_chains};
use crate::app::{App, Shared, WarnOnce, now_ms};

type Key = (Venue, String, i64);

#[derive(Default)]
pub struct Chains {
    map: RwLock<HashMap<Key, Arc<Chain>>>,
    lists: Mutex<HashMap<String, (i64, Vec<DeriveExpiry>)>>,
    warn: WarnOnce,
}

/// Underlyings Hypercall is polled for (research only).
const HYPERCALL_SYMS: [&str; 2] = ["BTC", "ETH"];

impl Chains {
    pub fn insert(&self, ch: Chain) {
        let key = (ch.venue, ch.sym.clone(), ch.expiry);
        self.map.write().unwrap_or_else(|e| e.into_inner()).insert(key, Arc::new(ch));
    }

    /// Latest chain for a series, even after expiry (used for the book until it settles).
    pub fn get(&self, venue: Venue, sym: &str, expiry: i64) -> Option<Arc<Chain>> {
        self.map.read().unwrap_or_else(|e| e.into_inner()).get(&(venue, sym.to_string(), expiry)).cloned()
    }

    pub fn all(&self) -> Vec<Arc<Chain>> {
        self.map.read().unwrap_or_else(|e| e.into_inner()).values().cloned().collect()
    }

    /// Drops chains a day past expiry; by then their series have settled or been refunded.
    fn prune(&self) {
        let cutoff = now_ms() - 86_400_000;
        self.map.write().unwrap_or_else(|e| e.into_inner()).retain(|_, ch| ch.expiry >= cutoff);
    }
}

pub fn is_fresh(app: &App, ch: &Chain, now: i64) -> bool {
    now - ch.updated_at < app.cfg.opt_stale_ms
}

/* ---------- chain → curve ---------- */

struct CurveRow {
    k: f64,
    call: f64,
    bid: f64,
    ask: f64,
    fee: f64,
}

/// Call price at each strike, taken from the out-of-the-money option (calls at or above the forward, puts below,
/// converted with put–call parity C = P + F − K). OTM marks are the liquid, well-fitted side of a venue's surface.
/// Alongside the mark, the curve carries what the house would really pay: the same option's bid and ask (also as call
/// equivalents, 0 when missing) and the venue's fee per contract. That is the instrument the hedger trades.
pub fn curve_of(ch: &Chain) -> Option<Arc<OptCurve>> {
    ch.curve.get_or_init(|| build_curve(ch).map(Arc::new)).clone()
}

fn build_curve(ch: &Chain) -> Option<OptCurve> {
    if !(ch.fwd > 0.0) {
        return None;
    }
    let mut rows = Vec::new();
    let (mut atm_iv, mut atm_gap) = (0.0, f64::INFINITY);
    for r in &ch.rows {
        let otm_is_call = r.k >= ch.fwd;
        let (otm, other) = if otm_is_call { (r.c, r.p) } else { (r.p, r.c) };
        let priced = |q: Option<super::venues::Quote>| q.filter(|q| q.mark > 0.0);
        // Prefer the OTM option, then the ITM one if only it has a mark, then the unpriced OTM quote.
        let (src, is_call) = match (priced(otm), priced(other)) {
            (Some(q), _) => (q, otm_is_call),
            (None, Some(q)) => (q, !otm_is_call),
            (None, None) => match otm {
                Some(q) => (q, otm_is_call),
                None => continue,
            },
        };
        let adj = if is_call { 0.0 } else { ch.fwd - r.k };
        rows.push(CurveRow {
            k: r.k,
            call: (src.mark + adj).max(0.0),
            bid: if src.bid > 0.0 { (src.bid + adj).max(0.0) } else { 0.0 },
            ask: if src.ask > 0.0 { src.ask + adj } else { 0.0 },
            fee: fee_per_contract(ch, src.mark),
        });
        if (r.k - ch.fwd).abs() < atm_gap && src.iv > 0.0 {
            atm_gap = (r.k - ch.fwd).abs();
            atm_iv = src.iv;
        }
    }
    let clean = arb_free(rows);
    if clean.len() < 5 {
        return None;
    }
    Some(OptCurve {
        venue: ch.venue,
        sym: ch.sym.clone(),
        expiry: ch.expiry,
        fwd: ch.fwd,
        atm_iv,
        updated_at: ch.updated_at,
        strikes: clean.iter().map(|r| r.k).collect(),
        call: clean.iter().map(|r| r.call).collect(),
        bid: clean.iter().map(|r| r.bid).collect(),
        ask: clean.iter().map(|r| r.ask).collect(),
        fee: clean.iter().map(|r| r.fee).collect(),
    })
}

/// Drops strikes whose call price breaks the basic no-arbitrage bounds against the last kept strike: calls can't get
/// dearer as the strike rises, or cheaper by more than the strike rises (slope in [−1, 0]). A bad mark would otherwise
/// price ranges that use it at more than their payout.
fn arb_free(rows: Vec<CurveRow>) -> Vec<CurveRow> {
    let mut kept: Vec<CurveRow> = Vec::with_capacity(rows.len());
    for r in rows {
        if let Some(last) = kept.last()
            && (r.call > last.call + 1e-9 || r.call < last.call - (r.k - last.k) - 1e-9)
        {
            continue;
        }
        kept.push(r);
    }
    kept
}

/* ---------- which series are offered ---------- */

#[derive(Clone)]
pub struct LiveSeries {
    pub sym: String,
    pub venue: Venue,
    pub expiry: i64,
    pub chain: Arc<Chain>,
    pub curve: Arc<OptCurve>,
    pub open: bool,
}

/// Options-backed series for every asset with an `opt` venue: unexpired chains that have a usable curve.
pub fn live_series(app: &App, now: i64) -> Vec<LiveSeries> {
    let chains = app.chains.all();
    let mut out = Vec::new();
    for a in ASSETS {
        let Some(venue) = a.opt else { continue };
        for ch in &chains {
            if ch.venue != venue || ch.sym != a.sym || ch.expiry <= now {
                continue;
            }
            let Some(curve) = curve_of(ch) else { continue };
            out.push(LiveSeries {
                sym: a.sym.to_string(),
                venue,
                expiry: ch.expiry,
                chain: ch.clone(),
                curve,
                open: ch.expiry - now > app.cfg.opt_cutoff_ms && is_fresh(app, ch, now),
            });
        }
    }
    out.sort_by(|x, y| x.sym.cmp(&y.sym).then(x.expiry.cmp(&y.expiry)));
    out
}

pub fn series_for(app: &App, sym: &str, expiry: i64, now: i64) -> Option<LiveSeries> {
    live_series(app, now).into_iter().find(|s| s.sym == sym && s.expiry == expiry)
}

/* ---------- polling ---------- */

async fn poll_derive(app: &App) {
    let now = now_ms();
    let horizon = now + (app.cfg.opt_max_days * 86_400_000.0) as i64;
    for a in ASSETS {
        if a.opt != Some(Venue::Derive) {
            continue;
        }
        let key = format!("derive {}", a.sym);
        let cached = app.chains.lists.lock().unwrap_or_else(|e| e.into_inner()).get(a.sym).cloned();
        let list = match cached {
            Some((at, l)) if now - at <= app.cfg.derive_list_ms => l,
            _ => match derive_expiries(app, a.sym).await {
                Ok(l) => {
                    app.chains
                        .lists
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(a.sym.to_string(), (now, l.clone()));
                    l
                }
                Err(e) => {
                    app.chains.warn.warn(&key, e);
                    continue;
                }
            },
        };
        let mut failed = false;
        for e in list.iter().filter(|e| e.expiry > now && e.expiry <= horizon) {
            match derive_chain(app, a.sym, e).await {
                Ok(ch) => app.chains.insert(ch),
                Err(err) => {
                    app.chains.warn.warn(&key, err);
                    failed = true;
                    break;
                }
            }
        }
        if !failed {
            app.chains.warn.ok(&key);
        }
    }
}

async fn poll_hypercall(app: &App) {
    let now = now_ms();
    let horizon = now + (app.cfg.opt_max_days * 86_400_000.0) as i64;
    for sym in HYPERCALL_SYMS {
        let key = format!("hypercall {sym}");
        match hypercall_chains(app, sym).await {
            Ok(chs) => {
                for ch in chs.into_iter().filter(|c| c.expiry > now && c.expiry <= horizon) {
                    app.chains.insert(ch);
                }
                app.chains.warn.ok(&key);
            }
            Err(e) => app.chains.warn.warn(&key, e),
        }
    }
}

pub async fn start_option_feeds(app: &Shared) {
    // Wait for the first Derive pass so options-backed series exist as soon as the API is up.
    poll_derive(app).await;
    let a = app.clone();
    tokio::spawn(async move {
        let every = a.cfg.derive_poll_ms;
        let mut took = 0;
        loop {
            tokio::time::sleep(Duration::from_millis((every - took).max(1000) as u64)).await;
            let t = now_ms();
            poll_derive(&a).await;
            took = now_ms() - t;
        }
    });
    if !app.cfg.hypercall_off {
        let a = app.clone();
        tokio::spawn(async move {
            loop {
                poll_hypercall(&a).await;
                tokio::time::sleep(Duration::from_millis(a.cfg.hypercall_poll_ms.max(1000) as u64)).await;
            }
        });
    }
    let a = app.clone();
    tokio::spawn(async move {
        let mut iv = tokio::time::interval(Duration::from_secs(3600));
        loop {
            iv.tick().await;
            a.chains.prune();
        }
    });
    println!("[options] {} options-backed series from Derive", live_series(app, now_ms()).len());
}
