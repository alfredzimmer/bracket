import { useEffect, useMemo, useRef, useState } from 'react';
import type { OptSeriesInfo } from '../types.ts';
import { ASSETS, niceStep } from '../pricing.ts';
import { fmtPx } from '../format.ts';
import { PENDING_KEY, type PendingRange } from './Landing.tsx';
import { TopNav } from './Nav.tsx';
import { Dropdown } from './Dropdown.tsx';
import { type Cmp, type Mode, type Range, SliceChart, TermChart, daysLabel, expLabel } from './SurfaceCharts.tsx';
import {
  type Expiry, bandFor, chanceIn, decFor, expiriesFor, forwardVol, ivAt, lognormBelow, lognormPdf, priceGrid, volBetween,
} from '../surfaceModel.ts';

/*
 * Every listed expiry of one market, stacked into a surface, in two readings:
 *
 *  - Odds: the risk-neutral density read off Derive's call prices, ∂²C/∂K² (Breeden–Litzenberger). Near expiries
 *    are tall and narrow, later ones spread out as uncertainty grows with time.
 *  - Implied vol: the Black-76 vol each option price implies, by strike and expiry. The classic vol surface.
 *
 * Below it, one expiry up close against the textbook bell curve, and a range's odds (or the vol term structure)
 * across every date. A guided tour walks through what to look for, with the live numbers.
 *
 * The 3D view is drawn by hand on a canvas: an orthographic projection, quads painted back to front.
 */

const COLS = 160;
const shortDay = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' });
type Scale = 'true' | 'shape';
type Pt = { x: number; y: number; d: number };

/** One row of the surface: a listed expiry (`ex` is its index), or a row filled in between two of them. */
interface Row { days: number; ex: number | null; fwd: number; sd: number }

interface Layer {
  /** Price (odds), or standard deviations from the forward (vol). */
  xs: number[];
  xKind: 'price' | 'z';
  rows: Row[];
  /** Height 0..1 per row per x; NaN where there's no data. */
  h: number[][];
  ticks: { w: number; label: string }[];
  title: string;
}

/** Rows filled in between neighbouring expiries in the vol view, so the sheet curves instead of folding. */
const BETWEEN = 6;
const ZMAX = 2.5;

/** Price at grid position x on row r. */
const priceAt = (L: Layer, r: Row, x: number) => (L.xKind === 'price' ? x : r.fwd * Math.exp(x * r.sd));

/** The nearest row that is a listed expiry. */
function ridgeRow(L: Layer, i: number): number {
  let best = -1;
  L.rows.forEach((r, k) => { if (r.ex != null && (best < 0 || Math.abs(r.days - L.rows[i].days) < Math.abs(L.rows[best].days - L.rows[i].days))) best = k; });
  return best;
}

function hexRgb(hex: string): [number, number, number] {
  const h = hex.trim().replace('#', '');
  const n = parseInt(h.length === 3 ? h.replace(/./g, c => c + c) : h, 16);
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
}
const mix = (a: number[], b: number[], t: number) => a.map((v, i) => Math.round(v + (b[i] - v) * t));
const fmtUsd = (v: number) => `$${v.toLocaleString('en-US', { maximumFractionDigits: 2 })}`;
const pctTxt = (p: number) => `${(p * 100).toFixed(p < 0.01 ? 2 : 1)}%`;

function buildLayer(ex: Expiry[], mode: Mode, scale: Scale, band: number): Layer {
  if (mode === 'vol') {
    // Standardized moneyness, so every expiry spans the same width; smooth smiles; total variance between dates.
    const xs = Array.from({ length: COLS }, (_, i) => -ZMAX + (2 * ZMAX * i) / (COLS - 1));
    const rows: Row[] = [];
    const iv: number[][] = [];
    ex.forEach((e, i) => {
      rows.push({ days: e.days, ex: i, fwd: e.fwd, sd: e.sd });
      iv.push(xs.map(z => e.fit(z)));
      const b = ex[i + 1];
      if (!b) return;
      const ra = Math.sqrt(Math.max(e.days, 0.01)), rb = Math.sqrt(Math.max(b.days, 0.01));
      for (let k = 1; k <= BETWEEN; k++) {
        const days = (ra + ((rb - ra) * k) / (BETWEEN + 1)) ** 2;
        const t = (days - e.days) / (b.days - e.days || 1);
        rows.push({ days, ex: null, fwd: e.fwd + (b.fwd - e.fwd) * t, sd: volBetween(e, b, days, 0) * Math.sqrt(days / 365) });
        iv.push(xs.map(z => volBetween(e, b, days, z)));
      }
    });
    const all = iv.flat().filter(Number.isFinite);
    const step = niceStep(((Math.max(...all) - Math.min(...all)) || 0.1) / 4);
    const z0 = Math.floor(Math.min(...all) / step) * step, z1 = Math.ceil(Math.max(...all) / step) * step || z0 + step;
    const ticks: Layer['ticks'] = [];
    for (let t = z0; t <= z1 + 1e-9; t += step) ticks.push({ w: (t - z0) / (z1 - z0), label: `${+(t * 100).toFixed(1)}%` });
    return { xs, xKind: 'z', rows, h: iv.map(r => r.map(v => (v - z0) / (z1 - z0))), ticks, title: 'Implied vol (axis starts above 0)' };
  }
  const xs = priceGrid(ex, mode, COLS);
  const rows: Row[] = ex.map((e, i) => ({ days: e.days, ex: i, fwd: e.fwd, sd: e.sd }));
  const f = ex.map(e => xs.map(x => e.dens(x)));
  const gmax = Math.max(...f.flat(), 1e-12);
  const h = f.map(r => { const mx = scale === 'shape' ? Math.max(...r, 1e-12) : gmax; return r.map(v => v / mx); });
  const ticks: Layer['ticks'] = [];
  if (scale === 'shape') {
    for (const k of [0, 0.25, 0.5, 0.75, 1]) ticks.push({ w: k, label: `${k * 100}%` });
    return { xs, xKind: 'price', rows, h, ticks, title: "% of that expiry's peak" };
  }
  const top = gmax * band * 100;
  const step = niceStep(top / 4);
  for (let t = 0; t <= top + 1e-9; t += step) ticks.push({ w: t / top, label: `${+t.toFixed(3)}%` });
  return { xs, xKind: 'price', rows, h, ticks, title: `Chance of settling in a ${fmtUsd(band)} band` };
}

interface Quad { i: number; j: number; pts: Pt[] }
interface Overlay { sel: number; hover: { i: number; j: number } | null; range: Range | null; dec: number }

/** Paints the surface; returns its quads nearest-last, for hit testing. */
function draw(cv: HTMLCanvasElement, ex: Expiry[], L: Layer, yaw: number, pitch: number, o: Overlay): Quad[] {
  const dpr = devicePixelRatio || 1;
  const W = cv.clientWidth, H = cv.clientHeight;
  if (cv.width !== W * dpr || cv.height !== H * dpr) { cv.width = W * dpr; cv.height = H * dpr; }
  const g = cv.getContext('2d')!;
  g.setTransform(dpr, 0, 0, dpr, 0, 0);
  g.clearRect(0, 0, W, H);

  const css = getComputedStyle(cv);
  const low = hexRgb(css.getPropertyValue('--panel') || '#e6e9e4');
  const high = hexRgb(css.getPropertyValue('--accent') || '#2f4bff');
  const fg = css.getPropertyValue('--fg').trim() || '#16191d';
  const accent = css.getPropertyValue('--accent').trim() || '#2f4bff';
  const ink = css.getPropertyValue('--muted').trim() || '#59616a';
  const lineC = css.getPropertyValue('--line-strong').trim() || '#bcc4bb';

  // World: u ∈ [-1, 1] price, v ∈ [-1, 1] time (√days, so near expiries don't bunch up; nearest at the front),
  // w ∈ [0, 1] height.
  const { xs, h, rows } = L;
  const rt = rows.map(r => Math.sqrt(Math.max(r.days, 0.01)));
  const v = (i: number) => -1 + (2 * (rt[i] - rt[0])) / (rt.at(-1)! - rt[0] || 1);
  const u = (j: number) => -1 + (2 * j) / (xs.length - 1);
  const ux = (x: number) => -1 + (2 * (x - xs[0])) / (xs.at(-1)! - xs[0]);

  const cy = Math.cos(yaw), sy = Math.sin(yaw), cp = Math.cos(pitch), sp = Math.sin(pitch);
  const Z = 0.7;
  const raw = (uu: number, vv: number, ww: number) => {
    const x = uu * cy - vv * sy, d = uu * sy + vv * cy;
    return { x, y: -d * sp - ww * Z * cp, d };
  };
  let x0 = Infinity, x1 = -Infinity, y0 = Infinity, y1 = -Infinity;
  const grow = (p: { x: number; y: number }) => { x0 = Math.min(x0, p.x); x1 = Math.max(x1, p.x); y0 = Math.min(y0, p.y); y1 = Math.max(y1, p.y); };
  for (let i = 0; i < rows.length; i++) for (let j = 0; j < xs.length; j += 4) if (Number.isFinite(h[i][j])) grow(raw(u(j), v(i), h[i][j]));
  for (const [a, b] of [[-1.1, -1.1], [1.1, -1.1], [1.1, 1.1], [-1.1, 1.1]]) { grow(raw(a, b, 0)); grow(raw(a, b, 1)); }
  const padX = 110, padY = 40;
  const R = Math.min((W - 2 * padX) / (x1 - x0 || 1), (H - 2 * padY) / (y1 - y0 || 1));
  const ox = W / 2 - ((x0 + x1) / 2) * R, oy = H / 2 - ((y0 + y1) / 2) * R;
  const proj = (uu: number, vv: number, ww: number): Pt => {
    const p = raw(uu, vv, ww);
    return { x: ox + p.x * R, y: oy + p.y * R, d: p.d };
  };
  const path = (pts: { x: number; y: number }[], close = false) => {
    g.beginPath();
    pts.forEach((p, k) => (k ? g.lineTo(p.x, p.y) : g.moveTo(p.x, p.y)));
    if (close) g.closePath();
  };

  g.font = '11px Inter, system-ui, sans-serif';
  g.lineWidth = 1;

  g.strokeStyle = lineC;
  path([proj(-1, -1, 0), proj(1, -1, 0), proj(1, 1, 0), proj(-1, 1, 0)], true);
  g.stroke();

  // The range on the floor, front to back.
  const rlo = o.range ? Math.max(-1, ux(o.range.lo)) : 0, rhi = o.range ? Math.min(1, ux(o.range.hi)) : 0;
  if (o.range && L.xKind === 'price' && rhi > rlo) {
    g.fillStyle = `rgb(${high.join(' ')} / .10)`;
    path([proj(rlo, -1, 0), proj(rhi, -1, 0), proj(rhi, 1, 0), proj(rlo, 1, 0)], true);
    g.fill();
    g.strokeStyle = accent;
    g.setLineDash([4, 3]);
    for (const uu of [rlo, rhi]) { path([proj(uu, -1, 0), proj(uu, 1, 0)]); g.stroke(); }
    g.setLineDash([]);
  }

  // Z axis on the back corner, behind the surface.
  const side = proj(1, 0, 0).x >= proj(-1, 0, 0).x ? 1 : -1;
  const bu = -side, bv = raw(bu, 1, 0).d > raw(bu, -1, 0).d ? 1 : -1;
  const base = proj(bu, bv, 0), tip = proj(bu, bv, 1);
  const out = base.x < W / 2 ? -1 : 1;
  g.strokeStyle = lineC;
  path([base, tip]);
  g.stroke();
  g.fillStyle = ink;
  g.textAlign = out < 0 ? 'right' : 'left';
  for (const t of L.ticks) {
    const p = proj(bu, bv, t.w);
    path([p, { x: p.x + 5 * out, y: p.y }]);
    g.stroke();
    g.fillText(t.label, p.x + 8 * out, p.y + 4);
  }
  g.font = '600 11px Inter, system-ui, sans-serif';
  g.textAlign = 'center';
  g.fillText(L.title, tip.x, tip.y - 14);
  g.font = '11px Inter, system-ui, sans-serif';

  // Quads between neighbouring expiries, far to near. Each carries the ridge line(s) on its edges, so nearer
  // quads hide the lines behind them. Outside the range, quads fade.
  const quads: (Quad & { dd: number; t: number; inR: boolean })[] = [];
  for (let i = 0; i + 1 < rows.length; i++) {
    for (let j = 0; j + 1 < xs.length; j++) {
      const hs = [h[i][j], h[i][j + 1], h[i + 1][j + 1], h[i + 1][j]];
      if (!hs.every(Number.isFinite)) continue;
      const a = proj(u(j), v(i), hs[0]), b = proj(u(j + 1), v(i), hs[1]);
      const c = proj(u(j + 1), v(i + 1), hs[2]), e = proj(u(j), v(i + 1), hs[3]);
      const um = (u(j) + u(j + 1)) / 2, xm = (xs[j] + xs[j + 1]) / 2;
      const pm = (priceAt(L, rows[i], xm) + priceAt(L, rows[i + 1], xm)) / 2;
      const inR = !o.range || (L.xKind === 'price' ? um >= rlo && um <= rhi : pm >= o.range.lo && pm <= o.range.hi);
      quads.push({ i, j, pts: [a, b, c, e], dd: (a.d + b.d + c.d + e.d) / 4, t: (hs[0] + hs[1] + hs[2] + hs[3]) / 4, inR });
    }
  }
  quads.sort((p, q) => q.dd - p.dd);
  // Ridge lines only at listed expiries; rows filled in between get none.
  const ridge = (i: number) => (rows[i].ex == null ? null : rows[i].ex === o.sel ? [accent, 2.2] : o.hover && i === o.hover.i ? [fg, 1.8] : ['rgb(22 25 29 / .45)', 1]) as [string, number] | null;
  for (const q of quads) {
    const t = Math.min(1, Math.pow(Math.max(0, q.t), 0.7));
    const [r, gg, bb] = q.inR ? mix(low, high, t) : mix(low, high, t * 0.35);
    g.fillStyle = `rgb(${r} ${gg} ${bb} / ${q.inR ? 0.94 : 0.7})`;
    path(q.pts, true);
    g.fill();
    g.strokeStyle = `rgb(${r} ${gg} ${bb})`;
    g.lineWidth = 0.6;
    g.stroke();
    for (const [i, a, b] of [[q.i, 0, 1], [q.i + 1, 3, 2]] as const) {
      const rs = ridge(i);
      if (!rs) continue;
      const [col, lw] = rs;
      g.strokeStyle = col;
      g.lineWidth = lw;
      path([q.pts[a], q.pts[b]]);
      g.stroke();
    }
  }
  g.lineWidth = 1;

  // Hover point.
  if (o.hover && Number.isFinite(h[o.hover.i]?.[o.hover.j])) {
    const p = proj(u(o.hover.j), v(o.hover.i), h[o.hover.i][o.hover.j]);
    const f = proj(u(o.hover.j), v(o.hover.i), 0);
    g.strokeStyle = fg;
    g.setLineDash([2, 3]);
    path([p, f]);
    g.stroke();
    g.setLineDash([]);
    g.fillStyle = fg;
    g.beginPath();
    g.arc(p.x, p.y, 3.5, 0, Math.PI * 2);
    g.fill();
  }

  // Expiry labels on the side edge that faces right on screen; price labels on the edge nearest the viewer.
  g.fillStyle = ink;
  g.textAlign = 'left';
  const placed: { x: number; y: number }[] = [];
  const order = ex.map((_, i) => i).sort((a, b) => (a === o.sel ? -1 : b === o.sel ? 1 : a - b));
  for (const i of order) {
    const p = proj(side * 1.05, v(rows.findIndex(r => r.ex === i)), 0);
    if (placed.some(q => Math.abs(q.y - p.y) < 13 && Math.abs(q.x - p.x) < 90)) continue;
    placed.push(p);
    g.fillStyle = i === o.sel ? accent : ink;
    g.font = i === o.sel ? '600 11px Inter, system-ui, sans-serif' : '11px Inter, system-ui, sans-serif';
    g.fillText(expLabel(ex[i]), p.x + 4, p.y + 4);
  }
  g.fillStyle = ink;
  g.font = '11px Inter, system-ui, sans-serif';
  const front = proj(0, -1, 0).y >= proj(0, 1, 0).y ? -1 : 1;
  g.textAlign = 'center';
  if (L.xKind === 'price') {
    for (let k = 0; k <= 4; k++) {
      const j = Math.round((k / 4) * (xs.length - 1));
      const p = proj(u(j), front * 1.1, 0);
      g.fillText(fmtPx(xs[j], o.dec), p.x, p.y + 12);
    }
  } else {
    for (const z of [-2, -1, 0, 1, 2]) {
      const p = proj(ux(z), front * 1.1, 0);
      g.fillText(z === 0 ? 'ATM' : `${z > 0 ? '+' : '−'}${Math.abs(z)}σ`, p.x, p.y + 12);
    }
  }
  const mid = proj(0, front * 1.1, 0);
  g.font = '600 11px Inter, system-ui, sans-serif';
  g.fillText(L.xKind === 'price' ? 'Settlement price ($)' : 'Strike, in σ from the forward', mid.x, mid.y + 30);
  return quads;
}

function inPoly(x: number, y: number, pts: { x: number; y: number }[]): boolean {
  let inside = false;
  for (let a = 0, b = pts.length - 1; a < pts.length; b = a++) {
    const p = pts[a], q = pts[b];
    if ((p.y > y) !== (q.y > y) && x < ((q.x - p.x) * (y - p.y)) / (q.y - p.y) + p.x) inside = !inside;
  }
  return inside;
}

/** The surface point under the cursor: the nearest painted quad that contains it, snapped to its nearest corner. */
function hitTest(quads: Quad[], x: number, y: number): { i: number; j: number } | null {
  for (let k = quads.length - 1; k >= 0; k--) {
    const q = quads[k];
    if (!inPoly(x, y, q.pts)) continue;
    const corners = [[q.i, q.j], [q.i, q.j + 1], [q.i + 1, q.j + 1], [q.i + 1, q.j]];
    let best = 0, bd = Infinity;
    q.pts.forEach((p, n) => { const d = (p.x - x) ** 2 + (p.y - y) ** 2; if (d < bd) { bd = d; best = n; } });
    return { i: corners[best][0], j: corners[best][1] };
  }
  return null;
}

/* ---------- the guided tour ---------- */

interface TourCtx { sym: string; ex: Expiry[]; e: Expiry; cmp: Cmp | null; dec: number; band: number }
interface Step { title: string; body: (c: TourCtx) => React.ReactNode; apply: (c: TourCtx) => Partial<TourState> }
interface TourState { mode: Mode; scale: Scale; sel: number; range: Range | null; cmpSym: string | null }

const movePct = (sd: number, k: number) => `±${((Math.exp(k * sd) - 1) * 100).toFixed(1)}%`;
const near7 = (ex: Expiry[]) => ex.reduce((b, e, i) => (Math.abs(e.days - 7) < Math.abs(ex[b].days - 7) ? i : b), 0);

const STEPS: Step[] = [
  {
    title: 'One ridge per date',
    apply: () => ({ mode: 'odds', scale: 'true', sel: 0, range: null }),
    body: ({ sym, ex }) => <>
      <p>Each ridge is one expiry date that {sym} options trade for. Its height is the market's chance of {sym} settling near each price on that date.</p>
      <p>The market's best guess is the peak, near the <b>forward</b> ({fmtPx(ex[0].fwd, 0)} for the first date). Hover the surface to read off any point.</p>
    </>,
  },
  {
    title: 'Time spreads the odds',
    apply: ({ ex }) => ({ mode: 'odds', scale: 'true', sel: ex.length - 1 }),
    body: ({ ex }) => {
      const a = ex[0], b = ex.at(-1)!;
      return <>
        <p>The nearest date is a tall spike, the furthest ({expLabel(b)}) is low and wide. Same total chance (100%), spread over more prices.</p>
        <p>A typical move (1σ) is <b>{movePct(a.sd, 1)}</b> by {expLabel(a)} but <b>{movePct(b.sd, 1)}</b> by {expLabel(b)}. Uncertainty grows with the <b>square root</b> of time: 4× the time, about 2× the spread.</p>
      </>;
    },
  },
  {
    title: 'Not a bell curve',
    apply: ({ ex }) => ({ mode: 'odds', scale: 'shape', sel: near7(ex) }),
    body: ({ e }) => {
      const lo = e.fwd * Math.exp(-2 * e.sd), hi = e.fwd * Math.exp(2 * e.sd);
      const mDn = e.below(lo), bDn = lognormBelow(lo, e.fwd, e.sd);
      const mUp = 1 - e.below(hi), bUp = 1 - lognormBelow(hi, e.fwd, e.sd);
      return <>
        <p><b>Shape</b> scales each ridge to its own peak. In the chart below, the dashed line is the textbook bell curve with the same vol.</p>
        <p>For {expLabel(e)}, a fall of 2σ or more: market <b>{pctTxt(mDn)}</b>, bell curve <b>{pctTxt(bDn)}</b>. A rise of 2σ or more: market <b>{pctTxt(mUp)}</b>, bell curve <b>{pctTxt(bUp)}</b>.</p>
        <p>{mDn > bDn * 1.1 || mUp > bUp * 1.1 ? 'Fat tails: the market thinks big moves are likelier than the textbook model.' : 'Here the market is close to the textbook model in the tails.'} {mDn > mUp ? 'And it leans to the downside.' : 'And it leans to the upside.'}</p>
      </>;
    },
  },
  {
    title: 'From odds to implied vol',
    apply: ({ ex }) => ({ mode: 'vol', sel: near7(ex) }),
    body: ({ e, dec }) => {
      const kd = e.fwd * Math.exp(-e.sd), ku = e.fwd * Math.exp(e.sd);
      const vd = ivAt(e, kd), vu = ivAt(e, ku);
      const ok = Number.isFinite(vd) && Number.isFinite(vu);
      return <>
        <p>Every option price can be turned into one number, its <b>implied vol</b>: the vol you'd plug into Black–Scholes to get that price. This is the classic <b>volatility surface</b>.</p>
        <p>If the bell curve were right, every strike would show the same vol (the flat dashed line below). It doesn't: that curve is the <b>smile</b>.</p>
        {ok && <p>For {expLabel(e)}: strike {fmtPx(kd, dec)} (1σ down) trades at <b>{(vd * 100).toFixed(1)}%</b>, strike {fmtPx(ku, dec)} (1σ up) at <b>{(vu * 100).toFixed(1)}%</b>. {vd > vu
          ? 'Downside skew: protection against a fall costs more, because crashes come fast.'
          : 'Upside skew: the market pays up for rallies, as it often does when calls are in demand.'}</p>}
      </>;
    },
  },
  {
    title: 'Term structure',
    apply: ({ ex }) => ({ mode: 'vol', sel: ex.length - 1 }),
    body: ({ ex }) => {
      const fv = ex.slice(1).map((e, i) => ({ v: forwardVol(ex[i], e), a: ex[i], b: e }));
      const hot = fv.filter(f => Number.isFinite(f.v)).sort((p, q) => q.v - p.v)[0];
      const up = ex.at(-1)!.atmIv > ex[0].atmIv;
      return <>
        <p>The chart on the right shows ATM vol for each date. It slopes <b>{up ? 'up' : 'down'}</b>: the market expects {up ? 'more turbulence further out than right now' : 'things to calm down after a busy stretch now'}.</p>
        {hot && <p>The steps are <b>forward vol</b>, what the market charges for just the time between two dates. The highest is <b>{(hot.v * 100).toFixed(0)}%</b> between {expLabel(hot.a)} and {expLabel(hot.b)}. A jump like that usually marks a scheduled event: earnings, an inflation print, a Fed meeting.</p>}
      </>;
    },
  },
  {
    title: 'Compare markets',
    apply: () => ({ mode: 'odds', scale: 'shape' }),
    body: ({ sym, cmp, e }) => cmp ? <>
      <p>The amber line is <b>{cmp.sym}</b> on the same <b>% scale</b>: its odds rescaled so a 5% move in either market lines up.</p>
      <p>{sym} ATM vol: <b>{(e.atmIv * 100).toFixed(0)}%</b>. {cmp.sym}: <b>{((cmp.ex.find(c => Math.abs(c.days - e.days) < 3) ?? cmp.ex[0]).atmIv * 100).toFixed(0)}%</b>. The wider curve is the market that moves more. Change the comparison with <b>Compare</b> at the top.</p>
    </> : <p>Pick a second market under <b>Compare</b> at the top to overlay its odds on the same % scale.</p>,
  },
  {
    title: 'Price a range',
    apply: ({ ex }) => {
      const i = near7(ex), e = ex[i];
      return { mode: 'odds', scale: 'true', sel: i, cmpSym: null, range: { lo: e.fwd * Math.exp(-e.sd), hi: e.fwd * Math.exp(e.sd) } };
    },
    body: ({ ex, e, dec }) => {
      const lo = e.fwd * Math.exp(-e.sd), hi = e.fwd * Math.exp(e.sd);
      return <>
        <p>This is the bet Bracket sells: will the price settle between {fmtPx(lo, dec)} and {fmtPx(hi, dec)}? The lit part of the surface is that range.</p>
        <p>On {expLabel(e)} the chance is <b>{pctTxt(chanceIn(e, lo, hi))}</b>. On the first date it's {pctTxt(chanceIn(ex[0], lo, hi))}, on the last {pctTxt(chanceIn(ex.at(-1)!, lo, hi))}. The bars on the right show every date.</p>
        <p>Drag on the chart below to draw your own, then <b>Trade this range</b>.</p>
      </>;
    },
  },
];

/* ---------- page ---------- */

export function Surface({ opt, admin = false }: { opt: OptSeriesInfo[]; admin?: boolean }) {
  const [sym, setSym] = useState('BTC');
  const [mode, setMode] = useState<Mode>('odds');
  const [scale, setScale] = useState<Scale>('shape');
  const [view, setView] = useState({ yaw: 0.55, pitch: 0.5 });
  const [selKey, setSelKey] = useState<string | null>(null);
  const [range, setRange] = useState<Range | null>(null);
  const [cmpSym, setCmpSym] = useState<string | null>(null);
  const [hover, setHover] = useState<{ i: number; j: number; x: number; y: number } | null>(null);
  const [step, setStep] = useState<number | null>(null);
  const cv = useRef<HTMLCanvasElement>(null);
  const quads = useRef<Quad[]>([]);
  const drag = useRef<{ x: number; y: number; yaw: number; pitch: number; moved: boolean } | null>(null);

  // Curves refresh every few seconds; rebuild only when they do, not on every clock tick.
  const bySym = useMemo(() => {
    const now = Date.now();
    const out: Record<string, Expiry[]> = {};
    for (const a of ASSETS) { const ex = expiriesFor(opt, a.sym, now); if (ex.length >= 2) out[a.sym] = ex; }
    return out;
  }, [opt]);
  const avail = ASSETS.map(a => a.sym).filter(s => bySym[s]);
  const ex = bySym[sym];
  const dec = ex ? decFor(ex[0].fwd) : 0;
  const band = ex ? bandFor(ex[0].fwd) : 1;
  const layer = useMemo(() => (ex ? buildLayer(ex, mode, scale, band) : null), [ex, mode, scale, band]);
  const selIdx = ex ? Math.max(0, selKey ? ex.findIndex(e => e.key === selKey) : near7(ex)) : 0;
  const e = ex?.[selIdx];
  const cmp: Cmp | null = cmpSym && cmpSym !== sym && bySym[cmpSym] ? { sym: cmpSym, ex: bySym[cmpSym] } : null;

  // A new market starts clean; a range in one market's prices means nothing in another's.
  const pickSym = (s: string) => { setSym(s); setSelKey(null); setRange(null); setHover(null); if (cmpSym === s) setCmpSym(null); };

  const tourCtx = (): TourCtx | null => (ex && e ? { sym, ex, e, cmp, dec, band } : null);
  const applyStep = (k: number) => {
    const c = tourCtx();
    if (!c) return;
    const s = STEPS[k].apply(c);
    if (s.mode) setMode(s.mode);
    if (s.scale) setScale(s.scale);
    if (s.sel != null) setSelKey(c.ex[s.sel].key);
    if (s.range !== undefined) setRange(s.range);
    if (s.cmpSym !== undefined) setCmpSym(s.cmpSym);
    // The comparison step needs a second market: the one whose vol differs most from this one's.
    if (k === STEPS.findIndex(x => x.title === 'Compare markets') && !cmp) {
      const other = avail.filter(x => x !== sym).sort((a, b) => Math.abs(bySym[b][0].atmIv - c.e.atmIv) - Math.abs(bySym[a][0].atmIv - c.e.atmIv))[0];
      if (other) setCmpSym(other);
    }
    setStep(k);
  };

  useEffect(() => {
    const c = cv.current;
    if (!c || !ex || !layer) return;
    const o: Overlay = { sel: selIdx, hover, range, dec };
    const paint = () => { quads.current = draw(c, ex, layer, view.yaw, view.pitch, o); };
    paint();
    const ro = new ResizeObserver(paint);
    ro.observe(c);
    return () => ro.disconnect();
  }, [ex, layer, view, selIdx, hover, range, dec]);

  const onDown = (ev: React.PointerEvent) => {
    (ev.target as Element).setPointerCapture(ev.pointerId);
    drag.current = { x: ev.clientX, y: ev.clientY, ...view, moved: false };
  };
  const onMove = (ev: React.PointerEvent<HTMLCanvasElement>) => {
    const d = drag.current;
    if (d) {
      if (!d.moved && Math.hypot(ev.clientX - d.x, ev.clientY - d.y) < 4) return;
      d.moved = true;
      setHover(null);
      setView({
        yaw: d.yaw + (ev.clientX - d.x) * 0.008,
        pitch: Math.min(1.35, Math.max(0.05, d.pitch + (ev.clientY - d.y) * 0.006)),
      });
      return;
    }
    const r = ev.currentTarget.getBoundingClientRect();
    const x = ev.clientX - r.left, y = ev.clientY - r.top;
    const hit = layer ? hitTest(quads.current, x, y) : null;
    setHover(hit && layer ? { i: ridgeRow(layer, hit.i), j: hit.j, x, y } : null);
  };
  const onUp = () => {
    const d = drag.current;
    drag.current = null;
    const k = hover && layer ? layer.rows[hover.i]?.ex : null;
    if (d && !d.moved && k != null && ex) setSelKey(ex[k].key);
  };

  const trade = () => {
    if (!e || !range) return;
    const p: PendingRange = { sym, series: e.key, lo: range.lo, hi: range.hi };
    sessionStorage.setItem(PENDING_KEY, JSON.stringify(p));
    location.hash = '#trade';
  };

  const setSigma = (k: number) => e && setRange({ lo: e.fwd * Math.exp(-k * e.sd), hi: e.fwd * Math.exp(k * e.sd) });
  const p = e && range ? chanceIn(e, range.lo, range.hi) : null;
  const ctx = tourCtx();

  // Hover readout.
  let tip: React.ReactNode = null;
  if (hover && ex && layer) {
    const he = ex[layer.rows[hover.i]?.ex ?? 0], x = priceAt(layer, layer.rows[hover.i], layer.xs[hover.j]);
    const z = layer.xs[hover.j];
    tip = (
      <div className={`sf-tip${hover.x > (cv.current?.clientWidth ?? 0) * 0.55 ? ' flip' : ''}`} style={{ left: hover.x + 14, top: hover.y + 14 }}>
        <b>{expLabel(he)}</b>
        <span>Price <b className="num">{fmtPx(x, dec)}</b> ({((x / he.fwd - 1) * 100).toFixed(1)}% from forward)</span>
        {mode === 'odds'
          ? <span>Chance in a {fmtUsd(band)} band: <b className="num">{pctTxt(he.dens(x) * band)}</b> <i>(bell curve {pctTxt(lognormPdf(x, he.fwd, he.sd) * band)})</i></span>
          : <span>Implied vol <b className="num">{(he.fit(z) * 100).toFixed(1)}%</b> <i>({z === 0 ? 'ATM' : `${z > 0 ? '+' : '−'}${Math.abs(z).toFixed(2)}σ`}, smoothed{Number.isFinite(ivAt(he, x)) ? `; quoted ${(ivAt(he, x) * 100).toFixed(1)}%` : ''})</i></span>}
        <span>Chance it settles below: <b className="num">{pctTxt(he.below(x))}</b></span>
        <em>Click to look at this date</em>
      </div>
    );
  }

  const numIn = (v: number | undefined, on: (n: number) => void, label: string) => (
    <label className="sf-in">
      <span>{label}</span>
      <input
        className="num" inputMode="decimal" aria-label={`Range ${label.toLowerCase()}`}
        key={v ?? 'none'} defaultValue={v != null ? v.toFixed(dec) : ''} placeholder="—"
        onBlur={ev => { const n = Number(ev.currentTarget.value.replace(/,/g, '')); if (n > 0) on(n); }}
        onKeyDown={ev => { if (ev.key === 'Enter') ev.currentTarget.blur(); }}
      />
    </label>
  );
  const setLo = (n: number) => setRange(r => { const hi = r?.hi ?? (e ? e.fwd * Math.exp(e.sd) : n); return { lo: Math.min(n, hi), hi: Math.max(n, hi) }; });
  const setHi = (n: number) => setRange(r => { const lo = r?.lo ?? (e ? e.fwd * Math.exp(-e.sd) : n); return { lo: Math.min(n, lo), hi: Math.max(n, lo) }; });

  return (
    <div className="app surface">
      <TopNav active="surface" admin={admin} />
      <section className="sf-wrap">
        <div className="panel-h sf-head">
          <div className="sf-ctl">
            <div className="seg" role="radiogroup" aria-label="Asset">
              {(avail.length ? avail : ['BTC']).map(s => (
                <button key={s} role="radio" aria-checked={s === sym} className={s === sym ? 'on' : ''} onClick={() => pickSym(s)}>{s}</button>
              ))}
            </div>
            <div className="seg" role="radiogroup" aria-label="What the height shows">
              <span className="seg-k">Show</span>
              <button role="radio" aria-checked={mode === 'odds'} className={mode === 'odds' ? 'on' : ''} onClick={() => setMode('odds')} title="Chance of settling at each price">Odds</button>
              <button role="radio" aria-checked={mode === 'vol'} className={mode === 'vol' ? 'on' : ''} onClick={() => setMode('vol')} title="The vol each option price implies, by strike and date">Implied vol</button>
            </div>
            <div className={`seg${mode === 'vol' ? ' off' : ''}`} role="radiogroup" aria-label="Height scale" title={mode === 'vol' ? 'Height scale applies to the Odds view' : undefined}>
              <span className="seg-k">Height</span>
              <button role="radio" aria-checked={scale === 'true'} className={scale === 'true' ? 'on' : ''} onClick={() => setScale('true')} disabled={mode === 'vol'} title="One scale for every expiry: near dates tower over far ones">True</button>
              <button role="radio" aria-checked={scale === 'shape'} className={scale === 'shape' ? 'on' : ''} onClick={() => setScale('shape')} disabled={mode === 'vol'} title="Each expiry scaled to its own peak, to compare shapes and skew">Shape</button>
            </div>
            <Dropdown
              label="Date" className="sf-dd date" disabled={!ex}
              value={e?.key ?? ''} onChange={setSelKey}
              options={(ex ?? []).map(x => ({ value: x.key, label: shortDay.format(x.expiry), detail: x.open ? daysLabel(x.days) : `${daysLabel(x.days)} · closed`, muted: !x.open }))}
            />
            <Dropdown
              label="Compare" className="sf-dd cmp" detailInButton={false}
              value={cmp?.sym ?? ''} onChange={v => setCmpSym(v || null)}
              options={[{ value: '', label: 'None' }, ...avail.filter(s => s !== sym).map(s => ({ value: s, label: s, detail: ASSETS.find(a => a.sym === s)?.name }))]}
            />
          </div>
          <span className="sf-title"><b>{sym} {mode === 'odds' ? 'settlement odds' : 'volatility surface'}</b> · every listed Derive expiry, out to {ex ? Math.round(ex.at(-1)!.days) : '—'} days</span>
        </div>
        <div className="sf-body">
          <div className="sf-main">
            <div className="sf-stage">
              {ex && layer ? (
                <canvas
                  ref={cv}
                  className="sf-canvas"
                  role="img"
                  aria-label={`${sym} ${mode === 'odds' ? 'market-implied settlement odds' : 'implied volatility'} for each expiry, as a 3D surface. Drag to rotate, click a ridge to pick that date.`}
                  onPointerDown={onDown}
                  onPointerMove={onMove}
                  onPointerUp={onUp}
                  onPointerCancel={() => { drag.current = null; }}
                  onPointerLeave={() => { if (!drag.current) setHover(null); }}
                />
              ) : (
                <p className="empty">{opt.length ? `Not enough ${sym} expiries yet.` : 'Loading option curves…'}</p>
              )}
              {tip}
              <span className="sf-hint">Drag to rotate · hover to read · click a ridge to pick its date</span>
            </div>
            {ex && e && (
              <div className="sf-flat">
                <SliceChart e={e} mode={mode} dec={dec} band={band} range={range} onRange={setRange} cmp={cmp} />
                <TermChart ex={ex} mode={mode} range={range} sel={selIdx} onSel={i => setSelKey(ex[i].key)} cmp={cmp} />
              </div>
            )}
          </div>
          <aside className="sf-side">
            <h3>Your range</h3>
            <div className="sf-range">
              {numIn(range?.lo, setLo, 'From')}
              {numIn(range?.hi, setHi, 'To')}
            </div>
            <div className="chips sf-chips">
              <button onClick={() => setSigma(0.5)} title="Forward ± half a standard deviation">±½σ</button>
              <button onClick={() => setSigma(1)} title="Forward ± one standard deviation">±1σ</button>
              <button onClick={() => setSigma(2)} title="Forward ± two standard deviations">±2σ</button>
              <button onClick={() => setRange(null)} disabled={!range}>Clear</button>
            </div>
            {e && range && p != null ? (
              <div className="sf-quote">
                <div><span>Chance on {expLabel(e)}</span><b className="num">{pctTxt(p)}</b></div>
                <div><span>Fair multiplier</span><b className="num">{p > 0 ? `${(1 / p).toFixed(2)}×` : '—'}</b></div>
                <button className="sf-trade" onClick={trade} disabled={!e.open} title={e.open ? 'Open the trading terminal with this range and date' : 'Betting on this date has closed'}>
                  Trade this range →
                </button>
                <p className="sf-note">The ticket shows the real multiplier: fair odds adjusted for the house's book.</p>
              </div>
            ) : <p className="sf-note">Type a range, pick a preset, or drag across the chart under the surface.</p>}

            {step != null && ctx ? (
              <div className="sf-tour" aria-live="polite">
                <div className="sf-tour-h"><span className="caps">Tour · {step + 1} of {STEPS.length}</span><button className="ghost" onClick={() => setStep(null)}>Close</button></div>
                <h4>{STEPS[step].title}</h4>
                {STEPS[step].body(ctx)}
                <div className="sf-tour-nav">
                  <button className="ghost" onClick={() => applyStep(step - 1)} disabled={step === 0}>Back</button>
                  {step + 1 < STEPS.length
                    ? <button className="sf-next" onClick={() => applyStep(step + 1)}>Next</button>
                    : <button className="sf-next" onClick={() => setStep(null)}>Done</button>}
                </div>
              </div>
            ) : (
              <>
                <button className="sf-start" onClick={() => applyStep(0)} disabled={!ctx}>Take the tour (7 steps)</button>
                <h3>Reading it</h3>
                <dl className="sf-axes">
                  <div><dt>X</dt><dd>{mode === 'vol'
                    ? <><b>Strike, in σ from the forward</b>, so every date spans the same width (−2σ is a typical big fall by that date)</>
                    : <b>Settlement price</b>}</dd></div>
                  <div><dt>Y</dt><dd><b>Expiry</b>, nearest in front. √ time, the way uncertainty grows</dd></div>
                  <div className="z"><dt>Z</dt><dd>{mode === 'vol'
                    ? <><b>Implied vol</b> of the option at that strike and date</>
                    : scale === 'true'
                      ? <><b>Chance of settling</b> in a {fmtUsd(band)} band around that price</>
                      : <><b>% of that expiry's peak</b>, so every ridge is the same height</>}</dd></div>
                </dl>
                {mode === 'odds' ? <>
                  <p>Each ridge is one expiry: where the market thinks the price will settle, read off Derive's option prices.</p>
                  <h3>Why "convexity"</h3>
                  <p className="sf-eq">height = ∂²C / ∂K²</p>
                  <p>That's the curvature of call prices across strikes. A butterfly spread pays only near one price and costs about that much per strike width squared, so the curvature <i>is</i> the probability (Breeden–Litzenberger).</p>
                </> : <>
                  <p>Each option price, run backwards through Black–76, gives the one vol that reproduces it. A flat surface would mean the bell curve is right. Real ones have a <b>smile</b> across strikes and a <b>term structure</b> across dates.</p>
                  <h3>Same information, two views</h3>
                  <p>Odds and implied vol come from the same prices. Where the smile rises, the odds view has fatter tails than a bell curve.</p>
                </>}
              </>
            )}
          </aside>
        </div>
      </section>
    </div>
  );
}
