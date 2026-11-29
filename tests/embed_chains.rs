//! `embed` under its first independent review (docs/DERIVED.md, "embed"):
//! spaces derived from spaces derived from spaces, updated in pieces,
//! equal full runs; an update never works from what a cut-short run left
//! partial; a failed call is a cut-short run; pools group as the engine
//! groups; an interrupted update can be started again as an update.

use std::collections::BTreeMap;

use glider::ext::embed::{fail_write_after, scratch_pages, writes_counted};
use glider::ext::slices;
use glider::ext::vector::{self, Target};
use glider::graph::Graph;
use glider::query::{self, QueryResult};
use glider::value::Value;

fn q(g: &mut Graph, src: &str) -> QueryResult {
    query::execute(g, src).unwrap_or_else(|e| panic!("{src}: {e}"))
}

fn end(r: &QueryResult) -> slices::End {
    slices::split(r)
        .unwrap_or_else(|| panic!("no end row: {:?}", r.message))
        .1
}

fn done(r: &QueryResult) -> bool {
    end(r).complete_()
}

fn replaced(r: &QueryResult) -> bool {
    end(r).reason == Some(slices::Reason::Replaced)
}

fn with(call: &str, extra: &str) -> String {
    format!("{}, {extra})", call.trim_end_matches(')'))
}

fn cont(call: &str, r: &QueryResult) -> String {
    match end(r).next {
        Some(Value::Text(t)) => with(call, &format!("after: '{t}'")),
        n => panic!("no next: {n:?} {:?}", r.message),
    }
}

fn up(call: &str) -> String {
    with(call, "update: true")
}

/// Run a call to its end, `limit` records a call.
fn run_all(g: &mut Graph, call: &str, limit: Option<u64>) {
    let src = match limit {
        Some(l) => with(call, &format!("limit: {l}")),
        None => call.to_string(),
    };
    let mut r = q(g, &src);
    for _ in 0..1_000_000 {
        if done(&r) {
            return;
        }
        assert!(end(&r).answered(), "{src}: {:?}", r.message);
        r = q(g, &cont(&src, &r));
    }
    panic!("{src} did not finish");
}

fn vectors(g: &Graph, name: &str) -> BTreeMap<Vec<u8>, Vec<u32>> {
    let s = vector::space(g, name).unwrap_or_else(|| panic!("no space {name}"));
    let mut out = BTreeMap::new();
    let mut after: Option<Vec<u8>> = None;
    loop {
        let batch = vector::metas_after(g, &s, after.as_deref(), 1000);
        if batch.is_empty() {
            return out;
        }
        for (t, _) in batch {
            let (v, _) = vector::get(g, &s, &Target::from_bytes(s.of, &t).unwrap()).unwrap();
            out.insert(t.clone(), v.iter().map(|x| x.to_bits()).collect());
            after = Some(t);
        }
    }
}

/// How the space `name` (made by `call`, `{}` the space) differs from a
/// full run of the same call now.
fn diff(g: &mut Graph, call: &str, name: &str) -> Vec<String> {
    let reference = format!("ref_{name}");
    q(g, &call.replace("{}", &reference));
    let (got, want) = (vectors(g, name), vectors(g, &reference));
    q(g, &format!("CALL vector.drop(space: '{reference}')"));
    let mut out = Vec::new();
    for (k, v) in &want {
        if got.get(k) != Some(v) {
            out.push(format!("{k:?}: differs from a full run"));
        }
    }
    for k in got.keys() {
        if !want.contains_key(k) {
            out.push(format!("{k:?}: has a vector a full run does not"));
        }
    }
    out
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    }
}

const LABELS: [&str; 3] = ["A", "B", "C"];
const TYPES: [&str; 2] = ["X", "Y"];

fn put(g: &mut Graph, space: &str, id: u64, v: Vec<f64>) {
    let s = vector::space(g, space).unwrap();
    vector::put(
        g,
        &s,
        &[vector::Item {
            target: Target::Id(id),
            vector: v,
            hash: None,
        }],
    )
    .unwrap();
}

fn has_label(g: &Graph, id: u64, l: &str) -> bool {
    g.node(id)
        .is_some_and(|n| n.labels().iter().any(|&x| g.strings.name(x) == l))
}

/// A small random graph with a supplied source space `src` (some nodes of
/// label A), the journal, vector and embed installed.
fn world(seed: u64, nodes: u64, edges: u64) -> (Graph, Rng) {
    let mut g = Graph::memory();
    let mut r = Rng(0x5151 + seed * 104_729);
    let mut ids = Vec::new();
    for i in 0..nodes {
        ids.push(
            g.add_node(
                &[LABELS[r.below(3) as usize].into()],
                vec![
                    ("code".into(), Value::Text(format!("c{i}"))),
                    ("k".into(), Value::Int(r.below(3) as i64)),
                ],
            )
            .unwrap(),
        );
    }
    for _ in 0..edges {
        let (a, b) = (ids[r.below(nodes) as usize], ids[r.below(nodes) as usize]);
        g.add_edge(a, b, TYPES[r.below(2) as usize], vec![])
            .unwrap();
    }
    for s in [
        "CREATE EXTENSION changes",
        "CREATE EXTENSION vector",
        "CREATE EXTENSION embed",
    ] {
        q(&mut g, s);
    }
    q(
        &mut g,
        "CALL vector.create(space: 'src', dims: 4, labels: ['A'])",
    );
    for &id in &ids {
        if has_label(&g, id, "A") && r.below(3) > 0 {
            let v = (0..4).map(|_| r.unit()).collect();
            put(&mut g, "src", id, v);
        }
    }
    (g, r)
}

/// One random change through the graph or the source space.
fn change(g: &mut Graph, r: &mut Rng) {
    let nodes = g.node_ids();
    let edges = g.edge_ids();
    let pick = |r: &mut Rng, v: &[u64]| v[r.below(v.len() as u64) as usize];
    match r.below(9) {
        0 if !edges.is_empty() => {
            let e = pick(r, &edges);
            q(g, &format!("MATCH ()-[e]->() WHERE id(e) = {e} DELETE e"));
        }
        1 => {
            let (a, b) = (pick(r, &nodes), pick(r, &nodes));
            g.add_edge(a, b, TYPES[r.below(2) as usize], vec![])
                .unwrap();
        }
        2 => {
            let a = pick(r, &nodes);
            q(
                g,
                &format!("MATCH (n) WHERE id(n) = {a} SET n.k = {}", r.below(3)),
            );
        }
        3 => {
            // Labels moved: a node can leave or join what a space follows.
            let a = pick(r, &nodes);
            for x in LABELS {
                q(g, &format!("MATCH (n) WHERE id(n) = {a} REMOVE n:{x}"));
            }
            let l = LABELS[r.below(3) as usize];
            q(g, &format!("MATCH (n) WHERE id(n) = {a} SET n:{l}"));
        }
        4 if nodes.len() > 20 => {
            let a = pick(r, &nodes);
            q(g, &format!("MATCH (n) WHERE id(n) = {a} DETACH DELETE n"));
        }
        5 => {
            let a = pick(r, &nodes);
            if has_label(g, a, "A") {
                let v = (0..4).map(|_| r.unit()).collect();
                put(g, "src", a, v);
            }
        }
        6 => {
            // A vector removed from the supplied source.
            let a = pick(r, &nodes);
            q(g, &format!("CALL vector.delete(space: 'src', ids: [{a}])"));
        }
        _ => {
            let a = g
                .add_node(
                    &[LABELS[r.below(3) as usize].into()],
                    vec![("k".into(), Value::Int(r.below(3) as i64))],
                )
                .unwrap();
            let b = pick(r, &nodes);
            g.add_edge(a, b, TYPES[r.below(2) as usize], vec![])
                .unwrap();
        }
    }
}

/// Spaces derived from spaces: every procedure from a supplied space and
/// from embed spaces of every kind, up to three links deep.
fn chain() -> Vec<(&'static str, &'static str)> {
    vec![
        ("P", "CALL embed.propagate(space: '{}', from: 'src', hops: 2, labels: ['A', 'C'])"),
        ("F", "CALL embed.fastrp(space: '{}', dims: 4, iterations: 2, seed: 5, labels: ['A', 'B'], types: ['X'])"),
        ("EP", "CALL embed.edges(space: '{}', from: 'P', op: 'hadamard', type_weight: 0.3)"),
        ("EF", "CALL embed.edges(space: '{}', from: 'F', op: 'mean', type_weight: 0)"),
        ("PF", "CALL embed.propagate(space: '{}', from: 'F', hops: 1, types: ['Y'])"),
        ("PP", "CALL embed.propagate(space: '{}', from: 'P', hops: 1)"),
        ("OP", "CALL embed.pool(space: '{}', from: 'P', by: 'property', key: 'k')"),
        ("OR", "CALL embed.pool(space: '{}', from: 'F', by: 'radius', radius: 1, labels: ['C'])"),
        ("OG", "CALL embed.pool(space: '{}', from: 'PF', by: 'graph', labels: ['B', 'C'])"),
        ("FF", "CALL embed.fastrp(space: '{}', from: 'P', mix: 0.5, iterations: 1)"),
        ("PFF", "CALL embed.propagate(space: '{}', from: 'FF', hops: 1, labels: ['A'])"),
        ("EPP", "CALL embed.edges(space: '{}', from: 'PP', op: 'difference', type_weight: 0)"),
        ("W", "CALL embed.wl(space: '{}', depth: 2, dims: 32, labels: ['A', 'B'])"),
        ("WB", "CALL embed.wl(space: '{}', depth: 1, dims: 16, dir: 'both', props: ['k'], types: ['X'])"),
        ("WP", "CALL embed.wl(space: '{}', depth: 2, dims: 32, by: 'property', key: 'k')"),
        ("WG", "CALL embed.wl(space: '{}', depth: 2, dims: 32, by: 'graph', labels: ['C'])"),
        ("PW", "CALL embed.propagate(space: '{}', from: 'W', hops: 1)"),
        ("OW", "CALL embed.pool(space: '{}', from: 'W', by: 'property', key: 'k')"),
    ]
}

#[test]
fn chains_of_spaces_updated_in_pieces_are_full_runs_after_every_round() {
    let chain = chain();
    let mut failures = Vec::new();
    for seed in 1u64..=16 {
        let (mut g, mut r) = world(seed, 36, 50);
        for (n, c) in &chain {
            q(&mut g, &c.replace("{}", n));
        }
        for round in 0..10 {
            for _ in 0..1 + r.below(4) {
                change(&mut g, &mut r);
            }
            // Every space, upstream before downstream, in pieces of
            // awkward sizes.
            for (n, c) in &chain {
                let lim = [None, Some(1), Some(3), Some(11), Some(29)][r.below(5) as usize];
                run_all(&mut g, &up(&c.replace("{}", n)), lim);
                let d = diff(&mut g, c, n);
                if !d.is_empty() {
                    failures.push(format!(
                        "seed {seed} round {round} {n}: {} differ, e.g. {}",
                        d.len(),
                        d[0]
                    ));
                    q(&mut g, &c.replace("{}", n));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// The reviewer's case: an upstream update removes a vector at a node the
/// journal does not name; every space derived from it follows.
#[test]
fn a_vector_an_upstream_update_removed_is_gone_downstream() {
    let (mut g, _) = world(99, 4, 0);
    let x2 = g
        .add_node(&["C".into()], vec![("k".into(), Value::Int(1))])
        .unwrap();
    let m2 = g.add_node(&["C".into()], vec![]).unwrap();
    let y2 = g.add_node(&["A".into()], vec![]).unwrap();
    let w2 = g
        .add_node(&["C".into()], vec![("k".into(), Value::Int(1))])
        .unwrap();
    g.add_edge(x2, m2, "R", vec![]).unwrap();
    let m2y2 = g.add_edge(m2, y2, "R", vec![]).unwrap();
    g.add_edge(x2, w2, "R", vec![]).unwrap();
    put(&mut g, "src", y2, vec![0.0, 0.0, 1.0, 0.0]);
    let p = "CALL embed.propagate(space: '{}', from: 'src', hops: 2)";
    let calls = [
        (
            "E",
            "CALL embed.edges(space: '{}', from: 'P', op: 'mean', type_weight: 0)",
        ),
        (
            "PP",
            "CALL embed.propagate(space: '{}', from: 'P', hops: 1)",
        ),
        (
            "PO",
            "CALL embed.pool(space: '{}', from: 'P', by: 'property', key: 'k')",
        ),
    ];
    q(&mut g, &p.replace("{}", "P"));
    for (n, c) in calls {
        q(&mut g, &c.replace("{}", n));
    }
    let sp = vector::space(&g, "P").unwrap();
    assert!(vector::has(&g, &sp, &Target::Id(x2)));
    q(
        &mut g,
        &format!("MATCH ()-[r]->() WHERE id(r) = {m2y2} DELETE r"),
    );
    q(&mut g, &up(&p.replace("{}", "P")));
    assert!(
        !vector::has(&g, &sp, &Target::Id(x2)),
        "the update removed it"
    );
    for (n, c) in calls {
        q(&mut g, &up(&c.replace("{}", n)));
        assert_eq!(diff(&mut g, c, n), Vec::<String>::new(), "{n}");
    }
}

/// Every procedure, a full run and an update, cut short after every piece
/// (cancelled, or abandoned for a new call): the next update gives a full
/// run's bytes, or refuses and says why (only after a full run that did
/// not finish), and with `otherwise: 'full'` gives a full run's bytes.
#[test]
fn an_update_never_works_from_what_a_cut_short_run_left() {
    let jobs: Vec<&str> = vec![
        "CALL embed.fastrp(space: '{}', dims: 4, iterations: 3, seed: 2, labels: ['A', 'B'])",
        "CALL embed.propagate(space: '{}', from: 'src', hops: 2)",
        "CALL embed.pool(space: '{}', from: 'src', by: 'property', key: 'k')",
        "CALL embed.pool(space: '{}', from: 'src', by: 'radius', radius: 1, identity: ['code'], labels: ['C'])",
        "CALL embed.pool(space: '{}', from: 'src', by: 'graph')",
        "CALL embed.edges(space: '{}', from: 'src', op: 'mean')",
        "CALL embed.wl(space: '{}', depth: 2, dims: 16, labels: ['A', 'B'])",
        "CALL embed.wl(space: '{}', depth: 2, dims: 16, by: 'property', key: 'k')",
        "CALL embed.wl(space: '{}', depth: 1, dims: 16, by: 'graph')",
    ];
    let limit = 5;
    let mut cases = 0;
    for job in &jobs {
        let call = job.replace("{}", "t");
        for update in [false, true] {
            let mut pieces = 0;
            for cut in 1.. {
                for how in ["cancel", "abandon"] {
                    let (mut g, mut r) = world(7, 24, 34);
                    q(&mut g, &call);
                    for _ in 0..3 {
                        change(&mut g, &mut r);
                    }
                    // Nodes moved between groups, and identity values
                    // changed, so that an update moves records.
                    for id in g.node_ids().into_iter().step_by(5) {
                        let k = g.node_prop(id, "k").and_then(|v| v.as_i64()).unwrap_or(0);
                        g.set_node_prop(id, "k", Value::Int((k + 1) % 3)).unwrap();
                        g.set_node_prop(id, "code", Value::Text(format!("m{id}")))
                            .unwrap();
                    }
                    let run = with(
                        &if update { up(&call) } else { call.clone() },
                        &format!("limit: {limit}"),
                    );
                    let mut res = q(&mut g, &run);
                    let mut n = 1;
                    while n < cut && !done(&res) {
                        res = q(&mut g, &cont(&run, &res));
                        n += 1;
                    }
                    if done(&res) {
                        pieces = n;
                        break;
                    }
                    cases += 1;
                    if how == "cancel" {
                        q(&mut g, "CALL embed.cancel(space: 't')");
                    }
                    for _ in 0..2 {
                        change(&mut g, &mut r);
                    }
                    match query::execute(&mut g, &up(&call)) {
                        Ok(_) => {
                            let d = diff(&mut g, job, "t");
                            assert!(d.is_empty(), "{job} {update} cut {cut} {how}: {d:?}");
                        }
                        Err(e) => {
                            let e = e.to_string();
                            assert!(
                                !update && e.contains("did not finish"),
                                "{job} update {update} cut {cut} {how}: refused: {e}"
                            );
                            q(&mut g, &with(&up(&call), "otherwise: 'full'"));
                            assert!(diff(&mut g, job, "t").is_empty());
                        }
                    }
                }
                if pieces > 0 {
                    break;
                }
            }
            assert!(pieces >= 2, "{job}: only {pieces} pieces");
        }
    }
    eprintln!("{cases} cut-short runs checked");
}

/// Every single write of a run in pieces fails in turn (in its scratch or
/// in the database); the run is carried on from the last call that
/// answered. Each time the space ends as a full run's, either because the
/// run carried on or because the next call said to start again (and the
/// run, started again, finished); never part old and part new and done.
#[test]
fn a_failed_write_anywhere_in_a_run_costs_only_work() {
    let jobs: Vec<&str> = vec![
        // Calls of 40 records cross two layer boundaries on 24 nodes: a
        // call that fails in layer k + 2 has overwritten the slot layer k
        // reads.
        "CALL embed.fastrp(space: '{}', dims: 4, iterations: 3, seed: 2, labels: ['A', 'B'])",
        "CALL embed.fastrp(space: '{}', dims: 4, iterations: 5, seed: 4)",
        // Rows of 4 KiB over one page of cache a file: pages are written
        // back in the middle of a call.
        "CALL embed.fastrp(space: '{}', dims: 1024, iterations: 4, seed: 6)",
        "CALL embed.propagate(space: '{}', from: 'src', hops: 4)",
        "CALL embed.propagate(space: '{}', from: 'src', hops: 2)",
        "CALL embed.pool(space: '{}', from: 'src', by: 'property', key: 'k')",
        "CALL embed.pool(space: '{}', from: 'src', by: 'radius', radius: 1, labels: ['C'])",
        "CALL embed.edges(space: '{}', from: 'src', op: 'hadamard')",
        "CALL embed.wl(space: '{}', depth: 3, dims: 64)",
        "CALL embed.wl(space: '{}', depth: 2, dims: 16, by: 'property', key: 'k', dir: 'both')",
        "CALL embed.wl(space: '{}', depth: 2, dims: 16, by: 'graph', labels: ['A'])",
    ];
    let mut failures_tried = 0;
    scratch_pages(Some(1));
    for job in &jobs {
        let call = job.replace("{}", "t");
        for update in [false, true] {
            let run = with(&if update { up(&call) } else { call.clone() }, "limit: 40");
            let prepare = || {
                let (mut g, mut r) = world(11, 24, 40);
                q(&mut g, &call);
                for _ in 0..4 {
                    change(&mut g, &mut r);
                }
                g
            };
            // How many writes a run makes.
            let mut g = prepare();
            let w0 = writes_counted();
            run_all(&mut g, &run.replace(", limit: 40", ""), Some(40));
            let writes = writes_counted() - w0;
            assert!(writes > 3, "{job}: {writes} writes");
            for n in 1..=writes {
                let mut g = prepare();
                fail_write_after(Some(n));
                let mut last: Option<QueryResult> = None;
                let mut failed = false;
                for _ in 0..10_000 {
                    let src = match &last {
                        Some(r) => cont(&run, r),
                        None => run.clone(),
                    };
                    match query::execute(&mut g, &src) {
                        Err(_) => failed = true,
                        Ok(r) if replaced(&r) => last = None,
                        Ok(r) if done(&r) => break,
                        Ok(r) => last = Some(r),
                    }
                }
                fail_write_after(None);
                failures_tried += failed as u64;
                let d = diff(&mut g, job, "t");
                assert!(
                    d.is_empty(),
                    "{job} update {update}: write {n} failed: {d:?}"
                );
            }
        }
    }
    scratch_pages(None);
    assert!(failures_tried > 100, "{failures_tried}");
    eprintln!("{failures_tried} failed writes");
}

/// The groups of `pool by: 'property'` are the engine's own: two nodes are
/// in one group exactly when `RETURN n.k, collect(...)` puts them in one,
/// whatever the types, and each group's key is the value as JSON, a whole
/// number without a fraction.
#[test]
fn pool_groups_are_the_engines_own_groups() {
    let mut g = Graph::memory();
    for s in ["CREATE EXTENSION vector", "CREATE EXTENSION embed"] {
        q(&mut g, s);
    }
    q(&mut g, "CALL vector.create(space: 'src', dims: 2)");
    let values = [
        "1",
        "1.0",
        "'1'",
        "true",
        "'true'",
        "[1, 2]",
        "[1.0, 2]",
        "['1', 2]",
        "2.5",
        "-0.0",
        "0",
        "'a b'",
        "[[1], 2]",
        "[[1.0], 2]",
        "false",
        "-3",
        "-3.0",
        "1.5e300",
    ];
    let mut r = Rng(3);
    for (i, v) in values.iter().cycle().take(54).enumerate() {
        q(&mut g, &format!("CREATE (:A {{k: {v}, i: {i}}})"));
    }
    q(&mut g, "CREATE (:A {i: 99})");
    for id in g.node_ids() {
        put(&mut g, "src", id, vec![r.unit(), r.unit()]);
    }
    q(
        &mut g,
        "CALL embed.pool(space: 'po', from: 'src', by: 'property', key: 'k')",
    );
    let engine = q(
        &mut g,
        "MATCH (n:A) WHERE n.k IS NOT NULL RETURN n.k AS k, collect(id(n)) AS ids",
    );
    let s = vector::space(&g, "po").unwrap();
    let keys = vectors(&g, "po");
    assert_eq!(keys.len(), engine.rows.len(), "{keys:?}");
    for row in &engine.rows {
        let Value::List(ids) = &row[1] else { panic!() };
        let mut ids: Vec<u64> = ids.iter().map(|v| v.as_i64().unwrap() as u64).collect();
        ids.sort();
        // The documented key, written independently here.
        let key = format!("k={}", json_key(&row[0]));
        let (got, _) = vector::get(&g, &s, &Target::Key(key.clone()))
            .unwrap_or_else(|| panic!("no group {key} in {keys:?}"));
        // The mean of the members at unit length, as documented.
        let src = vector::space(&g, "src").unwrap();
        let mut sum = [0.0f64; 2];
        for id in &ids {
            let (v, _) = vector::get(&g, &src, &Target::Id(*id)).unwrap();
            let n = ((v[0] as f64).powi(2) + (v[1] as f64).powi(2)).sqrt();
            sum[0] += v[0] as f64 / n;
            sum[1] += v[1] as f64 / n;
        }
        let want: Vec<f32> = sum.iter().map(|x| (x / ids.len() as f64) as f32).collect();
        assert_eq!(got, want, "group {key} of {ids:?}");
    }
}

fn json_key(v: &Value) -> String {
    match v {
        Value::Float(f) if *f == 0.0 => "0".into(),
        Value::Float(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => format!("{}", *f as i64),
        Value::Float(f) => format!("{f}"),
        Value::Int(i) => i.to_string(),
        Value::List(items) => format!(
            "[{}]",
            items.iter().map(json_key).collect::<Vec<_>>().join(",")
        ),
        other => other.to_json(),
    }
}

/// An update in pieces is interrupted by a graph write after it wrote
/// vectors; the next piece says to start again; the same update, started
/// again, is accepted and gives a full run's bytes.
#[test]
fn an_interrupted_update_starts_again_as_an_update() {
    let (mut g, mut r) = world(5, 120, 300);
    let call = "CALL embed.fastrp(space: 'f', dims: 8, iterations: 2, seed: 3)";
    q(&mut g, call);
    for _ in 0..30 {
        change(&mut g, &mut r);
    }
    let run = with(&up(call), "limit: 60");
    let mut res = q(&mut g, &run);
    let s = vector::space(&g, "f").unwrap();
    let before = vector::touched(&g, &s).put;
    while !done(&res) && vector::touched(&g, &s).put == before {
        res = q(&mut g, &cont(&run, &res));
    }
    assert!(!done(&res), "the update wrote in pieces");
    let ids = g.node_ids();
    g.set_node_prop(ids[7], "k", Value::Int(1)).unwrap();
    assert!(replaced(&q(&mut g, &cont(&run, &res))));
    let again = q(&mut g, &up(call));
    assert_eq!(
        slices::split(&again).unwrap().0[0][2],
        Value::from("update")
    );
    assert!(diff(
        &mut g,
        "CALL embed.fastrp(space: '{}', dims: 8, iterations: 2, seed: 3)",
        "f"
    )
    .is_empty());
    // And after a cancel.
    for _ in 0..10 {
        change(&mut g, &mut r);
    }
    let res = q(&mut g, &run);
    let mut res2 = res;
    while !done(&res2) && vector::touched(&g, &s).put == before {
        res2 = q(&mut g, &cont(&run, &res2));
    }
    q(&mut g, "CALL embed.cancel(space: 'f')");
    let again = q(&mut g, &up(call));
    assert_eq!(
        slices::split(&again).unwrap().0[0][2],
        Value::from("update")
    );
    assert!(diff(
        &mut g,
        "CALL embed.fastrp(space: '{}', dims: 8, iterations: 2, seed: 3)",
        "f"
    )
    .is_empty());
}

/// Someone else writing the target space between two updates still makes
/// the next update refuse.
#[test]
fn a_target_written_by_something_else_still_refuses_an_update() {
    let (mut g, mut r) = world(6, 40, 60);
    let call = "CALL embed.fastrp(space: 'f', dims: 4, iterations: 2)";
    q(&mut g, call);
    change(&mut g, &mut r);
    // An update cut short, then a put by someone else.
    let run = with(&up(call), "limit: 30");
    let mut res = q(&mut g, &run);
    while !done(&res) {
        let s = vector::space(&g, "f").unwrap();
        if vector::stats(&g, &s).changed > 0
            && res.message.as_deref().unwrap_or("").contains("layer 2")
        {
            break;
        }
        res = q(&mut g, &cont(&run, &res));
    }
    let some = g.node_ids()[0];
    put(&mut g, "f", some, vec![1.0, 0.0, 0.0, 0.0]);
    let e = match query::execute(&mut g, &up(call)) {
        Ok(r) => panic!("accepted: {:?}", r.message),
        Err(e) => e.to_string(),
    };
    assert!(e.contains("written by something else"), "{e}");
}

/// Pool groups by exact value: two numbers share a group exactly when
/// they are the same number, whichever type carries it. Where the engine's
/// own equality is exact (below 2^53, and between values of one type) the
/// groups are the engine's; past 2^53 the engine compares an integer with
/// a float after rounding the integer, which is not transitive, and the
/// pool does not follow it.
#[test]
fn pool_groups_go_by_exact_value_at_the_edges() {
    let mut g = Graph::memory();
    for s in ["CREATE EXTENSION vector", "CREATE EXTENSION embed"] {
        q(&mut g, s);
    }
    q(&mut g, "CALL vector.create(space: 'src', dims: 2)");
    let two53 = 9_007_199_254_740_992i64;
    let values: Vec<Value> = vec![
        Value::Int(two53 + 1),
        Value::Float(two53 as f64),
        Value::Int(two53),
        Value::Int(10_000_000_000_000_001),
        Value::Float(1e16),
        Value::Int(10_000_000_000_000_000),
        Value::Int(i64::MAX),
        Value::Int(i64::MIN),
        Value::Float(-9_223_372_036_854_775_808.0),
        Value::Float(9_223_372_036_854_775_808.0),
        Value::Float(1_152_921_504_606_846_976.0),
        Value::Int(1_152_921_504_606_847_000),
        Value::Float(-0.0),
        Value::Int(0),
        Value::Float(0.1),
        Value::Float(f64::NAN),
        Value::Float(f64::NAN),
        Value::Float(f64::INFINITY),
        Value::Text("9007199254740992".into()),
        Value::List(vec![Value::Int(two53), Value::Float(0.5)]),
        Value::List(vec![Value::Float(two53 as f64), Value::Float(0.5)]),
        Value::List(vec![Value::Int(two53 + 1), Value::Float(0.5)]),
    ];
    let mut ids = Vec::new();
    for v in &values {
        let id = g
            .add_node(&["A".into()], vec![("k".into(), v.clone())])
            .unwrap();
        put(&mut g, "src", id, vec![1.0, ids.len() as f64]);
        ids.push(id);
    }
    q(
        &mut g,
        "CALL embed.pool(space: 'po', from: 'src', by: 'property', key: 'k')",
    );
    // The expected groups by exact value, as members' indexes.
    let same = |a: &Value, b: &Value| -> bool {
        fn num(v: &Value) -> Option<(bool, i128, f64)> {
            match v {
                Value::Int(i) => Some((true, *i as i128, *i as f64)),
                Value::Float(f) if f.fract() == 0.0 && f.abs() < 1.8e19 => {
                    Some((true, *f as i128, *f))
                }
                Value::Float(f) => Some((false, 0, *f)),
                _ => None,
            }
        }
        fn eq(a: &Value, b: &Value) -> bool {
            match (a, b) {
                (Value::List(x), Value::List(y)) => {
                    x.len() == y.len() && x.iter().zip(y).all(|(p, q)| eq(p, q))
                }
                _ => match (num(a), num(b)) {
                    (Some((true, x, _)), Some((true, y, _))) => x == y,
                    (Some((false, _, x)), Some((false, _, y))) => {
                        x == y || (x.is_nan() && y.is_nan())
                    }
                    (None, None) => a == b,
                    _ => false,
                },
            }
        }
        eq(a, b)
    };
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for i in 0..values.len() {
        match groups
            .iter_mut()
            .find(|grp| same(&values[grp[0]], &values[i]))
        {
            Some(grp) => grp.push(i),
            None => groups.push(vec![i]),
        }
    }
    let keys = vectors(&g, "po");
    assert_eq!(
        keys.len(),
        groups.len(),
        "{:?}",
        keys.keys()
            .map(|k| String::from_utf8_lossy(k).into_owned())
            .collect::<Vec<_>>()
    );
    // Each expected group's members have one key, which no other group has.
    let s = vector::space(&g, "po").unwrap();
    let src = vector::space(&g, "src").unwrap();
    for grp in &groups {
        let mut sum = [0.0f64; 2];
        for &i in grp {
            let (v, _) = vector::get(&g, &src, &Target::Id(ids[i])).unwrap();
            let n = ((v[0] as f64).powi(2) + (v[1] as f64).powi(2)).sqrt();
            sum[0] += v[0] as f64 / n;
            sum[1] += v[1] as f64 / n;
        }
        let want: Vec<u32> = sum
            .iter()
            .map(|x| ((x / grp.len() as f64) as f32).to_bits())
            .collect();
        assert!(
            keys.values().any(|v| *v == want),
            "group {grp:?} of {:?}",
            grp.iter().map(|&i| &values[i]).collect::<Vec<_>>()
        );
    }
    let _ = s;
    // The two cases the review found: 2^53 + 1 alone, 2^53 as integer and
    // as float together; 10^16 + 1 apart from 10^16.
    for (key, n) in [
        (format!("k={}", two53 + 1), 1),
        (format!("k={two53}"), 2),
        ("k=10000000000000001".to_string(), 1),
        ("k=10000000000000000".to_string(), 2),
        ("k=NaN".to_string(), 2),
    ] {
        assert!(keys.contains_key(key.as_bytes()), "{key}");
        let _ = n;
    }
}

/// Tombstones: a space nothing can be derived from (keys, edges) keeps
/// none under any churn; a space of nodes keeps at most one a node of the
/// graph; both are counted in the space's `bytes` and `tombstones`, and
/// `check.run` agrees with the counts.
#[test]
fn tombstones_exist_only_where_they_can_be_read_and_are_counted() {
    let mut g = Graph::memory();
    for s in [
        "CREATE EXTENSION changes",
        "CREATE EXTENSION vector",
        "CREATE EXTENSION embed",
        "CREATE EXTENSION check",
    ] {
        q(&mut g, s);
    }
    q(&mut g, "CALL vector.create(space: 'src', dims: 2)");
    let mut r = Rng(7);
    let rp = "CALL embed.pool(space: 'rp', from: 'src', by: 'radius', radius: 1, labels: ['C'])";
    let pp = "CALL embed.pool(space: 'pp', from: 'src', by: 'property', key: 'shift')";
    let pr = "CALL embed.propagate(space: 'pr', from: 'src', hops: 1, labels: ['C'])";
    let hub = g.add_node(&["A".into()], vec![]).unwrap();
    put(&mut g, "src", hub, vec![1.0, 0.5]);
    for c in [rp, pp, pr] {
        q(&mut g, c);
    }
    let tombs = |g: &Graph, space: &str| -> u64 {
        let s = vector::space(g, space).unwrap();
        vector::removed_after(g, &s, None, usize::MAX).len() as u64
    };
    for round in 0..30 {
        let mut made = Vec::new();
        for _ in 0..10 {
            let c = g
                .add_node(&["C".into()], vec![("shift".into(), Value::Int(round))])
                .unwrap();
            g.add_edge(c, hub, "X", vec![]).unwrap();
            put(&mut g, "src", c, vec![r.unit(), r.unit()]);
            made.push(c);
        }
        for c in [rp, pp, pr] {
            q(&mut g, &up(c));
        }
        // Half lose their source vector (tombstones in src and in pr),
        // half are deleted (no tombstones kept for them).
        for (i, c) in made.iter().enumerate() {
            if i % 2 == 0 {
                q(
                    &mut g,
                    &format!("CALL vector.delete(space: 'src', ids: [{c}])"),
                );
            } else {
                g.delete_node(*c).unwrap();
            }
        }
        for c in [rp, pp, pr] {
            q(&mut g, &up(c));
        }
    }
    assert_eq!(tombs(&g, "rp"), 0);
    assert_eq!(tombs(&g, "pp"), 0);
    let nodes = g.node_count() as u64;
    for sp in ["src", "pr"] {
        let t = tombs(&g, sp);
        assert!(t <= nodes, "{sp}: {t} tombstones for {nodes} nodes");
    }
    assert!(tombs(&g, "src") > 0);
    // Reported where a space's size is: `tombstones`, and in `bytes`.
    let spaces = q(&mut g, "CALL vector.spaces()");
    let col = |n: &str| spaces.columns.iter().position(|c| c == n).unwrap();
    for row in &spaces.rows[..spaces.rows.len() - 1] {
        let name = row[0].to_string();
        let held = tombs(&g, &name) as i64;
        assert_eq!(row[col("tombstones")].as_i64(), Some(held), "{name}");
        if name == "src" {
            let vs = row[col("vectors")].as_i64().unwrap();
            let bytes = row[col("bytes")].as_i64().unwrap();
            let per = vector::space(&g, "src").unwrap().bytes_per_vector(8, 0) as i64;
            // A tombstone: the namespace and its key (tag, space, id), and
            // its 8-byte position.
            let tomb = ("vector".len() + 1 + 1 + 4 + 8 + 8) as i64;
            assert_eq!(bytes, vs * per + held * tomb, "src counts everything");
        }
    }
    let c = q(&mut g, "CALL check.run(checks: ['derived'])");
    let faults: Vec<_> = c
        .rows
        .iter()
        .filter(|row| row[1] == Value::from("fault"))
        .collect();
    assert!(faults.is_empty(), "{faults:?}");
    for (n, call) in [("rp", rp), ("pp", pp), ("pr", pr)] {
        assert!(
            diff(&mut g, &call.replace(&format!("'{n}'"), "'{}'"), n).is_empty(),
            "{n}"
        );
    }
}

/// A space dropped, however, leaves none of this extension's records once
/// the next embed call has run, whether or not a space of its name is made
/// again; `check.run` names them until then.
#[test]
fn a_dropped_space_leaves_nothing() {
    for remake in [false, true] {
        let (mut g, _) = world(4, 30, 40);
        q(&mut g, "CREATE EXTENSION check");
        let p = "CALL embed.pool(space: 'po', from: 'src', by: 'property', key: 'k')";
        q(&mut g, p);
        for id in g.node_ids().into_iter().take(10) {
            g.set_node_prop(id, "k", Value::Int(9)).unwrap();
        }
        // An update cut short: unfinished and touched records too.
        let c = with(&up(p), "limit: 3");
        assert!(!done(&q(&mut g, &c)));
        q(&mut g, "CALL vector.drop(space: 'po')");
        if remake {
            q(&mut g, "CALL vector.create(space: 'po', dims: 4)");
        }
        let check = q(&mut g, "CALL check.run(checks: ['derived'])");
        let named = check
            .rows
            .iter()
            .filter(|row| row.get(2) == Some(&Value::from("embed.orphan")))
            .count();
        assert!(named > 30, "check names the leftovers: {named}");
        // The next embed call, on another space.
        q(
            &mut g,
            "CALL embed.fastrp(space: 'other', dims: 4, iterations: 1)",
        );
        let mut left = Vec::new();
        g.ext_scan("embed", b"", &mut |k, _| {
            left.push(k[0] as char);
            true
        });
        let other = vector::space(&g, "other").unwrap();
        assert_eq!(
            left,
            vec!['d'],
            "remake {remake}: only the other space's last run"
        );
        let _ = other;
        let check = q(&mut g, "CALL check.run(checks: ['derived'])");
        assert!(!check
            .rows
            .iter()
            .any(|row| row.get(2) == Some(&Value::from("embed.orphan"))));
    }
}

/// A call that fails before it writes anything to its run's scratch (a
/// bad argument, a refusal, or a failure at its very first write) costs
/// nothing: the run carries on from the same cursor.
#[test]
fn a_call_that_fails_before_writing_costs_nothing() {
    let (mut g, _) = world(8, 60, 120);
    let call = "CALL embed.fastrp(space: 'f', dims: 4, iterations: 3, limit: 25)";
    let a = q(&mut g, call);
    let b = q(&mut g, &cont(call, &a));
    // A bad argument, then a failure at the first write of the next call.
    assert!(query::execute(&mut g, &with(&cont(call, &b), "otherwise: 'maybe'")).is_err());
    fail_write_after(Some(1));
    assert!(query::execute(&mut g, &cont(call, &b)).is_err());
    fail_write_after(None);
    let c = q(&mut g, &cont(call, &b));
    assert!(end(&c).answered(), "{:?}", c.message);
    let mut r = c;
    while !done(&r) {
        r = q(&mut g, &cont(call, &r));
    }
    assert!(diff(
        &mut g,
        "CALL embed.fastrp(space: '{}', dims: 4, iterations: 3)",
        "f"
    )
    .is_empty());
}

/// Tombstones are kept, as the vectors around them are, by an image, a
/// replica and crash recovery: a space derived from the copy brought up to
/// date there is a full run's bytes.
#[test]
fn tombstones_survive_an_image_a_replica_and_recovery() {
    let path = {
        let mut p = std::env::temp_dir();
        p.push(format!("glider-embed-tomb-{}.db", std::process::id()));
        p
    };
    let clean = |p: &std::path::Path| {
        let _ = std::fs::remove_file(p);
        let _ = std::fs::remove_file(glider::store::lock_path(p));
        for suffix in ["-wal", "-data", "-tmp", "-hot"] {
            let mut d = p.as_os_str().to_os_string();
            d.push(suffix);
            let _ = std::fs::remove_dir_all(std::path::PathBuf::from(&d));
            let _ = std::fs::remove_file(std::path::PathBuf::from(&d));
        }
    };
    clean(&path);
    let keyspace = |g: &Graph| {
        let mut out = Vec::new();
        g.ext_scan("vector", b"", &mut |k, v| {
            out.push((k.to_vec(), v.to_vec()));
            true
        });
        out
    };
    let p = "CALL embed.propagate(space: '{}', from: 'src', hops: 2)";
    let live;
    {
        let mut f = Graph::open(&path, glider::store::Sync::Always).unwrap();
        f.set_checkpoint_bytes(u64::MAX);
        for s in [
            "CREATE EXTENSION changes",
            "CREATE EXTENSION vector",
            "CREATE EXTENSION embed",
        ] {
            q(&mut f, s);
        }
        q(&mut f, "CALL vector.create(space: 'src', dims: 2)");
        let mut ids = Vec::new();
        for i in 0..20 {
            ids.push(
                f.add_node(&["A".into()], vec![("i".into(), Value::Int(i))])
                    .unwrap(),
            );
        }
        for w in ids.windows(2) {
            f.add_edge(w[0], w[1], "X", vec![]).unwrap();
        }
        for (i, id) in ids.iter().enumerate() {
            put(&mut f, "src", *id, vec![1.0, i as f64]);
        }
        q(&mut f, &p.replace("{}", "P"));
        q(
            &mut f,
            &format!(
                "CALL vector.delete(space: 'src', ids: [{}, {}])",
                ids[3], ids[9]
            ),
        );
        live = keyspace(&f);
        assert!(live.iter().any(|(k, _)| k[0] == b'x'));
        std::mem::forget(f);
    }
    // Crash recovery.
    let mut f = Graph::open_forced(&path, glider::store::Sync::Always).unwrap();
    assert_eq!(keyspace(&f), live);
    f.checkpoint().unwrap();
    // An image of the file.
    let bytes = std::fs::read(&path).unwrap();
    let mut c = Graph::from_bytes(&bytes).unwrap();
    assert_eq!(keyspace(&c), live);
    q(&mut c, &up(&p.replace("{}", "P")));
    assert!(diff(&mut c, p, "P").is_empty());
    q(&mut f, &up(&p.replace("{}", "P")));
    assert!(diff(&mut f, p, "P").is_empty());
    drop(f);
    clean(&path);
    // A replica of base and log.
    let mut g = Graph::memory_with_page_size(1024, u64::MAX);
    g.enable_log(glider::storage::log::DEFAULT_LOG_CAP).unwrap();
    q(&mut g, "CREATE (:Before)");
    let snap = g.snapshot().unwrap();
    let mut parts: Vec<Vec<u8>> = Vec::new();
    snap.write_image(1 << 20, &mut |_, b| {
        parts.push(b);
        Ok(())
    })
    .unwrap();
    let from = snap.lsn();
    drop(snap);
    for s in [
        "CREATE EXTENSION changes",
        "CREATE EXTENSION vector",
        "CREATE EXTENSION embed",
    ] {
        q(&mut g, s);
    }
    q(&mut g, "CALL vector.create(space: 'src', dims: 2)");
    let mut ids = Vec::new();
    for i in 0..20 {
        ids.push(
            g.add_node(&["A".into()], vec![("i".into(), Value::Int(i))])
                .unwrap(),
        );
    }
    for w in ids.windows(2) {
        g.add_edge(w[0], w[1], "X", vec![]).unwrap();
    }
    for (i, id) in ids.iter().enumerate() {
        put(&mut g, "src", *id, vec![1.0, i as f64]);
    }
    q(&mut g, &p.replace("{}", "P"));
    q(
        &mut g,
        &format!("CALL vector.delete(space: 'src', ids: [{}])", ids[5]),
    );
    let (_, end_) = g.log_span().unwrap();
    let log = g.log_range(from, end_).unwrap();
    let refs: Vec<&[u8]> = parts.iter().map(|p| p.as_slice()).collect();
    let (mut m, _) = Graph::from_replica(&refs, &[(from, &log)], u64::MAX, 1 << 20).unwrap();
    assert_eq!(keyspace(&m), keyspace(&g));
    q(&mut m, &up(&p.replace("{}", "P")));
    assert!(diff(&mut m, p, "P").is_empty());
}
