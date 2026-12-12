//! Price history in Postgres. Live candles are written every 30 seconds, so the chart keeps its history across
//! restarts, and older pages are read from the database, filling any gap from Coinbase or Hyperliquid on the way.
//! Simulated markets are never stored.

use std::collections::HashMap;
use std::time::Duration;

use pricing::types::{Candle, PriceSource};
use sqlx::PgPool;

use crate::app::{App, Shared, now_ms};
use crate::db::DbResult;
use crate::feed::{GRANS, Market, venue_candles};

/// Most candles one page returns (Coinbase's per-request cap, so one venue call can fill a page).
pub const PAGE_MAX: i64 = 300;

/// How long each candle size is kept, in days. Larger sizes are kept forever; together they stay well inside a
/// free Supabase database (~1 MB a day for 1-minute candles across every market).
const RETAIN_DAYS: [(i64, i64); 2] = [(60, 14), (300, 90)];

const UPSERT: &str = "INSERT INTO candles (sym, gran, t, o, h, l, c)
  SELECT * FROM UNNEST($1::TEXT[], $2::INT[], $3::BIGINT[], $4::FLOAT8[], $5::FLOAT8[], $6::FLOAT8[], $7::FLOAT8[])
  ON CONFLICT (sym, gran, t) DO UPDATE SET o = excluded.o, h = excluded.h, l = excluded.l, c = excluded.c";

/// Rows to write in one statement, as parallel columns.
#[derive(Default)]
struct Batch {
    sym: Vec<String>,
    gran: Vec<i32>,
    t: Vec<i64>,
    o: Vec<f64>,
    h: Vec<f64>,
    l: Vec<f64>,
    c: Vec<f64>,
}

impl Batch {
    fn push(&mut self, sym: &str, gran: i64, c: &Candle) {
        self.sym.push(sym.to_string());
        self.gran.push(gran as i32);
        self.t.push(c.t);
        self.o.push(c.o);
        self.h.push(c.h);
        self.l.push(c.l);
        self.c.push(c.c);
    }

    async fn write(self, pool: &PgPool) -> DbResult<usize> {
        let n = self.t.len();
        if n == 0 {
            return Ok(0);
        }
        sqlx::query(UPSERT)
            .bind(self.sym)
            .bind(self.gran)
            .bind(self.t)
            .bind(self.o)
            .bind(self.h)
            .bind(self.l)
            .bind(self.c)
            .execute(pool)
            .await?;
        Ok(n)
    }
}

/// Writes every live market's candles from `last[(sym, gran)]` on (that one included, since it may still have been
/// forming), then moves the marks forward.
async fn flush(app: &App, last: &mut HashMap<(&'static str, i64), i64>) -> DbResult<usize> {
    let mut batch = Batch::default();
    let mut next = Vec::new();
    for m in &app.markets {
        let s = m.lock();
        if s.source == PriceSource::Sim {
            continue;
        }
        for g in GRANS {
            let from = last.get(&(m.cfg.sym, g)).copied().unwrap_or(0);
            let Some(arr) = s.series.get(&g) else { continue };
            for c in arr.iter().filter(|c| c.t >= from && c.c > 0.0) {
                batch.push(m.cfg.sym, g, c);
            }
            if let Some(c) = arr.last() {
                next.push(((m.cfg.sym, g), c.t));
            }
        }
    }
    let n = batch.write(&app.db.pool).await?;
    last.extend(next);
    Ok(n)
}

async fn prune(pool: &PgPool) -> DbResult<()> {
    let now = now_ms() / 1000;
    for (g, days) in RETAIN_DAYS {
        sqlx::query("DELETE FROM candles WHERE gran = $1 AND t < $2")
            .bind(g as i32)
            .bind(now - days * 86_400)
            .execute(pool)
            .await?;
    }
    Ok(())
}

/// Background writer: everything in memory once at boot (the venue backfill included), then new candles every 30 s.
pub fn start_history(app: &Shared) {
    let a = app.clone();
    tokio::spawn(async move {
        let mut last = HashMap::new();
        let mut iv = tokio::time::interval(Duration::from_secs(30));
        loop {
            iv.tick().await;
            if let Err(e) = flush(&a, &mut last).await {
                eprintln!("[history] {e}");
            }
        }
    });
    let a = app.clone();
    tokio::spawn(async move {
        let mut iv = tokio::time::interval(Duration::from_secs(3600));
        loop {
            iv.tick().await;
            if let Err(e) = prune(&a.db.pool).await {
                eprintln!("[history] prune: {e}");
            }
        }
    });
}

/// Writes the in-memory candles one last time (on shutdown).
pub async fn flush_all(app: &App) {
    if let Err(e) = flush(app, &mut HashMap::new()).await {
        eprintln!("[history] {e}");
    }
}

async fn stored(pool: &PgPool, sym: &str, gran: i64, before: i64, limit: i64) -> DbResult<Vec<Candle>> {
    let rows: Vec<(i64, f64, f64, f64, f64)> = sqlx::query_as(
        "SELECT t, o, h, l, c FROM candles WHERE sym = $1 AND gran = $2 AND t < $3 ORDER BY t DESC LIMIT $4",
    )
    .bind(sym)
    .bind(gran as i32)
    .bind(before)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().rev().map(|(t, o, h, l, c)| Candle { t, o, h, l, c }).collect())
}

/// Up to `limit` candles that start before `before` (Unix seconds), oldest first. When the database has gaps in that
/// window (the server was down, or nobody has scrolled this far back yet), the window is fetched from the venue and
/// stored first. An empty result means there's no more history.
pub async fn page(app: &App, m: &Market, gran: i64, before: i64, limit: i64) -> DbResult<Vec<Candle>> {
    let limit = limit.clamp(1, PAGE_MAX);
    let before = before - before.rem_euclid(gran);
    let rows = stored(&app.db.pool, m.cfg.sym, gran, before, limit).await?;
    let start = before - limit * gran;
    let in_window = rows.iter().filter(|c| c.t >= start).count() as i64;
    // Markets that pause (none today, all trade 24/7) would show gaps too; 90% full counts as complete.
    if in_window * 10 >= limit * 9 || m.source() == PriceSource::Sim {
        return Ok(rows);
    }
    match venue_candles(app, m, gran, start, before).await {
        Ok(fetched) if !fetched.is_empty() => {
            let mut batch = Batch::default();
            for c in &fetched {
                batch.push(m.cfg.sym, gran, c);
            }
            batch.write(&app.db.pool).await?;
            stored(&app.db.pool, m.cfg.sym, gran, before, limit).await
        }
        Ok(_) => Ok(rows),
        Err(e) => {
            eprintln!("[history] {} {gran}s before {before}: {e}", m.cfg.sym);
            Ok(rows)
        }
    }
}
