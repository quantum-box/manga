-- One purchase of one episode. An episode is named by series and number: its
-- publish ID changes with every revision. Times are epoch milliseconds.
CREATE TABLE orders (
  id TEXT PRIMARY KEY,
  member_id TEXT NOT NULL,
  series_id TEXT NOT NULL,
  number INTEGER NOT NULL,
  amount_yen INTEGER NOT NULL,
  status TEXT NOT NULL DEFAULT 'pending'
    CHECK (status IN ('pending', 'paid', 'refunded', 'canceled')),
  payment_intent_id TEXT UNIQUE,
  -- What the payment form needs to continue an unfinished payment.
  payment_form TEXT,
  created_at INTEGER NOT NULL,
  paid_at INTEGER,
  refunded_at INTEGER,
  canceled_at INTEGER
);
-- Two tabs share one order, so an episode cannot be charged twice.
CREATE UNIQUE INDEX orders_one_live ON orders (member_id, series_id, number)
  WHERE status IN ('pending', 'paid');
