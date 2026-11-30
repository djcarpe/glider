"""Generate an independent clustered fixture and exact top ten using NumPy."""
import argparse
from pathlib import Path

import numpy as np

parser = argparse.ArgumentParser()
parser.add_argument("directory", type=Path)
parser.add_argument("--rows", type=int, default=500_000)
args = parser.parse_args()
if args.rows < 13:
    parser.error("need at least ten visible rows")
args.directory.mkdir(parents=True, exist_ok=True)
rng = np.random.default_rng(313)
centers = rng.uniform(-1, 1, (256, 384))

def sample(ids):
    return (centers[ids % 256] + rng.uniform(-0.4, 0.4, (len(ids), 384))).astype("<f4")

queries = sample(np.arange(30))
queries.tofile(args.directory / "queries.f32")
unit_queries = queries.astype(float)
unit_queries /= np.linalg.norm(unit_queries, axis=1, keepdims=True)
best = [[] for _ in queries]
with (args.directory / "rows.f32").open("wb") as rows:
    for start in range(1, args.rows + 1, 4096):
        ids = np.arange(start, min(start + 4096, args.rows + 1))
        vectors = sample(ids)
        vectors.tofile(rows)
        visible = ids % 5 != 0
        ids = ids[visible]
        unit = vectors[visible].astype(float)
        unit /= np.linalg.norm(unit, axis=1, keepdims=True)
        scores = unit_queries @ unit.T
        for j, row in enumerate(scores):
            for i in np.argsort(-row)[:10]:
                best[j].append((row[i], ids[i]))
            best[j] = sorted(best[j], reverse=True)[:10]

with (args.directory / "expected.tsv").open("w") as expected:
    for j, matches in enumerate(best):
        for _, identity in matches:
            print(j, identity, sep="\t", file=expected)
