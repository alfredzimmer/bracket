import { useEffect, useMemo, useRef, useState } from 'react';
import { ASSET_BY_SYM, densityFn, niceStep, probBelowFn } from '../pricing.ts';
import type { OptSeriesInfo } from '../types.ts';
import { decimalsFor, fmtPx } from '../format.ts';
import type { BracketState } from '../hooks.ts';
import { Wordmark } from './Nav.tsx';

const YEAR_MS = 365 * 24 * 3_600_000;
export const PENDING_KEY = 'bracket.pending';

/** A range picked outside the terminal, handed to it on arrival. */
export interface PendingRange { sym: string; series: string; lo: number; hi: number }

const reduceMotion = () => typeof matchMedia !== 'undefined' && matchMedia('(prefers-reduced-motion: reduce)').matches;
const GLYPHS = '0123456789';
const wkFmt = new Intl.DateTimeFormat(undefined, { weekday: 'short', day: 'numeric', month: 'short' });

/**
 * Text that decodes into place: each character cycles through digits, dim, then lands bright, staggered left to
 * right. Spaces stay spaces. Re-runs whenever `text` changes.
 */
function Decode({ text, delay = 0, step = 45, settle = 380, glyphs = GLYPHS, className = '', onDone }: {
  text: string; delay?: number; step?: number; settle?: number; glyphs?: string; className?: string; onDone?: () => void;
}) {
  const [frame, setFrame] = useState<{ ch: string; state: 'off' | 'spin' | 'on' }[]>(() =>
    [...text].map(ch => ({ ch, state: reduceMotion() ? 'on' : 'off' })));
  const done = useRef(onDone);
  done.current = onDone;
  useEffect(() => {
    const chars = [...text];
    if (reduceMotion()) { setFrame(chars.map(ch => ({ ch, state: 'on' }))); done.current?.(); return; }
    // Each character starts spinning at its slot and lands a little later, with some jitter, like Aquatic's intro.
    const starts = chars.map((_, i) => delay + i * step + Math.random() * step * 2);
    const ends = starts.map(s => s + settle * (0.6 + Math.random() * 0.8));
    const t0 = performance.now();
    let raf = 0, last = 0, fired = false;
    const tick = (now: number) => {
      const t = now - t0;
      if (now - last > 50) {
        last = now;
        setFrame(chars.map((ch, i) => {
          if (ch === ' ') return { ch, state: 'on' };
          if (t < starts[i]) return { ch, state: 'off' };
          if (t < ends[i]) return { ch: glyphs[(Math.random() * glyphs.length) | 0], state: 'spin' };
          return { ch, state: 'on' };
        }));
      }
      if (t < Math.max(...ends) + 60) raf = requestAnimationFrame(tick);
      else if (!fired) { fired = true; setFrame(chars.map(ch => ({ ch, state: 'on' }))); done.current?.(); }
    };
    raf = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(raf);
  }, [text, delay, step, settle, glyphs]);
  return (
    <span className={`dc ${className}`} aria-label={text}>
      {frame.map((f, i) => <span key={i} aria-hidden="true" className={`dc-${f.state}`}>{f.ch === ' ' ? ' ' : f.ch}</span>)}
    </span>
  );
}

const INTRO_KEY = 'bracket.intro';
const INTRO_GLYPHS = '0123456789%$#@&*+=<>[]{}/\\ABCDEFGHKMNPRSTVXZ';
const introSeen = () => {
  try { return reduceMotion() || sessionStorage.getItem(INTRO_KEY) === '1'; } catch { return true; }
};

/**
 * First visit in a session: digits and symbols scramble into the { bracket } wordmark, hold, then the splash fades
 * away into the page.
 */
function Intro({ onDone }: { onDone: () => void }) {
  const [phase, setPhase] = useState<'run' | 'out'>('run');
  const finish = () => {
    try { sessionStorage.setItem(INTRO_KEY, '1'); } catch {}
    setTimeout(() => setPhase('out'), 450);
    setTimeout(onDone, 450 + 700);
  };
  return (
    <div className={`lx-intro${phase === 'out' ? ' out' : ''}`} aria-hidden="true">
      <div className="lx-intro-mark">
        <Decode className="lx-intro-brace" text="{" glyphs={INTRO_GLYPHS} delay={120} settle={900} />
        <Decode className="lx-intro-word" text="bracket" glyphs={INTRO_GLYPHS} delay={260} step={70} settle={700} />
        <Decode className="lx-intro-brace" text="}" glyphs={INTRO_GLYPHS} delay={260 + 7 * 70} settle={600} onDone={finish} />
      </div>
      <div className="lx-intro-tape"><Decode text="RANGES · PRICED OFF LIVE OPTIONS" delay={500} step={18} settle={500} /></div>
    </div>
  );
}

/** Adds `in` once the element scrolls into view, for fade-up reveals. */
function useReveal<T extends HTMLElement>() {
  const ref = useRef<T>(null);
  const [shown, setShown] = useState(false);
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    if (reduceMotion()) { setShown(true); return; }
    const io = new IntersectionObserver(es => { if (es.some(e => e.isIntersecting)) { setShown(true); io.disconnect(); } }, { threshold: 0.2 });
    io.observe(el);
    return () => io.disconnect();
  }, []);
  return [ref, shown] as const;
}

/** Markets in the order the hero cycles through them (the deepest option books first). */
function heroMarkets(opt: OptSeriesInfo[]): string[] {
  const count = new Map<string, number>();
  for (const s of opt) if (s.open) count.set(s.sym, (count.get(s.sym) ?? 0) + 1);
  return [...count.entries()].sort((a, b) => b[1] - a[1]).map(([sym]) => sym);
}

/**
 * The options market's view of where a price settles, one faint ridge per expiry (nearest at the front), cross-fading
 * from market to market. Drawn on a shared price axis of ±3σ of the furthest expiry.
 */
function Ridges({ opt, now }: { opt: OptSeriesInfo[]; now: number }) {
  const markets = useMemo(() => heroMarkets(opt), [opt]);
  const [i, setI] = useState(0);
  useEffect(() => {
    if (markets.length < 2 || reduceMotion()) return;
    const t = setInterval(() => setI(n => (n + 1) % markets.length), 7000);
    return () => clearInterval(t);
  }, [markets.length]);
  const sym = markets[i % Math.max(markets.length, 1)];
  // Recompute when the market changes or a minute passes, not on every price tick.
  const minute = Math.floor(now / 60_000);
  const layers = useMemo(() => {
    const ss = opt.filter(s => s.sym === sym && s.open).sort((a, b) => a.expiry - b.expiry).slice(0, 7);
    if (!ss.length) return null;
    const far = ss.at(-1)!;
    const t = minute * 60_000;
    const sd = far.curve.fwd * far.curve.atmIv * Math.sqrt(Math.max(far.expiry - t, 60_000) / YEAR_MS);
    const x0 = far.curve.fwd - 3 * sd, x1 = far.curve.fwd + 3 * sd;
    const W = 1200, N = 140;
    const xs = Array.from({ length: N + 1 }, (_, k) => x0 + ((x1 - x0) * k) / N);
    const paths = ss.map((s, li) => {
      const d = densityFn(s.curve);
      const ks = s.curve.strikes;
      // Only where listed strikes give the market's view.
      const ys = xs.map(x => (x > (ks[0] + ks[1]) / 2 && x < (ks.at(-2)! + ks.at(-1)!) / 2 ? Math.max(0, d(x)) : 0));
      const peak = Math.max(...ys, 1e-12);
      const base = 300 - li * 30, amp = 150;
      const line = ys.map((y, k) => `${k ? 'L' : 'M'}${((k / N) * W).toFixed(1)},${(base - (y / peak) * amp).toFixed(1)}`).join('');
      return { key: s.key, line, fill: `${line}L${W},${base}L0,${base}Z`, depth: li };
    });
    return { paths, far, dec: Math.max(ASSET_BY_SYM[sym]?.dec ?? 0, decimalsFor(niceStep(sd))) };

  }, [sym, minute, opt.length]);
  if (!layers) return <div className="lx-ridges" />;
  return (
    <div className="lx-ridges" aria-hidden="true">
      <svg key={sym} viewBox="0 0 1200 320" preserveAspectRatio="none" className="lx-ridge-svg">
        {[...layers.paths].reverse().map(p => (
          <g key={p.key} style={{ animationDelay: `${p.depth * 90}ms` }} className="lx-ridge">
            <path d={p.fill} className="lx-ridge-fill" />
            <path d={p.line} className="lx-ridge-line" style={{ opacity: 1 - p.depth * 0.11 }} />
          </g>
        ))}
      </svg>
      <div className="lx-ridge-label">
        <Decode key={sym} text={`${sym} · ${layers.paths.length} EXPIRIES · FWD ${fmtPx(layers.far.curve.fwd, layers.dec)}`} step={22} settle={260} />
        <span className="lx-ridge-cap">market-implied settlement distributions, nearest expiry in front</span>
      </div>
    </div>
  );
}

/** "Chance BTC settles above 50,000 by Fri 18 Dec", straight off each market's option prices. */
function Odds({ opt, now }: { opt: OptSeriesInfo[]; now: number }) {
  const [ref, shown] = useReveal<HTMLElement>();
  const minute = Math.floor(now / 60_000);
  const cards = useMemo(() => {
    const t = minute * 60_000;
    const out: { sym: string; line: string; p: number; when: number; key: string }[] = [];
    for (const sym of heroMarkets(opt).slice(0, 8)) {
      // About a week out, the most readable horizon.
      const s = opt.filter(x => x.sym === sym && x.open)
        .sort((a, b) => Math.abs(a.expiry - t - 7 * 864e5) - Math.abs(b.expiry - t - 7 * 864e5))[0];
      if (!s) continue;
      const c = s.curve;
      const sd = c.fwd * c.atmIv * Math.sqrt(Math.max(s.expiry - t, 60_000) / YEAR_MS);
      const step = niceStep(sd);
      const level = Math.ceil((c.fwd + sd * 0.8) / step) * step;
      const p = 1 - probBelowFn(c)(level);
      if (!(p > 0.005 && p < 0.995)) continue;
      const dec = decimalsFor(step);
      out.push({ sym, key: `${sym}${s.key}`, line: `above ${fmtPx(level, dec)}`, p, when: s.expiry });
    }
    return out.slice(0, 6);

  }, [minute, opt.length]);
  return (
    <section className={`lx-sec lx-odds${shown ? ' in' : ''}`} ref={ref}>
      <div className="lx-sec-h">
        <span className="lx-eyebrow">Live</span>
        <h2>What the options market thinks</h2>
        <p>Every number here is read straight off listed option prices. It's the market's own forecast, and it's the price your bet gets.</p>
      </div>
      {cards.length === 0 ? <p className="lx-wait">Loading live option prices…</p> : (
        <div className="lx-odds-grid">
          {cards.map((c, i) => (
            <a key={c.key} className="lx-odd" href="#trade" style={{ transitionDelay: `${i * 70}ms` }}>
              <span className="lx-odd-q">Chance <b>{c.sym}</b> settles {c.line} by {wkFmt.format(c.when)}</span>
              <span className="lx-odd-p num">{(c.p * 100).toFixed(c.p < 0.1 ? 1 : 0)}%</span>
              <span className="lx-odd-bar"><i style={{ width: `${c.p * 100}%` }} /></span>
              <span className="lx-odd-pay">pays {(1 / c.p).toFixed(2)}× if it does</span>
            </a>
          ))}
        </div>
      )}
    </section>
  );
}

/** The three steps of a bet, each with a small diagram. */
function HowItWorks() {
  const [ref, shown] = useReveal<HTMLElement>();
  return (
    <section className={`lx-sec lx-how${shown ? ' in' : ''}`} ref={ref}>
      <div className="lx-sec-h">
        <span className="lx-eyebrow">How it works</span>
        <h2>A range, priced like an option</h2>
      </div>
      <ol className="lx-steps">
        <li style={{ transitionDelay: '0ms' }}>
          <svg viewBox="0 0 200 90" aria-hidden="true">
            <path d="M0,82 C40,82 60,20 100,18 C140,20 160,82 200,82" className="lx-d-curve" />
            <path d="M74,82 C80,50 88,26 100,18 C112,26 120,50 126,82 Z" className="lx-d-in" />
            <text x="62" y="46" className="lx-d-brace">{'{'}</text><text x="124" y="46" className="lx-d-brace">{'}'}</text>
          </svg>
          <b>Draw a range</b>
          <span>Pick a market and a date, then drag where you think the price will settle. Inside or outside, your call.</span>
        </li>
        <li style={{ transitionDelay: '110ms' }}>
          <svg viewBox="0 0 200 90" aria-hidden="true">
            <path d="M0,78 L200,78" className="lx-d-axis" />
            <path d="M0,78 L50,78 L80,22 L120,22 L150,78 L200,78" className="lx-d-payoff" />
            {[50, 80, 120, 150].map(x => <circle key={x} cx={x} cy={78} r="3.5" className="lx-d-k" />)}
          </svg>
          <b>Priced off live options</b>
          <span>Your range is a condor: four listed options on Derive. Their prices set the odds, and the house covers your bet with them.</span>
        </li>
        <li style={{ transitionDelay: '220ms' }}>
          <svg viewBox="0 0 200 90" aria-hidden="true">
            <rect x="30" y="54" width="34" height="24" rx="3" className="lx-d-stake" />
            <rect x="124" y="16" width="34" height="62" rx="3" className="lx-d-pay" />
            <path d="M72,62 L114,38" className="lx-d-arrow" />
            <text x="47" y="48" className="lx-d-t">$100</text><text x="141" y="11" className="lx-d-t">$275</text>
          </svg>
          <b>Settle and get paid</b>
          <span>If the settlement price lands in your range, you get stake × multiplier. Close early any time at fair value.</span>
        </li>
      </ol>
    </section>
  );
}

export function Landing({ b }: { b: BracketState }) {
  const now = b.now;
  const [stage, setStage] = useState(reduceMotion() ? 3 : 0);
  const [intro, setIntro] = useState(() => !introSeen());
  const open = b.opt.filter(s => s.open);
  const markets = new Set(open.map(s => s.sym)).size;

  return (
    <div className="lx">
      {intro && <Intro onDone={() => setIntro(false)} />}
      <section className="lx-hero">
        <header className="lx-top">
          <Wordmark />
          <nav>
            <a href="#trade">Trade</a>
            <a href="#leaderboard">Leaderboard</a>
            <a href="#surface">Surface</a>
            {b.account?.admin && <a href="#desk">Desk</a>}
            <a className="lx-btn ghost" href="#trade">Open app</a>
          </nav>
        </header>

        <div className="lx-hero-body">
          <h1>{intro ? <span className="lx-hold">BET WHERE PRICES SETTLE</span> : <Decode text="BET WHERE PRICES SETTLE" delay={150} onDone={() => setStage(s => Math.max(s, 1))} />}</h1>
          <p className="lx-sub">
            {stage >= 1 && <Decode text="RANGES PRICED OFF LIVE OPTIONS" step={28} settle={300} onDone={() => setStage(s => Math.max(s, 2))} />}
          </p>
          <div className={`lx-fade${stage >= 2 ? ' in' : ''}`}>
            <p className="lx-lede">
              Draw a price range on {markets ? `any of ${markets} markets` : 'crypto, stocks and commodities'}, from Bitcoin to the
              S&P 500. The odds come straight from the options market, with no fee on top.
            </p>
            <div className="lx-ctas">
              <a className="lx-btn primary" href="#trade">Start trading · 10,000 demo USDC</a>
              <a className="lx-btn ghost" href="#leaderboard">See the leaderboard</a>
            </div>
            <dl className="lx-stats">
              <div><dt>Markets</dt><dd className="num">{markets || '—'}</dd></div>
              <div><dt>Live expiries</dt><dd className="num">{open.length || '—'}</dd></div>
              <div><dt>Priced off</dt><dd>Derive options</dd></div>
              <div><dt>Fee</dt><dd className="num">0%</dd></div>
            </dl>
          </div>
        </div>

        <Ridges opt={b.opt} now={now} />
      </section>

      <Odds opt={b.opt} now={now} />
      <HowItWorks />

      <footer className="lp-foot">
        <Wordmark />
        <span>Paper trading only. No real money, and no orders are sent to any venue.</span>
        <span>Prices from Coinbase, Hyperliquid and Derive.</span>
      </footer>
    </div>
  );
}
