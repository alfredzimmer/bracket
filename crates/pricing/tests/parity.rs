//! Checks the Rust pricing against what the TypeScript in `shared/` returned for the same inputs.
//! Regenerate the fixtures with `node scripts/parity-fixtures.ts`.

use pricing::markets::next_expiry;
use pricing::model::{self, QuoteInput};
use pricing::options::{self as o, Condor, ImpliedCdf, Leg};
use pricing::types::{OptBook, OptCurve, Rejected, Side};
use serde_json::Value;

const TOL: f64 = 1e-9;

fn fixtures() -> Value {
    let raw = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/parity.json")).unwrap();
    serde_json::from_str(&raw).unwrap()
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("expected a number, got {v}"))
}

fn close(what: &str, got: f64, want: f64) {
    let err = (got - want).abs();
    assert!(
        err <= TOL * want.abs().max(1.0) || (got.is_nan() && want.is_nan()),
        "{what}: rust {got} vs ts {want} (diff {err:e})"
    );
}

fn close_opt(what: &str, got: Option<f64>, want: &Value) {
    match (got, want.is_null()) {
        (None, true) => {}
        (Some(g), false) => close(what, g, f(want)),
        _ => panic!("{what}: rust {got:?} vs ts {want}"),
    }
}

fn close_vec(what: &str, got: &[f64], want: &Value) {
    let want = want.as_array().unwrap();
    assert_eq!(got.len(), want.len(), "{what}: length");
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        close(&format!("{what}[{i}]"), *g, f(w));
    }
}

fn close_condor(what: &str, got: Option<Condor>, want: &Value) {
    match got {
        None => assert!(want.is_null(), "{what}: rust None vs ts {want}"),
        Some(k) => close_vec(what, &k, want),
    }
}

fn close_legs(what: &str, got: &[Leg], want: &Value) {
    let want = want.as_array().unwrap();
    assert_eq!(got.len(), want.len(), "{what}: leg count");
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        close(&format!("{what}[{i}].k"), g.k, f(&w["k"]));
        close(&format!("{what}[{i}].q"), g.q, f(&w["q"]));
    }
}

/// Compares a Rust quote result with a TypeScript `{ ok, prob, … }` / `{ ok: false, prob, reason }` object.
fn check_quote<T>(what: &str, got: &Result<T, Rejected>, want: &Value, ok: impl FnOnce(&T, &Value)) {
    match got {
        Ok(q) => {
            assert_eq!(want["ok"], true, "{what}: rust accepted, ts rejected with {:?}", want["reason"]);
            ok(q, want);
        }
        Err(r) => {
            assert_eq!(want["ok"], false, "{what}: rust rejected ({}), ts accepted", r.reason);
            assert_eq!(r.reason, want["reason"].as_str().unwrap(), "{what}: reason");
            close(&format!("{what}.prob"), r.prob, f(&want["prob"]));
        }
    }
}

fn side(v: &Value) -> Side {
    serde_json::from_value(v.clone()).unwrap()
}

#[test]
fn options_match_typescript() {
    let fx = fixtures();
    for (ci, c) in fx["curves"].as_array().unwrap().iter().enumerate() {
        let curve: OptCurve = serde_json::from_value(c["curve"].clone()).unwrap();
        let book: Option<OptBook> = serde_json::from_value(c["book"].clone()).unwrap();
        let book = book.as_ref();
        let at = |s: &str| format!("curve {ci} {s}");

        close_vec(&at("bookGrid"), &o::book_grid(&curve.strikes), &c["bookGrid"]);
        if let Some(b) = book {
            close_opt(&at("worstLoss"), Some(o::book_worst_loss(b)), &c["worstLoss"]);
        }
        let dens = o::implied_density(&curve);
        let want = c["impliedDensity"].as_array().unwrap();
        assert_eq!(dens.len(), want.len());
        for (d, w) in dens.iter().zip(want) {
            close(&at("impliedDensity.k"), d.k, f(&w["k"]));
            close(&at("impliedDensity.f"), d.f, f(&w["f"]));
        }
        let cdf = ImpliedCdf::new(&curve);
        for p in c["cdf"].as_array().unwrap() {
            close(&at("probBelow"), cdf.at(f(&p["p"])), f(&p["at"]));
            close(&at("density"), cdf.slope(f(&p["p"])), f(&p["slope"]));
        }
        for s in c["strikesNear"].as_array().unwrap() {
            close(&at("nearestStrike"), o::nearest_strike(&curve.strikes, f(&s["v"])), f(&s["nearest"]));
            let n = s["n"].as_i64().unwrap();
            close(&at("stepStrike"), o::step_strike(&curve.strikes, f(&s["v"]), n), f(&s["step"]));
        }

        for (ri, r) in c["ranges"].as_array().unwrap().iter().enumerate() {
            let at = |s: &str| format!("curve {ci} range {ri} {s}");
            let (sd, lo, hi, stake) = (side(&r["side"]), f(&r["lo"]), f(&r["hi"]), f(&r["stake"]));

            let shape = o::range_shape(&curve.strikes, lo, hi);
            match &shape {
                None => assert!(r["shape"].is_null(), "{}", at("shape")),
                Some(s) => {
                    close(&at("shape.wl"), s.wl, f(&r["shape"]["wl"]));
                    close(&at("shape.wh"), s.wh, f(&r["shape"]["wh"]));
                    close_legs(&at("shape.legs"), &s.legs, &r["shape"]["legs"]);
                    close(&at("rangeValue"), o::range_value(&curve, s, sd), f(&r["rangeValue"]));
                    close_opt(&at("hedgePrice"), o::hedge_price(&curve, s, sd), &r["hedgePrice"]);
                    close_opt(&at("unwindValue"), o::unwind_value(&curve, s, sd), &r["unwindValue"]);
                }
            }
            close(
                &at("sideFraction"),
                o::side_fraction(
                    sd,
                    lo,
                    hi,
                    shape.as_ref().map_or(0.0, |s| s.wl),
                    shape.as_ref().map_or(0.0, |s| s.wh),
                    f(&r["s"]),
                ),
                f(&r["sideFraction"]),
            );

            check_quote(&at("optQuote"), &o::opt_quote(&curve, book, sd, lo, hi, stake), &r["optQuote"], |q, w| {
                close(&at("optQuote.prob"), q.prob, f(&w["prob"]));
                close(&at("optQuote.mult"), q.mult, f(&w["mult"]));
                close(&at("optQuote.mid"), q.mid, f(&w["mid"]));
                close(&at("optQuote.hedgeCost"), q.hedge_cost, f(&w["hedgeCost"]));
                close(&at("optQuote.skew"), q.skew, f(&w["skew"]));
            });
            close_opt(&at("optMarkValue"), o::opt_mark_value(&curve, sd, lo, hi, 1234.5), &r["optMarkValue"]);

            let check_rq = |what: &str, got: &Result<o::RangeQuote, Rejected>, want: &Value| {
                check_quote(&at(what), got, want, |q: &o::RangeQuote, w| {
                    close(&at("rangeQuote.prob"), q.prob, f(&w["prob"]));
                    close(&at("rangeQuote.mult"), q.mult, f(&w["mult"]));
                    close(&at("rangeQuote.skew"), q.skew, f(&w["skew"]));
                    close_condor(&at("rangeQuote.hedge"), q.hedge, &w["hedge"]);
                    close_opt(&at("rangeQuote.hedgeCost"), q.hedge_cost, &w["hedgeCost"]);
                });
            };
            check_rq("rangeQuote", &o::range_quote(&curve, book, sd, lo, hi, stake), &r["rangeQuote"]);
            check_rq("rangeQuoteNoBook", &o::range_quote(&curve, None, sd, lo, hi, stake), &r["rangeQuoteNoBook"]);

            let inside = o::in_range_of_strikes(&curve, lo, hi);
            assert_eq!(inside, r["inRangeOfStrikes"].as_bool().unwrap(), "{}", at("inRangeOfStrikes"));
            if inside {
                close(&at("rangeFair"), o::range_fair(&curve, sd, lo, hi), f(&r["rangeFair"]));
                close(&at("rangeMarkValue"), o::range_mark_value(&curve, sd, lo, hi, 987.25), f(&r["rangeMarkValue"]));
            }
            close_opt(
                &at("standaloneHedgeCost"),
                o::standalone_hedge_cost(&curve, sd, lo, hi),
                &r["standaloneHedgeCost"],
            );
            close_condor(&at("outerCondor"), o::outer_condor(&curve.strikes, lo, hi), &r["outerCondor"]);
            close_condor(&at("innerCondor"), o::inner_condor(&curve.strikes, lo, hi), &r["innerCondor"]);
            close_vec(&at("edgePoints"), &o::edge_points(lo, hi), &r["edgePoints"]);
        }
    }
}

#[test]
fn skew_and_condors_match_typescript() {
    let fx = fixtures();
    for s in fx["skew"].as_array().unwrap() {
        close("skewFactor", o::skew_factor(f(&s["before"]), f(&s["after"]), f(&s["limit"])), f(&s["v"]));
    }
    for c in fx["condors"].as_array().unwrap() {
        let k: Condor = serde_json::from_value(c["k"].clone()).unwrap();
        close_legs("condorLegs", &o::condor_legs(k), &c["legs"]);
    }
}

#[test]
fn model_matches_typescript() {
    let fx = fixtures();
    for (i, m) in fx["model"].as_array().unwrap().iter().enumerate() {
        let at = |s: &str| format!("model {i} {s}");
        let (sd, spot, vol, ms, lo, hi, k) =
            (side(&m["side"]), f(&m["spot"]), f(&m["vol"]), f(&m["msLeft"]), f(&m["lo"]), f(&m["hi"]), f(&m["k"]));
        let s = model::sigma(vol, ms);
        close(&at("sigma"), s, f(&m["sigma"]));
        close(&at("probBelow"), model::prob_below(spot, k, s), f(&m["probBelow"]));
        close(&at("density"), model::density(spot, k, s), f(&m["density"]));
        close(&at("winProb"), model::win_prob(sd, spot, lo, hi, s), f(&m["winProb"]));
        close(&at("ladderStep"), model::ladder_step(spot, vol, ms), f(&m["ladderStep"]));
        let q = model::quote(QuoteInput { side: sd, spot, vol, ms_left: ms, lo, hi });
        check_quote(&at("quote"), &q, &m["quote"], |q, w| {
            close(&at("quote.prob"), q.prob, f(&w["prob"]));
            close(&at("quote.mult"), q.mult, f(&w["mult"]));
        });
    }
    for n in fx["normCdf"].as_array().unwrap() {
        close("normCdf", model::norm_cdf(f(&n["z"])), f(&n["v"]));
    }
    for n in fx["niceStep"].as_array().unwrap() {
        close("niceStep", model::nice_step(f(&n["x"])), f(&n["v"]));
    }
}

#[test]
fn expiries_match_typescript() {
    let fx = fixtures();
    for e in fx["expiries"].as_array().unwrap() {
        let (key, now) = (e["key"].as_str().unwrap(), e["now"].as_i64().unwrap());
        assert_eq!(next_expiry(key, now), e["v"].as_i64(), "nextExpiry({key}, {now})");
    }
    assert_eq!(next_expiry("2h", 0), None);
}
