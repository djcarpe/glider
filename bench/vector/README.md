# Local cosine ranking benchmark

The Rust benchmark accepts two raw little-endian float32 matrices with 384 columns
and a TSV of exact neighbors. Row IDs start at one, query numbers at zero. It loads
an in-memory Glider graph through the vector API, using a string key for each row,
and excludes IDs divisible by five before ranking. For each probe setting it runs
one warmup pass and then times a second pass. Recall@10 is the fraction of the
exact ten eligible neighbors returned. The timer covers filtering, candidate search
and exact rescoring. It excludes setup, query embedding and application transport.

Run from the repository root. For a standalone fixture, the generator uses Python
with NumPy. The Glider engine and benchmark executable use only Rust's standard library.

```sh
python3 bench/vector/generate.py /tmp/glider-vectors
cargo run --release -p glider-bench --bin vector-rank -- \
  /tmp/glider-vectors/rows.f32 /tmp/glider-vectors/queries.f32 /tmp/glider-vectors/expected.tsv
```

## Comparing with pgvector

For identical input on both engines, use a scratch PostgreSQL database with
pgvector installed. Run the SQL in an empty output directory and convert its
binary exports before running the Rust benchmark on those three files.

```sh
repo=$(git rev-parse --show-toplevel)
mkdir -p /tmp/pg-glider-comparison
cd /tmp/pg-glider-comparison
psql -X -d "$BENCH_DATABASE" -f "$repo/bench/vector/pgvector.sql"
python3 "$repo/bench/vector/unpack.py"
cargo run --release --manifest-path "$repo/Cargo.toml" -p glider-bench --bin vector-rank -- \
  rows.f32 queries.f32 expected.tsv
```

The SQL uses 256 random centers, 500,000 clustered vectors rounded to half
precision, 400,000 eligible rows, and 30 queries. It times a server-side warm
exact scan and HNSW with ef_search 100. Both engines rank the same values.
The exact PostgreSQL result supplies the reference IDs. The NumPy fixture above
has the same shape and uses a different random number generator.

### Recorded run

Measured on an Intel Core i7-6700K with warm data, one query at a time.
These results cover the ranking operation on this synthetic distribution.

| Engine | Median (ms) | p95 (ms) | Recall@10 |
| --- | ---: | ---: | ---: |
| Glider, 320 probes | 1.316 | 1.853 | 90.7% |
| Glider, 512 probes | 1.491 | 1.986 | 95.3% |
| pgvector HNSW | 1.64 | 1.75 | 90.3% |
| pgvector exact | 195.54 | 242.84 | 100% |

Glider loaded and indexed the 500,000 precomputed vectors in 7.40 seconds
in memory. Disk I/O, cold starts, graph traversal and concurrent clients
need separate measurements for a deployment.
