//! A position the engine hands a caller (a watermark to continue from, or
//! "complete up to here") is a committed one, whatever the open
//! transaction has written; and an answer in slices says where the next
//! slice starts, whether it is complete and, for the journal, its oldest
//! revision and watermark, as data (docs/EXTENSIONS.md, "Answers in
//! slices"). "Cannot answer" is data too, never an error and never an
//! empty answer.

use std::collections::BTreeSet;

use glider::ext::changes::{self, Answer, Kind};
use glider::ext::slices::{self, End, Reason};
use glider::graph::Graph;
use glider::query::{self, QueryResult};
use glider::value::Value;

fn q(g: &mut Graph, src: &str) -> QueryResult {
    query::execute(g, src).unwrap_or_else(|e| panic!("{src}: {e}"))
}

/// The watermark a caller who reads the message takes: "complete up to
/// revision N" (the wording the first binding reads).
fn message_watermark(r: &QueryResult) -> Option<u64> {
    let msg = r.message.as_deref()?;
    let rest = msg.split("complete up to revision ").nth(1)?;
    rest.split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

/// Node ids listed by a `changes.since` answer's rows (whatever its shape).
fn listed_nodes(r: &QueryResult) -> BTreeSet<u64> {
    r.rows
        .iter()
        .filter(|row| row.get(1) == Some(&Value::Text("node".into())))
        .filter_map(|row| row.get(2).and_then(Value::as_i64))
        .map(|i| i as u64)
        .collect()
}

fn node_ids(g: &mut Graph) -> BTreeSet<u64> {
    q(g, "MATCH (n) RETURN id(n)")
        .rows
        .iter()
        .map(|r| r[0].as_i64().unwrap() as u64)
        .collect()
}

/// The review's case: a watermark taken inside an open transaction with
/// pending writes, the transaction rolled back, later commits past the
/// watermark, then `since(watermark)`. Every node committed after the
/// first question must be in the first answer or the second.
#[test]
fn a_watermark_taken_inside_a_rolled_back_transaction_misses_no_committed_change() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION changes");
    for i in 0..41 {
        q(&mut g, &format!("CREATE (:Kept {{i: {i}}})"));
    }
    let start = g.revision();

    g.begin().unwrap();
    for i in 0..23 {
        q(&mut g, &format!("CREATE (:Pending {{i: {i}}})"));
    }
    assert!(
        g.log_end() > g.revision(),
        "the transaction has pending writes"
    );
    let first = q(&mut g, &format!("CALL changes.since(revision: {start})"));
    let watermark = message_watermark(&first).expect("a complete answer says up to where");
    let first_nodes = listed_nodes(&first);
    g.rollback().unwrap();

    // Later commits, one statement each, change every node that was there
    // before, and carry the revision past the watermark handed out.
    let kept: Vec<u64> = node_ids(&mut g).into_iter().collect();
    for id in &kept {
        q(
            &mut g,
            &format!("MATCH (n) WHERE id(n) = {id} SET n.seen = true"),
        );
    }
    assert!(g.revision() > watermark);
    let second = q(
        &mut g,
        &format!("CALL changes.since(revision: {watermark})"),
    );
    let seen: BTreeSet<u64> = first_nodes.union(&listed_nodes(&second)).copied().collect();
    let missed: Vec<u64> = kept
        .iter()
        .copied()
        .filter(|id| !seen.contains(id))
        .collect();
    assert!(
        missed.is_empty(),
        "{} of {} committed changes were missed: {missed:?} (watermark {watermark}, start {start})",
        missed.len(),
        kept.len()
    );
}

// ------------------------------------------------------------ helpers

/// A procedure's own rows and its end row, read from the data alone.
fn split(r: &QueryResult) -> (Vec<Vec<Value>>, End) {
    slices::split(r).unwrap_or_else(|| panic!("no end row: {:?}", r.columns))
}

fn since(g: &mut Graph, args: &str) -> (Vec<Vec<Value>>, End) {
    split(&q(g, &format!("CALL changes.since({args})")))
}

/// A whole answer of a slice-taking call, following `next` from the data
/// alone, `limit` rows a call: its rows, its last end row and the calls.
fn follow(g: &mut Graph, call: &str, args: &str, limit: usize) -> (Vec<Vec<Value>>, End, usize) {
    let mut all = Vec::new();
    let mut after: Option<Value> = None;
    let mut calls = 0;
    loop {
        let mut a = args.to_string();
        if !a.is_empty() {
            a.push_str(", ");
        }
        a.push_str(&format!("limit: {limit}"));
        if let Some(n) = &after {
            a.push_str(&format!(", after: {}", lit(n)));
        }
        let (rows, end) = split(&q(g, &format!("CALL {call}({a})")));
        calls += 1;
        assert!(end.answered(), "{call}({a}): {end:?}");
        all.extend(rows);
        match &end.next {
            Some(n) => after = Some(n.clone()),
            None => {
                assert!(end.complete_(), "{call}: no next slice, so complete");
                return (all, end, calls);
            }
        }
        assert!(calls < 10_000, "{call}: slices do not end");
    }
}

fn lit(v: &Value) -> String {
    match v {
        Value::Text(s) => format!("'{s}'"),
        v => v.to_string(),
    }
}

fn int(v: &Value) -> u64 {
    v.as_i64().unwrap() as u64
}

// ------------------------------------------------------- the journal

/// Inside an open transaction with pending writes the journal answers
/// about committed changes only: a pending change is not listed, the
/// watermark is the committed revision, and a position past it (though
/// not past the end of the log) cannot be answered for.
#[test]
fn inside_an_open_transaction_since_answers_about_committed_changes_only() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION changes");
    q(&mut g, "CREATE (:A), (:A)");
    let r0 = g.revision();
    q(&mut g, "CREATE (:B)");
    let r1 = g.revision();
    let committed = since(&mut g, &format!("revision: {r0}"));

    g.begin().unwrap();
    q(&mut g, "MATCH (n:A) SET n.x = 1");
    q(&mut g, "CREATE (:C)");
    let pending_at = g.log_end();
    assert!(pending_at > r1);
    let (rows, end) = since(&mut g, &format!("revision: {r0}"));
    assert_eq!(
        (rows.clone(), end.clone()),
        committed,
        "the same as outside the transaction"
    );
    assert_eq!(end.watermark, Some(r1));
    assert!(end.complete_());
    // The Rust question says the same.
    match changes::answer(&g, r0, &[], None, 100).unwrap() {
        Answer::Changes {
            entries,
            next,
            watermark,
            ..
        } => {
            assert_eq!(entries.len(), rows.len());
            assert_eq!((next, watermark), (None, r1));
        }
        a => panic!("{a:?}"),
    }
    // A position of the open transaction is not a revision.
    for p in [r1 + 1, pending_at - 1, pending_at] {
        let (rows, end) = since(&mut g, &format!("revision: {p}"));
        assert!(rows.is_empty());
        assert_eq!(end.reason, Some(Reason::Ahead), "{p}");
        assert!(!changes::answers(&g, p));
    }
    // The open transaction's own questions about its positions still see
    // its writes.
    assert_eq!(changes::changed_any(&g, r1, Kind::Node), Some(true));
    g.commit().unwrap();
    let (rows, end) = since(&mut g, &format!("revision: {r1}"));
    assert_eq!(end.watermark, Some(g.revision()));
    assert_eq!(rows.len(), 2 + 1, "the two A nodes and C, now committed");
}

/// A watermark is the first slice's: a change committed between two
/// slices to an id the cursor has passed is listed by the next answer
/// from that watermark.
#[test]
fn the_watermark_of_an_answer_in_slices_is_its_first_slices() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION changes");
    let r0 = g.revision();
    for i in 0..10 {
        q(&mut g, &format!("CREATE (:N {{i: {i}}})"));
    }
    let first_rev = g.revision();
    let (rows, end) = since(&mut g, &format!("revision: {r0}, limit: 3"));
    assert_eq!(rows.len(), 3);
    assert_eq!(end.watermark, Some(first_rev));
    let next = end.next.clone().unwrap();
    // A change to an id already listed, between the slices.
    let passed = int(&rows[0][2]);
    q(
        &mut g,
        &format!("MATCH (n) WHERE id(n) = {passed} SET n.late = true"),
    );
    let mut after = next;
    let mut last;
    loop {
        let (_, e) = since(
            &mut g,
            &format!("revision: {r0}, limit: 3, after: {}", lit(&after)),
        );
        last = e.clone();
        match e.next {
            Some(n) => after = n,
            None => break,
        }
    }
    assert!(last.complete_());
    assert_eq!(
        last.watermark,
        Some(first_rev),
        "not the revision of the last slice"
    );
    let w = last.watermark.unwrap();
    let (rows, _) = since(&mut g, &format!("revision: {w}"));
    assert!(
        rows.iter()
            .any(|r| int(&r[2]) == passed && r[1] == Value::Text("node".into())),
        "the change between the slices is listed from the watermark: {rows:?}"
    );
    // The message gives the whole cursor, the end row's next; a bare
    // kind:id, which no call gives any more, is misuse.
    let r = q(
        &mut g,
        &format!("CALL changes.since(revision: {r0}, limit: 3)"),
    );
    let msg = r.message.clone().unwrap();
    let cursor = msg.split("after: '").nth(1).unwrap().trim_end_matches('\'');
    assert_eq!(Some(Value::Text(cursor.into())), split(&r).1.next, "{msg}");
    let bare: String = cursor.split(':').take(2).collect::<Vec<_>>().join(":");
    let e = query::execute(
        &mut g,
        &format!("CALL changes.since(revision: {r0}, after: '{bare}')"),
    )
    .err()
    .expect("a bare kind:id is refused");
    assert!(e.to_string().contains("as it was given"), "{e}");
}

/// "Cannot answer" is data, with a reason from the fixed set and the
/// oldest revision where there is one; an empty answer is something else,
/// told apart by the data alone; neither is an error, so neither costs a
/// caller its transaction. A bad argument is still an error.
#[test]
fn cannot_answer_is_data_with_a_reason_and_never_an_empty_answer() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE (:Early)");
    let before_install = g.revision();
    q(&mut g, "CREATE (:Early)");
    q(&mut g, "CREATE EXTENSION changes");
    let installed = g.revision();
    q(&mut g, "CREATE (:A)");

    // Empty: answered, complete, no rows.
    let now = g.revision();
    let (rows, empty) = since(&mut g, &format!("revision: {now}"));
    assert!(rows.is_empty());
    assert!(empty.answered() && empty.complete_() && empty.reason.is_none());
    assert_eq!(empty.watermark, Some(now));
    assert_eq!(empty.oldest, Some(changes::oldest(&g).unwrap().0));

    // Before the journal was installed.
    let (rows, end) = since(&mut g, &format!("revision: {before_install}"));
    assert!(rows.is_empty());
    assert_eq!(end.reason, Some(Reason::Installed));
    assert!(!end.answered() && !end.complete_());
    assert_eq!(end.oldest, Some(changes::oldest(&g).unwrap().0));
    assert!(end.oldest.unwrap() <= installed);
    assert_ne!(end, empty);

    // Released.
    q(&mut g, "CREATE (:B)");
    let mid = g.revision();
    q(&mut g, "CREATE (:C)");
    q(&mut g, &format!("CALL changes.release(below: {mid})"));
    let (_, end) = since(&mut g, &format!("revision: {installed}"));
    assert_eq!(
        (end.reason, end.oldest),
        (Some(Reason::Released), Some(mid))
    );

    // Ahead of the committed revision.
    let ahead = g.revision() + 1;
    let (_, end) = since(&mut g, &format!("revision: {ahead}"));
    assert_eq!(end.reason, Some(Reason::Ahead));

    // Cleared.
    q(&mut g, "CLEAR");
    let (_, end) = since(&mut g, &format!("revision: {mid}"));
    assert_eq!(end.reason, Some(Reason::Cleared));

    // The cap.
    let mut c = Graph::memory();
    q(&mut c, "CREATE EXTENSION changes");
    let start = c.revision();
    q(&mut c, "CALL changes.cap(entries: 64)");
    for i in 0..200 {
        q(&mut c, &format!("CREATE (:N {{i: {i}}})"));
    }
    let (_, end) = since(&mut c, &format!("revision: {start}"));
    assert_eq!(end.reason, Some(Reason::Cap));
    assert_eq!(end.oldest, Some(changes::oldest(&c).unwrap().0));

    // A question that cannot be answered carries none of the procedure's
    // own columns, so a caller that reads them by name and ignores the end
    // row cannot take it for an empty answer.
    let r = q(
        &mut g,
        &format!("CALL changes.since(revision: {installed})"),
    );
    assert_eq!(r.columns, [slices::COLUMN]);
    assert_eq!(r.rows.len(), 1);
    let top = g.revision();
    let empty_r = q(&mut g, &format!("CALL changes.since(revision: {top})"));
    assert!(
        empty_r.columns.iter().any(|c| c == "kind"),
        "an empty answer keeps its columns"
    );

    // Restarting: a journal holding positions past the database's.
    let mut ahead_g = Graph::memory();
    q(&mut ahead_g, "CREATE EXTENSION changes");
    for i in 0..50 {
        q(&mut ahead_g, &format!("CREATE (:N {{i: {i}}})"));
    }
    let mut behind = Graph::memory();
    q(&mut behind, "CREATE EXTENSION changes");
    let mut keys = Vec::new();
    ahead_g.ext_scan(changes::NS, b"", &mut |k, v| {
        keys.push((k.to_vec(), v.to_vec()));
        true
    });
    behind.ext_write(changes::NS, keys, Vec::new()).unwrap();
    let r = behind.revision();
    let (rows, end) = since(&mut behind, &format!("revision: {r}"));
    assert!(rows.is_empty());
    assert_eq!((end.reason, end.oldest), (Some(Reason::Restarting), None));

    // Installed only by the open transaction.
    let mut fresh = Graph::memory();
    q(&mut fresh, "CREATE (:X)");
    fresh.begin().unwrap();
    q(&mut fresh, "CREATE EXTENSION changes");
    let r = fresh.revision();
    let (_, end) = since(&mut fresh, &format!("revision: {r}"));
    assert_eq!((end.reason, end.oldest), (Some(Reason::NotInstalled), None));
    let status = q(&mut fresh, "CALL changes.status()");
    assert_eq!(status.rows[0][0], Value::Null);
    assert_eq!(status.rows[0][1], Value::Text("not_installed".into()));
    // Not an error: the block is not spent, and commits.
    q(&mut fresh, "CREATE (:Y)");
    fresh.commit().unwrap();
    let r = fresh.revision();
    assert!(since(&mut fresh, &format!("revision: {r}")).1.answered());

    // A cannot-answer question inside a block leaves the block whole.
    g.begin().unwrap();
    q(&mut g, "CREATE (:InBlock)");
    let (_, end) = since(&mut g, "revision: 0");
    assert!(!end.answered());
    assert!(g.spent().is_none());
    g.commit().unwrap();
    assert_eq!(
        q(&mut g, "MATCH (n:InBlock) RETURN count(n)").rows[0][0],
        Value::Int(1)
    );

    // Misuse stays an error.
    for bad in [
        "",
        "revision: -1",
        "revision: 'x'",
        "revision: 0, after: 'nope'",
        "revision: 0, kinds: ['vertex']",
    ] {
        assert!(
            query::execute(&mut g, &format!("CALL changes.since({bad})")).is_err(),
            "{bad}"
        );
    }
}

/// Every reason has a name in the fixed set the contract lists.
#[test]
fn the_reasons_are_the_documented_set() {
    let names: Vec<&str> = Reason::ALL.iter().map(|r| r.name()).collect();
    assert_eq!(
        names,
        [
            "not_installed",
            "installed",
            "released",
            "cap",
            "cleared",
            "reset",
            "ahead",
            "restarting",
            "stale",
            "replaced",
            "keep_again",
            "moved"
        ]
    );
    let doc = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/docs/EXTENSIONS.md"))
        .unwrap();
    for n in names {
        assert!(
            doc.contains(&format!("`{n}`")),
            "docs/EXTENSIONS.md names the reason {n}"
        );
    }
}

// ------------------------------------- every other position handed out

/// The journal's status, kept colourings and kept dictionaries, the Rust
/// questions and `check.run`, with a transaction open and pending, then
/// rolled back, then overtaken by later commits: no position handed to a
/// caller is past the committed revision, and freshness follows what the
/// open transaction sees.
#[test]
fn no_position_handed_out_is_past_the_committed_revision_through_a_rollback() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION changes");
    q(&mut g, "CREATE EXTENSION structure");
    q(&mut g, "CREATE EXTENSION check");
    q(&mut g, "CREATE (:S)-[:H]->(:W), (:S)-[:H]->(:W)");
    q(&mut g, "CALL structure.colors(depth: 2, store: 'c')");
    q(&mut g, "CALL structure.plan(types: ['H'], store: 'd')");
    let kept_at = |g: &mut Graph, proc: &str| -> (u64, bool) {
        let r = q(g, &format!("CALL structure.{proc}()"));
        let rev = r.columns.iter().position(|c| c == "revision").unwrap();
        let fresh = r.columns.iter().position(|c| c == "fresh").unwrap();
        (int(&r.rows[0][rev]), r.rows[0][fresh] == Value::Bool(true))
    };
    let base = g.revision();
    let (c_at, c_fresh) = kept_at(&mut g, "stored");
    let (d_at, d_fresh) = kept_at(&mut g, "dictionaries");
    assert!(c_at <= base && d_at <= base && c_fresh && d_fresh);
    let status = |g: &mut Graph| {
        let r = q(g, "CALL changes.status()");
        (r.rows[0][0].clone(), int(&r.rows[0][5]))
    };
    let (oldest0, rev0) = status(&mut g);
    assert_eq!(rev0, base);

    // Open, pending: a write, a release, a colouring and a dictionary
    // kept, all inside the transaction.
    g.begin().unwrap();
    q(&mut g, "MATCH (n:W) SET n.x = 1");
    assert!(
        !kept_at(&mut g, "stored").1,
        "stale: the open transaction changed a node"
    );
    assert_eq!(changes::changed_any(&g, c_at, Kind::Node), Some(true));
    let pend = g.log_end();
    q(&mut g, &format!("CALL changes.release(below: {pend})"));
    q(&mut g, "CALL structure.colors(depth: 2, store: 'c2')");
    q(&mut g, "CALL structure.plan(types: ['H'], store: 'd2')");
    assert!(g.log_end() > g.revision());
    let r = q(&mut g, "CALL structure.stored()");
    for row in &r.rows {
        assert!(int(&row[1]) <= g.revision(), "stored hands out {row:?}");
    }
    let read = q(&mut g, "CALL structure.read(name: 'c2')");
    assert!(read
        .message
        .unwrap()
        .contains(&format!("computed at revision {}", g.revision())));
    let r = q(&mut g, "CALL structure.dictionaries()");
    for row in &r.rows {
        assert!(
            int(&row[1]) <= g.revision(),
            "dictionaries hands out {row:?}"
        );
    }
    assert_eq!(
        status(&mut g),
        (oldest0.clone(), base),
        "status is the committed journal's"
    );
    let (_, end) = since(&mut g, &format!("revision: {base}"));
    assert_eq!(end.watermark, Some(base));
    assert_eq!(
        end.oldest.map(|o| Value::Int(o as i64)),
        Some(oldest0.clone())
    );
    // check finds no fault in the open transaction's own entries.
    let (rows, end) = split(&q(&mut g, "CALL check.run()"));
    assert!(end.complete_());
    assert!(
        rows.iter().all(|r| r[1] == Value::Text("summary".into())),
        "{rows:?}"
    );

    // Rolled back: everything is as before.
    g.rollback().unwrap();
    assert_eq!(kept_at(&mut g, "stored"), (c_at, true));
    assert_eq!(kept_at(&mut g, "dictionaries"), (d_at, true));
    assert_eq!(changes::changed_any(&g, c_at, Kind::Node), Some(false));
    assert_eq!(status(&mut g), (oldest0, base));
    assert_eq!(q(&mut g, "CALL structure.stored()").rows.len(), 1);

    // Overtaken: later commits pass the positions the transaction used.
    while g.revision() <= pend {
        q(&mut g, "CREATE (:Later)");
    }
    assert!(!kept_at(&mut g, "stored").1);
    assert!(!kept_at(&mut g, "dictionaries").1);
    assert_eq!(changes::changed_any(&g, c_at, Kind::Node), Some(true));
    assert_eq!(
        changes::changed(&g, c_at, Kind::Node, &[1]).map(|v| v.len()),
        Some(1)
    );
    let (rows, end) = since(&mut g, &format!("revision: {base}"));
    assert!(end.complete_());
    let later = int(&q(&mut g, "MATCH (n:Later) RETURN count(n)").rows[0][0]);
    assert_eq!(
        rows.len() as u64,
        later,
        "every later node, nothing of the rolled-back work"
    );
    let (rows, _) = split(&q(&mut g, "CALL check.run()"));
    assert!(
        rows.iter().all(|r| r[1] == Value::Text("summary".into())),
        "{rows:?}"
    );
}

// ---------------------------------------------------- one shape for all

/// A small hierarchy: a plant, its stations (alike), each with two sides,
/// one side with one location (a chain) and one with three.
fn plant() -> Graph {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION structure");
    q(&mut g, "CREATE EXTENSION check");
    q(&mut g, "CREATE EXTENSION changes");
    q(&mut g, "CREATE (:Plant {code: 'P'})");
    for s in 0..9 {
        q(
            &mut g,
            &format!(
                "MATCH (p:Plant) CREATE (p)-[:HAS]->(st:Station {{code: 'S{s}'}}),
                 (st)-[:HAS]->(a:Side {{code: 'S{s}A'}}), (st)-[:HAS]->(b:Side {{code: 'S{s}B'}}),
                 (a)-[:HAS]->(:Loc {{code: 'S{s}A1'}}),
                 (b)-[:HAS]->(:Loc {{code: 'S{s}B1'}}), (b)-[:HAS]->(:Loc {{code: 'S{s}B2'}}), (b)-[:HAS]->(:Loc {{code: 'S{s}B3'}})"
            ),
        );
    }
    q(
        &mut g,
        "MATCH (n:Loc) WHERE n.code ENDS WITH '2' CREATE (n)-[:NEXT]->(:Orphan)",
    );
    g
}

/// Every procedure of this branch that answers in slices ends with the
/// end row; following `next` from the data alone, slice by slice, gives
/// exactly the rows of one whole call, and the last slice says it is
/// complete.
#[test]
fn every_procedure_answering_in_slices_ends_with_the_end_row_and_its_slices_make_the_whole() {
    let mut g = plant();
    q(&mut g, "CALL structure.colors(depth: 3, store: 'k')");
    let r0 = 0u64;
    let floor = changes::oldest(&g).unwrap().0;
    let cases: Vec<(&str, String)> = vec![
        ("changes.since", format!("revision: {}", floor.max(r0))),
        ("check.run", "checks: ['endpoints', 'adjacency', 'membership', 'counters', 'indexes', 'derived', 'orphans']".into()),
        ("structure.colors", "depth: 3".into()),
        ("structure.read", "name: 'k'".into()),
        ("structure.classes", "by: 'neighbours', min_size: 1".into()),
        ("structure.templates", "types: ['HAS'], min_nodes: 2".into()),
        ("structure.templates", "types: ['HAS'], min_nodes: 2, instances: '*'".into()),
        ("structure.templates", "types: ['HAS'], min_nodes: 2, instances: '*', grouped: true".into()),
        ("structure.paths", "types: ['HAS']".into()),
        ("structure.paths", "types: ['HAS'], kind: 'chains'".into()),
        ("structure.plan", "types: ['HAS']".into()),
    ];
    for (call, args) in &cases {
        let whole = q(&mut g, &format!("CALL {call}({args})"));
        let (rows, end) = split(&whole);
        assert!(end.complete_() && end.answered(), "{call}({args}): {end:?}");
        assert_eq!(
            end.watermark.is_some(),
            *call == "changes.since",
            "only the journal has a watermark"
        );
        // The limit argument counts different things: records for check.
        let limit = if *call == "check.run" { 5 } else { 2 };
        let (pieces, last, calls) = follow(&mut g, call, args, limit);
        if *call == "check.run" {
            let found = |rs: &[Vec<Value>]| -> Vec<Vec<Value>> {
                rs.iter()
                    .filter(|r| r[1] != Value::Text("summary".into()))
                    .cloned()
                    .collect()
            };
            assert_eq!(found(&pieces), found(&rows), "{call}");
        } else if *call == "structure.plan" {
            // Each slice repeats the plan's totals row; the candidates are
            // what is sliced.
            assert!(calls >= 1);
        } else {
            assert_eq!(pieces, rows, "{call}({args}) in slices of {limit}");
        }
        assert!(last.complete_());
        assert!(
            calls > 1 || rows.len() <= limit,
            "{call}({args}): {} rows in {calls} call",
            rows.len()
        );
        // And the end row is the last row, marked by the column alone.
        let at = whole
            .columns
            .iter()
            .position(|c| c == slices::COLUMN)
            .unwrap();
        assert_eq!(at + 1, whole.columns.len());
        let marked: Vec<usize> = (0..whole.rows.len())
            .filter(|&i| whole.rows[i][at] != Value::Null)
            .collect();
        assert_eq!(marked, vec![whole.rows.len() - 1], "{call}");
    }
}

// ---------------------------------------------------------------- vector

fn vq(g: &mut Graph, src: &str, params: &[(&str, Value)]) -> QueryResult {
    let p: Vec<(String, Value)> = params
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    query::execute_with(g, src, &p).unwrap_or_else(|e| panic!("{src}: {e}"))
}

fn vput(g: &mut Graph, space: &str, ids: &[u64], v: &[f64]) {
    let ids = Value::List(ids.iter().map(|&i| Value::Int(i as i64)).collect());
    let one = Value::List(v.iter().map(|&x| Value::Float(x)).collect());
    let n = match &ids {
        Value::List(l) => l.len(),
        _ => 0,
    };
    vq(
        g,
        &format!("CALL vector.put(space: '{space}', ids: $ids, vectors: $vs)"),
        &[("ids", ids), ("vs", Value::List(vec![one; n]))],
    );
}

/// A column of the one row of `vector.spaces()` for `space`.
fn space_field(g: &mut Graph, space: &str, col: &str) -> Value {
    let (rows, _) = split(&q(g, "CALL vector.spaces()"));
    let r = q(g, "CALL vector.spaces()");
    let at = r.columns.iter().position(|c| c == col).unwrap();
    rows.iter()
        .find(|row| row[0] == Value::Text(space.into()))
        .map(|row| row[at].clone())
        .unwrap()
}

/// Every revision column of the vector answers is at or below the
/// committed revision, and no reason names a position past it.
fn vector_positions_are_committed(g: &mut Graph, what: &str) {
    let rev = g.revision();
    let r = q(g, "CALL vector.spaces()");
    let (rows, end) = split(&r);
    assert!(end.complete_());
    for c in ["created", "revision", "current_since"] {
        let at = r.columns.iter().position(|x| x == c).unwrap();
        for row in &rows {
            if let Some(p) = row[at].as_i64() {
                assert!(p as u64 <= rev, "{what}: spaces {c} {p} past {rev}");
            }
        }
    }
    for proc in [
        "stale(space: 's', limit: 100)",
        "get(space: 's', ids: [1, 2, 3])",
    ] {
        let r = q(g, &format!("CALL vector.{proc}"));
        let (rows, _) = split(&r);
        let at = r.columns.iter().position(|x| x == "revision").unwrap();
        for row in &rows {
            if let Some(p) = row[at].as_i64() {
                assert!(
                    p as u64 <= rev,
                    "{what}: {proc} hands out {p} past {rev}: {row:?}"
                );
            }
            for v in row {
                if let Value::Text(t) = v {
                    for word in t
                        .split(|c: char| !c.is_ascii_digit())
                        .filter(|w| !w.is_empty())
                    {
                        if t.contains(&format!("revision {word}")) {
                            assert!(word.parse::<u64>().unwrap() <= rev, "{what}: {t}");
                        }
                    }
                }
            }
        }
    }
}

fn current(g: &mut Graph) -> String {
    space_field(g, "s", "current").to_string()
}

/// The vector extension's claims through an open transaction, its
/// rollback and later commits: staleness sees the transaction's own
/// pending changes; whether the space is current is the committed claim,
/// never `yes` while writes are pending; `vector.complete` inside a
/// transaction that rolls back leaves no claim; and no position it hands
/// out is past the committed revision.
#[test]
fn vector_claims_are_committed_ones_through_a_rollback() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION changes");
    q(&mut g, "CREATE EXTENSION vector");
    q(
        &mut g,
        "CALL vector.create(space: 's', dims: 2, metric: 'cosine', of: 'node', labels: ['Doc'])",
    );
    for _ in 0..3 {
        q(&mut g, "CREATE (:Doc)");
    }
    vput(&mut g, "s", &[1, 2, 3], &[1.0, 0.0]);
    q(&mut g, "CALL vector.complete(space: 's')");
    assert_eq!(current(&mut g), "yes");
    let since0 = space_field(&mut g, "s", "current_since");
    vector_positions_are_committed(&mut g, "committed");

    g.begin().unwrap();
    q(&mut g, "MATCH (n:Doc) WHERE id(n) = 1 SET n.x = 1");
    // Staleness sees the pending change; the space is no longer `yes`.
    let get = split(&q(&mut g, "CALL vector.get(space: 's', ids: [1])")).0;
    assert_eq!(
        get[0][3],
        Value::Text("stale".into()),
        "stale to the transaction that rewrote it"
    );
    assert_eq!(current(&mut g), "undetermined");
    assert_eq!(
        space_field(&mut g, "s", "current_since"),
        since0,
        "the committed claim"
    );
    let m = q(
        &mut g,
        "CALL vector.search(space: 's', vector: [1, 0], counts: true)",
    )
    .message
    .unwrap();
    assert!(
        !m.contains("space current: yes") && m.contains("stale 1"),
        "{m}"
    );
    vector_positions_are_committed(&mut g, "pending");
    // Brought up to date and recorded complete inside the transaction.
    vput(&mut g, "s", &[1], &[0.0, 1.0]);
    let done = q(&mut g, "CALL vector.complete(space: 's')");
    assert_eq!(done.rows[0][1], Value::Bool(true));
    let msg = done.message.unwrap();
    assert!(
        !msg.contains("recorded at revision"),
        "no revision for a pending claim: {msg}"
    );
    assert_ne!(current(&mut g), "yes", "never yes while writes are pending");
    let m = q(&mut g, "CALL vector.search(space: 's', vector: [1, 0])")
        .message
        .unwrap();
    assert!(!m.contains("space current: yes"), "{m}");
    vector_positions_are_committed(&mut g, "pending, completed");

    // Rolled back: the claim made inside is gone, the one before holds.
    g.rollback().unwrap();
    assert_eq!(current(&mut g), "yes");
    assert_eq!(space_field(&mut g, "s", "current_since"), since0);
    let get = split(&q(&mut g, "CALL vector.get(space: 's', ids: [1])")).0;
    assert_eq!(get[0][3], Value::Text("fresh".into()));
    assert_eq!(
        get[0][1].as_i64().map(|p| p as u64 <= g.revision()),
        Some(true)
    );

    // The same, committed: the claim made in the block holds after COMMIT.
    g.begin().unwrap();
    q(&mut g, "MATCH (n:Doc) WHERE id(n) = 2 SET n.x = 1");
    vput(&mut g, "s", &[2], &[0.0, 1.0]);
    q(&mut g, "CALL vector.complete(space: 's')");
    g.commit().unwrap();
    assert_eq!(current(&mut g), "yes");
    vector_positions_are_committed(&mut g, "committed block");

    // Overtaken: later commits past the positions the rolled-back work used.
    q(&mut g, "MATCH (n:Doc) WHERE id(n) = 3 SET n.x = 1");
    assert_eq!(current(&mut g), "undetermined");
    let stale = split(&q(&mut g, "CALL vector.stale(space: 's')")).0;
    assert_eq!(stale.len(), 1);
    assert_eq!(stale[0][0], Value::Int(3));
    let not = q(&mut g, "CALL vector.complete(space: 's')");
    assert_eq!(not.rows[0][1], Value::Bool(false));
    vput(&mut g, "s", &[3], &[1.0, 1.0]);
    q(&mut g, "CALL vector.complete(space: 's')");
    assert_eq!(current(&mut g), "yes");
    vector_positions_are_committed(&mut g, "overtaken");
}

/// The vector procedures that answer in slices (`stale`, `spaces`) are
/// followed from the data alone; those that answer one row an id or a
/// bounded `top` (`get`, `hashes`, `confirm`, `search`, `similar`) end with
/// a complete end row and stay within the row limit.
#[test]
fn vector_answers_end_with_the_end_row() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION changes");
    q(&mut g, "CREATE EXTENSION vector");
    for name in ["a", "b", "c", "s"] {
        q(
            &mut g,
            &format!("CALL vector.create(space: '{name}', dims: 2, of: 'node', labels: ['Doc'])"),
        );
    }
    for _ in 0..9 {
        q(&mut g, "CREATE (:Doc)");
    }
    vput(&mut g, "s", &[1, 2, 3, 4, 5, 6], &[1.0, 0.0]);
    q(&mut g, "MATCH (n:Doc) SET n.x = 1");
    for (call, args) in [("vector.stale", "space: 's'"), ("vector.spaces", "")] {
        let whole = split(&q(&mut g, &format!("CALL {call}({args})"))).0;
        let (pieces, last, calls) = follow(&mut g, call, args, 2);
        assert_eq!(pieces, whole, "{call}");
        assert!(last.complete_() && calls > 1, "{call}: {calls} calls");
    }
    for call in [
        "vector.get(space: 's', ids: [1, 2, 9])",
        "vector.hashes(space: 's', ids: [1, 2, 9])",
        "vector.confirm(space: 's', ids: [1, 9], hashes: ['h', 'h'])",
        "vector.search(space: 's', vector: [1, 0], top: 9999)",
        "vector.similar(space: 's', id: 1, top: 3)",
    ] {
        let (_, end) = split(&q(&mut g, &format!("CALL {call}")));
        assert!(end.complete_(), "{call}");
    }
    assert!(query::execute(
        &mut g,
        "CALL vector.search(space: 's', vector: [1, 0], top: 10000)"
    )
    .is_err());
    let many: Vec<String> = (0..10_000).map(|i| i.to_string()).collect();
    assert!(query::execute(
        &mut g,
        &format!("CALL vector.get(space: 's', ids: [{}])", many.join(","))
    )
    .is_err());
}

// ------------------------------------------------- cursors (the review)

fn file_graph(name: &str) -> (std::path::PathBuf, Graph) {
    let p = std::env::temp_dir().join(format!(
        "glider-watermarks-{name}-{}.db",
        std::process::id()
    ));
    cleanup(&p);
    let g = Graph::open(&p, glider::store::Sync::Normal).unwrap();
    (p, g)
}

fn cleanup(p: &std::path::Path) {
    let _ = std::fs::remove_file(p);
    let _ = std::fs::remove_file(glider::store::lock_path(p));
    for suffix in ["-wal", "-data", "-tmp"] {
        let mut d = p.as_os_str().to_os_string();
        d.push(suffix);
        let _ = std::fs::remove_dir_all(std::path::PathBuf::from(d));
    }
}

/// A cursor names the lineage that issued it: another lineage's database
/// refuses it as misuse (an error: no revision of that database can
/// continue the answer), even when it is far enough along to pass the
/// watermark. A watermark below the revision asked about is misuse too;
/// one past the committed revision cannot be answered (`ahead`), never a
/// clamped, complete answer.
#[test]
fn a_cursor_is_honoured_only_by_its_own_lineage_at_or_past_its_watermark() {
    let (pa, mut a) = file_graph("lineage-a");
    let (pb, mut b) = file_graph("lineage-b");
    assert_ne!(a.generation(), b.generation());
    for g in [&mut a, &mut b] {
        q(g, "CREATE EXTENSION changes");
    }
    for i in 0..10 {
        q(&mut a, &format!("CREATE (:A {{i: {i}}})"));
    }
    for i in 0..40 {
        q(&mut b, &format!("CREATE (:B {{i: {i}}})"));
    }
    let (_, end) = since(&mut a, "revision: 0, limit: 3");
    let next = end.next.clone().unwrap();
    let text = match &next {
        Value::Text(t) => t.clone(),
        v => panic!("{v:?}"),
    };
    let hex: String = a.generation().iter().map(|b| format!("{b:02x}")).collect();
    assert!(text.ends_with(&hex), "the cursor names its lineage: {text}");
    // On its own database it carries on.
    let (_, e) = since(&mut a, &format!("revision: 0, after: '{text}'"));
    assert!(e.complete_());
    // On another, past its watermark: misuse.
    assert!(b.revision() > end.watermark.unwrap());
    let err = query::execute(
        &mut b,
        &format!("CALL changes.since(revision: 0, after: '{text}')"),
    )
    .err()
    .expect("another lineage is refused");
    assert!(err.to_string().contains("another database"), "{err}");
    // A watermark below the revision asked about: misuse.
    let w = end.watermark.unwrap();
    let forged = text.replacen(&format!(":{w}:"), ":0:", 1);
    assert!(query::execute(
        &mut a,
        &format!("CALL changes.since(revision: 5, after: '{forged}')")
    )
    .is_err());
    // Past the committed revision of the same lineage: ahead, as data.
    let ahead = text.replacen(&format!(":{w}:"), &format!(":{}:", a.revision() + 1), 1);
    let (rows, e) = since(&mut a, &format!("revision: 0, after: '{ahead}'"));
    assert!(rows.is_empty());
    assert_eq!(e.reason, Some(Reason::Ahead));
    drop(a);
    drop(b);
    cleanup(&pa);
    cleanup(&pb);
}

/// The answers a block's questions get, by statement and by the Rust API.
fn journal_answer(g: &mut Graph, from: u64) -> (Vec<Vec<Value>>, End) {
    since(g, &format!("revision: {from}"))
}

fn rust_answer(g: &Graph, from: u64) -> (usize, u64) {
    match changes::answer(g, from, &[], None, 100_000).unwrap() {
        Answer::Changes {
            entries, watermark, ..
        } => (entries.len(), watermark),
        a => panic!("{a:?}"),
    }
}

/// A block the engine rolls back itself, because it outgrew a memory
/// graph's limit: questions asked before, while it grows to the limit (the
/// committed readers in use at the limit), after the engine rolled it back
/// (the block spent) and after it is ended, all answer about the committed
/// state; then later commits are listed from the watermark.
#[test]
fn questions_through_a_block_the_engine_rolls_back_at_the_memory_limit() {
    let mut g = Graph::memory_with_limit(4 << 20);
    q(&mut g, "CREATE EXTENSION changes");
    q(&mut g, "CREATE (:A)-[:E]->(:B)");
    let start = changes::oldest(&g).unwrap().0;
    let before = journal_answer(&mut g, start);
    let rust_before = rust_answer(&g, start);
    let rev = g.revision();
    g.begin().unwrap();
    let big = Value::Text("x".repeat(4096));
    let mut full = None;
    for i in 0..10_000 {
        if let Err(e) = g.add_node(
            &["Big".into()],
            vec![("b".into(), big.clone()), ("i".into(), Value::Int(i))],
        ) {
            full = Some(e);
            break;
        }
        if i % 25 == 0 {
            assert_eq!(rust_answer(&g, start), rust_before, "growing, write {i}");
            assert_eq!(g.ext_get_committed(changes::NS, b"s"), {
                let mut x = None;
                g.ext_scan_after_committed(changes::NS, b"s", None, &mut |k, v| {
                    if k == b"s" {
                        x = Some(v.to_vec());
                    }
                    false
                });
                x
            });
        }
    }
    assert!(matches!(full, Some(glider::Error::Full(_))), "{full:?}");
    assert!(g.spent().is_some());
    assert_eq!(rust_answer(&g, start), rust_before, "spent");
    assert!(g.commit().is_err(), "ends the spent block");
    assert_eq!(g.revision(), rev);
    assert_eq!(
        journal_answer(&mut g, start),
        before,
        "after the engine's rollback"
    );
    q(&mut g, "CREATE (:Later)");
    let (rows, _) = journal_answer(&mut g, before.1.watermark.unwrap());
    assert_eq!(
        rows.iter()
            .filter(|r| r[1] == Value::Text("node".into()))
            .count(),
        1
    );
}

struct Fails;

impl glider::ext::Extension for Fails {
    fn name(&self) -> &str {
        "fails_on_label"
    }
    fn version(&self) -> &str {
        "1"
    }
    fn summary(&self) -> &str {
        "refuses a node labelled Fail"
    }
    fn procedures(&self) -> &[glider::ext::Spec] {
        &[]
    }
    fn call(&self, _: &mut Graph, _: &str, _: &glider::ext::Args) -> glider::Result<QueryResult> {
        unreachable!()
    }
    fn wants_writes(&self, _: &Graph) -> bool {
        true
    }
    fn on_node_write(
        &self,
        _: &mut Graph,
        _: u64,
        _: Option<&glider::ext::NodeImage>,
        after: Option<&glider::ext::NodeImage>,
    ) -> glider::Result<()> {
        if after.is_some_and(|n| n.labels.iter().any(|l| l == "Fail")) {
            return Err(glider::Error::Msg("refused".into()));
        }
        Ok(())
    }
}

/// A block a failing hook rolls back, and a transaction opened by
/// assigning the autocommit field: questions before, inside, after the
/// failure and after the end answer about the committed state, and the
/// review's case (a watermark taken inside, a rollback, later commits)
/// misses nothing.
#[test]
fn questions_through_a_failing_hook_and_a_field_opened_transaction() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| glider::ext::register(std::sync::Arc::new(Fails)));
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION changes");
    q(&mut g, "CREATE EXTENSION fails_on_label");
    for i in 0..5 {
        q(&mut g, &format!("CREATE (:K {{i: {i}}})"));
    }
    let start = changes::oldest(&g).unwrap().0;
    let before = journal_answer(&mut g, start);

    // A failing hook in a begin() block.
    g.begin().unwrap();
    q(&mut g, "CREATE (:Pending)");
    assert_eq!(journal_answer(&mut g, start), before, "inside");
    assert!(query::execute(&mut g, "CREATE (:Fail)").is_err());
    assert!(g.spent().is_some());
    assert_eq!(
        rust_answer(&g, start).1,
        before.1.watermark.unwrap(),
        "spent"
    );
    let _ = g.rollback();
    assert_eq!(journal_answer(&mut g, start), before, "after");

    // A transaction opened by assigning the field.
    g.autocommit = false;
    for i in 0..23 {
        g.add_node(&["Pending".into()], vec![("i".into(), Value::Int(i))])
            .unwrap();
    }
    assert!(g.log_end() > g.revision());
    let inside = journal_answer(&mut g, start);
    assert_eq!(inside, before, "inside a field-opened transaction");
    let w = inside.1.watermark.unwrap();
    assert!(
        query::execute(&mut g, "CREATE (:Fail)").is_err(),
        "a failing hook rolls it back"
    );
    assert_eq!(journal_answer(&mut g, start), before);
    g.rollback().unwrap();
    g.autocommit = true;
    let kept: Vec<u64> = node_ids(&mut g).into_iter().collect();
    for id in &kept {
        q(
            &mut g,
            &format!("MATCH (n) WHERE id(n) = {id} SET n.seen = true"),
        );
    }
    let (rows, end) = journal_answer(&mut g, w);
    let listed: BTreeSet<u64> = rows
        .iter()
        .filter(|r| r[1] == Value::Text("node".into()))
        .map(|r| int(&r[2]))
        .collect();
    assert!(kept.iter().all(|id| listed.contains(id)), "{listed:?}");
    assert_eq!(end.watermark, Some(g.revision()));
}

/// A cursor is honoured only for the question it was issued for: the
/// journal's carries its revision and kinds, and the cursors `check.run`,
/// `structure` and `vector` hand out (end row and message alike) carry a
/// digest of their other arguments. Continued with different arguments,
/// each is refused as misuse; with the same ones, it carries on.
#[test]
fn a_cursor_is_honoured_only_for_the_question_it_was_issued_for() {
    let mut g = plant();
    q(&mut g, "CREATE EXTENSION vector");
    q(
        &mut g,
        "CALL vector.create(space: 's', dims: 2, of: 'node', labels: ['Loc'])",
    );
    q(
        &mut g,
        "CALL vector.create(space: 't', dims: 2, of: 'node')",
    );
    q(
        &mut g,
        "CALL vector.create(space: 'u', dims: 2, of: 'node')",
    );
    q(&mut g, "CALL structure.colors(depth: 2, store: 'k')");
    let floor = changes::oldest(&g).unwrap().0;
    let cases: Vec<(&str, String, String)> = vec![
        (
            "changes.since",
            format!("revision: {floor}"),
            format!("revision: {floor}, kinds: ['node']"),
        ),
        (
            "changes.since",
            format!("revision: {floor}"),
            format!("revision: {}", floor + 1),
        ),
        (
            "check.run",
            "checks: ['endpoints', 'orphans']".into(),
            "checks: ['endpoints', 'orphans'], labels: ['Loc']".into(),
        ),
        ("structure.colors", "depth: 3".into(), "depth: 2".into()),
        (
            "structure.classes",
            "by: 'neighbours', min_size: 1".into(),
            "by: 'neighbours', min_size: 2".into(),
        ),
        (
            "structure.templates",
            "types: ['HAS'], min_nodes: 2, instances: '*'".into(),
            "types: ['HAS'], min_nodes: 3, instances: '*'".into(),
        ),
        (
            "structure.paths",
            "types: ['HAS']".into(),
            "types: ['HAS', 'NEXT']".into(),
        ),
        ("vector.stale", "space: 's'".into(), "space: 't'".into()),
        ("vector.spaces", "".into(), "counts: true".into()),
    ];
    for (call, args, other) in &cases {
        let limit = if *call == "check.run" { 3 } else { 1 };
        let sep = if args.is_empty() { "" } else { ", " };
        let r = q(&mut g, &format!("CALL {call}({args}{sep}limit: {limit})"));
        let (_, end) = split(&r);
        let next = end
            .next
            .clone()
            .unwrap_or_else(|| panic!("{call}: more follow"));
        // The message hands out the same cursor.
        let token = match &next {
            Value::Text(t) => t.clone(),
            v => panic!("{call}: {v:?}"),
        };
        assert!(r.message.unwrap().contains(&token), "{call}");
        let osep = if other.is_empty() { "" } else { ", " };
        let e = query::execute(
            &mut g,
            &format!("CALL {call}({other}{osep}after: {})", lit(&next)),
        )
        .err()
        .unwrap_or_else(|| panic!("{call}: continued with ({other})"));
        assert!(e.to_string().contains("another question"), "{call}: {e}");
        let (_, e) = split(&q(
            &mut g,
            &format!("CALL {call}({args}{sep}after: {})", lit(&next)),
        ));
        assert!(e.answered(), "{call}");
    }
}
