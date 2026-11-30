//! kept-cost: what reading kept derived data costs as the change journal
//! grows.
//!
//!   kept-cost DIR [--changed N]
//!
//! Loads DIR/graph.jsonl (a manufacturing graph from `mfg-gen`) in memory,
//! installs `changes`, keeps a dictionary of the hierarchy (`structure.plan
//! (store:)`) and a colouring of the stations, and times, best and median
//! of fifteen: one station written compactly with the kept dictionary, one
//! slice of 1,000 rows of `structure.read`, and `vector.search` over 20,000
//! vectors of 32 dimensions. Then it changes N nodes (300,000 by default)
//! and changes them back, so the journal holds that many entries over the
//! same graph, keeps both again (fresh, with
//! the journal long) and times the same calls. One line of JSON a phase on
//! standard output. It uses only the query language, so the same source
//! measures any build.

use std::fs::File;
use std::io::BufReader;
use std::time::Instant;

use glider::graph::Graph;
use glider::query::{self, QueryResult};
use glider::value::Value;
use glider_bench::structure::{subtree, types_arg, TEMPLATE_TYPES};

fn q(g: &mut Graph, src: &str, p: &[(String, Value)]) -> QueryResult {
    query::execute_with(g, src, p).unwrap_or_else(|e| panic!("{src}: {e}"))
}

/// Best and median of fifteen, in ms.
fn time(g: &mut Graph, src: &str, p: &[(String, Value)]) -> (f64, f64) {
    let mut t: Vec<f64> = (0..15)
        .map(|_| {
            let s = Instant::now();
            q(g, src, p);
            s.elapsed().as_secs_f64() * 1e3
        })
        .collect();
    t.sort_by(|a, b| a.partial_cmp(b).unwrap());
    (t[0], t[7])
}

fn entries(g: &mut Graph) -> i64 {
    q(g, "CALL changes.status()", &[]).rows[0][2]
        .as_i64()
        .unwrap_or(0)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dir = std::path::PathBuf::from(args.get(1).expect("usage: kept-cost DIR [--changed N]"));
    let changed: usize = args
        .iter()
        .position(|a| a == "--changed")
        .and_then(|i| args.get(i + 1))
        .map(|v| v.parse().expect("--changed: a number"))
        .unwrap_or(300_000);
    let mut g = Graph::memory();
    let mut r = BufReader::with_capacity(1 << 20, File::open(dir.join("graph.jsonl")).unwrap());
    let t = Instant::now();
    let (n, e) = query::import_jsonl_from(&mut g, &mut r, 1 << 20).unwrap();
    eprintln!(
        "loaded {n} nodes, {e} edges in {:.1} s",
        t.elapsed().as_secs_f64()
    );
    for x in ["changes", "structure", "vector"] {
        q(&mut g, &format!("CREATE EXTENSION {x}"), &[]);
    }
    let hier = format!("types: {}", types_arg(TEMPLATE_TYPES));
    let station = q(
        &mut g,
        "MATCH (s:Station) RETURN id(s) ORDER BY id(s) LIMIT 1",
        &[],
    )
    .rows[0][0]
        .as_i64()
        .unwrap() as u64;
    let below = &TEMPLATE_TYPES[4..];
    let nodes = Value::List(
        subtree(&g, station, below)
            .into_iter()
            .map(|n| Value::Int(n as i64))
            .collect(),
    );
    let sel = vec![("nodes".to_string(), nodes)];
    // A vector space of 20,000 nodes.
    q(&mut g, "CALL vector.create(space: 'v', dims: 32)", &[]);
    let ids: Vec<Value> = q(
        &mut g,
        "MATCH (n) RETURN id(n) ORDER BY id(n) LIMIT 20000",
        &[],
    )
    .rows
    .iter()
    .map(|r| r[0].clone())
    .collect();
    for c in ids.chunks(2000) {
        let vs: Vec<Value> = c
            .iter()
            .map(|id| {
                let i = id.as_i64().unwrap();
                Value::List(
                    (0..32)
                        .map(|j| Value::Float(((i * 31 + j * 7) % 97) as f64 / 97.0 + 0.01))
                        .collect(),
                )
            })
            .collect();
        q(
            &mut g,
            "CALL vector.put(space: 'v', ids: $ids, vectors: $vs)",
            &[
                ("ids".to_string(), Value::List(c.to_vec())),
                ("vs".to_string(), Value::List(vs)),
            ],
        );
    }
    let qv = vec![(
        "q".to_string(),
        Value::List(
            (0..32)
                .map(|j| Value::Float(j as f64 / 32.0 + 0.1))
                .collect(),
        ),
    )];
    let top = q(&mut g, "MATCH (n) RETURN max(id(n))", &[]).rows[0][0]
        .as_i64()
        .unwrap();
    for phase in ["short journal", "long journal"] {
        if phase == "long journal" {
            let t = Instant::now();
            q(
                &mut g,
                &format!(
                    "MATCH (n) WHERE id(n) > {} SET n.kept_cost = 1",
                    top - changed as i64
                ),
                &[],
            );
            // And back: the graph is as it was, so what is kept again is
            // what was kept before, and only the journal is longer.
            q(
                &mut g,
                &format!(
                    "MATCH (n) WHERE id(n) > {} REMOVE n.kept_cost",
                    top - changed as i64
                ),
                &[],
            );
            eprintln!(
                "changed {changed} nodes in {:.1} s",
                t.elapsed().as_secs_f64()
            );
        }
        let t = Instant::now();
        q(
            &mut g,
            &format!("CALL structure.plan({hier}, store: 'mfg', limit: 1)"),
            &[],
        );
        q(
            &mut g,
            "CALL structure.colors(depth: 2, labels: ['Station'], store: 'k', limit: 1)",
            &[],
        );
        eprintln!("kept both in {:.1} s", t.elapsed().as_secs_f64());
        let station = time(
            &mut g,
            "CALL structure.plan(dictionary: 'mfg', nodes: $nodes, text: 'compact', limit: 1)",
            &sel,
        );
        let read = time(&mut g, "CALL structure.read(name: 'k', limit: 1000)", &[]);
        let search = time(
            &mut g,
            "CALL vector.search(space: 'v', vector: $q, top: 10)",
            &qv,
        );
        let journal = entries(&mut g);
        println!(
            "{{\"phase\":\"{phase}\",\"journal_entries\":{journal},\"station_ms\":[{:.2},{:.2}],\"read_slice_ms\":[{:.2},{:.2}],\"search_ms\":[{:.2},{:.2}]}}",
            station.0, station.1, read.0, read.1, search.0, search.1
        );
    }
}
