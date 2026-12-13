// Pricing for the browser, from the same Rust code the server runs (crates/pricing, compiled to WebAssembly by
// `pnpm build:wasm`). The function shapes match what the components used before, so call sites read the same.
import init, * as W from './wasm/pricing_wasm.js';
import type { ExpirySeries, ModelQuote, OptBook, OptCurve, OptQuote, PriceSource, RangeQuote, RangeShape, Rejected, Side, Venue } from './types.ts';

// Loads the module (a no-op if something, like a test, already initialized it).
await init();

export type Quoted<T> = ({ ok: true } & T) | ({ ok: false } & Rejected);

/* ---------- options-backed ranges ---------- */

// One parsed curve per curve object. Curves arrive as fresh objects every few seconds, so old entries become
// unreachable and the WebAssembly side is freed by its finalizer (built with --weak-refs).
const parsed = new WeakMap<OptCurve, W.Curve>();
function wc(c: OptCurve): W.Curve {
  let w = parsed.get(c);
  if (!w) {
    w = new W.Curve(c);
    parsed.set(c, w);
  }
  return w;
}

export interface RangeQuoteInput { curve: OptCurve; book?: OptBook; side: Side; lo: number; hi: number; stake: number }

/** Multiplier = 1 ÷ fair value × inventory skew (no fee). */
export const rangeQuote = ({ curve, book, side, lo, hi, stake }: RangeQuoteInput): Quoted<RangeQuote> =>
  wc(curve).rangeQuote(book ?? null, side, lo, hi, stake);

/**
 * Soft-edged range on listed strikes, priced at what hedging it costs: its condor at the ask (the bid for "out") plus
 * fees, × inventory skew. `mid` is the same payoff at mid prices.
 */
export const optQuote = ({ curve, book, side, lo, hi, stake }: RangeQuoteInput): Quoted<OptQuote> =>
  wc(curve).optQuote(book ?? null, side, lo, hi, stake);

/** Snaps [l, h] to listed strikes that leave a strike beyond each edge (for its ramp). */
export function snapToStrikes(strikes: number[], l: number, h: number): { lo: number; hi: number } {
  const near = (v: number, from: number, to: number) => {
    let b = from;
    for (let i = from; i <= to; i++) if (Math.abs(strikes[i] - v) < Math.abs(strikes[b] - v)) b = i;
    return b;
  };
  const n = strikes.length;
  const i = near(l, 1, n - 3);
  const j = near(h, i + 1, n - 2);
  return { lo: strikes[i], hi: strikes[j] };
}

/** Market fair value of $1 paid if the price settles inside [lo, hi] (or outside). */
export const rangeFair = (c: OptCurve, side: Side, lo: number, hi: number): number => wc(c).rangeFair(side, lo, hi);

/** Early-close value: fair value of the remaining payout. */
export const rangeMarkValue = (c: OptCurve, side: Side, lo: number, hi: number, payout: number): number =>
  wc(c).rangeMarkValue(side, lo, hi, payout);

/** True when [lo, hi] can be priced and covered on this curve. */
export const inRangeOfStrikes = (c: OptCurve, lo: number, hi: number): boolean => wc(c).inRangeOfStrikes(lo, hi);

/** Market-implied density at any price. */
export function densityFn(c: OptCurve): (p: number) => number {
  const w = wc(c);
  return p => w.density(p);
}

/** Market-implied chance of settling below `p`. */
export function probBelowFn(c: OptCurve): (p: number) => number {
  const w = wc(c);
  return p => w.probBelow(p);
}

/** Early-close value of a strike-edged bet: what unwinding its hedge returns. Null when it can't be unwound. */
export const optMarkValue = (c: OptCurve, side: Side, lo: number, hi: number, payout: number): number | null =>
  wc(c).optMarkValue(side, lo, hi, payout) ?? null;

/** The condor for a strike-edged range [lo, hi], or null. */
export const rangeShape = (strikes: number[], lo: number, hi: number): RangeShape | null =>
  W.rangeShape(new Float64Array(strikes), lo, hi);

/** Mid value of $1 of payout on a strike-edged range. */
export const rangeValue = (c: OptCurve, shape: RangeShape, side: Side): number =>
  wc(c).rangeValue(side, shape.lo, shape.hi) ?? Number.NaN;

/** Fraction of the payout an "in" bet returns at settlement price `s`. */
export const inFraction = (lo: number, hi: number, wl: number, wh: number, s: number): number => W.inFraction(lo, hi, wl, wh, s);

/** Series key used by the client and the bets table for an options-backed expiry. */
export const optSeriesKey = (expiry: number) => `opt:${expiry}`;
export const parseOptSeries = (key: string): number | null => (key.startsWith('opt:') ? Number(key.slice(4)) : null);

/* ---------- practice-market model ---------- */

export const sigma = (vol: number, msLeft: number): number => W.sigma(vol, msLeft);
export const probBelow = (spot: number, k: number, s: number): number => W.probBelow(spot, k, s);
export const probInside = (spot: number, lo: number, hi: number, s: number): number => W.probInside(spot, lo, hi, s);
export const winProb = (side: Side, spot: number, lo: number, hi: number, s: number): number => W.winProb(side, spot, lo, hi, s);
export const density = (spot: number, k: number, s: number): number => W.density(spot, k, s);
export const niceStep = (x: number): number => W.niceStep(x);
export const ladderStep = (spot: number, vol: number, msLeft: number): number => W.ladderStep(spot, vol, msLeft);
/** What the pool pays to close a bet early: the bet's fair value. */
export const markValue = (payout: number, p: number): number => payout * p;

export interface QuoteInput { side: Side; spot: number; vol: number; msLeft: number; lo: number; hi: number }
export const quote = ({ side, spot, vol, msLeft, lo, hi }: QuoteInput): Quoted<ModelQuote> =>
  W.modelQuote(side, spot, vol, msLeft, lo, hi);

/* ---------- markets ---------- */

export interface AssetConfig {
  sym: string;
  name: string;
  dec: number;
  vol: number;
  /** Price sources, best first. */
  feeds: { source: PriceSource; product: string }[];
  seed: number;
  opt: Venue | null;
}

export const ASSETS: AssetConfig[] = W.assets();
export const ASSET_BY_SYM: Record<string, AssetConfig> = Object.fromEntries(ASSETS.map(a => [a.sym, a]));
export const SERIES: ExpirySeries[] = W.series();
export const CUTOFF_MS: number = W.cutoffMs();

/** The next settlement time still open for betting in a practice series. */
export function nextExpiry(key: string, now: number): number {
  const t = W.nextExpiry(key, now);
  if (t === undefined) throw new Error(`Unknown expiry series: ${key}`);
  return t;
}
