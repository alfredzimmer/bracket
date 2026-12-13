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
    /// Postgres connection string. In production, Supabase's session pooler URL (see README, "Database").
    pub database_url: String,
    /// Postgres schema to use instead of `public` (tests give each run its own).
    pub db_schema: Option<String>,
    pub db_max_conns: u32,
    /// Supabase project URL and its public (anon / publishable) key, for logging in. Unset: logins are off and
    /// accounts stay anonymous.
    pub supabase_url: Option<String>,
    pub supabase_anon_key: Option<String>,
    /// Emails (lowercase) of logins that are admins: they can open the Desk. From ADMIN_EMAILS, comma-separated.
    pub admin_emails: Vec<String>,
    /// Simulated traders betting on the options-backed expiries (BOTS=<count>); 0 turns them off.
    pub bots: usize,
    /// Serve the built site from `dist_dir` (production).
    pub prod: bool,
    pub dist_dir: String,
    /// Don't connect to any price feed (offline work); every market shows as offline.
    pub feeds_off: bool,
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
    /// Whether a login's email makes it an admin. Supabase only hands out emails it has verified (by the email link
    /// itself, or the OAuth provider).
    pub fn is_admin(&self, email: Option<&str>) -> bool {
        email.is_some_and(|e| self.admin_emails.iter().any(|a| a.eq_ignore_ascii_case(e.trim())))
    }

    pub fn from_env() -> Self {
        let keep_alive_url = match env::var("KEEPALIVE_URL") {
            Ok(v) if v == "off" => None,
            Ok(v) if !v.is_empty() => Some(v),
            _ => env::var("RENDER_EXTERNAL_URL").ok().filter(|v| !v.is_empty()),
        };
        Self {
            port: int("PORT", 8787) as u16,
            database_url: env::var("DATABASE_URL").unwrap_or_else(|_| "postgres://localhost/bracket".into()),
            db_schema: env::var("DB_SCHEMA").ok().filter(|v| !v.is_empty()),
            db_max_conns: int("DB_MAX_CONNS", 5).clamp(1, 50) as u32,
            supabase_url: env::var("SUPABASE_URL")
                .ok()
                .map(|v| v.trim().trim_end_matches('/').to_string())
                .filter(|v| !v.is_empty()),
            supabase_anon_key: env::var("SUPABASE_ANON_KEY").ok().filter(|v| !v.is_empty()),
            admin_emails: env::var("ADMIN_EMAILS")
                .unwrap_or_default()
                .split(',')
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty())
                .collect(),
            prod: env::var("NODE_ENV").is_ok_and(|v| v == "production") || flag("PROD"),
            dist_dir: env::var("DIST_DIR").unwrap_or_else(|_| "dist".into()),
            bots: int("BOTS", 0).clamp(0, 1000) as usize,
            feeds_off: flag("FEEDS_OFF"),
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

    /// Defaults with a fresh schema in the test database and every network source off, for tests.
    /// TEST_DATABASE_URL overrides the database (default: postgres://localhost/bracket_test).
    #[cfg(test)]
    pub fn test() -> Self {
        Self {
            database_url: env::var("TEST_DATABASE_URL").unwrap_or_else(|_| "postgres://localhost/bracket_test".into()),
            db_schema: Some(format!("t_{}", uuid::Uuid::new_v4().simple())),
            db_max_conns: 4,
            supabase_url: None,
            supabase_anon_key: None,
            admin_emails: vec!["admin@example.com".into()],
            feeds_off: true,
            opt_off: true,
            hypercall_off: true,
            ..Self::from_env()
        }
    }
}
