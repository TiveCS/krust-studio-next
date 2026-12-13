-- 1,000,000 deterministic rows, generated on the server by the Sequence
-- engine. Every tenth note is NULL. Same values as the Postgres big_table.
CREATE TABLE big_table (
    id         BIGINT PRIMARY KEY,
    customer   VARCHAR(64) NOT NULL,
    email      VARCHAR(128) NOT NULL,
    status     VARCHAR(16) NOT NULL,
    total      DECIMAL(12, 2) NOT NULL,
    created_at DATETIME NOT NULL,
    note       TEXT
) CHARACTER SET utf8mb4;

INSERT INTO big_table
SELECT
    seq,
    CONCAT('customer ', seq),
    CONCAT('user', seq, '@example.com'),
    ELT(1 + seq % 4, 'new', 'paid', 'shipped', 'cancelled'),
    ROUND(1 + (seq % 100000) / 100, 2),
    TIMESTAMP '2024-01-01 00:00:00' + INTERVAL seq MINUTE,
    IF(seq % 10 = 0, NULL, CONCAT('note ', seq))
FROM seq_1_to_1000000;

ANALYZE TABLE big_table;
