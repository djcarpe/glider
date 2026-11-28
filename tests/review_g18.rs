//! Review of G18: the reviewer's two tests of cursors, adopted as
//! regression tests (both failed before the fix).

use std::collections::BTreeSet;

use glider::ext::changes::{self, After, Answer, Kind};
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

// Second pass: the reviewer's tests of findings A, C and E, adopted.

/// The message's cursor, the form the binding in use today reads: slice by
/// slice with `after: 'kind:id'` taken from the message, a commit between
/// slices changing an id before the cursor, and the last slice's message
/// says "complete up to revision W2" (the revision of the last slice). A
/// caller that takes W2 as its watermark never hears of the change.
#[test]
fn the_message_cursor_ends_with_a_complete_up_to_that_omits_a_committed_change() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION changes");
    let s0 = g.revision();
    for i in 0..10 {
        q(&mut g, &format!("CREATE (:N {{i: {i}}})"));
    }
    let all: Vec<u64> = ids(&mut g).into_iter().collect();
    let r1 = q(
        &mut g,
        &format!("CALL changes.since(revision: {s0}, kinds: ['node'], limit: 3)"),
    );
    let msg1 = r1.message.clone().unwrap();
    let cursor = msg1
        .split("after: '")
        .nth(1)
        .unwrap()
        .split('\'')
        .next()
        .unwrap()
        .to_string();
    println!("slice 1 message: {msg1}");
    // A commit changes the first node, which slice 1 already passed.
    let first = all[0];
    q(
        &mut g,
        &format!("MATCH (n) WHERE id(n) = {first} SET n.changed = true"),
    );
    let changed_at = g.revision();
    let r2 = q(
        &mut g,
        &format!("CALL changes.since(revision: {s0}, kinds: ['node'], after: '{cursor}')"),
    );
    let msg2 = r2.message.clone().unwrap();
    println!("slice 2 message: {msg2}");
    let w: u64 = msg2
        .split("complete up to revision ")
        .nth(1)
        .unwrap()
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .unwrap()
        .parse()
        .unwrap();
    // The caller carries on from the watermark the message gave.
    let (rows3, _) = split(&q(
        &mut g,
        &format!("CALL changes.since(revision: {w}, kinds: ['node'])"),
    ));
    println!(
        "change at {changed_at}; message watermark {w}; since({w}) lists {:?}",
        listed(&rows3, "node")
    );
    let (_, end2) = split(&r2);
    println!("the end row of slice 2 says {end2:?}");
    assert!(
        w < changed_at || listed(&rows3, "node").contains(&first),
        "node {first} changed at {changed_at}; the message said complete up to {w}, and since({w}) does not list it"
    );
}

/// One database with a lineage and one without: a cursor stamped by the
/// file database, continued on a memory graph without a log.
#[test]
fn a_cursor_with_a_lineage_on_a_database_without_one_is_answered_as_complete() {
    let d = dir("mixed");
    let mut a = Graph::open(&d.join("a.db"), Sync::Normal).unwrap();
    let mut b = Graph::memory();
    for g in [&mut a, &mut b] {
        q(g, "CREATE EXTENSION changes");
    }
    for i in 0..10 {
        q(&mut a, &format!("CREATE (:A {{i: {i}}})"));
    }
    // b well ahead of a's revision.
    for i in 0..200 {
        q(
            &mut b,
            &format!("CREATE (:B {{i: {i}, pad: 'xxxxxxxxxxxxxxxxxxxx'}})"),
        );
    }
    let (_, end_a) = split(&q(
        &mut a,
        "CALL changes.since(revision: 0, limit: 5, kinds: ['node'])",
    ));
    let next = end_a.next.expect("more follow");
    let r = query::execute(
        &mut b,
        &format!(
            "CALL changes.since(revision: 0, kinds: ['node'], after: {})",
            lit(&next)
        ),
    );
    match r {
        Err(e) => println!("cursor {next:?} on a database without lineage: error {e}"),
        Ok(r) => {
            let (rows, end) = split(&r);
            let all_b = ids(&mut b);
            let got = listed(&rows, "node");
            println!(
                "cursor {next:?}: b lists {} of {} nodes; end row {}",
                got.len(),
                all_b.len(),
                r.rows.last().unwrap().last().unwrap()
            );
            assert!(
                !end.answered() || got == all_b,
                "a complete answer from b leaves out {} nodes",
                all_b.difference(&got).count()
            );
        }
    }
}

/// `release(below:)` inside an open transaction with pending writes says
/// the journal answers for "revision P and later", P a position of the
/// open transaction; after a rollback that is untrue, and P is not a
/// revision of the database.
#[test]
fn release_inside_an_open_transaction_names_a_position_that_is_no_revision() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION changes");
    for i in 0..5 {
        q(&mut g, &format!("CREATE (:N {{i: {i}}})"));
    }
    let r0 = g.revision();
    g.begin().unwrap();
    q(&mut g, "CREATE (:P)");
    let r = q(&mut g, "CALL changes.release(below: 1000000000)");
    let msg = r.message.unwrap();
    let p: u64 = msg
        .split("answers for revision ")
        .nth(1)
        .unwrap()
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .unwrap()
        .parse()
        .unwrap();
    g.rollback().unwrap();
    let st = q(&mut g, "CALL changes.status()");
    println!(
        "committed {r0}; release said: {msg}; after rollback status: {:?}",
        st.rows
    );
    assert!(
        p <= r0,
        "release handed out {p}, past the committed revision {r0}"
    );
}

// Third pass: the reviewer's tests of M1 (adapted: a bare cursor is now
// unrepresentable, which the test checks before continuing), L1 and L2.

fn ids_vec(g: &mut Graph) -> Vec<u64> {
    ids(g).into_iter().collect()
}

/// The Rust API: `answer` with an `After` without a watermark (as
/// `After::parse("node:3")` gives) hands back the slice's revision as the
/// watermark of a complete answer, the shape of finding A.
#[test]
fn the_rust_answer_with_a_cursor_without_watermark_claims_the_slices_revision() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION changes");
    for i in 0..10 {
        q(&mut g, &format!("CREATE (:N {{i: {i}}})"));
    }
    let s0 = changes::oldest(&g).unwrap().0;
    let all = ids_vec(&mut g);
    let a1 = changes::answer(&g, s0, &[Kind::Node], None, 3).unwrap();
    let Answer::Changes {
        next: Some(n),
        watermark: w1,
        ..
    } = a1
    else {
        panic!()
    };
    q(
        &mut g,
        &format!("MATCH (n) WHERE id(n) = {} SET n.c = 1", all[0]),
    );
    // Adapted: a cursor without its first slice's watermark cannot be
    // made (the fields are private and parse refuses a bare kind:id), so
    // the only continuation is from the cursor answer gave.
    assert!(After::parse(&format!("{}:{}", n.kind().name(), n.id())).is_none());
    assert!(After::parse(&format!("{}:{}:{}", n.kind().name(), n.id(), w1)).is_none());
    let bare = n;
    let a2 = changes::answer(&g, s0, &[Kind::Node], Some(bare), 100).unwrap();
    let Answer::Changes {
        next,
        watermark: w2,
        ..
    } = a2
    else {
        panic!()
    };
    println!(
        "first slice watermark {w1}; continued from a bare cursor: watermark {w2}, next {next:?}"
    );
    assert_eq!(
        w2, w1,
        "a continuation claims completeness up to {w2}, past the first slice's {w1}"
    );
}

/// The cursor carries neither `revision:` nor `kinds:`. Continued with a
/// lower `revision:` than its answer began with, it is answered complete;
/// the slices before it listed nothing between the two revisions for ids
/// already passed.
#[test]
fn a_cursor_continued_with_a_lower_revision_is_answered_as_complete() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION changes");
    let s0 = g.revision();
    for i in 0..10 {
        q(&mut g, &format!("CREATE (:N {{i: {i}}})"));
    }
    let s1 = g.revision();
    let all = ids_vec(&mut g);
    for &id in &all[5..] {
        q(&mut g, &format!("MATCH (n) WHERE id(n) = {id} SET n.x = 1"));
    }
    let (rows1, end1) = split(&q(
        &mut g,
        &format!("CALL changes.since(revision: {s1}, kinds: ['node'], limit: 2)"),
    ));
    let next = match end1.next.unwrap() {
        Value::Text(s) => s,
        o => panic!("{o:?}"),
    };
    let r2 = query::execute(
        &mut g,
        &format!("CALL changes.since(revision: {s0}, kinds: ['node'], after: '{next}')"),
    );
    match r2 {
        Err(e) => println!("refused: {e}"),
        Ok(r2) => {
            let (rows2, end2) = split(&r2);
            let got: BTreeSet<u64> = listed(&rows1, "node")
                .union(&listed(&rows2, "node"))
                .copied()
                .collect();
            let want: BTreeSet<u64> = all.iter().copied().collect();
            println!("since({s0}) continued from a since({s1}) cursor: lists {} of {} changed nodes, end {end2:?}", got.len(), want.len());
            assert!(
                !end2.answered() || got == want,
                "missing {:?}",
                want.difference(&got).collect::<Vec<_>>()
            );
        }
    }
}

/// The release clamp leaves the floor at the open view's, which a cap in
/// the same transaction may have put at one of its positions: the release
/// message then names that position as a revision.
#[test]
fn release_after_a_cap_in_the_same_transaction_names_a_position_of_it() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION changes");
    for i in 0..10 {
        q(&mut g, &format!("CREATE (:N {{i: {i}}})"));
    }
    let r0 = g.revision();
    g.begin().unwrap();
    for i in 0..200 {
        q(&mut g, &format!("CREATE (:P {{i: {i}}})"));
    }
    let cap = q(&mut g, "CALL changes.cap(entries: 64)");
    let rel = q(&mut g, "CALL changes.release(below: 1000000000)");
    let m = rel.message.clone().unwrap();
    // Adapted: a floor of the open transaction is said in words, so the
    // number, when there is one, is at most the committed revision.
    let p: u64 = m
        .split("answers for revision ")
        .nth(1)
        .and_then(|t| t.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|t| t.parse().ok())
        .unwrap_or(0);
    println!(
        "committed {r0}, log end {}; cap: {:?}; release: {m}",
        g.log_end(),
        cap.message
    );
    g.rollback().unwrap();
    let st = q(&mut g, "CALL changes.status()");
    println!("after rollback status {:?}", st.rows);
    assert!(
        p <= r0,
        "release named {p}, past the committed revision {r0}"
    );
}

// Fourth pass: the reviewer's test of the partial summary row's cursor
// (it now carries the sealed cursor, so continuing it with other checks
// is refused).

fn checks_db() -> Graph {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION check");
    q(&mut g, "CREATE EXTENSION structure");
    for i in 0..30 {
        q(
            &mut g,
            &format!("CREATE (:N {{i: {i}}})-[:R]->(:M {{i: {i}}})"),
        );
    }
    g
}

/// `check.run`'s partial summary row hands out its cursor bare (the id of
/// the `partial` row). A caller who takes it from there, the place the
/// module's documentation names, and continues with other `checks:`, gets
/// no refusal and an end row that says complete.
#[test]
fn the_partial_summary_row_hands_out_a_cursor_that_bypasses_the_digest() {
    let mut g = checks_db();
    let r1 = q(
        &mut g,
        "CALL check.run(checks: ['endpoints', 'adjacency', 'counters'], limit: 7)",
    );
    let (rows1, end1) = split(&r1);
    let partial = rows1
        .iter()
        .find(|r| r[2] == Value::Text("partial".into()))
        .expect("a partial summary")
        .clone();
    println!(
        "partial row: {partial:?}; end row next: {:?}; message: {:?}",
        end1.next, r1.message
    );
    let bare = partial[3].clone();
    // With the end row's sealed cursor and other checks: refused.
    let sealed = query::execute(
        &mut g,
        &format!(
            "CALL check.run(checks: ['counters'], after: {})",
            lit(end1.next.as_ref().unwrap())
        ),
    );
    println!(
        "sealed cursor, other checks: {:?}",
        sealed.as_ref().err().map(|e| e.to_string())
    );
    assert!(sealed.is_err());
    // With the partial row's bare cursor and other checks: accepted.
    let r2 = query::execute(
        &mut g,
        &format!(
            "CALL check.run(checks: ['endpoints'], after: {})",
            lit(&bare)
        ),
    );
    match r2 {
        Err(e) => println!("bare cursor, other checks: refused: {e}"),
        Ok(r2) => {
            let (_, end2) = split(&r2);
            println!(
                "bare cursor, checks: ['endpoints'] only: answered, end {end2:?}, message {:?}",
                r2.message
            );
            assert!(
                !end2.complete_(),
                "an answer to another question, marked complete"
            );
        }
    }
}
