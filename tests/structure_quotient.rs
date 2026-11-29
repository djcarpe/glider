//! `structure.quotient`: the graph of classes, a summary that says it is
//! one. It is exact (members and edges add up to the graph's, class by
//! class and edge row by edge row, against what the engine's own queries
//! give); every row counts what it leaves out and has a handle that
//! `expand` takes to give back exactly its members or edges; it is the
//! same for the same data under other ids and on both tiers; a kept one
//! follows the rules of kept records; `plan` weighs it as a lossy candidate
//! and chooses it only when `lambda` allows loss.

mod g9_common;

use std::collections::{BTreeMap, BTreeSet};

use g9_common::*;
use glider::ext::slices::{Freshness, Reason};
use glider::graph::Graph;
use glider::query;
use glider::value::Value;

fn install(g: &mut Graph) {
    raw(g, "CREATE EXTENSION IF NOT EXISTS structure");
}

/// The partitions tried, as arguments (`colors: 'k'` needs a kept
/// colouring named `k`).
const PARTITIONS: [&str; 6] = [
    "by: 'labels'",
    "by: 'property', key: 'kind'",
    "by: 'property', key: 'size', labels: ['A', 'C']",
    "by: 'colors', depth: 2",
    "by: 'colors', depth: 1, labels: ['B', 'D'], dir: 'both'",
    "by: 'colors', colors: 'k'",
];

fn quotient(g: &mut Graph, args: &str, limit: usize) -> Vec<Vec<Value>> {
    let (rows, end, _) = follow(g, "structure.quotient", args, limit);
    assert!(end.complete_());
    rows
}

fn list(v: &Value) -> Vec<Value> {
    match v {
        Value::List(l) => l.clone(),
        v => panic!("not a list: {v:?}"),
    }
}

/// What the engine's queries say of a set of property lists: keys every
/// member has with one value, and the others as (distinct, having).
type Props = (BTreeMap<String, String>, BTreeMap<String, (i64, i64)>);

fn props_of(all: &[Vec<(String, Value)>]) -> Props {
    let mut vals: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut having: BTreeMap<String, i64> = BTreeMap::new();
    for p in all {
        for (k, v) in p {
            vals.entry(k.clone()).or_default().insert(v.to_json());
            *having.entry(k.clone()).or_default() += 1;
        }
    }
    let mut shared = BTreeMap::new();
    let mut differ = BTreeMap::new();
    for (k, vs) in vals {
        let h = having[&k];
        if vs.len() == 1 && h == all.len() as i64 {
            shared.insert(k, vs.into_iter().next().unwrap());
        } else {
            differ.insert(k, (vs.len() as i64, h));
        }
    }
    (shared, differ)
}

fn row_props(row: &[Value]) -> Props {
    let shared = list(&row[11])
        .iter()
        .map(|kv| {
            let kv = list(kv);
            (text(&kv[0]), kv[1].to_json())
        })
        .collect();
    let differ = list(&row[12])
        .iter()
        .map(|x| {
            let x = list(x);
            (text(&x[0]), (int(&x[1]), int(&x[2])))
        })
        .collect();
    (shared, differ)
}

/// Every member of a class (or edge of an edge row) through `expand`, in
/// slices of `limit`.
fn expand(g: &mut Graph, handle: &str, args: &str, limit: usize) -> Vec<Vec<Value>> {
    let a = if handle.starts_with("q.") {
        format!("of: '{handle}'")
    } else {
        format!("of: '{handle}', {args}")
    };
    let (rows, end, _) = follow(g, "structure.expand", &a, limit);
    assert!(end.complete_());
    rows
}

/// The proof of exactness and of `expand`, for one graph and partition:
/// members and edges add up to what the engine counts; each class's
/// expansion is a set of nodes alike in labels (and, where the partition
/// splits them, in its value), disjoint from every other's, together all
/// the nodes; each edge row's expansion is exactly the edges whose ends
/// are in its two classes with its type; and every count and every
/// shared or differing value is what those members and edges have.
fn prove(g: &mut Graph, args: &str, limit: usize) {
    let rows = quotient(g, args, 9_999);
    let nodes = int(&raw(g, "MATCH (n) RETURN count(n)").rows[0][0]);
    let edges = int(&raw(g, "MATCH ()-[r]->() RETURN count(r)").rows[0][0]);
    let classes: Vec<&Vec<Value>> = rows.iter().filter(|r| text(&r[0]) == "class").collect();
    let erows: Vec<&Vec<Value>> = rows.iter().filter(|r| text(&r[0]) == "edge").collect();
    assert_eq!(classes.len() + erows.len(), rows.len());
    assert_eq!(
        classes.iter().map(|r| int(&r[6])).sum::<i64>(),
        nodes,
        "{args}"
    );
    assert_eq!(
        erows.iter().map(|r| int(&r[7])).sum::<i64>(),
        edges,
        "{args}"
    );
    // classes first, largest first; then edge rows, most edges first
    for w in classes.windows(2) {
        assert!(int(&w[0][6]) >= int(&w[1][6]));
    }
    for w in erows.windows(2) {
        assert!(int(&w[0][7]) >= int(&w[1][7]));
    }
    let mut class_of: BTreeMap<u64, String> = BTreeMap::new();
    let mut out_of: BTreeMap<String, i64> = BTreeMap::new();
    for c in &classes {
        let id = text(&c[2]);
        let members = expand(g, &text(&c[13]), args, limit);
        assert_eq!(members.len() as i64, int(&c[6]), "{args}: class {id}");
        let labels: BTreeSet<String> = list(&c[3]).iter().map(text).collect();
        let mut props = Vec::new();
        for m in &members {
            assert_eq!(text(&m[0]), "node");
            let n = int(&m[1]) as u64;
            assert!(
                class_of.insert(n, id.clone()).is_none(),
                "{args}: n{n} in two classes"
            );
            let mine: BTreeSet<String> = g.node_labels(n).into_iter().collect();
            assert_eq!(mine, labels, "{args}: n{n}'s labels");
            let p = g.node_props(n);
            // the row's props are the node's, exactly
            let listed: Vec<(String, Value)> = list(&m[6])
                .iter()
                .map(|kv| {
                    let kv = list(kv);
                    (text(&kv[0]), kv[1].clone())
                })
                .collect();
            let mut sorted = p.clone();
            sorted.sort_by(|a, b| a.0.cmp(&b.0));
            let mut l2 = listed.clone();
            l2.sort_by(|a, b| a.0.cmp(&b.0));
            assert_eq!(l2, sorted);
            props.push(p);
        }
        assert_eq!(row_props(c), props_of(&props), "{args}: class {id}");
        out_of.insert(id, int(&c[7]));
    }
    assert_eq!(
        class_of.len() as i64,
        nodes,
        "{args}: the classes hold every node once"
    );
    // The edges as the engine lists them, grouped by class, type, class.
    let all = raw(g, "MATCH (a)-[r]->(b) RETURN id(r), id(a), id(b), type(r)").rows;
    let mut groups: BTreeMap<(String, String, String), BTreeSet<u64>> = BTreeMap::new();
    for r in &all {
        let (a, b) = (int(&r[1]) as u64, int(&r[2]) as u64);
        groups
            .entry((class_of[&a].clone(), text(&r[3]), class_of[&b].clone()))
            .or_default()
            .insert(int(&r[0]) as u64);
    }
    assert_eq!(
        groups.len(),
        erows.len(),
        "{args}: one edge row per (class, type, class)"
    );
    let mut leaving: BTreeMap<String, i64> = BTreeMap::new();
    for e in &erows {
        let key = (text(&e[8]), text(&e[10]), text(&e[9]));
        let want = groups
            .get(&key)
            .unwrap_or_else(|| panic!("{args}: no such edges {key:?}"));
        assert_eq!(int(&e[7]) as usize, want.len(), "{args}: {key:?}");
        *leaving.entry(key.0.clone()).or_default() += want.len() as i64;
        let got = expand(g, &text(&e[13]), args, limit);
        let ids: BTreeSet<u64> = got.iter().map(|r| int(&r[1]) as u64).collect();
        assert_eq!(&ids, want, "{args}: the edges of {key:?}");
        assert_eq!(ids.len(), got.len());
        let props: Vec<Vec<(String, Value)>> = ids.iter().map(|&x| g.edge_props(x)).collect();
        assert_eq!(row_props(e), props_of(&props), "{args}: {key:?}");
    }
    for (c, n) in out_of {
        assert_eq!(
            leaving.get(&c).copied().unwrap_or(0),
            n,
            "{args}: edges leaving {c}"
        );
    }
}

#[test]
fn on_random_graphs_and_partitions_the_quotient_is_exact_and_expand_gives_back_what_each_row_stands_for(
) {
    for seed in 0..8u64 {
        let mut g = Graph::memory();
        let n = 25 + seed as usize * 9;
        random(seed, n, n * 2).load_in_order(&mut g);
        // nodes without labels or properties, and a dangling-free self-loop
        raw(&mut g, "CREATE ()");
        raw(&mut g, "CREATE (x:A:B {kind: 1})-[:R {since: 2}]->(x)");
        install(&mut g);
        raw(
            &mut g,
            "CALL structure.colors(depth: 2, labels: ['B'], store: 'k')",
        );
        for p in PARTITIONS {
            prove(&mut g, p, if seed % 2 == 0 { 9_999 } else { 3 });
        }
    }
}

#[test]
fn the_same_data_under_other_ids_has_the_same_quotient_row_for_row_on_both_tiers() {
    let l = random(77, 90, 200);
    let mut a = Graph::memory();
    l.load_in_order(&mut a);
    let mut b = Graph::memory();
    l.load_shuffled(&mut b, 5);
    let (mut f, path) = file("quotient-tiers");
    l.load_shuffled(&mut f, 9);
    for g in [&mut a, &mut b, &mut f] {
        install(g);
        raw(
            g,
            "CALL structure.colors(depth: 2, labels: ['B'], store: 'k')",
        );
    }
    for p in PARTITIONS {
        let want = dump(&quotient(&mut a, p, 9_999));
        assert_eq!(dump(&quotient(&mut b, p, 9_999)), want, "{p}");
        assert_eq!(dump(&quotient(&mut f, p, 9_999)), want, "{p}");
        assert_eq!(dump(&quotient(&mut a, p, 4)), want, "{p}: in slices");
        let t = |g: &mut Graph| dump(&quotient(g, &format!("{p}, text: true"), 9_999));
        assert_eq!(t(&mut b), t(&mut a), "{p}: text");
    }
    drop(f);
    cleanup(&path);
}

#[test]
fn a_quotient_says_it_is_a_summary_and_carries_on_from_its_cursor() {
    let mut g = Graph::memory();
    random(3, 60, 120).load_in_order(&mut g);
    install(&mut g);
    let r = raw(
        &mut g,
        "CALL structure.quotient(by: 'property', key: 'kind')",
    );
    let m = r.message.clone().unwrap();
    assert!(m.contains("a summary, not the graph"), "{m}");
    assert!(m.contains("never one node"), "{m}");
    let cols = columns(&mut g, "CALL structure.quotient()");
    assert_eq!(
        cols,
        [
            "kind", "name", "id", "labels", "split", "value", "members", "edges", "from", "to",
            "type", "shared", "differ", "handle"
        ]
    );
    // a write between slices: the next slice starts after the row the
    // cursor names, and the answer says the database moved
    let whole = quotient(&mut g, "", 9_999);
    let (first, end) = split(&raw(&mut g, "CALL structure.quotient(limit: 2)"));
    assert_eq!(first, whole[..2].to_vec());
    raw(&mut g, "CREATE (:Z)");
    let next = end.next.unwrap();
    let (rows, end) = split(&raw(
        &mut g,
        &format!("CALL structure.quotient(limit: 2, after: {})", lit(&next)),
    ));
    assert_eq!(rows, whole[2..4].to_vec());
    assert_eq!(end.fresh, Some(Freshness::Stale));
    // a handle of another partition is refused
    let h = text(&whole[0][13]);
    assert!(err(
        &mut g,
        &format!("CALL structure.expand(of: '{h}', by: 'property', key: 'kind')")
    )
    .contains("another partition"));
    assert!(err(&mut g, "CALL structure.quotient(by: 'property')").contains("needs key"));
    assert!(err(&mut g, "CALL structure.quotient(by: 'shape')").contains("not a partition"));
}

fn kept_end(g: &mut Graph, src: &str) -> glider::ext::slices::End {
    split(&raw(g, src)).1
}

#[test]
fn a_kept_quotient_says_what_it_was_derived_from_whether_it_is_fresh_and_which_keeping_it_is() {
    let mut g = Graph::memory();
    random(11, 70, 150).load_in_order(&mut g);
    install(&mut g);
    let args = "by: 'property', key: 'size', labels: ['A', 'B']";
    let r = rows(
        &mut g,
        &format!("CALL structure.quotient({args}, store: 'plant')"),
    );
    let kept = text(&r[0][6]);
    // read back in slices: the rows computed in the call, kept handles
    let computed = quotient(&mut g, args, 9_999);
    let (read, end, calls) = follow(&mut g, "structure.quotient", "name: 'plant'", 3);
    assert!(calls > 2);
    assert_eq!(end.kept.as_deref(), Some(kept.as_str()));
    assert_eq!(end.fresh, Some(Freshness::Fresh));
    assert_eq!(read.len(), computed.len());
    for (x, y) in read.iter().zip(&computed) {
        assert_eq!(x[..13], y[..13]);
        assert!(
            text(&x[13]).starts_with(&format!("q.plant~{kept}.")),
            "{:?}",
            x[13]
        );
        assert_eq!(
            expand(&mut g, &text(&x[13]), "", 4),
            expand(&mut g, &text(&y[13]), args, 4)
        );
    }
    // listed
    let l = raw(&mut g, "CALL structure.quotients()").rows;
    assert_eq!(text(&l[0][0]), "plant");
    assert_eq!(l[0][2], Value::Bool(true));
    assert_eq!(text(&l[0][9]), kept);
    assert!(text(&l[0][8]).contains("\"key\":\"size\""));
    // a write makes it stale; fresh: "require" refuses it as data
    raw(&mut g, "CREATE (:A {size: 'xl'})");
    let e = kept_end(&mut g, "CALL structure.quotient(name: 'plant')");
    assert_eq!(e.fresh, Some(Freshness::Stale));
    let r = raw(
        &mut g,
        "CALL structure.quotient(name: 'plant', fresh: 'require')",
    );
    let (_, e) = split(&r);
    assert_eq!(e.reason, Some(Reason::Stale));
    assert_eq!(e.kept.as_deref(), Some(kept.as_str()));
    // a cursor continued over another keeping is refused as data, and so
    // is a handle of the keeping before
    let old_handle = text(&read[0][13]);
    let e1 = kept_end(&mut g, "CALL structure.quotient(name: 'plant', limit: 2)");
    rows(
        &mut g,
        &format!("CALL structure.quotient({args}, store: 'plant')"),
    );
    let r = raw(
        &mut g,
        &format!(
            "CALL structure.quotient(name: 'plant', limit: 2, after: {})",
            lit(&e1.next.unwrap())
        ),
    );
    assert_eq!(split(&r).1.reason, Some(Reason::Replaced));
    let r = raw(
        &mut g,
        &format!("CALL structure.expand(of: '{old_handle}')"),
    );
    assert_eq!(
        split(&r).1.reason,
        Some(Reason::Replaced),
        "{:?}",
        r.message
    );
    // check.run finds nothing wrong with what is kept
    raw(&mut g, "CREATE EXTENSION IF NOT EXISTS check");
    let faults = raw(&mut g, "CALL check.run(checks: ['derived'])");
    let (rows_, _) = split(&faults);
    assert!(rows_.iter().all(|r| text(&r[1]) != "fault"), "{rows_:?}");
    // dropped
    raw(&mut g, "CALL structure.drop(quotient: 'plant')");
    assert!(raw(&mut g, "CALL structure.quotients()").rows.is_empty());
    assert!(err(&mut g, "CALL structure.quotient(name: 'plant')").contains("no quotient is kept"));
}

#[test]
fn a_kept_quotient_by_a_kept_colouring_is_stale_once_the_colouring_is_kept_again() {
    let mut g = Graph::memory();
    random(12, 50, 100).load_in_order(&mut g);
    install(&mut g);
    raw(
        &mut g,
        "CALL structure.colors(depth: 1, labels: ['A'], store: 'k')",
    );
    rows(
        &mut g,
        "CALL structure.quotient(by: 'colors', colors: 'k', store: 'q')",
    );
    assert_eq!(
        kept_end(&mut g, "CALL structure.quotient(name: 'q')").fresh,
        Some(Freshness::Fresh)
    );
    // keeping another colouring is not a change
    raw(&mut g, "CALL structure.colors(depth: 1, store: 'other')");
    assert_eq!(
        kept_end(&mut g, "CALL structure.quotient(name: 'q')").fresh,
        Some(Freshness::Fresh)
    );
    // keeping the one it was classed by again is
    raw(
        &mut g,
        "CALL structure.colors(depth: 2, labels: ['A'], store: 'k')",
    );
    assert_eq!(
        kept_end(&mut g, "CALL structure.quotient(name: 'q')").fresh,
        Some(Freshness::Stale)
    );
}

#[test]
fn a_kept_quotient_is_stale_only_when_a_node_or_an_edge_changed_given_the_journal() {
    let mut g = Graph::memory();
    random(13, 40, 80).load_in_order(&mut g);
    install(&mut g);
    raw(&mut g, "CREATE EXTENSION changes");
    rows(&mut g, "CALL structure.quotient(store: 'q')");
    raw(&mut g, "CREATE INDEX ON :A(kind)");
    assert_eq!(
        kept_end(&mut g, "CALL structure.quotient(name: 'q')").fresh,
        Some(Freshness::Fresh)
    );
    raw(&mut g, "MATCH (n:A) SET n.kind = 99");
    assert_eq!(
        kept_end(&mut g, "CALL structure.quotient(name: 'q')").fresh,
        Some(Freshness::Stale)
    );
}

/// The keyspace as it stands.
fn keyspace(g: &Graph) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut out = Vec::new();
    g.ext_scan("structure", b"", &mut |k, v| {
        out.push((k.to_vec(), v.to_vec()));
        true
    });
    out
}

#[test]
fn a_quotient_kept_and_rolled_back_then_kept_again_at_the_same_position_over_other_data_is_another_keeping(
) {
    let mut g = Graph::memory();
    random(14, 40, 80).load_in_order(&mut g);
    install(&mut g);
    let before = keyspace(&g);
    let rev = g.revision();
    let id = int(&raw(&mut g, "MATCH (n:A) RETURN id(n) LIMIT 1").rows[0][0]);
    // the same position, other data: one value of the same length
    let keep = |g: &mut Graph, size: &str| -> (u64, String) {
        g.begin().unwrap();
        raw(
            g,
            &format!("MATCH (n) WHERE id(n) = {id} SET n.size = '{size}'"),
        );
        let at = g.log_end();
        raw(
            g,
            "CALL structure.quotient(by: 'property', key: 'size', store: 'q')",
        );
        let kept = text(&raw(g, "CALL structure.quotients()").rows[0][9]);
        (at, kept)
    };
    let (at1, k1) = keep(&mut g, "p");
    g.rollback().unwrap();
    assert_eq!(keyspace(&g), before, "a rolled-back keep leaves nothing");
    assert_eq!(g.revision(), rev);
    let (at2, k2) = keep(&mut g, "q");
    assert_eq!(at1, at2, "kept at the same position");
    assert_ne!(k1, k2, "over other data, another keeping");
    g.rollback().unwrap();
    // the same data at the same position: the same keeping
    let (at3, k3) = keep(&mut g, "p");
    assert_eq!(at3, at1);
    assert_eq!(k3, k1);
    g.rollback().unwrap();
}

#[test]
fn a_quotient_stops_on_a_budget_and_a_stopped_keep_leaves_nothing() {
    let mut g = Graph::memory();
    random(16, 200, 500).load_in_order(&mut g);
    install(&mut g);
    let before = keyspace(&g);
    for n in [1u64, 100, 600] {
        for src in [
            "CALL structure.quotient(by: 'colors', depth: 2)",
            "CALL structure.quotient(by: 'property', key: 'kind', store: 'q')",
        ] {
            let e = query::execute_capped(&mut g, src, &[], steps(n))
                .err()
                .unwrap_or_else(|| panic!("{src}: {n} steps are not enough"));
            assert!(e.to_string().contains("budget of"), "{e}");
            assert_eq!(keyspace(&g), before);
        }
    }
    let free = dump(&raw(&mut g, "CALL structure.quotient(by: 'colors', depth: 2)").rows);
    let capped = query::execute_capped(
        &mut g,
        "CALL structure.quotient(by: 'colors', depth: 2)",
        &[],
        steps(1_000_000_000),
    )
    .unwrap();
    assert_eq!(dump(&capped.rows), free);
}

#[test]
fn plan_weighs_a_kept_quotient_as_lossy_and_chooses_it_only_when_lambda_allows_loss() {
    let mut g = Graph::memory();
    random(17, 80, 160).load_in_order(&mut g);
    install(&mut g);
    rows(&mut g, "CALL structure.quotient(store: 'q')");
    let cand = |g: &mut Graph, lambda: &str| -> (Vec<String>, Vec<Value>, String) {
        let r = raw(
            g,
            &format!("CALL structure.plan(types: ['R'], quotient: 'q'{lambda}, text: 'quotient')"),
        );
        let msg = r.message.clone().unwrap();
        let mut cols = r.columns.clone();
        cols.pop();
        let (rows, _) = split(&r);
        let row = rows
            .into_iter()
            .find(|r| text(&r[0]) == "quotient")
            .expect("a quotient row");
        (cols, row, msg)
    };
    let (cols, row, msg) = cand(&mut g, "");
    assert_eq!(cols.last().map(String::as_str), Some("left_out"));
    assert_eq!(
        row[col(&cols, "chosen")],
        Value::Bool(false),
        "the default allows no loss"
    );
    assert!(msg.contains("is lossy"), "{msg}");
    let left = list(&row[col(&cols, "left_out")]);
    assert_eq!(
        int(&left[0]),
        int(&raw(&mut g, "MATCH (n) RETURN count(n)").rows[0][0])
    );
    let text_ = text(&row[col(&cols, "text")]);
    assert!(
        text_.starts_with("# glider-compact/2 quotient q.q~"),
        "{text_}"
    );
    for lambda in [", lambda: 1", ", lambda: 2.5", ", lambda: 0.999"] {
        assert_eq!(
            cand(&mut g, lambda).1[col(&cols, "chosen")],
            Value::Bool(false),
            "{lambda}"
        );
    }
    let (_, row, msg) = cand(&mut g, ", lambda: 0");
    assert_eq!(row[col(&cols, "chosen")], Value::Bool(true), "{msg}");
    // without quotient: nothing changes, and nothing is lossy
    let r = raw(&mut g, "CALL structure.plan(types: ['R'])");
    assert_eq!(r.columns.len(), 16);
    assert!(r
        .message
        .unwrap()
        .contains("no candidate here leaves anything out"));
    assert!(
        err(&mut g, "CALL structure.plan(quotient: 'q', nodes: [1, 2])").contains("whole graph")
    );
}

// ------------------------------------------------- the notation, decoded

/// What a decoder written from docs/EXTENSIONS.md ("The graph of
/// classes", its notation) reads from a text: the nodes its cards write
/// (version 1) and the classes and class edges its quotient lines write
/// (version 2), each class with how many it stands for and what to ask.
#[derive(Debug, Default)]
struct Read {
    version: u32,
    nodes: Vec<String>,
    classes: BTreeMap<String, (i64, Vec<String>, String)>,
    class_edges: Vec<(String, String, String, i64, String)>,
}

/// Reads `text` from the documented notation alone.
fn decode(text: &str) -> Read {
    let mut out = Read::default();
    let mut lines = text.lines();
    let head = lines.next().expect("a header");
    let mut base = None;
    out.version = if head.starts_with("# glider-compact/1") {
        1
    } else if let Some(rest) = head.strip_prefix("# glider-compact/2") {
        // ` quotient` and, for a kept one, its handle
        let rest = rest.trim();
        assert!(rest.starts_with("quotient"), "{head}");
        base = rest
            .strip_prefix("quotient")
            .map(str::trim)
            .filter(|b| !b.is_empty());
        2
    } else {
        panic!("not a text of this notation: {head}");
    };
    let numbered = |t: &str, c: char| {
        t.len() > 1 && t.starts_with(c) && t[1..].bytes().all(|b| b.is_ascii_digit())
    };
    for line in lines {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        let mut words = line.split(' ');
        let first = words.next().unwrap();
        if out.version == 2 && (numbered(first, 'Q') || numbered(first, 'E')) {
            // the line's handle: written after ` expand `, or the header's
            // quotient, a dot and the line's name
            let handle = match line.rfind(" expand ") {
                Some(at) => glider::value::parse_json(&line[at + 8..])
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_string(),
                None => format!(
                    "{}.{first}",
                    base.expect("a line without a handle names none")
                ),
            };
            if numbered(first, 'Q') {
                let n: i64 = words
                    .next()
                    .unwrap()
                    .strip_prefix('*')
                    .unwrap()
                    .parse()
                    .unwrap();
                let labels: Vec<String> = line
                    .split(' ')
                    .find(|t| t.starts_with(':'))
                    .map(|t| t[1..].split(':').map(|s| s.to_string()).collect())
                    .unwrap_or_default();
                out.classes.insert(first.to_string(), (n, labels, handle));
            } else {
                // `Ek Qa -TYPE{...}-> Qb *n`
                let from = words.next().unwrap().to_string();
                let rest: String = words.collect::<Vec<_>>().join(" ");
                let arrow = rest.find("-> ").unwrap();
                let ty = rest[1..arrow].split('{').next().unwrap().to_string();
                let mut it = rest[arrow + 3..].split(' ');
                let to = it.next().unwrap().to_string();
                let n: i64 = it.next().unwrap()[1..].parse().unwrap();
                out.class_edges.push((from, ty, to, n, handle));
            }
            continue;
        }
        // version 1: a card is `handle:Label k=v`; edge lines and uses are
        // not cards
        if first.starts_with('n') || first.starts_with('@') {
            if first.contains(':') && !line.contains(" -") {
                out.nodes.push(first.split(':').next().unwrap().to_string());
            }
            continue;
        }
        panic!("a line this notation does not have: {line}");
    }
    out
}

/// What a text read by [`decode`] says, checked against the rows of the
/// same quotient and against the graph.
fn agrees(g: &mut Graph, read: &Read, rows: &[Vec<Value>], expand_args: &str) {
    assert_eq!(read.version, 2);
    assert!(read.nodes.is_empty(), "a class was read as a node");
    let classes: Vec<&Vec<Value>> = rows.iter().filter(|r| text(&r[0]) == "class").collect();
    let erows: Vec<&Vec<Value>> = rows.iter().filter(|r| text(&r[0]) == "edge").collect();
    assert_eq!(read.classes.len(), classes.len());
    assert_eq!(read.class_edges.len(), erows.len());
    let by_name: BTreeMap<String, &Vec<Value>> =
        classes.iter().map(|r| (text(&r[1]), *r)).collect();
    for (name, (n, labels, handle)) in &read.classes {
        let row = by_name[name];
        assert_eq!(*n, int(&row[6]), "{name}");
        let want: Vec<String> = list(&row[3]).iter().map(text).collect();
        assert_eq!(labels, &want);
        assert_eq!(handle, &text(&row[13]));
        // what the text says to ask gives back that many members
        assert_eq!(expand(g, handle, expand_args, 9_999).len() as i64, *n);
    }
    for (e, row) in read.class_edges.iter().zip(&erows) {
        assert_eq!(e.3, int(&row[7]));
        assert_eq!(e.4, text(&row[13]));
        assert_eq!(expand(g, &e.4, expand_args, 9_999).len() as i64, e.3);
    }
    let total: i64 = read.classes.values().map(|c| c.0).sum();
    assert_eq!(total, int(&raw(g, "MATCH (n) RETURN count(n)").rows[0][0]));
    let total: i64 = read.class_edges.iter().map(|e| e.3).sum();
    assert_eq!(
        total,
        int(&raw(g, "MATCH ()-[r]->() RETURN count(r)").rows[0][0])
    );
    for (a, _, b, _, _) in &read.class_edges {
        assert!(read.classes.contains_key(a) && read.classes.contains_key(b));
    }
}

#[test]
fn a_quotient_written_in_the_notation_never_reads_as_nodes_and_says_what_to_ask() {
    for seed in 0..6u64 {
        let mut g = Graph::memory();
        random(20 + seed, 60, 150).load_in_order(&mut g);
        install(&mut g);
        for p in [
            "by: 'labels'",
            "by: 'property', key: 'kind'",
            "by: 'colors', depth: 2",
        ] {
            // computed in the call: every line carries its handle
            let (lines, _, _) =
                follow(&mut g, "structure.quotient", &format!("{p}, text: true"), 5);
            let text_: String = lines.iter().map(|r| format!("{}\n", text(&r[0]))).collect();
            let rows = quotient(&mut g, p, 9_999);
            agrees(&mut g, &decode(&text_), &rows, p);
            // kept: the header names it, and the lines carry none
            rows_of(&mut g, &format!("CALL structure.quotient({p}, store: 'k')"));
            let (lines, _, _) = follow(&mut g, "structure.quotient", "name: 'k', text: true", 4);
            let text_: String = lines.iter().map(|r| format!("{}\n", text(&r[0]))).collect();
            assert!(text_
                .lines()
                .all(|l| l.starts_with('#') || !l.contains(" expand ")));
            let rows = quotient(&mut g, "name: 'k'", 9_999);
            agrees(&mut g, &decode(&text_), &rows, "");
        }
        // version 1 is still what a plain or compact text says, and reads
        // as nodes
        let r = raw(&mut g, "CALL structure.plan(types: ['R'], text: 'plain')");
        let (rows, _) = split(&r);
        let plain = text(&rows[0][14]);
        let read = decode(&plain);
        assert_eq!(read.version, 1);
        assert_eq!(
            read.nodes.len() as i64,
            int(&raw(&mut g, "MATCH (n) RETURN count(n)").rows[0][0])
        );
        assert!(read.classes.is_empty());
    }
}

fn rows_of(g: &mut Graph, src: &str) -> Vec<Vec<Value>> {
    split(&raw(g, src)).0
}

#[test]
fn a_quotient_in_text_keeps_to_its_limit_its_header_counted() {
    let mut g = Graph::memory();
    random(31, 40, 90).load_in_order(&mut g);
    install(&mut g);
    for limit in [1usize, 2, 3, 9_999] {
        let (rows, _, _) = follow(&mut g, "structure.quotient", "text: true", limit);
        let whole = quotient(&mut g, "text: true", 9_999);
        assert_eq!(rows, whole, "limit {limit}");
        assert!(text(&rows[0][0]).starts_with("# glider-compact/2 quotient\n# "));
    }
    // the most a call returns, the end row included, is 10,000 rows
    let r = raw(&mut g, "CALL structure.quotient(text: true, limit: 100000)");
    assert!(r.rows.len() <= 10_000);
}
