//! The house book for one options-backed series. Every open bet is a condor (or cash minus a condor), so the book
//! reduces to net calls per strike, and liability is exact at every settlement price.

use std::collections::BTreeMap;

use pricing::options::{Leg, bet_liability, book_grid, book_worst_loss, condor_legs, edge_points, worst_loss};
use pricing::types::{OptBook, OptCurve, Side, Venue};
use rusqlite::{Connection, params};

use super::exec::InstType;
use crate::db::{BetRow, bets_where, usd};

#[derive(Clone, Debug)]
pub struct ShadowRow {
    pub instrument: String,
    pub kind: InstType,
    pub strike: f64,
    pub qty: f64,
    pub cost: f64,
}

/// Call legs per $1 of payout of the condor the house holds for a stored bet (its own strikes, even if the venue
/// later lists new ones). Hard-edged bets store the condor's strikes; early soft-edged bets are the condor itself.
pub fn bet_legs(b: &BetRow) -> Vec<Leg> {
    if b.wl <= 0.0 {
        return b.h.map(condor_legs).unwrap_or_default();
    }
    vec![
        Leg { k: b.lo - b.wl, q: 1.0 / b.wl },
        Leg { k: b.lo, q: -1.0 / b.wl },
        Leg { k: b.hi, q: -1.0 / b.wh },
        Leg { k: b.hi + b.wh, q: 1.0 / b.wh },
    ]
}

/// f64 map key that orders like the number (strikes are positive).
pub type StrikeKey = u64;
pub fn sk(k: f64) -> StrikeKey {
    k.to_bits()
}
pub fn kf(k: StrikeKey) -> f64 {
    f64::from_bits(k)
}

/// Calls the house must hold, per strike, to cover every open bet (in-bets: +condor, out-bets: −condor plus cash).
pub fn target_calls(bets: &[BetRow]) -> BTreeMap<StrikeKey, f64> {
    let mut net = BTreeMap::new();
    for b in bets {
        let sign = if b.side == Side::In { 1.0 } else { -1.0 };
        for l in bet_legs(b) {
            *net.entry(sk(l.k)).or_insert(0.0) += sign * usd(b.payout) * l.q;
        }
    }
    net
}

/// What one unit of a hedge instrument is worth at settlement price s. Perps count at s; their entry is in cost.
pub fn unit_payoff(t: InstType, k: f64, s: f64) -> f64 {
    match t {
        InstType::C => (s - k).max(0.0),
        InstType::P => (k - s).max(0.0),
        InstType::Perp => s,
    }
}

pub fn series_bets(c: &Connection, sym: &str, expiry: i64) -> rusqlite::Result<Vec<BetRow>> {
    bets_where(c, "status = 'open' AND kind = 'opt' AND sym = ? AND expires_at = ?", params![sym, expiry])
}

pub fn series_positions(c: &Connection, venue: Venue, sym: &str, expiry: i64) -> rusqlite::Result<Vec<ShadowRow>> {
    c.prepare_cached(
        "SELECT instrument, type, strike, qty, cost FROM shadow_positions WHERE venue = ? AND sym = ? AND expiry = ?",
    )?
    .query_map(params![venue.as_str(), sym, expiry], |r| {
        Ok(ShadowRow {
            instrument: r.get(0)?,
            kind: InstType::parse(&r.get::<_, String>(1)?),
            strike: r.get(2)?,
            qty: r.get(3)?,
            cost: r.get(4)?,
        })
    })?
    .collect()
}

/// Fees paid and spread crossed (Σ (fill − mark) × qty) so far on a series.
pub fn series_fees(c: &Connection, venue: Venue, sym: &str, expiry: i64) -> rusqlite::Result<(f64, f64)> {
    c.prepare_cached(
        "SELECT COALESCE(SUM(fee), 0), COALESCE(SUM((price - mark) * qty), 0) FROM shadow_fills WHERE venue = ? AND sym = ? AND expiry = ?",
    )?
    .query_row(params![venue.as_str(), sym, expiry], |r| Ok((r.get(0)?, r.get(1)?)))
}

#[derive(Clone, Debug)]
pub struct BookDetail {
    pub book: OptBook,
    pub bets: Vec<BetRow>,
    pub positions: Vec<ShadowRow>,
    pub stakes: f64,
    pub fees: f64,
    /// Cost of crossing the spread so far: Σ (fill − mark) × qty.
    pub slippage: f64,
    pub worst_hedged: f64,
    pub worst_unhedged: f64,
}

pub fn book_for(
    c: &Connection,
    limit: f64,
    venue: Venue,
    sym: &str,
    expiry: i64,
    curve: &OptCurve,
) -> rusqlite::Result<BookDetail> {
    let bets = series_bets(c, sym, expiry)?;
    let positions = series_positions(c, venue, sym, expiry)?;
    let mut ks: Vec<f64> = book_grid(&curve.strikes);
    for b in &bets {
        ks.extend(bet_legs(b).iter().map(|l| l.k));
        if b.wl <= 0.0 {
            ks.extend(edge_points(b.lo, b.hi));
        }
    }
    ks.extend(positions.iter().filter(|p| p.kind != InstType::Perp).map(|p| p.strike));
    ks.sort_by(f64::total_cmp);
    ks.dedup();
    let grid = ks;

    let mut liab = vec![0.0; grid.len()];
    for b in &bets {
        let v = bet_liability(&grid, b.side, b.lo, b.hi, b.wl, b.wh, usd(b.payout));
        for (a, x) in liab.iter_mut().zip(v) {
            *a += x;
        }
    }
    let hedge: Vec<f64> =
        grid.iter().map(|&s| positions.iter().fold(0.0, |a, p| a + p.qty * unit_payoff(p.kind, p.strike, s))).collect();
    let stakes = bets.iter().fold(0.0, |a, b| a + usd(b.stake));
    let (fee, slip) = series_fees(c, venue, sym, expiry)?;
    let cash = stakes - positions.iter().fold(0.0, |a, p| a + p.cost) - fee;
    let zeros = vec![0.0; grid.len()];
    let worst_unhedged = worst_loss(&liab, &zeros, stakes, None, 0.0);
    let book = OptBook { grid, liab, hedge, cash, limit };
    Ok(BookDetail {
        worst_hedged: book_worst_loss(&book),
        worst_unhedged,
        book,
        bets,
        positions,
        stakes,
        fees: fee,
        slippage: slip,
    })
}
