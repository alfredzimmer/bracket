//! `bracket report [hours]`: what hedging range bets costs on each venue, from the samples the server records.

use crate::app::now_ms;
use crate::config::Config;
use crate::db::Db;
use crate::options::research::spread_summary;

pub async fn run(cfg: &Config, hours: Option<f64>) -> crate::db::DbResult<()> {
    let hours = hours.unwrap_or(cfg.sample_keep_days * 24.0);
    let db = Db::connect(cfg).await?;
    let rows = spread_summary(&mut *db.conn().await?, now_ms() - (hours * 3_600_000.0) as i64).await?;
    if rows.is_empty() {
        println!("No samples yet. Run the server and wait for the first sample.");
        return Ok(());
    }
    let p = |v: Option<f64>| v.map_or("—".to_string(), |v| format!("{:.1}%", v * 100.0));
    println!("Hedge cost over the last {hours}h. Markups and fees are relative to the condor's mark value.");
    println!("Buy = buying the condor (after selling \"inside\" bets); sell = selling it (after \"outside\" bets).\n");
    println!(
        "{:<10} {:<5} {:<7} {:<12} {:<11} {:>5} {:>10} {:>6} {:>7} {:>7} {:>7}",
        "venue", "sym", "tenor", "range", "quotes", "n", "executable", "mark", "buy", "sell", "fees"
    );
    for r in &rows {
        println!(
            "{:<10} {:<5} {:<7} {:<12} {:<11} {:>5} {:>10} {:>6.3} {:>7} {:>7} {:>7}",
            r.venue,
            r.sym,
            r.tenor,
            r.shape,
            r.quote_kind,
            r.n,
            p(Some(r.executable)),
            r.mark,
            p(r.buy_markup),
            p(r.sell_markup),
            p(Some(r.fee))
        );
    }
    // Go/no-go from PLAN-hedged.md: is a 2–7 day net hedge within ~10% over mark (spread + fees)?
    let mut cost: Vec<f64> = rows
        .iter()
        .filter(|r| r.venue == "derive" && (r.tenor == "1–3d" || r.tenor == "3–7d"))
        .filter_map(|r| Some((r.buy_markup? + r.sell_markup?) / 2.0 + r.fee))
        .collect();
    if !cost.is_empty() {
        cost.sort_by(f64::total_cmp);
        let med = cost[cost.len() / 2];
        let verdict =
            if med <= 0.1 { "PASS" } else { "FAIL — hedge only the net residual, as a maker, or quote wider" };
        println!(
            "\nDerive, 2–7 day ranges: median taker cost (spread + fees) ≈ {}. Gate (≤ 10%): {verdict}.",
            p(Some(med))
        );
    }
    Ok(())
}
