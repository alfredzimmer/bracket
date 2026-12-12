//! Measures what hedging ranges would really cost. Every SAMPLE_MS, for each fresh chain on both venues, price a fixed
//! set of range shapes at marks and as a taker (buy the condor, sell the condor) and store it.

use std::collections::BTreeMap;
use std::time::Duration;

use pricing::options::{Leg, nearest_strike, range_shape};
use rusqlite::{Connection, params};
use serde::Serialize;

use super::chains::{curve_of, is_fresh};
use super::exec::legs_cost;
use crate::app::{App, Shared, now_ms};

const YEAR_MS: f64 = 365.0 * 24.0 * 3_600_000.0;

/// Range shapes in units of the expected move σ (forward × ATM IV × √T): label, center offset, half-width.
const SHAPES: [(&str, f64, f64); 6] = [
    ("ATM ±0.25σ", 0.0, 0.25),
    ("ATM ±0.5σ", 0.0, 0.5),
    ("ATM ±1σ", 0.0, 1.0),
    ("ATM ±1.5σ", 0.0, 1.5),
    ("+1σ ±0.5σ", 1.0, 0.5),
    ("−1σ ±0.5σ", -1.0, 0.5),
];

pub fn sample_once(app: &App, now: i64) -> rusqlite::Result<usize> {
    let mut n = 0;
    let c = app.db.lock();
    for ch in app.chains.all() {
        if !is_fresh(app, &ch, now) || ch.expiry <= now {
            continue;
        }
        let Some(curve) = curve_of(&ch) else { continue };
        if !(curve.atm_iv > 0.0) {
            continue;
        }
        let sd = curve.fwd * curve.atm_iv * ((ch.expiry - now) as f64 / YEAR_MS).sqrt();
        let mut seen = std::collections::HashSet::new();
        for (label, center, half) in SHAPES {
            let mid = curve.fwd + center * sd;
            let lo = nearest_strike(&curve.strikes, mid - half * sd);
            let mut hi = nearest_strike(&curve.strikes, mid + half * sd);
            if hi <= lo {
                let i = curve.strikes.iter().position(|&k| k == lo).unwrap_or(0);
                hi = curve.strikes.get(i + 1).copied().unwrap_or(lo);
            }
            let Some(shape) = range_shape(&curve.strikes, lo, hi) else { continue };
            if !seen.insert((lo.to_bits(), hi.to_bits())) {
                continue;
            }
            let buy = legs_cost(&ch, &shape.legs);
            let flipped: Vec<Leg> = shape.legs.iter().map(|l| Leg { k: l.k, q: -l.q }).collect();
            let sell = legs_cost(&ch, &flipped);
            // A condor per $1 of payout is worth between 0 and 1; anything else means a bad quote somewhere.
            if !buy.mark.is_finite() || buy.mark <= 0.0 || buy.mark > 1.0 {
                continue;
            }
            c.prepare_cached(
                "INSERT INTO hedge_cost_samples (t, venue, sym, expiry, quote_kind, shape, lo, hi, mark, buy, sell, fee)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )?
            .execute(params![
                now,
                ch.venue.as_str(),
                ch.sym,
                ch.expiry,
                ch.quote_kind.as_str(),
                label,
                lo,
                hi,
                buy.mark,
                buy.exec,
                sell.exec.map(|s| -s),
                buy.fee
            ])?;
            n += 1;
        }
    }
    Ok(n)
}

pub fn start_research(app: &Shared) {
    let a = app.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(20)).await;
        let mut iv = tokio::time::interval(Duration::from_millis(a.cfg.sample_ms.max(1000) as u64));
        loop {
            iv.tick().await;
            if let Err(e) = sample_once(&a, now_ms()) {
                eprintln!("[research] {e}");
            }
        }
    });
    let a = app.clone();
    tokio::spawn(async move {
        let mut iv = tokio::time::interval(Duration::from_secs(3600));
        loop {
            iv.tick().await;
            let cutoff = now_ms() - (a.cfg.sample_keep_days * 86_400_000.0) as i64;
            let _ = a.db.lock().execute("DELETE FROM hedge_cost_samples WHERE t < ?", [cutoff]);
        }
    });
}

/* ---------- summary ---------- */

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpreadRow {
    pub venue: String,
    pub sym: String,
    pub tenor: String,
    pub shape: String,
    pub quote_kind: String,
    pub n: usize,
    /// Share of samples where every leg had the quote it needed.
    pub executable: f64,
    /// Median value at marks, per $1 of payout.
    pub mark: f64,
    /// Median extra cost of buying the condor as a taker, relative to its mark value.
    pub buy_markup: Option<f64>,
    /// Median shortfall when selling the condor as a taker, relative to its mark value.
    pub sell_markup: Option<f64>,
    /// Median per-contract fees relative to the mark value.
    pub fee: f64,
}

const TENORS: [(&str, f64); 5] = [("< 1d", 1.0), ("1–3d", 3.0), ("3–7d", 7.0), ("7–14d", 14.0), ("14–30d", 31.0)];

fn tenor_of(days: f64) -> &'static str {
    TENORS.iter().find(|(_, d)| days < *d).map_or("> 30d", |t| t.0)
}

fn tenor_rank(t: &str) -> i64 {
    TENORS.iter().position(|x| x.0 == t).map_or(-1, |i| i as i64)
}

fn median(mut xs: Vec<f64>) -> Option<f64> {
    if xs.is_empty() {
        return None;
    }
    xs.sort_by(f64::total_cmp);
    let m = xs.len() / 2;
    Some(if xs.len() % 2 == 1 { xs[m] } else { (xs[m - 1] + xs[m]) / 2.0 })
}

struct Sample {
    t: i64,
    venue: String,
    sym: String,
    expiry: i64,
    quote_kind: String,
    shape: String,
    mark: f64,
    buy: Option<f64>,
    sell: Option<f64>,
    fee: f64,
}

pub fn spread_summary(c: &Connection, since: i64) -> rusqlite::Result<Vec<SpreadRow>> {
    let rows: Vec<Sample> = c
        .prepare_cached("SELECT t, venue, sym, expiry, quote_kind, shape, mark, buy, sell, fee FROM hedge_cost_samples WHERE t >= ?")?
        .query_map([since], |r| {
            Ok(Sample {
                t: r.get(0)?,
                venue: r.get(1)?,
                sym: r.get(2)?,
                expiry: r.get(3)?,
                quote_kind: r.get(4)?,
                shape: r.get(5)?,
                mark: r.get(6)?,
                buy: r.get(7)?,
                sell: r.get(8)?,
                fee: r.get(9)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    let mut groups: BTreeMap<(String, String, &'static str, String, String), Vec<Sample>> = BTreeMap::new();
    for r in rows {
        let key = (
            r.venue.clone(),
            r.sym.clone(),
            tenor_of((r.expiry - r.t) as f64 / 86_400_000.0),
            r.shape.clone(),
            r.quote_kind.clone(),
        );
        groups.entry(key).or_default().push(r);
    }
    let shape_rank = |s: &str| SHAPES.iter().position(|x| x.0 == s).map_or(-1, |i| i as i64);
    let mut out: Vec<SpreadRow> = groups
        .into_iter()
        .map(|((venue, sym, tenor, shape, quote_kind), rows)| {
            let buys = rows.iter().filter_map(|r| r.buy.map(|b| (b - r.mark) / r.mark)).collect();
            let sells = rows.iter().filter_map(|r| r.sell.map(|s| (r.mark - s) / r.mark)).collect();
            SpreadRow {
                venue,
                sym,
                tenor: tenor.to_string(),
                shape,
                quote_kind,
                n: rows.len(),
                executable: rows.iter().filter(|r| r.buy.is_some() && r.sell.is_some()).count() as f64
                    / rows.len() as f64,
                mark: median(rows.iter().map(|r| r.mark).collect()).unwrap_or(0.0),
                buy_markup: median(buys),
                sell_markup: median(sells),
                fee: median(rows.iter().map(|r| r.fee / r.mark).collect()).unwrap_or(0.0),
            }
        })
        .collect();
    out.sort_by(|a, b| {
        a.venue
            .cmp(&b.venue)
            .then(a.sym.cmp(&b.sym))
            .then(tenor_rank(&a.tenor).cmp(&tenor_rank(&b.tenor)))
            .then(shape_rank(&a.shape).cmp(&shape_rank(&b.shape)))
    });
    Ok(out)
}
