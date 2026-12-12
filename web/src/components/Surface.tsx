import { useEffect, useMemo, useRef, useState } from 'react';
import type { OptSeriesInfo } from '../types.ts';
import { densityFn, niceStep } from '../pricing.ts';
import { fmtPx } from '../format.ts';
import { TopNav } from './Nav.tsx';

/*
 * The market's settlement distribution for every listed expiry, stacked into one surface.
 *
 * Each slice is the risk-neutral density read off Derive's call prices: the convexity of the call curve, ∂²C/∂K²
 * (Breeden–Litzenberger). Near expiries are tall and narrow, later ones spread out as uncertainty grows with time.
 * Drawn by hand on a canvas: an orthographic projection, quads painted back to front.
 */

const DAY = 86_400_000;
const YEAR = 365 * DAY;
const COLS = 220;
const SYMS = ['BTC', 'ETH', 'SOL'];
type Scale = 'true' | 'shape';

interface Slice { expiry: number; days: number; fwd: number; f: number[] }
interface Model { xs: number[]; slices: Slice[]; dec: number; band: number }

function buildModel(series: OptSeriesInfo[], now: number): Model | null {
  const ss = series.filter(s => s.expiry > now && s.curve.strikes.length > 3).sort((a, b) => a.expiry - b.expiry);
  if (ss.length < 2) return null;
  const last = ss.at(-1)!.curve;
  const center = ss[0].curve.fwd;
  // ±3σ of the furthest expiry, so its whole distribution fits.
  const sd = last.fwd * last.atmIv * Math.sqrt((ss.at(-1)!.expiry - now) / YEAR);
  const lo = Math.max(center - 3 * sd, center * 0.2), hi = center + 3 * sd;
  const xs = Array.from({ length: COLS }, (_, i) => lo + ((hi - lo) * i) / (COLS - 1));
  const slices = ss.map(s => {
    const d = densityFn(s.curve);
    return { expiry: s.expiry, days: (s.expiry - now) / DAY, fwd: s.curve.fwd, f: xs.map(x => { const v = d(x); return Number.isFinite(v) ? v : 0; }) };
  });
  const dec = center >= 1000 ? 0 : center >= 10 ? 1 : 2;
  // A round price band about 2% of spot ($1,000 for BTC near 50k), for the "chance per band" height scale.
  const band = 10 ** Math.floor(Math.log10(center / 40));
  return { xs, slices, dec, band };
}

function hexRgb(hex: string): [number, number, number] {
  const h = hex.trim().replace('#', '');
  const n = parseInt(h.length === 3 ? h.replace(/./g, c => c + c) : h, 16);
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
}
const mix = (a: number[], b: number[], t: number) => a.map((v, i) => Math.round(v + (b[i] - v) * t));

const fmtUsd = (v: number) => `$${v.toLocaleString('en-US', { maximumFractionDigits: 2 })}`;
const dayFmt = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' });

function draw(cv: HTMLCanvasElement, m: Model, scale: Scale, yaw: number, pitch: number) {
  const dpr = devicePixelRatio || 1;
  const W = cv.clientWidth, H = cv.clientHeight;
  if (cv.width !== W * dpr || cv.height !== H * dpr) { cv.width = W * dpr; cv.height = H * dpr; }
  const g = cv.getContext('2d')!;
  g.setTransform(dpr, 0, 0, dpr, 0, 0);
  g.clearRect(0, 0, W, H);

  const css = getComputedStyle(cv);
  const low = hexRgb(css.getPropertyValue('--panel') || '#e6e9e4');
  const high = hexRgb(css.getPropertyValue('--accent') || '#2f4bff');
  const ink = css.getPropertyValue('--muted').trim() || '#59616a';
  const line = css.getPropertyValue('--line-strong').trim() || '#bcc4bb';

  // World: u ∈ [-1, 1] price, v ∈ [-1, 1] time (√days, so near expiries don't bunch up; nearest at the front),
  // w ∈ [0, 1] height.
  const { xs, slices } = m;
  const rt = slices.map(s => Math.sqrt(Math.max(s.days, 0.01)));
  const v = (i: number) => -1 + (2 * (rt[i] - rt[0])) / (rt.at(-1)! - rt[0] || 1);
  const u = (j: number) => -1 + (2 * j) / (xs.length - 1);
  const gmax = Math.max(...slices.flatMap(s => s.f), 1e-12);
  const h = slices.map(s => {
    const mx = scale === 'shape' ? Math.max(...s.f, 1e-12) : gmax;
    return s.f.map(f => f / mx);
  });

  const cy = Math.cos(yaw), sy = Math.sin(yaw), cp = Math.cos(pitch), sp = Math.sin(pitch);
  const Z = 0.7;
  const raw = (uu: number, vv: number, ww: number) => {
    const x = uu * cy - vv * sy, d = uu * sy + vv * cy;
    return { x, y: -d * sp - ww * Z * cp, d };
  };
  // Fit the projected surface (plus room for labels) to the canvas at any rotation.
  let x0 = Infinity, x1 = -Infinity, y0 = Infinity, y1 = -Infinity;
  const grow = (p: { x: number; y: number }) => { x0 = Math.min(x0, p.x); x1 = Math.max(x1, p.x); y0 = Math.min(y0, p.y); y1 = Math.max(y1, p.y); };
  for (let i = 0; i < slices.length; i++) for (let j = 0; j < xs.length; j += 4) grow(raw(u(j), v(i), h[i][j]));
  for (const [a, b] of [[-1.1, -1.1], [1.1, -1.1], [1.1, 1.1], [-1.1, 1.1]]) { grow(raw(a, b, 0)); grow(raw(a, b, 1)); }
  const padX = 110, padY = 40;
  const R = Math.min((W - 2 * padX) / (x1 - x0 || 1), (H - 2 * padY) / (y1 - y0 || 1));
  const ox = W / 2 - ((x0 + x1) / 2) * R, oy = H / 2 - ((y0 + y1) / 2) * R;
  const proj = (uu: number, vv: number, ww: number) => {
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

  // Base frame.
  g.strokeStyle = line;
  path([proj(-1, -1, 0), proj(1, -1, 0), proj(1, 1, 0), proj(-1, 1, 0)], true);
  g.stroke();

  // Z axis on the back corner, behind the surface: what the height means, with ticks.
  // Expiry labels go on the side edge facing right on screen, so the axis takes the back corner on the other side.
  const side = proj(1, 0, 0).x >= proj(-1, 0, 0).x ? 1 : -1;
  const bu = -side, bv = raw(bu, 1, 0).d > raw(bu, -1, 0).d ? 1 : -1;
  const ticks: { w: number; label: string }[] = [];
  let title: string;
  if (scale === 'shape') {
    for (const k of [0, 0.25, 0.5, 0.75, 1]) ticks.push({ w: k, label: `${k * 100}%` });
    title = "% of that expiry's peak";
  } else {
    const top = gmax * m.band * 100; // % chance of settling in one band, at the tallest point
    const step = niceStep(top / 4);
    for (let t = 0; t <= top + 1e-9; t += step) ticks.push({ w: t / top, label: `${+t.toFixed(3)}%` });
    title = `Chance of settling in a ${fmtUsd(m.band)} band`;
  }
  const base = proj(bu, bv, 0), tip = proj(bu, bv, 1);
  const out = base.x < W / 2 ? -1 : 1;
  g.strokeStyle = line;
  path([base, tip]);
  g.stroke();
  g.fillStyle = ink;
  g.textAlign = out < 0 ? 'right' : 'left';
  for (const t of ticks) {
    const p = proj(bu, bv, t.w);
    path([p, { x: p.x + 5 * out, y: p.y }]);
    g.stroke();
    g.fillText(t.label, p.x + 8 * out, p.y + 4);
  }
  g.font = '600 11px Inter, system-ui, sans-serif';
  g.textAlign = 'center';
  g.fillText(title, tip.x, tip.y - 14);
  g.font = '11px Inter, system-ui, sans-serif';

  // Quads between neighbouring expiries, painted far to near. Each carries the ridge line(s) on its edges, so nearer
  // quads hide the lines behind them.
  const quads: { d: number; pts: { x: number; y: number }[]; t: number; i: number }[] = [];
  for (let i = 0; i + 1 < slices.length; i++) {
    for (let j = 0; j + 1 < xs.length; j++) {
      const a = proj(u(j), v(i), h[i][j]), b = proj(u(j + 1), v(i), h[i][j + 1]);
      const c = proj(u(j + 1), v(i + 1), h[i + 1][j + 1]), e = proj(u(j), v(i + 1), h[i + 1][j]);
      const t = (h[i][j] + h[i][j + 1] + h[i + 1][j + 1] + h[i + 1][j]) / 4;
      quads.push({ d: (a.d + b.d + c.d + e.d) / 4, pts: [a, b, c, e], t, i });
    }
  }
  quads.sort((p, q) => q.d - p.d);
  for (const q of quads) {
    const [r, gg, bb] = mix(low, high, Math.min(1, Math.pow(q.t, 0.7)));
    g.fillStyle = `rgb(${r} ${gg} ${bb} / .94)`;
    path(q.pts, true);
    g.fill();
    g.strokeStyle = `rgb(${r} ${gg} ${bb})`;
    g.lineWidth = 0.6;
    g.stroke();
    g.strokeStyle = 'rgb(22 25 29 / .45)';
    g.lineWidth = 1;
    path([q.pts[0], q.pts[1]]);
    g.stroke();
    path([q.pts[3], q.pts[2]]);
    g.stroke();
  }

  // Expiry labels on the side edge that faces right on screen; price labels on the edge nearest the viewer.
  g.fillStyle = ink;
  g.textAlign = 'left';
  const placed: { x: number; y: number }[] = [];
  slices.forEach((s, i) => {
    const p = proj(side * 1.05, v(i), 0);
    if (placed.some(q => Math.abs(q.y - p.y) < 13 && Math.abs(q.x - p.x) < 90)) return; // skip labels that would collide
    placed.push(p);
    g.fillText(`${dayFmt.format(s.expiry)} · ${s.days < 1 ? `${Math.round(s.days * 24)}h` : `${s.days.toFixed(s.days < 10 ? 1 : 0)}d`}`, p.x + 4, p.y + 4);
  });
  const front = proj(0, -1, 0).y >= proj(0, 1, 0).y ? -1 : 1;
  g.textAlign = 'center';
  for (let k = 0; k <= 4; k++) {
    const j = Math.round((k / 4) * (xs.length - 1));
    const p = proj(u(j), front * 1.1, 0);
    g.fillText(fmtPx(xs[j], m.dec), p.x, p.y + 12);
  }
  const mid = proj(0, front * 1.1, 0);
  g.font = '600 11px Inter, system-ui, sans-serif';
  g.fillText('Settlement price ($)', mid.x, mid.y + 30);
}

export function Surface({ opt, admin = false }: { opt: OptSeriesInfo[]; admin?: boolean }) {
  const [sym, setSym] = useState('BTC');
  const [scale, setScale] = useState<Scale>('shape');
  const [view, setView] = useState({ yaw: 0.55, pitch: 0.5 });
  const cv = useRef<HTMLCanvasElement>(null);
  const drag = useRef<{ x: number; y: number; yaw: number; pitch: number } | null>(null);

  // Curves refresh every few seconds; rebuild only when they do, not on every clock tick.
  const mine = useMemo(() => opt.filter(s => s.sym === sym), [opt, sym]);
  const model = useMemo(() => buildModel(mine, Date.now()), [mine]);

  useEffect(() => {
    const c = cv.current;
    if (!c || !model) return;
    draw(c, model, scale, view.yaw, view.pitch);
    const ro = new ResizeObserver(() => draw(c, model, scale, view.yaw, view.pitch));
    ro.observe(c);
    return () => ro.disconnect();
  }, [model, scale, view]);

  const onDown = (e: React.PointerEvent) => {
    (e.target as Element).setPointerCapture(e.pointerId);
    drag.current = { x: e.clientX, y: e.clientY, ...view };
  };
  const onMove = (e: React.PointerEvent) => {
    const d = drag.current;
    if (!d) return;
    setView({
      yaw: d.yaw + (e.clientX - d.x) * 0.008,
      pitch: Math.min(1.35, Math.max(0.05, d.pitch + (e.clientY - d.y) * 0.006)),
    });
  };
  const onUp = () => { drag.current = null; };

  const avail = SYMS.filter(s => opt.some(o => o.sym === s));

  return (
    <div className="app surface">
      <TopNav active="surface" admin={admin} />
      <section className="sf-wrap">
        <div className="panel-h">
          <span><b>{sym} settlement surface</b> · every listed Derive expiry, out to {model ? Math.round(model.slices.at(-1)!.days) : '—'} days</span>
          <div className="sf-ctl">
            <div className="seg" role="radiogroup" aria-label="Asset">
              {(avail.length ? avail : SYMS).map(s => (
                <button key={s} role="radio" aria-checked={s === sym} className={s === sym ? 'on' : ''} onClick={() => setSym(s)}>{s}</button>
              ))}
            </div>
            <div className="seg" role="radiogroup" aria-label="Height scale">
              <span className="seg-k">Height</span>
              <button role="radio" aria-checked={scale === 'true'} className={scale === 'true' ? 'on' : ''} onClick={() => setScale('true')} title="One scale for every expiry: near dates tower over far ones">True</button>
              <button role="radio" aria-checked={scale === 'shape'} className={scale === 'shape' ? 'on' : ''} onClick={() => setScale('shape')} title="Each expiry scaled to its own peak, to compare shapes and skew">Shape</button>
            </div>
          </div>
        </div>
        <div className="sf-body">
          <div className="sf-stage">
            {model ? (
              <canvas
                ref={cv}
                className="sf-canvas"
                role="img"
                aria-label={`${sym} market-implied settlement density for each expiry, as a 3D surface. Drag to rotate.`}
                onPointerDown={onDown}
                onPointerMove={onMove}
                onPointerUp={onUp}
                onPointerCancel={onUp}
              />
            ) : (
              <p className="empty">{opt.length ? `Not enough ${sym} expiries yet.` : 'Loading option curves…'}</p>
            )}
            <span className="sf-hint">Drag to rotate</span>
          </div>
          <aside className="sf-side">
            <h3>Reading it</h3>
            <dl className="sf-axes">
              <div><dt>X</dt><dd><b>Settlement price</b></dd></div>
              <div><dt>Y</dt><dd><b>Expiry</b>, nearest in front. √ time, the way uncertainty grows</dd></div>
              <div className="z"><dt>Z</dt><dd>{scale === 'true'
                ? <><b>Chance of settling</b> in a {model ? fmtUsd(model.band) : 'one'} band around that price</>
                : <><b>% of that expiry's peak</b>, so every ridge is the same height</>}</dd></div>
            </dl>
            <p>Each ridge is one expiry: where the market thinks the price will settle, read off Derive's option prices.</p>

            <h3>Height modes</h3>
            <p><b>True</b> puts every expiry on one scale, so near dates tower over far ones. <b>Shape</b> scales each ridge to its own peak, so you can compare skew across dates.</p>

            <h3>Why "convexity"</h3>
            <p className="sf-eq">height = ∂²C / ∂K²</p>
            <p>That's the curvature of call prices across strikes. A butterfly spread pays only near one price and costs about that much per strike width squared, so the curvature <i>is</i> the probability (Breeden–Litzenberger).</p>
          </aside>
        </div>
      </section>
    </div>
  );
}
