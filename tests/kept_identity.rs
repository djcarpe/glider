//! An identity is never built only from something a rollback, a recovery or
//! a copy can hand out again (docs/DERIVED.md, D10). An answer in slices
//! ends fresh only if every slice read one and the same state, and stale
//! once is stale to the end; a cursor into a kept record never carries
//! rows of two keepings into one answer, however the second was kept.
//! The first two tests are the review's findings, which failed before.

use std::path::{Path, PathBuf};

use glider::ext::slices::{self, End, Freshness, Reason};
use glider::graph::Graph;
use glider::query::{self, QueryResult};
use glider::value::Value;

fn temp(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "glider-identity-{}-{}.db",
        name,
        std::process::id()
    ));
    cleanup(&p);
    p
}

fn cleanup(p: &Path) {
    let _ = std::fs::remove_file(p);
    let _ = std::fs::remove_file(glider::store::lock_path(p));
    for suffix in ["-wal", "-data", "-tmp", "-hot"] {
        let mut d = p.as_os_str().to_os_string();
        d.push(suffix);
        let d = PathBuf::from(d);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_file(&d);
    }
}

fn q(g: &mut Graph, src: &str) -> QueryResult {
    query::execute(g, src).unwrap_or_else(|e| panic!("{src}: {e}"))
}

fn split(r: &QueryResult) -> (Vec<Vec<Value>>, End) {
    slices::split(r).unwrap_or_else(|| panic!("no end row: {:?}", r.columns))
}

fn lit(v: &Value) -> String {
    match v {
        Value::Int(n) => n.to_string(),
        Value::Text(t) => format!("'{t}'"),
        v => panic!("not a cursor: {v:?}"),
    }
}

fn plant(g: &mut Graph, n: usize) {
    q(g, "CREATE EXTENSION IF NOT EXISTS structure");
    q(g, "CREATE EXTENSION IF NOT EXISTS check");
    for i in 0..n {
        q(
            g,
            &format!("CREATE (:S {{i: {i}, v: 0}})-[:HAS]->(:P {{i: {i}}})"),
        );
    }
}

/// One slice of `call` (with `{after}` where `, after: ...` goes).
fn slice(g: &mut Graph, call: &str, after: Option<&Value>) -> (Vec<Vec<Value>>, End) {
    let a = after.map_or(String::new(), |c| format!(", after: {}", lit(c)));
    split(&q(g, &call.replace("{after}", &a)))
}

/// The rest of an answer from `after`: its rows and its last end row.
fn rest(
    g: &mut Graph,
    call: &str,
    mut after: Option<Value>,
    mut last: End,
) -> (Vec<Vec<Value>>, End) {
    let mut rows = Vec::new();
    while let Some(c) = after {
        let (r, e) = slice(g, call, Some(&c));
        rows.extend(r);
        after = e.next.clone();
        last = e;
    }
    (rows, last)
}

/// The sliced answers that are not about a kept record, each taking more
/// than two slices of the graph `plant` makes.
const CALLS: [&str; 3] = [
    "CALL structure.colors(depth: 2, limit: 3{after})",
    "CALL check.run(checks: ['endpoints', 'adjacency', 'counters'], limit: 4{after})",
    "CALL structure.classes(by: 'neighbours', labels: ['P'], keys: ['i'], min_size: 1, limit: 2{after})",
];

/// Review finding 1: a slice read inside a transaction that then rolls
/// back is stale, and the answer stays stale to its last end row, which
/// before said fresh and complete over rows of a graph never committed.
#[test]
fn a_slice_read_inside_a_rolled_back_transaction_leaves_the_answer_stale() {
    for call in CALLS {
        let mut g = Graph::memory();
        plant(&mut g, 8);
        let (_, e1) = slice(&mut g, call, None);
        assert_eq!(e1.fresh, Some(Freshness::Fresh));
        g.begin().unwrap();
        q(&mut g, "MATCH (p:P) SET p:Changed");
        q(
            &mut g,
            "MATCH (s:S) WHERE s.i = 0 CREATE (s)-[:HAS]->(:Extra)",
        );
        let (_, e2) = slice(&mut g, call, e1.next.as_ref());
        assert_eq!(e2.fresh, Some(Freshness::Stale), "{call}");
        g.rollback().unwrap();
        let (_, last) = rest(&mut g, call, e2.next.clone(), e2);
        assert!(last.complete_(), "{call}");
        assert_eq!(
            last.fresh,
            Some(Freshness::Stale),
            "{call}: stale once, stale to the end"
        );
    }
}

/// Review finding 2: a colouring kept in a transaction that rolls back,
/// then kept again at the same position, with the same metadata, over
/// other data: another keeping. Its cursor is refused (`replaced`), where
/// before it continued into the second keeping as one complete answer.
#[test]
fn a_keeping_rolled_back_and_kept_again_at_the_same_position_is_another_keeping() {
    let mut g = Graph::memory();
    plant(&mut g, 6);
    let first_at;
    g.begin().unwrap();
    q(&mut g, "MATCH (n) WHERE id(n) = 1 OR id(n) = 12 SET n:Ax");
    q(&mut g, "CALL structure.colors(depth: 2, store: 'k')");
    first_at = g.log_end();
    let (_, e1) = slice(
        &mut g,
        "CALL structure.read(name: 'k', limit: 3{after})",
        None,
    );
    let cursor = e1.next.clone().unwrap();
    g.rollback().unwrap();
    g.begin().unwrap();
    q(&mut g, "MATCH (n) WHERE id(n) = 1 OR id(n) = 12 SET n:Bx");
    q(&mut g, "CALL structure.colors(depth: 2, store: 'k')");
    assert_eq!(
        g.log_end(),
        first_at,
        "the second keeping reaches the same position"
    );
    let (_, now) = slice(
        &mut g,
        "CALL structure.read(name: 'k', limit: 3{after})",
        None,
    );
    assert_ne!(
        now.kept, e1.kept,
        "two keepings that differ have two identities"
    );
    let r = q(
        &mut g,
        &format!(
            "CALL structure.read(name: 'k', limit: 3, after: {})",
            lit(&cursor)
        ),
    );
    let (rows, e) = split(&r);
    assert!(rows.is_empty() && !e.answered(), "{:?}", r.message);
    assert_eq!(e.reason, Some(Reason::Replaced));
    g.rollback().unwrap();
}

/// The same for a dictionary: its record holds the hash of its text.
#[test]
fn a_dictionary_rolled_back_and_kept_again_at_the_same_position_is_another_keeping() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION structure");
    for i in 0..30 {
        q(
            &mut g,
            &format!("CREATE (s:S {{code: 'S{i}'}}), (s)-[:HAS]->(:P {{n: 0, t: 'a long constant text'}}), (s)-[:HAS]->(:P {{n: 1, t: 'a long constant text'}}), (s)-[:HAS]->(:P {{n: 2, t: 'a long constant text'}})"),
        );
    }
    let args = "types: ['HAS'], labels: ['S']";
    let page = "CALL structure.templates(dictionary: 'd', instances: '*', limit: 2{after})";
    g.begin().unwrap();
    q(&mut g, "MATCH (p:P) SET p.k = 'a'");
    q(&mut g, &format!("CALL structure.plan({args}, store: 'd')"));
    let at = g.log_end();
    let (_, e1) = slice(&mut g, page, None);
    let cursor = e1.next.clone().unwrap();
    g.rollback().unwrap();
    g.begin().unwrap();
    q(&mut g, "MATCH (p:P) SET p.k = 'b'");
    q(&mut g, &format!("CALL structure.plan({args}, store: 'd')"));
    assert_eq!(
        g.log_end(),
        at,
        "the second keeping reaches the same position"
    );
    let (_, now) = slice(&mut g, page, None);
    assert_ne!(now.kept, e1.kept);
    let (rows, e) = slice(&mut g, page, Some(&cursor));
    assert!(rows.is_empty());
    assert_eq!(e.reason, Some(Reason::Replaced));
    g.rollback().unwrap();
}

/// Two copies of one database that diverge after the copy, each keeping a
/// colouring under one name at the same position over other data: two
/// identities.
#[test]
fn two_copies_that_diverged_give_their_keepings_two_identities() {
    let p = temp("copies");
    let mut g = Graph::open(&p, glider::store::Sync::Normal).unwrap();
    plant(&mut g, 6);
    g.checkpoint().unwrap();
    drop(g);
    let bytes = std::fs::read(&p).unwrap();
    cleanup(&p);
    let mut a = Graph::from_bytes(&bytes).unwrap();
    let mut b = Graph::from_bytes(&bytes).unwrap();
    q(&mut a, "MATCH (n) WHERE id(n) = 1 SET n:Ax");
    q(&mut b, "MATCH (n) WHERE id(n) = 1 SET n:Bx");
    q(&mut a, "CALL structure.colors(depth: 2, store: 'k')");
    q(&mut b, "CALL structure.colors(depth: 2, store: 'k')");
    assert_eq!(a.log_end(), b.log_end());
    let ka = slice(&mut a, "CALL structure.read(name: 'k'{after})", None)
        .1
        .kept;
    let kb = slice(&mut b, "CALL structure.read(name: 'k'{after})", None)
        .1
        .kept;
    assert_ne!(ka, kb);
    // Byte for byte the same content: decided, one identity (a reader
    // cannot be harmed by continuing across them).
    let mut c = Graph::from_bytes(&bytes).unwrap();
    q(&mut c, "MATCH (n) WHERE id(n) = 1 SET n:Ax");
    q(&mut c, "CALL structure.colors(depth: 2, store: 'k')");
    let kc = slice(&mut c, "CALL structure.read(name: 'k'{after})", None)
        .1
        .kept;
    assert_eq!(kc, ka);
}

/// The first slice inside a transaction that rolls back, the next inside
/// another that reaches the same positions with other writes: another
/// state, stale.
#[test]
fn another_transaction_reaching_the_same_positions_is_another_state() {
    for call in CALLS {
        let mut g = Graph::memory();
        plant(&mut g, 8);
        g.begin().unwrap();
        q(&mut g, "MATCH (s:S) WHERE s.i = 0 SET s.v = 1");
        let at = g.log_end();
        let (_, e1) = slice(&mut g, call, None);
        assert_eq!(e1.fresh, Some(Freshness::Fresh));
        g.rollback().unwrap();
        g.begin().unwrap();
        q(&mut g, "MATCH (s:S) WHERE s.i = 1 SET s.v = 2");
        assert_eq!(g.log_end(), at, "{call}: the same positions");
        let (_, e2) = slice(&mut g, call, e1.next.as_ref());
        assert_eq!(e2.fresh, Some(Freshness::Stale), "{call}");
        let (_, last) = rest(&mut g, call, e2.next.clone(), e2);
        assert_eq!(last.fresh, Some(Freshness::Stale), "{call}");
        g.rollback().unwrap();
    }
}

/// The same across a close and reopen, and across recovery after a crash:
/// the first slice inside a transaction the close (or the crash) ends, the
/// next inside another transaction at the same positions with other
/// writes.
#[test]
fn a_transaction_after_a_reopen_or_a_crash_at_the_same_positions_is_another_state() {
    for crash in [false, true] {
        let call = CALLS[0];
        let p = temp(if crash { "crash" } else { "reopen" });
        let mut g = Graph::open(&p, glider::store::Sync::Normal).unwrap();
        plant(&mut g, 8);
        g.begin().unwrap();
        q(&mut g, "MATCH (s:S) WHERE s.i = 0 SET s.v = 1");
        let at = g.log_end();
        let (_, e1) = slice(&mut g, call, None);
        let mut g = if crash {
            std::mem::forget(g);
            Graph::open_forced(&p, glider::store::Sync::Normal).unwrap()
        } else {
            drop(g);
            Graph::open(&p, glider::store::Sync::Normal).unwrap()
        };
        g.begin().unwrap();
        q(&mut g, "MATCH (s:S) WHERE s.i = 1 SET s.v = 2");
        assert_eq!(g.log_end(), at, "the same positions");
        let (_, e2) = slice(&mut g, call, e1.next.as_ref());
        assert_eq!(e2.fresh, Some(Freshness::Stale), "crash: {crash}");
        g.rollback().unwrap();
        drop(g);
        cleanup(&p);
    }
}

/// What must stay fresh: every slice inside one transaction with nothing
/// written between them, and every slice on the committed state with
/// nothing written between them (also across a reopen, which leaves the
/// committed state as it was).
#[test]
fn slices_of_one_state_stay_fresh() {
    for call in CALLS {
        let mut g = Graph::memory();
        plant(&mut g, 8);
        g.begin().unwrap();
        q(&mut g, "MATCH (s:S) WHERE s.i = 0 SET s.v = 1");
        let (_, e1) = slice(&mut g, call, None);
        let (_, last) = rest(&mut g, call, e1.next.clone(), e1);
        assert_eq!(
            last.fresh,
            Some(Freshness::Fresh),
            "{call}: inside one transaction"
        );
        g.rollback().unwrap();
        let (_, e1) = slice(&mut g, call, None);
        let (_, last) = rest(&mut g, call, e1.next.clone(), e1);
        assert_eq!(last.fresh, Some(Freshness::Fresh), "{call}: committed");
    }
    let p = temp("fresh-reopen");
    let mut g = Graph::open(&p, glider::store::Sync::Normal).unwrap();
    plant(&mut g, 8);
    let (_, e1) = slice(&mut g, CALLS[0], None);
    drop(g);
    let mut g = Graph::open(&p, glider::store::Sync::Normal).unwrap();
    let (_, last) = rest(&mut g, CALLS[0], e1.next.clone(), e1);
    assert_eq!(
        last.fresh,
        Some(Freshness::Fresh),
        "the same committed state after a reopen"
    );
    drop(g);
    cleanup(&p);
}

/// The same statements on the same data give the same end rows on both
/// tiers, cursors aside (they carry the lineage, which differs).
#[test]
fn the_tiers_agree_on_the_end_rows() {
    let p = temp("tiers");
    let mut file = Graph::open(&p, glider::store::Sync::Normal).unwrap();
    let mut mem = Graph::memory();
    let mut seen: Vec<Vec<(Option<u64>, Option<Freshness>)>> = Vec::new();
    for g in [&mut mem, &mut file] {
        plant(g, 8);
        let mut ends = Vec::new();
        for call in CALLS {
            let (_, e1) = slice(g, call, None);
            g.begin().unwrap();
            q(g, "CREATE (:Pending)");
            let (_, e2) = slice(g, call, e1.next.as_ref());
            g.rollback().unwrap();
            let (_, last) = rest(g, call, e2.next.clone(), e2.clone());
            for e in [e1, e2, last] {
                ends.push((e.revision, e.fresh));
            }
        }
        seen.push(ends);
    }
    drop(file);
    cleanup(&p);
    assert_eq!(seen[0], seen[1]);
}

/// Freshness at a constant cost says what the walk of the journal said:
/// through random writes of every kind, rolled-back ones and a `CLEAR`
/// included, with the journal and without it, whenever `read` says a kept
/// colouring is fresh, the colouring computed now is the same (the
/// review's model, with transactions added).
#[test]
fn a_kept_colouring_said_fresh_equals_a_recomputation() {
    for journal in [false, true] {
        let mut g = Graph::memory();
        plant(&mut g, 8);
        if journal {
            q(&mut g, "CREATE EXTENSION changes");
        }
        q(&mut g, "CREATE EXTENSION IF NOT EXISTS vector");
        let mut seed = 0x1234_5678_9abc_def1u64 ^ journal as u64;
        let mut rnd = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let mut said_fresh = 0;
        for step in 0..400 {
            if rnd(4) == 0 {
                q(&mut g, "CALL structure.colors(depth: 2, store: 'k')");
            }
            let node = 1 + rnd(16);
            let w = match rnd(11) {
                0 => "CREATE (:S)".to_string(),
                1 => format!("MATCH (n) WHERE id(n) = {node} SET n.z = {}", rnd(3)),
                2 => format!("MATCH (n) WHERE id(n) = {node} SET n:L{}", rnd(2)),
                3 => format!(
                    "MATCH (a), (b) WHERE id(a) = {node} AND id(b) = {} CREATE (a)-[:HAS]->(b)",
                    1 + rnd(16)
                ),
                4 => "CALL structure.colors(depth: 1, store: 'other')".to_string(),
                5 => "CALL vector.create(space: 'v', dims: 2)".to_string(),
                6 => format!("MATCH (n) WHERE id(n) = {node} REMOVE n.z"),
                7 | 8 => format!("ROLLBACK:MATCH (n) WHERE id(n) = {node} SET n:R"),
                9 if step % 97 == 0 => "CLEAR".to_string(),
                _ => "MATCH (n) RETURN count(n)".to_string(),
            };
            if let Some(inside) = w.strip_prefix("ROLLBACK:") {
                g.begin().unwrap();
                let _ = query::execute(&mut g, inside);
                if rnd(2) == 0 {
                    let _ = query::execute(&mut g, "CALL structure.colors(depth: 2, store: 'k')");
                }
                g.rollback().unwrap();
            } else {
                let _ = query::execute(&mut g, &w);
            }
            if w == "CLEAR" {
                plant(&mut g, 8);
            }
            let Ok(r) = query::execute(&mut g, "CALL structure.read(name: 'k')") else {
                continue;
            };
            let (kept_rows, e) = split(&r);
            if e.fresh != Some(Freshness::Fresh) {
                continue;
            }
            said_fresh += 1;
            let (now_rows, _) = split(&q(&mut g, "CALL structure.colors(depth: 2)"));
            let pick = |rows: &[Vec<Value>]| {
                rows.iter()
                    .map(|r| (r[0].clone(), r[1].clone()))
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                pick(&kept_rows),
                pick(&now_rows),
                "journal {journal} step {step}: said fresh after '{w}' but a recomputation differs"
            );
        }
        assert!(
            said_fresh > 20,
            "journal {journal}: {said_fresh} reads said fresh"
        );
    }
}
