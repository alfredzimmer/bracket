-- Bots look like everyone else: "trader-" and four hex digits, the same as a new person's default name.
-- Their style stays in bot_style, for the Desk only.
UPDATE users SET name = 'trader-' || substr(md5(id || ':name'), 1, 4) WHERE bot_style IS NOT NULL;
