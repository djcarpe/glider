//! Procedures that answer in slices (and end with the end row) under the
//! statement budget: a budget stop is an error, never an answer, and so is
//! never confusable with "cannot answer", which is data in the end row; a
//! stopped write in `vector` or `structure` leaves nothing; and the
//! journal's committed-view reads count and stop like any other read.
use glider::query::{self, QueryLimits, QueryResult};
use glider::{Graph, Value};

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

/// The end row's `slice`, as text.
fn end(r: &QueryResult) -> String {
    let last = r.rows.last().expect("an end row");
    match last.last() {
        Some(Value::Text(s)) => s.clone(),
        v => panic!("not an end row: {v:?}"),
    }
}

/// A tree of `n` nodes (each a child of node i/2 by HAS), with names, the
/// change journal (installed before the tree, so it holds every node), the
/// check, structure and vector extensions, and a 2-d vector per node.
fn graph(n: usize) -> (Graph, Vec<u64>, u64) {
    let mut g = Graph::memory();
    // a write before the journal is installed: a revision it cannot answer for
    q(&mut g, "CREATE (:Before)");
    for e in ["changes", "check", "structure", "vector"] {
        q(&mut g, &format!("CREATE EXTENSION {e}"));
    }
    let installed = g.revision();
    g.autocommit = false;
    let ids: Vec<u64> = (0..n)
        .map(|i| {
            g.add_node(
                &["N".into()],
                vec![
                    ("i".into(), Value::Int(i as i64)),
                    ("kind".into(), Value::from(format!("k{}", i % 5))),
                ],
            )
            .unwrap()
        })
        .collect();
    for i in 1..n {
        g.add_edge(ids[i / 2], ids[i], "HAS", vec![]).unwrap();
    }
    g.commit().unwrap();
    g.autocommit = true;
    q(&mut g, "CALL vector.create(space: 's', dims: 2)");
    for chunk in ids.chunks(500) {
        let vs: Vec<Value> = chunk
            .iter()
            .map(|&id| {
                Value::List(vec![
                    Value::Float((id % 7) as f64 + 1.0),
                    Value::Float((id % 3) as f64),
                ])
            })
            .collect();
        let hs: Vec<Value> = chunk
            .iter()
            .map(|id| Value::from(format!("h{id}")))
            .collect();
        let p = [
            (
                "ids".to_string(),
                Value::List(chunk.iter().map(|&i| Value::Int(i as i64)).collect()),
            ),
            ("vs".to_string(), Value::List(vs)),
            ("hs".to_string(), Value::List(hs)),
        ];
        query::execute_with(
            &mut g,
            "CALL vector.put(space: 's', ids: $ids, vectors: $vs, hashes: $hs)",
            &p,
        )
        .unwrap();
    }
    q(&mut g, "CALL structure.colors(depth: 2, store: 'kept')");
    (g, ids, installed)
}

fn sliced(ids: &[u64], installed: u64) -> Vec<String> {
    vec![
        format!("CALL changes.since(revision: {installed})"),
        "CALL check.run()".into(),
        "CALL structure.colors(depth: 3)".into(),
        "CALL structure.classes(by: 'neighbours')".into(),
        "CALL structure.read(name: 'kept')".into(),
        "CALL structure.templates(types: ['HAS'])".into(),
        "CALL structure.paths(types: ['HAS'])".into(),
        "CALL structure.plan(types: ['HAS'])".into(),
        "CALL vector.stale(space: 's')".into(),
        "CALL vector.spaces(counts: true)".into(),
        "CALL vector.search(space: 's', vector: [1, 0], top: 5)".into(),
        format!("CALL vector.similar(space: 's', id: {}, top: 5)", ids[3]),
    ]
}

// Every sliced procedure, and the bounded ones of `vector`, answer with an
// end row without a budget, and fail with the budget's error (not an
// answer, not "cannot answer") on a budget too small for their work.
#[test]
fn every_sliced_procedure_stops_on_a_step_budget_with_an_error_not_an_answer() {
    let (mut g, ids, installed) = graph(3_000);
    for src in sliced(&ids, installed) {
        let r = q(&mut g, &src);
        assert!(
            end(&r).starts_with("{\"answered\":true"),
            "{src}: {}",
            end(&r)
        );
        let e = query::execute_capped(&mut g, &src, &[], steps(300))
            .err()
            .unwrap_or_else(|| panic!("{src} was not stopped"));
        assert!(
            e.to_string().contains("budget of 300 matching steps"),
            "{src}: {e}"
        );
    }
}

// "Cannot answer" is data: a question the journal cannot answer succeeds
// with `answered: false` in its end row, under a budget too, and costs an
// open block nothing; a real answer stopped by the budget is an error, and
// a read stopped inside a block leaves the block, its pending writes and
// the journal as they were.
#[test]
fn cannot_answer_is_data_and_a_stop_is_an_error() {
    let (mut g, _, installed) = graph(2_000);
    let before = 0;
    for limits in [QueryLimits::default(), steps(1_000_000)] {
        let r = query::execute_capped(
            &mut g,
            &format!("CALL changes.since(revision: {before})"),
            &[],
            limits,
        )
        .unwrap();
        assert_eq!(r.columns, vec!["slice".to_string()]);
        assert!(end(&r).contains("\"answered\":false"), "{}", end(&r));
    }
    let real = format!("CALL changes.since(revision: {installed})");
    q(&mut g, "BEGIN");
    q(&mut g, "CREATE (:Pending)");
    let journal = |g: &Graph| {
        let mut out = Vec::new();
        g.ext_scan("changes", b"", &mut |k, v| {
            out.push((k.to_vec(), v.to_vec()));
            true
        });
        out
    };
    let held = journal(&g);
    let e = query::execute_capped(&mut g, &real, &[], steps(50))
        .err()
        .expect("stopped");
    assert!(e.to_string().contains("matching steps"), "{e}");
    assert!(!e.to_string().contains("rolled back"), "{e}");
    assert!(g.spent().is_none(), "a stopped read spent the block");
    assert!(journal(&g) == held, "the stopped read changed the journal");
    let r = query::execute_capped(
        &mut g,
        &format!("CALL changes.since(revision: {before})"),
        &[],
        steps(1_000_000),
    )
    .unwrap();
    assert!(end(&r).contains("\"answered\":false"));
    assert!(g.spent().is_none(), "cannot answer spent the block");
    q(&mut g, "COMMIT");
    let r = q(&mut g, "MATCH (p:Pending) RETURN count(p)");
    assert_eq!(r.rows[0][0], Value::Int(1));
    assert!(!glider::meter::stopped());
}

fn kept(g: &Graph) -> (String, Vec<(Vec<u8>, Vec<u8>)>) {
    let mut out = Vec::new();
    for ns in ["vector", "structure", "changes"] {
        g.ext_scan(ns, b"", &mut |k, v| {
            out.push((k.to_vec(), v.to_vec()));
            true
        });
    }
    (query::export_jsonl(g), out)
}

// The writing procedures of `vector` and `structure`, stopped at every
// budget below what they need, leave the graph and every keyspace as they
// were.
#[test]
fn stopped_vector_and_template_writes_leave_nothing() {
    let (mut g, ids, _) = graph(1_000);
    let list: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
    let calls = [
        "CALL vector.complete(space: 's')".to_string(),
        format!("CALL vector.delete(space: 's', ids: [{}])", list.join(", ")),
        "CALL structure.plan(types: ['HAS'], store: 'p')".to_string(),
        "CALL structure.colors(depth: 3, store: 'c', write: 'color')".to_string(),
    ];
    for src in calls {
        let base = kept(&g);
        let mut s = 1u64;
        let mut stops = 0;
        while let Err(e) = query::execute_capped(&mut g, &src, &[], steps(s)) {
            assert!(e.to_string().contains("matching steps"), "{src}: {e}");
            assert!(kept(&g) == base, "{src} stopped at {s} left something");
            stops += 1;
            s = if s < 64 { s * 2 } else { s + s / 4 + 1 };
        }
        assert!(stops > 5, "{src}: {stops}");
    }
}
