//! Simulated traders, so the house book has flow to watch. BOTS=<count> creates that many paper accounts, each with a
//! trading style and a personality of its own (bias, stake size, pace, favourite markets), and has them bet on the
//! options-backed expiries through the same code path as people. They're tagged in `users.bot_style`, which is how the
//! engine finds them, and each one's style, again after a restart.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::Duration;

use pricing::options::opt_series_key;
use pricing::types::Side;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

use crate::app::{App, Shared, now_ms};
use crate::db::{BetRow, DbResult, bets_sql, cents, usd};
use crate::engine::{self, PlaceInput};
use crate::options::chains::{LiveSeries, live_series};

const YEAR_MS: f64 = 365.0 * 24.0 * 3_600_000.0;
const DAY_MS: i64 = 86_400_000;

/// Trading styles, how many of every 100 bots use each, and what they do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// Tight ranges around the forward on the nearest expiry, small stakes, out again within the hour.
    Scalper,
    /// Anything goes: random expiry, side, width and stake.
    Degen,
    /// Ranges leaning the way the market moved over 24 hours.
    Trend,
    /// Ranges leaning against the last 24 hours' move.
    Fader,
    /// Wide inside ranges that usually win but pay little; big stakes.
    Farmer,
    /// Outside bets: paid if the price breaks out of a band around the forward.
    Breakout,
    /// Narrow ranges far from the forward: long shots with tiny stakes.
    Lotto,
    /// Takes profit at +40% and cuts losses at −60% of the stake.
    Closer,
    /// Only expiries five or more days out; holds to settlement.
    Weekly,
    /// Rare, very large bets on medium-width ranges.
    Whale,
}

const STYLES: [(Style, &str, u32); 10] = [
    (Style::Scalper, "scalper", 16),
    (Style::Degen, "degen", 10),
    (Style::Trend, "trend", 12),
    (Style::Fader, "fader", 10),
    (Style::Farmer, "farmer", 10),
    (Style::Breakout, "breakout", 10),
    (Style::Lotto, "lotto", 10),
    (Style::Closer, "closer", 10),
    (Style::Weekly, "weekly", 8),
    (Style::Whale, "whale", 4),
];

impl Style {
    pub fn name(self) -> &'static str {
        STYLES.iter().find(|s| s.0 == self).map_or("bot", |s| s.1)
    }
    fn parse(s: &str) -> Option<Self> {
        STYLES.iter().find(|x| x.1 == s).map(|x| x.0)
    }
    /// Mean seconds between actions.
    fn pace(self) -> f64 {
        match self {
            Style::Scalper => 90.0,
            Style::Degen => 70.0,
            Style::Closer => 120.0,
            Style::Trend | Style::Fader => 180.0,
            Style::Lotto | Style::Breakout => 240.0,
            Style::Farmer => 300.0,
            Style::Weekly => 600.0,
            Style::Whale => 1500.0,
        }
    }
}

/// The style of the n-th bot: styles in proportion to their weights, interleaved so any count gets a mix.
fn style_for(n: usize) -> Style {
    let total: u32 = STYLES.iter().map(|s| s.2).sum();
    // Spread each style's slots evenly over the cycle, then read the cycle in order.
    let mut slots: Vec<(f64, Style)> = Vec::new();
    for (style, _, w) in STYLES {
        for k in 0..w {
            slots.push(((k as f64 + 0.5) / w as f64, style));
        }
    }
    slots.sort_by(|a, b| a.0.total_cmp(&b.0));
    slots[n % total as usize].1
}

/// What makes one bot different from another of the same style. Derived from its id, so it survives restarts.
struct Bot {
    id: String,
    style: Style,
    /// Lean in σ: positive bets on higher prices.
    bias: f64,
    /// Multiplies the style's stake size.
    size: f64,
    /// Multiplies the style's pace.
    pace: f64,
    /// Markets it trades.
    syms: Vec<&'static str>,
    next_at: i64,
    rng: StdRng,
}

impl Bot {
    fn new(id: String, style: Style, opt_syms: &[&'static str], now: i64) -> Self {
        let mut h = DefaultHasher::new();
        id.hash(&mut h);
        let mut rng = StdRng::seed_from_u64(h.finish());
        let bias = rng.random_range(-0.4..0.4);
        let size = rng.random_range(0.6..1.6);
        let pace = rng.random_range(0.7..1.4);
        // Most trade one or two markets; some trade them all.
        let mut syms: Vec<&'static str> = opt_syms.iter().copied().filter(|_| rng.random_bool(0.45)).collect();
        if syms.is_empty() {
            syms.push(opt_syms[rng.random_range(0..opt_syms.len())]);
        }
        // First move somewhere in the next two minutes, so a restart doesn't fire every bot at once.
        let next_at = now + rng.random_range(2_000..120_000);
        Self { id, style, bias, size, pace, syms, next_at, rng }
    }

    fn schedule(&mut self, now: i64) {
        // Exponential gaps: a Poisson stream of actions at the bot's pace.
        let mean = self.style.pace() * self.pace * 1000.0;
        let u: f64 = self.rng.random_range(1e-6..1.0);
        self.next_at = now + (-u.ln() * mean).clamp(5_000.0, mean * 6.0) as i64;
    }
}

/// Creates bot accounts until there are `n`, and returns all of them.
async fn ensure_bots(app: &App, n: usize) -> DbResult<Vec<(String, String)>> {
    let mut have: Vec<(String, String)> =
        sqlx::query_as("SELECT id, bot_style FROM users WHERE bot_style IS NOT NULL ORDER BY created_at, id")
            .fetch_all(&app.db.pool)
            .await?;
    let now = now_ms();
    for i in have.len()..n {
        let style = style_for(i);
        let id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO users (id, token, name, balance, created_at, bot_style) VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(&id)
        .bind(format!("bot-{}", uuid::Uuid::new_v4().simple()))
        // Named like a person's default account, so nobody can tell bots apart or read their style.
        .bind(format!("trader-{}", &uuid::Uuid::new_v4().simple().to_string()[..4]))
        .bind(cents(app.cfg.start_balance))
        .bind(now + i as i64)
        .bind(style.name())
        .execute(&app.db.pool)
        .await?;
        have.push((id, style.name().to_string()));
    }
    Ok(have)
}

#[derive(Default)]
struct Tally {
    placed: u64,
    closed: u64,
    rejected: u64,
    resets: u64,
    /// Why bets were refused, with counts, for the periodic report.
    reasons: std::collections::HashMap<String, u64>,
}

impl Tally {
    fn reject(&mut self, why: String) {
        self.rejected += 1;
        // Numbers vary per bet ("now pays 2.31×"); keep the reason's words so they group.
        let key: String = why.chars().filter(|c| !c.is_ascii_digit()).take(80).collect();
        *self.reasons.entry(key).or_default() += 1;
    }
}

/// One bet in the bot's style, or None when nothing suits it right now.
fn plan_bet(app: &App, bot: &mut Bot, series: &[LiveSeries], balance: f64, now: i64) -> Option<PlaceInput> {
    let r = &mut bot.rng;
    let mine: Vec<&LiveSeries> = series.iter().filter(|s| s.open && bot.syms.contains(&s.sym.as_str())).collect();
    let days = |s: &LiveSeries| (s.expiry - now) as f64 / DAY_MS as f64;
    let pick = |want: &dyn Fn(&LiveSeries) -> bool, r: &mut StdRng| {
        let c: Vec<&&LiveSeries> = mine.iter().filter(|s| want(s)).collect();
        (!c.is_empty()).then(|| *c[r.random_range(0..c.len())])
    };
    let s: &LiveSeries = match bot.style {
        Style::Scalper => mine.iter().min_by_key(|s| s.expiry).copied()?,
        Style::Weekly => pick(&|s| days(s) >= 5.0, r)?,
        Style::Whale | Style::Farmer => pick(&|s| (1.0..=10.0).contains(&days(s)), r).or_else(|| pick(&|_| true, r))?,
        Style::Lotto => pick(&|s| days(s) >= 1.0, r).or_else(|| pick(&|_| true, r))?,
        _ => pick(&|s| days(s) <= 7.0, r).or_else(|| pick(&|_| true, r))?,
    };
    let c = &s.curve;
    let years = ((s.expiry - now) as f64 / YEAR_MS).max(1e-4);
    let sd = c.fwd * c.atm_iv.max(0.05) * years.sqrt();
    let chg = app.market(&s.sym).map_or(0.0, |m| m.change_24h(now));
    let trend = chg.signum() * (chg.abs() * 40.0).min(1.0); // a 2.5% day is a full lean

    // (center offset in σ, half-width in σ, side, stake as a fraction of balance)
    let (center, half, side, frac) = match bot.style {
        Style::Scalper => (bot.bias * 0.3, r.random_range(0.2..0.45), Side::In, r.random_range(0.01..0.025)),
        Style::Degen => (
            r.random_range(-1.5..1.5),
            r.random_range(0.1..1.5),
            if r.random_bool(0.3) { Side::Out } else { Side::In },
            r.random_range(0.005..0.08),
        ),
        Style::Trend => (
            trend * r.random_range(0.4..1.0) + bot.bias * 0.3,
            r.random_range(0.35..0.7),
            Side::In,
            r.random_range(0.02..0.04),
        ),
        Style::Fader => (
            -trend * r.random_range(0.4..1.0) + bot.bias * 0.3,
            r.random_range(0.35..0.7),
            Side::In,
            r.random_range(0.02..0.04),
        ),
        Style::Farmer => (bot.bias * 0.2, r.random_range(1.2..2.0), Side::In, r.random_range(0.05..0.1)),
        Style::Breakout => (bot.bias * 0.3, r.random_range(0.5..1.0), Side::Out, r.random_range(0.02..0.04)),
        Style::Lotto => {
            let dir = if r.random_bool(0.5 + bot.bias.clamp(-0.3, 0.3)) { 1.0 } else { -1.0 };
            (dir * r.random_range(1.2..2.4), r.random_range(0.1..0.2), Side::In, r.random_range(0.004..0.01))
        }
        Style::Closer => (bot.bias * 0.4, r.random_range(0.3..0.6), Side::In, r.random_range(0.02..0.05)),
        Style::Weekly => (bot.bias * 0.5, r.random_range(0.5..0.9), Side::In, r.random_range(0.03..0.06)),
        Style::Whale => (bot.bias * 0.4, r.random_range(0.6..1.0), Side::In, r.random_range(0.12..0.25)),
    };
    // Edges on listed strikes, like the ticket snaps them: soft-edged ranges need them there.
    let (lo, hi) =
        pricing::options::snap_to_strikes(&c.strikes, c.fwd + (center - half) * sd, c.fwd + (center + half) * sd)?;
    let stake = ((balance * frac * bot.size).min(balance) * 100.0).floor() / 100.0;
    if stake < 1.0 {
        return None;
    }
    Some(PlaceInput { sym: s.sym.clone(), series: opt_series_key(s.expiry), side, lo, hi, stake, min_mult: None })
}

/// Bets the bot wants out of now: scalpers after 20–60 minutes, closers at their profit target or stop.
fn to_close(app: &App, bot: &mut Bot, open: &[BetRow], now: i64) -> Vec<i64> {
    open.iter()
        .filter(|b| b.expires_at - now > app.cfg.opt_cutoff_ms + 60_000)
        .filter(|b| match bot.style {
            Style::Scalper => now - b.created_at > bot.rng.random_range(20..60) * 60_000,
            Style::Closer => {
                let value = b.payout as f64 * engine::live_win_prob(app, b, now);
                value >= b.stake as f64 * 1.4 || value <= b.stake as f64 * 0.4
            }
            Style::Degen => bot.rng.random_bool(0.05),
            _ => false,
        })
        .map(|b| b.id)
        .collect()
}

async fn act(app: &App, bot: &mut Bot, series: &[LiveSeries], tally: &mut Tally) -> DbResult<()> {
    let now = now_ms();
    let open: Vec<BetRow> =
        sqlx::query_as(&bets_sql("user_id = $1 AND status = 'open'")).bind(&bot.id).fetch_all(&app.db.pool).await?;
    for id in to_close(app, bot, &open, now) {
        match engine::close_bet(app, &bot.id, id, None).await {
            Ok(_) => tally.closed += 1,
            Err(e) => tally.reject(format!("close: {e}")),
        }
    }
    let balance: i64 =
        sqlx::query_scalar("SELECT balance FROM users WHERE id = $1").bind(&bot.id).fetch_one(&app.db.pool).await?;
    // Broke with nothing riding: start over, like a person pressing Reset.
    if balance < cents(app.cfg.start_balance * 0.03) && open.is_empty() {
        let _ = engine::reset_account(app, &bot.id).await;
        tally.resets += 1;
        return Ok(());
    }
    // A cap on how many bets one bot keeps open, so a few accounts don't become the whole book.
    if open.len() >= 12 {
        return Ok(());
    }
    let Some(mut inp) = plan_bet(app, bot, series, usd(balance), now) else { return Ok(()) };
    let mut why = String::new();
    for _ in 0..2 {
        match engine::place_bet(app, &bot.id, &inp).await {
            Ok(_) => {
                tally.placed += 1;
                app.book_changed.notify_one();
                return Ok(());
            }
            // Over the per-bet payout cap: try once more at half the size.
            Err(e) if e.to_string().contains("capped") && inp.stake >= 2.0 => inp.stake = (inp.stake / 2.0).floor(),
            Err(e) => {
                why = e.to_string();
                break;
            }
        }
    }
    tally.reject(format!("{}: {why}", bot.style.name()));
    Ok(())
}

pub fn start_bots(app: &Shared) {
    let n = app.cfg.bots;
    if n == 0 {
        return;
    }
    let app = app.clone();
    tokio::spawn(async move {
        let opt_syms: Vec<&'static str> =
            pricing::markets::ASSETS.iter().filter(|a| a.opt.is_some()).map(|a| a.sym).collect();
        if opt_syms.is_empty() {
            return;
        }
        let rows = match ensure_bots(&app, n).await {
            Ok(r) => r,
            Err(e) => return eprintln!("[bots] couldn't create bot accounts: {e}"),
        };
        let now = now_ms();
        let mut bots: Vec<Bot> = rows
            .into_iter()
            .take(n)
            .filter_map(|(id, style)| Some(Bot::new(id, Style::parse(&style)?, &opt_syms, now)))
            .collect();
        println!("[bots] {} simulated traders running", bots.len());
        let mut tally = Tally::default();
        // First report after 3 minutes, then every 10.
        let mut last_report = now - 7 * 60_000;
        let mut iv = tokio::time::interval(Duration::from_secs(1));
        loop {
            iv.tick().await;
            let now = now_ms();
            let series = live_series(&app, now);
            if series.iter().any(|s| s.open) {
                for bot in bots.iter_mut().filter(|b| b.next_at <= now) {
                    if let Err(e) = act(&app, bot, &series, &mut tally).await {
                        eprintln!("[bots] {}: {e}", bot.style.name());
                    }
                    bot.schedule(now);
                }
            }
            if now - last_report >= 10 * 60_000 {
                println!(
                    "[bots] last 10 min: {} placed, {} closed early, {} rejected, {} reset",
                    tally.placed, tally.closed, tally.rejected, tally.resets
                );
                let mut top: Vec<_> = tally.reasons.iter().collect();
                top.sort_by(|a, b| b.1.cmp(a.1));
                for (why, n) in top.into_iter().take(4) {
                    println!("[bots]   {n}× {why}");
                }
                tally = Tally::default();
                last_report = now;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bot_ranges_snap_to_listed_strikes() {
        use pricing::options::{range_shape, snap_to_strikes};
        let ks = [44_000.0, 46_000.0, 47_000.0, 47_500.0, 48_000.0, 49_000.0, 52_000.0];
        // Nearest strikes, and always a strike beyond each edge so the range has its ramps.
        assert_eq!(snap_to_strikes(&ks, 47_420.0, 48_300.0), Some((47_500.0, 48_000.0)));
        assert_eq!(snap_to_strikes(&ks, 30_000.0, 90_000.0), Some((46_000.0, 49_000.0)));
        assert_eq!(snap_to_strikes(&ks, 47_700.0, 47_710.0), Some((47_500.0, 48_000.0)));
        for (l, h) in [(40_000.0, 41_000.0), (60_000.0, 61_000.0), (47_000.0, 47_000.0)] {
            let (lo, hi) = snap_to_strikes(&ks, l, h).unwrap();
            assert!(range_shape(&ks, lo, hi).is_some(), "{l}–{h} → {lo}–{hi}");
        }
        assert_eq!(snap_to_strikes(&ks[..3], 1.0, 2.0), None);
    }

    #[test]
    fn styles_mix_in_proportion() {
        let mut counts = std::collections::HashMap::new();
        for i in 0..100 {
            *counts.entry(style_for(i).name()).or_insert(0) += 1;
        }
        for (_, name, w) in STYLES {
            assert_eq!(counts[name], w, "{name}");
        }
        // Any small count still gets a spread of styles.
        let first: std::collections::HashSet<_> = (0..10).map(|i| style_for(i).name()).collect();
        assert!(first.len() >= 6, "{first:?}");
    }
}
