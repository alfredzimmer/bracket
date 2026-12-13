//! API and pricing types (port of `shared/types.ts`). Field names serialize in camelCase to match the JSON API.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Candle {
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub t: i64,
    pub o: f64,
    pub h: f64,
    pub l: f64,
    pub c: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub enum Side {
    In,
    Out,
}

impl Side {
    pub fn as_str(self) -> &'static str {
        match self {
            Side::In => "in",
            Side::Out => "out",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub enum BetStatus {
    Open,
    Won,
    Lost,
    Partial,
    Closed,
    Void,
}

/// `Model`: priced by the flat-vol lognormal model (practice expiries). `Opt`: priced off a venue's option marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub enum BetKind {
    Model,
    Opt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub enum Venue {
    Derive,
    Hypercall,
}

impl Venue {
    pub fn as_str(self) -> &'static str {
        match self {
            Venue::Derive => "derive",
            Venue::Hypercall => "hypercall",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub enum PriceSource {
    Coinbase,
    Kraken,
    Hyperliquid,
    /// Derive's index price (the one its options settle on).
    Derive,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Bet {
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub id: i64,
    pub sym: String,
    pub series: String,
    pub side: Side,
    pub lo: f64,
    pub hi: f64,
    pub stake: f64,
    pub mult: f64,
    pub payout: f64,
    pub prob: f64,
    pub spot: f64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub created_at: i64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub expires_at: i64,
    pub status: BetStatus,
    pub settle_price: Option<f64>,
    pub returned: Option<f64>,
    #[cfg_attr(feature = "ts", ts(type = "number | null"))]
    pub closed_at: Option<i64>,
    pub kind: BetKind,
    /// Ramp widths below lo and above hi for options-backed bets (one strike step each); 0 for model bets.
    pub wl: f64,
    pub wh: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Account {
    pub id: String,
    pub name: String,
    /// Email of the Supabase login that owns this account; null while it's anonymous.
    pub email: Option<String>,
    /// Logged in with an admin email (ADMIN_EMAILS): can open the Desk.
    pub admin: bool,
    pub balance: f64,
    pub open: Vec<Bet>,
    pub history: Vec<Bet>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct AssetInfo {
    pub sym: String,
    pub name: String,
    pub dec: u32,
    pub vol: f64,
    pub source: PriceSource,
    pub price: f64,
    pub chg24h: f64,
    pub live: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct PoolInfo {
    pub balance: f64,
    pub liability: f64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct ExpirySeries {
    pub key: String,
    pub label: String,
    pub gran: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct MarketsResponse {
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub server_time: i64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub cutoff_ms: i64,
    pub assets: Vec<AssetInfo>,
    pub series: Vec<ExpirySeries>,
    pub pool: PoolInfo,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct AssetTick {
    pub price: f64,
    pub chg24h: f64,
    pub live: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct PricesEvent {
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub t: i64,
    pub assets: BTreeMap<String, AssetTick>,
    pub pool: PoolInfo,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct LeaderRow {
    /// 1-based place by equity.
    pub rank: u32,
    pub name: String,
    /// Balance plus open bets at fair value.
    pub equity: f64,
    pub pnl: f64,
    pub open_bets: u32,
    /// Every bet ever placed, and how many of the settled ones paid out in full.
    pub bets: u32,
    pub wins: u32,
    pub settled: u32,
    /// Total staked, all time.
    pub volume: f64,
    pub you: bool,
}

/// One expiry of a venue's option chain, reduced to what pricing needs. `call` is the call mark at each strike
/// (from the put mark via put–call parity below the forward).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct OptCurve {
    pub venue: Venue,
    pub sym: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub expiry: i64,
    pub strikes: Vec<f64>,
    pub call: Vec<f64>,
    /// Executable call-equivalent bid / ask at each strike (0 = no quote), and the venue's taker fee per contract.
    pub bid: Vec<f64>,
    pub ask: Vec<f64>,
    pub fee: Vec<f64>,
    pub fwd: f64,
    pub atm_iv: f64,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub updated_at: i64,
}

/// House book for one options-backed series, evaluated on `grid` (see `book_grid`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct OptBook {
    pub grid: Vec<f64>,
    /// What open bets pay at each grid price.
    pub liab: Vec<f64>,
    /// What the shadow hedge pays at each grid price (perps count as qty × price, their entry cost is in `cash`).
    pub hedge: Vec<f64>,
    /// Stakes of open bets minus hedge premiums and fees paid.
    pub cash: f64,
    /// Worst-case loss (see `worst_loss`) above which the shadow hedger acts.
    pub limit: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct OptSeriesInfo {
    pub key: String,
    pub sym: String,
    pub venue: Venue,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub expiry: i64,
    /// False once betting has closed (the settlement TWAP window) or quotes are stale.
    pub open: bool,
    pub curve: OptCurve,
    pub book: OptBook,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct CurvesEvent {
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub t: i64,
    pub series: Vec<OptSeriesInfo>,
}

/// A quote that can't be offered, with the chance it was priced at and a message for the user.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct Rejected {
    pub prob: f64,
    pub reason: String,
}

impl Rejected {
    pub fn new(prob: f64, reason: impl Into<String>) -> Self {
        Self { prob, reason: reason.into() }
    }
}
