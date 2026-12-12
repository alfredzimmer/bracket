//! End-to-end tests against an in-memory database, simulated prices and a synthetic option chain.

use std::sync::{Arc, OnceLock};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use pricing::types::{BetStatus, Side, Venue};
use rusqlite::params;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::app::{App, Shared, now_ms};
use crate::config::Config;
use crate::db::{cents, usd};
use crate::engine::{self, PlaceInput};
use crate::options::venues::{Chain, ChainRow, Quote, QuoteKind};

fn app_with(cfg: Config) -> Shared {
    let app = Arc::new(App::new(cfg).expect("app"));
    for m in &app.markets {
        m.tick(m.cfg.seed, now_ms());
    }
    app
}

fn app() -> Shared {
    app_with(Config::test())
}

fn place(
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
    engine::place_bet(app, user, &inp).unwrap_or_else(|e| panic!("place: {e}"))
}

/// Moves a bet's expiry into the past and records the settlement price for it.
fn expire(app: &App, bet_id: i64, price: f64) {
    let c = app.db.lock();
    let (sym, kind): (String, String) =
        c.query_row("SELECT sym, kind FROM bets WHERE id = ?", [bet_id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    let at = now_ms() / 60_000 * 60_000 - 3_600_000 - bet_id * 60_000; // distinct, past expiry per bet
    c.execute("UPDATE bets SET expires_at = ? WHERE id = ?", params![at, bet_id]).unwrap();
    if kind == "opt" {
        c.execute(
            "INSERT INTO opt_settlements (venue, sym, expires_at, price) VALUES ('derive', ?, ?, ?)",
            params![sym, at, price],
        )
        .unwrap();
    } else {
        c.execute("INSERT INTO settlements (sym, expires_at, price) VALUES (?, ?, ?)", params![sym, at, price])
            .unwrap();
    }
}

fn status(app: &App, bet_id: i64) -> (String, Option<i64>) {
    app.db
        .lock()
        .query_row("SELECT status, returned FROM bets WHERE id = ?", [bet_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
}

/// Demo USDC is conserved between users and the pool.
fn assert_conserved(app: &App) {
    let c = app.db.lock();
    let (users, bal): (i64, i64) = c
        .query_row("SELECT COUNT(*), COALESCE(SUM(balance), 0) FROM users", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    // Reset voids open bets without refund, which would break this; tests that reset don't call it.
    let pool = crate::db::pool_balance(&c).unwrap();
    assert_eq!(bal + pool, users * cents(app.cfg.start_balance) + cents(app.cfg.pool_start), "money leaked");
}

#[tokio::test]
async fn place_and_settle() {
    let app = app();
    let u = engine::create_user(&app).unwrap();
    let spot = app.market("BTC").unwrap().price();

    let b = place(&app, &u.id, "BTC", "1d", Side::In, spot * 0.97, spot * 1.03, 100.0);
    assert_eq!(b.status, BetStatus::Open);
    let acc = engine::account(&app, &u.id).unwrap();
    assert_eq!(acc.balance, 9_900.0);
    assert_conserved(&app);

    // Three winners.
    let mut ids = vec![b.id];
    for _ in 0..2 {
        ids.push(place(&app, &u.id, "BTC", "1d", Side::In, spot * 0.97, spot * 1.03, 100.0).id);
    }
    for &id in &ids {
        expire(&app, id, spot);
    }
    engine::settle_due(&app, now_ms()).unwrap();
    for &id in &ids {
        assert_eq!(status(&app, id).0, "won");
    }
    let acc = engine::account(&app, &u.id).unwrap();
    assert!((acc.balance - (10_000.0 - 300.0 + 3.0 * b.payout)).abs() < 0.02, "{}", acc.balance);
    assert_eq!(acc.history.len(), 3);
    assert_conserved(&app);

    // A loser.
    let l = place(&app, &u.id, "BTC", "1d", Side::In, spot * 0.97, spot * 1.03, 100.0);
    expire(&app, l.id, spot * 1.2);
    engine::settle_due(&app, now_ms()).unwrap();
    assert_eq!(status(&app, l.id), ("lost".into(), Some(0)));
    assert_conserved(&app);
}

#[tokio::test]
async fn close_early_pays_fair_value() {
    let app = app();
    let u = engine::create_user(&app).unwrap();
    let spot = app.market("ETH").unwrap().price();
    let b = place(&app, &u.id, "ETH", "1w", Side::Out, spot * 0.98, spot * 1.02, 250.0);
    let closed = engine::close_bet(&app, &u.id, b.id, None).unwrap();
    assert_eq!(closed.status, BetStatus::Closed);
    // Same price and almost no time passed: worth what was staked, give or take a cent of rounding.
    assert!((closed.returned.unwrap() - 250.0).abs() < 1.0, "{closed:?}");
    assert!(engine::close_bet(&app, &u.id, b.id, None).is_err(), "can't close twice");
    assert_conserved(&app);
}

#[tokio::test]
async fn rejects_bad_bets() {
    let app = app();
    let u = engine::create_user(&app).unwrap();
    let spot = app.market("BTC").unwrap().price();
    let try_place = |stake: f64, lo: f64, hi: f64| {
        engine::place_bet(
            &app,
            &u.id,
            &PlaceInput { sym: "BTC".into(), series: "1d".into(), side: Side::In, lo, hi, stake, min_mult: None },
        )
    };
    assert!(try_place(0.5, spot * 0.97, spot * 1.03).is_err(), "minimum stake");
    assert!(try_place(20_000.0, spot * 0.97, spot * 1.03).is_err(), "more than the balance");
    assert!(try_place(100.0, spot * 1.03, spot * 0.97).is_err(), "inverted range");
    assert!(try_place(100.0, spot * 0.5, spot * 2.0).is_err(), "near-certain");
    let mm = engine::place_bet(
        &app,
        &u.id,
        &PlaceInput {
            sym: "BTC".into(),
            series: "1d".into(),
            side: Side::In,
            lo: spot * 0.97,
            hi: spot * 1.03,
            stake: 10.0,
            min_mult: Some(99.0),
        },
    );
    assert!(mm.is_err(), "price moved past minMult");
    assert_eq!(engine::account(&app, &u.id).unwrap().balance, 10_000.0);
}

#[tokio::test]
async fn reset_and_leaderboard() {
    let app = app();
    let u = engine::create_user(&app).unwrap();
    let spot = app.market("BTC").unwrap().price();
    place(&app, &u.id, "BTC", "1d", Side::In, spot * 0.97, spot * 1.03, 100.0);

    let rows = engine::leaderboard(&app, Some(&u.id)).unwrap();
    let me = rows.iter().find(|r| r.you).unwrap();
    // The open bet counts at its fair value, which is about what was staked.
    assert!((me.equity - 10_000.0).abs() < 5.0, "{me:?}");
    assert_eq!(me.open_bets, 1);

    engine::reset_account(&app, &u.id).unwrap();
    let acc = engine::account(&app, &u.id).unwrap();
    assert_eq!(acc.balance, 10_000.0);
    assert!(acc.open.is_empty());
}

#[tokio::test]
async fn rename_rules() {
    let app = app();
    let a = engine::create_user(&app).unwrap();
    let b = engine::create_user(&app).unwrap();
    engine::rename(&app, &a.id, "range_rider").unwrap();
    assert!(engine::rename(&app, &b.id, "Range_Rider").is_err(), "names are unique, ignoring case");
    assert!(engine::rename(&app, &b.id, "x").is_err());
    assert!(engine::rename(&app, &b.id, "no spaces please").is_err());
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
    let app = app();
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

    let spot = m["assets"][0]["price"].as_f64().unwrap();
    let bet = json!({ "sym": "BTC", "series": "1d", "side": "in", "lo": spot * 0.97, "hi": spot * 1.03, "stake": 50, "minMult": 1.01 });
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
    let (s, _) = call(&app, "GET", "/api/desk", None, None).await;
    assert_eq!(s, StatusCode::OK);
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
    let app = app_with(Config { risk_limit: 50.0, ..Config::test() });
    let expiry = now_ms() + 3 * 86_400_000;
    app.chains.insert(synthetic_chain("BTC", 76_000.0, 1000.0, expiry));
    let series = crate::options::chains::live_series(&app, now_ms());
    assert_eq!(series.len(), 1);
    assert!(series[0].open);

    let u = engine::create_user(&app).unwrap();
    let key = pricing::options::opt_series_key(expiry);
    let b = place(&app, &u.id, "BTC", &key, Side::In, 74_000.0, 78_000.0, 2_000.0);
    assert_eq!(b.kind, pricing::types::BetKind::Opt);
    assert!(b.mult > 1.0 && b.mult < 5.0, "{b:?}");

    // The book now has risk past the (tiny) limit, so the shadow hedger buys toward the condor.
    let d = crate::options::book::book_for(
        &app.db.lock(),
        app.cfg.risk_limit,
        Venue::Derive,
        "BTC",
        expiry,
        &series[0].curve,
    )
    .unwrap();
    assert!(d.worst_hedged > app.cfg.risk_limit, "{}", d.worst_hedged);
    crate::options::hedger::hedge_once(&app, now_ms()).unwrap();
    let n: i64 = app.db.lock().query_row("SELECT COUNT(*) FROM shadow_positions", [], |r| r.get(0)).unwrap();
    assert!(n > 0, "hedger should have traded");

    let (s, curves) = call(&app, "GET", "/api/opt", None, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(curves["series"][0]["key"], key);
    let (_, desk) = call(&app, "GET", "/api/desk", None, None).await;
    assert!(!desk["series"][0]["positions"].as_array().unwrap().is_empty());
    assert!(!desk["fills"].as_array().unwrap().is_empty());

    // Settle inside the range at the venue's price: the bet wins and the hedge result is booked.
    let at: i64 = {
        let c = app.db.lock();
        let at = now_ms() - 5_000;
        c.execute("UPDATE bets SET expires_at = ? WHERE id = ?", params![at, b.id]).unwrap();
        c.execute("UPDATE shadow_positions SET expiry = ?", [at]).unwrap();
        c.execute(
            "INSERT INTO opt_settlements (venue, sym, expires_at, price) VALUES ('derive', 'BTC', ?, 76000)",
            [at],
        )
        .unwrap();
        at
    };
    engine::settle_due(&app, now_ms()).unwrap();
    assert_eq!(status(&app, b.id).0, "won");
    let c = app.db.lock();
    let (bets, paid): (i64, f64) = c
        .query_row("SELECT bets, paid_out FROM shadow_results WHERE expiry = ?", [at], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert_eq!(bets, 1);
    assert!((paid - usd(cents(b.payout))).abs() < 0.02);
    let left: i64 = c.query_row("SELECT COUNT(*) FROM shadow_positions", [], |r| r.get(0)).unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn options_bets_close_when_series_closes() {
    let app = app();
    // Inside the 30-minute settlement window: no new bets.
    let expiry = now_ms() + 10 * 60_000;
    app.chains.insert(synthetic_chain("ETH", 3_400.0, 50.0, expiry));
    let u = engine::create_user(&app).unwrap();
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
    );
    assert!(r.is_err());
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
