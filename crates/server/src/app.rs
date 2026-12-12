//! State shared by the HTTP handlers and the background loops.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::broadcast;

use crate::config::Config;
use crate::db::Db;
use crate::feed::Market;
use crate::options::chains::Chains;

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// A server-sent event. `user` limits it to that user's streams.
#[derive(Clone, Debug)]
pub struct Event {
    pub name: &'static str,
    pub data: Arc<str>,
    pub user: Option<String>,
}

pub struct App {
    pub cfg: Config,
    pub db: Db,
    /// One per asset in `pricing::markets::ASSETS`, in that order.
    pub markets: Vec<Arc<Market>>,
    pub chains: Chains,
    pub events: broadcast::Sender<Event>,
    pub http: reqwest::Client,
    /// Set when a bet changes an options-backed book, so curves go out soon instead of on the next 5-second tick.
    pub book_changed: tokio::sync::Notify,
    pub settler: crate::engine::Settler,
}

pub type Shared = Arc<App>;

impl App {
    pub async fn new(cfg: Config) -> crate::db::DbResult<Self> {
        let db = Db::connect(&cfg).await?;
        let markets = pricing::markets::ASSETS.iter().map(|a| Arc::new(Market::new(a))).collect();
        let (events, _) = broadcast::channel(256);
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent("bracket/0.1")
            .build()
            .expect("HTTP client");
        Ok(Self {
            cfg,
            db,
            markets,
            chains: Chains::default(),
            events,
            http,
            book_changed: Default::default(),
            settler: Default::default(),
        })
    }

    pub fn market(&self, sym: &str) -> Option<&Arc<Market>> {
        self.markets.iter().find(|m| m.cfg.sym == sym)
    }

    pub fn emit(&self, name: &'static str, data: &impl serde::Serialize, user: Option<String>) {
        if self.events.receiver_count() == 0 {
            return;
        }
        if let Ok(s) = serde_json::to_string(data) {
            let _ = self.events.send(Event { name, data: s.into(), user });
        }
    }

    /// Tells a user's open pages to refresh their account.
    pub fn notify_account(&self, user_id: &str) {
        self.emit("account", &serde_json::json!({ "t": now_ms() }), Some(user_id.to_string()));
    }
}

/// Small helper for "log a warning once per key until it recovers".
#[derive(Default)]
pub struct WarnOnce(std::sync::Mutex<HashMap<String, ()>>);

impl WarnOnce {
    pub fn warn(&self, key: &str, msg: impl std::fmt::Display) {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if m.insert(key.to_string(), ()).is_none() {
            eprintln!("[options] {key}: {msg}");
        }
    }
    pub fn ok(&self, key: &str) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(key);
    }
}
