-- Bracket's schema on Postgres (Supabase in production). Money columns are integer cents; times are Unix ms
-- unless a column says otherwise.

CREATE TABLE users (
  id TEXT PRIMARY KEY,
  -- Bearer token the browser keeps. Survives logins: signing in on another device hands back this same token.
  token TEXT NOT NULL UNIQUE,
  name TEXT NOT NULL,
  balance BIGINT NOT NULL,
  created_at BIGINT NOT NULL,
  -- Supabase Auth user id and email once the account is claimed by logging in; NULL for anonymous accounts.
  auth_id TEXT UNIQUE,
  email TEXT
);
CREATE INDEX users_name_ci ON users (lower(name));

CREATE TABLE bets (
  id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  user_id TEXT NOT NULL REFERENCES users(id),
  sym TEXT NOT NULL,
  series TEXT NOT NULL,
  side TEXT NOT NULL CHECK (side IN ('in', 'out')),
  lo DOUBLE PRECISION NOT NULL,
  hi DOUBLE PRECISION NOT NULL,
  stake BIGINT NOT NULL,
  mult DOUBLE PRECISION NOT NULL,
  payout BIGINT NOT NULL,
  prob DOUBLE PRECISION NOT NULL,
  spot DOUBLE PRECISION NOT NULL,
  created_at BIGINT NOT NULL,
  expires_at BIGINT NOT NULL,
  status TEXT NOT NULL DEFAULT 'open',
  settle_price DOUBLE PRECISION,
  returned BIGINT,
  closed_at BIGINT,
  kind TEXT NOT NULL DEFAULT 'model',
  -- Partial-payout widths of early soft-edged bets (0 for hard-edged ones).
  wl DOUBLE PRECISION NOT NULL DEFAULT 0,
  wh DOUBLE PRECISION NOT NULL DEFAULT 0,
  -- Strikes of the condor the house holds for a hard-edged range bet (NULL when covered by cash alone).
  h1 DOUBLE PRECISION,
  h2 DOUBLE PRECISION,
  h3 DOUBLE PRECISION,
  h4 DOUBLE PRECISION
);
CREATE INDEX bets_open ON bets (status, expires_at);
CREATE INDEX bets_user ON bets (user_id, created_at DESC);
CREATE INDEX bets_kind ON bets (kind, sym, expires_at, status);

CREATE TABLE pool (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  balance BIGINT NOT NULL
);

-- One settlement price per practice market and expiry, shared by every bet on it.
CREATE TABLE settlements (
  sym TEXT NOT NULL,
  expires_at BIGINT NOT NULL,
  price DOUBLE PRECISION NOT NULL,
  PRIMARY KEY (sym, expires_at)
);

-- Last price of simulated markets, so they resume where they left off.
CREATE TABLE sim_state (
  sym TEXT PRIMARY KEY,
  price DOUBLE PRECISION NOT NULL,
  updated_at BIGINT NOT NULL
);

-- Settlement prices published by the venue. Separate from settlements so an hourly practice bet and an
-- options-backed bet that expire at the same minute can settle on different sources.
CREATE TABLE opt_settlements (
  venue TEXT NOT NULL,
  sym TEXT NOT NULL,
  expires_at BIGINT NOT NULL,
  price DOUBLE PRECISION NOT NULL,
  PRIMARY KEY (venue, sym, expires_at)
);

-- What it would cost to buy or sell a range's condor on each venue, sampled every SAMPLE_MS.
-- Costs are USD per $1 of payout. NULL exec cost means some leg had no quote.
CREATE TABLE hedge_cost_samples (
  t BIGINT NOT NULL,
  venue TEXT NOT NULL,
  sym TEXT NOT NULL,
  expiry BIGINT NOT NULL,
  quote_kind TEXT NOT NULL,
  shape TEXT NOT NULL,
  lo DOUBLE PRECISION NOT NULL,
  hi DOUBLE PRECISION NOT NULL,
  mark DOUBLE PRECISION NOT NULL,
  buy DOUBLE PRECISION,
  sell DOUBLE PRECISION,
  fee DOUBLE PRECISION NOT NULL
);
CREATE INDEX hedge_cost_t ON hedge_cost_samples (t);

-- The shadow hedger's simulated positions. instrument is a venue name like BTC-20261120-70000-C or BTC-PERP;
-- cost is total USD paid (negative when sold), so P&L = qty × value − cost.
CREATE TABLE shadow_positions (
  venue TEXT NOT NULL,
  sym TEXT NOT NULL,
  expiry BIGINT NOT NULL,
  instrument TEXT NOT NULL,
  type TEXT NOT NULL CHECK (type IN ('C', 'P', 'PERP')),
  strike DOUBLE PRECISION NOT NULL,
  qty DOUBLE PRECISION NOT NULL,
  cost DOUBLE PRECISION NOT NULL,
  PRIMARY KEY (venue, sym, expiry, instrument)
);

CREATE TABLE shadow_fills (
  id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  t BIGINT NOT NULL,
  venue TEXT NOT NULL,
  sym TEXT NOT NULL,
  expiry BIGINT NOT NULL,
  instrument TEXT NOT NULL,
  qty DOUBLE PRECISION NOT NULL,
  price DOUBLE PRECISION NOT NULL,
  mark DOUBLE PRECISION NOT NULL,
  fee DOUBLE PRECISION NOT NULL,
  note TEXT NOT NULL
);
CREATE INDEX shadow_fills_series ON shadow_fills (sym, expiry, t);

-- One row per settled options-backed series: how the house did with and without the shadow hedge.
CREATE TABLE shadow_results (
  venue TEXT NOT NULL,
  sym TEXT NOT NULL,
  expiry BIGINT NOT NULL,
  settle_price DOUBLE PRECISION NOT NULL,
  bets BIGINT NOT NULL,
  stakes DOUBLE PRECISION NOT NULL,
  paid_out DOUBLE PRECISION NOT NULL,
  hedge_payoff DOUBLE PRECISION NOT NULL,
  hedge_cost DOUBLE PRECISION NOT NULL,
  hedge_fees DOUBLE PRECISION NOT NULL,
  t BIGINT NOT NULL,
  PRIMARY KEY (venue, sym, expiry)
);

-- Price history: OHLC candles per market and size. t is the bucket start in Unix seconds, gran its length in seconds.
-- Live feeds write here every 30 s; older pages are filled from Coinbase or Hyperliquid when someone scrolls back.
CREATE TABLE candles (
  sym TEXT NOT NULL,
  gran INTEGER NOT NULL,
  t BIGINT NOT NULL,
  o DOUBLE PRECISION NOT NULL,
  h DOUBLE PRECISION NOT NULL,
  l DOUBLE PRECISION NOT NULL,
  c DOUBLE PRECISION NOT NULL,
  PRIMARY KEY (sym, gran, t)
);

-- The server connects as the table owner. Supabase's public API roles get no access: nothing here is meant to be
-- read through Supabase's REST endpoints, only through Bracket's own API.
DO $$
BEGIN
  IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'anon') THEN
    EXECUTE 'ALTER TABLE users ENABLE ROW LEVEL SECURITY';
    EXECUTE 'ALTER TABLE bets ENABLE ROW LEVEL SECURITY';
    EXECUTE 'ALTER TABLE pool ENABLE ROW LEVEL SECURITY';
    EXECUTE 'ALTER TABLE settlements ENABLE ROW LEVEL SECURITY';
    EXECUTE 'ALTER TABLE sim_state ENABLE ROW LEVEL SECURITY';
    EXECUTE 'ALTER TABLE opt_settlements ENABLE ROW LEVEL SECURITY';
    EXECUTE 'ALTER TABLE hedge_cost_samples ENABLE ROW LEVEL SECURITY';
    EXECUTE 'ALTER TABLE shadow_positions ENABLE ROW LEVEL SECURITY';
    EXECUTE 'ALTER TABLE shadow_fills ENABLE ROW LEVEL SECURITY';
    EXECUTE 'ALTER TABLE shadow_results ENABLE ROW LEVEL SECURITY';
    EXECUTE 'ALTER TABLE candles ENABLE ROW LEVEL SECURITY';
  END IF;
END $$;
