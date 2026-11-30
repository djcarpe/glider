\set ON_ERROR_STOP on
\timing on
SET application_name = 'graphx isolated ranking benchmark';
SET maintenance_work_mem = '1GB';
SET work_mem = '32MB';
SET jit = off;
SELECT setseed(0.313);
CREATE TEMP TABLE centers AS SELECT n, ARRAY(SELECT (random()*2-1)::real FROM generate_series(1,384) d WHERE n>=0) c FROM generate_series(0,255)n;
CREATE FUNCTION pg_temp.sample(c real[]) RETURNS halfvec LANGUAGE sql VOLATILE AS $$ SELECT ARRAY(SELECT (v+(random()-0.5)*0.8)::real FROM unnest(c) v)::halfvec(384) $$;
CREATE TEMP TABLE embeddings(id int, visible boolean, v halfvec(384)) WITH (parallel_workers=0);
INSERT INTO embeddings SELECT i, i%5<>0, pg_temp.sample(c.c) FROM generate_series(1,500000)i JOIN centers c ON c.n=i%256;
CREATE TEMP TABLE questions AS SELECT n, pg_temp.sample(c)::halfvec(384) AS v FROM centers WHERE n<30;
\copy (select v::vector from embeddings order by id) to 'rows.copy' (format binary)
\copy (select v::vector from questions order by n) to 'queries.copy' (format binary)
ANALYZE embeddings;
CREATE TEMP TABLE measures(mode text,q int,ms double precision,ids int[]);
CREATE FUNCTION pg_temp.measure(m text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE q record; matches int[]; t timestamptz; duration double precision;
BEGIN
 FOR q IN SELECT * FROM questions ORDER BY n LOOP
   t := clock_timestamp();
   EXECUTE 'SELECT array_agg(id ORDER BY dist) FROM (SELECT id,v <=> $1 AS dist FROM embeddings WHERE visible ORDER BY v <=> $1 LIMIT 10) r' INTO matches USING q.v;
   duration := extract(epoch FROM clock_timestamp()-t)*1000;
   INSERT INTO measures VALUES(m,q.n,duration,matches);
 END LOOP;
END $$;
SELECT pg_temp.measure('exact warmup');
SELECT pg_temp.measure('exact');
\copy (select q,unnest(ids) from measures where mode='exact' order by q) to 'expected.tsv'
CREATE INDEX rank_hnsw ON embeddings USING hnsw(v halfvec_cosine_ops);
ANALYZE embeddings;
SET hnsw.iterative_scan='strict_order';
SET hnsw.ef_search=100;
EXPLAIN (COSTS OFF) SELECT id FROM embeddings WHERE visible ORDER BY v <=> (SELECT v FROM questions WHERE n=1) LIMIT 10;
SELECT pg_temp.measure('index warmup');
SELECT pg_temp.measure('hnsw');
SELECT m.mode,count(*) AS queries, round(percentile_cont(0.5) WITHIN GROUP(ORDER BY m.ms)::numeric,2) AS median_ms,round(percentile_cont(0.95) WITHIN GROUP(ORDER BY m.ms)::numeric,2) AS p95_ms, round(avg((SELECT count(*) FROM unnest(m.ids) i WHERE i=ANY(e.ids)))/10,3) AS recall_at_10 FROM measures m JOIN measures e ON e.mode='exact' AND e.q=m.q WHERE m.mode IN ('hnsw','exact') GROUP BY 1 ORDER BY 1;
