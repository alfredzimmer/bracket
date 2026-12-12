//! SQLite storage. One connection behind a mutex: every request is a few short statements, and a single writer keeps
//! the money transactions simple. The schema is the one the TypeScript server created, so existing databases open
//! unchanged; new columns and tables are added by migration.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use pricing::types::{Bet, BetKind, BetStatus, Side};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};

use crate::config::Config;

pub struct Db(Mutex<Connection>);

pub fn cents(usd: f64) -> i64 {
    // `as` saturates; amounts here are far inside i64.
    (usd * 100.0).round() as i64
}

pub fn usd(c: i64) -> f64 {
    c as f64 / 100.0
}

const SCHEMA: &str = r#"
  PRAGMA journal_mode = WAL;
  PRAGMA foreign_keys = ON;

  -- All money columns are integer cents.
  CREATE TABLE IF NOT EXISTS users (
    id TEXT PRIMARY KEY,
    token TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    balance INTEGER NOT NULL,
    created_at INTEGER NOT NULL
  );

  CREATE TABLE IF NOT EXISTS bets (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id TEXT NOT NULL REFERENCES users(id),
    sym TEXT NOT NULL,
    series TEXT NOT NULL,
    side TEXT NOT NULL CHECK (side IN ('in', 'out')),
    lo REAL NOT NULL,
    hi REAL NOT NULL,
    stake INTEGER NOT NULL,
    mult REAL NOT NULL,
    payout INTEGER NOT NULL,
    prob REAL NOT NULL,
    spot REAL NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    status TEXT NOT NULL DEFAULT 'open',
    settle_price REAL,
    returned INTEGER,
    closed_at INTEGER
  );
  CREATE INDEX IF NOT EXISTS bets_open ON bets (status, expires_at);
  CREATE INDEX IF NOT EXISTS bets_user ON bets (user_id, created_at DESC);

  CREATE TABLE IF NOT EXISTS pool (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    balance INTEGER NOT NULL
  );

  -- One settlement price per market and expiry, shared by every bet on it.
  CREATE TABLE IF NOT EXISTS settlements (
    sym TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    price REAL NOT NULL,
    PRIMARY KEY (sym, expires_at)
  );

  -- Last price of simulated markets, so they resume where they left off.
  CREATE TABLE IF NOT EXISTS sim_state (
    sym TEXT PRIMARY KEY,
    price REAL NOT NULL,
    updated_at INTEGER NOT NULL
  );
"#;

const OPT_SCHEMA: &str = r#"
  CREATE INDEX IF NOT EXISTS bets_kind ON bets (kind, sym, expires_at, status);

  -- Settlement prices published by the venue. Separate from settlements so an hourly practice bet
  -- and an options-backed bet that expire at the same minute can settle on different sources.
  CREATE TABLE IF NOT EXISTS opt_settlements (
    venue TEXT NOT NULL,
    sym TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    price REAL NOT NULL,
    PRIMARY KEY (venue, sym, expires_at)
  );

  -- What it would cost to buy or sell a range's condor on each venue, sampled every SAMPLE_MS.
  -- Costs are USD per $1 of payout. NULL exec cost means some leg had no quote.
  CREATE TABLE IF NOT EXISTS hedge_cost_samples (
    t INTEGER NOT NULL,
    venue TEXT NOT NULL,
    sym TEXT NOT NULL,
    expiry INTEGER NOT NULL,
    quote_kind TEXT NOT NULL,
    shape TEXT NOT NULL,
    lo REAL NOT NULL,
    hi REAL NOT NULL,
    mark REAL NOT NULL,
    buy REAL,
    sell REAL,
    fee REAL NOT NULL
  );
  CREATE INDEX IF NOT EXISTS hedge_cost_t ON hedge_cost_samples (t);

  -- The shadow hedger's simulated positions. instrument is a venue name like BTC-20261120-70000-C
  -- or BTC-PERP; cost is total USD paid (negative when sold), so P&L = qty × value − cost.
  CREATE TABLE IF NOT EXISTS shadow_positions (
    venue TEXT NOT NULL,
    sym TEXT NOT NULL,
    expiry INTEGER NOT NULL,
    instrument TEXT NOT NULL,
    type TEXT NOT NULL CHECK (type IN ('C', 'P', 'PERP')),
    strike REAL NOT NULL,
    qty REAL NOT NULL,
    cost REAL NOT NULL,
    PRIMARY KEY (venue, sym, expiry, instrument)
  );

  CREATE TABLE IF NOT EXISTS shadow_fills (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    t INTEGER NOT NULL,
    venue TEXT NOT NULL,
    sym TEXT NOT NULL,
    expiry INTEGER NOT NULL,
    instrument TEXT NOT NULL,
    qty REAL NOT NULL,
    price REAL NOT NULL,
    mark REAL NOT NULL,
    fee REAL NOT NULL,
    note TEXT NOT NULL
  );
  CREATE INDEX IF NOT EXISTS shadow_fills_series ON shadow_fills (sym, expiry, t);

  -- One row per settled options-backed series: how the house did with and without the shadow hedge.
  CREATE TABLE IF NOT EXISTS shadow_results (
    venue TEXT NOT NULL,
    sym TEXT NOT NULL,
    expiry INTEGER NOT NULL,
    settle_price REAL NOT NULL,
    bets INTEGER NOT NULL,
    stakes REAL NOT NULL,
    paid_out REAL NOT NULL,
    hedge_payoff REAL NOT NULL,
    hedge_cost REAL NOT NULL,
    hedge_fees REAL NOT NULL,
    t INTEGER NOT NULL,
    PRIMARY KEY (venue, sym, expiry)
  );
"#;

fn add_columns(c: &Connection, table: &str, cols: &[(&str, &str)]) -> rusqlite::Result<()> {
    let mut stmt = c.prepare(&format!("PRAGMA table_info({table})"))?;
    let have: Vec<String> = stmt.query_map([], |r| r.get::<_, String>(1))?.collect::<Result<_, _>>()?;
    for (col, def) in cols {
        if !have.iter().any(|h| h == col) {
            c.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {def}"))?;
        }
    }
    Ok(())
}

impl Db {
    pub fn open(cfg: &Config) -> rusqlite::Result<Self> {
        if cfg.db_path != ":memory:"
            && let Some(dir) = Path::new(&cfg.db_path).parent()
        {
            let _ = std::fs::create_dir_all(dir);
        }
        let c = Connection::open(&cfg.db_path)?;
        c.busy_timeout(std::time::Duration::from_secs(5))?;
        c.execute_batch(SCHEMA)?;
        c.execute("INSERT OR IGNORE INTO pool (id, balance) VALUES (1, ?)", [cents(cfg.pool_start)])?;
        // h1–h4: strikes of the condor the house holds for a hard-edged range bet (NULL when covered by cash alone).
        add_columns(
            &c,
            "bets",
            &[
                ("kind", "TEXT NOT NULL DEFAULT 'model'"),
                ("wl", "REAL NOT NULL DEFAULT 0"),
                ("wh", "REAL NOT NULL DEFAULT 0"),
                ("h1", "REAL"),
                ("h2", "REAL"),
                ("h3", "REAL"),
                ("h4", "REAL"),
            ],
        )?;
        c.execute_batch(OPT_SCHEMA)?;
        Ok(Self(Mutex::new(c)))
    }

    pub fn lock(&self) -> MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs `f` in an IMMEDIATE transaction; rolls back if it returns an error.
    pub fn tx<T, E: From<rusqlite::Error>>(&self, f: impl FnOnce(&Transaction) -> Result<T, E>) -> Result<T, E> {
        let mut c = self.lock();
        let t = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let r = f(&t)?;
        t.commit()?;
        Ok(r)
    }
}

/* ---------- rows ---------- */

#[derive(Clone, Debug)]
pub struct UserRow {
    pub id: String,
    pub token: String,
    pub name: String,
    pub balance: i64,
}

impl UserRow {
    fn from_row(r: &Row) -> rusqlite::Result<Self> {
        Ok(Self { id: r.get("id")?, token: r.get("token")?, name: r.get("name")?, balance: r.get("balance")? })
    }
}

#[derive(Clone, Debug)]
pub struct BetRow {
    pub id: i64,
    pub user_id: String,
    pub sym: String,
    pub series: String,
    pub side: Side,
    pub lo: f64,
    pub hi: f64,
    pub stake: i64,
    pub mult: f64,
    pub payout: i64,
    pub prob: f64,
    pub spot: f64,
    pub created_at: i64,
    pub expires_at: i64,
    pub status: BetStatus,
    pub settle_price: Option<f64>,
    pub returned: Option<i64>,
    pub closed_at: Option<i64>,
    pub kind: BetKind,
    pub wl: f64,
    pub wh: f64,
    pub h: Option<[f64; 4]>,
}

fn parse_side(s: &str) -> Side {
    if s == "out" { Side::Out } else { Side::In }
}

fn parse_status(s: &str) -> BetStatus {
    match s {
        "won" => BetStatus::Won,
        "lost" => BetStatus::Lost,
        "partial" => BetStatus::Partial,
        "closed" => BetStatus::Closed,
        "void" => BetStatus::Void,
        _ => BetStatus::Open,
    }
}

pub fn status_str(s: BetStatus) -> &'static str {
    match s {
        BetStatus::Open => "open",
        BetStatus::Won => "won",
        BetStatus::Lost => "lost",
        BetStatus::Partial => "partial",
        BetStatus::Closed => "closed",
        BetStatus::Void => "void",
    }
}

pub fn kind_str(k: BetKind) -> &'static str {
    match k {
        BetKind::Model => "model",
        BetKind::Opt => "opt",
    }
}

impl BetRow {
    pub fn from_row(r: &Row) -> rusqlite::Result<Self> {
        let h = match (r.get::<_, Option<f64>>("h1")?, r.get("h2")?, r.get("h3")?, r.get("h4")?) {
            (Some(a), Some(b), Some(c), Some(d)) => Some([a, b, c, d]),
            _ => None,
        };
        Ok(Self {
            id: r.get("id")?,
            user_id: r.get("user_id")?,
            sym: r.get("sym")?,
            series: r.get("series")?,
            side: parse_side(&r.get::<_, String>("side")?),
            lo: r.get("lo")?,
            hi: r.get("hi")?,
            stake: r.get("stake")?,
            mult: r.get("mult")?,
            payout: r.get("payout")?,
            prob: r.get("prob")?,
            spot: r.get("spot")?,
            created_at: r.get("created_at")?,
            expires_at: r.get("expires_at")?,
            status: parse_status(&r.get::<_, String>("status")?),
            settle_price: r.get("settle_price")?,
            returned: r.get("returned")?,
            closed_at: r.get("closed_at")?,
            kind: if r.get::<_, String>("kind")? == "opt" { BetKind::Opt } else { BetKind::Model },
            wl: r.get("wl")?,
            wh: r.get("wh")?,
            h,
        })
    }

    pub fn to_bet(&self) -> Bet {
        Bet {
            id: self.id,
            sym: self.sym.clone(),
            series: self.series.clone(),
            side: self.side,
            lo: self.lo,
            hi: self.hi,
            stake: usd(self.stake),
            mult: self.mult,
            payout: usd(self.payout),
            prob: self.prob,
            spot: self.spot,
            created_at: self.created_at,
            expires_at: self.expires_at,
            status: self.status,
            settle_price: self.settle_price,
            returned: self.returned.map(usd),
            closed_at: self.closed_at,
            kind: self.kind,
            wl: self.wl,
            wh: self.wh,
        }
    }
}

/* ---------- queries ---------- */

pub fn user_by_token(c: &Connection, token: &str) -> rusqlite::Result<Option<UserRow>> {
    c.prepare_cached("SELECT * FROM users WHERE token = ?")?.query_row([token], UserRow::from_row).optional()
}

pub fn user_by_id(c: &Connection, id: &str) -> rusqlite::Result<Option<UserRow>> {
    c.prepare_cached("SELECT * FROM users WHERE id = ?")?.query_row([id], UserRow::from_row).optional()
}

pub fn bets_where(c: &Connection, sql_where: &str, p: impl rusqlite::Params) -> rusqlite::Result<Vec<BetRow>> {
    c.prepare_cached(&format!("SELECT * FROM bets WHERE {sql_where}"))?.query_map(p, BetRow::from_row)?.collect()
}

pub fn bet_by_id(c: &Connection, id: i64) -> rusqlite::Result<Option<BetRow>> {
    c.prepare_cached("SELECT * FROM bets WHERE id = ?")?.query_row([id], BetRow::from_row).optional()
}

pub fn pool_balance(c: &Connection) -> rusqlite::Result<i64> {
    c.query_row("SELECT balance FROM pool WHERE id = 1", [], |r| r.get(0))
}

pub fn liability(c: &Connection) -> rusqlite::Result<i64> {
    c.prepare_cached("SELECT COALESCE(SUM(payout), 0) FROM bets WHERE status = 'open'")?.query_row([], |r| r.get(0))
}

pub fn pool_add(c: &Connection, delta: i64) -> rusqlite::Result<()> {
    c.prepare_cached("UPDATE pool SET balance = balance + ? WHERE id = 1")?.execute([delta])?;
    Ok(())
}

pub fn credit(c: &Connection, user_id: &str, amount: i64) -> rusqlite::Result<()> {
    c.prepare_cached("UPDATE users SET balance = balance + ? WHERE id = ?")?.execute(params![amount, user_id])?;
    Ok(())
}

/// Debits `amount` if the balance covers it. False if it doesn't.
pub fn debit(c: &Connection, user_id: &str, amount: i64) -> rusqlite::Result<bool> {
    let n = c
        .prepare_cached("UPDATE users SET balance = balance - ? WHERE id = ? AND balance >= ?")?
        .execute(params![amount, user_id, amount])?;
    Ok(n > 0)
}

/// Marks an open bet finished. False if it was no longer open.
pub fn finish_bet(
    c: &Connection,
    id: i64,
    status: BetStatus,
    price: Option<f64>,
    returned: i64,
    now: i64,
) -> rusqlite::Result<bool> {
    let n = c
        .prepare_cached(
            "UPDATE bets SET status = ?, settle_price = ?, returned = ?, closed_at = ? WHERE id = ? AND status = 'open'",
        )?
        .execute(params![status_str(status), price, returned, now, id])?;
    Ok(n > 0)
}

pub struct NewBet<'a> {
    pub user_id: &'a str,
    pub sym: &'a str,
    pub series: &'a str,
    pub side: Side,
    pub lo: f64,
    pub hi: f64,
    pub stake: i64,
    pub mult: f64,
    pub payout: i64,
    pub prob: f64,
    pub spot: f64,
    pub created_at: i64,
    pub expires_at: i64,
    pub kind: BetKind,
    pub h: Option<[f64; 4]>,
}

pub fn insert_bet(c: &Connection, b: &NewBet) -> rusqlite::Result<i64> {
    let h = b.h.map(|h| h.map(Some)).unwrap_or([None; 4]);
    c.prepare_cached(
        "INSERT INTO bets (user_id, sym, series, side, lo, hi, stake, mult, payout, prob, spot, created_at, expires_at, kind, wl, wh, h1, h2, h3, h4)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, 0, ?, ?, ?, ?)",
    )?
    .execute(params![
        b.user_id,
        b.sym,
        b.series,
        b.side.as_str(),
        b.lo,
        b.hi,
        b.stake,
        b.mult,
        b.payout,
        b.prob,
        b.spot,
        b.created_at,
        b.expires_at,
        kind_str(b.kind),
        h[0],
        h[1],
        h[2],
        h[3]
    ])?;
    Ok(c.last_insert_rowid())
}
