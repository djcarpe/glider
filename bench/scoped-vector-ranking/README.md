# Scoped Cypher ranking at 500,000 vectors

The harness runs `CALL vector.search` on a Glider memory graph. The recorded release builds used merged engine revision `0c8b0b9a060961b0f82b7f5d2cd2c6d5c488a655` and the live-scope optimization at `1b64dfae58014f672889166bf04789f7d589a00f`. It reads the same 500,000 384-dimensional corpus rows and 30 query rows as the pgvector baseline in the parent directory. Inputs are normalized for the Glider cosine space. PostgreSQL's reference uses cosine distance on its original halfvec rows.

The fixture puts every fifth row outside the scope, matching the visible set used by PostgreSQL's boolean predicate. The excluded rows cycle among four reasons: missing allowed label, wrong workspace, private node owned by somebody else, and missing mandatory context label. Admitted rows include private nodes owned by the reader. The harness asserts that every result set has 10 rows, none of them excluded, and measures overlap with the PostgreSQL exact top 10. The timed region includes Cypher parsing, preparation, live graph filters, ranking, and result construction. It excludes fixture loading and per-query printing. One unmeasured pass precedes the measured pass for each mode.

## Reproduce

Build the release benchmark with `cargo build --release -p glider-bench --bin vector-rank-cypher`. Then use a separate directory for the fixture and results.

```sh
source_dir=/absolute/path/to/glider
scratch_dir=$(mktemp -d)
cd "$scratch_dir"
psql -X -d "$bench_database" -f "$source_dir/bench/scoped-vector-ranking/fixture.sql" > postgres-boolean.txt
python3 "$source_dir/bench/scoped-vector-ranking/unpack.py"
"$source_dir/target/release/vector-rank-cypher" rows.f32 queries.f32 expected.tsv > glider-cypher.txt
psql -X -d "$bench_database" -f "$source_dir/bench/scoped-vector-ranking/postgres-scope.sql" > postgres-scoped.txt
```

Both SQL scripts use temporary tables in a pgvector-enabled test database. The fixture requires about 1.5 GB on disk. Run the engines sequentially on a quiet host. For each mode, the benchmark reports individual rows and interpolated median and p95 latency. Recall at 10 is the fraction of PostgreSQL exact top-10 IDs in the result. The original boolean-predicate PostgreSQL run used `hnsw.ef_search=100` and strict iterative scanning. The JSONB-predicate run mirrors how Ragentic's `Vectors.search/3` filters the label array and applies reader checks for public and person-visible rows.

## Warm results

Each row covers 30 timed queries requesting 10 results. Tests ran on one Linux workstation with an Intel i7-6700K and 32 GiB of RAM. Active builds competed for CPU, and tail timings varied across runs.

| Engine and mode | p50 (ms) | p95 (ms) | Recall at 10 |
| --- | ---: | ---: | ---: |
| Glider memory before optimization, exact | 1469.315 | 1872.449 | 1.000 |
| Glider memory before optimization, 64 probes | 4.995 | 15.099 | 0.750 |
| Glider memory before optimization, 128 probes | 8.009 | 18.762 | 0.817 |
| Glider memory before optimization, 256 probes | 9.970 | 15.210 | 0.877 |
| Glider memory before optimization, 320 probes | 13.073 | 23.602 | 0.907 |
| Glider memory before optimization, 384 probes | 15.687 | 65.007 | 0.930 |
| Glider memory before optimization, 512 probes | 15.979 | 22.951 | 0.953 |
| Glider memory after optimization, exact | 1149.538 | 1495.154 | 1.000 |
| Glider memory after optimization, 64 probes | 1.240 | 2.586 | 0.750 |
| Glider memory after optimization, 128 probes | 1.521 | 2.828 | 0.817 |
| Glider memory after optimization, 256 probes | 1.951 | 3.300 | 0.877 |
| Glider memory after optimization, 320 probes | 2.641 | 3.988 | 0.907 |
| Glider memory after optimization, 384 probes | 6.405 | 10.496 | 0.930 |
| Glider memory after optimization, 512 probes | 2.952 | 5.755 | 0.953 |
| PostgreSQL halfvec with boolean visibility, sequential exact | 195.54 | 242.84 | 1.000 |
| PostgreSQL halfvec with boolean visibility, HNSW | 1.64 | 1.75 | 0.903 |
| PostgreSQL halfvec with JSONB scope, exact | 1156.163 | 1419.476 | 1.000 |
| PostgreSQL halfvec with JSONB scope, HNSW relaxed ef40 | 4.277 | 4.928 | 0.820 |
| PostgreSQL halfvec with JSONB scope, HNSW strict ef100 | 7.282 | 8.412 | 0.923 |
| PostgreSQL halfvec with JSONB scope, HNSW strict ef200 | 9.129 | 9.712 | 0.953 |

Glider loaded and indexed the graph in 35.428 seconds before the change and 53.245 seconds after it under concurrent load. Peak process memory was 1.69 GiB in each run. Both Glider runs returned identical ordered results on all 210 measured queries, and each ranked row passed the visibility assertion. The exact passes matched all PostgreSQL ground-truth matches.

At equal 95.3% recall, optimized Glider's median was 2.952 ms and PostgreSQL's JSONB-scoped HNSW median was 9.129 ms. The test uses a memory graph and one synthetic tenant. Measurements cover the ranked query, including its admission predicates.
