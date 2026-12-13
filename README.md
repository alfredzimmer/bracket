# { bracket }

Bet where prices settle. Pick one of 7 markets (BTC, ETH, the S&P 500 and Nasdaq 100, NVDA, gold and oil: the ones
Derive lists options for) and a date, draw a price range, and if the settlement price lands inside
it (or outside it, if you bet that way) you get paid stake × multiplier.

The odds come from the real options market. Behind the scenes the house turns every bet into a set of
[Derive](https://derive.xyz) options, nets everyone's bets against each other, and hedges whatever risk is left over.
Users never touch an option.

**Paper trading only.** Every account starts with 10,000 demo USDC. Nothing holds keys or sends orders to any venue.
This is a learning project. `PLAN-hedged.md` has the reasoning and findings.

---

## Quick start

Needs Node 24+, pnpm, a Rust toolchain (rustup) with the `wasm32-unknown-unknown` target and the `wasm-bindgen`
CLI at the version in `Cargo.lock` (`cargo install wasm-bindgen-cli --version 0.2.130`), and Postgres (locally,
`brew install postgresql@17 && brew services start postgresql@17` works). `pnpm dev` builds the WebAssembly pricing
on first run, then starts the Rust API and Vite.

```sh
createdb bracket        # the dev database (DATABASE_URL defaults to postgres://localhost/bracket)
createdb bracket_test   # the test database (each test run makes its own schema in it)
pnpm install
pnpm dev
```

`pnpm dev` reads `.env` if there is one: copy `.env.example` to point at another database or to turn on logins.
The server applies its migrations (`crates/server/migrations/`) on boot.

Open http://localhost:5173.

| Page | URL | What it is |
| --- | --- | --- |
| Landing | `/` | Pick an asset, drag a range on its live distribution, and see the payout |
| Trade | `/#trade` | The trading terminal |
| Desk | `/#desk` | Behind the scenes: the house's book, its hedges, and hedging costs. Admins only (`ADMIN_EMAILS`) |

To run a production build on one port (:8787):

```sh
pnpm build && pnpm start
```

Or as a container: `podman build -t bracket . && podman run -p 8787:8787 bracket`.

Other commands: `pnpm test` (Rust tests + typecheck), `pnpm gen:types` (TypeScript types from the Rust API types),
`pnpm build:wasm`, and `pnpm report [hours]` (hedge-cost statistics, see below).

---

## What the user sees

1. **Pick a market and a date.** Each market uses the expiries Derive lists, such as 08:00 UTC dailies and Friday weeklies,
   out to 30 days.
2. **Draw a range.** Drag on the chart, click ladder rows, or type two prices. Edges snap to Derive's listed strikes.
3. **Get a quote.** The ticket shows the chance of landing in the range, the multiplier, and the payout. "How this is
   priced" shows the fair value, the skew, and which options cover the bet.
4. **Settle.** The bet pays in full if Derive's settlement price (a 30-minute average up to expiry) is inside the
   range, and part of it within one strike beyond either edge. Betting and closing early stop when that 30-minute
   window starts. Until then you can close early for what unwinding the bet's hedge returns.
5. **Compare.** The Leaderboard tab ranks everyone by equity (balance plus open bets at fair value). Rename yourself
   there.
6. **Log in (optional).** Everyone starts with an anonymous paper account saved in the browser. **Log in** (an email
   link, or GitHub/Google if they're switched on in Supabase) ties that account, with its balance and bets, to the
   login, so it opens on any device. See [Logins](#logins).
7. **Scroll back.** Scroll on the chart to zoom out over price history, and scroll sideways (or Shift + scroll) to pan
   back. History comes from the database, and anything missing is fetched from the market's venues and saved.

Every market is options-backed. The original model-priced practice expiries are gone from the app (the server still
settles any that were open); see [Practice markets](#practice-markets). SOL, XRP, HYPE, ZEC, VVV, LIT and PUMP were delisted; bets
still open on them settle on Derive's published price as usual (`RETIRED` in `crates/pricing/src/markets.rs`).

---

## How it works

### 1. Pricing a bet

- **Soft edges.** A range's edges are listed strikes. It pays 100% inside, and the payout tapers to 0 over one strike
  step beyond each edge. That payoff is exactly a call condor on Derive, so the house can cover it with no leftover risk.
- **Fair value** is that condor at Derive's mid prices: about the chance the range pays.
- **Hedge price** is what putting the condor on costs: bought at the ask (for an outside bet, $1 minus the condor sold
  at the bid), plus Derive's fee. The user pays this, so hedging a bet never costs the house.
- **Multiplier** = 1 ÷ hedge price × inventory skew. Payout is stake × multiplier.
- **Inventory skew** leans against crowded positions. A bet that adds to the house's worst-case loss on that expiry
  pays up to 10% less, and more so the more of the risk limit is already used. A bet that offsets the book pays up to
  1.5% more.
- The server re-prices every bet and rejects it if the multiplier fell more than 2% from what the screen showed.

Code: `crates/pricing/src/options.rs` (`range_shape`, `hedge_price`, `opt_quote`). The server links it and the browser runs it compiled
to WebAssembly, so the screen
and the server always agree.

### 2. How the house covers a bet

Every bet maps to a **condor**: four options on listed strikes that pay $1 across a band of prices.

- **Inside** bets are covered by their own condor: it pays exactly what the bet pays at every price.
- **Outside** bets are covered by $1 cash minus that condor.
- Bets placed before soft edges (hard-edged, `wl = wh = 0`) are covered by the condor on the strikes just outside the
  range (inside, for outside bets), which pays at least as much as the bet everywhere.

So the whole book for an expiry is just "net options held per strike". Bets on opposite sides cancel out.

### 3. Hedging (simulated)

- The house tracks each expiry's **worst-case loss**: the most it could lose at any settlement price, after the stakes
  it collected and the hedges it holds.
- When that passes the risk limit (`RISK_LIMIT`), the hedger works out the trades that would move the book toward
  fully covered, against live Derive bid/ask quotes and fees. It tries 0%, 25%, 50%, 75% and 100% of that move and
  picks the one where worst-case loss plus spread and fees paid is lowest. If no hedge helps more than it costs, the
  house carries the risk.
- Fills are **simulated** and logged. Below the forward price it uses puts plus a perp in place of calls, which is
  how a desk would actually do it.
- At settlement it records how the house did with and without its hedges (Desk → Settled expiries).

Code: `crates/server/src/options/book.rs`, `crates/server/src/options/hedger.rs`.

### 4. Measuring hedge costs (research)

Every 10 minutes the server prices a standard set of ranges on every Derive and Hypercall expiry, at fair value and
as a real trade would cost, and stores the result. `pnpm report` prints the summary. The Desk shows the last 24 hours.

The headline finding: Derive charges 0.03% of the underlying's full price on every option, and a condor has four of them,
so fees, not the bid/ask spread, are the biggest hedging cost. That's why the house nets bets first and hedges only
what's left.

### Practice markets

The original prototype markets. The app no longer offers them, since every market is now options-backed; the API
still accepts and settles them.
- **Pricing:** a flat-vol lognormal model (`shared/pricing.ts`) with no fee (multiplier = 1 ÷ win chance).
- **Settlement:** the first price at or after expiry from the asset's feed.

### Price feeds

Every market streams from several sources at once and takes its price from the first one in its list that has ticked
in the last 15 seconds. If the primary drops, the market moves to a backup within seconds and returns to the primary
once it recovers (the server logs each switch, and the market's source shows in the picker). Nothing is simulated: if
every source is down the market shows **Offline** and reconnects on its own.

| Market | Primary | Backups |
| --- | --- | --- |
| BTC, ETH | Coinbase spot | Kraken spot, Hyperliquid perp mid, Derive index |
| S&P 500, Nasdaq 100, NVDA, gold, oil | trade.xyz perp mid on Hyperliquid (`xyz:SP500`, `xyz:XYZ100`, `xyz:NVDA`, `xyz:GOLD`, `xyz:CL`) | Derive index (`US500`, `US100`, `NVDA`, `XAUT`, `WTI`) |

The trade.xyz perps track the underlying while its home market is open; nights and weekends they trade on their own
book, so expect drift from the last exchange print. Derive's index is the price its options settle on, polled every 2
seconds from its perp tickers. Backups can sit a little off the primary (gold's backup is XAUT, tokenized gold), so a
switch can show as a small step on the chart. Bets settle on Derive's published settlement price whichever feed the
chart is on. Chart history is backfilled at boot one market at a time (all at once trips Hyperliquid's rate limit),
from the first source with a candle API, or from the database if every venue refuses.

### Price history

Every live market's candles (1 minute to 6 hours) are written to the `candles` table every 30 seconds, along with the
history each feed backfills at boot. Scrolling the chart asks `GET /api/candles?before=…` for older pages. Where the
database has gaps, the server fetches that window from the market's venues and stores it first. So history
grows on its own and survives restarts. 1-minute candles are kept 14 days and 5-minute candles 90 days; bigger
sizes are kept forever (well under 200 MB a year across every market).

Code: `crates/server/src/history.rs`.

### Logins

Accounts stay anonymous until someone logs in. Logging in uses **Supabase Auth**: the browser signs in with Supabase
(an email link or an OAuth provider, through Supabase's REST endpoints, no SDK) and sends the access token to
`POST /api/auth/login` once. The server asks Supabase who the token belongs to and returns that account's Bracket
token, which the browser keeps using as before. The first login claims the browser's current anonymous account, so
its balance and bets carry over. Later logins, on any device, open the same account. Logging out starts a fresh
anonymous account in that browser. Without `SUPABASE_URL` and `SUPABASE_ANON_KEY`, logins are off.

Code: `crates/server/src/auth.rs`, `engine::login`, `web/src/auth.ts`, `web/src/components/Account.tsx`.

### Bots

`BOTS=<count>` runs simulated traders, so the house book has flow even with no visitors. Each bot is an ordinary
paper account named like anyone else's (`trader-` and four hex digits, so bots can't be told apart) and bets through the same code as people, on the
Derive-backed expiries only. Ten styles, in fixed proportions: scalpers (tight ranges, nearest expiry, out within the
hour), degens (random everything), trend followers and faders (leaning with or against the last 24 hours), farmers
(wide, low-paying ranges with big stakes), breakout traders (outside bets), lotto players (narrow long shots), closers
(take profit at +40%, stop at −60%), weekly holders and whales. Each bot also gets its own lean, stake size, pace and
favourite markets, derived from its id so they survive restarts. A bot that goes broke with nothing open resets, like
pressing Reset. Bots are tagged in `users.bot_style`, and the Desk shows the house's result against each style.

Code: `crates/server/src/bots.rs`.

### House pool

Stakes go into one pool and payouts come out of it. A bet is refused if its payout is over 0.5% of the pool, or if the
pool couldn't cover every open payout at once.

---

## Deploy (free, on Render + Supabase)

`render.yaml` describes one free Render web service that serves both the site and the API. Its data lives in a free
Supabase project (Postgres, plus Auth for logins).

1. **Supabase.** Create a project at [supabase.com](https://supabase.com), in a US West region (closest to Render's
   Oregon). Then:
   - **Connect → Session pooler**: copy the connection string (port 5432; it works over IPv4, which Render needs)
     and put your database password in it. That's `DATABASE_URL`. Don't use the transaction pooler (port 6543): the
     server uses prepared statements.
   - **Project Settings → API**: copy the project URL (`SUPABASE_URL`) and the anon / publishable key
     (`SUPABASE_ANON_KEY`). The anon key is public by design. Never use the service-role key here.
   - **Authentication → URL Configuration**: set the Site URL to your main deploy, and add every page the app is
     served from to **Redirect URLs**: `https://alfredz.me/bracket/`, your Render URL, and `http://localhost:5173`.
   - Email links work out of the box (Supabase's built-in mailer sends only a few emails an hour; add your own SMTP
     under Authentication → Emails for more). For GitHub or Google, switch the provider on under Authentication →
     Sign In / Providers and follow its steps.
2. **Render.** Sign in at [render.com](https://render.com) with GitHub, **New → Blueprint**, pick this repo, and click
   **Apply**. When it asks, fill in `DATABASE_URL`, `SUPABASE_URL` and `SUPABASE_ANON_KEY` (they're marked
   `sync: false`, so they live only in Render's dashboard).

The tables get row-level security switched on with no policies, so Supabase's public REST API can't read them. Only
the server, connecting as the database owner, can.

It builds the `Containerfile` (Rust server, WebAssembly pricing and the site, then a slim Debian image to run) and
redeploys on every push to `main`. The Rust dependencies compile in their own cached layer (cargo-chef), so a push
that doesn't touch `Cargo.toml`/`Cargo.lock` only recompiles Bracket's own crates and the site. `GET /api/version`
shows which commit is live.

Two things to know about the free tier:
- **It would sleep, so it pings itself.** Render's free tier spins down after 15 minutes without visitors. In
  production the server requests its own public URL (`RENDER_EXTERNAL_URL`, which Render sets) every 10 minutes, which
  counts as a visit. Running 24/7 uses ~744 of the 750 free hours a month, so keep this the only free service on the account.
  Set `KEEPALIVE_URL=off` to stop it. If it ever does sleep, the next visit takes about a minute.
- **Data lives in Supabase**, so accounts, bets, the house book and price history survive restarts and redeploys.
  Supabase pauses free projects after a week without database activity; the always-on server never lets that
  happen.

Vercel isn't an option as-is: it runs short-lived functions, and this server needs to stay running for its live feeds,
settlement and hedger.

### The copy on alfredz.me/bracket

The frontend is also served as static files from the personal site (GitHub Pages) and calls the Render API across
origins. `pnpm build:site` builds it with base path `/bracket/` and the API URL baked in, then copies it into
`../alfredzimmer.github.io/public/bracket`. Commit and push that repo to publish. Override with `API_BASE=…` and
`SITE_DIR=…`. The API only answers browsers from origins in `CORS_ORIGINS` (default `https://alfredz.me`).
Rebuild the site copy whenever the frontend or the API's shapes change, since the two deploy separately.

---

## Tech stack

| Part | What we used |
| --- | --- |
| Language | Rust for the server and pricing; TypeScript for the browser |
| Server | Rust: tokio + axum, reqwest and tokio-tungstenite for venue data. One binary (`bracket`) |
| Pricing | `crates/pricing`, shared: linked by the server, compiled to WebAssembly for the browser. TypeScript types generated by ts-rs |
| Database | Postgres (Supabase in production) via sqlx, async, with migrations embedded in the binary. Money is stored in integer cents |
| Logins | Supabase Auth (email links, OAuth), exchanged once for the account's own bearer token |
| Live updates | Server-Sent Events (prices every 500 ms, curves and books every 5 s) |
| Frontend | React 19 + Vite 8. Charts are hand-drawn on `<canvas>` and SVG, with no chart library |
| Styling | One plain CSS file (`web/src/styles.css`) with color tokens at the top. Inter font |
| Market data | Coinbase and Kraken public REST + WebSocket (spot); Hyperliquid public info API + WebSocket (perps); Derive v3 public JSON-RPC (options, settlement prices); Hypercall public REST (research only) |
| Package manager | pnpm |

---

## Project layout

```
crates/
  pricing/           Range pricing shared by server and browser: options.rs (condors, book, skew), model.rs
                     (practice markets), markets.rs, types.rs (API types)
  pricing-wasm/      WebAssembly bindings for the browser
  server/src/
    main.rs            startup, background loops, `bracket report`
    api.rs             HTTP routes, SSE stream, static site
    engine.rs          accounts, place / close / settle bets, leaderboard
    db.rs              Postgres pool and queries (schema in ../migrations/)
    auth.rs            Supabase Auth: who an access token belongs to
    history.rs         price history: writing candles, paging older ones, filling gaps from the venues
    feed.rs            Price feeds (Coinbase, Kraken, Hyperliquid, Derive index) with failover
    options/           venues.rs (Derive + Hypercall), chains.rs, book.rs, hedger.rs, exec.rs, research.rs
    tests.rs           end-to-end tests on Postgres, including a bit-for-bit check against the old TypeScript curve builder
  server/migrations/   SQL migrations, applied at boot
web/src/
  App.tsx            routing and the trading terminal
  pricing.ts         the WebAssembly pricing, wrapped
  gen/               TypeScript types generated from crates/pricing
  auth.ts            Supabase login (email link, OAuth redirect) without the SDK
  components/        Landing, Chart, Ladder, Ticket, Positions, Desk, Nav, Account (the login menu)
  styles.css         all styles and color tokens
shared/              The original TypeScript pricing, kept as the oracle for scripts/parity-fixtures.ts
scripts/             dev.mjs, build-wasm.mjs, gen-types.mjs, parity-fixtures.ts
```

---

## Settings

All optional, set as environment variables.

| Variable | Default | What it does |
| --- | --- | --- |
| `PORT` | `8787` | API / app port |
| `DATABASE_URL` | `postgres://localhost/bracket` | Postgres connection string. In production, Supabase's Session pooler URL |
| `DB_MAX_CONNS` | `5` | Database connection pool size |
| `SUPABASE_URL` / `SUPABASE_ANON_KEY` | unset | Supabase project URL and anon key. Both set: logins are on |
| `BOTS` | `0` | Number of simulated traders betting on the options-backed expiries (the public deploy runs 120) |
| `ADMIN_EMAILS` | unset | Comma-separated emails of logins that are admins. Only admins see and can open the Desk |
| `TEST_DATABASE_URL` | `postgres://localhost/bracket_test` | Database the tests use (each run gets fresh schemas) |
| `START_BALANCE` | `10000` | Demo USDC for new accounts |
| `POOL_START` | `2000000` | House pool seeded on first run |
| `MAX_PAYOUT_FRACTION` | `0.005` | Largest single payout, as a fraction of the pool |
| `RISK_LIMIT` | `10000` | Worst-case loss per expiry before the hedger acts (try `2000` to see it trade) |
| `OPT_MAX_DAYS` | `30` | Furthest Derive expiry offered |
| `OPT_OFF` | unset | `1` turns off Derive/Hypercall (practice markets only, works offline) |
| `KEEPALIVE_URL` | `RENDER_EXTERNAL_URL` | URL the production server pings every 10 min to stay awake on a free host; `off` disables it |
| `CORS_ORIGINS` | `https://alfredz.me` | Comma-separated sites whose pages may call the API from the browser; empty for same-origin only |
| `HYPERCALL_OFF` | unset | `1` stops polling Hypercall (set on the public deploy, since its terms bar redistributing its data) |
| `FEEDS_OFF` | unset | `1` connects to no price feed (offline work); every market shows as offline |
| `PROD` / `NODE_ENV=production` | unset | Serve the built site from `DIST_DIR` (default `dist`) |
| `SAMPLE_MS` / `SAMPLE_KEEP_DAYS` | `600000` / `14` | Hedge-cost sampling interval and retention (~3 MB a day) |

---

## API

Logged-in routes take `Authorization: Bearer <token>` (from `POST /api/session`).

| Route | Returns |
| --- | --- |
| `POST /api/session` | A new paper account: `{ token, account }` |
| `GET /api/auth/config` | Whether logins are on, with the Supabase URL and anon key: `{ enabled, url, anonKey }` |
| `POST /api/auth/login` | Trade a Supabase access token for the account's token: `{ accessToken }` → `{ token, account }` |
| `GET /api/me` · `POST /api/me/reset` | Your account, open bets and history · reset your balance |
| `POST /api/me/name` | Rename yourself on the leaderboard: `{ name }` (3–20 letters, digits, `-`, `_`) |
| `POST /api/bets` | Place a bet: `{ sym, series, side, lo, hi, stake, minMult }`. Derive expiries use `series: "opt:<expiry ms>"` |
| `POST /api/bets/:id/close` | Close early: `{ minValue }` |
| `GET /api/version` | The deployed git commit (`{ commit }`, from Render's `RENDER_GIT_COMMIT`; `dev` locally) |
| `GET /api/markets` | Assets, practice expiries, pool, server time |
| `GET /api/opt` | Derive expiries with their pricing curve and house book |
| `GET /api/candles?sym=BTC&gran=900` | Price candles (`gran`: 60, 300, 900, 3600, 21600 s). Add `before=<unix s>` (and `limit`, max 300) for the page of older candles ending there |
| `GET /api/stream?token=…` | SSE events: `prices`, `curves`, `account` |
| `GET /api/recent` | Latest 24 bets from everyone |
| `GET /api/leaderboard` | Top 25 by equity |
| `GET /api/desk` | Hedge costs, books, shadow positions and fills, settled results. Admins only: 401 without a login, 403 for others |

---

## Not built (on purpose)

This stops at simulated hedging. A real-money version would still need:
- **Accounts and money:** wallets and deposits/withdrawals.
- **Real hedging:** real order placement on Derive, with key management.
- **Protection and accounting:** rate limiting, a proper ledger, and monitoring.
- **Legal review:** selling range bets for real money is regulated almost everywhere, and Hypercall's terms exclude
  US persons.
