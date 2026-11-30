//! Review of G10 (vector), adopted as regression tests: tests that probe what the slice's own tests
//! did not. Each test asserts the property the brief requires; a failing
//! test is a finding.

use glider::ext;
use glider::ext::check::Probe;
use glider::ext::vector;
use glider::graph::Graph;
use glider::query::{self, QueryResult};
use glider::value::Value;

fn q(g: &mut Graph, src: &str) -> QueryResult {
    own(query::execute(g, src).unwrap_or_else(|e| panic!("{src}: {e}")))
}

/// A result without the end row and `slice` column of an answer in slices
/// (docs/EXTENSIONS.md, "Answers in slices"), which says as data what the
/// message says of a next slice.
fn own(mut r: QueryResult) -> QueryResult {
    if let Some((rows, end)) = glider::ext::slices::split(&r) {
        let more = r.message.as_deref().is_some_and(|m| m.contains("; more"));
        assert_eq!(end.next.is_some(), more, "{:?}", r.message);
        assert!(end.answered());
        r.rows = rows;
        r.columns.pop();
    }
    r
}

fn qp(g: &mut Graph, src: &str, params: &[(&str, Value)]) -> QueryResult {
    let p: Vec<(String, Value)> = params
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    own(query::execute_with(g, src, &p).unwrap_or_else(|e| panic!("{src}: {e}")))
}

fn vlist(v: &[f64]) -> Value {
    Value::List(v.iter().map(|x| Value::Float(*x)).collect())
}

fn put_h(g: &mut Graph, space: &str, id: u64, v: &[f64], h: Option<&str>) -> QueryResult {
    let hashes = match h {
        Some(h) => Value::List(vec![Value::from(h)]),
        None => Value::Null,
    };
    qp(
        g,
        &format!("CALL vector.put(space: '{space}', ids: [{id}], vectors: $vs, hashes: $hs)"),
        &[("vs", Value::List(vec![vlist(v)])), ("hs", hashes)],
    )
}

fn node(g: &mut Graph, label: &str) -> u64 {
    g.add_node(&[label.to_string()], vec![]).unwrap()
}

fn ids_of(r: &QueryResult) -> Vec<i64> {
    r.rows.iter().map(|r| r[0].as_i64().unwrap()).collect()
}

fn check_findings(g: &Graph) -> Vec<(String, String, String)> {
    let mut probe = Probe::whole(1 << 20);
    assert!(ext::find("vector").unwrap().check(g, &mut probe).unwrap());
    probe
        .findings()
        .iter()
        .map(|f| (f.kind.to_string(), f.id.clone(), f.detail.clone()))
        .collect()
}

// 1. Comparisons that must be refused.

#[test]
fn similar_refuses_spaces_that_differ_only_in_config() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION vector");
    q(
        &mut g,
        "CALL vector.create(space: 'a', dims: 2, algorithm: 'node2vec', config: 'seed=1')",
    );
    q(
        &mut g,
        "CALL vector.create(space: 'b', dims: 2, algorithm: 'node2vec', config: 'seed=2')",
    );
    let n = node(&mut g, "N");
    let m = node(&mut g, "N");
    put_h(&mut g, "a", n, &[1.0, 0.0], None);
    put_h(&mut g, "b", m, &[0.0, 1.0], None);
    let r = query::execute(
        &mut g,
        &format!("CALL vector.similar(space: 'a', id: {n}, in: 'b')"),
    );
    assert!(
        r.is_err(),
        "vectors made with different configurations were compared: {:?}",
        r.map(|r| (r.rows, r.message))
    );
}

#[test]
fn similar_refuses_spaces_that_differ_only_in_normalisation() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION vector");
    q(
        &mut g,
        "CALL vector.create(space: 'a', dims: 2, metric: 'dot', normalized: true, model: 'm')",
    );
    q(
        &mut g,
        "CALL vector.create(space: 'b', dims: 2, metric: 'dot', normalized: false, model: 'm')",
    );
    let n = node(&mut g, "N");
    let m = node(&mut g, "N");
    put_h(&mut g, "a", n, &[3.0, 4.0], None);
    put_h(&mut g, "b", m, &[30.0, 40.0], None);
    let r = query::execute(
        &mut g,
        &format!("CALL vector.similar(space: 'a', id: {n}, in: 'b')"),
    );
    assert!(
        r.is_err(),
        "a normalised and an unnormalised dot space were compared: {:?}",
        r.map(|r| (r.rows, r.message))
    );
}

// 2. Exactness.

#[test]
fn equal_scores_of_opposite_signed_zero_still_tie_to_the_lower_id() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION vector");
    q(
        &mut g,
        "CALL vector.create(space: 'd', dims: 2, metric: 'dot')",
    );
    let a = node(&mut g, "N");
    let b = node(&mut g, "N");
    // q.a = (-1)(0) + (-1)(0) = 0 and q.b = (-1)(1) + (-1)(-1) = 0: a tie.
    put_h(&mut g, "d", a, &[0.0, 0.0], None);
    put_h(&mut g, "d", b, &[1.0, -1.0], None);
    let r = q(
        &mut g,
        "CALL vector.search(space: 'd', vector: [-1, -1], top: 2)",
    );
    eprintln!("rows: {:?}", r.rows);
    assert_eq!(
        ids_of(&r),
        vec![a as i64, b as i64],
        "a tie must go to the lower id"
    );
    // And top: 1 must keep the lower id.
    let r = q(
        &mut g,
        "CALL vector.search(space: 'd', vector: [-1, -1], top: 1)",
    );
    assert_eq!(ids_of(&r), vec![a as i64]);
}

#[test]
fn a_finite_query_never_gives_a_score_that_is_not_a_number() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION vector");
    q(
        &mut g,
        "CALL vector.create(space: 'd', dims: 2, metric: 'dot')",
    );
    let a = node(&mut g, "N");
    let b = node(&mut g, "N");
    put_h(&mut g, "d", a, &[1.0, 1.0], None);
    put_h(&mut g, "d", b, &[10.0, -10.0], None);
    let r = query::execute(
        &mut g,
        "CALL vector.search(space: 'd', vector: [1e308, 1e308], top: 2)",
    );
    match r {
        Err(e) => eprintln!("refused: {e}"),
        Ok(r) => {
            eprintln!("rows: {:?}", r.rows);
            for row in &r.rows {
                let Value::Float(s) = row[1] else { panic!() };
                assert!(
                    !s.is_nan(),
                    "score NaN returned (row {:?}), ranked at {:?}",
                    row,
                    ids_of(&r)
                );
            }
        }
    }
}

// 3. What a put can leave behind.

#[test]
fn a_put_with_an_unchanged_hash_does_not_silently_keep_another_vector() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION changes");
    q(&mut g, "CREATE EXTENSION vector");
    q(&mut g, "CALL vector.create(space: 's', dims: 2)");
    let a = node(&mut g, "N");
    put_h(&mut g, "s", a, &[1.0, 0.0], Some("h"));
    // The caller gives a different vector with the same hash.
    let r = query::execute(
        &mut g,
        &format!("CALL vector.put(space: 's', ids: [{a}], vectors: [[0, 1]], hashes: ['h'])"),
    );
    let stored = q(&mut g, &format!("CALL vector.get(space: 's', ids: [{a}])"));
    eprintln!(
        "put: {:?}\nstored: {:?}",
        r.as_ref().map(|r| r.message.clone()),
        stored.rows
    );
    if r.is_ok() {
        assert_eq!(
            stored.rows[0][4],
            vlist(&[0.0, 1.0]),
            "the put succeeded, yet the vector given was dropped and the old one is served as fresh"
        );
    }
}

// 4. Its own check stays silent on a sound state.

#[test]
fn check_is_silent_after_a_completed_space_is_dropped() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION changes");
    q(&mut g, "CREATE EXTENSION vector");
    q(&mut g, "CALL vector.create(space: 's', dims: 2)");
    let a = node(&mut g, "N");
    put_h(&mut g, "s", a, &[1.0, 0.0], None);
    q(&mut g, "CALL vector.complete(space: 's')");
    q(&mut g, "CALL vector.drop(space: 's')");
    let left: Vec<_> = {
        let mut out = Vec::new();
        g.ext_scan(vector::NS, b"", &mut |k, _| {
            out.push(k.to_vec());
            true
        });
        out
    };
    eprintln!("keys left after drop: {left:?}");
    let f = check_findings(&g);
    assert!(f.is_empty(), "check reports faults on a sound state: {f:?}");
}

// 5. Life cycle: edge vectors under DETACH DELETE.

#[test]
fn detach_delete_takes_edge_vectors_and_leaves_check_silent() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION changes");
    q(&mut g, "CREATE EXTENSION vector");
    q(
        &mut g,
        "CALL vector.create(space: 'e', dims: 2, of: 'edge')",
    );
    q(&mut g, "CALL vector.create(space: 'n', dims: 2)");
    q(
        &mut g,
        "CREATE (:A {i: 1})-[:R]->(:B), (:A {i: 2})-[:R]->(:B)",
    );
    let edges = g.edge_ids();
    let nodes = g.node_ids();
    for (i, e) in edges.iter().enumerate() {
        put_h(&mut g, "e", *e, &[1.0, i as f64], None);
    }
    for n in &nodes {
        put_h(&mut g, "n", *n, &[1.0, 1.0], None);
    }
    q(&mut g, "MATCH (a:A {i: 1}) DETACH DELETE a");
    q(&mut g, "MATCH (a:A {i: 2})-[r]->() DELETE r");
    let r = q(
        &mut g,
        "CALL vector.search(space: 'e', vector: [1, 0], top: 10)",
    );
    assert!(r.rows.is_empty(), "{:?}", r.rows);
    let f = check_findings(&g);
    assert!(f.is_empty(), "{f:?}");
}

// 6. No question writes, inside a block too.

#[test]
fn no_question_writes_inside_a_block() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION changes");
    q(&mut g, "CREATE EXTENSION vector");
    q(
        &mut g,
        "CALL vector.create(space: 's', dims: 2, labels: ['Doc'])",
    );
    let a = node(&mut g, "Doc");
    put_h(&mut g, "s", a, &[1.0, 0.0], Some("h"));
    q(&mut g, "CALL vector.complete(space: 's')");
    q(&mut g, "BEGIN");
    g.set_node_prop(a, "t", Value::from("x")).unwrap();
    let qs = [
        "CALL vector.search(space: 's', vector: [1, 0])".to_string(),
        "CALL vector.search(space: 's', vector: [1, 0], counts: true)".to_string(),
        "CALL vector.search(space: 's', vector: [1, 0], fresh: 'require')".to_string(),
        format!("CALL vector.similar(space: 's', id: {a})"),
        "CALL vector.spaces(counts: true)".to_string(),
        "CALL vector.stale(space: 's')".to_string(),
        format!("CALL vector.get(space: 's', ids: [{a}])"),
        format!("CALL vector.hashes(space: 's', ids: [{a}])"),
    ];
    for src in &qs {
        let mut ks = Vec::new();
        g.ext_scan(vector::NS, b"", &mut |k, v| {
            ks.push((k.to_vec(), v.to_vec()));
            true
        });
        let (rev, end) = (g.revision(), g.log_end());
        let _ = query::execute(&mut g, src);
        let mut ks2 = Vec::new();
        g.ext_scan(vector::NS, b"", &mut |k, v| {
            ks2.push((k.to_vec(), v.to_vec()));
            true
        });
        assert_eq!(ks, ks2, "{src} wrote");
        assert_eq!(
            (g.revision(), g.log_end()),
            (rev, end),
            "{src} moved the log"
        );
    }
    q(&mut g, "ROLLBACK");
}

// 7. Said to be current when it is not: every mutation, then the invariant
// `current = yes` implies a clean count, and `require` errors otherwise.

fn setup() -> (Graph, Vec<u64>) {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION changes");
    q(&mut g, "CREATE EXTENSION vector");
    q(
        &mut g,
        "CALL vector.create(space: 'self', dims: 2, labels: ['Doc'])",
    );
    q(
        &mut g,
        "CALL vector.create(space: 'near', dims: 2, follows: 'edges', labels: ['Doc'])",
    );
    q(
        &mut g,
        "CALL vector.create(space: 'ed', dims: 2, of: 'edge')",
    );
    q(&mut g, "CALL vector.create(space: 'k', dims: 2, of: 'key')");
    q(
        &mut g,
        "CREATE (:Doc {i: 0})-[:R {w: 1}]->(:Doc {i: 1}), (:Doc {i: 2}), (:Other {i: 3})",
    );
    let ids = g.node_ids();
    for (j, id) in ids.iter().enumerate() {
        if g.has_label(*id, g.strings.lookup("Doc").unwrap()) {
            put_h(
                &mut g,
                "self",
                *id,
                &[1.0, j as f64],
                Some(&format!("h{j}")),
            );
            put_h(
                &mut g,
                "near",
                *id,
                &[1.0, j as f64],
                Some(&format!("h{j}")),
            );
        }
    }
    for e in g.edge_ids() {
        put_h(&mut g, "ed", e, &[1.0, 1.0], None);
    }
    q(
        &mut g,
        "CALL vector.put(space: 'k', keys: ['all'], vectors: [[1, 1]])",
    );
    for s in ["self", "near", "ed", "k"] {
        let r = q(&mut g, &format!("CALL vector.complete(space: '{s}')"));
        assert_eq!(r.rows[0][1], Value::Bool(true), "{s}: {:?}", r.rows);
    }
    (g, ids)
}

/// Every space: (name, current, stale, missing, unknown).
fn standing(g: &mut Graph) -> Vec<(String, String, i64, i64, i64)> {
    let r = q(g, "CALL vector.spaces(counts: true)");
    let col = |n: &str| r.columns.iter().position(|c| c == n).unwrap();
    r.rows
        .iter()
        .map(|row| {
            (
                row[col("space")].to_string(),
                row[col("current")].to_string(),
                row[col("stale")].as_i64().unwrap(),
                row[col("missing")].as_i64().unwrap(),
                row[col("unknown")].as_i64().unwrap(),
            )
        })
        .collect()
}

fn assert_honest(g: &mut Graph, what: &str) {
    for (s, cur, st, mi, un) in standing(g) {
        let clean = st == 0 && mi == 0 && un == 0;
        assert!(
            cur != "yes" || clean,
            "{what}: space {s} says current: yes with stale {st}, missing {mi}, unknown {un}"
        );
        let r = query::execute(
            g,
            &format!("CALL vector.search(space: '{s}', vector: [1, 0], fresh: 'require')"),
        );
        let refused = r.as_ref().is_ok_and(|r| {
            glider::ext::slices::split(r)
                .is_some_and(|(_, e)| e.reason == Some(glider::ext::slices::Reason::Stale))
        });
        assert!(
            refused || clean,
            "{what}: space {s} passed fresh: require with stale {st}, missing {mi}, unknown {un}"
        );
    }
}

#[test]
fn no_mutation_leaves_a_space_said_current_when_a_count_says_otherwise() {
    type M = fn(&mut Graph, &[u64]);
    let cases: Vec<(&str, M)> = vec![
        ("cypher set", |g, _| {
            q(g, "MATCH (n:Doc {i: 0}) SET n.t = 'x'");
        }),
        ("cypher set label on other", |g, _| {
            q(g, "MATCH (n:Other) SET n:Doc");
        }),
        ("remove label", |g, _| {
            q(g, "MATCH (n:Doc {i: 1}) REMOVE n:Doc");
        }),
        ("create doc", |g, _| {
            q(g, "CREATE (:Doc {i: 9})");
        }),
        ("edge prop", |g, _| {
            q(g, "MATCH ()-[r:R]->() SET r.w = 2");
        }),
        ("edge create", |g, _| {
            q(g, "MATCH (a:Doc {i: 2}), (b:Other) CREATE (a)-[:R]->(b)");
        }),
        ("edge delete", |g, _| {
            q(g, "MATCH ()-[r:R]->() DELETE r");
        }),
        ("detach delete", |g, _| {
            q(g, "MATCH (n:Doc {i: 1}) DETACH DELETE n");
        }),
        ("clear and recreate", |g, _| {
            q(g, "CLEAR");
            q(
                g,
                "CREATE (:Doc {i: 0})-[:R {w: 1}]->(:Doc {i: 1}), (:Doc {i: 2}), (:Other {i: 3})",
            );
        }),
        ("api set", |g, ids| {
            g.set_node_prop(ids[0], "t", Value::from("y")).unwrap();
        }),
        ("api add label", |g, ids| {
            g.add_label(ids[3], "Doc").unwrap();
        }),
        ("rolled back block", |g, ids| {
            q(g, "BEGIN");
            g.set_node_prop(ids[0], "t", Value::from("z")).unwrap();
            q(g, "ROLLBACK");
        }),
        ("committed block", |g, ids| {
            q(g, "BEGIN");
            g.set_node_prop(ids[2], "t", Value::from("z")).unwrap();
            q(g, "COMMIT");
        }),
        ("release past record", |g, ids| {
            g.set_node_prop(ids[3], "t", Value::from("z")).unwrap();
            let now = g.revision();
            q(g, &format!("CALL changes.release(below: {now})"));
        }),
        ("cap forces floor up", |g, ids| {
            q(g, "CALL changes.cap(entries: 64)");
            for i in 0..200 {
                g.set_node_prop(ids[3], "t", Value::Int(i)).unwrap();
                q(g, &format!("CREATE (:Other {{i: {}}})", 100 + i));
            }
            g.set_node_prop(ids[0], "t", Value::from("w")).unwrap();
        }),
        ("journal dropped and reinstalled", |g, ids| {
            q(g, "DROP EXTENSION changes");
            g.set_node_prop(ids[0], "t", Value::from("w")).unwrap();
            q(g, "CREATE EXTENSION changes");
        }),
        ("journal dropped", |g, ids| {
            q(g, "DROP EXTENSION changes");
            g.set_node_prop(ids[0], "t", Value::from("w")).unwrap();
        }),
        ("vector dropped and reinstalled", |g, _| {
            q(g, "DROP EXTENSION vector");
            q(g, "CREATE EXTENSION vector");
            q(
                g,
                "CALL vector.create(space: 'self', dims: 2, labels: ['Doc'])",
            );
        }),
    ];
    let mut failures = Vec::new();
    for (name, m) in cases {
        let (mut g, ids) = setup();
        m(&mut g, &ids);
        let r =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| assert_honest(&mut g, name)));
        if let Err(e) = r {
            let msg = e
                .downcast_ref::<String>()
                .cloned()
                .unwrap_or_else(|| "panic".into());
            failures.push(msg);
        }
        let f = check_findings(&g);
        if !f.is_empty() {
            failures.push(format!("{name}: check reports {f:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn brought_up_to_date_and_completed_again_it_says_yes() {
    let (mut g, ids) = setup();
    g.set_node_prop(ids[0], "t", Value::from("x")).unwrap();
    put_h(&mut g, "self", ids[0], &[2.0, 0.0], Some("new"));
    let r = q(&mut g, "CALL vector.complete(space: 'self')");
    assert_eq!(r.rows[0][1], Value::Bool(true));
    let st = standing(&mut g);
    let me = st.iter().find(|s| s.0 == "self").unwrap();
    assert_eq!(me.1, "yes", "{st:?}");
}

#[test]
fn a_search_scored_count_matches_with_labels_and_min_score_ties() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION vector");
    q(
        &mut g,
        "CALL vector.create(space: 'c', dims: 2, metric: 'l2')",
    );
    let mut ids = Vec::new();
    for i in 0..6 {
        let l = if i % 2 == 0 { "A" } else { "B" };
        let id = node(&mut g, l);
        ids.push(id);
        put_h(&mut g, "c", id, &[1.0, 0.0], None);
    }
    // All exact matches: every score is the same; min_score at that score.
    let r = q(
        &mut g,
        "CALL vector.search(space: 'c', vector: [1, 0], top: 3, min_score: 0, labels: ['B'])",
    );
    eprintln!("{:?}", r.rows);
    assert_eq!(
        ids_of(&r),
        vec![ids[1] as i64, ids[3] as i64, ids[5] as i64]
    );
}

// 8. Bounds: what a default search costs once anything was written after
// the completeness record, on a small space beside a large journal.

#[test]
fn a_default_search_on_a_small_space_does_not_walk_the_whole_journal() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION changes");
    q(&mut g, "CREATE EXTENSION vector");
    q(&mut g, "CALL vector.create(space: 's', dims: 2)");
    // A large graph whose every node changed once: a journal of 200k entries.
    let bulk: Vec<u64> = (0..200_000).map(|_| node(&mut g, "Bulk")).collect();
    let few: Vec<u64> = (0..10).map(|_| node(&mut g, "Doc")).collect();
    for (j, id) in few.iter().enumerate() {
        put_h(&mut g, "s", *id, &[1.0, j as f64], None);
    }
    q(&mut g, "CALL vector.complete(space: 's')");
    let t = std::time::Instant::now();
    for _ in 0..20 {
        q(
            &mut g,
            "CALL vector.search(space: 's', vector: [1, 0], top: 3)",
        );
    }
    let at_mark = t.elapsed() / 20;
    // One unrelated write: the record no longer ends the log.
    q(&mut g, "CREATE (:Unrelated)");
    // Everything written after the record: the 200k entries now all lie
    // after it.
    for id in &bulk {
        g.set_node_prop(*id, "j", Value::Int(1)).unwrap();
    }
    let t = std::time::Instant::now();
    for _ in 0..20 {
        q(
            &mut g,
            "CALL vector.search(space: 's', vector: [1, 0], top: 3)",
        );
    }
    let after = t.elapsed() / 20;
    let m = q(
        &mut g,
        "CALL vector.search(space: 's', vector: [1, 0], top: 3)",
    )
    .message
    .unwrap();
    eprintln!(
        "10-vector search: {at_mark:?} at the record, {after:?} after 200k unrelated changes\n{m}"
    );
    assert!(
        after < at_mark * 50 + std::time::Duration::from_millis(1),
        "a 10-vector search costs {after:?} after unrelated writes, against {at_mark:?}"
    );
}
