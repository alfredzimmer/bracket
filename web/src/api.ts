import type { Account, Bet, Candle, CurvesEvent, LeaderRow, MarketsResponse, Side } from './types.ts';
import { type AuthConfig, authCallback } from './auth.ts';

const TOKEN_KEY = 'bracket.token';

/** Where the API lives. Empty (same origin) normally; the copy of the app on alfredz.me/bracket sets VITE_API_BASE
 *  at build time to the backend's URL. */
const API_BASE = (import.meta.env.VITE_API_BASE ?? '').replace(/\/+$/, '');

let token: string | null = null;
try { token = localStorage.getItem(TOKEN_KEY); } catch {}

export class ApiError extends Error {
  status: number;
  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

async function call<T>(method: string, path: string, body?: unknown): Promise<T> {
  let res: Response;
  try {
    res = await fetch(API_BASE + path, {
      method,
      headers: { 'content-type': 'application/json', ...(token ? { authorization: `Bearer ${token}` } : {}) },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
  } catch {
    throw new ApiError(0, "Can't reach the server yet. On free hosting it may be waking up, which takes about a minute.");
  }
  const data = res.status === 204 ? {} : await res.json().catch(() => ({}));
  if (!res.ok) throw new ApiError(res.status, data.error ?? `Request failed with status ${res.status}.`);
  return data as T;
}

export interface PlaceBody { sym: string; series: string; side: Side; lo: number; hi: number; stake: number; minMult: number }

/** Hyperliquid perp snapshot, shaped by crates/server/src/perp.rs. */
export interface BookLevel { px: number; sz: number; n: number }
export interface PerpData {
  coin: string; t: number; mark: number; oracle: number; mid: number; prevDayPx: number;
  /** Hourly funding rate; longs pay shorts when positive. */
  funding: number; premium: number; oi: number; oiUsd: number; dayVolUsd: number; maxLeverage: number;
  bids: BookLevel[]; asks: BookLevel[];
}

function setToken(t: string | null) {
  token = t;
  try { t ? localStorage.setItem(TOKEN_KEY, t) : localStorage.removeItem(TOKEN_KEY); } catch {}
}

let authConfig: Promise<AuthConfig> | null = null;

export const api = {
  markets: () => call<MarketsResponse>('GET', '/api/markets'),
  /** The latest candles, or with `before` (Unix seconds) the page of older ones that ends there. */
  candles: (sym: string, gran: number, before?: number) =>
    call<Candle[]>('GET', `/api/candles?sym=${sym}&gran=${gran}${before == null ? '' : `&before=${before}`}`),
  me: () => call<Account>('GET', '/api/me'),
  reset: () => call<Account>('POST', '/api/me/reset'),
  place: (body: PlaceBody) => call<{ bet: Bet; account: Account }>('POST', '/api/bets', body),
  close: (id: number, minValue: number) => call<{ bet: Bet; account: Account }>('POST', `/api/bets/${id}/close`, { minValue }),
  leaderboard: () => call<LeaderRow[]>('GET', '/api/leaderboard'),
  opt: () => call<CurvesEvent>('GET', '/api/opt'),
  recent: () => call<RecentBet[]>('GET', '/api/recent'),
  desk: () => call<DeskData>('GET', '/api/desk'),
  /** Admins only: every open bet from every trader. */
  adminBets: () => call<{ t: number; bets: AdminBet[] }>('GET', '/api/admin/bets'),
  perp: (sym: string) => call<PerpData>('GET', `/api/perp?sym=${encodeURIComponent(sym)}`),
  rename: (name: string) => call<Account>('POST', '/api/me/name', { name }),
  streamUrl: () => `${API_BASE}/api/stream${token ? `?token=${encodeURIComponent(token)}` : ''}`,

  /** Whether this server has Supabase logins, and the public settings to use them. Cached. */
  authConfig: () => (authConfig ??= call<AuthConfig>('GET', '/api/auth/config').catch(e => { authConfig = null; throw e; })),

  /** Trades a Supabase access token for the account's Bracket token. Claims the current anonymous account on first login. */
  async login(accessToken: string): Promise<Account> {
    const r = await call<{ token: string; account: Account }>('POST', '/api/auth/login', { accessToken });
    setToken(r.token);
    return r.account;
  },

  /** Forget the logged-in account on this device and start a fresh anonymous one. */
  async logout(): Promise<Account> {
    setToken(null);
    return api.session();
  },

  /** Finish a login redirect if there is one, else resume the saved paper account, or open a new one. Calls made
   *  while one is running share it, so a login is never raced by a plain resume. */
  session(): Promise<Account> {
    return (sessionP ??= openSession().finally(() => { sessionP = null; }));
  },
};

let sessionP: Promise<Account> | null = null;

async function openSession(): Promise<Account> {
  const pending = authCallback.accessToken;
  if (pending) {
    authCallback.accessToken = undefined;
    try {
      return await api.login(pending);
    } catch (e) {
      authCallback.error = (e as Error).message;
    }
  }
  if (token) {
    try {
      return await api.me();
    } catch (e) {
      if (!(e instanceof ApiError && e.status === 401)) throw e;
    }
  }
  const r = await call<{ token: string; account: Account }>('POST', '/api/session');
  setToken(r.token);
  return r.account;
}

/* ---------- Desk (research + shadow hedger), shaped by crates/server/src/api.rs desk() ---------- */

export interface SpreadRow {
  venue: string; sym: string; tenor: string; shape: string; quoteKind: string; n: number;
  executable: number; mark: number; buyMarkup: number | null; sellMarkup: number | null; fee: number;
}

export interface DeskPosition { instrument: string; type: 'C' | 'P' | 'PERP'; strike: number; qty: number; cost: number; mark: number; value: number }

export interface DeskSeries {
  sym: string; venue: string; expiry: number; open: boolean; fwd: number; atmIv: number;
  grid: number[]; liab: number[]; hedge: number[]; cash: number; limit: number;
  bets: number; stakes: number; fees: number; slippage: number;
  worstHedged: number; worstUnhedged: number;
  liabValue: number; hedgePnl: number; pnl: number;
  positions: DeskPosition[];
  /** Covering the whole book on the venue now, at live bid/ask (shown, never traded). */
  fullHedge: FullHedge;
}

/** One leg of the full hedge: qty > 0 buys at the ask, < 0 sells at the bid. Per-contract prices; fee in USD. */
export interface HedgeTrade { instrument: string; type: 'C' | 'P' | 'PERP'; strike: number; qty: number; price: number; mark: number; fee: number }

export interface FullHedge {
  trades: HedgeTrade[];
  /** Legs that couldn't be traded (below the venue minimum, or no quote). */
  skipped: string[];
  /** Spread crossed + fees, against marks. */
  cost: number;
  /** Worst loss at settlement with the full hedge on (positive = a loss). */
  worst: number;
  /** House P&L at each grid price with the full hedge on. */
  profile: number[];
}

export interface DeskFill { id: number; t: number; venue: string; sym: string; expiry: number; instrument: string; qty: number; price: number; mark: number; fee: number; note: string }

export interface DeskResult {
  venue: string; sym: string; expiry: number; settle_price: number; bets: number; stakes: number; paid_out: number;
  hedge_payoff: number; hedge_cost: number; hedge_fees: number; t: number;
}

export interface DeskData { t: number; riskLimit: number; spreads: SpreadRow[]; series: DeskSeries[]; fills: DeskFill[]; results: DeskResult[] }

/** An open bet as the admin sees it: who placed it, their style ("human" for people), and its value now. */
export interface AdminBet { bet: Bet; trader: string; style: string; value: number }

/** A recent bet from anyone, for the tape. */
export interface RecentBet { id: number; sym: string; side: 'in' | 'out'; lo: number; hi: number; mult: number; stake: number; kind: string; t: number; name: string }
