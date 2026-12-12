//! HTTP routes, the live event stream (SSE) and, in production, the built site.

use std::convert::Infallible;
use std::path::PathBuf;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures_util::{Stream, StreamExt, stream};
use pricing::markets::{ASSETS, CUTOFF_MS, series};
use pricing::options::{opt_series_key, range_fair, range_shape, range_value};
use pricing::types::{AssetInfo, AssetTick, CurvesEvent, MarketsResponse, OptSeriesInfo, PricesEvent};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_stream::wrappers::BroadcastStream;
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};

use crate::app::{App, Shared, now_ms};
use crate::db::{UserRow, usd, user_by_token};
use crate::engine::{self, account, close_bet, create_user, parse_place, place_bet, pool_info, reset_account};
use crate::error::{ApiResult, http};
use crate::feed::GRANS;
use crate::options::book::{AllInputs, build_book};
use crate::options::chains::live_series;
use crate::options::exec::{InstType, quote_at};
use crate::options::research::spread_summary;
use crate::{auth, history};

type J = axum::Json<Value>;

fn ok(v: impl serde::Serialize) -> Response {
    (StatusCode::OK, [(header::CACHE_CONTROL, "no-store")], axum::Json(v)).into_response()
}

fn created(v: impl serde::Serialize) -> Response {
    (StatusCode::CREATED, [(header::CACHE_CONTROL, "no-store")], axum::Json(v)).into_response()
}

fn body_json(b: &Bytes) -> ApiResult<Value> {
    if b.len() > 10_000 {
        return Err(http(413, "Request body is too large."));
    }
    if b.is_empty() {
        return Ok(json!({}));
    }
    match serde_json::from_slice::<Value>(b) {
        Ok(v @ Value::Object(_)) => Ok(v),
        _ => Err(http(400, "Request body must be a JSON object.")),
    }
}

fn bearer(h: &HeaderMap) -> Option<&str> {
    let v = h.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, tok) = v.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| tok.trim())
}

async fn user_from(app: &App, token: Option<&str>) -> ApiResult<Option<UserRow>> {
    Ok(match token.filter(|t| !t.is_empty()) {
        Some(t) => user_by_token(&mut *app.db.conn().await?, t).await?,
        None => None,
    })
}

async fn require_user(app: &App, h: &HeaderMap) -> ApiResult<UserRow> {
    user_from(app, bearer(h))
        .await?
        .ok_or_else(|| http(401, "Your session has expired. Reload the page to start a new one."))
}

/* ---------- snapshots ---------- */

pub async fn snapshot(app: &App) -> ApiResult<PricesEvent> {
    let now = now_ms();
    let assets = app
        .markets
        .iter()
        .map(|m| {
            (
                m.cfg.sym.to_string(),
                AssetTick { price: m.price(), chg24h: m.change_24h(now), live: m.live(now, app.cfg.stale_ms) },
            )
        })
        .collect();
    Ok(PricesEvent { t: now, assets, pool: pool_info(&mut *app.db.conn().await?).await? })
}

pub async fn curves_snapshot(app: &App) -> ApiResult<CurvesEvent> {
    let now = now_ms();
    let series = live_series(app, now);
    let inputs = if series.is_empty() { None } else { Some(AllInputs::load(&mut *app.db.conn().await?).await?) };
    let mut out = Vec::new();
    for s in series {
        let inp = inputs.as_ref().map(|i| i.get(s.venue, &s.sym, s.expiry)).unwrap_or_default();
        let book = build_book(app.cfg.risk_limit, &s.curve, inp).book;
        out.push(OptSeriesInfo {
            key: opt_series_key(s.expiry),
            sym: s.sym,
            venue: s.venue,
            expiry: s.expiry,
            open: s.open,
            curve: (*s.curve).clone(),
            book,
        });
    }
    Ok(CurvesEvent { t: now, series: out })
}

/// Everything the Desk page shows: spread stats, and the book and shadow hedger per series.
async fn desk(app: &App) -> ApiResult<Value> {
    let now = now_ms();
    let mut c = app.db.conn().await?;
    let inputs = AllInputs::load(&mut c).await?;
    let mut series = Vec::new();
    for s in live_series(app, now) {
        let d = build_book(app.cfg.risk_limit, &s.curve, inputs.get(s.venue, &s.sym, s.expiry));
        let liab_value = d.bets.iter().fold(0.0, |a, b| {
            let v = if b.wl <= 0.0 {
                range_fair(&s.curve, b.side, b.lo, b.hi)
            } else {
                range_shape(&s.curve.strikes, b.lo, b.hi).map_or(b.prob, |sh| range_value(&s.curve, &sh, b.side))
            };
            a + usd(b.payout) * v
        });
        let positions: Vec<Value> = d
            .positions
            .iter()
            .map(|p| {
                let mark = if p.kind == InstType::Perp { s.chain.fwd } else { quote_at(&s.chain, p.strike, p.kind).map_or(0.0, |q| q.mark) };
                json!({ "instrument": p.instrument, "type": p.kind.as_str(), "strike": p.strike, "qty": p.qty, "cost": p.cost, "mark": mark, "value": p.qty * mark })
            })
            .collect();
        // Hedge P&L at marks: value now minus what was paid, less fees. (A perp's "value" is its notional, so the raw
        // sum would be dominated by it; its entry cost sits in cash.)
        let hedge_value: f64 = positions.iter().map(|p| p["value"].as_f64().unwrap_or(0.0)).sum();
        let hedge_pnl = positions
            .iter()
            .map(|p| p["value"].as_f64().unwrap_or(0.0) - p["cost"].as_f64().unwrap_or(0.0))
            .sum::<f64>()
            - d.fees;
        series.push(json!({
            "sym": s.sym, "venue": s.venue, "expiry": s.expiry, "open": s.open, "fwd": s.curve.fwd, "atmIv": s.curve.atm_iv,
            "grid": d.book.grid, "liab": d.book.liab, "hedge": d.book.hedge, "cash": d.book.cash, "limit": d.book.limit,
            "bets": d.bets.len(), "stakes": d.stakes, "fees": d.fees, "slippage": d.slippage,
            "worstHedged": d.worst_hedged, "worstUnhedged": d.worst_unhedged,
            "liabValue": liab_value, "hedgePnl": hedge_pnl, "pnl": d.book.cash + hedge_value - liab_value,
            "positions": positions,
        }));
    }
    // json_build_object keeps the column → key mapping in one place.
    let fills: Vec<Value> = sqlx::query_scalar(
        "SELECT json_build_object('id', id, 't', t, 'venue', venue, 'sym', sym, 'expiry', expiry, 'instrument', instrument,
           'qty', qty, 'price', price, 'mark', mark, 'fee', fee, 'note', note)
         FROM shadow_fills ORDER BY id DESC LIMIT 60",
    )
    .fetch_all(&mut *c)
    .await?;
    let results: Vec<Value> = sqlx::query_scalar(
        "SELECT json_build_object('venue', venue, 'sym', sym, 'expiry', expiry, 'settle_price', settle_price, 'bets', bets,
           'stakes', stakes, 'paid_out', paid_out, 'hedge_payoff', hedge_payoff, 'hedge_cost', hedge_cost,
           'hedge_fees', hedge_fees, 't', t)
         FROM shadow_results ORDER BY expiry DESC LIMIT 50",
    )
    .fetch_all(&mut *c)
    .await?;
    let traders = trader_flow(app, &mut c, now).await?;
    Ok(json!({
        "t": now,
        "riskLimit": app.cfg.risk_limit,
        "traders": traders,
        "spreads": spread_summary(&mut c, now - 24 * 3_600_000).await?,
        "series": series,
        "fills": fills,
        "results": results,
    }))
}

/// Options-backed flow by trader style ("human" for people), from the house's side: what settled and closed bets
/// made it (stakes − payouts), and what open ones are worth to it at option marks (stakes − value).
async fn trader_flow(app: &App, c: &mut sqlx::PgConnection, now: i64) -> ApiResult<Vec<Value>> {
    use sqlx::{FromRow, Row};
    type Agg = (String, i64, i64, i64, i64, f64);
    let agg: Vec<Agg> = sqlx::query_as(
        "SELECT COALESCE(u.bot_style, 'human'), COUNT(DISTINCT u.id), COUNT(*),
           COALESCE(SUM(b.stake), 0)::BIGINT,
           COALESCE(SUM(b.stake - COALESCE(b.returned, 0)) FILTER (WHERE b.status <> 'open'), 0)::BIGINT,
           COALESCE(AVG(b.mult), 0)::FLOAT8
         FROM bets b JOIN users u ON u.id = b.user_id WHERE b.kind = 'opt' GROUP BY 1",
    )
    .fetch_all(&mut *c)
    .await?;
    let rows = sqlx::query(
        "SELECT b.*, COALESCE(u.bot_style, 'human') AS style FROM bets b JOIN users u ON u.id = b.user_id
         WHERE b.kind = 'opt' AND b.status = 'open'",
    )
    .fetch_all(&mut *c)
    .await?;
    let mut open: std::collections::HashMap<String, (i64, f64)> = Default::default();
    for r in &rows {
        let b = crate::db::BetRow::from_row(r)?;
        let e = open.entry(r.try_get::<String, _>("style")?).or_default();
        e.0 += 1;
        e.1 += usd(b.stake) - usd(b.payout) * engine::live_win_prob(app, &b, now);
    }
    let mut out: Vec<Value> = agg
        .into_iter()
        .map(|(style, traders, bets, stakes, realized, avg_mult)| {
            let (open_bets, open_pnl) = open.get(&style).copied().unwrap_or_default();
            json!({
                "style": style, "traders": traders, "bets": bets, "openBets": open_bets, "stakes": usd(stakes),
                "avgMult": avg_mult, "realized": usd(realized), "openPnl": open_pnl, "pnl": usd(realized) + open_pnl,
            })
        })
        .collect();
    out.sort_by(|a, b| b["bets"].as_i64().cmp(&a["bets"].as_i64()));
    Ok(out)
}

/* ---------- handlers ---------- */

async fn markets(State(app): State<Shared>) -> ApiResult<Response> {
    let now = now_ms();
    let assets = ASSETS
        .iter()
        .map(|a| {
            let m = app.market(a.sym).expect("one market per asset");
            AssetInfo {
                sym: a.sym.into(),
                name: a.name.into(),
                dec: a.dec,
                vol: a.vol,
                source: m.source(),
                price: m.price(),
                chg24h: m.change_24h(now),
                live: m.live(now, app.cfg.stale_ms),
            }
        })
        .collect();
    let body = MarketsResponse {
        server_time: now,
        cutoff_ms: CUTOFF_MS,
        series: series(),
        pool: pool_info(&mut *app.db.conn().await?).await?,
        assets,
    };
    Ok(ok(body))
}

/// Which build is running: the git commit Render deployed (RENDER_GIT_COMMIT), or "dev".
async fn version() -> Response {
    let commit = std::env::var("RENDER_GIT_COMMIT").unwrap_or_else(|_| "dev".into());
    ok(json!({ "commit": commit }))
}

async fn opt(State(app): State<Shared>) -> ApiResult<Response> {
    Ok(ok(curves_snapshot(&app).await?))
}

#[derive(Deserialize)]
struct PerpQ {
    sym: Option<String>,
}

async fn perp(State(app): State<Shared>, Query(q): Query<PerpQ>) -> ApiResult<Response> {
    let a = pricing::markets::asset_by_sym(q.sym.as_deref().unwrap_or_default())
        .ok_or_else(|| http(400, "Unknown market."))?;
    crate::perp::snapshot(&app, a).await.map(ok).map_err(|e| http(502, format!("Hyperliquid data unavailable: {e}")))
}

/// Only logins in ADMIN_EMAILS get past this.
async fn require_admin(app: &App, h: &HeaderMap) -> ApiResult<UserRow> {
    let u = require_user(app, h).await?;
    if !app.cfg.is_admin(u.email.as_deref()) {
        return Err(http(403, "The Desk is for admins only."));
    }
    Ok(u)
}

/// The Desk shows the house's whole book and hedges, so only admins (ADMIN_EMAILS) get it.
async fn desk_h(State(app): State<Shared>, h: HeaderMap) -> ApiResult<Response> {
    require_admin(&app, &h).await?;
    Ok(ok(desk(&app).await?))
}

/// Every open bet from every trader, for admins to watch. Read-only: there is no admin route that changes a bet.
async fn admin_bets(State(app): State<Shared>, h: HeaderMap) -> ApiResult<Response> {
    use sqlx::{FromRow, Row};
    require_admin(&app, &h).await?;
    let now = now_ms();
    let rows = sqlx::query(
        "SELECT b.*, u.name AS trader, u.bot_style FROM bets b JOIN users u ON u.id = b.user_id
         WHERE b.status = 'open' ORDER BY b.created_at DESC",
    )
    .fetch_all(&app.db.pool)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let b = crate::db::BetRow::from_row(r)?;
        let value = usd(b.payout) * engine::live_win_prob(&app, &b, now);
        out.push(json!({
            "bet": b.to_bet(),
            "trader": r.try_get::<String, _>("trader")?,
            "style": r.try_get::<Option<String>, _>("bot_style")?.unwrap_or_else(|| "human".into()),
            "value": value,
        }));
    }
    Ok(ok(json!({ "t": now, "bets": out })))
}

#[derive(Deserialize)]
struct CandleQ {
    sym: Option<String>,
    gran: Option<String>,
    /// Unix seconds: return the page of candles that start before this (scrolling back). Absent: the latest.
    before: Option<i64>,
    limit: Option<i64>,
}

async fn candles(State(app): State<Shared>, Query(q): Query<CandleQ>) -> ApiResult<Response> {
    let m = app.market(q.sym.as_deref().unwrap_or_default()).ok_or_else(|| http(400, "Unknown market."))?;
    let gran = q.gran.and_then(|g| g.parse::<i64>().ok()).filter(|g| GRANS.contains(g));
    let Some(gran) = gran else {
        let list: Vec<String> = GRANS.iter().map(|g| g.to_string()).collect();
        return Err(http(400, format!("gran must be one of {}.", list.join(", "))));
    };
    match q.before {
        Some(before) => Ok(ok(history::page(&app, m, gran, before, q.limit.unwrap_or(history::PAGE_MAX)).await?)),
        None => Ok(ok(m.candles(gran))),
    }
}

#[derive(Deserialize)]
struct StreamQ {
    token: Option<String>,
}

fn sse_event(name: &str, data: &str) -> SseEvent {
    SseEvent::default().event(name).data(data)
}

async fn stream_h(
    State(app): State<Shared>,
    Query(q): Query<StreamQ>,
) -> ApiResult<Sse<impl Stream<Item = Result<SseEvent, Infallible>>>> {
    let user = user_from(&app, q.token.as_deref()).await?.map(|u| u.id);
    let rx = app.events.subscribe();
    let first = vec![
        Ok(SseEvent::default().retry(Duration::from_millis(2000)).comment("hello")),
        Ok(sse_event("prices", &serde_json::to_string(&snapshot(&app).await?).unwrap_or_default())),
        Ok(sse_event("curves", &serde_json::to_string(&curves_snapshot(&app).await?).unwrap_or_default())),
    ];
    let live = BroadcastStream::new(rx).filter_map(move |ev| {
        let user = user.clone();
        async move {
            let ev = ev.ok()?;
            match &ev.user {
                Some(u) if Some(u) != user.as_ref() => None,
                _ => Some(Ok(sse_event(ev.name, &ev.data))),
            }
        }
    });
    Ok(Sse::new(stream::iter(first).chain(live)).keep_alive(KeepAlive::new().interval(Duration::from_secs(20))))
}

async fn session(State(app): State<Shared>) -> ApiResult<Response> {
    let u = create_user(&app).await?;
    Ok(created(json!({ "token": u.token, "account": account(&app, &u.id).await? })))
}

/// Supabase settings the browser needs to show the login options (the anon key is public by design).
async fn auth_config(State(app): State<Shared>) -> ApiResult<Response> {
    Ok(ok(match (&app.cfg.supabase_url, &app.cfg.supabase_anon_key) {
        (Some(url), Some(key)) => json!({ "enabled": true, "url": url, "anonKey": key }),
        _ => json!({ "enabled": false }),
    }))
}

/// Trades a Supabase access token for this account's Bracket token. The browser's current anonymous account (its
/// bearer token, if any) is claimed on first login.
async fn auth_login(State(app): State<Shared>, h: HeaderMap, body: Bytes) -> ApiResult<Response> {
    let b = body_json(&body)?;
    let access =
        b["accessToken"].as_str().filter(|t| !t.is_empty()).ok_or_else(|| http(400, "accessToken is required."))?;
    let who = auth::verify(&app, access).await?;
    let current = user_from(&app, bearer(&h)).await?;
    let u = engine::login(&app, &who.id, who.email.as_deref(), current).await?;
    Ok(ok(json!({ "token": u.token, "account": account(&app, &u.id).await? })))
}

async fn me(State(app): State<Shared>, h: HeaderMap) -> ApiResult<Response> {
    let u = require_user(&app, &h).await?;
    Ok(ok(account(&app, &u.id).await?))
}

async fn me_reset(State(app): State<Shared>, h: HeaderMap) -> ApiResult<Response> {
    let u = require_user(&app, &h).await?;
    reset_account(&app, &u.id).await?;
    Ok(ok(account(&app, &u.id).await?))
}

async fn me_name(State(app): State<Shared>, h: HeaderMap, body: Bytes) -> ApiResult<Response> {
    let u = require_user(&app, &h).await?;
    let b = body_json(&body)?;
    engine::rename(&app, &u.id, b["name"].as_str().unwrap_or_default()).await?;
    Ok(ok(account(&app, &u.id).await?))
}

async fn bets_place(State(app): State<Shared>, h: HeaderMap, body: Bytes) -> ApiResult<Response> {
    let u = require_user(&app, &h).await?;
    let inp = parse_place(&body_json(&body)?)?;
    let bet = place_bet(&app, &u.id, &inp).await?;
    if bet.kind == pricing::types::BetKind::Opt {
        app.book_changed.notify_one();
    }
    Ok(created(json!({ "bet": bet, "account": account(&app, &u.id).await? })))
}

async fn bets_close(
    State(app): State<Shared>,
    h: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Response> {
    let u = require_user(&app, &h).await?;
    let id: i64 = id.parse().map_err(|_| http(404, "Not found."))?;
    let b = body_json(&body)?;
    let bet = close_bet(&app, &u.id, id, b["minValue"].as_f64()).await?;
    if bet.kind == pricing::types::BetKind::Opt {
        app.book_changed.notify_one();
    }
    Ok(ok(json!({ "bet": bet, "account": account(&app, &u.id).await? })))
}

async fn recent(State(app): State<Shared>) -> ApiResult<Response> {
    Ok(ok(engine::recent(&app).await?))
}

async fn leaderboard(State(app): State<Shared>, h: HeaderMap) -> ApiResult<Response> {
    let you = user_from(&app, bearer(&h)).await?.map(|u| u.id);
    Ok(ok(engine::leaderboard(&app, you.as_deref()).await?))
}

async fn not_found() -> ApiResult<J> {
    Err(http(404, "Not found."))
}

/* ---------- static files (production) ---------- */

async fn cache_headers(req: Request, next: Next) -> Response {
    let path = req.uri().path();
    if path.starts_with("/api/") {
        return next.run(req).await;
    }
    let immutable = path.starts_with("/assets/");
    let mut res = next.run(req).await;
    let v = if immutable { "public, max-age=31536000, immutable" } else { "no-cache" };
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static(v));
    res
}

async fn dev_only() -> ApiResult<J> {
    Err(http(404, "In development, open the Vite dev server instead."))
}

pub fn router(app: Shared) -> Router {
    let api = Router::new()
        .route("/markets", get(markets))
        .route("/version", get(version))
        .route("/opt", get(opt))
        .route("/desk", get(desk_h))
        .route("/admin/bets", get(admin_bets))
        .route("/candles", get(candles))
        .route("/perp", get(perp))
        .route("/stream", get(stream_h))
        .route("/session", post(session))
        .route("/auth/config", get(auth_config))
        .route("/auth/login", post(auth_login))
        .route("/me", get(me))
        .route("/me/reset", post(me_reset))
        .route("/me/name", post(me_name))
        .route("/bets", post(bets_place))
        .route("/bets/{id}/close", post(bets_close))
        .route("/recent", get(recent))
        .route("/leaderboard", get(leaderboard))
        .fallback(not_found);
    // The app can also be served from another site (alfredz.me/bracket) that calls this API from the browser.
    // Auth is a bearer token, never cookies, so allowing those origins exposes nothing extra.
    let origins: Vec<HeaderValue> = app.cfg.cors_origins.iter().filter_map(|o| o.parse().ok()).collect();
    let api = if origins.is_empty() {
        api
    } else {
        api.layer(
            CorsLayer::new()
                .allow_origin(origins)
                .allow_methods([Method::GET, Method::POST])
                .allow_headers([header::CONTENT_TYPE, header::AUTHORIZATION])
                .max_age(Duration::from_secs(3600)),
        )
    };
    let r = Router::new().nest("/api", api);
    let r = if app.cfg.prod {
        let dist = PathBuf::from(&app.cfg.dist_dir);
        let site = ServeDir::new(&dist).fallback(ServeFile::new(dist.join("index.html")));
        r.fallback_service(site).layer(middleware::from_fn(cache_headers))
    } else {
        r.fallback(dev_only)
    };
    r.with_state(app)
}
