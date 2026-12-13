// Math behind the Surface page: per-expiry odds and implied vols read off Derive's option curves, the plain
// lognormal ("bell curve") with the same ATM vol for comparison, and forward vols between expiries.
import type { OptCurve, OptSeriesInfo } from './types.ts';
import { densityFn, probBelowFn } from './pricing.ts';
import { impliedVol } from './components/Market.tsx';

export const DAY = 86_400_000;
export const YEAR = 365 * DAY;

export interface SmilePt { k: number; iv: number }

export interface Expiry {
  key: string;
  expiry: number;
  open: boolean;
  days: number;
  /** Years to expiry. */
  T: number;
  curve: OptCurve;
  fwd: number;
  atmIv: number;
  /** One standard deviation of log price by expiry: atmIv × √T. */
  sd: number;
  dens: (x: number) => number;
  below: (x: number) => number;
  smile: SmilePt[];
  /** Smooth smile: implied vol at z standard deviations from the forward (see fitSmile). */
  fit: (z: number) => number;
}

/** Standard normal CDF (Abramowitz–Stegun 7.1.26). */
export function ncdf(x: number): number {
  const t = 1 / (1 + (0.3275911 * Math.abs(x)) / Math.SQRT2);
  const y = 1 - ((((1.061405429 * t - 1.453152027) * t + 1.421413741) * t - 0.284496736) * t + 0.254829592) * t * Math.exp(-(x * x) / 2);
  return x >= 0 ? (1 + y) / 2 : (1 - y) / 2;
}

/** Lognormal density centred on the forward F (mean F), log-sd s: the textbook "bell curve" for prices. */
export function lognormPdf(x: number, F: number, s: number): number {
  if (!(x > 0) || !(s > 0)) return 0;
  const z = (Math.log(x / F) + (s * s) / 2) / s;
  return Math.exp(-(z * z) / 2) / (x * s * Math.sqrt(2 * Math.PI));
}

export function lognormBelow(x: number, F: number, s: number): number {
  if (!(x > 0)) return 0;
  return ncdf((Math.log(x / F) + (s * s) / 2) / s);
}

/** Every listed expiry of `sym` still in the future, nearest first. */
export function expiriesFor(series: OptSeriesInfo[], sym: string, now: number): Expiry[] {
  return series
    .filter(s => s.sym === sym && s.expiry > now && s.curve.strikes.length > 3 && s.curve.fwd > 0)
    .sort((a, b) => a.expiry - b.expiry)
    .map(s => {
      const c = s.curve;
      const T = (s.expiry - now) / YEAR;
      const atmIv = c.atmIv > 0 ? c.atmIv : 0.5;
      const sd = atmIv * Math.sqrt(T);
      const d = densityFn(c), b = probBelowFn(c);
      // Implied vol per strike, keeping strikes within ±3σ of the forward: far wings have tiny, noisy prices.
      const smile: SmilePt[] = [];
      c.strikes.forEach((k, i) => {
        if (Math.abs(Math.log(k / c.fwd)) > 3 * sd) return;
        const iv = impliedVol(c.fwd, k, T, c.call[i]);
        if (iv != null && iv < 5) smile.push({ k, iv });
      });
      return {
        key: s.key, expiry: s.expiry, open: s.open, days: (s.expiry - now) / DAY, T, curve: c, fwd: c.fwd, atmIv, sd,
        dens: (x: number) => { const v = d(x); return Number.isFinite(v) && v > 0 ? v : 0; },
        below: (x: number) => { const v = b(x); return Number.isFinite(v) ? Math.min(1, Math.max(0, v)) : Number.NaN; },
        smile,
        fit: fitSmile(smile.map(p => ({ z: Math.log(p.k / c.fwd) / sd, iv: p.iv })), atmIv),
      };
    });
}

/** Implied vol at any price, linear between strikes; NaN outside the strikes it could be read from. */
export function ivAt(e: Expiry, x: number): number {
  const s = e.smile;
  if (s.length < 2 || x < s[0].k || x > s.at(-1)!.k) return Number.NaN;
  for (let i = 0; i + 1 < s.length; i++) {
    const a = s[i], b = s[i + 1];
    if (x <= b.k) return a.iv + ((x - a.k) / (b.k - a.k || 1)) * (b.iv - a.iv);
  }
  return s.at(-1)!.iv;
}

/** Chance of settling inside [lo, hi]. */
export const chanceIn = (e: Expiry, lo: number, hi: number) => Math.max(0, e.below(hi) - e.below(lo));

/**
 * Forward vol between two expiries: the vol the market prices for just that stretch of time, from
 * σ₁²T₁ + σ_fwd²(T₂ − T₁) = σ₂²T₂. A jump means the market expects something (earnings, a data release) in there.
 */
export function forwardVol(a: Expiry, b: Expiry): number {
  const v = (b.atmIv ** 2 * b.T - a.atmIv ** 2 * a.T) / (b.T - a.T);
  return v > 0 ? Math.sqrt(v) : Number.NaN;
}

/** Least-squares polynomial of degree `deg` through (x, y). Null if the system is singular. */
function polyFit(pts: { x: number; y: number }[], deg: number): number[] | null {
  const n = deg + 1;
  const A = Array.from({ length: n }, () => new Array<number>(n + 1).fill(0));
  for (const { x, y } of pts) {
    for (let r = 0; r < n; r++) {
      for (let c = 0; c < n; c++) A[r][c] += x ** (r + c);
      A[r][n] += y * x ** r;
    }
  }
  for (let c = 0; c < n; c++) {
    let piv = c;
    for (let r = c + 1; r < n; r++) if (Math.abs(A[r][c]) > Math.abs(A[piv][c])) piv = r;
    if (Math.abs(A[piv][c]) < 1e-12) return null;
    [A[c], A[piv]] = [A[piv], A[c]];
    for (let r = 0; r < n; r++) {
      if (r === c) continue;
      const f = A[r][c] / A[c][c];
      for (let k = c; k <= n; k++) A[r][k] -= f * A[c][k];
    }
  }
  return A.map((row, i) => row[n] / A[i][i]);
}

/**
 * A smooth smile through the per-strike vols: a cubic in standardized moneyness z = ln(K/F) / (ATM vol × √T)
 * (quadratic with few strikes), held flat beyond the outermost quotes. It irons out mark noise so the 3D surface
 * reads as one sheet; the smile chart still shows every raw point.
 */
export function fitSmile(pts: { z: number; iv: number }[], atmIv: number): (z: number) => number {
  if (pts.length < 3) return () => atmIv;
  const coef = polyFit(pts.map(p => ({ x: p.z, y: p.iv })), pts.length >= 6 ? 3 : 2);
  if (!coef) return () => atmIv;
  const lo = Math.min(...pts.map(p => p.z)), hi = Math.max(...pts.map(p => p.z));
  return z => {
    const x = Math.min(hi, Math.max(lo, z));
    return Math.max(0.01, coef.reduce((acc, c, i) => acc + c * x ** i, 0));
  };
}

/**
 * Implied vol at z between two expiries, `days` out: total variance σ²T is interpolated linearly in time at fixed
 * z, the usual way to fill a vol surface between listed dates.
 */
export function volBetween(a: Expiry, b: Expiry, days: number, z: number): number {
  const T = days / 365;
  const wa = a.fit(z) ** 2 * a.T, wb = b.fit(z) ** 2 * b.T;
  const w = wa + ((wb - wa) * (T - a.T)) / (b.T - a.T || 1);
  return Math.sqrt(Math.max(w, 1e-12) / T);
}

/** The expiry of `list` closest in time to `t`. */
export function closest(list: Expiry[], t: number): Expiry | undefined {
  let best: Expiry | undefined;
  for (const e of list) if (!best || Math.abs(e.expiry - t) < Math.abs(best.expiry - t)) best = e;
  return best;
}

/** The expiry of `list` that can stand in for one `days` out: within a day, or 30% of the time, whichever is more. */
export function match(list: Expiry[], e: Expiry): Expiry | undefined {
  const c = closest(list, e.expiry);
  return c && Math.abs(c.days - e.days) <= Math.max(1, 0.3 * e.days) ? c : undefined;
}

/** Price grid for the surface. Odds: ±3σ of the furthest expiry. Vol: where implied vols exist, at most ±2.5σ. */
export function priceGrid(ex: Expiry[], mode: 'odds' | 'vol', cols: number): number[] {
  const last = ex.at(-1)!;
  const center = ex[0].fwd;
  const sd = last.fwd * last.sd;
  let lo = Math.max(center - 3 * sd, center * 0.2), hi = center + 3 * sd;
  if (mode === 'vol') {
    const ks = ex.flatMap(e => (e.smile.length > 1 ? [e.smile[0].k, e.smile.at(-1)!.k] : []));
    if (ks.length) {
      lo = Math.max(center - 2.5 * sd, Math.min(...ks), center * 0.2);
      hi = Math.min(center + 2.5 * sd, Math.max(...ks));
    }
  }
  return Array.from({ length: cols }, (_, i) => lo + ((hi - lo) * i) / (cols - 1));
}

/** A round price band about 2% of spot ($1,000 for BTC near 50k), for "chance per band". */
export const bandFor = (center: number) => 10 ** Math.floor(Math.log10(center / 40));

export const decFor = (center: number) => (center >= 1000 ? 0 : center >= 10 ? 1 : 2);
