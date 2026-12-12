//! Shadow hedger. It decides what it would trade and records simulated taker fills against the live venue quotes,
//! but never sends an order. Policy: when a series' worst-case loss passes the limit, move the positions toward the
//! book's target (net calls per strike, using OTM options plus the perp for put legs) by whichever fraction minimizes
//! worst-case loss + what the trade gives up (spread crossed + fees). A hedge has to cut the worst case by more than it
//! costs. Covering narrow ranges takes a condor much wider than the bet, so often the best fraction is zero and the
//! house carries the risk.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Mutex;
use std::time::Duration;

use pricing::types::Venue;
use sqlx::PgConnection;

use super::book::{
    BookDetail, ShadowRow, StrikeKey, book_for, kf, series_fees, series_positions, target_calls, unit_payoff,
};
use super::chains::{LiveSeries, live_series};
use super::exec::{InstType, PERP_FEE, base_fee, fee_per_contract, instrument_name, otm_type, perp_name, quote_at};
use crate::app::{App, Shared, now_ms};
use crate::db::{BetRow, DbResult, bets_sql, usd};

const MIN_GAP_MS: i64 = 60_000;

fn round_to(x: f64, step: f64) -> f64 {
    if step > 0.0 { (x / step).round() * step } else { x }
}

fn when(expiry: i64) -> String {
    chrono::DateTime::from_timestamp_millis(expiry).map(|d| d.format("%Y-%m-%dT%H:%M").to_string()).unwrap_or_default()
}

#[derive(Clone, Debug)]
pub struct Trade {
    pub instrument: String,
    pub kind: InstType,
    pub k: f64,
    pub qty: f64,
    pub price: f64,
    pub mark: f64,
    pub fee: f64,
}

/// Trades that move the series' positions to target. Legs below the venue minimum or without a quote are skipped.
fn plan(s: &LiveSeries, positions: &[ShadowRow], target: &BTreeMap<StrikeKey, f64>) -> (Vec<Trade>, Vec<String>) {
    let ch = &s.chain;
    let mut held: BTreeMap<StrikeKey, (f64, f64)> = BTreeMap::new();
    let mut perp = 0.0;
    for p in positions {
        match p.kind {
            InstType::Perp => perp += p.qty,
            InstType::C => held.entry(p.strike.to_bits()).or_default().0 += p.qty,
            InstType::P => held.entry(p.strike.to_bits()).or_default().1 += p.qty,
        }
    }
    let (mut trades, mut skipped) = (Vec::new(), Vec::new());
    let mut puts_after = held.values().fold(0.0, |a, h| a + h.1);
    let keys: BTreeSet<StrikeKey> = target.keys().chain(held.keys()).copied().collect();
    for key in keys {
        let k = kf(key);
        let (hc, hp) = held.get(&key).copied().unwrap_or_default();
        // Keep trading whichever instrument we already hold at this strike, so a moving forward doesn't cause churn.
        let t = if hc != 0.0 {
            InstType::C
        } else if hp != 0.0 {
            InstType::P
        } else {
            otm_type(ch, k)
        };
        let want = target.get(&key).copied().unwrap_or(0.0);
        let qty = round_to(want - hc - hp, ch.amount_step);
        if qty.abs() < ch.min_amount {
            if (want - hc - hp).abs() > 1e-9 {
                skipped.push(format!("{k}: {:.4} below min {}", want - hc - hp, ch.min_amount));
            }
            continue;
        }
        // The side we need: the ask to buy, the bid to sell. With nothing held here yet, an unquoted call can be
        // swapped for the put at the same strike (or the reverse): with the perp below they pay the same, so a
        // missing quote doesn't leave a leg of the hedge uncovered.
        let side_px = |t: InstType| {
            quote_at(ch, k, t).and_then(|q| {
                let p = if qty > 0.0 { q.ask } else { q.bid };
                (p > 0.0).then_some((q, p))
            })
        };
        let other = if t == InstType::C { InstType::P } else { InstType::C };
        let (t, qt, price) = match side_px(t) {
            Some((q, p)) => (t, q, p),
            None => match side_px(other).filter(|_| hc == 0.0 && hp == 0.0) {
                Some((q, p)) => (other, q, p),
                None => {
                    skipped.push(format!("{k}{}: no {}", t.as_str(), if qty > 0.0 { "ask" } else { "bid" }));
                    continue;
                }
            },
        };
        trades.push(Trade {
            instrument: instrument_name(&s.sym, s.expiry, k, t),
            kind: t,
            k,
            qty,
            price,
            mark: qt.mark,
            fee: qty.abs() * fee_per_contract(ch, qt.mark) + base_fee(s.venue),
        });
        if t == InstType::P {
            puts_after += qty;
        }
    }
    // A put plus one unit of the underlying pays like a call, so the perp position always equals total puts held.
    let perp_qty = round_to(puts_after - perp, ch.amount_step);
    if perp_qty.abs() >= ch.min_amount {
        trades.push(Trade {
            instrument: perp_name(&s.sym),
            kind: InstType::Perp,
            k: 0.0,
            qty: perp_qty,
            price: ch.fwd,
            mark: ch.fwd,
            fee: perp_qty.abs() * ch.fwd * PERP_FEE,
        });
    }
    (trades, skipped)
}

/// Fractions of the way to target the hedger considers.
const STEPS: [f64; 4] = [0.25, 0.5, 0.75, 1.0];

/// The full hedge of a series on the venue at live quotes: the trades that take its positions all the way to the
/// book's target, what they'd cost, and the house result at each settlement price afterwards. Nothing is traded;
/// the Desk shows it as the "fully hedged" alternative to carrying or partly hedging the risk.
pub struct FullHedge {
    pub trades: Vec<Trade>,
    /// Legs that couldn't be traded (below the venue minimum, or no quote on the side needed).
    pub skipped: Vec<String>,
    /// Spread crossed plus fees: what the hedge gives up against marks.
    pub cost: f64,
    pub worst: f64,
    /// House P&L at each grid price of the book, with the hedge on.
    pub profile: Vec<f64>,
}

pub fn full_hedge(s: &LiveSeries, d: &BookDetail) -> FullHedge {
    let (trades, skipped) = plan(s, &d.positions, &target_calls(&d.bets));
    let cost = trades.iter().fold(0.0, |a, t| a + (t.price - t.mark) * t.qty + t.fee);
    let cash = trades.iter().fold(d.book.cash, |a, t| a - t.qty * t.price - t.fee);
    let profile = d
        .book
        .grid
        .iter()
        .enumerate()
        .map(|(i, &sx)| {
            let h = d.book.hedge[i] + trades.iter().fold(0.0, |a, t| a + t.qty * unit_payoff(t.kind, t.k, sx));
            cash + h - d.book.liab[i]
        })
        .collect();
    FullHedge { worst: worst_after(d, &trades), cost, trades, skipped, profile }
}

/// Worst-case loss of the series if `trades` were added to its current book.
fn worst_after(d: &BookDetail, trades: &[Trade]) -> f64 {
    let mut cash = d.book.cash;
    for t in trades {
        cash -= t.qty * t.price + t.fee;
    }
    let mut w = f64::NEG_INFINITY;
    for (i, &sx) in d.book.grid.iter().enumerate() {
        let h = d.book.hedge[i] + trades.iter().fold(0.0, |a, t| a + t.qty * unit_payoff(t.kind, t.k, sx));
        w = w.max(d.book.liab[i] - h);
    }
    w - cash
}

async fn hedge_series(app: &App, s: &LiveSeries, now: i64, d: &BookDetail) -> DbResult<()> {
    let positions = &d.positions;
    let target = target_calls(&d.bets);
    let mut held: BTreeMap<StrikeKey, f64> = BTreeMap::new();
    for p in positions.iter().filter(|p| p.kind != InstType::Perp) {
        *held.entry(p.strike.to_bits()).or_default() += p.qty;
    }
    let keys: BTreeSet<StrikeKey> = target.keys().chain(held.keys()).copied().collect();

    let (mut best_f, mut best_worst, mut best_cost) = (0.0, d.worst_hedged, 0.0);
    let (mut best_trades, mut best_skipped) = (Vec::new(), Vec::new());
    for f in STEPS {
        let partial: BTreeMap<StrikeKey, f64> = keys
            .iter()
            .map(|&k| {
                let h = held.get(&k).copied().unwrap_or(0.0);
                (k, h + f * (target.get(&k).copied().unwrap_or(0.0) - h))
            })
            .collect();
        let (trades, skipped) = plan(s, positions, &partial);
        let worst = worst_after(d, &trades);
        let cost = trades.iter().fold(0.0, |a, t| a + (t.price - t.mark) * t.qty + t.fee);
        if !trades.is_empty() && worst + cost < best_worst + best_cost - 1.0 {
            (best_f, best_worst, best_cost, best_trades, best_skipped) = (f, worst, cost, trades, skipped);
        }
    }
    let why = format!("worst-case loss {:.0} > limit {}", d.worst_hedged, app.cfg.risk_limit);
    if best_trades.is_empty() {
        println!(
            "[hedger] {} {}: {why}, but no hedge cuts it by more than it costs; carrying the risk",
            s.sym,
            when(s.expiry)
        );
        return Ok(());
    }
    let reason = format!(
        "{why}; hedged {}% of the way to target → {best_worst:.0} for {best_cost:.0} in spread + fees",
        best_f * 100.0
    );
    let mut t = app.db.pool.begin().await?;
    for tr in &best_trades {
        sqlx::query(
            "INSERT INTO shadow_positions AS p (venue, sym, expiry, instrument, type, strike, qty, cost) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (venue, sym, expiry, instrument) DO UPDATE SET qty = p.qty + excluded.qty, cost = p.cost + excluded.cost",
        )
        .bind(s.venue.as_str())
        .bind(&s.sym)
        .bind(s.expiry)
        .bind(&tr.instrument)
        .bind(tr.kind.as_str())
        .bind(tr.k)
        .bind(tr.qty)
        .bind(tr.qty * tr.price)
        .execute(&mut *t)
        .await?;
        sqlx::query(
            "INSERT INTO shadow_fills (t, venue, sym, expiry, instrument, qty, price, mark, fee, note) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(now)
        .bind(s.venue.as_str())
        .bind(&s.sym)
        .bind(s.expiry)
        .bind(&tr.instrument)
        .bind(tr.qty)
        .bind(tr.price)
        .bind(tr.mark)
        .bind(tr.fee)
        .bind(&reason)
        .execute(&mut *t)
        .await?;
    }
    t.commit().await?;
    let skipped =
        if best_skipped.is_empty() { String::new() } else { format!(", skipped {}", best_skipped.join("; ")) };
    println!("[hedger] {} {}: {} shadow fill(s) ({reason}){skipped}", s.sym, when(s.expiry), best_trades.len());
    Ok(())
}

static LAST_HEDGE: Mutex<Option<HashMap<String, i64>>> = Mutex::new(None);

pub async fn hedge_once(app: &App, now: i64) -> DbResult<()> {
    for s in live_series(app, now) {
        if !s.open {
            continue;
        }
        let key = format!("{}:{}", s.sym, s.expiry);
        {
            let mut last = LAST_HEDGE.lock().unwrap_or_else(|e| e.into_inner());
            let last = last.get_or_insert_with(HashMap::new);
            if now - last.get(&key).copied().unwrap_or(0) < MIN_GAP_MS {
                continue;
            }
        }
        let d = book_for(&mut *app.db.conn().await?, app.cfg.risk_limit, s.venue, &s.sym, s.expiry, &s.curve).await?;
        if d.worst_hedged <= app.cfg.risk_limit {
            continue;
        }
        LAST_HEDGE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(key, now);
        hedge_series(app, &s, now, &d).await?;
    }
    Ok(())
}

pub fn start_hedger(app: &Shared) {
    let app = app.clone();
    tokio::spawn(async move {
        let mut iv = tokio::time::interval(Duration::from_millis(app.cfg.hedge_every_ms as u64));
        iv.tick().await;
        loop {
            iv.tick().await;
            if let Err(e) = hedge_once(&app, now_ms()).await {
                eprintln!("[hedger] {e}");
            }
        }
    });
}

/// Called once a series has settled: books what the hedge paid against what the bets paid, then clears the
/// positions. Runs inside the settlement transaction.
pub async fn settle_shadow(
    c: &mut PgConnection,
    venue: Venue,
    sym: &str,
    expiry: i64,
    price: f64,
    now: i64,
) -> DbResult<()> {
    let positions = series_positions(c, venue, sym, expiry).await?;
    let all: Vec<BetRow> = sqlx::query_as(&bets_sql("kind = 'opt' AND sym = $1 AND expires_at = $2"))
        .bind(sym)
        .bind(expiry)
        .fetch_all(&mut *c)
        .await?;
    let (fee, _) = series_fees(c, venue, sym, expiry).await?;
    sqlx::query(
        "INSERT INTO shadow_results (venue, sym, expiry, settle_price, bets, stakes, paid_out, hedge_payoff, hedge_cost, hedge_fees, t)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
         ON CONFLICT (venue, sym, expiry) DO UPDATE SET settle_price = excluded.settle_price, bets = excluded.bets,
           stakes = excluded.stakes, paid_out = excluded.paid_out, hedge_payoff = excluded.hedge_payoff,
           hedge_cost = excluded.hedge_cost, hedge_fees = excluded.hedge_fees, t = excluded.t",
    )
    .bind(venue.as_str())
    .bind(sym)
    .bind(expiry)
    .bind(price)
    .bind(all.len() as i64)
    .bind(all.iter().fold(0.0, |a, b| a + usd(b.stake)))
    .bind(all.iter().fold(0.0, |a, b| a + usd(b.returned.unwrap_or(0))))
    .bind(positions.iter().fold(0.0, |a, p| a + p.qty * unit_payoff(p.kind, p.strike, price)))
    .bind(positions.iter().fold(0.0, |a, p| a + p.cost))
    .bind(fee)
    .bind(now)
    .execute(&mut *c)
    .await?;
    clear_shadow(c, venue, sym, expiry).await
}

pub async fn clear_shadow(c: &mut PgConnection, venue: Venue, sym: &str, expiry: i64) -> DbResult<()> {
    sqlx::query("DELETE FROM shadow_positions WHERE venue = $1 AND sym = $2 AND expiry = $3")
        .bind(venue.as_str())
        .bind(sym)
        .bind(expiry)
        .execute(c)
        .await?;
    Ok(())
}
