import { useEffect, useRef, useState } from 'react';
import type { Account } from '../types.ts';
import { api } from '../api.ts';
import { type AuthConfig, oauth, providers, sendLink } from '../auth.ts';

const PROVIDER_NAME: Record<string, string> = { github: 'GitHub', google: 'Google', discord: 'Discord', gitlab: 'GitLab', apple: 'Apple' };

/** "Log in" (or the logged-in email) in the top bar, with a small panel to log in or out. */
export function AccountMenu({ account, onLogout, onError }: {
  account: Account;
  onLogout: () => Promise<void>;
  onError: (msg: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const [cfg, setCfg] = useState<AuthConfig | null>(null);
  const [oauthList, setOauthList] = useState<string[]>([]);
  const [email, setEmail] = useState('');
  const [state, setState] = useState<'idle' | 'sending' | 'sent'>('idle');
  const [err, setErr] = useState<string | null>(null);
  const box = useRef<HTMLDivElement>(null);

  // Load the login options the first time the panel opens.
  useEffect(() => {
    if (!open || cfg) return;
    api.authConfig()
      .then(c => {
        setCfg(c);
        if (c.enabled) providers(c).then(setOauthList).catch(() => {});
      })
      .catch(e => setErr((e as Error).message));
  }, [open, cfg]);

  // Close on a click outside or Escape.
  useEffect(() => {
    if (!open) return;
    const onDown = (e: PointerEvent) => { if (!box.current?.contains(e.target as Node)) setOpen(false); };
    const onKey = (e: KeyboardEvent) => { if (e.key === 'Escape') setOpen(false); };
    addEventListener('pointerdown', onDown);
    addEventListener('keydown', onKey);
    return () => { removeEventListener('pointerdown', onDown); removeEventListener('keydown', onKey); };
  }, [open]);

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!cfg?.enabled) return;
    setErr(null);
    setState('sending');
    try {
      await sendLink(cfg, email.trim());
      setState('sent');
    } catch (x) {
      setErr((x as Error).message);
      setState('idle');
    }
  };

  const logout = async () => {
    setOpen(false);
    try { await onLogout(); } catch (x) { onError((x as Error).message); }
  };

  return (
    <div className="acct" ref={box}>
      <button className="ghost" aria-expanded={open} onClick={() => setOpen(o => !o)} title={account.email ? 'Your login' : 'Log in to keep this account on any device'}>
        {account.email ?? 'Log in'}
      </button>
      {open && (
        <div className="acct-pop" role="dialog" aria-label={account.email ? 'Your login' : 'Log in'}>
          {account.email ? (
            <>
              <p>Logged in as <b>{account.email}</b>{account.admin ? ', an admin' : ''}. Your balance and bets are saved to this login, on any device.</p>
              <button className="ghost" onClick={logout}>Log out</button>
            </>
          ) : !cfg ? (
            <p className="muted">{err ?? 'Loading…'}</p>
          ) : !cfg.enabled ? (
            <p className="muted">Logging in isn't set up on this server. Your account is saved in this browser.</p>
          ) : state === 'sent' ? (
            <p>Check <b>{email}</b> for a login link. Open it in this browser and you'll land back here, logged in.</p>
          ) : (
            <>
              <p>Log in to keep this account on any device. Your current balance and bets carry over.</p>
              <form onSubmit={submit}>
                <input type="email" required placeholder="you@example.com" value={email} onChange={e => setEmail(e.target.value)} aria-label="Email" autoFocus />
                <button className="btn small-btn" disabled={state === 'sending'}>{state === 'sending' ? 'Sending…' : 'Email me a link'}</button>
              </form>
              {oauthList.map(p => (
                <button key={p} className="ghost wide" onClick={() => oauth(cfg, p)}>Continue with {PROVIDER_NAME[p] ?? p}</button>
              ))}
              {err && <p className="err">{err}</p>}
            </>
          )}
        </div>
      )}
    </div>
  );
}
