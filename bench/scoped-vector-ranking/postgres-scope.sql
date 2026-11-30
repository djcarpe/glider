\set ON_ERROR_STOP on
\timing on
SET application_name = 'isolated graph scope vector benchmark';
SET maintenance_work_mem = '1GB';
SET work_mem = '32MB';
SET jit = off;

CREATE TEMP TABLE input_rows (id integer GENERATED ALWAYS AS IDENTITY, v vector(384));
CREATE TEMP TABLE input_queries (id integer GENERATED ALWAYS AS IDENTITY, v vector(384));
\copy input_rows(v) FROM 'rows.copy' (FORMAT binary)
\copy input_queries(v) FROM 'queries.copy' (FORMAT binary)

CREATE TEMP TABLE embeddings AS
SELECT id,
       jsonb_build_object(
         'ws', CASE WHEN hidden AND reason = 1 THEN 'other' ELSE 'team' END,
         'labels', CASE
           WHEN hidden AND reason = 0 THEN ARRAY['Context', 'Doc']
           WHEN hidden AND reason = 3 THEN ARRAY['Doc', 'AllowedDoc']
           ELSE ARRAY['Context', 'Doc', 'AllowedDoc']
         END,
         'reader', CASE
           WHEN hidden AND reason = 2 THEN 'other'
           WHEN NOT hidden AND id % 7 = 0 THEN 'reader'
           ELSE '*'
         END,
         'agent', NULL
       ) AS meta,
       v::halfvec(384) AS v
FROM (SELECT id, v, id % 5 = 0 AS hidden, id / 5 % 4 AS reason FROM input_rows) rows;
CREATE TEMP TABLE questions AS SELECT id - 1 AS q, v::halfvec(384) AS v FROM input_queries;
DROP TABLE input_rows, input_queries;
ANALYZE embeddings;

CREATE TEMP TABLE ground_truth (q integer, id integer);
\copy ground_truth FROM 'expected.tsv'

-- Mirrors Ragentic's two JSONB containment layers for its caller label filter
-- and workspace, visible labels, and reader rules. 'Context' expresses the
-- benchmark's mandatory-context rule in the same filter as 'Doc'.
CREATE FUNCTION pg_temp.measure(mode text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
  query record;
  matches int[];
  started timestamptz;
  duration_ms double precision;
BEGIN
  FOR query IN SELECT * FROM questions ORDER BY q LOOP
    started := clock_timestamp();
    EXECUTE $query$
      SELECT array_agg(id ORDER BY distance)
      FROM (
        SELECT id, v <=> $1 AS distance
        FROM embeddings
        WHERE meta @> '{"labels":["Doc", "Context"]}'
          AND (meta @> '{"ws":"team","labels":["AllowedDoc"],"reader":"*"}'
            OR meta @> '{"ws":"team","labels":["AllowedDoc"],"reader":"reader"}')
        ORDER BY v <=> $1 LIMIT 10
      ) admitted
    $query$ INTO matches USING query.v;
    duration_ms := extract(epoch FROM clock_timestamp() - started) * 1000;
    IF cardinality(matches) <> 10 OR EXISTS (SELECT 1 FROM unnest(matches) m WHERE m % 5 = 0) THEN
      RAISE EXCEPTION 'invalid admitted result for query %', query.q;
    END IF;
    INSERT INTO measures VALUES (mode, query.q, duration_ms, matches);
  END LOOP;
END;
$$;

DO $$
BEGIN
  IF EXISTS (
    SELECT 1 FROM embeddings
    WHERE (meta @> '{"labels":["Doc", "Context"]}'
      AND (meta @> '{"ws":"team","labels":["AllowedDoc"],"reader":"*"}'
        OR meta @> '{"ws":"team","labels":["AllowedDoc"],"reader":"reader"}'))
      IS DISTINCT FROM (id % 5 <> 0)
  ) THEN
    RAISE EXCEPTION 'visibility predicates disagree with reference fixture';
  END IF;
END;
$$;

CREATE TEMP TABLE measures (mode text, q integer, ms double precision, ids integer[]);
SELECT pg_temp.measure('exact warmup');
SELECT pg_temp.measure('exact');
CREATE INDEX scoped_hnsw ON embeddings USING hnsw(v halfvec_cosine_ops);
ANALYZE embeddings;

SET hnsw.iterative_scan = 'relaxed_order';
SET hnsw.ef_search = 40;
EXPLAIN (COSTS OFF)
SELECT id FROM embeddings
WHERE meta @> '{"labels":["Doc", "Context"]}'
  AND (meta @> '{"ws":"team","labels":["AllowedDoc"],"reader":"*"}'
    OR meta @> '{"ws":"team","labels":["AllowedDoc"],"reader":"reader"}')
ORDER BY v <=> (SELECT v FROM questions WHERE q = 1) LIMIT 10;
SELECT pg_temp.measure('hnsw relaxed ef40 warmup');
SELECT pg_temp.measure('hnsw relaxed ef40');

SET hnsw.iterative_scan = 'strict_order';
SET hnsw.ef_search = 100;
SELECT pg_temp.measure('hnsw strict ef100 warmup');
SELECT pg_temp.measure('hnsw strict ef100');
SET hnsw.ef_search = 200;
SELECT pg_temp.measure('hnsw strict ef200 warmup');
SELECT pg_temp.measure('hnsw strict ef200');

SELECT mode, count(*) AS queries,
       round(percentile_cont(0.50) WITHIN GROUP(ORDER BY ms)::numeric, 3) AS p50_ms,
       round(percentile_cont(0.95) WITHIN GROUP(ORDER BY ms)::numeric, 3) AS p95_ms,
       round(avg((SELECT count(*) FROM ground_truth t
         WHERE t.q = m.q AND t.id = ANY(m.ids))) / 10, 3) AS recall_at_10
FROM measures m WHERE mode NOT LIKE '% warmup'
GROUP BY 1 ORDER BY 1;
\copy (SELECT * FROM measures WHERE mode NOT LIKE '% warmup' ORDER BY mode, q) TO 'postgres-scoped.csv' (FORMAT csv, HEADER)
