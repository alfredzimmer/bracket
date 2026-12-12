import { useEffect, useMemo, useState } from 'react';
import type { LeaderRow } from '../types.ts';
import { api } from '../api.ts';
import { usd } from '../format.ts';
import type { BracketState } from '../hooks.ts';
import { TopNav } from './Nav.tsx';

type SortKey = 'equity' | 'winRate' | 'volume' | 'bets';
const SORTS: { key: SortKey; label: string }[] = [
  { key: 'equity', label: 'Equity' },
  { key: 'winRate', label: 'Win rate' },
  { key: 'volume', label: 'Volume' },
  { key: 'bets', label: 'Bets' },
];

/** Demo USDC every account starts with (the server's START_BALANCE default). */
const start = 10_000;

const winRate = (r: LeaderRow) => (r.settled ? r.wins / r.settled : null);
const signedUsd = (v: number) => `${v >= 0 ? '+' : '−'}${usd(Math.abs(v))}`;

/** "trader-1a2b · Rename", editable in place. */
function Rename({ name, onRename }: { name: string; onRename: (name: string) => Promise<void> }) {
  const [editing, setEditing] = useState(false);
  const [text, setText] = useState(name);
  const [err, setErr] = useState('');
  useEffect(() => { if (!editing) setText(name); }, [name, editing]);
  const save = async () => {
    try { await onRename(text.trim()); setEditing(false); setErr(''); } catch (e) { setErr((e as Error).message); }
  };
  return editing ? (
    <form className="rename" onSubmit={e => { e.preventDefault(); save(); }}>
      <input value={text} maxLength={20} autoFocus onChange={e => setText(e.target.value)} aria-label="Trader name" />
      <button type="submit">Save</button>
      <button type="button" className="ghost" onClick={() => { setEditing(false); setErr(''); }}>Cancel</button>
      {err && <span className="err">{err}</span>}
    </form>
  ) : (
    <span className="lb-name"><b>{name}</b><button className="link" onClick={() => setEditing(true)}>Rename</button></span>
  );
}

export function Leaderboard({ b }: { b: BracketState }) {
  const [rows, setRows] = useState<LeaderRow[] | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [sort, setSort] = useState<SortKey>('equity');

  useEffect(() => {
    let alive = true;
    const load = () => api.leaderboard()
      .then(r => { if (alive) { setRows(r); setErr(null); } })
      .catch(e => alive && setErr((e as Error).message));
    load();
    const i = setInterval(load, 15_000);
    return () => { alive = false; clearInterval(i); };
  }, [b.account?.id]);

  const rename = async (name: string) => {
    const acc = await api.rename(name);
    b.setAccount(acc);
    setRows(rs => rs?.map(r => (r.you ? { ...r, name: acc.name } : r)) ?? rs);
  };

  // The server sends the top 50 by equity, plus your row if you're further down.
  const top = useMemo(() => rows?.filter(r => r.rank <= 50) ?? [], [rows]);
  const me = rows?.find(r => r.you) ?? null;
  const sorted = useMemo(() => {
    const val = (r: LeaderRow) => (sort === 'equity' ? r.equity : sort === 'winRate' ? winRate(r) ?? -1 : sort === 'volume' ? r.volume : r.bets);
    return [...top].sort((a, c) => val(c) - val(a) || a.rank - c.rank);
  }, [top, sort]);
  const maxAbs = Math.max(1, ...top.map(r => Math.abs(r.pnl)));

  return (
    <div className="app lbp">
      <TopNav active="leaderboard" admin={b.account?.admin} right={b.account && <span className="who">You: {b.account.name}</span>} />
      <main className="lb-main">
        <header className="lb-head">
          <div>
            <h1>Leaderboard</h1>
            <p className="muted">Ranked by equity: balance plus open bets at today's fair value. Everyone starts with {usd(start)} demo USDC. Updates every 15 seconds.</p>
          </div>
        </header>

        {err && <div className="banner">{err}</div>}

        <section className="lb-you" aria-label="Your standing">
          {!b.account ? <p className="muted">Loading your account…</p> : (
            <>
              <div className="lb-you-who">
                <span className="k">Your standing</span>
                <div className="lb-you-rank">{me ? <b className="num">#{me.rank}</b> : <span className="muted">Not ranked yet</span>}</div>
                <Rename name={b.account.name} onRename={rename} />
              </div>
              {me ? (
                <div className="lb-you-stats">
                  <div><span className="k">Equity</span><b className="num">{usd(me.equity)}</b></div>
                  <div><span className="k">P&L</span><b className={`num ${me.pnl >= 0 ? 'up' : 'down'}`}>{signedUsd(me.pnl)} <small>({((me.pnl / start) * 100).toFixed(1)}%)</small></b></div>
                  <div><span className="k">Win rate</span><b className="num">{winRate(me) == null ? '—' : `${Math.round(winRate(me)! * 100)}%`}</b></div>
                  <div><span className="k">Bets</span><b className="num">{me.bets}</b></div>
                </div>
              ) : (
                <p className="muted lb-join">Place a bet to join the leaderboard. <a href="#trade">Go to Trade</a></p>
              )}
            </>
          )}
        </section>

        {top.length >= 3 && (
          <section className="lb-podium" aria-label="Top three">
            {[top[1], top[0], top[2]].map(r => (
              <div key={r.rank} className={`lb-step p${r.rank}${r.you ? ' you' : ''}`}>
                <span className="lb-medal">{r.rank}</span>
                <b className="lb-step-name">{r.name}{r.you && <span className="pill in">you</span>}</b>
                <span className="num lb-step-eq">{usd(r.equity)}</span>
                <span className={`num ${r.pnl >= 0 ? 'up' : 'down'}`}>{signedUsd(r.pnl)} · {((r.pnl / start) * 100).toFixed(1)}%</span>
              </div>
            ))}
          </section>
        )}

        <section className="lb-board">
          <div className="lb-board-h">
            <b>Top {top.length}</b>
            <div className="seg" role="radiogroup" aria-label="Sort by">
              <span className="seg-k">Sort</span>
              {SORTS.map(s => (
                <button key={s.key} role="radio" aria-checked={sort === s.key} className={sort === s.key ? 'on' : ''} onClick={() => setSort(s.key)}>{s.label}</button>
              ))}
            </div>
          </div>
          {!rows ? <p className="empty">Loading the leaderboard…</p>
            : top.length === 0 ? <p className="empty">Nobody has placed a bet yet. Yours could be the first row.</p>
            : (
              <div className="tbl-wrap"><table className="lb-table">
                <thead><tr>
                  <th className="r">#</th><th>Trader</th><th className="r">Equity</th><th className="r">P&L</th><th className="lb-bar-h" aria-label="P&L bar" />
                  <th className="r" title="Share of settled bets that paid out in full">Win rate</th><th className="r">Bets</th><th className="r" title="Total staked, all time">Volume</th><th className="r">Open</th>
                </tr></thead>
                <tbody>
                  {sorted.map(r => {
                    const wr = winRate(r);
                    const w = (Math.abs(r.pnl) / maxAbs) * 50;
                    return (
                      <tr key={r.rank} className={r.you ? 'you' : ''}>
                        <td className="r num rank">{r.rank <= 3 ? <span className={`lb-dot p${r.rank}`}>{r.rank}</span> : r.rank}</td>
                        <td>{r.name}{r.you && <span className="pill in">you</span>}</td>
                        <td className="r num">{usd(r.equity)}</td>
                        <td className={`r num ${r.pnl >= 0 ? 'up' : 'down'}`}>{signedUsd(r.pnl)}</td>
                        <td className="lb-bar-c" aria-hidden="true">
                          <span className="lb-bar"><i className={r.pnl >= 0 ? 'pos' : 'neg'} style={r.pnl >= 0 ? { left: '50%', width: `${w}%` } : { right: '50%', width: `${w}%` }} /></span>
                        </td>
                        <td className="r num">{wr == null ? '—' : `${Math.round(wr * 100)}%`}</td>
                        <td className="r num">{r.bets}</td>
                        <td className="r num">{usd(r.volume)}</td>
                        <td className="r num">{r.openBets}</td>
                      </tr>
                    );
                  })}
                  {me && me.rank > 50 && (
                    <tr className="you gap-above">
                      <td className="r num rank">{me.rank}</td>
                      <td>{me.name}<span className="pill in">you</span></td>
                      <td className="r num">{usd(me.equity)}</td>
                      <td className={`r num ${me.pnl >= 0 ? 'up' : 'down'}`}>{signedUsd(me.pnl)}</td>
                      <td />
                      <td className="r num">{winRate(me) == null ? '—' : `${Math.round(winRate(me)! * 100)}%`}</td>
                      <td className="r num">{me.bets}</td>
                      <td className="r num">{usd(me.volume)}</td>
                      <td className="r num">{me.openBets}</td>
                    </tr>
                  )}
                </tbody>
              </table></div>
            )}
        </section>
      </main>
    </div>
  );
}
