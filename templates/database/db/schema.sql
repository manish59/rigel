-- A table to try the template on an empty Postgres. With your own app, skip this: the
-- requests read your app's `users` table (change the SQL to your schema).
--
--   rigel db query . app -e local --file db/schema.sql --allow-writes
CREATE TABLE IF NOT EXISTS users (
  id      INTEGER PRIMARY KEY,
  email   TEXT NOT NULL UNIQUE,
  name    TEXT NOT NULL,
  active  BOOLEAN NOT NULL DEFAULT TRUE
);

INSERT INTO users (id, email, name, active) VALUES
  (1, 'ada@example.test', 'Ada', TRUE),
  (2, 'grace@example.test', 'Grace', TRUE)
ON CONFLICT (id) DO NOTHING;
