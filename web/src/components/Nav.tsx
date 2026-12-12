import type { ReactNode } from 'react';

export type View = 'landing' | 'trade' | 'leaderboard' | 'desk' | 'surface';

const VIEWS: View[] = ['trade', 'leaderboard', 'desk', 'surface'];
export const viewFromHash = (): View => VIEWS.find(v => location.hash === `#${v}`) ?? 'landing';

/** "{ bracket }" with blinking braces. */
export function Wordmark({ href = '#', className = '' }: { href?: string; className?: string }) {
  return (
    <a className={`wordmark ${className}`} href={href} aria-label="Bracket home">
      <span className="brace" aria-hidden="true">{'{'}</span>
      <span className="name">bracket</span>
      <span className="brace" aria-hidden="true">{'}'}</span>
    </a>
  );
}

/** `admin` shows the Desk link; the Desk is only for logins in ADMIN_EMAILS (the server enforces it too). */
export function TopNav({ active, right, admin = false }: { active: View; right?: ReactNode; admin?: boolean }) {
  return (
    <header className="top">
      <Wordmark />
      <nav className="nav" aria-label="Sections">
        <a className={active === 'trade' ? 'on' : ''} href="#trade">Trade</a>
        <a className={active === 'leaderboard' ? 'on' : ''} href="#leaderboard">Leaderboard</a>
        {admin && <a className={active === 'desk' ? 'on' : ''} href="#desk" title="The house's book, shadow hedges and hedge-cost research">Desk</a>}
        <a className={active === 'surface' ? 'on' : ''} href="#surface" title="The market's settlement distribution for every expiry, in 3D">Surface</a>
      </nav>
      <div className="right">{right}</div>
    </header>
  );
}
