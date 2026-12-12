import { useEffect, useMemo, useRef, useState } from 'react';
import type { AssetInfo } from '../types.ts';
import { fmtPx, signedPct } from '../format.ts';

const FAV_KEY = 'bracket.favs';
const DEFAULT_FAVS = ['BTC', 'ETH', 'SOL'];

/** Starred markets, kept in this browser. */
export function useFavorites(): [string[], (sym: string) => void] {
  const [favs, setFavs] = useState<string[]>(() => {
    try { return JSON.parse(localStorage.getItem(FAV_KEY) ?? 'null') ?? DEFAULT_FAVS; } catch { return DEFAULT_FAVS; }
  });
  const toggle = (sym: string) => setFavs(f => {
    const next = f.includes(sym) ? f.filter(s => s !== sym) : [...f, sym];
    try { localStorage.setItem(FAV_KEY, JSON.stringify(next)); } catch {}
    return next;
  });
  return [favs, toggle];
}

type Cat = 'all' | 'favs' | 'options' | 'practice';
const CATS: { key: Cat; label: string }[] = [
  { key: 'all', label: 'All' },
  { key: 'favs', label: 'Favorites' },
  { key: 'options', label: 'Options-backed' },
  { key: 'practice', label: 'Practice' },
];

const SOURCE: Record<string, string> = { coinbase: 'Coinbase', hyperliquid: 'Hyperliquid', sim: 'Simulated' };

/** The market selector: the current symbol, and a searchable dropdown of every market (like a perp exchange's). */
export function MarketPicker({ assets, sym, onPick, optSyms, favs, onFav }: {
  assets: AssetInfo[];
  sym: string;
  onPick: (sym: string) => void;
  /** Markets with options-backed expiries. */
  optSyms: Set<string>;
  favs: string[];
  onFav: (sym: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const [q, setQ] = useState('');
  const [cat, setCat] = useState<Cat>('all');
  const [hi, setHi] = useState(0);
  const box = useRef<HTMLDivElement>(null);
  const asset = assets.find(a => a.sym === sym);

  const list = useMemo(() => {
    const term = q.trim().toLowerCase();
    return assets.filter(a =>
      (cat === 'all' || (cat === 'favs' && favs.includes(a.sym)) || (cat === 'options' && optSyms.has(a.sym)) || (cat === 'practice' && !optSyms.has(a.sym)))
      && (!term || a.sym.toLowerCase().includes(term) || a.name.toLowerCase().includes(term)));
  }, [assets, q, cat, favs, optSyms]);

  useEffect(() => setHi(0), [q, cat]);
  useEffect(() => {
    if (!open) return;
    const onDown = (e: PointerEvent) => { if (!box.current?.contains(e.target as Node)) setOpen(false); };
    addEventListener('pointerdown', onDown);
    return () => removeEventListener('pointerdown', onDown);
  }, [open]);

  const pick = (s: string) => { onPick(s); setOpen(false); setQ(''); };
  const onKey = (e: React.KeyboardEvent) => {
    if (e.key === 'Escape') setOpen(false);
    else if (e.key === 'ArrowDown') { e.preventDefault(); setHi(h => Math.min(h + 1, list.length - 1)); }
    else if (e.key === 'ArrowUp') { e.preventDefault(); setHi(h => Math.max(h - 1, 0)); }
    else if (e.key === 'Enter' && list[hi]) pick(list[hi].sym);
  };

  return (
    <div className="mp" ref={box}>
      <button className={`mp-btn${open ? ' on' : ''}`} onClick={() => setOpen(o => !o)} aria-haspopup="dialog" aria-expanded={open} title="Choose a market">
        <b>{sym}</b>
        <span className="mp-name">{asset?.name}</span>
        <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true"><path d="M2 3.5 5 6.5 8 3.5" fill="none" stroke="currentColor" strokeWidth="1.5" /></svg>
      </button>
      {open && (
        <div className="mp-pop" role="dialog" aria-label="Markets" onKeyDown={onKey}>
          <input className="mp-search" placeholder="Search markets" value={q} onChange={e => setQ(e.target.value)} autoFocus aria-label="Search markets" />
          <div className="mp-cats" role="tablist">
            {CATS.map(c => (
              <button key={c.key} role="tab" aria-selected={cat === c.key} className={cat === c.key ? 'on' : ''} onClick={() => setCat(c.key)}>{c.label}</button>
            ))}
          </div>
          <div className="mp-list" role="listbox" aria-label="Markets">
            <div className="mp-row mp-headrow" aria-hidden="true">
              <span /><span>Market</span><span className="r">Price</span><span className="r">24h</span><span className="r">Source</span>
            </div>
            {list.length === 0 && <p className="mp-empty">No markets match.</p>}
            {list.map((a, i) => (
              <div key={a.sym} role="option" aria-selected={a.sym === sym}
                className={`mp-row${a.sym === sym ? ' cur' : ''}${i === hi ? ' hi' : ''}`}
                onMouseEnter={() => setHi(i)} onClick={() => pick(a.sym)}>
                <button className={`mp-star${favs.includes(a.sym) ? ' on' : ''}`} aria-label={favs.includes(a.sym) ? `Unstar ${a.sym}` : `Star ${a.sym}`}
                  onClick={e => { e.stopPropagation(); onFav(a.sym); }}>★</button>
                <span className="mp-mkt">
                  <b>{a.sym}</b>
                  <span className="muted">{a.name}</span>
                  {optSyms.has(a.sym) && <span className="mp-tag">options</span>}
                </span>
                <span className="r num">{a.price > 0 ? fmtPx(a.price, a.dec) : '—'}</span>
                <span className={`r num ${a.chg24h >= 0 ? 'up' : 'down'}`}>{signedPct(a.chg24h)}</span>
                <span className="r muted">{a.live ? SOURCE[a.source] ?? a.source : 'Offline'}</span>
              </div>
            ))}
          </div>
          <p className="mp-foot muted">↑ ↓ to move · Enter to open · ★ adds to the bar above</p>
        </div>
      )}
    </div>
  );
}
