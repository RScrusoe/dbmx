-- MyDBMS integration-test fixtures. Idempotent: drops and recreates the
-- fixture databases on every run. Seeded by scripts/test-integration.sh.

SET NAMES utf8mb4;

DROP DATABASE IF EXISTS mydbms_it;
CREATE DATABASE mydbms_it CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci;
USE mydbms_it;

DROP DATABASE IF EXISTS mydbms_it_extra;
CREATE DATABASE mydbms_it_extra CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci;

-- ---------------------------------------------------------------------------
-- types_kitchen: one table exercising every typed-cell path (F-031).
-- ---------------------------------------------------------------------------

CREATE TABLE types_kitchen (
    id            BIGINT UNSIGNED NOT NULL AUTO_INCREMENT,
    flag          TINYINT(1)      NOT NULL DEFAULT 0,
    small_int     SMALLINT        NULL,
    regular_int   INT             NULL,
    big_int       BIGINT          NULL,
    huge_unsigned BIGINT UNSIGNED NULL,
    ratio         DOUBLE          NULL,
    price         DECIMAL(20,4)   NULL,
    short_text    VARCHAR(64)     NULL,
    long_text     TEXT            NULL,
    payload       VARBINARY(255)  NULL,
    blob_data     BLOB            NULL,
    doc           JSON            NULL,
    only_date     DATE            NULL,
    created_at    DATETIME        NULL,
    precise_at    DATETIME(6)     NULL,
    updated_ts    TIMESTAMP       NULL,
    duration      TIME            NULL,
    status        ENUM('active','archived','deleted') NULL,
    tags          SET('alpha','beta','gamma')         NULL,
    PRIMARY KEY (id)
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4;

INSERT INTO types_kitchen
    (flag, small_int, regular_int, big_int, huge_unsigned, ratio, price,
     short_text, long_text, payload, blob_data, doc,
     only_date, created_at, precise_at, updated_ts, duration, status, tags)
VALUES
    (1, 42, -7, 9223372036854775807, 18446744073709551615, 3.75,
     1234567890123456.7890,
     'plain', CONCAT('HEAD-', REPEAT('abcdefghij', 120)), X'00FF10',
     X'DEADBEEF', '{"kind": "order", "total": 12.5, "items": [1, 2, 3]}',
     '2031-02-03', '2031-02-03 04:05:06', '2031-02-03 04:05:06.123456',
     '2026-01-15 08:30:00', '13:14:15', 'active', 'alpha,beta'),
    (0, NULL, NULL, -9223372036854775808, 10000000000000000000, -0.5,
     0.0001,
     '日本語テキスト 🚀 emoji ✓', NULL, NULL, NULL, '[]',
     NULL, NULL, NULL, NULL, NULL, 'archived', ''),
    (1, 32767, 2147483647, 0, 0, 2.25,
     -99.9999,
     '', REPEAT('tail-', 250), X'41', NULL,
     '{"nested": {"deep": true}, "note": "plain note"}',
     '2024-12-31', '2024-06-01 23:59:59', '1999-12-31 23:59:59.999999',
     '2026-05-05 05:05:05', '00:00:00', 'deleted', 'gamma');

-- Zero-date row: requires relaxed sql_mode for this session only (F-031 pins
-- that the client renders these raw instead of failing).
SET SESSION sql_mode = '';
INSERT INTO types_kitchen
    (flag, price, short_text, doc, only_date, created_at, status)
VALUES
    (0, 1.0000, 'zero dates', NULL, '0000-00-00', '0000-00-00 00:00:00', 'active');
SET SESSION sql_mode = 'STRICT_TRANS_TABLES';

-- ---------------------------------------------------------------------------
-- composite_pk / no_pk / created_ts / wide_rows: structural cases.
-- ---------------------------------------------------------------------------

CREATE TABLE composite_pk (
    tenant_id   INT          NOT NULL,
    external_id VARCHAR(32)  NOT NULL,
    note        VARCHAR(255) NULL,
    score       DECIMAL(10,2) NULL,
    PRIMARY KEY (tenant_id, external_id)
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4;

INSERT INTO composite_pk (tenant_id, external_id, note, score) VALUES
    (1, 'alpha',  'first tenant row', 10.50),
    (1, 'beta',   NULL,               20.25),
    (2, 'alpha',  'second tenant',    NULL),
    (2, 'omega',  'last',             0.00);

CREATE TABLE no_pk (
    label VARCHAR(64) NOT NULL,
    value INT NULL
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4;

INSERT INTO no_pk (label, value) VALUES ('one', 1), ('two', NULL), ('three', 3);

-- No auto-increment column, so the timestamp-name heuristic (F-026) is what
-- picks the default sort here.
CREATE TABLE created_ts (
    id          INT NOT NULL,
    label       VARCHAR(50) NULL,
    timecreated DATETIME    NULL,
    updated_at  DATETIME    NULL,
    PRIMARY KEY (id),
    KEY idx_created_ts_timecreated (timecreated)
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4;

INSERT INTO created_ts (id, label, timecreated, updated_at) VALUES
    (1, 'oldest', '2020-01-01 00:00:00', '2021-01-01 00:00:00'),
    (2, 'middle', '2022-06-15 12:30:00', '2023-01-01 00:00:00'),
    (3, 'newest', '2030-12-31 23:59:59', '2024-07-04 16:20:00');

-- event_time is the preferred generic event timestamp when multiple indexed
-- timestamp-like columns are available; created_at deliberately sorts opposite.
CREATE TABLE event_time_ts (
    id          INT NOT NULL,
    event_time  DATETIME    NULL,
    created_at  DATETIME    NULL,
    PRIMARY KEY (id),
    KEY idx_event_time (event_time),
    KEY idx_event_time_ts_created_at (created_at)
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4;

INSERT INTO event_time_ts (id, event_time, created_at) VALUES
    (1, '2020-01-01 00:00:00', '2030-12-31 23:59:59'),
    (2, '2022-06-15 12:30:00', '2022-06-15 12:30:00'),
    (3, '2030-12-31 23:59:59', '2020-01-01 00:00:00');

-- Timestamp-like column intentionally has no index: it must not be chosen as
-- an implicit sort, but callers can still request it explicitly.
CREATE TABLE unindexed_created_ts (
    id           INT NOT NULL,
    label        VARCHAR(50) NULL,
    time_created DATETIME    NULL,
    PRIMARY KEY (id)
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4;

INSERT INTO unindexed_created_ts (id, label, time_created) VALUES
    (1, 'oldest', '2020-01-01 00:00:00'),
    (2, 'middle', '2022-06-15 12:30:00'),
    (3, 'newest', '2030-12-31 23:59:59');

CREATE TABLE wide_rows (
    id    BIGINT UNSIGNED NOT NULL AUTO_INCREMENT,
    grp   INT NOT NULL,
    name  VARCHAR(32) NOT NULL,
    score INT NULL,
    PRIMARY KEY (id)
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4;

INSERT INTO wide_rows (grp, name, score)
WITH RECURSIVE seq(n) AS (
    SELECT 1 UNION ALL SELECT n + 1 FROM seq WHERE n < 60
)
SELECT n MOD 3, CONCAT('row-', LPAD(n, 3, '0')),
       CASE WHEN n MOD 7 = 0 THEN NULL ELSE (n * 13) MOD 1000 END
FROM seq;

CREATE VIEW active_types AS
SELECT id, short_text, status FROM types_kitchen WHERE status = 'active';

-- Legacy pre-existing integration tests query this shape (JSON + text
-- projections with a WHERE on name).
CREATE TABLE background_workflow (
    id         BIGINT UNSIGNED NOT NULL AUTO_INCREMENT,
    name       VARCHAR(128) NOT NULL,
    utm_config JSON NULL,
    PRIMARY KEY (id)
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4;

INSERT INTO background_workflow (name, utm_config)
VALUES ('test', '{"source": "seed", "enabled": true}'),
       ('other', NULL);

-- Live Contains-filter fixtures on the JSON column. Row 6 has "newsletter"
-- only in its tag so a substring over the whole document must NOT match the
-- "source": "newsletter" predicate. Rows 7/8 pin literal wildcard binding:
-- LIKE '%50%_off%' would also match row 8, LOCATE must not. Row 5 carries
-- multibyte Japanese text and an emoji in both the text and JSON columns.
INSERT INTO background_workflow (id, name, utm_config) VALUES
    (3, 'newsletter-a', '{"source": "newsletter", "tag": "summer_sale"}'),
    (4, 'newsletter-b', '{"source": "newsletter", "tag": "100%_off"}'),
    (5, '日本語-🚀-campaign', '{"source": "social 🚀", "tag": "日本語テキスト 🚀 ✓"}'),
    (6, 'tag-only', '{"source": "search", "tag": "newsletter"}'),
    (7, 'literal-wildcards', '{"source": "promo", "tag": "50%_off"}'),
    (8, 'wildcard-decoy', '{"source": "promo", "tag": "50XXaoff"}');

-- ---------------------------------------------------------------------------
-- stats_kitchen: rich-overview statistics fixture (F-067 / T-036). Four
-- distinct indexes cover primary, unique, plain, and composite cardinality;
-- InnoDB leaves CARDINALITY NULL until the first ANALYZE TABLE.
-- ---------------------------------------------------------------------------

CREATE TABLE stats_kitchen (
    id      BIGINT       NOT NULL AUTO_INCREMENT,
    email   VARCHAR(128) NOT NULL,
    grp     INT          NOT NULL,
    payload JSON         NULL,
    PRIMARY KEY (id),
    UNIQUE KEY uk_stats_email (email),
    KEY idx_stats_grp (grp),
    KEY idx_stats_grp_email (grp, email)
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4;

INSERT INTO stats_kitchen (email, grp, payload) VALUES
    ('alpha@example.test',   1, '{"kind": "a", "total": 1}'),
    ('beta@example.test',    1, NULL),
    ('gamma@example.test',   2, '{"kind": "b"}'),
    ('delta@example.test',   2, '[1, 2, 3]'),
    ('epsilon@example.test', 3, NULL),
    ('zeta@example.test',    3, '{"nested": {"ok": true}}');

-- ---------------------------------------------------------------------------
-- export_heavy: >10k-row fixture proving no read path can load an unbounded
-- result set. Two small recursive sequences cross-joined stay far below
-- cte_max_recursion_depth (1000); ORDER BY pins id = n so pagination
-- assertions can name exact ids.
-- ---------------------------------------------------------------------------

CREATE TABLE export_heavy (
    id    BIGINT UNSIGNED NOT NULL AUTO_INCREMENT,
    bucket INT           NOT NULL,
    label VARCHAR(32)   NOT NULL,
    score INT           NULL,
    PRIMARY KEY (id)
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4;

INSERT INTO export_heavy (bucket, label, score)
WITH RECURSIVE seq_a(i) AS (
    SELECT 1 UNION ALL SELECT i + 1 FROM seq_a WHERE i < 110
),
seq_b(j) AS (
    SELECT 0 UNION ALL SELECT j + 1 FROM seq_b WHERE j < 112
),
candidates AS (
    SELECT a.i + b.j * 110 AS n FROM seq_a a CROSS JOIN seq_b b
)
SELECT n MOD 20,
       CONCAT('heavy-', LPAD(n, 5, '0')),
       CASE WHEN n MOD 9 = 0 THEN NULL ELSE (n * 7) MOD 1000 END
FROM candidates
WHERE n <= 12340
ORDER BY n;

-- ---------------------------------------------------------------------------
-- weird names: quoted-identifier torture (spaces + reserved words).
-- ---------------------------------------------------------------------------

CREATE TABLE `weird names` (
    `id`     BIGINT UNSIGNED NOT NULL AUTO_INCREMENT,
    `order`  VARCHAR(64)     NOT NULL,
    `group`  INT             NULL,
    `select` TEXT            NULL,
    PRIMARY KEY (`id`)
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4;

INSERT INTO `weird names` (`order`, `group`, `select`) VALUES
    ('first', 10, 'plain'),
    ('second', NULL, NULL),
    ('third', 20, '');

-- ---------------------------------------------------------------------------
-- dup_keys: heavy duplicate sort keys for pagination determinism sweeps.
-- ---------------------------------------------------------------------------

CREATE TABLE dup_keys (
    id  BIGINT UNSIGNED NOT NULL AUTO_INCREMENT,
    grp INT NOT NULL,
    seq INT NOT NULL,
    PRIMARY KEY (id)
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4;

INSERT INTO dup_keys (grp, seq)
WITH RECURSIVE seq(n) AS (
    SELECT 1 UNION ALL SELECT n + 1 FROM seq WHERE n < 48
)
SELECT n MOD 4, n FROM seq;

-- ---------------------------------------------------------------------------
-- giant_cells: cell preview and 16 MiB read-cap boundary fixture. Payloads
-- are built server-side with REPEAT so no oversized client packet is needed;
-- bytes == characters keeps OCTET_LENGTH assertions exact.
-- ---------------------------------------------------------------------------

CREATE TABLE giant_cells (
    id      BIGINT UNSIGNED NOT NULL AUTO_INCREMENT,
    label   VARCHAR(32) NOT NULL,
    payload LONGTEXT    NULL,
    PRIMARY KEY (id)
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4;

INSERT INTO giant_cells (label, payload) VALUES
    ('small', 'tiny'),
    ('under_cap', REPEAT('a', 1048576)),
    ('over_cap', REPEAT('b', 16777217));

-- ---------------------------------------------------------------------------
-- Second database: catalog scoping and exact-name resolution.
-- ---------------------------------------------------------------------------

USE mydbms_it_extra;

CREATE TABLE lonely (
    id   INT NOT NULL AUTO_INCREMENT,
    note TEXT NULL,
    PRIMARY KEY (id)
) ENGINE = InnoDB DEFAULT CHARSET = utf8mb4;

INSERT INTO lonely (note) VALUES ('the only table in the extra database'), (NULL);

-- Export races create and drop tables here so catalog fixtures stay static.
DROP DATABASE IF EXISTS mydbms_export_fixture;
CREATE DATABASE mydbms_export_fixture CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci;
