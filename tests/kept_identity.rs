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
    g.begin().unwrap();
    q(&mut g, "MATCH (n) WHERE id(n) = 1 OR id(n) = 12 SET n:Ax");
    q(&mut g, "CALL structure.colors(depth: 2, store: 'k')");
    let first_at = g.log_end();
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

/// Rewrite a kept colouring's record as the first version wrote it: no
/// content digest (no released build wrote one; the review's way of
/// making one).
fn make_version_1(g: &mut Graph, name: &str) {
    let mut key = vec![b'm'];
    key.extend_from_slice(name.as_bytes());
    let mut v = g.ext_get("structure", &key).expect("a kept colouring");
    assert_eq!(v[0], 2, "this build writes version 2");
    v[0] = 1;
    v.truncate(v.len() - 16);
    g.ext_write("structure", vec![(key, v)], Vec::new())
        .unwrap();
}

/// A caller that follows the documents reaches a whole answer or a reason
/// that says what to do: a record whose keeping cannot be told from
/// another is read whole when it fits in one slice, and otherwise refused
/// at its first slice with `keep_again` and no cursor; keeping it again,
/// as that reason says, gives an answer in slices that completes. Before,
/// every continuation was `replaced` and starting again looped for ever.
#[test]
fn a_record_that_cannot_be_continued_says_so_at_its_first_slice() {
    let mut g = Graph::memory();
    plant(&mut g, 10);
    q(&mut g, "CALL structure.colors(depth: 2, store: 'k')");
    make_version_1(&mut g, "k");
    // Whole: it works.
    let (rows, e) = slice(&mut g, "CALL structure.read(name: 'k'{after})", None);
    assert_eq!(rows.len(), 20);
    assert!(e.complete_());
    // In slices: refused at once, no cursor, its own reason.
    let r = q(&mut g, "CALL structure.read(name: 'k', limit: 5)");
    let (rows, e) = split(&r);
    assert!(rows.is_empty() && e.next.is_none());
    assert_eq!(e.reason, Some(Reason::KeepAgain), "{:?}", r.message);
    assert!(r.message.unwrap().contains("keep it again"));
    // Kept again, as the reason says: the answer in slices completes.
    q(&mut g, "CALL structure.colors(depth: 2, store: 'k')");
    let call = "CALL structure.read(name: 'k', limit: 5{after})";
    let (first, e1) = slice(&mut g, call, None);
    let (more, last) = rest(&mut g, call, e1.next.clone(), e1);
    assert_eq!(first.len() + more.len(), 20);
    assert!(last.complete_());
}

/// Every part of a cursor that decides what the next slice says is under
/// its seal: changed in any character, cut short, or with its parts mixed
/// with another cursor's, it is refused as an error, never continued.
#[test]
fn a_cursor_changed_in_any_character_is_refused() {
    let mut g = Graph::memory();
    plant(&mut g, 8);
    let call = CALLS[0];
    let (_, e1) = slice(&mut g, call, None);
    g.begin().unwrap();
    q(&mut g, "CREATE (:Pending)");
    let (_, e2) = slice(&mut g, call, e1.next.as_ref());
    g.rollback().unwrap();
    assert_eq!(e2.fresh, Some(Freshness::Stale));
    let Some(Value::Text(stale)) = e2.next.clone() else {
        panic!()
    };
    let Some(Value::Text(fresh)) = e1.next.clone() else {
        panic!()
    };
    assert!(stale.contains("-F"), "{stale}");
    let try_after = |g: &mut Graph, c: &str| {
        query::execute(g, &call.replace("{after}", &format!(", after: '{c}'")))
    };
    // The review's case: the sticky letter turned back by hand.
    let edited = stale.replacen("-F", "-f", 1);
    let e = match try_after(&mut g, &edited) {
        Ok(r) => panic!("an edited cursor was continued: {:?}", split(&r).1),
        Err(e) => e.to_string(),
    };
    assert!(e.contains("cut short or changed"), "{e}");
    // Every single character changed, every prefix cut off, and the seal
    // of one cursor on the position of another.
    let mut altered: Vec<String> = Vec::new();
    for (i, c) in stale.char_indices() {
        let to = if c == '0' { '1' } else { '0' };
        let mut s = stale.clone();
        s.replace_range(i..i + c.len_utf8(), &to.to_string());
        altered.push(s);
    }
    for n in (stale.find('@').unwrap() + 18)..stale.len() {
        altered.push(stale[..n].to_string());
    }
    let (fp, _) = fresh.split_once('@').unwrap();
    let (_, sseal) = stale.split_once('@').unwrap();
    altered.push(format!("{fp}@{sseal}"));
    for s in altered {
        if s == stale {
            continue;
        }
        if let Ok(r) = try_after(&mut g, &s) {
            panic!("'{s}' (from '{stale}') was continued: {:?}", split(&r).1);
        }
    }
    // Its digests in capitals: refused too.
    let (pos, seal) = stale.split_once('@').unwrap();
    let upper = format!("{pos}@{}", seal.to_uppercase());
    let e = try_after(&mut g, &upper)
        .err()
        .expect("a cursor in capitals was continued");
    assert!(e.to_string().contains("cut short or changed"), "{e}");
    // Cut back to exactly its position, it is a position, as documented:
    // a new answer from there, tied to no earlier slice, so the stale its
    // cursor carried does not carry over.
    let n = pos.trim_start_matches('#');
    let r = query::execute(&mut g, &call.replace("{after}", &format!(", after: {n}"))).unwrap();
    let (_, from_pos) = split(&r);
    assert_eq!(from_pos.fresh, Some(Freshness::Fresh), "{pos}");
    // As given, it continues, and stays stale.
    let (_, e3) = split(&try_after(&mut g, &stale).unwrap());
    assert_eq!(e3.fresh, Some(Freshness::Stale));
}

/// A statement that writes and is then stopped by its budget: a failure
/// at run time after writing, which spends a block it runs in.
const WRITE: &str = "CALL pagerank(write: 'rank')";

/// The fewest steps [`WRITE`] needs on `g` outside a block.
fn needed(g: &mut Graph) -> u64 {
    let (mut lo, mut hi) = (0u64, 1u64 << 30);
    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        if query::execute_capped(g, WRITE, &[], steps(mid)).is_ok() {
            q(g, "MATCH (n) REMOVE n.rank");
            hi = mid;
        } else {
            lo = mid;
        }
    }
    hi
}

/// Inside the open block, run [`WRITE`] with less and less budget until a
/// run fails after writing: the block is then spent. (A run stopped before
/// it wrote leaves the block open and as it was.)
fn fail_after_writing(g: &mut Graph, needed: u64) {
    for b in (1..needed).rev() {
        let r = query::execute_capped(g, WRITE, &[], steps(b));
        if g.spent().is_some() {
            let e = r.err().expect("a spent block comes from a failure");
            assert!(e.to_string().contains("matching steps"), "{e}");
            return;
        }
        assert!(r.is_err(), "the write finished inside the block");
    }
    panic!("no budget stopped the write after it had written");
}

fn steps(n: u64) -> query::QueryLimits {
    query::QueryLimits {
        max_steps: Some(n),
        max_rows: 100_000,
        ..Default::default()
    }
}

/// Under the block rule (a statement that fails after writing inside a
/// block spends it: everything in it is gone and COMMIT says so), an
/// answer with a slice read in that block stays stale, and one whose
/// slices all read the committed state, with a spent block between them,
/// stays fresh. A statement that fails without writing leaves the block
/// open and its state as it was, so slices on either side of it inside the
/// block are of one state.
#[test]
fn a_statement_failing_inside_a_block_leaves_the_answer_true() {
    for call in CALLS {
        let mut g = Graph::memory();
        plant(&mut g, 40);
        let need = needed(&mut g);
        let spend = |g: &mut Graph| {
            fail_after_writing(g, need);
            assert!(g.spent().is_some(), "the block is spent");
            let c = query::execute(g, "COMMIT")
                .err()
                .expect("COMMIT of a spent block fails");
            assert!(c.to_string().contains("nothing was committed"), "{c}");
            assert_eq!(g.log_end(), g.revision(), "nothing of the block is left");
        };
        // A slice read inside the block, then a failure after writing.
        let (_, e1) = slice(&mut g, call, None);
        q(&mut g, "BEGIN");
        q(&mut g, "MATCH (s:S) WHERE s.i = 0 SET s.v = 7");
        let (_, e2) = slice(&mut g, call, e1.next.as_ref());
        assert_eq!(e2.fresh, Some(Freshness::Stale), "{call}");
        spend(&mut g);
        let (_, last) = rest(&mut g, call, e2.next.clone(), e2);
        assert_eq!(
            last.fresh,
            Some(Freshness::Stale),
            "{call}: after the spent block"
        );
        // Every slice on the committed state, a spent block between them.
        let (_, e1) = slice(&mut g, call, None);
        q(&mut g, "BEGIN");
        q(&mut g, "MATCH (s:S) WHERE s.i = 0 SET s.v = 8");
        spend(&mut g);
        let (_, last) = rest(&mut g, call, e1.next.clone(), e1);
        assert_eq!(
            last.fresh,
            Some(Freshness::Fresh),
            "{call}: committed state throughout"
        );
        // Inside one block, a failure that wrote nothing between slices.
        q(&mut g, "BEGIN");
        q(&mut g, "MATCH (s:S) WHERE s.i = 0 SET s.v = 9");
        let (_, e1) = slice(&mut g, call, None);
        assert!(query::execute(&mut g, "CALL structure.read(name: 'nothing_kept_here')").is_err());
        assert!(
            g.spent().is_none(),
            "a failure that wrote nothing leaves the block open"
        );
        let (_, last) = rest(&mut g, call, e1.next.clone(), e1);
        assert_eq!(
            last.fresh,
            Some(Freshness::Fresh),
            "{call}: one state inside the block"
        );
        q(&mut g, "ROLLBACK");
    }
}

/// The newest position the journal keeps travels with the database: an
/// image and a restored replica judge a kept colouring's freshness as the
/// source does, fresh and stale.
#[test]
fn freshness_on_an_image_and_a_replica_is_the_sources() {
    let root = std::env::temp_dir().join(format!("glider-identity-replica-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let db = root.join("db");
    let dir = root.join("replica");
    let tail = |db: &Path, dir: &Path| {
        let opts = glider::wal::TailOptions {
            once: true,
            quiet: true,
            ..glider::wal::TailOptions::default()
        };
        glider::replica::tail(db, dir, &opts).unwrap();
    };
    let mut g = Graph::open(&db, glider::store::Sync::Normal).unwrap();
    q(&mut g, "CREATE EXTENSION changes");
    plant(&mut g, 8);
    drop(g);
    tail(&db, &dir);
    let about = |g: &mut Graph| {
        let e = slice(g, "CALL structure.read(name: 'k'{after})", None).1;
        (e.kept, e.revision, e.fresh)
    };
    let mut g = Graph::open(&db, glider::store::Sync::Normal).unwrap();
    for change in [None, Some("MATCH (s:S) WHERE s.i = 3 SET s.v = 9")] {
        q(&mut g, "MATCH (p:P) SET p.t = 1");
        q(&mut g, "CALL structure.colors(depth: 2, store: 'k')");
        if let Some(c) = change {
            q(&mut g, c);
        }
        let want = about(&mut g);
        assert_eq!(
            want.2,
            Some(if change.is_none() {
                Freshness::Fresh
            } else {
                Freshness::Stale
            })
        );
        g.checkpoint().unwrap();
        // An image of the file.
        let mut image = Graph::from_bytes(&std::fs::read(&db).unwrap()).unwrap();
        assert_eq!(about(&mut image), want, "image, change {change:?}");
        // A replica restored from base and log.
        tail(&db, &dir);
        let out = root.join(format!("restored-{}", change.is_some()));
        glider::replica::restore(&dir, None, None, &out).unwrap();
        let mut r = Graph::open(&out, glider::store::Sync::Normal).unwrap();
        assert_eq!(about(&mut r), want, "replica, change {change:?}");
    }
    drop(g);
    let _ = std::fs::remove_dir_all(&root);
}
