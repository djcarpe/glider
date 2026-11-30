//! The loops this slice added keep the statement's budget (docs/DERIVED.md,
//! "Budgets for procedures"): the content digest when a colouring is kept,
//! `expand` in slices (its first slice checks every root), the whole read
//! of a colouring kept by the first record version, and the journal's
//! newest position written with each change. Stopped by a step budget or a
//! time budget, each is an error, never an answer or an end row, and
//! leaves the graph and every keyspace as they were.

use glider::graph::Graph;
use glider::query::{self, QueryLimits, QueryResult};
use glider::value::Value;

fn q(g: &mut Graph, src: &str) -> QueryResult {
    query::execute(g, src).unwrap_or_else(|e| panic!("{src}: {e}"))
}

fn steps(n: u64) -> QueryLimits {
    QueryLimits {
        max_steps: Some(n),
        max_rows: 100_000,
        ..Default::default()
    }
}

fn millis(n: u64) -> QueryLimits {
    QueryLimits {
        max_millis: Some(n),
        max_rows: 100_000,
        ..Default::default()
    }
}

/// Everything a stop could leave behind: the graph and the keyspaces.
fn state(g: &Graph) -> (String, Vec<(Vec<u8>, Vec<u8>)>, u64) {
    let mut out = Vec::new();
    for ns in ["structure", "changes"] {
        g.ext_scan(ns, b"", &mut |k, v| {
            out.push((k.to_vec(), v.to_vec()));
            true
        });
    }
    (query::export_jsonl(g), out, g.revision())
}

fn graph() -> Graph {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION changes");
    q(&mut g, "CREATE EXTENSION structure");
    for i in 0..200 {
        q(
            &mut g,
            &format!(
                "CREATE (s:Station {{code: 'S{i}'}}), (s)-[:HAS]->(:Part {{k: 0, v: {}}}), (s)-[:HAS]->(:Part {{k: 1, v: {}}}), (s)-[:HAS]->(:Part {{k: 2, v: {}}})",
                i * 10,
                i * 10 + 1,
                i * 10 + 2
            ),
        );
    }
    g
}

/// Rewrite a kept colouring's record as the first version wrote it.
fn make_version_1(g: &mut Graph, name: &str) {
    let mut key = vec![b'm'];
    key.extend_from_slice(name.as_bytes());
    let mut v = g.ext_get("structure", &key).expect("a kept colouring");
    v[0] = 1;
    v.truncate(v.len() - 16);
    g.ext_write("structure", vec![(key, v)], Vec::new())
        .unwrap();
}

/// The calls under test, on `g`: each answers without a budget.
fn calls(g: &mut Graph) -> Vec<String> {
    q(g, "CALL structure.colors(depth: 2, store: 'v1')");
    make_version_1(g, "v1");
    let args = "types: ['HAS'], labels: ['Station']";
    let r = q(g, &format!("CALL structure.templates({args})"));
    let at = r.columns.iter().position(|c| c == "template").unwrap();
    let Value::Text(id) = r.rows[0][at].clone() else {
        panic!()
    };
    let roots: Vec<String> = q(g, "MATCH (s:Station) RETURN id(s) ORDER BY id(s)")
        .rows
        .iter()
        .map(|r| r[0].as_i64().unwrap().to_string())
        .collect();
    let expand = format!(
        "CALL structure.expand(of: '{id}', root: [{}], {args}, limit: 70",
        roots.join(", ")
    );
    // A continuation: the cursor of an unbudgeted first slice.
    let first = q(g, &format!("{expand})"));
    let (_, end) = glider::ext::slices::split(&first).unwrap();
    let Some(Value::Text(next)) = end.next else {
        panic!("expand took one slice")
    };
    vec![
        "CALL structure.colors(depth: 2, store: 'c')".to_string(),
        format!("{expand})"),
        format!("{expand}, after: '{next}')"),
        "CALL structure.read(name: 'v1')".to_string(),
        "MATCH (p:Part) SET p.t = 1".to_string(),
    ]
}

/// At every step budget below what each call needs, it fails with the
/// budget's error and leaves everything as it was; with enough, it
/// answers.
#[test]
fn each_loop_stops_on_a_step_budget_and_leaves_nothing() {
    let mut g = graph();
    for src in calls(&mut g) {
        let base = state(&g);
        let mut s = 1u64;
        let mut stops = 0;
        loop {
            match query::execute_capped(&mut g, &src, &[], steps(s)) {
                Err(e) => {
                    assert!(e.to_string().contains("matching steps"), "{src}: {e}");
                    assert!(state(&g) == base, "{src} stopped at {s} left something");
                    stops += 1;
                }
                Ok(r) => {
                    if let Some((_, end)) = glider::ext::slices::split(&r) {
                        assert!(end.answered(), "{src}: an answer, not a refusal");
                    }
                    break;
                }
            }
            s = if s < 64 { s * 2 } else { s + s / 3 + 1 };
        }
        assert!(stops > 4, "{src}: stopped only {stops} times");
        // Put back what the answer wrote, so that the next call starts
        // from the same graph.
        if src.contains("store: 'c'") {
            q(&mut g, "CALL structure.drop(name: 'c')");
        }
        if src.starts_with("MATCH") {
            q(&mut g, "MATCH (p:Part) REMOVE p.t");
        }
    }
    assert!(!glider::meter::stopped());
}

/// A time budget too small for the work stops each call the same way.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn each_loop_stops_on_a_time_budget_and_leaves_nothing() {
    let mut g = graph();
    for src in calls(&mut g) {
        let base = state(&g);
        let e = query::execute_capped(&mut g, &src, &[], millis(0))
            .err()
            .unwrap_or_else(|| panic!("{src} was not stopped"));
        assert!(e.to_string().contains("time budget"), "{src}: {e}");
        assert!(state(&g) == base, "{src} left something");
    }
}

/// Inside a block: a stopped read leaves the block open and as it was; a
/// stopped write spends it (the rule of the budgets slice), and nothing of
/// the block is left.
#[test]
fn a_stop_inside_a_block_follows_the_block_rule() {
    let mut g = graph();
    let list = calls(&mut g);
    // Kept once already, so keeping it again forgets the old colours (a
    // write) before it counts the new ones: a stop can come after writing.
    q(&mut g, "CALL structure.colors(depth: 1, store: 'c')");
    let base = state(&g);
    q(&mut g, "BEGIN");
    q(&mut g, "CREATE (:Mark)");
    for read in [&list[1], &list[2], &list[3]] {
        assert!(query::execute_capped(&mut g, read, &[], steps(5)).is_err());
        assert!(
            g.spent().is_none(),
            "{read}: a stopped read spent the block"
        );
    }
    let r = q(&mut g, "MATCH (m:Mark) RETURN count(m)");
    assert_eq!(r.rows[0][0], Value::Int(1));
    for write in [&list[0], &list[4]] {
        // the least budget that stops it after it has written
        let mut s = 1u64;
        loop {
            let e = query::execute_capped(&mut g, write, &[], steps(s));
            if g.spent().is_some() {
                assert!(e.is_err());
                break;
            }
            assert!(e.is_err(), "{write} finished before spending the block");
            s += s / 4 + 1;
        }
        let c = query::execute(&mut g, "COMMIT").err().expect("spent");
        assert!(c.to_string().contains("nothing was committed"), "{c}");
        assert!(
            state(&g) == base,
            "{write}: something of the block was left"
        );
        q(&mut g, "BEGIN");
        q(&mut g, "CREATE (:Mark)");
    }
    q(&mut g, "ROLLBACK");
    assert!(state(&g) == base);
}
