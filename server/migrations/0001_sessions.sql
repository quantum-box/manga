-- One browser's sign-in. `id_hash` is the SHA-256 of the cookie, so a copy of
-- this table cannot be used to sign in here. Times are epoch milliseconds.
CREATE TABLE sessions (
  id_hash TEXT PRIMARY KEY,
  member_id TEXT NOT NULL,
  refresh_token TEXT NOT NULL,
  access_expires_at INTEGER NOT NULL,
  -- A refresh token works once: only the request that moves this may use it.
  refresh_locked_until INTEGER NOT NULL DEFAULT 0,
  ends_at INTEGER NOT NULL
);
CREATE INDEX sessions_member ON sessions (member_id);
