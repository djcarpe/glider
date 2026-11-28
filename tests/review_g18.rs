//! Review of G18: the reviewer's two tests of cursors, adopted as
//! regression tests (both failed before the fix).

use std::collections::BTreeSet;

use glider::ext::slices::{self, End};
use glider::graph::Graph;
use glider::query::{self, QueryResult};
use glider::store::Sync;
use glider::value::Value;

fn q(g: &mut Graph, src: &str) -> QueryResult {
    query::execute(g, src).unwrap_or_else(|e| panic!("{src}: {e}"))
}

fn split(r: &QueryResult) -> (Vec<Vec<Value>>, End) {
    slices::split(r).unwrap_or_else(|| panic!("no end row: {:?}", r.columns))
}

fn lit(v: &Value) -> String {
    match v {
        Value::Text(s) => format!("'{s}'"),
        other => other.to_string(),
    }
}

fn listed(rows: &[Vec<Value>], kind: &str) -> BTreeSet<u64> {
    rows.iter()
        .filter(|r| r[1] == Value::Text(kind.into()))
        .map(|r| r[2].as_i64().unwrap() as u64)
        .collect()
}

fn ids(g: &mut Graph) -> BTreeSet<u64> {
    q(g, "MATCH (n) RETURN id(n)")
        .rows
        .iter()
        .map(|r| r[0].as_i64().unwrap() as u64)
        .collect()
}

fn dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("glider-review-g18-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A cursor whose first-slice watermark lies past the committed revision
/// of the database it is used on (an earlier copy of the same database: a
/// replica that is behind, a restored image) is accepted, the watermark is
/// silently lowered to that database's revision, and the answer says it is
/// complete. Changes the first slice reported that the copy never had stay
/// in the caller's view, and nothing after says otherwise.
#[test]
fn a_cursor_watermark_past_the_committed_revision_is_answered_as_complete() {
    let d = dir("cursor-ahead");
    let path = d.join("g.db");
    let mut g = Graph::open(&path, Sync::Normal).unwrap();
    q(&mut g, "CREATE EXTENSION changes");
    let s0 = g.revision();
    for i in 0..10 {
        q(&mut g, &format!("CREATE (:N {{i: {i}}})"));
    }
    g.checkpoint().unwrap();
    let r_copy = g.revision();
    let image = std::fs::read(&path).unwrap();
    // The original moves on: the second node is deleted.
    let all: Vec<u64> = ids(&mut g).into_iter().collect();
    let victim = all[1];
    q(
        &mut g,
        &format!("MATCH (n) WHERE id(n) = {victim} DELETE n"),
    );
    let w1 = g.revision();

    // The first slice, on the original: three rows, the drop among them.
    let (rows1, end1) = split(&q(
        &mut g,
        &format!("CALL changes.since(revision: {s0}, kinds: ['node'], limit: 3)"),
    ));
    assert!(listed(&rows1, "node").contains(&victim));
    assert_eq!(end1.watermark, Some(w1));
    let next = end1.next.clone().expect("more follow");
    drop(g);

    // The rest of the answer, on the earlier copy (same lineage).
    let mut c = Graph::from_bytes(&image).unwrap();
    assert_eq!(c.revision(), r_copy, "the copy is at the earlier revision");
    assert!(ids(&mut c).contains(&victim), "the copy still has the node");
    let r2 = q(
        &mut c,
        &format!(
            "CALL changes.since(revision: {s0}, kinds: ['node'], limit: 100, after: {})",
            lit(&next)
        ),
    );
    let (_, end2) = split(&r2);
    println!(
        "cursor {next:?} (watermark {w1}) on a copy at {r_copy}: {}",
        r2.rows.last().unwrap().last().unwrap()
    );
    assert!(
        !end2.answered(),
        "a cursor whose watermark {w1} is past the committed revision {r_copy} must be cannot-answer (ahead/restarting), \
         not {end2:?}: the caller now holds 'node {victim} dropped, complete up to {:?}' on a database where it exists",
        end2.watermark
    );
}

/// The same with two unrelated databases: a cursor from one is accepted
/// by the other, and the other's changes before the cursor are left out
/// of an answer that says it is complete.
#[test]
fn a_cursor_from_another_database_is_answered_as_complete() {
    let mut a = Graph::memory();
    let mut b = Graph::memory();
    for g in [&mut a, &mut b] {
        q(g, "CREATE EXTENSION changes");
    }
    for i in 0..30 {
        q(&mut a, &format!("CREATE (:A {{i: {i}}})"));
    }
    for i in 0..10 {
        q(&mut b, &format!("CREATE (:B {{i: {i}}})"));
    }
    let (_, end_a) = split(&q(
        &mut a,
        "CALL changes.since(revision: 0, limit: 5, kinds: ['node'])",
    ));
    let next = end_a.next.expect("more follow");
    let r = q(
        &mut b,
        &format!(
            "CALL changes.since(revision: 0, kinds: ['node'], after: {})",
            lit(&next)
        ),
    );
    let (rows, end) = split(&r);
    let all_b = ids(&mut b);
    let got = listed(&rows, "node");
    println!(
        "b has {} nodes; the answer lists {} and says {}",
        all_b.len(),
        got.len(),
        r.rows.last().unwrap().last().unwrap()
    );
    assert!(
        !end.answered() || got == all_b,
        "a complete answer from b leaves out {:?}",
        all_b.difference(&got).collect::<Vec<_>>()
    );
}
