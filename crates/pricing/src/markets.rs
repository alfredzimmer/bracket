//! Assets and practice expiry schedules (port of `shared/markets.ts`).

use serde::Serialize;

use crate::types::{ExpirySeries, PriceSource, Venue};

/// One live price source for a market: the venue and its name for the market there (a Coinbase or Kraken product,
/// a Hyperliquid coin such as `xyz:NVDA`, or a Derive currency).
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Feed {
    pub source: PriceSource,
    pub product: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct AssetConfig {
    pub sym: &'static str,
    pub name: &'static str,
    /// Decimal places shown for prices.
    pub dec: u32,
    /// Annualized volatility, a rough guide used by the model pricer.
    pub vol: f64,
    /// Price sources, best first. Every one is streamed at once; the market takes its price from the first that is
    /// still ticking, so a dropped feed fails over within seconds and fails back when it recovers.
    pub feeds: &'static [Feed],
    /// A typical price, used by tests.
    pub seed: f64,
    /// Venue whose listed options back this asset's expiries.
    pub opt: Option<Venue>,
}

const fn feed(source: PriceSource, product: &'static str) -> Feed {
    Feed { source, product }
}

const fn asset(
    sym: &'static str,
    name: &'static str,
    dec: u32,
    vol: f64,
    feeds: &'static [Feed],
    seed: f64,
) -> AssetConfig {
    AssetConfig { sym, name, dec, vol, feeds, seed, opt: Some(Venue::Derive) }
}

use PriceSource::{Coinbase, Derive, Hyperliquid, Kraken};

/// Every market: the ones Derive lists options for, which price and settle every bet. Crypto streams from Coinbase,
/// with Kraken and Hyperliquid's perps as backups. Stocks, indices and commodities stream from trade.xyz's 24/7 perps
/// on Hyperliquid (HIP-3 dex `xyz`), which track the underlying while its home market is open and trade on their own
/// book when it's closed. Every market's last resort is Derive's own index price, the one its options settle on.
pub const ASSETS: &[AssetConfig] = &[
    asset(
        "BTC",
        "Bitcoin",
        0,
        0.5,
        &[feed(Coinbase, "BTC-USD"), feed(Kraken, "BTC/USD"), feed(Hyperliquid, "BTC"), feed(Derive, "BTC")],
        76000.0,
    ),
    asset(
        "ETH",
        "Ethereum",
        1,
        0.65,
        &[feed(Coinbase, "ETH-USD"), feed(Kraken, "ETH/USD"), feed(Hyperliquid, "ETH"), feed(Derive, "ETH")],
        3400.0,
    ),
    asset("US500", "S&P 500", 1, 0.17, &[feed(Hyperliquid, "xyz:SP500"), feed(Derive, "US500")], 7100.0),
    asset("US100", "Nasdaq 100", 0, 0.21, &[feed(Hyperliquid, "xyz:XYZ100"), feed(Derive, "US100")], 26400.0),
    asset("NVDA", "NVIDIA", 2, 0.5, &[feed(Hyperliquid, "xyz:NVDA"), feed(Derive, "NVDA")], 153.0),
    asset("XAU", "Gold", 1, 0.16, &[feed(Hyperliquid, "xyz:GOLD"), feed(Derive, "XAUT")], 3560.0),
    asset("WTI", "Crude oil", 2, 0.35, &[feed(Hyperliquid, "xyz:CL"), feed(Derive, "WTI")], 81.5),
];

/// Markets that have been delisted. Bets still open on them settle on Derive's published settlement price as usual;
/// nothing new can be placed.
pub const RETIRED: &[&str] = &["SOL", "XRP", "HYPE", "ZEC", "VVV", "LIT", "PUMP"];

impl AssetConfig {
    /// This market's name on `source`, if it streams from there.
    pub fn product(&self, source: PriceSource) -> Option<&'static str> {
        self.feeds.iter().find(|f| f.source == source).map(|f| f.product)
    }
}

/// The options venue backing a market's bets, including delisted markets whose bets are still settling.
pub fn opt_venue(sym: &str) -> Option<Venue> {
    match asset_by_sym(sym) {
        Some(a) => a.opt,
        None => RETIRED.contains(&sym).then_some(Venue::Derive),
    }
}

/// The options venue's name for a market, where it differs from ours (Derive lists gold as XAUT, tokenized gold).
pub fn venue_currency(sym: &str) -> &str {
    match sym {
        "XAU" => "XAUT",
        s => s,
    }
}

pub fn asset_by_sym(sym: &str) -> Option<&'static AssetConfig> {
    ASSETS.iter().find(|a| a.sym == sym)
}

/// Practice series: key, label, chart candle size in seconds. Each settles on a fixed UTC schedule.
pub const SERIES: &[(&str, &str, u32)] =
    &[("1h", "Hourly", 60), ("4h", "4H", 300), ("1d", "Daily", 900), ("1w", "Weekly", 3600), ("1mo", "Monthly", 21600)];

pub fn series() -> Vec<ExpirySeries> {
    SERIES.iter().map(|&(key, label, gran)| ExpirySeries { key: key.into(), label: label.into(), gran }).collect()
}

pub fn is_series(key: &str) -> bool {
    SERIES.iter().any(|&(k, _, _)| k == key)
}

/// Betting on an expiry closes this long before it settles; later bets roll to the next one.
pub const CUTOFF_MS: i64 = 2 * 60_000;

const H: i64 = 3_600_000;
const D: i64 = 24 * H;

/// Days since 1970-01-01 for a proleptic Gregorian date (month 1–12).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// (year, month 0–11, day) for days since 1970-01-01.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m - 1, d)
}

/// JavaScript's `Date.UTC(y, month0, day, hour)`, which rolls overflowing months and days over.
fn date_utc(y: i64, month0: i64, day: i64, hour: i64) -> i64 {
    let y = y + month0.div_euclid(12);
    let m = month0.rem_euclid(12);
    (days_from_civil(y, m + 1, 1) + day - 1) * D + hour * H
}

/// Day of week, 0 = Sunday.
fn weekday(ms: i64) -> i64 {
    (ms.div_euclid(D) + 4).rem_euclid(7)
}

/// 20:00 UTC on the last Friday of a month.
fn last_friday(y: i64, month0: i64) -> i64 {
    let last = date_utc(y, month0 + 1, 0, 20);
    last - (weekday(last) - 5 + 7) % 7 * D
}

/// The next settlement time still open for betting in a practice series, or None for an unknown key.
pub fn next_expiry(key: &str, now: i64) -> Option<i64> {
    let ok = |t: i64| t - now > CUTOFF_MS;
    let every = |period: i64| {
        let mut t = (now + 1 + period - 1).div_euclid(period) * period;
        if !ok(t) {
            t += period;
        }
        t
    };
    let (y, m, d) = civil_from_days(now.div_euclid(D));
    Some(match key {
        "1h" => every(H),
        "4h" => every(4 * H),
        "1d" => every(D),
        "1w" => {
            let delta = (5 - weekday(now) + 7) % 7;
            let mut t = date_utc(y, m, d + delta, 20);
            if !ok(t) {
                t += 7 * D;
            }
            t
        }
        "1mo" => {
            let mut t = last_friday(y, m);
            if !ok(t) {
                t = last_friday(y, m + 1);
            }
            t
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_round_trips() {
        for z in [-800_000, -1, 0, 1, 19_000, 20_433, 2_000_000] {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m + 1, d), z);
        }
        // 2026-12-11 is a Friday.
        assert_eq!(weekday(date_utc(2026, 11, 11, 0)), 5);
        // Day 0 of a month is the last day of the one before.
        assert_eq!(date_utc(2026, 12, 0, 0), date_utc(2026, 11, 31, 0));
    }
}
