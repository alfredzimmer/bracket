// Records what the TypeScript pricing (shared/) returns for many generated inputs, so the Rust port
// (crates/pricing) can be checked against it. Deterministic: same seed, same file.
//   node scripts/parity-fixtures.ts   →   crates/pricing/tests/fixtures/parity.json
import { writeFileSync } from 'node:fs';
import { nextExpiry, SERIES } from '../shared/markets.ts';
import * as O from '../shared/options.ts';
import * as P from '../shared/pricing.ts';
import type { OptBook, OptCurve, Side } from '../shared/types.ts';

let seed = 0x5eed1234;
function rand(): number {
  seed |= 0; seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
}
const between = (a: number, b: number) => a + (b - a) * rand();
const int = (a: number, b: number) => Math.floor(between(a, b + 1));
const pick = <T>(xs: readonly T[]): T => xs[Math.floor(rand() * xs.length)];
const side = (): Side => (rand() < 0.5 ? 'in' : 'out');

/** Black-Scholes undiscounted call on the forward. */
function bsCall(f: number, k: number, vol: number, t: number): number {
  const s = vol * Math.sqrt(t);
  const d1 = (Math.log(f / k) + 0.5 * s * s) / s;
  return f * P.normCdf(d1) - k * P.normCdf(d1 - s);
}

const ASSETS = [
  { sym: 'BTC', fwd: [60_000, 120_000], steps: [500, 1000, 2000] },
  { sym: 'ETH', fwd: [2_000, 5_000], steps: [25, 50, 100] },
  { sym: 'SOL', fwd: [100, 250], steps: [2.5, 5] },
] as const;

function makeCurve(): OptCurve {
  const a = pick(ASSETS);
  const fwd = between(a.fwd[0], a.fwd[1]);
  const step = pick(a.steps);
  const years = between(0.05, 30) / 365;
  const atmIv = between(0.3, 1.0);
  const n = int(6, 40);
  const centre = Math.round(fwd / step) * step;
  // Listed strikes: regular near the forward, doubling the step further out (as venues list them).
  const strikes = new Set<number>([centre]);
  let up = centre, down = centre, gap = step;
  for (let i = 0; strikes.size < n; i++) {
    if (i > 0 && i % 6 === 0) gap *= 2;
    up += gap; down -= gap;
    strikes.add(up);
    if (down > 0) strikes.add(down);
  }
  const ks = [...strikes].sort((x, y) => x - y);
  const noisy = rand() < 0.2;
  const call = ks.map(k => {
    const smile = atmIv * (1 + 0.4 * Math.log(k / fwd) ** 2 - 0.1 * Math.log(k / fwd));
    const c = bsCall(fwd, k, smile, years);
    return Math.max(0, noisy ? c * (1 + between(-0.03, 0.03)) : c);
  });
  const bid: number[] = [], ask: number[] = [], fee: number[] = [];
  for (const c of call) {
    const half = c * between(0.005, 0.08) + fwd * between(0, 0.0004);
    bid.push(rand() < 0.07 ? 0 : Math.max(0, c - half));
    ask.push(rand() < 0.07 ? 0 : c + half);
    fee.push(Math.min(fwd * 0.0003, c * 0.125 + 0.1));
  }
  return { venue: rand() < 0.85 ? 'derive' : 'hypercall', sym: a.sym, expiry: 1_765_440_000_000 + int(0, 60) * 86_400_000,
    strikes: ks, call, bid, ask, fee, fwd, atmIv, updatedAt: 1_765_400_000_000 };
}

function makeBook(c: OptCurve): OptBook | undefined {
  if (rand() < 0.35) return undefined;
  const grid = O.bookGrid(c.strikes);
  const liab = grid.map(() => 0), hedge = grid.map(() => 0);
  let cash = 0;
  for (let b = int(0, 8); b > 0; b--) {
    const i = int(1, c.strikes.length - 3), j = int(i + 1, c.strikes.length - 2);
    const stake = between(10, 3000), payout = stake * between(1.2, 8);
    const hard = rand() < 0.5;
    const wl = hard ? 0 : c.strikes[i] - c.strikes[i - 1], wh = hard ? 0 : c.strikes[j + 1] - c.strikes[j];
    O.betLiability(grid, side(), c.strikes[i], c.strikes[j], wl, wh, payout).forEach((v, g) => (liab[g] += v));
    cash += stake;
  }
  if (rand() < 0.5) {
    const k = O.outerCondor(c.strikes, c.strikes[1], c.strikes[c.strikes.length - 2]);
    const qty = between(-5000, 5000);
    if (k) grid.forEach((s, g) => (hedge[g] += qty * O.inFraction(k[1], k[2], k[1] - k[0], k[3] - k[2], s)));
    cash -= qty * 0.3;
  }
  return { grid, liab, hedge, cash, limit: pick([2000, 10000, 50000]) };
}

/** Ranges to try: listed-strike pairs, arbitrary prices, and some broken ones. */
function makeRanges(c: OptCurve): [Side, number, number, number][] {
  const ks = c.strikes, out: [Side, number, number, number][] = [];
  const lo0 = ks[0] * 0.9, hi0 = ks.at(-1)! * 1.1;
  for (let r = 0; r < 24; r++) {
    let lo: number, hi: number;
    const kind = rand();
    if (kind < 0.4) { const i = int(0, ks.length - 1); lo = ks[i]; hi = ks[int(i, ks.length - 1)]; }
    else if (kind < 0.9) { lo = between(lo0, hi0); hi = lo + between(0, (hi0 - lo0) / 2); }
    else { hi = between(lo0, hi0); lo = hi + between(0, 100); }
    out.push([side(), lo, hi, pick([0, 1, between(1, 5000), 25_000])]);
  }
  return out;
}

const curves = [];
for (let n = 0; n < 50; n++) {
  const curve = makeCurve();
  const book = makeBook(curve);
  const pts = Array.from({ length: 30 }, () => between(curve.strikes[0] * 0.8, curve.strikes.at(-1)! * 1.2));
  const ranges = makeRanges(curve).map(([sd, lo, hi, stake]) => {
    const shape = O.rangeShape(curve.strikes, lo, hi);
    const s = between(lo * 0.8, hi * 1.2);
    return {
      side: sd, lo, hi, stake, s,
      shape,
      rangeValue: shape && O.rangeValue(curve, shape, sd),
      hedgePrice: shape && O.hedgePrice(curve, shape, sd),
      unwindValue: shape && O.unwindValue(curve, shape, sd),
      optQuote: O.optQuote({ curve, book, side: sd, lo, hi, stake }),
      optMarkValue: O.optMarkValue(curve, sd, lo, hi, 1234.5),
      rangeQuote: O.rangeQuote({ curve, book, side: sd, lo, hi, stake }),
      rangeQuoteNoBook: O.rangeQuote({ curve, side: sd, lo, hi, stake }),
      rangeFair: O.inRangeOfStrikes(curve, lo, hi) ? O.rangeFair(curve, sd, lo, hi) : null,
      rangeMarkValue: O.inRangeOfStrikes(curve, lo, hi) ? O.rangeMarkValue(curve, sd, lo, hi, 987.25) : null,
      standaloneHedgeCost: O.standaloneHedgeCost(curve, sd, lo, hi),
      outerCondor: O.outerCondor(curve.strikes, lo, hi),
      innerCondor: O.innerCondor(curve.strikes, lo, hi),
      inRangeOfStrikes: O.inRangeOfStrikes(curve, lo, hi),
      edgePoints: O.edgePoints(lo, hi),
      sideFraction: O.sideFraction(sd, lo, hi, shape?.wl ?? 0, shape?.wh ?? 0, s),
    };
  });
  const cdfAt = O.probBelowFn(curve), cdfSlope = O.densityFn(curve);
  curves.push({
    curve, book: book ?? null, ranges,
    bookGrid: O.bookGrid(curve.strikes),
    worstLoss: book && book.liab.length ? O.worstLoss(book) : null,
    impliedDensity: O.impliedDensity(curve),
    cdf: pts.map(p => ({ p, at: cdfAt(p), slope: cdfSlope(p) })),
    strikesNear: pts.slice(0, 8).map(v => ({ v, n: int(-4, 4), nearest: O.nearestStrike(curve.strikes, v) }))
      .map(x => ({ ...x, step: O.stepStrike(curve.strikes, x.v, x.n) })),
  });
}

const skew = Array.from({ length: 300 }, () => {
  const before = between(-20_000, 40_000), after = before + between(-15_000, 15_000), limit = pick([0, 500, 2000, 10_000]);
  return { before, after, limit, v: O.skewFactor(before, after, limit) };
});

const condors = Array.from({ length: 100 }, () => {
  const k1 = between(50, 5000), k2 = k1 + pick([10, between(1, 300)]), k3 = rand() < 0.3 ? k2 : k2 + between(1, 300);
  const k: O.Condor = [k1, k2, k3, k3 + pick([10, between(1, 300)])];
  return { k, legs: O.condorLegs(k) };
});

const model = Array.from({ length: 400 }, () => {
  const spot = between(1, 100_000), vol = between(0.05, 1.2), msLeft = pick([0, 500, between(1, 40 * 86_400_000)]);
  const lo = rand() < 0.05 ? -spot : spot * between(0.7, 1.2), hi = lo + spot * between(-0.05, 0.4);
  const sd = side(), s = P.sigma(vol, msLeft), k = spot * between(0.5, 1.5);
  return {
    side: sd, spot, vol, msLeft, lo, hi, k,
    sigma: s, probBelow: P.probBelow(spot, k, s), density: P.density(spot, k, s),
    winProb: P.winProb(sd, spot, lo, hi, s), normCdf: P.normCdf(between(-6, 6)),
    quote: P.quote({ side: sd, spot, vol, msLeft, lo, hi }),
    ladderStep: P.ladderStep(spot, vol, msLeft), niceStep: P.niceStep(between(1e-4, 1e6)),
  };
});
// normCdf's input wasn't recorded above; record it explicitly.
const normCdf = Array.from({ length: 200 }, (_, i) => { const z = i === 0 ? 0 : between(-7, 7); return { z, v: P.normCdf(z) }; });
const niceStep = Array.from({ length: 200 }, () => { const x = Math.exp(between(-10, 15)); return { x, v: P.niceStep(x) }; });

const H = 3_600_000;
const expiries = [];
for (let i = 0; i < 600; i++) {
  let now = 1_700_000_000_000 + Math.floor(rand() * 200_000_000_000);
  if (i % 3 === 0) now = Math.round(now / H) * H - int(0, 4) * 60_000 + pick([-1, 0, 1]);
  for (const s of SERIES) expiries.push({ key: s.key, now, v: nextExpiry(s.key, now) });
}

const out = { curves, skew, condors, model: model.map(({ normCdf: _, niceStep: __, ...m }) => m), normCdf, niceStep, expiries };
const path = 'crates/pricing/tests/fixtures/parity.json';
writeFileSync(path, JSON.stringify(out));
console.log(`wrote ${path}: ${curves.length} curves, ${curves.length * 24} ranges, ${model.length} model quotes, ${expiries.length} expiries`);
