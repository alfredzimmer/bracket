//! Postgres storage (Supabase in production, any Postgres locally). A small connection pool; money changes run in
//! transactions that lock the single pool row first, so they apply one at a time like they did on SQLite.
//! The schema lives in `migrations/`, embedded in the binary and applied at boot.

use std::time::Duration;

use pricing::types::{Bet, BetKind, BetStatus, Side};
use sqlx::pool::PoolConnection;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgRow};
use sqlx::{FromRow, PgConnection, PgPool, Postgres, Row, Transaction};

use crate::config::Config;

pub type DbResult<T> = Result<T, sqlx::Error>;
pub type Tx = Transaction<'static, Postgres>;

pub struct Db {
    pub pool: PgPool,
}

pub fn cents(usd: f64) -> i64 {
    // `as` saturates; amounts here are far inside i64.
    (usd * 100.0).round() as i64
}

pub fn usd(c: i64) -> f64 {
    c as f64 / 100.0
}

impl Db {
    /// Connects, applies pending migrations and seeds the house pool on first run.
    pub async fn connect(cfg: &Config) -> DbResult<Self> {
        let mut opts: PgConnectOptions = cfg.database_url.parse()?;
        if let Some(schema) = &cfg.db_schema {
            opts = opts.options([("search_path", schema.as_str())]);
        }
        let pool = PgPoolOptions::new()
            .max_connections(cfg.db_max_conns)
            .acquire_timeout(Duration::from_secs(15))
            .connect_with(opts)
            .await?;
        if let Some(schema) = &cfg.db_schema {
            sqlx::query(&format!("CREATE SCHEMA IF NOT EXISTS \"{}\"", schema.replace('"', ""))).execute(&pool).await?;
        }
        sqlx::migrate!("./migrations").run(&pool).await.map_err(|e| sqlx::Error::Migrate(Box::new(e)))?;
        sqlx::query("INSERT INTO pool (id, balance) VALUES (1, $1) ON CONFLICT (id) DO NOTHING")
            .bind(cents(cfg.pool_start))
            .execute(&pool)
            .await?;
        Ok(Self { pool })
    }

    pub async fn conn(&self) -> DbResult<PoolConnection<Postgres>> {
        self.pool.acquire().await
    }

    /// A transaction that holds the pool row's lock, so money changes apply one at a time.
    pub async fn money_tx(&self) -> DbResult<Tx> {
        let mut t = self.pool.begin().await?;
        sqlx::query("SELECT 1 FROM pool WHERE id = 1 FOR UPDATE").execute(&mut *t).await?;
        Ok(t)
    }
}

/* ---------- rows ---------- */

#[derive(Clone, Debug)]
pub struct UserRow {
    pub id: String,
    pub token: String,
    pub name: String,
    pub balance: i64,
    pub email: Option<String>,
}

impl<'r> FromRow<'r, PgRow> for UserRow {
    fn from_row(r: &'r PgRow) -> DbResult<Self> {
        Ok(Self {
            id: r.try_get("id")?,
            token: r.try_get("token")?,
            name: r.try_get("name")?,
            balance: r.try_get("balance")?,
            email: r.try_get("email")?,
        })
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

impl<'r> FromRow<'r, PgRow> for BetRow {
    fn from_row(r: &'r PgRow) -> DbResult<Self> {
        let h = match (
            r.try_get::<Option<f64>, _>("h1")?,
            r.try_get::<Option<f64>, _>("h2")?,
            r.try_get::<Option<f64>, _>("h3")?,
            r.try_get::<Option<f64>, _>("h4")?,
        ) {
            (Some(a), Some(b), Some(c), Some(d)) => Some([a, b, c, d]),
            _ => None,
        };
        Ok(Self {
            id: r.try_get("id")?,
            user_id: r.try_get("user_id")?,
            sym: r.try_get("sym")?,
            series: r.try_get("series")?,
            side: parse_side(r.try_get("side")?),
            lo: r.try_get("lo")?,
            hi: r.try_get("hi")?,
            stake: r.try_get("stake")?,
            mult: r.try_get("mult")?,
            payout: r.try_get("payout")?,
            prob: r.try_get("prob")?,
            spot: r.try_get("spot")?,
            created_at: r.try_get("created_at")?,
            expires_at: r.try_get("expires_at")?,
            status: parse_status(r.try_get("status")?),
            settle_price: r.try_get("settle_price")?,
            returned: r.try_get("returned")?,
            closed_at: r.try_get("closed_at")?,
            kind: if r.try_get::<&str, _>("kind")? == "opt" { BetKind::Opt } else { BetKind::Model },
            wl: r.try_get("wl")?,
            wh: r.try_get("wh")?,
            h,
        })
    }
}

impl BetRow {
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

pub async fn user_by_token(c: &mut PgConnection, token: &str) -> DbResult<Option<UserRow>> {
    sqlx::query_as("SELECT * FROM users WHERE token = $1").bind(token).fetch_optional(c).await
}

pub async fn user_by_id(c: &mut PgConnection, id: &str) -> DbResult<Option<UserRow>> {
    sqlx::query_as("SELECT * FROM users WHERE id = $1").bind(id).fetch_optional(c).await
}

/// `SELECT * FROM bets WHERE …`, for `sqlx::query_as::<_, BetRow>` with the caller's binds.
pub fn bets_sql(sql_where: &str) -> String {
    format!("SELECT * FROM bets WHERE {sql_where}")
}

pub async fn bet_by_id(c: &mut PgConnection, id: i64) -> DbResult<Option<BetRow>> {
    sqlx::query_as("SELECT * FROM bets WHERE id = $1").bind(id).fetch_optional(c).await
}

pub async fn pool_balance(c: &mut PgConnection) -> DbResult<i64> {
    sqlx::query_scalar("SELECT balance FROM pool WHERE id = 1").fetch_one(c).await
}

pub async fn liability(c: &mut PgConnection) -> DbResult<i64> {
    // SUM of BIGINT is NUMERIC in Postgres; cast back.
    sqlx::query_scalar("SELECT COALESCE(SUM(payout), 0)::BIGINT FROM bets WHERE status = 'open'").fetch_one(c).await
}

pub async fn pool_add(c: &mut PgConnection, delta: i64) -> DbResult<()> {
    sqlx::query("UPDATE pool SET balance = balance + $1 WHERE id = 1").bind(delta).execute(c).await?;
    Ok(())
}

pub async fn credit(c: &mut PgConnection, user_id: &str, amount: i64) -> DbResult<()> {
    sqlx::query("UPDATE users SET balance = balance + $1 WHERE id = $2").bind(amount).bind(user_id).execute(c).await?;
    Ok(())
}

/// Debits `amount` if the balance covers it. False if it doesn't.
pub async fn debit(c: &mut PgConnection, user_id: &str, amount: i64) -> DbResult<bool> {
    let n = sqlx::query("UPDATE users SET balance = balance - $1 WHERE id = $2 AND balance >= $1")
        .bind(amount)
        .bind(user_id)
        .execute(c)
        .await?
        .rows_affected();
    Ok(n > 0)
}

/// Marks an open bet finished. False if it was no longer open.
pub async fn finish_bet(
    c: &mut PgConnection,
    id: i64,
    status: BetStatus,
    price: Option<f64>,
    returned: i64,
    now: i64,
) -> DbResult<bool> {
    let n = sqlx::query(
        "UPDATE bets SET status = $1, settle_price = $2, returned = $3, closed_at = $4 WHERE id = $5 AND status = 'open'",
    )
    .bind(status_str(status))
    .bind(price)
    .bind(returned)
    .bind(now)
    .bind(id)
    .execute(c)
    .await?
    .rows_affected();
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
    /// Ramp widths below lo and above hi for soft-edged bets (0 = hard edge).
    pub wl: f64,
    pub wh: f64,
    pub h: Option<[f64; 4]>,
}

pub async fn insert_bet(c: &mut PgConnection, b: &NewBet<'_>) -> DbResult<BetRow> {
    let h = b.h.map(|h| h.map(Some)).unwrap_or([None; 4]);
    sqlx::query_as(
        "INSERT INTO bets (user_id, sym, series, side, lo, hi, stake, mult, payout, prob, spot, created_at, expires_at, kind, wl, wh, h1, h2, h3, h4)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20)
         RETURNING *",
    )
    .bind(b.user_id)
    .bind(b.sym)
    .bind(b.series)
    .bind(b.side.as_str())
    .bind(b.lo)
    .bind(b.hi)
    .bind(b.stake)
    .bind(b.mult)
    .bind(b.payout)
    .bind(b.prob)
    .bind(b.spot)
    .bind(b.created_at)
    .bind(b.expires_at)
    .bind(kind_str(b.kind))
    .bind(b.wl)
    .bind(b.wh)
    .bind(h[0])
    .bind(h[1])
    .bind(h[2])
    .bind(h[3])
    .fetch_one(c)
    .await
}
