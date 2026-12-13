import { useEffect, useRef, useState } from 'react';
import { niceStep } from '../pricing.ts';
import { fmtPx } from '../format.ts';
import { type Expiry, chanceIn, forwardVol, lognormPdf, match } from '../surfaceModel.ts';

/*
 * The flat companions to the 3D surface: one expiry up close (odds or smile, with the bell-curve baseline and an
 * optional second market on the same % axis), and every expiry side by side (a range's odds, or the vol term
 * structure). Plain SVG sized to its box.
 */

export type Mode = 'odds' | 'vol';
export interface Range { lo: number; hi: number }
export interface Cmp { sym: string; ex: Expiry[] }

const M = { l: 48, r: 14, t: 12, b: 26 };
const dayFmt = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' });
export const daysLabel = (d: number) => (d < 1 ? `${Math.round(d * 24)}h` : `${d.toFixed(d < 10 ? 1 : 0)}d`);
export const expLabel = (e: Expiry) => `${dayFmt.format(e.expiry)} · ${daysLabel(e.days)}`;
const pctTxt = (v: number) => `${+(v * 100).toFixed(v < 0.1 ? 2 : 1)}%`;

function useSize<T extends Element>() {
  const ref = useRef<T>(null);
  const [size, setSize] = useState({ w: 0, h: 0 });
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const ro = new ResizeObserver(([e]) => setSize({ w: e.contentRect.width, h: e.contentRect.height }));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  return [ref, size] as const;
}

function ticks(lo: number, hi: number, n: number): number[] {
  const step = niceStep((hi - lo) / n);
  const out: number[] = [];
  for (let v = Math.ceil(lo / step) * step; v <= hi + step * 1e-9; v += step) out.push(+v.toPrecision(12));
  return out;
}

const line = (pts: [number, number][]) => pts.filter(p => Number.isFinite(p[1])).map((p, i) => `${i ? 'L' : 'M'}${p[0].toFixed(1)},${p[1].toFixed(1)}`).join('');

/* ---------- one expiry ---------- */

export function SliceChart({ e, mode, dec, band, range, onRange, cmp }: {
  e: Expiry; mode: Mode; dec: number; band: number; range: Range | null; onRange: (r: Range) => void; cmp: Cmp | null;
}) {
  const [ref, { w, h }] = useSize<HTMLDivElement>();
  const drag = useRef<number | null>(null);
  const ce = cmp ? match(cmp.ex, e) : undefined;
  const ratio = ce ? ce.fwd / e.fwd : 1; // the comparison market's price per unit of this one's, at the forwards

  // Price domain: ±3.2σ of this expiry (vol mode: where vols exist), widened to show the whole range.
  let x0 = e.fwd * Math.exp(-3.2 * e.sd), x1 = e.fwd * Math.exp(3.2 * e.sd);
  if (mode === 'vol' && e.smile.length > 1) { x0 = Math.max(x0, e.smile[0].k); x1 = Math.min(x1, e.smile.at(-1)!.k); }
  if (range) { const pad = (x1 - x0) * 0.05; x0 = Math.min(x0, range.lo - pad); x1 = Math.max(x1, range.hi + pad); }
  x0 = Math.max(x0, 0);

  const N = 160;
  const xs = Array.from({ length: N }, (_, i) => x0 + ((x1 - x0) * i) / (N - 1));
  const per = band * 100; // density → % chance of settling in one band
  let mkt: [number, number][] = [], bell: [number, number][] = [], other: [number, number][] = [], fit: [number, number][] = [];
  if (mode === 'odds') {
    mkt = xs.map(x => [x, e.dens(x) * per]);
    bell = xs.map(x => [x, lognormPdf(x, e.fwd, e.sd) * per]);
    if (ce) {
      // Only where the other market has strikes to read odds from; beyond them its density is unknown, not zero.
      const k = ce.curve.strikes, a = k[1] / ratio, b = k[k.length - 2] / ratio;
      other = xs.filter(x => x >= a && x <= b).map(x => [x, ce.dens(x * ratio) * ratio * per]);
    }
  } else {
    mkt = e.smile.filter(p => p.k >= x0 && p.k <= x1).map(p => [p.k, p.iv * 100]);
    fit = xs.map(x => [x, e.fit(Math.log(x / e.fwd) / e.sd) * 100]);
    bell = [[x0, e.atmIv * 100], [x1, e.atmIv * 100]];
    if (ce) other = ce.smile.map(p => [p.k / ratio, p.iv * 100] as [number, number]).filter(p => p[0] >= x0 && p[0] <= x1);
  }
  const ys = [...mkt, ...bell, ...other].map(p => p[1]).filter(Number.isFinite);
  let y0 = mode === 'odds' ? 0 : Math.min(...ys), y1 = Math.max(...ys, 1e-9);
  if (mode === 'vol') { const pad = (y1 - y0) * 0.15 || 5; y0 = Math.max(0, y0 - pad); y1 += pad; } else y1 *= 1.08;

  const iw = Math.max(10, w - M.l - M.r), ih = Math.max(10, h - M.t - M.b);
  const X = (x: number) => M.l + ((x - x0) / (x1 - x0)) * iw;
  const Y = (y: number) => M.t + ih - ((y - y0) / (y1 - y0 || 1)) * ih;
  const P = (pts: [number, number][]) => pts.map(([a, b]) => [X(a), Y(b)] as [number, number]);
  const inv = (px: number) => x0 + ((px - M.l) / iw) * (x1 - x0);

  const onDown = (ev: React.PointerEvent<SVGSVGElement>) => {
    (ev.target as Element).setPointerCapture(ev.pointerId);
    drag.current = inv(ev.nativeEvent.offsetX);
  };
  const onMove = (ev: React.PointerEvent<SVGSVGElement>) => {
    if (drag.current == null) return;
    const a = drag.current, b = inv(ev.nativeEvent.offsetX);
    if (Math.abs(X(a) - X(b)) > 3) onRange({ lo: Math.max(x0, Math.min(a, b)), hi: Math.min(x1, Math.max(a, b)) });
  };
  const onUp = () => { drag.current = null; };

  const area = mode === 'odds' && mkt.length ? `${line(P(mkt))}L${X(x1)},${Y(0)}L${X(x0)},${Y(0)}Z` : '';

  return (
    <div className="sfc">
      <div className="sfc-h">
        <b>{mode === 'odds' ? 'Where it settles' : 'Volatility smile'}</b>
        <span className="sfc-leg">
          <span title={mode === 'vol' ? 'Dots: each strike\'s quoted vol. Line: the smoothed smile the surface is drawn from' : undefined}><i className="lg main" />{mode === 'odds' ? 'Market' : 'Market (dots quoted, line smoothed)'}</span>
          <span title={mode === 'odds' ? 'Lognormal with the same ATM vol: what a textbook model would say' : 'A textbook model assumes one vol for every strike'}><i className="lg bell" />{mode === 'odds' ? 'Bell curve' : 'Flat vol'} (same ATM vol)</span>
          {cmp && !ce && <span className="muted">{cmp.sym}: no expiry near this date</span>}
          {ce && <span title={`${cmp!.sym}, expiry ${expLabel(ce)}, rescaled so the same % move lines up`}><i className="lg cmp" />{cmp!.sym} on a % scale</span>}
        </span>
      </div>
      <div className="sfc-plot" ref={ref}>
        {w > 0 && (
          <svg width={w} height={h} onPointerDown={onDown} onPointerMove={onMove} onPointerUp={onUp} onPointerCancel={onUp}
            role="img" aria-label={mode === 'odds' ? `Market-implied settlement odds for ${expLabel(e)}, against a bell curve` : `Implied vol by strike for ${expLabel(e)}`}>
            {ticks(y0, y1, 4).map(t => (
              <g key={t} className="ax">
                <line x1={M.l} x2={M.l + iw} y1={Y(t)} y2={Y(t)} />
                <text x={M.l - 6} y={Y(t) + 3.5} textAnchor="end">{mode === 'odds' ? `${+t.toFixed(3)}%` : `${+t.toFixed(1)}%`}</text>
              </g>
            ))}
            {ticks(x0, x1, 5).map(t => (
              <text key={t} className="ax" x={X(t)} y={M.t + ih + 16} textAnchor="middle">{fmtPx(t, dec)}</text>
            ))}
            {range && <rect className="rng" x={X(range.lo)} y={M.t} width={Math.max(1, X(range.hi) - X(range.lo))} height={ih} />}
            {area && <path className="mkt-a" d={area} />}
            {mode === 'odds' ? <path className="mkt-l" d={line(P(mkt))} /> : <path className="mkt-l" d={line(P(fit))} />}
            {mode === 'vol' && P(mkt).map(([a, b], i) => <circle key={i} className="mkt-d" cx={a} cy={b} r={2.4} />)}
            <path className="bell" d={line(P(bell))} />
            {other.length > 0 && <path className="cmp" d={line(P(other))} />}
            <line className="fwd" x1={X(e.fwd)} x2={X(e.fwd)} y1={M.t} y2={M.t + ih} />
            <text className="fwd-t" x={X(e.fwd) + 4} y={M.t + 10}>forward {fmtPx(e.fwd, dec)}</text>
          </svg>
        )}
      </div>
      <div className="sfc-f">{mode === 'odds' ? `Y: chance of settling in a $${band.toLocaleString('en-US')} band` : 'Y: implied vol (annualized)'} · drag across the chart to draw a range</div>
    </div>
  );
}

/* ---------- every expiry ---------- */

export function TermChart({ ex, mode, range, sel, onSel, cmp }: {
  ex: Expiry[]; mode: Mode; range: Range | null; sel: number; onSel: (i: number) => void; cmp: Cmp | null;
}) {
  const [ref, { w, h }] = useSize<HTMLDivElement>();
  const iw = Math.max(10, w - M.l - M.r), ih = Math.max(10, h - M.t - M.b);
  const n = ex.length;

  let body: React.ReactNode = null;
  let title = '', foot = '';
  if (mode === 'odds') {
    title = 'Your range on every date';
    foot = 'Click a bar to look at that date';
    if (!range) {
      body = null;
    } else {
      const p = ex.map(e => chanceIn(e, range.lo, range.hi));
      // The other market's chance of the same % range around its own forward.
      const q = cmp ? ex.map(e => {
        const c = match(cmp.ex, e);
        return c ? chanceIn(c, (range.lo / e.fwd) * c.fwd, (range.hi / e.fwd) * c.fwd) : Number.NaN;
      }) : [];
      const y1 = Math.max(...p, ...q.filter(Number.isFinite), 0.01) * 1.15;
      const bw = iw / n;
      const Y = (v: number) => M.t + ih - (v / y1) * ih;
      const every = Math.max(1, Math.ceil(60 / bw));
      body = <>
        {ticks(0, y1, 4).map(t => (
          <g key={t} className="ax"><line x1={M.l} x2={M.l + iw} y1={Y(t)} y2={Y(t)} /><text x={M.l - 6} y={Y(t) + 3.5} textAnchor="end">{pctTxt(t)}</text></g>
        ))}
        {p.map((v, i) => {
          const x = M.l + i * bw;
          return (
            <g key={ex[i].key} className={`bar${i === sel ? ' on' : ''}`} onClick={() => onSel(i)}>
              <rect className="hit" x={x} y={M.t} width={bw} height={ih} />
              <rect x={x + bw * 0.15} y={Y(v)} width={bw * 0.7} height={Math.max(0.5, M.t + ih - Y(v))} rx={1.5} />
              {bw > 30 && <text className="val" x={x + bw / 2} y={Y(v) - 4} textAnchor="middle">{pctTxt(v)}</text>}
              {Number.isFinite(q[i]) && <circle className="cmp-d" cx={x + bw / 2} cy={Y(q[i])} r={3} />}
              {i % every === 0 && <text className="ax" x={x + bw / 2} y={M.t + ih + 16} textAnchor="middle">{daysLabel(ex[i].days)}</text>}
            </g>
          );
        })}
      </>;
    }
  } else {
    title = 'Vol term structure';
    foot = 'Dots: ATM vol to each date. Steps: forward vol, what the market prices for just that stretch';
    const rt = ex.map(e => Math.sqrt(Math.max(e.days, 0.01)));
    const X = (i: number) => M.l + (n > 1 ? ((rt[i] - rt[0]) / (rt.at(-1)! - rt[0] || 1)) * iw : iw / 2);
    const fwd = ex.slice(1).map((e, i) => forwardVol(ex[i], e));
    const other = cmp ? cmp.ex.map(c => ({ d: c.days, iv: c.atmIv })) : [];
    const all = [...ex.map(e => e.atmIv), ...fwd.filter(Number.isFinite), ...other.map(o => o.iv)];
    const y0 = Math.max(0, Math.min(...all) * 0.85), y1 = Math.max(...all) * 1.08;
    const Y = (v: number) => M.t + ih - ((v - y0) / (y1 - y0 || 1)) * ih;
    // Other market on the same √days axis, clipped to this market's span.
    const Xd = (d: number) => M.l + ((Math.sqrt(Math.max(d, 0.01)) - rt[0]) / (rt.at(-1)! - rt[0] || 1)) * iw;
    const otherPts = other.filter(o => o.d >= ex[0].days && o.d <= ex.at(-1)!.days).map(o => [Xd(o.d), Y(o.iv)] as [number, number]);
    let hot = -1;
    fwd.forEach((v, i) => { if (Number.isFinite(v) && (hot < 0 || v > fwd[hot])) hot = i; });
    const every = Math.max(1, Math.ceil(n / Math.max(1, iw / 60)));
    body = <>
      {ticks(y0, y1, 4).map(t => (
        <g key={t} className="ax"><line x1={M.l} x2={M.l + iw} y1={Y(t)} y2={Y(t)} /><text x={M.l - 6} y={Y(t) + 3.5} textAnchor="end">{`${+(t * 100).toFixed(1)}%`}</text></g>
      ))}
      {fwd.map((v, i) => Number.isFinite(v) && (
        <g key={i} className={`fv${i === hot && fwd.length > 1 ? ' hot' : ''}`}>
          <line x1={X(i)} x2={X(i + 1)} y1={Y(v)} y2={Y(v)} />
          {i === hot && fwd.length > 1 && <text x={(X(i) + X(i + 1)) / 2} y={Y(v) - 6} textAnchor="middle">{`${(v * 100).toFixed(0)}% fwd`}</text>}
        </g>
      ))}
      {otherPts.length > 1 && <path className="cmp" d={line(otherPts)} />}
      <path className="mkt-l vol" d={line(ex.map((e, i) => [X(i), Y(e.atmIv)]))} />
      {ex.map((e, i) => (
        <g key={e.key} className={`pt${i === sel ? ' on' : ''}`} onClick={() => onSel(i)}>
          <circle className="hit" cx={X(i)} cy={Y(e.atmIv)} r={10} />
          <circle cx={X(i)} cy={Y(e.atmIv)} r={i === sel ? 4.5 : 3} />
          {i % every === 0 && <text className="ax" x={X(i)} y={M.t + ih + 16} textAnchor="middle">{daysLabel(e.days)}</text>}
        </g>
      ))}
    </>;
  }

  return (
    <div className="sfc">
      <div className="sfc-h">
        <b>{title}</b>
        <span className="sfc-leg">
          <span><i className="lg main" />{mode === 'odds' ? 'Chance inside' : 'ATM vol'}</span>
          {mode === 'vol' && <span><i className="lg fwdv" />Forward vol</span>}
          {cmp && <span><i className="lg cmp" />{cmp.sym}{mode === 'odds' ? ', same % range' : ''}</span>}
        </span>
      </div>
      <div className="sfc-plot" ref={ref}>
        {mode === 'odds' && !range
          ? <p className="sfc-empty">Draw a range (drag across the chart on the left, or type it in the sidebar) to see its chance on every date.</p>
          : w > 0 && <svg width={w} height={h} role="img" aria-label={title}>{body}</svg>}
      </div>
      <div className="sfc-f">{foot}</div>
    </div>
  );
}
