import type { ReactNode } from 'react';
import type { OptCurve, OptSeriesInfo } from '../types.ts';
import type { PerpData } from '../api.ts';
import { probBelowFn } from '../pricing.ts';
import { compactUsd, fmtPx, pct } from '../format.ts';

/*
 * Market data around a bet: Hyperliquid's perp (order book, funding, open interest) and Derive's options for the
 * chosen expiry (forward, implied vols, smile, term structure, the chain itself).
 */

const YEAR = 365 * 86_400_000;

/* ---------- Black-76 (undiscounted: Derive quotes in USD against the forward) ---------- */

function ncdf(x: number): number {
  // Abramowitz–Stegun 7.1.26
  const t = 1 / (1 + 0.3275911 * Math.abs(x) / Math.SQRT2);
  const y = 1 - (((((1.061405429 * t - 1.453152027) * t) + 1.421413741) * t - 0.284496736) * t + 0.254829592) * t * Math.exp(-(x * x) / 2);
  return x >= 0 ? (1 + y) / 2 : (1 - y) / 2;
}

function call76(F: number, K: number, T: number, v: number): number {
  const s = v * Math.sqrt(T);
  const d1 = (Math.log(F / K) + s * s / 2) / s;
  return F * ncdf(d1) - K * ncdf(d1 - s);
}

/** Implied vol from a call price, by bisection. Null when the price is outside no-arbitrage bounds. */
export function impliedVol(F: number, K: number, T: number, c: number): number | null {
  if (!(T > 0) || !(c > Math.max(F - K, 0) + 1e-9) || c >= F) return null;
  let lo = 0.005, hi = 6;
  for (let i = 0; i < 60; i++) {
    const mid = (lo + hi) / 2;
    if (call76(F, K, T, mid) > c) hi = mid; else lo = mid;
  }
  return (lo + hi) / 2;
}

const callDelta = (F: number, K: number, T: number, v: number) => ncdf((Math.log(F / K) + v * v * T / 2) / (v * Math.sqrt(T)));

interface SmilePt { k: number; iv: number; delta: number }

/** Implied vol per strike, from the call mark (put–call parity gives the put the same vol against the forward). */
function smile(c: OptCurve, now: number): SmilePt[] {
  const T = (c.expiry - now) / YEAR;
  const out: SmilePt[] = [];
  c.strikes.forEach((k, i) => {
    const iv = impliedVol(c.fwd, k, T, c.call[i]);
    if (iv != null && iv < 5) out.push({ k, iv, delta: callDelta(c.fwd, k, T, iv) });
  });
  return out;
}

/** IV at a call delta, interpolated between strikes (delta falls as strike rises). */
function ivAtDelta(pts: SmilePt[], d: number): number | null {
  for (let i = 0; i + 1 < pts.length; i++) {
    const a = pts[i], b = pts[i + 1];
    if ((a.delta - d) * (b.delta - d) <= 0 && a.delta !== b.delta) return a.iv + ((d - a.delta) / (b.delta - a.delta)) * (b.iv - a.iv);
  }
  return null;
}

/* ---------- small pieces ---------- */

function Stat({ k, v, title, cls = '' }: { k: string; v: ReactNode; title?: string; cls?: string }) {
  return <div className="mk-stat" title={title}><span className="k">{k}</span><span className={`v num ${cls}`}>{v}</span></div>;
}

const signedBps = (x: number) => `${x >= 0 ? '+' : '−'}${Math.abs(x * 1e4).toFixed(1)} bp`;
const signedPctN = (x: number, d = 2) => `${x >= 0 ? '+' : '−'}${Math.abs(x * 100).toFixed(d)}%`;
const volPts = (x: number) => `${x >= 0 ? '+' : '−'}${Math.abs(x * 100).toFixed(1)}`;

/** A tiny line chart in SVG. */
function Spark({ xs, ys, mark, fmtX, fmtY, label }: { xs: number[]; ys: number[]; mark?: number; fmtX: (v: number) => string; fmtY: (v: number) => string; label: string }) {
  if (xs.length < 2) return <div className="mk-spark empty-s">Not enough data</div>;
  const W = 300, H = 110, P = 6;
  const x0 = Math.min(...xs), x1 = Math.max(...xs), y0 = Math.min(...ys), y1 = Math.max(...ys);
  const pad = (y1 - y0) * 0.12 || y1 * 0.05 || 1;
  const x = (v: number) => P + ((v - x0) / (x1 - x0 || 1)) * (W - 2 * P);
  const y = (v: number) => P + ((y1 + pad - v) / (y1 - y0 + 2 * pad)) * (H - 2 * P);
  const d = xs.map((v, i) => `${i ? 'L' : 'M'}${x(v).toFixed(1)},${y(ys[i]).toFixed(1)}`).join('');
  return (
    <figure className="mk-spark">
      <svg viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" role="img" aria-label={label}>
        {mark != null && mark >= x0 && mark <= x1 && <line x1={x(mark)} x2={x(mark)} y1={P} y2={H - P} className="mk-mark" />}
        <path d={d} className="mk-line" />
        {xs.map((v, i) => <circle key={i} cx={x(v)} cy={y(ys[i])} r={1.8} className="mk-dot" />)}
      </svg>
      <figcaption>
        <span>{fmtX(x0)}</span><span className="mk-yr">{fmtY(y0)} – {fmtY(y1)}</span><span>{fmtX(x1)}</span>
      </figcaption>
    </figure>
  );
}

/* ---------- Hyperliquid order book (sits in the ladder column) ---------- */

export function PerpBook({ perp, dec, err }: { perp: PerpData | null; dec: number; err: string | null }) {
  if (!perp) return <p className="empty">{err ?? 'Loading Hyperliquid book…'}</p>;
  const asks = perp.asks.slice(0, 10), bids = perp.bids.slice(0, 10);
  const cum = (ls: typeof asks) => ls.reduce<number[]>((a, l) => [...a, (a.at(-1) ?? 0) + l.sz], []);
  const ca = cum(asks), cb = cum(bids);
  const max = Math.max(ca.at(-1) ?? 0, cb.at(-1) ?? 0, 1e-12);
  const best = { a: asks[0]?.px ?? 0, b: bids[0]?.px ?? 0 };
  const spread = best.a - best.b;
  const sz = (v: number) => (v >= 1000 ? compactUsd(v).slice(1) : v.toFixed(v >= 10 ? 1 : 3));
  const row = (l: { px: number; sz: number }, total: number, kind: 'ask' | 'bid') => (
    <div key={`${kind}${l.px}`} className={`bk-row ${kind}`}>
      <i className="bar" style={{ width: `${((total / max) * 100).toFixed(1)}%` }} />
      <span>{fmtPx(l.px, dec)}</span><span>{sz(l.sz)}</span><span>{sz(total)}</span>
    </div>
  );
  return (
    <>
      <div className="lad-head bk-head"><span>Price</span><span>Size</span><span>Total</span></div>
      <div className="bk-rows">
        <div className="bk-side asks">{asks.map((l, i) => row(l, ca[i], 'ask')).reverse()}</div>
        <div className="bk-mid num">
          <b>{fmtPx(perp.mid, dec)}</b>
          <span className="muted" title="Best ask minus best bid">spread {fmtPx(spread, dec)} · {(spread / perp.mid * 1e4).toFixed(1)} bp</span>
        </div>
        <div className="bk-side">{bids.map((l, i) => row(l, cb[i], 'bid'))}</div>
      </div>
      <div className="hint">Hyperliquid <b>{perp.coin}</b> perp, top 10 levels. Sizes in {perp.coin.replace(/^xyz:/, '')}. Read-only.</div>
    </>
  );
}

/* ---------- bottom tab: perp + options summary ---------- */

export function MarketInfo({ sym, perp, perpErr, spot, opt, series, now }: {
  sym: string; perp: PerpData | null; perpErr: string | null; spot: number;
  opt: OptSeriesInfo[]; series?: OptSeriesInfo; now: number;
}) {
  const c = series?.curve;
  const T = c ? (c.expiry - now) / YEAR : 0;
  const pts = c ? smile(c, now) : [];
  const atm = c ? c.atmIv : 0;
  const c25 = ivAtDelta(pts, 0.25), p25 = ivAtDelta(pts, 0.75);
  const atmIdx = c ? c.strikes.reduce((b, k, i) => (Math.abs(k - c.fwd) < Math.abs(c.strikes[b] - c.fwd) ? i : b), 0) : 0;
  const atmWidth = c && c.ask[atmIdx] > 0 && c.bid[atmIdx] > 0 ? (c.ask[atmIdx] - c.bid[atmIdx]) / c.call[atmIdx] : null;
  const term = opt.filter(s => s.expiry > now).sort((a, b) => a.expiry - b.expiry);
  const dec = spot >= 1000 ? 0 : spot >= 10 ? 2 : 4;

  return (
    <div className="mk-grid">
      <section className="mk-card">
        <header><b>Perp</b><span className="muted">Hyperliquid · {perp?.coin ?? sym}</span></header>
        {!perp ? <p className="empty">{perpErr ?? 'Loading…'}</p> : (
          <div className="mk-stats">
            <Stat k="Mark" v={fmtPx(perp.mark, dec)} />
            <Stat k="Oracle" v={fmtPx(perp.oracle, dec)} title="Hyperliquid's index of spot prices" />
            <Stat k="Premium" v={signedBps(perp.premium)} title="Perp price relative to the oracle, which drives funding" cls={perp.premium >= 0 ? 'up' : 'down'} />
            <Stat k="Funding 1h" v={signedPctN(perp.funding, 4)} title="Paid every hour. Positive: longs pay shorts" cls={perp.funding >= 0 ? 'up' : 'down'} />
            <Stat k="Funding APR" v={signedPctN(perp.funding * 24 * 365, 1)} title="Hourly rate × 24 × 365" />
            <Stat k="Open interest" v={compactUsd(perp.oiUsd)} title={`${perp.oi.toLocaleString('en-US', { maximumFractionDigits: 0 })} ${perp.coin.replace(/^xyz:/, '')}`} />
            <Stat k="24h volume" v={compactUsd(perp.dayVolUsd)} />
            <Stat k="24h change" v={signedPctN(perp.mark / perp.prevDayPx - 1)} cls={perp.mark >= perp.prevDayPx ? 'up' : 'down'} />
            <Stat k="Max leverage" v={`${perp.maxLeverage}×`} />
            {c && <Stat k="Perp vs forward" v={signedBps(perp.mark / c.fwd - 1)} title="Perp mark against Derive's forward for the selected expiry" />}
          </div>
        )}
      </section>

      <section className="mk-card">
        <header><b>Options</b><span className="muted">{c ? `Derive · ${new Date(c.expiry).toLocaleDateString(undefined, { month: 'short', day: 'numeric' })} expiry` : 'Pick a Derive expiry to see its options'}</span></header>
        {c && (
          <div className="mk-stats">
            <Stat k="Forward" v={fmtPx(c.fwd, dec)} />
            <Stat k="Basis" v={T > 0 ? signedPctN((c.fwd / spot - 1) / T, 1) : '—'} title="Forward over spot, annualized" />
            <Stat k="ATM vol" v={pct(atm)} />
            <Stat k="1σ move" v={`±${fmtPx(c.fwd * atm * Math.sqrt(T), dec)}`} title="Forward × ATM vol × √time" />
            <Stat k="25Δ risk reversal" v={c25 != null && p25 != null ? volPts(c25 - p25) : '—'} title="25-delta call vol minus 25-delta put vol, in vol points. Negative: the market pays up for downside protection" cls={c25 != null && p25 != null ? (c25 >= p25 ? 'up' : 'down') : ''} />
            <Stat k="25Δ butterfly" v={c25 != null && p25 != null ? volPts((c25 + p25) / 2 - atm) : '—'} title="Average 25-delta wing vol minus ATM vol: how fat the tails are priced" />
            <Stat k="Strikes" v={`${c.strikes.length} · ${fmtPx(c.strikes[0], 0)}–${fmtPx(c.strikes.at(-1)!, 0)}`} />
            <Stat k="ATM bid/ask" v={atmWidth != null ? pct(atmWidth) : '—'} title="ATM call bid/ask width as a share of its mark" />
          </div>
        )}
      </section>

      <section className="mk-card">
        <header><b>Vol smile</b><span className="muted">implied vol by strike{c ? '' : ' (no expiry selected)'}</span></header>
        <Spark xs={pts.map(p => p.k)} ys={pts.map(p => p.iv)} mark={c?.fwd} fmtX={v => fmtPx(v, 0)} fmtY={v => pct(v)} label="Implied volatility across strikes" />
      </section>

      <section className="mk-card">
        <header><b>Term structure</b><span className="muted">ATM vol by expiry</span></header>
        <Spark xs={term.map(s => (s.expiry - now) / 86_400_000)} ys={term.map(s => s.curve.atmIv)} mark={series ? (series.expiry - now) / 86_400_000 : undefined}
          fmtX={v => `${v < 1 ? `${Math.round(v * 24)}h` : `${v.toFixed(0)}d`}`} fmtY={v => pct(v)} label="ATM implied volatility across expiries" />
      </section>
    </div>
  );
}

/* ---------- bottom tab: the option chain ---------- */

export function OptionChain({ series, now }: { series?: OptSeriesInfo; now: number }) {
  if (!series) return <p className="empty">Pick a Derive expiry (not a practice market) to see its option chain.</p>;
  const c = series.curve;
  const T = (c.expiry - now) / YEAR;
  const below = probBelowFn(c);
  const atm = c.strikes.reduce((b, k, i) => (Math.abs(k - c.fwd) < Math.abs(c.strikes[b] - c.fwd) ? i : b), 0);
  const q = (v: number) => (v > 0 ? fmtPx(v, v >= 100 ? 0 : 2) : '—');
  return (
    <table className="chain">
      <thead><tr>
        <th className="r">Call bid</th><th className="r">Call mark</th><th className="r">Call ask</th>
        <th className="r" title="Implied vol from the call mark">IV</th>
        <th className="c">Strike</th>
        <th className="r" title="Put mark from put–call parity: call − (forward − strike)">Put mark</th>
        <th className="r" title="Market-implied chance of settling above the strike">P(above)</th>
        <th className="r" title="Call delta">Δ call</th>
        <th className="r" title="Derive taker fee per contract">Fee</th>
      </tr></thead>
      <tbody>
        {c.strikes.map((k, i) => {
          const iv = impliedVol(c.fwd, k, T, c.call[i]);
          const put = c.call[i] - (c.fwd - k);
          return (
            <tr key={k} className={`${i === atm ? 'atm' : ''} ${k < c.fwd ? 'itm' : ''}`}>
              <td className="r num">{q(c.bid[i])}</td>
              <td className="r num">{q(c.call[i])}</td>
              <td className="r num">{q(c.ask[i])}</td>
              <td className="r num">{iv != null ? pct(iv) : '—'}</td>
              <td className="c num strike">{fmtPx(k, 0)}</td>
              <td className="r num">{q(Math.max(put, 0))}</td>
              <td className="r num">{pct(Math.max(0, 1 - below(k)))}</td>
              <td className="r num">{iv != null ? callDelta(c.fwd, k, T, iv).toFixed(2) : '—'}</td>
              <td className="r num muted">{q(c.fee[i])}</td>
            </tr>
          );
        })}
      </tbody>
    </table>
  );
}
