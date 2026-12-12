//! The house book for one options-backed series. Every open bet is a condor (or cash minus a condor), so the book
//! reduces to net calls per strike, and liability is exact at every settlement price.

use std::collections::{BTreeMap, HashMap};

use pricing::options::{Leg, bet_liability, book_grid, book_worst_loss, condor_legs, edge_points, worst_loss};
use pricing::types::{OptBook, OptCurve, Side, Venue};
use sqlx::PgConnection;
use sqlx::postgres::PgRow;
use sqlx::{FromRow, Row};

use super::exec::InstType;
use crate::db::{BetRow, DbResult, bets_sql, usd};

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

impl<'r> FromRow<'r, PgRow> for ShadowRow {
    fn from_row(r: &'r PgRow) -> DbResult<Self> {
        Ok(Self {
            instrument: r.try_get("instrument")?,
            kind: InstType::parse(r.try_get("type")?),
            strike: r.try_get("strike")?,
            qty: r.try_get("qty")?,
            cost: r.try_get("cost")?,
        })
    }
}

pub async fn series_bets(c: &mut PgConnection, sym: &str, expiry: i64) -> DbResult<Vec<BetRow>> {
    sqlx::query_as(&bets_sql("status = 'open' AND kind = 'opt' AND sym = $1 AND expires_at = $2 ORDER BY id"))
        .bind(sym)
        .bind(expiry)
        .fetch_all(c)
        .await
}

pub async fn series_positions(c: &mut PgConnection, venue: Venue, sym: &str, expiry: i64) -> DbResult<Vec<ShadowRow>> {
    sqlx::query_as(
        "SELECT instrument, type, strike, qty, cost FROM shadow_positions WHERE venue = $1 AND sym = $2 AND expiry = $3
         ORDER BY instrument",
    )
    .bind(venue.as_str())
    .bind(sym)
    .bind(expiry)
    .fetch_all(c)
    .await
}

/// Fees paid and spread crossed (Σ (fill − mark) × qty) so far on a series.
pub async fn series_fees(c: &mut PgConnection, venue: Venue, sym: &str, expiry: i64) -> DbResult<(f64, f64)> {
    sqlx::query_as(
        "SELECT COALESCE(SUM(fee), 0)::FLOAT8, COALESCE(SUM((price - mark) * qty), 0)::FLOAT8 FROM shadow_fills
         WHERE venue = $1 AND sym = $2 AND expiry = $3",
    )
    .bind(venue.as_str())
    .bind(sym)
    .bind(expiry)
    .fetch_one(c)
    .await
}

/// What a series' book is built from: its open bets, the shadow hedger's positions, and fees and slippage so far.
#[derive(Clone, Debug, Default)]
pub struct SeriesInputs {
    pub bets: Vec<BetRow>,
    pub positions: Vec<ShadowRow>,
    pub fee: f64,
    pub slip: f64,
}

pub async fn series_inputs(c: &mut PgConnection, venue: Venue, sym: &str, expiry: i64) -> DbResult<SeriesInputs> {
    let bets = series_bets(c, sym, expiry).await?;
    let positions = series_positions(c, venue, sym, expiry).await?;
    let (fee, slip) = series_fees(c, venue, sym, expiry).await?;
    Ok(SeriesInputs { bets, positions, fee, slip })
}

/// Inputs for every series at once, in three queries. Used where every live series is shown (the curves stream and
/// the Desk), so a remote database isn't asked three questions per expiry every few seconds.
pub struct AllInputs {
    bets: HashMap<(String, i64), Vec<BetRow>>,
    positions: HashMap<(String, String, i64), Vec<ShadowRow>>,
    fees: HashMap<(String, String, i64), (f64, f64)>,
}

impl AllInputs {
    pub async fn load(c: &mut PgConnection) -> DbResult<Self> {
        let mut bets: HashMap<(String, i64), Vec<BetRow>> = HashMap::new();
        let rows: Vec<BetRow> =
            sqlx::query_as(&bets_sql("status = 'open' AND kind = 'opt' ORDER BY id")).fetch_all(&mut *c).await?;
        for b in rows {
            bets.entry((b.sym.clone(), b.expires_at)).or_default().push(b);
        }
        let mut positions: HashMap<(String, String, i64), Vec<ShadowRow>> = HashMap::new();
        let rows = sqlx::query(
            "SELECT venue, sym, expiry, instrument, type, strike, qty, cost FROM shadow_positions ORDER BY instrument",
        )
        .fetch_all(&mut *c)
        .await?;
        for r in &rows {
            let key = (r.try_get("venue")?, r.try_get("sym")?, r.try_get("expiry")?);
            positions.entry(key).or_default().push(ShadowRow::from_row(r)?);
        }
        let rows: Vec<(String, String, i64, f64, f64)> = sqlx::query_as(
            "SELECT venue, sym, expiry, SUM(fee)::FLOAT8, SUM((price - mark) * qty)::FLOAT8 FROM shadow_fills
             GROUP BY venue, sym, expiry",
        )
        .fetch_all(&mut *c)
        .await?;
        let fees = rows.into_iter().map(|(v, s, e, f, sl)| ((v, s, e), (f, sl))).collect();
        Ok(Self { bets, positions, fees })
    }

    pub fn get(&self, venue: Venue, sym: &str, expiry: i64) -> SeriesInputs {
        let vk = (venue.as_str().to_string(), sym.to_string(), expiry);
        let (fee, slip) = self.fees.get(&vk).copied().unwrap_or_default();
        SeriesInputs {
            bets: self.bets.get(&(sym.to_string(), expiry)).cloned().unwrap_or_default(),
            positions: self.positions.get(&vk).cloned().unwrap_or_default(),
            fee,
            slip,
        }
    }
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

pub async fn book_for(
    c: &mut PgConnection,
    limit: f64,
    venue: Venue,
    sym: &str,
    expiry: i64,
    curve: &OptCurve,
) -> DbResult<BookDetail> {
    Ok(build_book(limit, curve, series_inputs(c, venue, sym, expiry).await?))
}

pub fn build_book(limit: f64, curve: &OptCurve, inputs: SeriesInputs) -> BookDetail {
    let SeriesInputs { bets, positions, fee, slip } = inputs;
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
    let cash = stakes - positions.iter().fold(0.0, |a, p| a + p.cost) - fee;
    let zeros = vec![0.0; grid.len()];
    let worst_unhedged = worst_loss(&liab, &zeros, stakes, None, 0.0);
    let book = OptBook { grid, liab, hedge, cash, limit };
    BookDetail {
        worst_hedged: book_worst_loss(&book),
        worst_unhedged,
        book,
        bets,
        positions,
        stakes,
        fees: fee,
        slippage: slip,
    }
}
