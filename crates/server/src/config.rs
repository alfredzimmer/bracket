//! Settings, read once from the environment at boot.

use std::env;

fn num(key: &str, default: f64) -> f64 {
    env::var(key).ok().and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite()).unwrap_or(default)
}

fn int(key: &str, default: i64) -> i64 {
    num(key, default as f64) as i64
}

fn flag(key: &str) -> bool {
    env::var(key).is_ok_and(|v| v == "1")
}

#[derive(Clone, Debug)]
pub struct Config {
    pub port: u16,
    pub db_path: String,
    /// Serve the built site from `dist_dir` (production).
    pub prod: bool,
    pub dist_dir: String,
    /// Skip Coinbase and Hyperliquid and simulate every asset (useful offline).
    pub sim_only: bool,
    /// Demo USDC each new account starts with.
    pub start_balance: f64,
    /// House pool seeded on first run.
    pub pool_start: f64,
    /// Largest payout a single bet may have, as a fraction of the pool.
    pub max_payout_fraction: f64,
    /// A live feed with no tick for this long stops taking bets.
    pub stale_ms: i64,
    /// Bets whose settlement price can't be found after this long are refunded.
    pub void_after_ms: i64,

    /* ----- options-backed markets (read-only venue data, paper bets, shadow hedger) ----- */
    /// Skip all venue polling (offline). Options-backed expiries disappear; practice markets keep working.
    pub opt_off: bool,
    /// Furthest expiry offered as an options-backed series.
    pub opt_max_days: f64,
    /// Betting closes this long before expiry: Derive settles on a 30-minute TWAP, so the price is partly known after.
    pub opt_cutoff_ms: i64,
    /// A chain older than this is stale: its series stops taking bets.
    pub opt_stale_ms: i64,
    pub derive_poll_ms: i64,
    pub derive_list_ms: i64,
    /// Skip Hypercall (its terms bar redistributing its data, so the public deploy turns it off).
    pub hypercall_off: bool,
    pub hypercall_poll_ms: i64,
    /// Hedge-cost sampling interval and retention.
    pub sample_ms: i64,
    pub sample_keep_days: f64,
    /// Worst-case loss per series (USDC) above which the shadow hedger trades.
    pub risk_limit: f64,
    pub hedge_every_ms: i64,
    /// Public URL to ping so a free host doesn't put the server to sleep. Render sets RENDER_EXTERNAL_URL itself;
    /// KEEPALIVE_URL overrides it, and KEEPALIVE_URL=off disables pinging.
    pub keep_alive_url: Option<String>,
    pub keep_alive_ms: i64,
    /// Settlement prices not published this long after expiry refund the series.
    pub opt_void_after_ms: i64,
    /// Other sites allowed to call the API from a browser (CORS), e.g. the copy of the app at alfredz.me/bracket.
    /// Comma-separated origins from CORS_ORIGINS; empty means same-origin only.
    pub cors_origins: Vec<String>,
}

impl Config {
    pub fn from_env() -> Self {
        let keep_alive_url = match env::var("KEEPALIVE_URL") {
            Ok(v) if v == "off" => None,
            Ok(v) if !v.is_empty() => Some(v),
            _ => env::var("RENDER_EXTERNAL_URL").ok().filter(|v| !v.is_empty()),
        };
        Self {
            port: int("PORT", 8787) as u16,
            db_path: env::var("DB_PATH").unwrap_or_else(|_| "data/bracket.db".into()),
            prod: env::var("NODE_ENV").is_ok_and(|v| v == "production") || flag("PROD"),
            dist_dir: env::var("DIST_DIR").unwrap_or_else(|_| "dist".into()),
            sim_only: flag("SIM_ONLY"),
            start_balance: num("START_BALANCE", 10_000.0),
            pool_start: num("POOL_START", 2_000_000.0),
            max_payout_fraction: num("MAX_PAYOUT_FRACTION", 0.005),
            stale_ms: 30_000,
            void_after_ms: 15 * 60_000,
            opt_off: flag("OPT_OFF"),
            opt_max_days: num("OPT_MAX_DAYS", 30.0),
            opt_cutoff_ms: 30 * 60_000,
            opt_stale_ms: 90_000,
            derive_poll_ms: int("DERIVE_POLL_MS", 15_000),
            derive_list_ms: 10 * 60_000,
            hypercall_off: flag("HYPERCALL_OFF"),
            hypercall_poll_ms: int("HYPERCALL_POLL_MS", 60_000),
            sample_ms: int("SAMPLE_MS", 10 * 60_000),
            sample_keep_days: num("SAMPLE_KEEP_DAYS", 14.0),
            risk_limit: num("RISK_LIMIT", 10_000.0),
            hedge_every_ms: 30_000,
            keep_alive_url,
            keep_alive_ms: 10 * 60_000,
            opt_void_after_ms: 24 * 3_600_000,
            cors_origins: env::var("CORS_ORIGINS")
                .unwrap_or_else(|_| "https://alfredz.me".into())
                .split(',')
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty())
                .collect(),
        }
    }

    /// Defaults with an in-memory database and every network source off, for tests.
    #[cfg(test)]
    pub fn test() -> Self {
        Self { db_path: ":memory:".into(), sim_only: true, opt_off: true, hypercall_off: true, ..Self::from_env() }
    }
}
