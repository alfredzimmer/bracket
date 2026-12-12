//! Bracket's server.
//!
//!   bracket                 run the API (and, with NODE_ENV=production or PROD=1, the built site) on $PORT
//!   bracket report [hours]  print hedge-cost statistics from the samples the server records

// `!(x > 0.0)` is used on purpose: it also rejects NaN from venue data.
#![allow(clippy::neg_cmp_op_on_partial_ord, clippy::too_many_arguments)]

mod api;
mod app;
mod auth;
mod bots;
mod config;
mod db;
mod engine;
mod error;
mod feed;
mod history;
mod options;
mod perp;
mod report;
#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use app::{App, Shared, now_ms};
use config::Config;

fn spawn_loops(app: &Shared) {
    // Prices to every open page twice a second.
    let a = app.clone();
    tokio::spawn(async move {
        let mut iv = tokio::time::interval(Duration::from_millis(500));
        loop {
            iv.tick().await;
            if a.events.receiver_count() == 0 {
                continue;
            }
            match api::snapshot(&a).await {
                Ok(s) => a.emit("prices", &s, None),
                Err(e) => eprintln!("[stream] {e}"),
            }
        }
    });

    // Curves and books every 5 seconds, and soon after any bet changes a book.
    let a = app.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                _ = a.book_changed.notified() => tokio::time::sleep(Duration::from_millis(300)).await,
            }
            if a.events.receiver_count() == 0 {
                continue;
            }
            match api::curves_snapshot(&a).await {
                Ok(s) => a.emit("curves", &s, None),
                Err(e) => eprintln!("[stream] {e}"),
            }
        }
    });

    // Settlement.
    let a = app.clone();
    tokio::spawn(async move {
        let mut iv = tokio::time::interval(Duration::from_millis(500));
        loop {
            iv.tick().await;
            if let Err(e) = engine::settle_due(&a, now_ms()).await {
                eprintln!("[settle] {e}");
            }
        }
    });

    // Requests to our own public URL count as visitors, which keeps a free host from sleeping.
    if app.cfg.prod
        && let Some(base) = app.cfg.keep_alive_url.clone()
    {
        let url = format!("{}/api/markets", base.trim_end_matches('/'));
        println!("[keepalive] pinging {url} every {} min", app.cfg.keep_alive_ms / 60_000);
        let a = app.clone();
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(Duration::from_millis(a.cfg.keep_alive_ms as u64));
            iv.tick().await;
            loop {
                iv.tick().await;
                match a.http.get(&url).timeout(Duration::from_secs(20)).send().await {
                    Ok(r) if !r.status().is_success() => eprintln!("[keepalive] {url}: HTTP {}", r.status()),
                    Err(e) => eprintln!("[keepalive] {url}: {e}"),
                    _ => {}
                }
            }
        });
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
}

#[tokio::main]
async fn main() {
    let cfg = Config::from_env();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("report") {
        let hours = args.get(1).and_then(|h| h.parse::<f64>().ok()).filter(|h| *h > 0.0);
        if let Err(e) = report::run(&cfg, hours).await {
            eprintln!("[report] {e}");
            std::process::exit(1);
        }
        return;
    }

    let app: Shared = match App::new(cfg).await {
        Ok(a) => Arc::new(a),
        Err(e) => {
            eprintln!("[boot] can't open the database (DATABASE_URL): {e}");
            std::process::exit(1);
        }
    };

    println!("[boot] loading price history…");
    feed::start_feeds(&app).await;
    history::start_history(&app);
    if !app.cfg.opt_off {
        println!("[boot] loading option chains…");
        options::chains::start_option_feeds(&app).await;
        options::research::start_research(&app);
        options::hedger::start_hedger(&app);
        bots::start_bots(&app);
    }
    spawn_loops(&app);

    let addr = std::net::SocketAddr::from(([0, 0, 0, 0], app.cfg.port));
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[boot] can't listen on {addr}: {e}");
            std::process::exit(1);
        }
    };
    println!("[boot] Bracket API on http://localhost:{}", app.cfg.port);
    let serve = axum::serve(listener, api::router(app.clone())).with_graceful_shutdown(shutdown_signal());
    if let Err(e) = serve.await {
        eprintln!("[boot] server error: {e}");
    }
    feed::save_sim_state(&app).await;
    history::flush_all(&app).await;
}
