// Logging in with Supabase Auth, through its REST endpoints (no SDK). Supabase handles the email link or the OAuth
// provider and redirects back with an access token in the URL hash; the app trades that token, once, for the
// account's own Bracket token (POST /api/auth/login) and forgets it.

export interface AuthConfig { enabled: boolean; url?: string; anonKey?: string }

/** Where to land after the redirect: the app's hash route when the login started. localStorage, not
 *  sessionStorage, because an email link opens in a new tab. */
const RETURN_KEY = 'bracket.authReturn';

/** What a login redirect left in the URL, taken out of the address bar before the app reads its hash route. */
export const authCallback: { accessToken?: string; error?: string } = (() => {
  const h = location.hash.slice(1);
  if (!/(^|&)(access_token|error|error_description)=/.test(h)) return {};
  const p = new URLSearchParams(h);
  let back = '#trade';
  try {
    back = localStorage.getItem(RETURN_KEY) || back;
    localStorage.removeItem(RETURN_KEY);
  } catch {}
  history.replaceState(null, '', location.pathname + location.search + back);
  const accessToken = p.get('access_token');
  if (accessToken) return { accessToken };
  return { error: p.get('error_description') || p.get('error') || 'Logging in failed.' };
})();

/** The page Supabase sends people back to. It must be in the project's allowed redirect URLs. */
const redirectUrl = () => location.origin + location.pathname;

function remember() {
  try { localStorage.setItem(RETURN_KEY, location.hash || '#trade'); } catch {}
}

async function gotrue<T>(cfg: AuthConfig, method: string, path: string, body?: unknown): Promise<T> {
  const res = await fetch(`${cfg.url}/auth/v1${path}`, {
    method,
    headers: { apikey: cfg.anonKey ?? '', 'content-type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(data.msg ?? data.error_description ?? data.message ?? `Login service error ${res.status}.`);
  return data as T;
}

/** OAuth providers switched on in the Supabase project (GitHub, Google, …). */
export async function providers(cfg: AuthConfig): Promise<string[]> {
  const s = await gotrue<{ external?: Record<string, boolean> }>(cfg, 'GET', '/settings');
  return Object.entries(s.external ?? {})
    .filter(([k, on]) => on && k !== 'email' && k !== 'phone' && k !== 'anonymous_users')
    .map(([k]) => k);
}

/** Emails a one-time login link. */
export async function sendLink(cfg: AuthConfig, email: string): Promise<void> {
  remember();
  await gotrue(cfg, 'POST', `/otp?redirect_to=${encodeURIComponent(redirectUrl())}`, { email, create_user: true });
}

/** Leaves for the provider's login page; it comes back through `authCallback`. */
export function oauth(cfg: AuthConfig, provider: string) {
  remember();
  location.href = `${cfg.url}/auth/v1/authorize?provider=${encodeURIComponent(provider)}&redirect_to=${encodeURIComponent(redirectUrl())}`;
}
