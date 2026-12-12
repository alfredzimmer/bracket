-- Simulated traders (BOTS=<count>): the trading style of a bot account; NULL for people.
ALTER TABLE users ADD COLUMN bot_style TEXT;
CREATE INDEX users_bot_style ON users (bot_style) WHERE bot_style IS NOT NULL;
