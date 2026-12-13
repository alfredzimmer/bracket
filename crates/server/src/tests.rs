//! End-to-end tests against Postgres (a fresh schema per test in TEST_DATABASE_URL, default
//! postgres://localhost/bracket_test), simulated prices and a synthetic option chain.

use std::sync::{Arc, OnceLock};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use pricing::types::{BetStatus, PriceSource, Side, Venue};
use serde_json::{Value, json};
use sqlx::Connection;
use tower::ServiceExt;

use crate::app::{App, Shared, now_ms};
use crate::config::Config;
use crate::db::{cents, usd};
use crate::engine::{self, PlaceInput};
use crate::options::venues::{Chain, ChainRow, Quote, QuoteKind};

/// Drops the schemas earlier runs left behind, once per test binary, before any test makes its own.
static CLEANED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

async fn app_with(cfg: Config) -> Shared {
    CLEANED
        .get_or_init(|| async {
            let mut c = sqlx::PgConnection::connect(&Config::test().database_url).await.unwrap_or_else(|e| {
                panic!("tests need Postgres at TEST_DATABASE_URL (default postgres://localhost/bracket_test): {e}")
            });
            let old: Vec<String> =
                sqlx::query_scalar("SELECT nspname::TEXT FROM pg_namespace WHERE nspname LIKE 't\\_%'")
                    .fetch_all(&mut c)
                    .await
                    .unwrap();
            for s in old {
                sqlx::query(&format!("DROP SCHEMA \"{s}\" CASCADE")).execute(&mut c).await.unwrap();
            }
        })
        .await;
    let app = Arc::new(App::new(cfg).await.expect("app"));
    for m in &app.markets {
        m.tick(m.cfg.seed, now_ms());
    }
    app
}

async fn app() -> Shared {
    app_with(Config::test()).await
}

async fn place(
    app: &App,
    user: &str,
    sym: &str,
    series: &str,
    side: Side,
    lo: f64,
    hi: f64,
    stake: f64,
) -> pricing::types::Bet {
    let inp = PlaceInput { sym: sym.into(), series: series.into(), side, lo, hi, stake, min_mult: None };
    engine::place_bet(app, user, &inp).await.unwrap_or_else(|e| panic!("place: {e}"))
}

/// A range of ±0.5σ around the price for a practice expiry, so the bet pays a sensible multiple whatever the time
/// of day (a fixed ±3% is near-certain when the daily expiry is an hour away).
fn band(app: &App, sym: &str, series: &str) -> (f64, f64) {
    let m = app.market(sym).unwrap();
    let left = pricing::markets::next_expiry(series, now_ms()).unwrap() - now_ms();
    let s = pricing::model::sigma(m.cfg.vol, left as f64);
    (m.price() * (-0.5 * s).exp(), m.price() * (0.5 * s).exp())
}

async fn exec(app: &App, sql: &str) {
    sqlx::query(sql).execute(&app.db.pool).await.unwrap();
}

/// Moves a bet's expiry into the past and records the settlement price for it.
async fn expire(app: &App, bet_id: i64, price: f64) {
    let pool = &app.db.pool;
    let (sym, kind): (String, String) =
        sqlx::query_as("SELECT sym, kind FROM bets WHERE id = $1").bind(bet_id).fetch_one(pool).await.unwrap();
    let at = now_ms() / 60_000 * 60_000 - 3_600_000 - bet_id * 60_000; // distinct, past expiry per bet
    sqlx::query("UPDATE bets SET expires_at = $1 WHERE id = $2").bind(at).bind(bet_id).execute(pool).await.unwrap();
    let sql = if kind == "opt" {
        "INSERT INTO opt_settlements (venue, sym, expires_at, price) VALUES ('derive', $1, $2, $3)"
    } else {
        "INSERT INTO settlements (sym, expires_at, price) VALUES ($1, $2, $3)"
    };
    sqlx::query(sql).bind(sym).bind(at).bind(price).execute(pool).await.unwrap();
}

async fn status(app: &App, bet_id: i64) -> (String, Option<i64>) {
    sqlx::query_as("SELECT status, returned FROM bets WHERE id = $1")
        .bind(bet_id)
        .fetch_one(&app.db.pool)
        .await
        .unwrap()
}

async fn count(app: &App, sql: &str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(&app.db.pool).await.unwrap()
}

/// Demo USDC is conserved between users and the pool.
async fn assert_conserved(app: &App) {
    let (users, bal): (i64, i64) = sqlx::query_as("SELECT COUNT(*), COALESCE(SUM(balance), 0)::BIGINT FROM users")
        .fetch_one(&app.db.pool)
        .await
        .unwrap();
    // Reset voids open bets without refund, which would break this; tests that reset don't call it.
    let pool = crate::db::pool_balance(&mut app.db.conn().await.unwrap()).await.unwrap();
    assert_eq!(bal + pool, users * cents(app.cfg.start_balance) + cents(app.cfg.pool_start), "money leaked");
}

#[tokio::test]
async fn place_and_settle() {
    let app = app().await;
    let u = engine::create_user(&app).await.unwrap();
    let spot = app.market("BTC").unwrap().price();
    let (lo, hi) = band(&app, "BTC", "1d");

    let b = place(&app, &u.id, "BTC", "1d", Side::In, lo, hi, 100.0).await;
    assert_eq!(b.status, BetStatus::Open);
    let acc = engine::account(&app, &u.id).await.unwrap();
    assert_eq!(acc.balance, 9_900.0);
    assert_conserved(&app).await;

    // Three winners.
    let mut ids = vec![b.id];
    // Each bet's own payout: the multiplier drifts slightly between placements as the expiry gets closer.
    let mut payouts = b.payout;
    for _ in 0..2 {
        let more = place(&app, &u.id, "BTC", "1d", Side::In, lo, hi, 100.0).await;
        payouts += more.payout;
        ids.push(more.id);
    }
    for &id in &ids {
        expire(&app, id, spot).await;
    }
    engine::settle_due(&app, now_ms()).await.unwrap();
    for &id in &ids {
        assert_eq!(status(&app, id).await.0, "won");
    }
    let acc = engine::account(&app, &u.id).await.unwrap();
    assert!((acc.balance - (10_000.0 - 300.0 + payouts)).abs() < 0.02, "{}", acc.balance);
    assert_eq!(acc.history.len(), 3);
    assert_conserved(&app).await;

    // A loser.
    let l = place(&app, &u.id, "BTC", "1d", Side::In, lo, hi, 100.0).await;
    expire(&app, l.id, spot * 1.2).await;
    engine::settle_due(&app, now_ms()).await.unwrap();
    assert_eq!(status(&app, l.id).await, ("lost".into(), Some(0)));
    assert_conserved(&app).await;
}

#[tokio::test]
async fn close_early_pays_fair_value() {
    let app = app().await;
    let u = engine::create_user(&app).await.unwrap();
    let spot = app.market("ETH").unwrap().price();
    let b = place(&app, &u.id, "ETH", "1w", Side::Out, spot * 0.98, spot * 1.02, 250.0).await;
    let closed = engine::close_bet(&app, &u.id, b.id, None).await.unwrap();
    assert_eq!(closed.status, BetStatus::Closed);
    // Same price and almost no time passed: worth what was staked, give or take a cent of rounding.
    assert!((closed.returned.unwrap() - 250.0).abs() < 1.0, "{closed:?}");
    assert!(engine::close_bet(&app, &u.id, b.id, None).await.is_err(), "can't close twice");
    assert_conserved(&app).await;
}

#[tokio::test]
async fn rejects_bad_bets() {
    let app = app().await;
    let u = engine::create_user(&app).await.unwrap();
    let spot = app.market("BTC").unwrap().price();
    let (lo, hi) = band(&app, "BTC", "1d");
    let try_place = async |stake: f64, lo: f64, hi: f64| {
        let inp = PlaceInput { sym: "BTC".into(), series: "1d".into(), side: Side::In, lo, hi, stake, min_mult: None };
        engine::place_bet(&app, &u.id, &inp).await
    };
    assert!(try_place(0.5, lo, hi).await.is_err(), "minimum stake");
    assert!(try_place(20_000.0, lo, hi).await.is_err(), "more than the balance");
    assert!(try_place(100.0, hi, lo).await.is_err(), "inverted range");
    assert!(try_place(100.0, spot * 0.5, spot * 2.0).await.is_err(), "near-certain");
    let mm = engine::place_bet(
        &app,
        &u.id,
        &PlaceInput {
            sym: "BTC".into(),
            series: "1d".into(),
            side: Side::In,
            lo,
            hi,
            stake: 10.0,
            min_mult: Some(99.0),
        },
    )
    .await;
    assert!(mm.is_err(), "price moved past minMult");
    assert_eq!(engine::account(&app, &u.id).await.unwrap().balance, 10_000.0);
}

#[tokio::test]
async fn reset_and_leaderboard() {
    let app = app().await;
    let u = engine::create_user(&app).await.unwrap();
    let (lo, hi) = band(&app, "BTC", "1d");
    place(&app, &u.id, "BTC", "1d", Side::In, lo, hi, 100.0).await;

    let rows = engine::leaderboard(&app, Some(&u.id)).await.unwrap();
    let me = rows.iter().find(|r| r.you).unwrap();
    // The open bet counts at its fair value, which is about what was staked.
    assert!((me.equity - 10_000.0).abs() < 5.0, "{me:?}");
    assert_eq!(me.open_bets, 1);

    engine::reset_account(&app, &u.id).await.unwrap();
    let acc = engine::account(&app, &u.id).await.unwrap();
    assert_eq!(acc.balance, 10_000.0);
    assert!(acc.open.is_empty());
}

#[tokio::test]
async fn rename_rules() {
    let app = app().await;
    let a = engine::create_user(&app).await.unwrap();
    let b = engine::create_user(&app).await.unwrap();
    engine::rename(&app, &a.id, "range_rider").await.unwrap();
    assert!(engine::rename(&app, &b.id, "Range_Rider").await.is_err(), "names are unique, ignoring case");
    assert!(engine::rename(&app, &b.id, "x").await.is_err());
    assert!(engine::rename(&app, &b.id, "no spaces please").await.is_err());
}

/* ---------- HTTP ---------- */

async fn call(app: &Shared, method: &str, path: &str, token: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(path).header("content-type", "application/json");
    if let Some(t) = token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    let req = req.body(body.map_or_else(Body::empty, |b| Body::from(b.to_string()))).unwrap();
    let res = crate::api::router(app.clone()).oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn http_api() {
    let app = app().await;
    let (s, m) = call(&app, "GET", "/api/markets", None, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(m["assets"].as_array().unwrap().len(), pricing::markets::ASSETS.len());
    assert_eq!(m["series"][0]["key"], "1h");

    let (s, e) = call(&app, "GET", "/api/me", None, None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert!(e["error"].as_str().unwrap().contains("session"));

    let (s, sess) = call(&app, "POST", "/api/session", None, None).await;
    assert_eq!(s, StatusCode::CREATED);
    let tok = sess["token"].as_str().unwrap().to_string();
    assert_eq!(sess["account"]["balance"], 10_000.0);

    let (lo, hi) = band(&app, "BTC", "1d");
    let bet = json!({ "sym": "BTC", "series": "1d", "side": "in", "lo": lo, "hi": hi, "stake": 50, "minMult": 1.01 });
    let (s, r) = call(&app, "POST", "/api/bets", Some(&tok), Some(bet)).await;
    assert_eq!(s, StatusCode::CREATED, "{r}");
    let id = r["bet"]["id"].as_i64().unwrap();
    assert_eq!(r["account"]["open"].as_array().unwrap().len(), 1);

    let (s, r) = call(&app, "POST", "/api/bets", Some(&tok), Some(json!({ "sym": "DOGE" }))).await;
    assert_eq!((s, r["error"].as_str()), (StatusCode::BAD_REQUEST, Some("Unknown market.")));

    let (s, _) = call(&app, "POST", &format!("/api/bets/{id}/close"), Some(&tok), Some(json!({ "minValue": 0 }))).await;
    assert_eq!(s, StatusCode::OK);

    let (s, r) = call(&app, "POST", "/api/me/name", Some(&tok), Some(json!({ "name": "tester" }))).await;
    assert_eq!((s, r["name"].as_str()), (StatusCode::OK, Some("tester")));

    let (_, lb) = call(&app, "GET", "/api/leaderboard", Some(&tok), None).await;
    assert_eq!(lb[0]["name"], "tester");
    assert_eq!(lb[0]["you"], true);

    let (_, rec) = call(&app, "GET", "/api/recent", None, None).await;
    assert_eq!(rec[0]["name"], "tester");

    let (s, _) = call(&app, "GET", "/api/candles?sym=BTC&gran=7", None, None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = call(&app, "GET", "/api/nope", None, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // The Desk is admin-only: not without a login, not for a regular account, yes for an ADMIN_EMAILS login.
    let (s, _) = call(&app, "GET", "/api/desk", None, None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _) = call(&app, "GET", "/api/desk", Some(&tok), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(sess["account"]["admin"], false);
    let admin = admin_token(&app).await;
    let (s, _) = call(&app, "GET", "/api/desk", Some(&admin), None).await;
    assert_eq!(s, StatusCode::OK);
    let (_, me) = call(&app, "GET", "/api/me", Some(&admin), None).await;
    assert_eq!(me["admin"], true);
    // Admins see every open bet, with who placed it; nobody else does.
    let (s, all) = call(&app, "GET", "/api/admin/bets", Some(&admin), None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(all["bets"].as_array().unwrap().iter().all(|b| b["bet"]["status"] == "open"));
    let (s, _) = call(&app, "GET", "/api/admin/bets", Some(&tok), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = call(&app, "GET", "/api/admin/bets", None, None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // Another email, even one that only differs a little, isn't.
    let other = engine::login(&app, "auth-other", Some("admin@example.com.evil"), None).await.unwrap();
    let (s, _) = call(&app, "GET", "/api/desk", Some(&other.token), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

/// A logged-in account whose email is in the test config's ADMIN_EMAILS (any case).
async fn admin_token(app: &Shared) -> String {
    engine::login(app, "auth-admin", Some("Admin@Example.com"), None).await.unwrap().token
}

/* ---------- options-backed path ---------- */

/// A Derive-like chain with lognormal marks (put marks below the forward), a 1% bid/ask around each mark.
fn synthetic_chain(sym: &str, fwd: f64, step: f64, expiry: i64) -> Chain {
    let years = ((expiry - now_ms()) as f64 / (365.0 * 86_400_000.0)).max(1e-4);
    let s = 0.5 * years.sqrt();
    let call = |k: f64| {
        let d1 = ((fwd / k).ln() + s * s / 2.0) / s;
        fwd * pricing::model::norm_cdf(d1) - k * pricing::model::norm_cdf(d1 - s)
    };
    let q = |mark: f64| Quote { bid: mark * 0.99, ask: mark * 1.01 + 0.01, mark, iv: 0.5 };
    let rows = (-20..=20)
        .map(|i| {
            let k = (fwd / step).round() * step + i as f64 * step;
            let c = call(k);
            ChainRow { k, c: Some(q(c)), p: Some(q(c - fwd + k)) }
        })
        .collect();
    Chain {
        venue: Venue::Derive,
        sym: sym.into(),
        expiry,
        fwd,
        rows,
        quote_kind: QuoteKind::Firm,
        min_amount: 0.01,
        amount_step: 0.01,
        updated_at: now_ms(),
        curve: OnceLock::new(),
    }
}

#[tokio::test]
async fn options_backed_bet_hedge_and_settle() {
    let app = app_with(Config { risk_limit: 50.0, ..Config::test() }).await;
    let expiry = now_ms() + 3 * 86_400_000;
    app.chains.insert(synthetic_chain("BTC", 76_000.0, 1000.0, expiry));
    let series = crate::options::chains::live_series(&app, now_ms());
    assert_eq!(series.len(), 1);
    assert!(series[0].open);

    let u = engine::create_user(&app).await.unwrap();
    let key = pricing::options::opt_series_key(expiry);
    let b = place(&app, &u.id, "BTC", &key, Side::In, 74_000.0, 78_000.0, 2_000.0).await;
    assert_eq!(b.kind, pricing::types::BetKind::Opt);
    assert!(b.mult > 1.0 && b.mult < 5.0, "{b:?}");
    // Soft edges: the bet ramps over one strike beyond each edge, and it pays at its condor's hedge price, so the
    // multiplier is never above 1 ÷ what covering it costs.
    assert_eq!((b.wl, b.wh), (1000.0, 1000.0));
    let curve = &series[0].curve;
    let shape = pricing::options::range_shape(&curve.strikes, 74_000.0, 78_000.0).unwrap();
    let hp = pricing::options::hedge_price(curve, &shape, Side::In).unwrap();
    assert!(b.mult <= 1.0 / hp + 1e-9, "mult {} vs hedge price {hp}", b.mult);
    // Off-strike edges are refused.
    let off = PlaceInput {
        sym: "BTC".into(),
        series: key.clone(),
        side: Side::In,
        lo: 74_500.0,
        hi: 78_000.0,
        stake: 10.0,
        min_mult: None,
    };
    assert!(engine::place_bet(&app, &u.id, &off).await.is_err());

    // The book now has risk past the (tiny) limit, so the shadow hedger buys toward the condor.
    let d = crate::options::book::book_for(
        &mut app.db.conn().await.unwrap(),
        app.cfg.risk_limit,
        Venue::Derive,
        "BTC",
        expiry,
        &series[0].curve,
    )
    .await
    .unwrap();
    assert!(d.worst_hedged > app.cfg.risk_limit, "{}", d.worst_hedged);
    // With tight quotes and a bet on listed strikes, covering the book fully nearly removes the risk.
    let full = crate::options::hedger::full_hedge(&series[0], &d);
    assert!(!full.trades.is_empty() && full.skipped.is_empty(), "{:?}", full.skipped);
    // It can't reach zero: the covering condor spans the strikes around the range, which costs more than the bet.
    assert!(full.worst < d.worst_unhedged * 0.5, "full {} vs unhedged {}", full.worst, d.worst_unhedged);
    assert_eq!(full.profile.len(), d.book.grid.len());
    crate::options::hedger::hedge_once(&app, now_ms()).await.unwrap();
    assert!(count(&app, "SELECT COUNT(*) FROM shadow_positions").await > 0, "hedger should have traded");

    let (s, curves) = call(&app, "GET", "/api/opt", None, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(curves["series"][0]["key"], key);
    let admin = admin_token(&app).await;
    let (_, desk) = call(&app, "GET", "/api/desk", Some(&admin), None).await;
    assert!(!desk["series"][0]["positions"].as_array().unwrap().is_empty());
    assert!(!desk["fills"].as_array().unwrap().is_empty());

    // Settle inside the range at the venue's price: the bet wins and the hedge result is booked.
    let at = now_ms() - 5_000;
    exec(&app, &format!("UPDATE bets SET expires_at = {at} WHERE id = {}", b.id)).await;
    exec(&app, &format!("UPDATE shadow_positions SET expiry = {at}")).await;
    exec(
        &app,
        &format!("INSERT INTO opt_settlements (venue, sym, expires_at, price) VALUES ('derive', 'BTC', {at}, 76000)"),
    )
    .await;
    engine::settle_due(&app, now_ms()).await.unwrap();
    assert_eq!(status(&app, b.id).await.0, "won");
    let (bets, paid): (i64, f64) = sqlx::query_as("SELECT bets, paid_out FROM shadow_results WHERE expiry = $1")
        .bind(at)
        .fetch_one(&app.db.pool)
        .await
        .unwrap();
    assert_eq!(bets, 1);
    assert!((paid - usd(cents(b.payout))).abs() < 0.02);
    assert_eq!(count(&app, "SELECT COUNT(*) FROM shadow_positions").await, 0);
    assert_conserved(&app).await;
}

#[tokio::test]
async fn options_bets_close_when_series_closes() {
    let app = app().await;
    // Inside the 30-minute settlement window: no new bets.
    let expiry = now_ms() + 10 * 60_000;
    app.chains.insert(synthetic_chain("ETH", 3_400.0, 50.0, expiry));
    let u = engine::create_user(&app).await.unwrap();
    let key = pricing::options::opt_series_key(expiry);
    let r = engine::place_bet(
        &app,
        &u.id,
        &PlaceInput {
            sym: "ETH".into(),
            series: key,
            side: Side::In,
            lo: 3_300.0,
            hi: 3_500.0,
            stake: 10.0,
            min_mult: None,
        },
    )
    .await;
    assert!(r.is_err());
}

/* ---------- logins and price history ---------- */

#[tokio::test]
async fn login_claims_the_anonymous_account() {
    let app = app().await;
    let anon = engine::create_user(&app).await.unwrap();
    let (lo, hi) = band(&app, "BTC", "1d");
    place(&app, &anon.id, "BTC", "1d", Side::In, lo, hi, 100.0).await;

    // First login keeps the browser's account, its token and its bets.
    let u = engine::login(&app, "auth-1", Some("a@example.com"), Some(anon.clone())).await.unwrap();
    assert_eq!((u.id.as_str(), u.token.as_str()), (anon.id.as_str(), anon.token.as_str()));
    let acc = engine::account(&app, &u.id).await.unwrap();
    assert_eq!((acc.email.as_deref(), acc.open.len()), (Some("a@example.com"), 1));

    // Another device (with its own anonymous account) logging in gets the same account back.
    let other = engine::create_user(&app).await.unwrap();
    let again = engine::login(&app, "auth-1", None, Some(other.clone())).await.unwrap();
    assert_eq!(again.id, anon.id);
    assert_eq!(again.email.as_deref(), Some("a@example.com"));

    // A different login can't take an account someone already claimed: it gets a fresh one.
    let b = engine::login(&app, "auth-2", Some("b@example.com"), Some(anon.clone())).await.unwrap();
    assert_ne!(b.id, anon.id);
    assert_eq!(engine::account(&app, &b.id).await.unwrap().balance, 10_000.0);

    // The HTTP side says logins are off when Supabase isn't configured.
    let (s, cfg) = call(&app, "GET", "/api/auth/config", None, None).await;
    assert_eq!((s, cfg["enabled"].as_bool()), (StatusCode::OK, Some(false)));
    let (s, _) = call(&app, "POST", "/api/auth/login", None, Some(json!({ "accessToken": "x" }))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn price_history_is_stored_and_paged() {
    let app = app().await;
    let m = app.market("BTC").unwrap().clone();
    // Pretend BTC is live (simulated markets are never stored) and give it five 1-minute candles.
    let now = now_ms() / 60_000 * 60_000;
    {
        let mut s = m.lock();
        s.source = PriceSource::Coinbase;
        for g in crate::feed::GRANS {
            s.series.insert(g, Vec::new());
        }
    }
    for i in 0..5 {
        m.tick(100.0 + i as f64, now - (4 - i) * 60_000 + 1_000);
    }
    crate::history::flush_all(&app).await;
    assert_eq!(count(&app, "SELECT COUNT(*) FROM candles WHERE sym = 'BTC' AND gran = 60").await, 5);
    // Writing again updates rows in place.
    m.tick(110.0, now + 2_000);
    crate::history::flush_all(&app).await;
    assert_eq!(count(&app, "SELECT COUNT(*) FROM candles WHERE sym = 'BTC' AND gran = 60").await, 5);

    // The page before the newest candle: the three before it, oldest first (a full window, so no venue call).
    let newest = now / 1000;
    let page = crate::history::page(&app, &m, 60, newest, 3).await.unwrap();
    let ts: Vec<i64> = page.iter().map(|c| c.t).collect();
    assert_eq!(ts, vec![newest - 180, newest - 120, newest - 60]);
    assert_eq!(page[2].c, 103.0);

    let (s, body) =
        call(&app, "GET", &format!("/api/candles?sym=BTC&gran=60&before={newest}&limit=2"), None, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(body.as_array().unwrap().len(), 2);
}

/// The Derive adapter and curve builder agree with the TypeScript server they replaced, bit for bit, on a captured
/// set of live responses (see scripts/derive-fixture-expected.ts).
#[test]
fn derive_curves_match_typescript() {
    use crate::options::chains::curve_of;
    use crate::options::venues::{parse_derive_instruments, parse_derive_tickers, yyyymmdd};
    let fx: Value = serde_json::from_str(include_str!("../tests/fixtures/derive.json")).unwrap();
    let want: Vec<Value> = serde_json::from_str(include_str!("../tests/fixtures/derive-curves.json")).unwrap();
    let mut got = Vec::new();
    for (sym, v) in fx.as_object().unwrap() {
        for e in parse_derive_instruments(&v["instruments"]) {
            let ch = parse_derive_tickers(sym, &e, &v["tickers"][yyyymmdd(e.expiry)], 1_700_000_000_000);
            got.push(
                json!({ "sym": sym, "expiry": e.expiry, "minAmount": e.min_amount, "curve": curve_of(&ch).as_deref() }),
            );
        }
    }
    // JSON from JavaScript writes 7144 where serde writes 7144.0: compare numbers as f64, exactly.
    fn norm(v: &Value) -> Value {
        match v {
            Value::Number(n) => json!(n.as_f64().unwrap()),
            Value::Array(a) => Value::Array(a.iter().map(norm).collect()),
            Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), norm(v))).collect()),
            v => v.clone(),
        }
    }
    assert_eq!(got.len(), want.len());
    for (g, w) in got.iter().zip(&want) {
        assert_eq!(norm(g), norm(w), "{} {}", w["sym"], w["expiry"]);
    }
}
