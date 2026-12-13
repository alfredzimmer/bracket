//! Accounts, placing and closing bets, settlement and the leaderboard.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use base64::Engine as _;
use pricing::markets::{asset_by_sym, is_series, next_expiry, opt_venue};
use pricing::model::{QuoteInput, is_win, mark_value, quote, sigma, win_prob};
use pricing::options::{
    opt_mark_value, opt_quote, parse_opt_series, range_fair, range_mark_value, range_shape, range_value, side_fraction,
};
use pricing::types::{Account, Bet, BetKind, BetStatus, LeaderRow, PoolInfo, Side, Venue};
use rand::RngCore;
use serde_json::Value;
use sqlx::PgConnection;

use crate::app::{App, Shared, now_ms};
use crate::db::{
    BetRow, DbResult, NewBet, UserRow, bet_by_id, bets_sql, cents, credit, debit, finish_bet, insert_bet, liability,
    pool_add, pool_balance, usd, user_by_id,
};
use crate::error::{ApiResult, http};
use crate::feed::fetch_price_at;
use crate::options::book::book_for;
use crate::options::chains::{LiveSeries, curve_of, series_for};
use crate::options::hedger::{clear_shadow, settle_shadow};
use crate::options::venues::derive_settlements;

/* ---------- accounts ---------- */

fn random_b64(n: usize) -> String {
    let mut b = vec![0u8; n];
    rand::rng().fill_bytes(&mut b);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

/// A new anonymous paper account, or one tied to a Supabase Auth user when `auth` is given.
async fn insert_user(app: &App, auth: Option<(&str, Option<&str>)>) -> DbResult<Option<UserRow>> {
    let mut tag = [0u8; 2];
    rand::rng().fill_bytes(&mut tag);
    sqlx::query_as(
        "INSERT INTO users (id, token, name, balance, created_at, auth_id, email) VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (auth_id) DO NOTHING RETURNING *",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(random_b64(24))
    .bind(format!("trader-{:02x}{:02x}", tag[0], tag[1]))
    .bind(cents(app.cfg.start_balance))
    .bind(now_ms())
    .bind(auth.map(|a| a.0))
    .bind(auth.and_then(|a| a.1))
    .fetch_optional(&app.db.pool)
    .await
}

pub async fn create_user(app: &App) -> ApiResult<UserRow> {
    Ok(insert_user(app, None).await?.expect("anonymous insert can't conflict"))
}

/// The account for a logged-in Supabase user. First login claims the anonymous account the browser was using
/// (`current`), so its balance and bets carry over; later logins, on any device, return that same account.
async fn user_by_auth(app: &App, auth_id: &str, email: Option<&str>) -> DbResult<Option<UserRow>> {
    sqlx::query_as("UPDATE users SET email = COALESCE($2, email) WHERE auth_id = $1 RETURNING *")
        .bind(auth_id)
        .bind(email)
        .fetch_optional(&app.db.pool)
        .await
}

pub async fn login(app: &App, auth_id: &str, email: Option<&str>, current: Option<UserRow>) -> ApiResult<UserRow> {
    if let Some(u) = user_by_auth(app, auth_id, email).await? {
        return Ok(u);
    }
    if let Some(cur) = current {
        let claimed = sqlx::query_as::<_, UserRow>(
            "UPDATE users SET auth_id = $1, email = $2 WHERE id = $3 AND auth_id IS NULL RETURNING *",
        )
        .bind(auth_id)
        .bind(email)
        .bind(&cur.id)
        .fetch_optional(&app.db.pool)
        .await;
        // A unique violation means a parallel login just created this user's account; fall through to find it.
        if let Ok(Some(u)) = claimed {
            return Ok(u);
        }
    }
    if let Some(u) = insert_user(app, Some((auth_id, email))).await? {
        return Ok(u);
    }
    user_by_auth(app, auth_id, email)
        .await?
        .ok_or_else(|| http(500, "Couldn't open your account. Try logging in again."))
}

pub async fn account_with(c: &mut PgConnection, cfg: &crate::config::Config, user_id: &str) -> ApiResult<Account> {
    let u = user_by_id(c, user_id)
        .await?
        .ok_or_else(|| http(401, "Your session has expired. Reload the page to start a new one."))?;
    let open: Vec<BetRow> = sqlx::query_as(&bets_sql("user_id = $1 AND status = 'open' ORDER BY created_at DESC"))
        .bind(user_id)
        .fetch_all(&mut *c)
        .await?;
    let history: Vec<BetRow> = sqlx::query_as(&bets_sql(
        "user_id = $1 AND status != 'open' ORDER BY COALESCE(closed_at, expires_at) DESC LIMIT 50",
    ))
    .bind(user_id)
    .fetch_all(&mut *c)
    .await?;
    Ok(Account {
        id: u.id.clone(),
        name: u.name.clone(),
        email: u.email.clone(),
        admin: cfg.is_admin(u.email.as_deref()),
        balance: usd(u.balance),
        open: open.iter().map(BetRow::to_bet).collect(),
        history: history.iter().map(BetRow::to_bet).collect(),
    })
}

pub async fn account(app: &App, user_id: &str) -> ApiResult<Account> {
    account_with(&mut *app.db.conn().await?, &app.cfg, user_id).await
}

/// Back to the starting balance. Open bets are voided without refund; the stake stays in the pool.
pub async fn reset_account(app: &App, user_id: &str) -> ApiResult<()> {
    let now = now_ms();
    let mut t = app.db.money_tx().await?;
    sqlx::query("UPDATE bets SET status = 'void', returned = 0, closed_at = $1 WHERE user_id = $2 AND status = 'open'")
        .bind(now)
        .bind(user_id)
        .execute(&mut *t)
        .await?;
    sqlx::query("UPDATE users SET balance = $1 WHERE id = $2")
        .bind(cents(app.cfg.start_balance))
        .bind(user_id)
        .execute(&mut *t)
        .await?;
    t.commit().await?;
    Ok(())
}

/// 3–20 letters, digits, '-' or '_', unique ignoring case.
pub async fn rename(app: &App, user_id: &str, name: &str) -> ApiResult<()> {
    let name = name.trim();
    let ok = (3..=20).contains(&name.chars().count())
        && name.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_');
    if !ok {
        return Err(http(400, "Names are 3–20 letters, digits, '-' or '_'."));
    }
    let taken: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE lower(name) = lower($1) AND id != $2)")
            .bind(name)
            .bind(user_id)
            .fetch_one(&app.db.pool)
            .await?;
    if taken {
        return Err(http(409, "That name is taken."));
    }
    sqlx::query("UPDATE users SET name = $1 WHERE id = $2").bind(name).bind(user_id).execute(&app.db.pool).await?;
    Ok(())
}

pub async fn pool_info(c: &mut PgConnection) -> DbResult<PoolInfo> {
    Ok(PoolInfo { balance: usd(pool_balance(c).await?), liability: usd(liability(c).await?) })
}

/* ---------- placing and closing ---------- */

#[derive(Clone, Debug)]
pub struct PlaceInput {
    pub sym: String,
    pub series: String,
    pub side: Side,
    pub lo: f64,
    pub hi: f64,
    pub stake: f64,
    pub min_mult: Option<f64>,
}

pub fn parse_place(b: &Value) -> ApiResult<PlaceInput> {
    let sym = b["sym"].as_str().filter(|s| asset_by_sym(s).is_some()).ok_or_else(|| http(400, "Unknown market."))?;
    let a = asset_by_sym(sym).expect("checked");
    let series = b["series"].as_str();
    let ok = match series.map(|s| (s, parse_opt_series(s))) {
        Some((_, Some(_))) => a.opt.is_some(),
        Some((s, None)) => is_series(s),
        None => false,
    };
    if !ok {
        return Err(http(400, "Unknown expiry."));
    }
    let side = match b["side"].as_str() {
        Some("in") => Side::In,
        Some("out") => Side::Out,
        _ => return Err(http(400, "Side must be \"in\" or \"out\".")),
    };
    let pos = |k: &str| {
        b[k].as_f64()
            .filter(|v| v.is_finite() && *v > 0.0)
            .ok_or_else(|| http(400, format!("{k} must be a positive number.")))
    };
    let (lo, hi, stake) = (pos("lo")?, pos("hi")?, pos("stake")?);
    let min_mult = match &b["minMult"] {
        Value::Null => None,
        v => Some(v.as_f64().filter(|v| v.is_finite()).ok_or_else(|| http(400, "minMult must be a number."))?),
    };
    Ok(PlaceInput { sym: sym.into(), series: series.unwrap_or_default().into(), side, lo, hi, stake, min_mult })
}

/// Pool limits shared by both kinds of bet. Runs inside the placing transaction.
async fn check_pool(app: &App, c: &mut PgConnection, stake: i64, payout: i64) -> ApiResult<()> {
    let pool = pool_balance(c).await?;
    let max_payout = (pool as f64 * app.cfg.max_payout_fraction).floor() as i64;
    if payout > max_payout {
        return Err(http(
            400,
            format!(
                "Payout is capped at {} USDC per bet. Lower your stake.",
                pricing::fmt::locale_number(usd(max_payout))
            ),
        ));
    }
    if liability(c).await? + payout > pool + stake {
        return Err(http(503, "The pool is fully used right now. Try a smaller bet."));
    }
    Ok(())
}

fn live_opt_series(app: &App, sym: &str, expiry: i64, now: i64) -> ApiResult<LiveSeries> {
    let s = series_for(app, sym, expiry, now)
        .ok_or_else(|| http(400, "This options-backed expiry is no longer offered."))?;
    if !s.open {
        return Err(http(
            409,
            if s.expiry - now <= app.cfg.opt_cutoff_ms {
                "Betting on this expiry has closed: the settlement price is being averaged over its last 30 minutes."
                    .to_string()
            } else {
                let v = if s.venue == Venue::Derive { "Derive" } else { "Hypercall" };
                format!("{v} option quotes for {sym} are stale. Betting resumes when they update.")
            },
        ));
    }
    Ok(s)
}

async fn insert_and_hook(app: &App, nb: NewBet<'_>) -> ApiResult<Bet> {
    let mut t = app.db.money_tx().await?;
    check_pool(app, &mut t, nb.stake, nb.payout).await?;
    if !debit(&mut t, nb.user_id, nb.stake).await? {
        return Err(http(400, "Your stake is more than your available balance."));
    }
    pool_add(&mut t, nb.stake).await?;
    let bet = insert_bet(&mut t, &nb).await?.to_bet();
    t.commit().await?;
    Ok(bet)
}

async fn place_opt_bet(app: &App, user_id: &str, inp: &PlaceInput, expiry: i64) -> ApiResult<Bet> {
    let now = now_ms();
    let stake = cents(inp.stake);
    if stake < 100 {
        return Err(http(400, "The minimum stake is 1 USDC."));
    }
    let s = live_opt_series(app, &inp.sym, expiry, now)?;
    let book =
        book_for(&mut *app.db.conn().await?, app.cfg.risk_limit, s.venue, &s.sym, s.expiry, &s.curve).await?.book;
    // Soft edges on listed strikes: the bet pays exactly what its condor pays, and the user is charged what that
    // condor costs to put on (ask/bid plus fees), so hedging a bet never costs the house.
    let qt = opt_quote(&s.curve, Some(&book), inp.side, inp.lo, inp.hi, inp.stake).map_err(|r| http(400, r.reason))?;
    if let Some(m) = inp.min_mult.filter(|m| *m != 0.0)
        && qt.mult < m
    {
        return Err(http(
            409,
            format!("The market moved and this range now pays {:.2}×. Check the new quote and place again.", qt.mult),
        ));
    }
    insert_and_hook(
        app,
        NewBet {
            user_id,
            sym: &inp.sym,
            series: &inp.series,
            side: inp.side,
            lo: inp.lo,
            hi: inp.hi,
            stake,
            mult: qt.mult,
            payout: (stake as f64 * qt.mult).floor() as i64,
            prob: qt.mid,
            spot: s.curve.fwd,
            created_at: now,
            expires_at: s.expiry,
            kind: BetKind::Opt,
            wl: qt.shape.wl,
            wh: qt.shape.wh,
            h: None,
        },
    )
    .await
}

pub async fn place_bet(app: &App, user_id: &str, inp: &PlaceInput) -> ApiResult<Bet> {
    if let Some(expiry) = parse_opt_series(&inp.series) {
        return place_opt_bet(app, user_id, inp, expiry).await;
    }
    let now = now_ms();
    let m = app.market(&inp.sym).ok_or_else(|| http(400, "Unknown market."))?;
    if !m.live(now, app.cfg.stale_ms) {
        return Err(http(503, format!("The {} price feed is down. Betting resumes when it reconnects.", inp.sym)));
    }
    let stake = cents(inp.stake);
    if stake < 100 {
        return Err(http(400, "The minimum stake is 1 USDC."));
    }
    let expires_at = next_expiry(&inp.series, now).ok_or_else(|| http(400, "Unknown expiry."))?;
    let spot = m.price();
    let qt = quote(QuoteInput {
        side: inp.side,
        spot,
        vol: m.cfg.vol,
        ms_left: (expires_at - now) as f64,
        lo: inp.lo,
        hi: inp.hi,
    })
    .map_err(|r| http(400, r.reason))?;
    if let Some(mm) = inp.min_mult.filter(|m| *m != 0.0)
        && qt.mult < mm
    {
        return Err(http(
            409,
            format!("The price moved and this range now pays {:.2}×. Check the new quote and place again.", qt.mult),
        ));
    }
    insert_and_hook(
        app,
        NewBet {
            user_id,
            sym: &inp.sym,
            series: &inp.series,
            side: inp.side,
            lo: inp.lo,
            hi: inp.hi,
            stake,
            mult: qt.mult,
            payout: (stake as f64 * qt.mult).floor() as i64,
            prob: qt.prob,
            spot,
            created_at: now,
            expires_at,
            kind: BetKind::Model,
            wl: 0.0,
            wh: 0.0,
            h: None,
        },
    )
    .await
}

/// Current value of $1 of this bet's payout: the options market's price for opt bets, the model's for the rest.
pub fn live_win_prob(app: &App, b: &BetRow, now: i64) -> f64 {
    if b.kind == BetKind::Opt {
        let Some(venue) = asset_by_sym(&b.sym).and_then(|a| a.opt) else { return b.prob };
        let Some(curve) = app.chains.get(venue, &b.sym, b.expires_at).and_then(|ch| curve_of(&ch)) else {
            return b.prob;
        };
        if b.wl <= 0.0 {
            return range_fair(&curve, b.side, b.lo, b.hi);
        }
        return range_shape(&curve.strikes, b.lo, b.hi).map_or(b.prob, |sh| range_value(&curve, &sh, b.side));
    }
    let Some(m) = app.market(&b.sym) else { return b.prob };
    win_prob(b.side, m.price(), b.lo, b.hi, sigma(m.cfg.vol, (b.expires_at - now) as f64))
}

pub async fn close_bet(app: &App, user_id: &str, bet_id: i64, min_value: Option<f64>) -> ApiResult<Bet> {
    let now = now_ms();
    let b = bet_by_id(&mut *app.db.conn().await?, bet_id)
        .await?
        .filter(|b| b.user_id == user_id)
        .ok_or_else(|| http(404, "Bet not found."))?;
    if b.status != BetStatus::Open {
        return Err(http(409, "This bet is already closed."));
    }
    if b.expires_at <= now {
        return Err(http(409, "This bet has expired and is settling."));
    }
    let (value, px) = if b.kind == BetKind::Opt {
        let s = live_opt_series(app, &b.sym, b.expires_at, now)?;
        let v = if b.wl <= 0.0 {
            Some(range_mark_value(&s.curve, b.side, b.lo, b.hi, b.payout as f64))
        } else {
            opt_mark_value(&s.curve, b.side, b.lo, b.hi, b.payout as f64)
        };
        let v = v.ok_or_else(|| {
            http(503, "The hedge for this bet can't be unwound right now (a strike has no quote). Try again shortly.")
        })?;
        (v.floor() as i64, s.chain.fwd)
    } else {
        let m = app.market(&b.sym).ok_or_else(|| http(400, "Unknown market."))?;
        if !m.live(now, app.cfg.stale_ms) {
            return Err(http(503, format!("The {} price feed is down. Try again when it reconnects.", b.sym)));
        }
        (mark_value(b.payout as f64, live_win_prob(app, &b, now)).floor() as i64, m.price())
    };
    if let Some(mv) = min_value
        && usd(value) < mv
    {
        return Err(http(409, format!("The price moved and this bet is now worth {:.2} USDC. Try again.", usd(value))));
    }
    let mut t = app.db.money_tx().await?;
    if !finish_bet(&mut t, b.id, BetStatus::Closed, Some(px), value, now).await? {
        return Err(http(409, "This bet is already closed."));
    }
    credit(&mut t, user_id, value).await?;
    pool_add(&mut t, -value).await?;
    let bet = bet_by_id(&mut t, b.id).await?.expect("bet exists").to_bet();
    t.commit().await?;
    Ok(bet)
}

/* ---------- settlement ---------- */

enum Px {
    Price(f64),
    Void,
}

#[derive(Default)]
pub struct Settler {
    fetching: Mutex<HashSet<String>>,
    last_lookup: Mutex<HashMap<String, i64>>,
}

const SAVE_SETTLEMENT: &str =
    "INSERT INTO settlements (sym, expires_at, price) VALUES ($1, $2, $3) ON CONFLICT (sym, expires_at) DO NOTHING";

async fn settlement_price(app: &Shared, st: &Settler, sym: &str, expires_at: i64, now: i64) -> DbResult<Option<Px>> {
    let saved: Option<f64> = sqlx::query_scalar("SELECT price FROM settlements WHERE sym = $1 AND expires_at = $2")
        .bind(sym)
        .bind(expires_at)
        .fetch_optional(&app.db.pool)
        .await?;
    if let Some(p) = saved {
        return Ok(Some(Px::Price(p)));
    }
    let Some(m) = app.market(sym).cloned() else { return Ok(Some(Px::Void)) };
    if let Some(p) = m.price_at(expires_at) {
        sqlx::query(SAVE_SETTLEMENT).bind(sym).bind(expires_at).bind(p).execute(&app.db.pool).await?;
        return Ok(Some(Px::Price(p)));
    }
    // No tick since expiry in memory. Live markets can look it up; otherwise wait, then refund.
    let key = format!("{sym}:{expires_at}");
    if now - expires_at > 15_000 && st.fetching.lock().unwrap_or_else(|e| e.into_inner()).insert(key.clone()) {
        let (app, sym) = (app.clone(), sym.to_string());
        tokio::spawn(async move {
            if let Some(p) = fetch_price_at(&app, &m, expires_at).await {
                let _ = sqlx::query(SAVE_SETTLEMENT).bind(&sym).bind(expires_at).bind(p).execute(&app.db.pool).await;
            }
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            app.settler.fetching.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
        });
    }
    Ok((now - expires_at > app.cfg.void_after_ms).then_some(Px::Void))
}

/// Venue-published settlement price for an options-backed series, fetched in the background until it appears.
async fn opt_settlement_price(
    app: &Shared,
    st: &Settler,
    venue: Venue,
    sym: &str,
    expires_at: i64,
    now: i64,
) -> DbResult<Option<Px>> {
    let saved: Option<f64> =
        sqlx::query_scalar("SELECT price FROM opt_settlements WHERE venue = $1 AND sym = $2 AND expires_at = $3")
            .bind(venue.as_str())
            .bind(sym)
            .bind(expires_at)
            .fetch_optional(&app.db.pool)
            .await?;
    if let Some(p) = saved {
        return Ok(Some(Px::Price(p)));
    }
    let due = {
        let mut last = st.last_lookup.lock().unwrap_or_else(|e| e.into_inner());
        let due = now - last.get(sym).copied().unwrap_or(0) > 30_000;
        if due {
            last.insert(sym.to_string(), now);
        }
        due
    };
    if due && venue == Venue::Derive {
        let (app, sym) = (app.clone(), sym.to_string());
        tokio::spawn(async move {
            match derive_settlements(&app, &sym).await {
                Ok(prices) => {
                    for (exp, price) in prices.into_iter().filter(|(_, p)| *p > 0.0) {
                        let _ = sqlx::query(
                            "INSERT INTO opt_settlements (venue, sym, expires_at, price) VALUES ($1, $2, $3, $4)
                             ON CONFLICT (venue, sym, expires_at) DO NOTHING",
                        )
                        .bind(venue.as_str())
                        .bind(&sym)
                        .bind(exp)
                        .bind(price)
                        .execute(&app.db.pool)
                        .await;
                    }
                }
                Err(e) => eprintln!("[settle] Derive {sym} settlement lookup failed: {e}"),
            }
        });
    }
    Ok((now - expires_at > app.cfg.opt_void_after_ms).then_some(Px::Void))
}

async fn void_bet(c: &mut PgConnection, b: &BetRow, now: i64) -> DbResult<()> {
    if finish_bet(c, b.id, BetStatus::Void, None, b.stake, now).await? {
        credit(c, &b.user_id, b.stake).await?;
        pool_add(c, -b.stake).await?;
    }
    Ok(())
}

fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default()
}

async fn settle_opt_due(app: &Shared, st: &Settler, now: i64) -> DbResult<()> {
    let mut due: Vec<(String, i64)> = sqlx::query_as(
        "SELECT DISTINCT sym, expires_at FROM bets WHERE status = 'open' AND kind = 'opt' AND expires_at <= $1",
    )
    .bind(now)
    .fetch_all(&app.db.pool)
    .await?;
    // A series whose bets were all closed early can still hold shadow hedges that need settling.
    let held: Vec<(String, i64)> =
        sqlx::query_as("SELECT DISTINCT sym, expiry FROM shadow_positions WHERE expiry <= $1")
            .bind(now)
            .fetch_all(&app.db.pool)
            .await?;
    due.extend(held.into_iter().filter(|(s, _)| opt_venue(s).is_some()));
    due.sort();
    due.dedup();
    for (sym, expires_at) in due {
        let Some(venue) = opt_venue(&sym) else { continue };
        let Some(px) = opt_settlement_price(app, st, venue, &sym, expires_at, now).await? else { continue };
        let mut t = app.db.money_tx().await?;
        let bets: Vec<BetRow> =
            sqlx::query_as(&bets_sql("status = 'open' AND kind = 'opt' AND sym = $1 AND expires_at = $2 ORDER BY id"))
                .bind(&sym)
                .bind(expires_at)
                .fetch_all(&mut *t)
                .await?;
        {
            for b in &bets {
                let Px::Price(price) = px else {
                    void_bet(&mut t, b, now).await?;
                    continue;
                };
                let frac = side_fraction(b.side, b.lo, b.hi, b.wl, b.wh, price);
                let ret = (b.payout as f64 * frac).floor() as i64;
                let status = if frac >= 1.0 {
                    BetStatus::Won
                } else if ret <= 0 {
                    BetStatus::Lost
                } else {
                    BetStatus::Partial
                };
                if finish_bet(&mut t, b.id, status, Some(price), ret, now).await? && ret > 0 {
                    credit(&mut t, &b.user_id, ret).await?;
                    pool_add(&mut t, -ret).await?;
                }
            }
            match px {
                Px::Price(price) => settle_shadow(&mut t, venue, &sym, expires_at, price, now).await?,
                Px::Void => clear_shadow(&mut t, venue, &sym, expires_at).await?,
            }
        }
        t.commit().await?;
        for id in bets.iter().map(|b| &b.user_id).collect::<HashSet<_>>() {
            app.notify_account(id);
        }
        let at = match px {
            Px::Price(p) => p.to_string(),
            Px::Void => "void".into(),
        };
        println!("[settle] {sym} options-backed @ {}: {} bet(s) at {at}", iso(expires_at), bets.len());
    }
    Ok(())
}

pub async fn settle_due(app: &Shared, now: i64) -> DbResult<()> {
    let st = &app.settler;
    settle_opt_due(app, st, now).await?;
    let due: Vec<(String, i64)> = sqlx::query_as(
        "SELECT DISTINCT sym, expires_at FROM bets WHERE status = 'open' AND kind = 'model' AND expires_at <= $1",
    )
    .bind(now)
    .fetch_all(&app.db.pool)
    .await?;
    for (sym, expires_at) in due {
        let Some(px) = settlement_price(app, st, &sym, expires_at, now).await? else { continue };
        let mut t = app.db.money_tx().await?;
        let bets: Vec<BetRow> = sqlx::query_as(&bets_sql(
            "status = 'open' AND kind = 'model' AND sym = $1 AND expires_at = $2 ORDER BY id",
        ))
        .bind(&sym)
        .bind(expires_at)
        .fetch_all(&mut *t)
        .await?;
        for b in &bets {
            let Px::Price(price) = px else {
                void_bet(&mut t, b, now).await?;
                continue;
            };
            let won = is_win(b.side, b.lo, b.hi, price);
            let (status, ret) = if won { (BetStatus::Won, b.payout) } else { (BetStatus::Lost, 0) };
            if finish_bet(&mut t, b.id, status, Some(price), ret, now).await? && won {
                credit(&mut t, &b.user_id, ret).await?;
                pool_add(&mut t, -ret).await?;
            }
        }
        t.commit().await?;
        for id in bets.iter().map(|b| &b.user_id).collect::<HashSet<_>>() {
            app.notify_account(id);
        }
        let at = match px {
            Px::Price(p) => p.to_string(),
            Px::Void => "void".into(),
        };
        println!("[settle] {sym} @ {}: {} bet(s) at {at}", iso(expires_at), bets.len());
    }
    Ok(())
}

/* ---------- leaderboard ---------- */

const LEADERS: usize = 50;

pub async fn leaderboard(app: &App, you: Option<&str>) -> ApiResult<Vec<LeaderRow>> {
    let now = now_ms();
    let open: Vec<BetRow> = sqlx::query_as(&bets_sql("status = 'open'")).fetch_all(&app.db.pool).await?;
    let mut open_value: HashMap<&str, (f64, u32)> = HashMap::new();
    for b in &open {
        let e = open_value.entry(&b.user_id).or_default();
        e.0 += b.payout as f64 * live_win_prob(app, b, now);
        e.1 += 1;
    }
    type Row = (String, String, i64, i64, i64, i64, i64);
    let users: Vec<Row> = sqlx::query_as(
        "SELECT u.id, u.name, u.balance, COUNT(*),
           COUNT(*) FILTER (WHERE b.status = 'won'),
           COUNT(*) FILTER (WHERE b.status IN ('won', 'lost', 'partial')),
           COALESCE(SUM(b.stake), 0)::BIGINT
         FROM users u JOIN bets b ON b.user_id = u.id GROUP BY u.id",
    )
    .fetch_all(&app.db.pool)
    .await?;
    let mut rows: Vec<LeaderRow> = users
        .into_iter()
        .map(|(id, name, balance, bets, wins, settled, volume)| {
            let (v, n) = open_value.get(id.as_str()).copied().unwrap_or_default();
            let equity = (balance as f64 + v) / 100.0;
            LeaderRow {
                rank: 0,
                name,
                equity,
                pnl: equity - app.cfg.start_balance,
                open_bets: n,
                bets: bets as u32,
                wins: wins as u32,
                settled: settled as u32,
                volume: usd(volume),
                you: you == Some(id.as_str()),
            }
        })
        .collect();
    rows.sort_by(|a, b| b.equity.total_cmp(&a.equity));
    for (i, r) in rows.iter_mut().enumerate() {
        r.rank = i as u32 + 1;
    }
    // The top 50, plus your own row wherever you are.
    let mine = rows.iter().position(|r| r.you).filter(|&i| i >= LEADERS).map(|i| rows[i].clone());
    rows.truncate(LEADERS);
    rows.extend(mine);
    Ok(rows)
}

/// Recent bets from everyone, for the tape.
pub async fn recent(app: &App) -> DbResult<Vec<Value>> {
    type Row = (i64, String, String, f64, f64, f64, i64, String, i64, String);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT b.id, b.sym, b.side, b.lo, b.hi, b.mult, b.stake, b.kind, b.created_at, u.name
         FROM bets b JOIN users u ON u.id = b.user_id ORDER BY b.id DESC LIMIT 24",
    )
    .fetch_all(&app.db.pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, sym, side, lo, hi, mult, stake, kind, t, name)| {
            serde_json::json!({
                "id": id, "sym": sym, "side": side, "lo": lo, "hi": hi, "mult": mult,
                "stake": usd(stake), "kind": kind, "t": t, "name": name,
            })
        })
        .collect())
}
