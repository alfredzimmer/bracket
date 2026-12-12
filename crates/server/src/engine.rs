//! Accounts, placing and closing bets, settlement and the leaderboard.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use base64::Engine as _;
use pricing::markets::{asset_by_sym, is_series, next_expiry};
use pricing::model::{QuoteInput, is_win, mark_value, quote, sigma, win_prob};
use pricing::options::{
    opt_mark_value, parse_opt_series, range_fair, range_mark_value, range_quote, range_shape, range_value,
    side_fraction,
};
use pricing::types::{Account, Bet, BetKind, BetStatus, LeaderRow, PoolInfo, Side, Venue};
use rand::RngCore;
use rusqlite::{Connection, params};
use serde_json::Value;

use crate::app::{App, Shared, now_ms};
use crate::db::{
    BetRow, NewBet, UserRow, bet_by_id, bets_where, cents, credit, debit, finish_bet, insert_bet, liability, pool_add,
    pool_balance, usd, user_by_id,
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

pub fn create_user(app: &App) -> ApiResult<UserRow> {
    let mut tag = [0u8; 2];
    rand::rng().fill_bytes(&mut tag);
    let id = uuid::Uuid::new_v4().to_string();
    let token = random_b64(24);
    let name = format!("trader-{:02x}{:02x}", tag[0], tag[1]);
    let c = app.db.lock();
    c.execute(
        "INSERT INTO users (id, token, name, balance, created_at) VALUES (?, ?, ?, ?, ?)",
        params![id, token, name, cents(app.cfg.start_balance), now_ms()],
    )?;
    Ok(user_by_id(&c, &id)?.expect("user just inserted"))
}

pub fn account_with(c: &Connection, user_id: &str) -> ApiResult<Account> {
    let u = user_by_id(c, user_id)?
        .ok_or_else(|| http(401, "Your session has expired. Reload the page to start a new one."))?;
    let open = bets_where(c, "user_id = ? AND status = 'open' ORDER BY created_at DESC", [user_id])?;
    let history = bets_where(
        c,
        "user_id = ? AND status != 'open' ORDER BY COALESCE(closed_at, expires_at) DESC LIMIT 50",
        [user_id],
    )?;
    Ok(Account {
        id: u.id.clone(),
        name: u.name.clone(),
        balance: usd(u.balance),
        open: open.iter().map(BetRow::to_bet).collect(),
        history: history.iter().map(BetRow::to_bet).collect(),
    })
}

pub fn account(app: &App, user_id: &str) -> ApiResult<Account> {
    account_with(&app.db.lock(), user_id)
}

/// Back to the starting balance. Open bets are voided without refund; the stake stays in the pool.
pub fn reset_account(app: &App, user_id: &str) -> ApiResult<()> {
    let now = now_ms();
    app.db.tx(|t| -> ApiResult<()> {
        t.execute(
            "UPDATE bets SET status = 'void', returned = 0, closed_at = ? WHERE user_id = ? AND status = 'open'",
            params![now, user_id],
        )?;
        t.execute("UPDATE users SET balance = ? WHERE id = ?", params![cents(app.cfg.start_balance), user_id])?;
        Ok(())
    })
}

/// 3–20 letters, digits, '-' or '_', unique.
pub fn rename(app: &App, user_id: &str, name: &str) -> ApiResult<()> {
    let name = name.trim();
    let ok = (3..=20).contains(&name.chars().count())
        && name.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_');
    if !ok {
        return Err(http(400, "Names are 3–20 letters, digits, '-' or '_'."));
    }
    let c = app.db.lock();
    let taken: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM users WHERE name = ? COLLATE NOCASE AND id != ?)",
        params![name, user_id],
        |r| r.get(0),
    )?;
    if taken {
        return Err(http(409, "That name is taken."));
    }
    c.execute("UPDATE users SET name = ? WHERE id = ?", params![name, user_id])?;
    Ok(())
}

pub fn pool_info(c: &Connection) -> rusqlite::Result<PoolInfo> {
    Ok(PoolInfo { balance: usd(pool_balance(c)?), liability: usd(liability(c)?) })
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
fn check_pool(app: &App, c: &Connection, stake: i64, payout: i64) -> ApiResult<()> {
    let pool = pool_balance(c)?;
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
    if liability(c)? + payout > pool + stake {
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

fn insert_and_hook(app: &App, nb: NewBet) -> ApiResult<Bet> {
    app.db.tx(|t| -> ApiResult<Bet> {
        check_pool(app, t, nb.stake, nb.payout)?;
        if !debit(t, nb.user_id, nb.stake)? {
            return Err(http(400, "Your stake is more than your available balance."));
        }
        pool_add(t, nb.stake)?;
        let id = insert_bet(t, &nb)?;
        Ok(bet_by_id(t, id)?.expect("bet just inserted").to_bet())
    })
}

fn place_opt_bet(app: &App, user_id: &str, inp: &PlaceInput, expiry: i64) -> ApiResult<Bet> {
    let now = now_ms();
    let stake = cents(inp.stake);
    if stake < 100 {
        return Err(http(400, "The minimum stake is 1 USDC."));
    }
    let s = live_opt_series(app, &inp.sym, expiry, now)?;
    let book = book_for(&app.db.lock(), app.cfg.risk_limit, s.venue, &s.sym, s.expiry, &s.curve)?.book;
    let qt =
        range_quote(&s.curve, Some(&book), inp.side, inp.lo, inp.hi, inp.stake).map_err(|r| http(400, r.reason))?;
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
            prob: qt.prob,
            spot: s.curve.fwd,
            created_at: now,
            expires_at: s.expiry,
            kind: BetKind::Opt,
            h: qt.hedge,
        },
    )
}

pub fn place_bet(app: &App, user_id: &str, inp: &PlaceInput) -> ApiResult<Bet> {
    if let Some(expiry) = parse_opt_series(&inp.series) {
        return place_opt_bet(app, user_id, inp, expiry);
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
            h: None,
        },
    )
}

/// Current value of $1 of this bet's payout: the options market's price for opt bets, the model's for the rest.
fn live_win_prob(app: &App, b: &BetRow, now: i64) -> f64 {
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

pub fn close_bet(app: &App, user_id: &str, bet_id: i64, min_value: Option<f64>) -> ApiResult<Bet> {
    let now = now_ms();
    let b = bet_by_id(&app.db.lock(), bet_id)?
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
    app.db.tx(|t| -> ApiResult<()> {
        if !finish_bet(t, b.id, BetStatus::Closed, Some(px), value, now)? {
            return Err(http(409, "This bet is already closed."));
        }
        credit(t, user_id, value)?;
        pool_add(t, -value)?;
        Ok(())
    })?;
    Ok(bet_by_id(&app.db.lock(), b.id)?.expect("bet exists").to_bet())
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

fn settlement_price(app: &Shared, st: &Settler, sym: &str, expires_at: i64, now: i64) -> rusqlite::Result<Option<Px>> {
    let c = app.db.lock();
    let saved: Option<f64> = c
        .query_row("SELECT price FROM settlements WHERE sym = ? AND expires_at = ?", params![sym, expires_at], |r| {
            r.get(0)
        })
        .ok();
    if let Some(p) = saved {
        return Ok(Some(Px::Price(p)));
    }
    let Some(m) = app.market(sym).cloned() else { return Ok(Some(Px::Void)) };
    if let Some(p) = m.price_at(expires_at) {
        c.execute(
            "INSERT OR IGNORE INTO settlements (sym, expires_at, price) VALUES (?, ?, ?)",
            params![sym, expires_at, p],
        )?;
        return Ok(Some(Px::Price(p)));
    }
    drop(c);
    // No tick since expiry in memory. Live markets can look it up; otherwise wait, then refund.
    let key = format!("{sym}:{expires_at}");
    if m.source() != pricing::types::PriceSource::Sim
        && now - expires_at > 15_000
        && st.fetching.lock().unwrap_or_else(|e| e.into_inner()).insert(key.clone())
    {
        let (app, sym) = (app.clone(), sym.to_string());
        tokio::spawn(async move {
            if let Some(p) = fetch_price_at(&app, &m, expires_at).await {
                let _ = app.db.lock().execute(
                    "INSERT OR IGNORE INTO settlements (sym, expires_at, price) VALUES (?, ?, ?)",
                    params![sym, expires_at, p],
                );
            }
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            app.settler.fetching.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
        });
    }
    Ok((now - expires_at > app.cfg.void_after_ms).then_some(Px::Void))
}

/// Venue-published settlement price for an options-backed series, fetched in the background until it appears.
fn opt_settlement_price(app: &Shared, st: &Settler, venue: Venue, sym: &str, expires_at: i64, now: i64) -> Option<Px> {
    let saved: Option<f64> = app
        .db
        .lock()
        .query_row(
            "SELECT price FROM opt_settlements WHERE venue = ? AND sym = ? AND expires_at = ?",
            params![venue.as_str(), sym, expires_at],
            |r| r.get(0),
        )
        .ok();
    if let Some(p) = saved {
        return Some(Px::Price(p));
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
                    let c = app.db.lock();
                    for (exp, price) in prices.into_iter().filter(|(_, p)| *p > 0.0) {
                        let _ = c.execute(
                            "INSERT OR IGNORE INTO opt_settlements (venue, sym, expires_at, price) VALUES (?, ?, ?, ?)",
                            params![venue.as_str(), sym, exp, price],
                        );
                    }
                }
                Err(e) => eprintln!("[settle] Derive {sym} settlement lookup failed: {e}"),
            }
        });
    }
    (now - expires_at > app.cfg.opt_void_after_ms).then_some(Px::Void)
}

fn void_bet(c: &Connection, b: &BetRow, now: i64) -> rusqlite::Result<()> {
    if finish_bet(c, b.id, BetStatus::Void, None, b.stake, now)? {
        credit(c, &b.user_id, b.stake)?;
        pool_add(c, -b.stake)?;
    }
    Ok(())
}

fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default()
}

fn settle_opt_due(app: &Shared, st: &Settler, now: i64) -> rusqlite::Result<()> {
    let mut due: Vec<(String, i64)> = {
        let c = app.db.lock();
        let mut v: Vec<(String, i64)> = c
            .prepare_cached(
                "SELECT DISTINCT sym, expires_at FROM bets WHERE status = 'open' AND kind = 'opt' AND expires_at <= ?",
            )?
            .query_map([now], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        // A series whose bets were all closed early can still hold shadow hedges that need settling.
        let held: Vec<(String, i64)> = c
            .prepare_cached("SELECT DISTINCT sym, expiry FROM shadow_positions WHERE expiry <= ?")?
            .query_map([now], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        v.extend(held.into_iter().filter(|(s, _)| asset_by_sym(s).is_some_and(|a| a.opt.is_some())));
        v
    };
    due.sort();
    due.dedup();
    for (sym, expires_at) in due {
        let Some(venue) = asset_by_sym(&sym).and_then(|a| a.opt) else { continue };
        let Some(px) = opt_settlement_price(app, st, venue, &sym, expires_at, now) else { continue };
        let bets = bets_where(
            &app.db.lock(),
            "status = 'open' AND kind = 'opt' AND sym = ? AND expires_at = ?",
            params![sym, expires_at],
        )?;
        app.db.tx(|t| -> rusqlite::Result<()> {
            for b in &bets {
                let Px::Price(price) = px else {
                    void_bet(t, b, now)?;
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
                if finish_bet(t, b.id, status, Some(price), ret, now)? && ret > 0 {
                    credit(t, &b.user_id, ret)?;
                    pool_add(t, -ret)?;
                }
            }
            match px {
                Px::Price(price) => settle_shadow(t, venue, &sym, expires_at, price, now),
                Px::Void => clear_shadow(t, venue, &sym, expires_at),
            }
        })?;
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

pub fn settle_due(app: &Shared, now: i64) -> rusqlite::Result<()> {
    let st = &app.settler;
    settle_opt_due(app, st, now)?;
    let due: Vec<(String, i64)> = app
        .db
        .lock()
        .prepare_cached(
            "SELECT DISTINCT sym, expires_at FROM bets WHERE status = 'open' AND kind = 'model' AND expires_at <= ?",
        )?
        .query_map([now], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (sym, expires_at) in due {
        let Some(px) = settlement_price(app, st, &sym, expires_at, now)? else { continue };
        let bets = bets_where(
            &app.db.lock(),
            "status = 'open' AND kind = 'model' AND sym = ? AND expires_at = ?",
            params![sym, expires_at],
        )?;
        app.db.tx(|t| -> rusqlite::Result<()> {
            for b in &bets {
                let Px::Price(price) = px else {
                    void_bet(t, b, now)?;
                    continue;
                };
                let won = is_win(b.side, b.lo, b.hi, price);
                let (status, ret) = if won { (BetStatus::Won, b.payout) } else { (BetStatus::Lost, 0) };
                if finish_bet(t, b.id, status, Some(price), ret, now)? && won {
                    credit(t, &b.user_id, ret)?;
                    pool_add(t, -ret)?;
                }
            }
            Ok(())
        })?;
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

pub fn leaderboard(app: &App, you: Option<&str>) -> ApiResult<Vec<LeaderRow>> {
    let now = now_ms();
    let c = app.db.lock();
    let open = bets_where(&c, "status = 'open'", [])?;
    let mut open_value: HashMap<&str, (f64, u32)> = HashMap::new();
    for b in &open {
        let e = open_value.entry(&b.user_id).or_default();
        e.0 += b.payout as f64 * live_win_prob(app, b, now);
        e.1 += 1;
    }
    let users: Vec<(String, String, i64)> = c
        .prepare_cached(
            "SELECT u.id, u.name, u.balance FROM users u WHERE EXISTS (SELECT 1 FROM bets b WHERE b.user_id = u.id)",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let mut rows: Vec<LeaderRow> = users
        .into_iter()
        .map(|(id, name, balance)| {
            let (v, n) = open_value.get(id.as_str()).copied().unwrap_or_default();
            let equity = (balance as f64 + v) / 100.0;
            LeaderRow { name, equity, pnl: equity - app.cfg.start_balance, open_bets: n, you: you == Some(id.as_str()) }
        })
        .collect();
    rows.sort_by(|a, b| b.equity.total_cmp(&a.equity));
    rows.truncate(25);
    Ok(rows)
}

/// Recent bets from everyone, for the tape.
pub fn recent(c: &Connection) -> rusqlite::Result<Vec<Value>> {
    c.prepare_cached("SELECT b.id, b.sym, b.side, b.lo, b.hi, b.mult, b.stake, b.kind, b.created_at, u.name FROM bets b JOIN users u ON u.id = b.user_id ORDER BY b.id DESC LIMIT 24")?
        .query_map([], |r| {
            Ok(serde_json::json!({
                "id": r.get::<_, i64>(0)?, "sym": r.get::<_, String>(1)?, "side": r.get::<_, String>(2)?,
                "lo": r.get::<_, f64>(3)?, "hi": r.get::<_, f64>(4)?, "mult": r.get::<_, f64>(5)?,
                "stake": usd(r.get::<_, i64>(6)?), "kind": r.get::<_, String>(7)?, "t": r.get::<_, i64>(8)?,
                "name": r.get::<_, String>(9)?,
            }))
        })?
        .collect()
}
