-- 1,000,000 deterministic rows, generated on the server. Every tenth note is NULL.
CREATE TABLE big_table (
    id         bigint PRIMARY KEY,
    customer   text NOT NULL,
    email      text NOT NULL,
    status     text NOT NULL,
    total      numeric(12, 2) NOT NULL,
    created_at timestamptz NOT NULL,
    note       text
);

INSERT INTO big_table
SELECT
    g,
    'customer ' || g,
    'user' || g || '@example.com',
    (ARRAY['new', 'paid', 'shipped', 'cancelled'])[1 + g % 4],
    round(1 + (g % 100000) / 100.0, 2),
    timestamptz '2024-01-01 00:00:00+00' + g * interval '1 minute',
    CASE WHEN g % 10 = 0 THEN NULL ELSE 'note ' || g END
FROM generate_series(1, 1000000) AS g;

ANALYZE big_table;
