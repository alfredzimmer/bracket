//! Assets and practice expiry schedules (port of `shared/markets.ts`).

use serde::Serialize;

use crate::types::{ExpirySeries, PriceSource, Venue};

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct AssetConfig {
    pub sym: &'static str,
    pub name: &'static str,
    /// Decimal places shown for prices.
    pub dec: u32,
    /// Annualized volatility used to price practice ranges (and to drive simulated feeds).
    pub vol: f64,
    pub source: PriceSource,
    /// Coinbase product id (source Coinbase) or Hyperliquid coin, e.g. `xyz:NVDA` (source Hyperliquid).
    pub product: Option<&'static str>,
    /// Starting price for simulated assets (or fallback if the live feed fails).
    pub seed: f64,
    /// Venue whose listed options back this asset's options-backed expiries.
    pub opt: Option<Venue>,
}

#[allow(clippy::too_many_arguments)]
const fn asset(
    sym: &'static str,
    name: &'static str,
    dec: u32,
    vol: f64,
    source: PriceSource,
    product: &'static str,
    opt: Option<Venue>,
    seed: f64,
) -> AssetConfig {
    AssetConfig { sym, name, dec, vol, source, product: Some(product), seed, opt }
}

const DERIVE: Option<Venue> = Some(Venue::Derive);

/// Every market. Those with `opt` have options-backed expiries priced off that venue's listed options; all of them
/// also have practice expiries. Spot comes from Coinbase or Hyperliquid (main perps, or trade.xyz's 24/7 HIP-3 perps
/// for stocks, indices and commodities, which track the underlying while its home market is open and trade on their
/// own book when it's closed).
pub const ASSETS: &[AssetConfig] = &[
    asset("BTC", "Bitcoin", 0, 0.5, PriceSource::Coinbase, "BTC-USD", DERIVE, 76000.0),
    asset("ETH", "Ethereum", 1, 0.65, PriceSource::Coinbase, "ETH-USD", DERIVE, 3400.0),
    asset("SOL", "Solana", 2, 0.85, PriceSource::Coinbase, "SOL-USD", DERIVE, 170.0),
    asset("XRP", "XRP", 4, 0.8, PriceSource::Hyperliquid, "XRP", DERIVE, 0.78),
    asset("HYPE", "Hyperliquid", 2, 0.9, PriceSource::Hyperliquid, "HYPE", DERIVE, 59.0),
    asset("ZEC", "Zcash", 1, 1.0, PriceSource::Hyperliquid, "ZEC", DERIVE, 720.0),
    asset("VVV", "Venice", 2, 1.1, PriceSource::Hyperliquid, "VVV", DERIVE, 22.0),
    asset("LIT", "Lighter", 3, 1.1, PriceSource::Hyperliquid, "LIT", DERIVE, 1.9),
    asset("PUMP", "Pump.fun", 6, 1.3, PriceSource::Hyperliquid, "PUMP", DERIVE, 0.0024),
    asset("US500", "S&P 500", 1, 0.17, PriceSource::Hyperliquid, "xyz:SP500", DERIVE, 7100.0),
    asset("US100", "Nasdaq 100", 0, 0.21, PriceSource::Hyperliquid, "xyz:XYZ100", DERIVE, 26400.0),
    asset("NVDA", "NVIDIA", 2, 0.5, PriceSource::Hyperliquid, "xyz:NVDA", DERIVE, 153.0),
    asset("XAU", "Gold", 1, 0.16, PriceSource::Hyperliquid, "xyz:GOLD", DERIVE, 3560.0),
    asset("WTI", "Crude oil", 2, 0.35, PriceSource::Hyperliquid, "xyz:CL", DERIVE, 81.5),
    asset("EURUSD", "Euro / Dollar", 4, 0.07, PriceSource::Hyperliquid, "xyz:EUR", None, 1.097),
];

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
