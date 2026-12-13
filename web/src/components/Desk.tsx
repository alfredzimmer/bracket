import { type ReactNode, useEffect, useMemo, useRef, useState } from 'react';
import { type AdminBet, type DeskData, type DeskSeries, api } from '../api.ts';
import { compactUsd, dur, fmtPx, fmtWhen, usd } from '../format.ts';
import { niceStep } from '../pricing.ts';
import { TopNav } from './Nav.tsx';

const VENUE: Record<string, string> = { derive: 'Derive', hypercall: 'Hypercall' };
const YEAR_MS = 365 * 24 * 3_600_000;
const pctOrDash = (v: number | null, d = 1) => (v == null ? '—' : `${(v * 100).toFixed(d)}%`);
const signed = (v: number) => `${v >= 0 ? '+' : '−'}${usd(Math.abs(v))}`;
const dec = (v: number) => (v >= 1000 ? 0 : v >= 10 ? 1 : 2);

/** Width of an element, kept current as it resizes. */
function useWidth<T extends HTMLElement>(): [React.RefObject<T | null>, number] {
  const ref = useRef<T>(null);
  const [w, setW] = useState(0);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const ro = new ResizeObserver(() => setW(el.clientWidth));
    ro.observe(el);
    setW(el.clientWidth);
    return () => ro.disconnect();
  }, []);
  return [ref, w];
}

const money = (v: number) => `${v < 0 ? '−' : ''}$${usd(Math.abs(v))}`;
const shortMoney = (v: number) => `${v < 0 ? '−' : ''}${compactUsd(Math.abs(v))}`;

/** House profit or loss if the expiry settled at each price: as booked (stakes − payouts) and with the shadow
 *  hedge. Hover for the numbers at any price. */
function Profile({ s, now }: { s: DeskSeries; now: number }) {
  const [box, W] = useWidth<HTMLDivElement>();
  const [hover, setHover] = useState<number | null>(null);
  const sd = s.fwd * s.atmIv * Math.sqrt(Math.max(s.expiry - now, 60_000) / YEAR_MS);
  const idx = s.grid.map((_, i) => i).filter(i => Math.abs(s.grid[i] - s.fwd) <= 4 * sd);
  if (idx.length < 2) return null;
  const xs = idx.map(i => s.grid[i]);
  const unhedged = idx.map(i => s.stakes - s.liab[i]);
  const hedged = idx.map(i => s.cash + s.hedge[i] - s.liab[i]);
  const full = idx.map(i => s.fullHedge.profile[i] ?? NaN);
  const hasFull = s.fullHedge.trades.length > 0 && full.every(Number.isFinite);

  const H = 210, L = 64, R = 14, T = 14, B = 26;
  const pw = Math.max(W - L - R, 10), ph = H - T - B;
  const all = [...unhedged, ...hedged, ...(hasFull ? full : [])];
  let yMin = Math.min(...all, -s.limit * 1.1, 0), yMax = Math.max(...all, 0);
  const padY = (yMax - yMin) * 0.06 || 1;
  yMin -= padY; yMax += padY;
  const x = (v: number) => L + ((v - xs[0]) / (xs.at(-1)! - xs[0])) * pw;
  const y = (v: number) => T + ((yMax - v) / (yMax - yMin)) * ph;
  const path = (vs: number[]) => vs.map((v, i) => `${i ? 'L' : 'M'}${x(xs[i]).toFixed(1)},${y(v).toFixed(1)}`).join('');

  const ys = niceStep((yMax - yMin) / 4);
  const yTicks: number[] = [];
  for (let v = Math.ceil(yMin / ys) * ys; v <= yMax; v += ys) yTicks.push(v);
  const xsStep = niceStep((xs.at(-1)! - xs[0]) / Math.max(2, Math.floor(pw / 110)));
  const xTicks: number[] = [];
  for (let v = Math.ceil(xs[0] / xsStep) * xsStep; v <= xs.at(-1)!; v += xsStep) xTicks.push(v);
  const pxDec = (v: number) => (v >= 100 ? 0 : v >= 1 ? 2 : 4);

  const onMove = (e: React.PointerEvent<SVGSVGElement>) => {
    const px = e.clientX - e.currentTarget.getBoundingClientRect().left;
    if (px < L || px > L + pw) return setHover(null);
    let best = 0;
    for (let i = 1; i < xs.length; i++) if (Math.abs(x(xs[i]) - px) < Math.abs(x(xs[best]) - px)) best = i;
    setHover(best);
  };
  const h = hover;
  // Direct labels at the right end of each line, nudged apart so they never overlap.
  const ends = [
    { key: 'h', text: 'shadow hedge', y: y(hedged.at(-1)!), cls: 'pf-end-h' },
    { key: 'u', text: 'bets only', y: y(unhedged.at(-1)!), cls: 'pf-end-u' },
    ...(hasFull ? [{ key: 'f', text: 'fully hedged', y: y(full.at(-1)!), cls: 'pf-end-f' }] : []),
  ].sort((a, b) => a.y - b.y);
  for (let i = 1; i < ends.length; i++) ends[i].y = Math.max(ends[i].y, ends[i - 1].y + 12);

  return (
    <figure className="profile">
      <figcaption className="pf-head">
        <b>P&L at settlement, by settlement price</b>
        <span><i className="sw pf-h" />With shadow hedge</span>
        <span><i className="sw pf-u" />Bets only</span>
        {hasFull && <span><i className="sw pf-f" />Fully hedged on {VENUE[s.venue]}</span>}
        <span><i className="sw pf-l" />Loss limit</span>
      </figcaption>
      <div className="pf-box" ref={box}>
        {W > 0 && (
          <svg width={W} height={H} onPointerMove={onMove} onPointerLeave={() => setHover(null)}
            role="img" aria-label={`${s.sym} house profit or loss at each settlement price from ${fmtPx(xs[0], 0)} to ${fmtPx(xs.at(-1)!, 0)}, with and without the shadow hedge`}>
            {yTicks.map(v => (
              <g key={v}>
                <line x1={L} x2={L + pw} y1={y(v)} y2={y(v)} className={v === 0 ? 'pf-zero' : 'pf-grid'} />
                <text x={L - 8} y={y(v)} className="pf-ax" textAnchor="end" dominantBaseline="middle">{shortMoney(v)}</text>
              </g>
            ))}
            {xTicks.map(v => (
              <text key={v} x={x(v)} y={H - 8} className="pf-ax" textAnchor="middle">{fmtPx(v, pxDec(xsStep))}</text>
            ))}
            <line x1={L} x2={L + pw} y1={y(-s.limit)} y2={y(-s.limit)} className="pf-limit" />
            <text x={L + pw - 4} y={y(-s.limit) - 5} className="pf-note pf-note-limit" textAnchor="end">−{compactUsd(s.limit)} limit</text>
            <line x1={x(s.fwd)} x2={x(s.fwd)} y1={T} y2={T + ph} className="pf-fwd" />
            <text x={x(s.fwd) + 5} y={T + 10} className="pf-note">forward {fmtPx(s.fwd, pxDec(s.fwd))}</text>
            <path d={path(unhedged)} className="pf-unhedged" />
            <path d={path(hedged)} className="pf-hedged" />
            {hasFull && <path d={path(full)} className="pf-full" />}
            {ends.map(e => <text key={e.key} x={L + pw - 4} y={e.y - 5} className={`pf-end ${e.cls}`} textAnchor="end">{e.text}</text>)}
            {h != null && (
              <g>
                <line x1={x(xs[h])} x2={x(xs[h])} y1={T} y2={T + ph} className="pf-cross" />
                <circle cx={x(xs[h])} cy={y(unhedged[h])} r={4} className="pf-dot-u" />
                <circle cx={x(xs[h])} cy={y(hedged[h])} r={4} className="pf-dot-h" />
                {hasFull && <circle cx={x(xs[h])} cy={y(full[h])} r={4} className="pf-dot-f" />}
              </g>
            )}
          </svg>
        )}
        {h != null && (
          <div className="pf-tip" style={x(xs[h]) > L + pw / 2 ? { right: W - x(xs[h]) + 12, top: T } : { left: x(xs[h]) + 12, top: T }}>
            <div className="muted">Settles at <b className="num">{fmtPx(xs[h], pxDec(xs[h]))}</b></div>
            <div><i className="sw pf-h" />With hedge <b className={`num ${hedged[h] >= 0 ? 'up' : 'down'}`}>{money(hedged[h])}</b></div>
            <div><i className="sw pf-u" />Bets only <b className={`num ${unhedged[h] >= 0 ? 'up' : 'down'}`}>{money(unhedged[h])}</b></div>
            {hasFull && <div><i className="sw pf-f" />Fully hedged <b className={`num ${full[h] >= 0 ? 'up' : 'down'}`}>{money(full[h])}</b></div>}
          </div>
        )}
      </div>
    </figure>
  );
}

/** What covering this expiry's whole book on the venue would take right now, and the house P&L with it on. */
function FullHedgePanel({ s }: { s: DeskSeries }) {
  const f = s.fullHedge;
  const venue = VENUE[s.venue] ?? s.venue;
  if (s.bets === 0) return null;
  if (f.trades.length === 0) {
    return (
      <div className="fh">
        <div className="fh-head"><b>Full hedge on {venue}</b><span className="muted">{f.skipped.length ? `nothing tradeable: ${f.skipped.join('; ')}` : 'the shadow hedge already covers the book'}</span></div>
      </div>
    );
  }
  const buys = f.trades.filter(t => t.qty > 0).length;
  const unquoted = f.skipped.filter(x => x.includes(': no '));
  return (
    <div className="fh">
      <div className="fh-head">
        <b>Full hedge on {venue}</b>
        <span className="muted">covering the whole book now at live bid/ask · shown, not traded</span>
      </div>
      <div className="dk-stats fh-stats">
        {stat('Cost to put on', money(f.cost), 'Spread crossed against marks plus venue fees')}
        {stat('Worst case after', f.worst > 0 ? `lose ${money(f.worst)}` : 'no loss', 'Worst house result at any settlement price with the full hedge on', f.worst > s.limit ? 'down' : f.worst <= 0 ? 'up' : '')}
        {stat('P&L now, fully hedged', money(s.pnl - f.cost), 'House P&L at marks today, less what the hedge gives up to the spread and fees', s.pnl - f.cost >= 0 ? 'up' : 'down')}
        {stat('Trades', `${f.trades.length} (${buys} buy · ${f.trades.length - buys} sell)`)}
      </div>
      {unquoted.length > 0 && (
        <p className="fh-note warn">Incomplete: {unquoted.length} {unquoted.length === 1 ? 'leg has' : 'legs have'} no quote on {venue} for either a call or a put, so that part of the book stays uncovered.</p>
      )}
      {f.worst > s.worstHedged + 1 && (
        <p className="fh-note">Here a full hedge leaves a <b>bigger</b> worst case than the current book: its cost{f.cost > Math.abs(s.pnl) ? ' (mostly spread and fees)' : ''} outweighs the risk it removes. That's why the shadow hedger only hedges part of the way, or none.</p>
      )}
      <details className="fh-trades">
        <summary>Show the {f.trades.length} trades</summary>
        <div className="tbl-wrap"><table className="narrow">
          <thead><tr><th>Side</th><th>Instrument</th><th className="r">Qty</th><th className="r">Price</th><th className="r">Mark</th><th className="r">Fee</th><th className="r">Cash</th></tr></thead>
          <tbody>
            {f.trades.map(t => (
              <tr key={t.instrument}>
                <td><span className={`pill ${t.qty > 0 ? 'in' : 'out'}`}>{t.qty > 0 ? 'Buy' : 'Sell'}</span></td>
                <td className="num">{t.instrument}</td>
                <td className="r num">{Math.abs(t.qty).toFixed(4)}</td>
                <td className="r num">{fmtPx(t.price, dec(t.price))}</td>
                <td className="r num muted">{fmtPx(t.mark, dec(t.mark))}</td>
                <td className="r num">{usd(t.fee)}</td>
                <td className={`r num ${t.qty > 0 ? 'down' : 'up'}`}>{signed(-(t.qty * t.price) - t.fee)}</td>
              </tr>
            ))}
          </tbody>
        </table></div>
        {f.skipped.length > 0 && <p className="fh-skip muted">Skipped: {f.skipped.join('; ')}</p>}
        <p className="fh-skip muted">Listed strikes rarely match a bet's edges, so each bet is covered by the condor on the strikes around it, which pays at least as much as the bet everywhere. Buying that extra coverage costs more than the stake, so a full hedge shows a loss at prices where no bet wins (the flat ends of the purple line).</p>
      </details>
    </div>
  );
}

/** Worst loss at any settlement price against the per-expiry limit, with and without the hedge. */
function RiskBar({ s }: { s: DeskSeries }) {
  const hedged = Math.max(0, s.worstHedged), unhedged = Math.max(0, s.worstUnhedged);
  const full = s.fullHedge.trades.length ? Math.max(0, s.fullHedge.worst) : null;
  const scale = Math.max(hedged, unhedged, full ?? 0, s.limit) * 1.12 || 1;
  const over = hedged > s.limit;
  const at = (v: number) => `${(v / scale) * 100}%`;
  return (
    <div className="risk">
      <div className="risk-k">
        <span>Worst case at settlement</span>
        {over ? <span className="pill st-lost">over limit</span> : <span className="pill st-won">within limit</span>}
      </div>
      <div className="risk-v num">
        {hedged > 0 ? <>lose <b className={over ? 'down' : ''}>{money(hedged)}</b></> : <b className="up">no loss at any price</b>}
        <span className="muted"> with hedge · {unhedged > 0 ? `${money(unhedged)} bets only` : 'no loss bets only'}</span>
      </div>
      <div className="risk-bar" role="img" aria-label={`Worst loss ${money(hedged)} with hedge, ${money(unhedged)} without, limit ${money(s.limit)}`}>
        <span className={`risk-fill${over ? ' over' : ''}`} style={{ width: at(hedged) }} />
        <span className="risk-mark" style={{ left: at(unhedged) }} title={`Bets only: ${money(unhedged)}`} />
        <span className="risk-limit" style={{ left: at(s.limit) }} title={`Limit ${money(s.limit)}`} />
        {full != null && <span className="risk-full" style={{ left: at(full) }} title={`Fully hedged: ${money(full)}`} />}
      </div>
      <div className="risk-legend"><span><i className="sw risk-sw-fill" />with hedge</span><span><i className="sw risk-sw-mark" />bets only</span><span><i className="sw risk-sw-limit" />limit {compactUsd(s.limit)}</span>{full != null && <span><i className="sw risk-sw-full" />fully hedged</span>}</div>
    </div>
  );
}

const stat = (k: string, v: ReactNode, title?: string, cls = '') => (
  <div className="dk-stat" title={title}><span className="k">{k}</span><span className={`v num ${cls}`}>{v}</span></div>
);

function SeriesCard({ s, now }: { s: DeskSeries; now: number }) {
  return (
    <article className="dk-card">
      <header>
        <b>{s.sym}</b>
        <span className="muted">settles {fmtWhen(s.expiry)} · in {dur(s.expiry - now)} · {VENUE[s.venue]} options</span>
        {!s.open && <span className="pill st-closed">closed for settlement</span>}
      </header>
      <div className="dk-top">
        <div className="dk-pnl" title="Cash in hand + hedges at option marks − what open bets are worth at option marks">
          <span className="k">House P&L now</span>
          <span className={`big num ${s.pnl >= 0 ? 'up' : 'down'}`}>{money(s.pnl)}</span>
          <span className="muted">if every bet and hedge were closed at today's option prices</span>
        </div>
        <RiskBar s={s} />
      </div>
      <div className="dk-groups">
        <div className="dk-group">
          <span className="dk-gk">Bets</span>
          <div className="dk-stats">
            {stat('Open bets', s.bets)}
            {stat('Stakes taken', money(s.stakes))}
            {stat('Owed at marks', money(s.liabValue), 'What the open bets are worth to the bettors right now, at option marks')}
          </div>
        </div>
        <div className="dk-group">
          <span className="dk-gk">Shadow hedge</span>
          <div className="dk-stats">
            {stat('Hedge P&L', money(s.hedgePnl), 'Shadow positions at marks (perp at the forward) minus what they cost, less fees', s.hedgePnl >= 0 ? 'up' : 'down')}
            {stat('Fees paid', money(s.fees), 'Simulated Derive taker fees, including the $0.50 per order')}
            {stat('Spread paid', money(s.slippage), 'Σ (fill − mark) × qty: the cost of crossing the bid/ask')}
          </div>
        </div>
      </div>
      <FullHedgePanel s={s} />
      <Profile s={s} now={now} />
      {s.positions.length > 0 && (
        <div className="tbl-wrap"><table className="narrow">
          <thead><tr><th>Hedge position</th><th className="r">Qty</th><th className="r">Avg price</th><th className="r">Mark</th><th className="r">P&L</th></tr></thead>
          <tbody>
            {s.positions.filter(p => Math.abs(p.qty) > 1e-9).map(p => (
              <tr key={p.instrument}>
                <td className="num">{p.instrument}</td>
                <td className={`r num ${p.qty >= 0 ? 'up' : 'down'}`}>{p.qty.toFixed(4)}</td>
                <td className="r num">{fmtPx(p.cost / p.qty, dec(Math.abs(p.cost / p.qty)))}</td>
                <td className="r num">{fmtPx(p.mark, dec(p.mark))}</td>
                <td className={`r num ${p.value - p.cost >= 0 ? 'up' : 'down'}`}>{signed(p.value - p.cost)}</td>
              </tr>
            ))}
          </tbody>
        </table></div>
      )}
    </article>
  );
}

const OPEN_KEY = 'bracket.desk.open';

/** One market's slice of the house book: totals across its expiries, expanding to an expiry card each. */
function MarketRow({ sym, series, now, open, onToggle }: { sym: string; series: DeskSeries[]; now: number; open: boolean; onToggle: () => void }) {
  const active = series.filter(s => s.bets > 0 || s.positions.length > 0);
  const sum = (f: (s: DeskSeries) => number) => series.reduce((a, s) => a + f(s), 0);
  const pnl = sum(s => s.pnl);
  const worst = sum(s => Math.max(0, s.worstHedged));
  const over = series.filter(s => s.worstHedged > s.limit).length;
  const fullWorst = sum(s => Math.max(0, s.bets ? (s.fullHedge.trades.length ? s.fullHedge.worst : s.worstHedged) : 0));
  const venues = [...new Set(series.map(s => VENUE[s.venue] ?? s.venue))].join(', ');
  return (
    <div className={`mk${open ? ' open' : ''}`}>
      <button className="mk-row" onClick={onToggle} aria-expanded={open} disabled={active.length === 0}>
        <svg className="mk-chev" width="10" height="10" viewBox="0 0 10 10" aria-hidden="true"><path d="M3.5 2 6.5 5 3.5 8" fill="none" stroke="currentColor" strokeWidth="1.5" /></svg>
        <span className="mk-sym"><b>{sym}</b><span className="muted">{venues} options</span></span>
        <span className="mk-cell"><span className="k">Expiries</span><span className="num">{active.length} <span className="muted">/ {series.length}</span></span></span>
        <span className="mk-cell"><span className="k">Open bets</span><span className="num">{sum(s => s.bets)}</span></span>
        <span className="mk-cell"><span className="k">Staked</span><span className="num">{money(sum(s => s.stakes))}</span></span>
        <span className="mk-cell"><span className="k">House P&L now</span><span className={`num ${pnl >= 0 ? 'up' : 'down'}`}>{money(pnl)}</span></span>
        <span className="mk-cell"><span className="k">Worst case</span><span className={`num ${over ? 'down' : ''}`}>{worst > 0 ? `−${money(worst)}` : '$0.00'}</span></span>
        <span className="mk-cell"><span className="k">Over limit</span>{over ? <span className="pill st-lost">{over}</span> : <span className="muted num">0</span>}</span>
        <span className="mk-cell"><span className="k">Fully hedged worst</span><span className="num">{fullWorst > 0 ? `−${money(fullWorst)}` : '$0.00'}</span></span>
        <span className="mk-cell"><span className="k">Full hedge cost</span><span className="num">{money(sum(s => (s.bets ? s.fullHedge.cost : 0)))}</span></span>
      </button>
      {open && active.length > 0 && (
        <div className="dk-cards">{active.map(s => <SeriesCard key={`${s.sym}:${s.expiry}`} s={s} now={now} />)}</div>
      )}
    </div>
  );
}

/** Which markets are expanded, remembered in this browser. */
function useOpenMarkets(): [Set<string>, (sym: string) => void, (syms: string[]) => void] {
  const [open, setOpen] = useState<Set<string>>(() => {
    try { return new Set(JSON.parse(localStorage.getItem(OPEN_KEY) ?? '[]')); } catch { return new Set(); }
  });
  const save = (s: Set<string>) => { try { localStorage.setItem(OPEN_KEY, JSON.stringify([...s])); } catch {} return s; };
  const toggle = (sym: string) => setOpen(o => { const n = new Set(o); n.has(sym) ? n.delete(sym) : n.add(sym); return save(n); });
  const setAll = (syms: string[]) => setOpen(save(new Set(syms)));
  return [open, toggle, setAll];
}

type BetSort = 'new' | 'payout' | 'stake' | 'value' | 'expiry';
const PAGE = 100;

/** Every open bet from every trader. Read-only: the admin watches, nothing here changes a bet. */
function AllBets() {
  const [rows, setRows] = useState<AdminBet[] | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [sym, setSym] = useState('all');
  const [style, setStyle] = useState('all');
  const [q, setQ] = useState('');
  const [sort, setSort] = useState<BetSort>('new');
  const [shown, setShown] = useState(PAGE);
  const [now, setNow] = useState(Date.now());

  useEffect(() => {
    let alive = true;
    const load = () => api.adminBets()
      .then(r => { if (alive) { setRows(r.bets); setNow(r.t); setErr(null); } })
      .catch(e => alive && setErr((e as Error).message));
    load();
    const i = setInterval(load, 15_000);
    return () => { alive = false; clearInterval(i); };
  }, []);
  useEffect(() => setShown(PAGE), [sym, style, q, sort]);

  const syms = useMemo(() => [...new Set(rows?.map(r => r.bet.sym))].sort(), [rows]);
  const styles = useMemo(() => [...new Set(rows?.map(r => r.style))].sort(), [rows]);
  const list = useMemo(() => {
    const term = q.trim().toLowerCase();
    const f = (rows ?? []).filter(r => (sym === 'all' || r.bet.sym === sym) && (style === 'all' || r.style === style) && (!term || r.trader.toLowerCase().includes(term)));
    const key = (r: AdminBet) => sort === 'payout' ? r.bet.payout : sort === 'stake' ? r.bet.stake : sort === 'value' ? r.value : sort === 'expiry' ? -r.bet.expiresAt : r.bet.createdAt;
    return f.sort((a, b) => key(b) - key(a));
  }, [rows, sym, style, q, sort]);
  const tot = list.reduce((a, r) => ({ stake: a.stake + r.bet.stake, payout: a.payout + r.bet.payout, value: a.value + r.value }), { stake: 0, payout: 0, value: 0 });

  if (err) return <div className="banner">{err}</div>;
  if (!rows) return <p className="empty">Loading every open bet…</p>;
  return (
    <>
      <div className="ab-bar">
        <select value={sym} onChange={e => setSym(e.target.value)} aria-label="Market">
          <option value="all">All markets</option>{syms.map(s => <option key={s}>{s}</option>)}
        </select>
        <select value={style} onChange={e => setStyle(e.target.value)} aria-label="Trader type">
          <option value="all">All traders</option>{styles.map(s => <option key={s}>{s}</option>)}
        </select>
        <input placeholder="Find a trader" value={q} onChange={e => setQ(e.target.value)} aria-label="Find a trader" />
        <div className="seg" role="radiogroup" aria-label="Sort">
          <span className="seg-k">Sort</span>
          {([['new', 'Newest'], ['payout', 'Payout'], ['stake', 'Stake'], ['value', 'Worth now'], ['expiry', 'Settles first']] as const).map(([k, l]) => (
            <button key={k} role="radio" aria-checked={sort === k} className={sort === k ? 'on' : ''} onClick={() => setSort(k)}>{l}</button>
          ))}
        </div>
        <span className="muted num ab-sum">{list.length} bets · {money(tot.stake)} staked · {money(tot.payout)} max payout · worth {money(tot.value)} now</span>
      </div>
      <div className="tbl-wrap ab-wrap"><table>
        <thead><tr>
          <th>Opened</th><th>Trader</th><th>Type</th><th>Market</th><th>Settles</th><th>Side</th><th className="r">Range</th>
          <th className="r">Stake</th><th className="r">Mult</th><th className="r">Payout</th>
          <th className="r" title="What the bet is worth to the trader now, at option marks (the model's price for practice bets)">Worth now</th>
          <th className="r" title="Stake − worth now: positive when the house is ahead on this bet">House</th>
        </tr></thead>
        <tbody>
          {list.slice(0, shown).map(({ bet: b, trader, style: st, value }) => {
            const d = b.lo >= 100 ? 0 : b.lo >= 1 ? 2 : 4;
            const house = b.stake - value;
            return (
              <tr key={b.id}>
                <td className="num muted">{dur(now - b.createdAt)} ago</td>
                <td className="num">{trader}</td>
                <td className={st === 'human' ? '' : 'muted'}>{st}</td>
                <td><b>{b.sym}</b>{b.kind === 'model' && <span className="muted"> practice</span>}</td>
                <td className="num muted">{fmtWhen(b.expiresAt)}</td>
                <td><span className={`pill ${b.side}`}>{b.side === 'in' ? 'Inside' : 'Outside'}</span></td>
                <td className="r num">{fmtPx(b.lo, d)}–{fmtPx(b.hi, d)}</td>
                <td className="r num">{usd(b.stake)}</td>
                <td className="r num">{b.mult.toFixed(2)}×</td>
                <td className="r num">{usd(b.payout)}</td>
                <td className="r num">{usd(value)}</td>
                <td className={`r num ${house >= 0 ? 'up' : 'down'}`}>{signed(house)}</td>
              </tr>
            );
          })}
        </tbody>
      </table></div>
      {list.length > shown && <button className="ghost ab-more" onClick={() => setShown(n => n + PAGE)}>Show {Math.min(PAGE, list.length - shown)} more of {list.length - shown}</button>}
    </>
  );
}

/** The whole house at a glance: every live expiry added up, plus what settled expiries made. */
function Overview({ d }: { d: DeskData }) {
  const live = d.series;
  const sum = (f: (s: DeskSeries) => number) => live.reduce((a, s) => a + f(s), 0);
  const worst = sum(s => Math.max(0, s.worstHedged));
  const over = live.filter(s => s.worstHedged > s.limit).length;
  const fullWorst = sum(s => Math.max(0, s.bets ? (s.fullHedge.trades.length ? s.fullHedge.worst : s.worstHedged) : 0));
  const fullCost = sum(s => (s.bets ? s.fullHedge.cost : 0));
  const settled = d.results.reduce((a, r) => a + r.stakes - r.paid_out + r.hedge_payoff - r.hedge_cost - r.hedge_fees, 0);
  const tile = (k: string, v: ReactNode, sub: ReactNode, title: string, cls = '') => (
    <div className="ov-tile" title={title}>
      <span className="k">{k}</span>
      <span className={`v num ${cls}`}>{v}</span>
      <span className="sub">{sub}</span>
    </div>
  );
  const pnl = sum(s => s.pnl);
  return (
    <div className="ov">
      {tile('House P&L now', money(pnl), `across ${live.filter(s => s.bets > 0).length} expiries with bets`, 'Sum over live expiries of cash + hedges − open bets, all at option marks', pnl >= 0 ? 'up' : 'down')}
      {tile('Open bets', sum(s => s.bets), `${money(sum(s => s.stakes))} staked`, 'Open options-backed bets and the stakes the house holds for them')}
      {tile('Worst case', worst > 0 ? `−${money(worst)}` : '$0.00', over ? <span className="down">{over} {over === 1 ? 'expiry' : 'expiries'} over the limit</span> : 'every expiry within the limit', 'Each expiry\'s worst loss at settlement with its hedge, added up (the worst price for each, independently)', over ? 'down' : '')}
      {tile('Fully hedged on Derive', fullWorst > 0 ? `−${money(fullWorst)}` : '$0.00', `worst case · costs ${money(fullCost)} to put on`, 'If every expiry were hedged all the way on the venue at live quotes now: each one\'s worst loss, added up, and what the hedges would give up to spread and fees', fullWorst > worst ? 'down' : '')}
      {tile('Hedging cost', money(sum(s => s.fees + s.slippage)), `${money(sum(s => s.fees))} fees · ${money(sum(s => s.slippage))} spread`, 'What the shadow hedger has given up so far on live expiries: venue fees plus crossing the bid/ask')}
      {tile('Settled P&L', money(settled), `${d.results.length} settled ${d.results.length === 1 ? 'expiry' : 'expiries'}, with hedges`, 'House result on expiries that have settled: stakes − payouts + what the hedge made', settled >= 0 ? 'up' : 'down')}
    </div>
  );
}

export function Desk() {
  const [d, setD] = useState<DeskData | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [venue, setVenue] = useState('all');

  useEffect(() => {
    let alive = true;
    const load = () => api.desk().then(r => { if (alive) { setD(r); setErr(null); } }).catch(e => alive && setErr((e as Error).message));
    load();
    const i = setInterval(load, 10_000);
    return () => { alive = false; clearInterval(i); };
  }, []);

  const now = d?.t ?? Date.now();
  const [openMk, toggleMk, setOpenMk] = useOpenMarkets();
  const markets = useMemo(() => {
    const m = new Map<string, DeskSeries[]>();
    for (const s of d?.series ?? []) m.set(s.sym, [...(m.get(s.sym) ?? []), s]);
    return [...m.entries()];
  }, [d]);
  const withBets = markets.filter(([, ss]) => ss.some(s => s.bets > 0 || s.positions.length > 0)).map(([sym]) => sym);
  const spreads = d?.spreads.filter(r => venue === 'all' || r.venue === venue) ?? [];

  return (
    <div className="app desk">
      <TopNav active="desk" admin right={<span className="badge">Shadow only · nothing is sent to Derive</span>} />
      {err && <div className="banner">{err}</div>}
      {!d ? <p className="empty">Loading the desk…</p> : (
        <>
          <section className="dk-sec">
            <div className="panel-h"><b>House overview</b><span className="num">live · refreshes every 10 s</span></div>
            <Overview d={d} />
          </section>

          <section className="dk-sec">
            <div className="panel-h"><b>All open bets</b><span className="num">every trader · read-only · refreshes every 15 s</span></div>
            <AllBets />
          </section>

          <section className="dk-sec">
            <div className="panel-h"><b>House book · shadow hedger</b><span className="num">limit {compactUsd(d.riskLimit)} worst-case loss per expiry</span></div>
            <ol className="dk-steps">
              <li><b>Price</b><span>Every bet is quoted at fair value, read off {VENUE.derive}'s option prices. No fee.</span></li>
              <li><b>Cover</b><span>Each bet maps to a condor on listed strikes. It covers an inside bet; an outside bet is $1 cash minus one.</span></li>
              <li><b>Net</b><span>So an expiry's whole book is net options per strike. Opposite bets cancel for free.</span></li>
              <li><b>Hedge</b><span>Past the {compactUsd(d.riskLimit)} worst-case limit, trade only the fraction that saves more than its spread and fees. Otherwise carry the risk.</span></li>
            </ol>
            <p className="dk-foot">Fills are simulated against live quotes. Nothing is sent to the venue.</p>
            <div className="mk-bar">
              <b>By market</b>
              <span className="muted">{markets.length} markets · click one to see its expiries</span>
              <button className="ghost" onClick={() => setOpenMk(withBets)}>Expand all</button>
              <button className="ghost" onClick={() => setOpenMk([])}>Collapse all</button>
            </div>
            {markets.length === 0
              ? <p className="empty">No options-backed markets are live right now.</p>
              : <div className="mk-list">{markets.map(([sym, ss]) => <MarketRow key={sym} sym={sym} series={ss} now={now} open={openMk.has(sym)} onToggle={() => toggleMk(sym)} />)}</div>}
          </section>

          <section className="dk-sec">
            <div className="panel-h"><b>Shadow fills</b><span className="num">latest {d.fills.length}</span></div>
            {d.fills.length === 0 ? <p className="empty">No shadow trades yet.</p> : (
              <div className="tbl-wrap"><table>
                <thead><tr><th>When</th><th>Instrument</th><th className="r">Qty</th><th className="r">Price</th><th className="r">Mark</th><th className="r">Spread paid</th><th className="r">Fee</th><th>Why</th></tr></thead>
                <tbody>
                  {d.fills.map(f => (
                    <tr key={f.id}>
                      <td className="num muted">{fmtWhen(f.t)}</td>
                      <td className="num">{f.instrument}</td>
                      <td className={`r num ${f.qty >= 0 ? 'up' : 'down'}`}>{f.qty.toFixed(4)}</td>
                      <td className="r num">{fmtPx(f.price, dec(f.price))}</td>
                      <td className="r num">{fmtPx(f.mark, dec(f.mark))}</td>
                      <td className="r num">{usd((f.price - f.mark) * f.qty)}</td>
                      <td className="r num">{usd(f.fee)}</td>
                      <td className="muted">{f.note}</td>
                    </tr>
                  ))}
                </tbody>
              </table></div>
            )}
          </section>

          <section className="dk-sec">
            <div className="panel-h"><b>Settled expiries</b><span className="num">house result with and without the hedge</span></div>
            {d.results.length === 0 ? <p className="empty">No options-backed expiry has settled with bets on it yet.</p> : (
              <div className="tbl-wrap"><table>
                <thead><tr>
                  <th>Expiry</th><th>Market</th><th className="r">Settled at</th><th className="r">Bets</th><th className="r">Stakes</th><th className="r">Paid out</th>
                  <th className="r">Unhedged P&L</th><th className="r">Hedge P&L</th><th className="r">Hedged P&L</th>
                </tr></thead>
                <tbody>
                  {d.results.map(r => {
                    const unhedged = r.stakes - r.paid_out;
                    const hedge = r.hedge_payoff - r.hedge_cost - r.hedge_fees;
                    return (
                      <tr key={`${r.sym}:${r.expiry}`}>
                        <td className="num">{fmtWhen(r.expiry)}</td>
                        <td><b>{r.sym}</b> <span className="muted">{VENUE[r.venue]}</span></td>
                        <td className="r num">{fmtPx(r.settle_price, dec(r.settle_price))}</td>
                        <td className="r num">{r.bets}</td>
                        <td className="r num">{usd(r.stakes)}</td>
                        <td className="r num">{usd(r.paid_out)}</td>
                        <td className={`r num ${unhedged >= 0 ? 'up' : 'down'}`}>{signed(unhedged)}</td>
                        <td className={`r num ${hedge >= 0 ? 'up' : 'down'}`}>{signed(hedge)}</td>
                        <td className={`r num ${unhedged + hedge >= 0 ? 'up' : 'down'}`}>{signed(unhedged + hedge)}</td>
                      </tr>
                    );
                  })}
                </tbody>
              </table></div>
            )}
          </section>

          <section className="dk-sec">
            <div className="panel-h">
              <b>Hedge cost · last 24h</b>
              <div className="seg" role="radiogroup" aria-label="Venue">
                {['all', 'derive', 'hypercall'].map(v => (
                  <button key={v} role="radio" aria-checked={venue === v} className={venue === v ? 'on' : ''} onClick={() => setVenue(v)}>{v === 'all' ? 'All' : VENUE[v]}</button>
                ))}
              </div>
            </div>
            <dl className="dk-defs">
              <div><dt>Range</dt><dd>Standard ranges sized in σ of the expected move, on every venue and expiry</dd></div>
              <div><dt>Buy / Sell</dt><dd>Taker cost of the condor after selling inside bets / outside bets</dd></div>
              <div><dt>Markup</dt><dd>Relative to the condor's mark value</dd></div>
              <div><dt>Fees</dt><dd>Venue taker fees, excluding the flat per-order fee</dd></div>
              <div><dt>Hypercall</dt><dd>Its book is usually empty, so costs use makers' indicative quotes, which can't be hit directly</dd></div>
            </dl>
            {spreads.length === 0 ? <p className="empty">No samples yet. The first one is taken about 20 seconds after the server starts, then every few minutes.</p> : (
              <div className="tbl-wrap"><table>
                <thead><tr>
                  <th>Venue</th><th>Market</th><th>Tenor</th><th>Range</th><th>Quotes</th><th className="r">Samples</th><th className="r">Executable</th>
                  <th className="r" title="Median value at marks per $1 of payout">Mark</th><th className="r">Buy markup</th><th className="r">Sell markup</th><th className="r">Fees</th>
                </tr></thead>
                <tbody>
                  {spreads.map(r => (
                    <tr key={`${r.venue}${r.sym}${r.tenor}${r.shape}${r.quoteKind}`}>
                      <td>{VENUE[r.venue]}</td>
                      <td><b>{r.sym}</b></td>
                      <td className="num">{r.tenor}</td>
                      <td className="num">{r.shape}</td>
                      <td className="muted">{r.quoteKind}</td>
                      <td className="r num">{r.n}</td>
                      <td className="r num">{pctOrDash(r.executable, 0)}</td>
                      <td className="r num">{r.mark.toFixed(3)}</td>
                      <td className="r num">{pctOrDash(r.buyMarkup)}</td>
                      <td className="r num">{pctOrDash(r.sellMarkup)}</td>
                      <td className="r num">{pctOrDash(r.fee)}</td>
                    </tr>
                  ))}
                </tbody>
              </table></div>
            )}
          </section>
        </>
      )}
    </div>
  );
}
