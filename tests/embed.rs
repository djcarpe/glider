//! Vectors from structure (`embed`, docs/DERIVED.md): spaces that say what
//! made them; the same bits for the same database and arguments on both
//! tiers and every toolchain; within a stated tolerance for the same data
//! under other ids; updates from the change journal that give exactly what
//! a full run gives; runs in pieces that give exactly what one call gives;
//! and nothing written but vector spaces.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use glider::ext::slices;
use glider::ext::vector::{self, Target};
use glider::graph::Graph;
use glider::query::{self, QueryResult};
use glider::store::{Op, Sync};
use glider::types::Dir;
use glider::value::Value;

fn q(g: &mut Graph, src: &str) -> QueryResult {
    query::execute(g, src).unwrap_or_else(|e| panic!("{src}: {e}"))
}

fn err(g: &mut Graph, src: &str) -> String {
    match query::execute(g, src) {
        Ok(r) => panic!("{src} should fail, gave {:?}", r.message),
        Err(e) => e.to_string(),
    }
}

fn col(r: &QueryResult, name: &str) -> Value {
    let i = r
        .columns
        .iter()
        .position(|c| c == name)
        .unwrap_or_else(|| panic!("no column {name} in {:?}", r.columns));
    r.rows[0][i].clone()
}

fn temp(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("glider-embed-{}-{}.db", name, std::process::id()));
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
    fn pick(&mut self, v: &[u64]) -> Option<u64> {
        (!v.is_empty()).then(|| v[self.below(v.len() as u64) as usize])
    }
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    }
}

const LABELS: [&str; 3] = ["A", "B", "C"];
const TYPES: [&str; 3] = ["X", "Y", "Z"];

/// A random graph: nodes with a label and a unique `code`, edges of three
/// types.
fn random_graph(g: &mut Graph, r: &mut Rng, nodes: u64, edges: u64) {
    let mut ids = Vec::new();
    for i in 0..nodes {
        let l = LABELS[r.below(3) as usize];
        ids.push(
            g.add_node(
                &[l.into()],
                vec![
                    ("code".into(), Value::Text(format!("c{i}"))),
                    ("k".into(), Value::Int(r.below(4) as i64)),
                ],
            )
            .unwrap(),
        );
    }
    for _ in 0..edges {
        let (a, b) = (r.pick(&ids).unwrap(), r.pick(&ids).unwrap());
        g.add_edge(a, b, TYPES[r.below(3) as usize], vec![])
            .unwrap();
    }
}

fn setup(g: &mut Graph) {
    for s in [
        "CREATE EXTENSION changes",
        "CREATE EXTENSION vector",
        "CREATE EXTENSION embed",
    ] {
        q(g, s);
    }
}

/// A source space of 8-dimensional vectors for the nodes of labels A and B.
fn source(g: &mut Graph, r: &mut Rng) {
    q(
        g,
        "CALL vector.create(space: 'src', dims: 8, labels: ['A', 'B'], model: 'test-model', model_version: '1')",
    );
    let s = vector::space(g, "src").unwrap();
    let mut items = Vec::new();
    for id in g.node_ids() {
        let n = g.node(id).unwrap();
        let has = n
            .labels()
            .iter()
            .any(|&l| ["A", "B"].contains(&g.strings.name(l)));
        if has {
            items.push(vector::Item {
                target: Target::Id(id),
                vector: (0..8).map(|_| r.unit()).collect(),
                hash: None,
            });
        }
    }
    vector::put(g, &s, &items).unwrap();
}

/// Every vector a space holds, by target bytes.
fn vectors(g: &Graph, name: &str) -> BTreeMap<Vec<u8>, Vec<u32>> {
    let s = vector::space(g, name).unwrap_or_else(|| panic!("no space {name}"));
    let mut out = BTreeMap::new();
    let mut after: Option<Vec<u8>> = None;
    loop {
        let batch = vector::metas_after(g, &s, after.as_deref(), 1000);
        if batch.is_empty() {
            break;
        }
        for (t, _) in batch {
            let target = Target::from_bytes(s.of, &t).unwrap();
            let (v, _) = vector::get(g, &s, &target).unwrap();
            out.insert(t.clone(), v.iter().map(|x| x.to_bits()).collect());
            after = Some(t);
        }
    }
    out
}

/// What a result's end row says.
fn end(r: &QueryResult) -> slices::End {
    slices::split(r)
        .unwrap_or_else(|| panic!("no end row in {:?}", r.columns))
        .1
}

fn done(r: &QueryResult) -> bool {
    end(r).complete_()
}

/// Whether the result says the run must start again, as data.
fn start_again(r: &QueryResult) -> bool {
    let e = end(r);
    e.reason == Some(slices::Reason::Replaced) && r.columns == vec!["slice"]
}

/// The call that carries a run on from a result: the same call with the
/// end row's next as `after:`.
fn cont(call: &str, r: &QueryResult) -> String {
    match end(r).next {
        Some(Value::Text(t)) => format!("{}, after: '{t}')", call.trim_end_matches(')')),
        n => panic!("no next to carry on from: {n:?}"),
    }
}

/// Run a procedure to its end, `limit` records a call; returns the calls.
fn run_all(g: &mut Graph, call: &str, limit: Option<u64>) -> u64 {
    let src = match limit {
        Some(l) => format!("{}, limit: {l})", call.trim_end_matches(')')),
        None => call.to_string(),
    };
    let mut r = q(g, &src);
    for n in 1..100_000 {
        if done(&r) {
            return n;
        }
        assert!(end(&r).answered(), "{:?}", r.message);
        r = q(g, &cont(&src, &r));
    }
    panic!("{call} did not finish");
}

/// The procedures under test, each over the random graph's shape, as
/// calls naming a space `{}`.
fn jobs() -> Vec<(&'static str, String)> {
    vec![
        ("fastrp", "CALL embed.fastrp(space: '{}', dims: 16, iterations: 3, weights: [0.5, 1, 1], self_weight: 0.25, seed: 7, types: ['X', 'Y'], dir: 'both', labels: ['A', 'C'])".into()),
        ("fastrp out", "CALL embed.fastrp(space: '{}', dims: 8, iterations: 2, normalization: -0.5, seed: 3, dir: 'out', identity: ['code'])".into()),
        ("fastrp from", "CALL embed.fastrp(space: '{}', from: 'src', mix: 0.5, iterations: 2, start: 'labels', dir: 'in')".into()),
        ("propagate", "CALL embed.propagate(space: '{}', from: 'src', hops: 2, weights: [1, 0.5, 0.25], type_weights: [['X', 2.0]], types: ['X', 'Z'], labels: ['A', 'B', 'C'])".into()),
        ("pool radius", "CALL embed.pool(space: '{}', from: 'src', by: 'radius', radius: 2, labels: ['C'], types: ['X', 'Y'], dir: 'out')".into()),
        ("pool radius identity", "CALL embed.pool(space: '{}', from: 'src', by: 'radius', radius: 1, identity: ['code'], labels: ['A'])".into()),
        ("pool property", "CALL embed.pool(space: '{}', from: 'src', by: 'property', key: 'k')".into()),
        ("pool graph", "CALL embed.pool(space: '{}', from: 'src', by: 'graph', labels: ['A'])".into()),
        ("edges", "CALL embed.edges(space: '{}', from: 'src', op: 'mean', type_weight: 0.5, types: ['X', 'Y'])".into()),
        ("edges difference", "CALL embed.edges(space: '{}', from: 'src', op: 'difference', type_weight: 0, seed: 2)".into()),
    ]
}

fn named(call: &str, space: &str) -> String {
    call.replace("{}", space)
}

#[test]
fn every_procedure_writes_a_space_that_says_what_made_it() {
    let mut g = Graph::memory();
    let mut r = Rng(11);
    random_graph(&mut g, &mut r, 60, 120);
    setup(&mut g);
    source(&mut g, &mut r);
    for (i, (what, call)) in jobs().into_iter().enumerate() {
        let name = format!("s{i}");
        let res = q(&mut g, &named(&call, &name));
        assert!(done(&res), "{what}");
        assert_eq!(col(&res, "mode"), Value::from("full"), "{what}");
        let s = vector::space(&g, &name).unwrap();
        let alg = s.algorithm.clone().unwrap();
        let config = s.config.clone().unwrap();
        assert!(
            what.starts_with(&alg) || (alg == "edges" && what.starts_with("edges")),
            "{what}: {alg}"
        );
        assert!(
            config.contains(&format!("\"algorithm\":\"{alg}\"")),
            "{config}"
        );
        assert!(s.code.starts_with("embed-"), "{}", s.code);
        if call.contains("from:") {
            // The source is named with its model and when it was made.
            assert!(config.contains("\"space\":\"src\""), "{config}");
            assert!(config.contains("\"model\":\"test-model\""), "{config}");
        }
        match alg.as_str() {
            "fastrp" => {
                assert_eq!(s.follows, vector::Follows::Edges);
                assert!(s.normalized);
                for k in [
                    "iterations",
                    "weights",
                    "sparsity",
                    "seed",
                    "types",
                    "dir",
                    "normalization",
                    "self_weight",
                    "start",
                    "identity",
                    "mix",
                ] {
                    assert!(config.contains(&format!("\"{k}\":")), "{k} in {config}");
                }
            }
            "propagate" => {
                // In the source's dimensions, and named after its model, so
                // a query made by that model can search it.
                assert_eq!(s.dims, 8);
                assert_eq!(s.model.as_deref(), Some("test-model"));
                assert_eq!(s.model_version.as_deref(), Some("1"));
                assert_eq!(s.follows, vector::Follows::Edges);
            }
            "pool" => {
                assert_eq!(s.of, vector::Of::Key);
                assert_eq!(s.model.as_deref(), Some("test-model"));
            }
            "edges" => assert_eq!(s.of, vector::Of::Edge),
            _ => unreachable!(),
        }
        let vs = vectors(&g, &name);
        assert!(!vs.is_empty(), "{what}");
        let mut st = q(&mut g, &format!("CALL vector.complete(space: '{name}')"));
        assert_eq!(col(&st, "stale"), Value::Int(0), "{what}");
        st = q(&mut g, "CALL vector.spaces()");
        assert!(!st.rows.is_empty());
    }
    // Keys a caller can predict.
    let keys: Vec<String> = vectors(&g, "s4")
        .keys()
        .map(|k| String::from_utf8(k.clone()).unwrap())
        .collect();
    assert!(keys.iter().all(|k| k.starts_with("around:")), "{keys:?}");
    let keys: Vec<String> = vectors(&g, "s5")
        .keys()
        .map(|k| String::from_utf8(k.clone()).unwrap())
        .collect();
    assert!(keys.iter().all(|k| k.starts_with("around:c")), "{keys:?}");
    let keys: Vec<String> = vectors(&g, "s6")
        .keys()
        .map(|k| String::from_utf8(k.clone()).unwrap())
        .collect();
    assert_eq!(keys, vec!["k=0", "k=1", "k=2", "k=3"]);
    assert_eq!(
        vectors(&g, "s7").keys().cloned().collect::<Vec<_>>(),
        vec![b"graph".to_vec()]
    );
    // fastrp vectors are unit length, one per selected node.
    let s = vector::space(&g, "s0").unwrap();
    let mut want = 0;
    for id in g.node_ids() {
        let n = g.node(id).unwrap();
        let sel = n
            .labels()
            .iter()
            .any(|&l| ["A", "C"].contains(&g.strings.name(l)));
        let got = vector::get(&g, &s, &Target::Id(id));
        assert_eq!(got.is_some(), sel);
        if let Some((v, _)) = got {
            want += 1;
            let n: f64 = v.iter().map(|x| (*x as f64) * (*x as f64)).sum::<f64>();
            assert!((n - 1.0).abs() < 1e-5, "{n}");
        }
    }
    assert_eq!(vector::stats(&g, &s).count, want);
}

#[test]
fn fastrp_averages_neighbours_so_nodes_with_the_same_neighbours_get_the_same_vector() {
    let mut g = Graph::memory();
    setup(&mut g);
    // Two leaves on one hub; a third leaf on another hub.
    q(&mut g, "CREATE (h:H {n: 'h'}), (a:L {n: 'a'}), (b:L {n: 'b'}), (h2:H {n: 'h2'}), (c:L {n: 'c'}), (a)-[:E]->(h), (b)-[:E]->(h), (c)-[:E]->(h2)");
    q(
        &mut g,
        "CALL embed.fastrp(space: 'f', dims: 32, iterations: 2, seed: 1)",
    );
    let s = vector::space(&g, "f").unwrap();
    let v = |g: &Graph, n: &str| {
        let id = g
            .node_ids()
            .into_iter()
            .find(|&i| g.node_prop(i, "n") == Some(Value::from(n)))
            .unwrap();
        vector::get(g, &s, &Target::Id(id)).unwrap().0
    };
    assert_eq!(v(&g, "a"), v(&g, "b"));
    assert_ne!(v(&g, "a"), v(&g, "c"));
    // Starting from labels, structure alone decides.
    q(
        &mut g,
        "CALL embed.fastrp(space: 'l', dims: 32, iterations: 2, seed: 1, start: 'labels')",
    );
    let s = vector::space(&g, "l").unwrap();
    let v = |g: &Graph, n: &str| {
        let id = g
            .node_ids()
            .into_iter()
            .find(|&i| g.node_prop(i, "n") == Some(Value::from(n)))
            .unwrap();
        vector::get(g, &s, &Target::Id(id)).unwrap().0
    };
    // (A mean does not count: a's hub has two leaves and c's one, and
    // two hops out they look the same.)
    assert_eq!(v(&g, "a"), v(&g, "c"));
    assert_ne!(v(&g, "a"), v(&g, "h"));
    // A self weight of 1 and no layers weighted is the node's own start.
    q(&mut g, "CALL embed.fastrp(space: 'z', dims: 32, iterations: 1, weights: [0], self_weight: 1, seed: 1)");
    let s = vector::space(&g, "z").unwrap();
    let all: Vec<Vec<f32>> = g
        .node_ids()
        .into_iter()
        .map(|i| vector::get(&g, &s, &Target::Id(i)).unwrap().0)
        .collect();
    for i in 0..all.len() {
        for j in 0..i {
            assert_ne!(all[i], all[j]);
        }
    }
}

#[test]
fn the_same_database_arguments_and_seed_give_the_same_bytes_on_both_tiers() {
    let mut r = Rng(5);
    let mut mem = Graph::memory();
    random_graph(&mut mem, &mut r, 80, 200);
    let path = temp("tiers");
    let mut file = Graph::open(&path, Sync::Off).unwrap();
    // The same history in the file.
    let dump = query::export_jsonl(&mem);
    query::import_jsonl(&mut file, &dump).unwrap();
    assert_eq!(mem.node_ids(), file.node_ids());
    for g in [&mut mem, &mut file] {
        setup(g);
        let mut r = Rng(9);
        source(g, &mut r);
        for (i, (_, call)) in jobs().into_iter().enumerate() {
            q(g, &named(&call, &format!("s{i}")));
        }
    }
    for i in 0..jobs().len() {
        let name = format!("s{i}");
        assert_eq!(vectors(&mem, &name), vectors(&file, &name), "{name}");
    }
    // And again in the same database: a second space with the same
    // arguments holds the same bytes.
    for (i, (_, call)) in jobs().into_iter().enumerate() {
        q(&mut mem, &named(&call, &format!("again{i}")));
        assert_eq!(
            vectors(&mem, &format!("s{i}")),
            vectors(&mem, &format!("again{i}"))
        );
    }
    drop(file);
    cleanup(&path);
}

/// A checksum of every vector of every procedure on a fixed graph: the
/// same on every toolchain (this test runs on stable and on 1.74).
#[test]
fn the_bytes_are_pinned_across_toolchains() {
    let mut g = Graph::memory();
    let mut r = Rng(42);
    random_graph(&mut g, &mut r, 50, 110);
    setup(&mut g);
    let mut r = Rng(43);
    source(&mut g, &mut r);
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for (i, (_, call)) in jobs().into_iter().enumerate() {
        let name = format!("s{i}");
        q(&mut g, &named(&call, &name));
        for (k, v) in vectors(&g, &name) {
            for b in k
                .iter()
                .copied()
                .chain(v.iter().flat_map(|x| x.to_le_bytes()))
            {
                h ^= b as u64;
                h = h.wrapping_mul(0x100_0000_01b3);
            }
        }
    }
    eprintln!("embed checksum {h:016x}");
    assert_eq!(h, PINNED, "the vectors changed: {h:016x}");
}

const PINNED: u64 = 0x4e84_4bee_0033_b026;

/// Random changes through every kind of write.
fn change(g: &mut Graph, r: &mut Rng) -> &'static str {
    let nodes = g.node_ids();
    let edges = g.edge_ids();
    let n = |r: &mut Rng| r.pick(&nodes).unwrap_or(1);
    let next_code = 10_000 + r.below(1_000_000);
    match r.below(17) {
        0 => {
            q(
                g,
                &format!(
                    "CREATE (a:A {{code: 'n{next_code}', k: {}}})-[:X]->(b:C {{code: 'm{next_code}', k: 1}})",
                    r.below(4)
                ),
            );
            "CREATE"
        }
        1 => {
            let (a, b) = (n(r), n(r));
            q(
                g,
                &format!(
                    "MATCH (a), (b) WHERE id(a) = {a} AND id(b) = {b} CREATE (a)-[:{}]->(b)",
                    TYPES[r.below(3) as usize]
                ),
            );
            "CREATE edge"
        }
        2 => {
            q(
                g,
                &format!("MATCH (n) WHERE id(n) = {} SET n.k = {}", n(r), r.below(4)),
            );
            "SET"
        }
        3 => {
            q(g, &format!("MATCH (n) WHERE id(n) = {} SET n:C", n(r)));
            "SET label"
        }
        4 => {
            q(g, &format!("MATCH (n:C) WHERE id(n) = {} REMOVE n:C", n(r)));
            "REMOVE label"
        }
        5 => {
            if let Some(e) = r.pick(&edges) {
                q(g, &format!("MATCH ()-[e]->() WHERE id(e) = {e} DELETE e"));
            }
            "DELETE edge"
        }
        6 => {
            q(
                g,
                &format!("MATCH (n) WHERE id(n) = {} DETACH DELETE n", n(r)),
            );
            "DETACH DELETE"
        }
        7 => {
            let a = n(r);
            match r.below(7) {
                0 => {
                    g.add_node(
                        &["B".into()],
                        vec![("code".into(), Value::Text(format!("p{next_code}")))],
                    )
                    .unwrap();
                }
                1 => {
                    let b = n(r);
                    if g.node(a).is_some() && g.node(b).is_some() {
                        g.add_edge(a, b, "Y", vec![]).unwrap();
                    }
                }
                2 => {
                    if g.node(a).is_some() {
                        g.set_node_prop(a, "k", Value::Int(r.below(4) as i64))
                            .unwrap();
                    }
                }
                3 => {
                    if g.node(a).is_some() {
                        g.add_label(a, "A").unwrap();
                    }
                }
                4 => {
                    if g.node(a).is_some() {
                        g.remove_label(a, "A").unwrap();
                    }
                }
                5 => {
                    if let Some(e) = r.pick(&edges) {
                        g.set_edge_prop(e, "w", Value::Int(1)).unwrap();
                    }
                }
                _ => {
                    g.delete_node(a).unwrap();
                }
            }
            "API"
        }
        8 => {
            g.begin().unwrap();
            let a = g
                .add_node(
                    &["C".into()],
                    vec![("code".into(), Value::Text(format!("q{next_code}")))],
                )
                .unwrap();
            let b = n(r);
            if g.node(b).is_some() {
                g.add_edge(b, a, "Z", vec![]).unwrap();
            }
            if let Some(e) = r.pick(&edges) {
                g.delete_edge(e).unwrap();
            }
            g.commit().unwrap();
            "begin block"
        }
        9 => {
            let p = |s: String| (s, Vec::new());
            query::execute_batch(
                g,
                &[
                    p(format!("CREATE (:B {{code: 'b{next_code}', k: 2}})-[:X]->(:A {{code: 'bb{next_code}', k: 3}})")),
                    p(format!("MATCH (n) WHERE id(n) = {} SET n.k = 0", n(r))),
                ],
            )
            .unwrap();
            "batch"
        }
        10 => {
            let jsonl = format!(
                "{{\"type\":\"node\",\"key\":\"a\",\"labels\":[\"A\"],\"props\":{{\"code\":\"j{next_code}\",\"k\":1}}}}\n\
                 {{\"type\":\"node\",\"key\":\"b\",\"labels\":[\"C\"],\"props\":{{\"code\":\"jj{next_code}\"}}}}\n\
                 {{\"type\":\"edge\",\"from\":\"a\",\"to\":\"b\",\"label\":\"Y\"}}\n"
            );
            query::import_jsonl(g, &jsonl).unwrap();
            "import_jsonl"
        }
        11 => {
            let next = g.node_ids().last().copied().unwrap_or(0) + 1;
            g.apply_op(Op::NodeAdd {
                id: next,
                labels: vec!["B".into()],
                props: vec![("code".into(), Value::Text(format!("o{next_code}")))],
            })
            .unwrap();
            if let Some(e) = r.pick(&edges) {
                if g.edge(e).is_some() {
                    g.apply_op(Op::EdgeAdd {
                        id: e,
                        from: next,
                        to: n(r).min(next),
                        etype: "X".into(),
                        props: vec![],
                    })
                    .unwrap();
                }
            }
            if r.below(2) == 0 {
                g.apply_op(Op::NodeDel { id: n(r) }).unwrap();
            }
            "apply_op"
        }
        12 | 13 => {
            // A source vector put again.
            let s = vector::space(g, "src").unwrap();
            let a = n(r);
            if g.node(a).is_some() {
                vector::put(
                    g,
                    &s,
                    &[vector::Item {
                        target: Target::Id(a),
                        vector: (0..8).map(|_| r.unit()).collect(),
                        hash: None,
                    }],
                )
                .unwrap();
            }
            "source put"
        }
        14 => {
            // Rolled back: leaves nothing.
            for src in [
                "BEGIN",
                "CREATE (:A {code: 'gone'})-[:X]->(:A {code: 'gone2'})",
                "ROLLBACK",
            ] {
                q(g, src);
            }
            "rollback"
        }
        15 => {
            q(g, "CREATE INDEX ON :A(k)");
            "index"
        }
        _ => {
            // A write that changes nothing.
            let a = n(r);
            if let Some(v) = g.node_prop(a, "k") {
                g.set_node_prop(a, "k", v).unwrap();
            }
            "no-op"
        }
    }
}

#[test]
fn an_update_gives_byte_for_byte_what_a_full_run_gives_after_random_changes() {
    let mut kinds = BTreeMap::new();
    for seed in [1u64, 2, 3, 4] {
        let mut g = Graph::memory();
        let mut r = Rng(0x9e37 + seed * 7919);
        random_graph(&mut g, &mut r, 50 + 10 * seed, 100 + 30 * seed);
        setup(&mut g);
        source(&mut g, &mut r);
        let jobs = jobs();
        for (i, (_, call)) in jobs.iter().enumerate() {
            q(&mut g, &named(call, &format!("t{i}")));
        }
        for round in 0..15 {
            for _ in 0..1 + r.below(4) {
                *kinds.entry(change(&mut g, &mut r)).or_insert(0) += 1;
            }
            for (i, (what, call)) in jobs.iter().enumerate() {
                let t = format!("t{i}");
                let limit = [None, Some(1), Some(5), Some(37)][r.below(4) as usize];
                let up = format!("{}, update: true)", named(call, &t).trim_end_matches(')'));
                run_all(&mut g, &up, limit);
                let reference = format!("ref{i}");
                q(&mut g, &named(call, &reference));
                let (got, want) = (vectors(&g, &t), vectors(&g, &reference));
                assert_eq!(
                    got.len(),
                    want.len(),
                    "seed {seed} round {round} {what}: {} vectors, a full run has {}",
                    got.len(),
                    want.len()
                );
                for (k, v) in &want {
                    assert_eq!(
                        got.get(k),
                        Some(v),
                        "seed {seed} round {round} {what}: target {k:?}"
                    );
                }
                q(&mut g, &format!("CALL vector.drop(space: '{reference}')"));
            }
        }
    }
    eprintln!("writes {kinds:?}");
    for k in [
        "CREATE",
        "CREATE edge",
        "SET",
        "SET label",
        "REMOVE label",
        "DELETE edge",
        "DETACH DELETE",
        "API",
        "begin block",
        "batch",
        "import_jsonl",
        "apply_op",
        "source put",
        "rollback",
        "index",
        "no-op",
    ] {
        assert!(kinds.contains_key(k), "no {k} in {kinds:?}");
    }
}

#[test]
fn an_update_recomputes_only_what_is_within_reach_of_the_change() {
    // A long path: a change at one end reaches `iterations` hops.
    let mut g = Graph::memory();
    let mut ids = Vec::new();
    for i in 0..200 {
        ids.push(
            g.add_node(&["P".into()], vec![("i".into(), Value::Int(i))])
                .unwrap(),
        );
    }
    for w in ids.windows(2) {
        g.add_edge(w[0], w[1], "N", vec![]).unwrap();
    }
    setup(&mut g);
    let call = "CALL embed.fastrp(space: 'p', dims: 8, iterations: 3, dir: 'both')";
    q(&mut g, call);
    q(&mut g, "CALL vector.complete(space: 'p')");
    g.set_node_prop(ids[100], "i", Value::Int(-1)).unwrap();
    // A property that the vectors do not depend on: the node is
    // recomputed and rewritten (its vector is current again), nothing
    // else is rewritten.
    let r = q(
        &mut g,
        "CALL embed.fastrp(space: 'p', dims: 8, iterations: 3, dir: 'both', update: true)",
    );
    assert_eq!(col(&r, "mode"), Value::from("update"));
    assert_eq!(col(&r, "recomputed"), Value::Int(7));
    assert_eq!(col(&r, "written"), Value::Int(1));
    let c = q(&mut g, "CALL vector.complete(space: 'p')");
    assert_eq!(col(&c, "complete"), Value::Bool(true));
    // An edge: its endpoints and everything within three hops of them.
    g.add_edge(ids[10], ids[11], "N", vec![]).unwrap();
    let r = q(
        &mut g,
        "CALL embed.fastrp(space: 'p', dims: 8, iterations: 3, dir: 'both', update: true)",
    );
    assert_eq!(col(&r, "affected"), Value::Int(8));
    assert_eq!(col(&r, "recomputed"), Value::Int(8));
    let before = vectors(&g, "p");
    q(&mut g, &call.replace("'p'", "'p2'"));
    assert_eq!(before, vectors(&g, "p2"));
    // Nothing changed: nothing recomputed.
    let r = q(
        &mut g,
        "CALL embed.fastrp(space: 'p', dims: 8, iterations: 3, dir: 'both', update: true)",
    );
    assert_eq!(col(&r, "recomputed"), Value::Int(0));
}

#[test]
fn when_the_journal_cannot_answer_an_update_says_so_and_refuses_or_runs_whole() {
    let mut g = Graph::memory();
    let mut r = Rng(3);
    random_graph(&mut g, &mut r, 30, 60);
    q(&mut g, "CREATE EXTENSION vector");
    q(&mut g, "CREATE EXTENSION embed");
    let call = "CALL embed.fastrp(space: 'f', dims: 8, iterations: 2)";
    let up = "CALL embed.fastrp(space: 'f', dims: 8, iterations: 2, update: true)";
    // No space yet.
    let e = err(&mut g, up);
    assert!(e.contains("cannot bring space 'f' up to date"), "{e}");
    q(&mut g, call);
    // No journal.
    let e = err(&mut g, up);
    assert!(e.contains("change journal cannot answer"), "{e}");
    let res = q(
        &mut g,
        &up.replace("update: true", "update: true, otherwise: 'full'"),
    );
    assert_eq!(col(&res, "mode"), Value::from("full"));
    assert!(col(&res, "why").to_string().contains("change journal"));
    // With a journal installed after the last run, it still cannot.
    q(&mut g, "CREATE EXTENSION changes");
    let e = err(&mut g, up);
    assert!(e.contains("change journal cannot answer"), "{e}");
    q(&mut g, call);
    let res = q(&mut g, up);
    assert_eq!(col(&res, "mode"), Value::from("update"));
    // CLEAR raises the journal's floor.
    q(&mut g, "CLEAR");
    let e = err(&mut g, up);
    assert!(e.contains("cannot bring"), "{e}");
    // Another definition under the name.
    random_graph(&mut g, &mut r, 10, 10);
    q(&mut g, call);
    let e = err(
        &mut g,
        "CALL embed.fastrp(space: 'f', dims: 8, iterations: 3)",
    );
    assert!(e.contains("another definition"), "{e}");
    // A source that lost a vector the journal does not see.
    let mut r = Rng(4);
    source(&mut g, &mut r);
    let p = "CALL embed.propagate(space: 'pr', from: 'src', hops: 1)";
    q(&mut g, p);
    let some = g.nodes_with_label("A")[0];
    q(
        &mut g,
        &format!("CALL vector.delete(space: 'src', ids: [{some}])"),
    );
    // A vector removed from the source leaves a tombstone the update
    // finds: it is a full run's bytes.
    q(
        &mut g,
        &format!("{}, update: true)", p.trim_end_matches(')')),
    );
    q(&mut g, &p.replace("'pr'", "'pr_full'"));
    assert_eq!(vectors(&g, "pr"), vectors(&g, "pr_full"));
    // Someone else wrote the target space.
    q(&mut g, p);
    let s = vector::space(&g, "pr").unwrap();
    vector::put(
        &mut g,
        &s,
        &[vector::Item {
            target: Target::Id(some),
            vector: vec![1.0; 8],
            hash: None,
        }],
    )
    .unwrap();
    let e = err(
        &mut g,
        &format!("{}, update: true)", p.trim_end_matches(')')),
    );
    assert!(e.contains("written by something else"), "{e}");
}

#[test]
fn a_run_in_pieces_gives_exactly_what_one_call_gives() {
    let mut g = Graph::memory();
    let mut r = Rng(77);
    random_graph(&mut g, &mut r, 70, 160);
    setup(&mut g);
    source(&mut g, &mut r);
    for (i, (what, call)) in jobs().into_iter().enumerate() {
        let whole = format!("w{i}");
        assert_eq!(run_all(&mut g, &named(&call, &whole), None), 1);
        for limit in [1u64, 2, 7, 50] {
            let part = format!("p{i}_{limit}");
            let calls = run_all(&mut g, &named(&call, &part), Some(limit));
            if limit == 1 {
                assert!(calls > 20, "{what}: {calls}");
            }
            assert_eq!(
                vectors(&g, &whole),
                vectors(&g, &part),
                "{what} in slices of {limit}"
            );
            q(&mut g, &format!("CALL vector.drop(space: '{part}')"));
        }
    }
    // The run's records are gone when it is done.
    let mut left = 0;
    g.ext_scan("embed", b"", &mut |k, _| {
        if !matches!(k[0], b'd' | b'm' | b'M') {
            left += 1;
        }
        true
    });
    assert_eq!(left, 0);
}

#[test]
fn between_pieces_other_statements_run_and_a_change_makes_the_run_start_again() {
    let mut g = Graph::memory();
    let mut r = Rng(8);
    random_graph(&mut g, &mut r, 60, 140);
    setup(&mut g);
    let call = "CALL embed.fastrp(space: 'f', dims: 8, iterations: 3, limit: 10)";
    let first = q(&mut g, call);
    assert!(!done(&first));
    assert!(first.message.clone().unwrap().contains("layer 1"));
    // Reads and writes that touch no node or edge: the run carries on.
    q(&mut g, "MATCH (n) RETURN count(n)");
    q(&mut g, "CREATE INDEX ON :A(code)");
    q(&mut g, "CALL vector.create(space: 'other', dims: 2)");
    let r2 = q(&mut g, &cont(call, &first));
    assert!(!done(&r2));
    // The space says it is not known to be current meanwhile.
    let sp = q(
        &mut g,
        "CALL vector.search(space: 'f', vector: [1,0,0,0,0,0,0,0], top: 1)",
    );
    assert!(sp.message.unwrap().contains("space current: unknown"));
    // The cursor is sealed to its question: with other arguments it is
    // refused as misuse, and a bare one is not a cursor.
    let other = cont("CALL embed.fastrp(space: 'f', dims: 8, iterations: 2)", &r2);
    let e = err(&mut g, &other);
    assert!(e.contains("another question"), "{e}");
    let e = err(
        &mut g,
        "CALL embed.fastrp(space: 'f', dims: 8, iterations: 3, after: 7)",
    );
    assert!(e.contains("not a cursor"), "{e}");
    let runs = q(&mut g, "CALL embed.runs()");
    assert_eq!(runs.rows.len(), 1);
    // A change to the graph: the next call says the run must start again,
    // as data, and writes nothing.
    let some = g.node_ids()[3];
    g.set_node_prop(some, "k", Value::Int(99)).unwrap();
    let before = g.revision();
    let r3 = q(&mut g, &cont(call, &r2));
    assert!(start_again(&r3), "{:?}", r3.message);
    assert_eq!(g.revision(), before);
    // Inside a block, saying so costs the block nothing.
    for s in ["BEGIN", &cont(call, &r2), "COMMIT"] {
        q(&mut g, s);
    }
    // A call without after: starts it again; carried to its end it is a
    // full run of the graph as it is now.
    run_all(&mut g, call, None);
    q(
        &mut g,
        "CALL embed.fastrp(space: 'g', dims: 8, iterations: 3)",
    );
    assert_eq!(vectors(&g, "f"), vectors(&g, "g"));
    // The cursor of a run that finished, or was replaced, starts nothing.
    let a = q(&mut g, call);
    let b = q(&mut g, call);
    assert!(start_again(&q(&mut g, &cont(call, &a))));
    assert!(!done(&q(&mut g, &cont(call, &b))));
    // Without the journal, any write between pieces makes it start again.
    let mut h = Graph::memory();
    random_graph(&mut h, &mut r, 30, 60);
    q(&mut h, "CREATE EXTENSION vector");
    q(&mut h, "CREATE EXTENSION embed");
    let f = q(&mut h, call);
    q(&mut h, "CREATE INDEX ON :A(code)");
    assert!(start_again(&q(&mut h, &cont(call, &f))));
    // cancel forgets it.
    q(&mut h, "CALL embed.cancel(space: 'f')");
    assert!(q(&mut h, "CALL embed.runs()").rows.is_empty());
    run_all(&mut h, call, None);
    // restart: is not an argument any more.
    let e = err(
        &mut h,
        "CALL embed.fastrp(space: 'f', dims: 8, iterations: 3, restart: true)",
    );
    assert!(e.contains("restart"), "{e}");
}

#[test]
fn a_run_inside_a_transaction_block_rolls_back_with_it() {
    let mut g = Graph::memory();
    let mut r = Rng(12);
    random_graph(&mut g, &mut r, 30, 60);
    setup(&mut g);
    let before: Vec<(Vec<u8>, Vec<u8>)> = {
        let mut v = Vec::new();
        for ns in ["embed", "vector"] {
            g.ext_scan(ns, b"", &mut |k, val| {
                v.push((k.to_vec(), val.to_vec()));
                true
            });
        }
        v
    };
    for s in [
        "BEGIN",
        "CALL embed.fastrp(space: 'f', dims: 8, iterations: 2, limit: 5)",
        "CALL embed.fastrp(space: 'f', dims: 8, iterations: 2, limit: 5)",
        "ROLLBACK",
    ] {
        q(&mut g, s);
    }
    let after: Vec<(Vec<u8>, Vec<u8>)> = {
        let mut v = Vec::new();
        for ns in ["embed", "vector"] {
            g.ext_scan(ns, b"", &mut |k, val| {
                v.push((k.to_vec(), val.to_vec()));
                true
            });
        }
        v
    };
    assert_eq!(before, after);
}

/// The same data under other node ids: built in another order.
fn shuffled_copy(g: &Graph, r: &mut Rng) -> Graph {
    let mut ids = g.node_ids();
    for i in (1..ids.len()).rev() {
        let j = r.below(i as u64 + 1) as usize;
        ids.swap(i, j);
    }
    let mut h = Graph::memory();
    // Some padding so no id coincides.
    for _ in 0..7 {
        let p = h.add_node(&["Pad".into()], vec![]).unwrap();
        h.delete_node(p).unwrap();
    }
    let mut map = BTreeMap::new();
    for &id in &ids {
        let n = g.node(id).unwrap();
        let labels: Vec<String> = n
            .labels()
            .iter()
            .map(|&l| g.strings.name(l).to_string())
            .collect();
        let props: Vec<(String, Value)> = n
            .props()
            .iter()
            .map(|(k, v)| (g.strings.name(*k).to_string(), v.clone()))
            .collect();
        map.insert(id, h.add_node(&labels, props).unwrap());
    }
    let mut edges = g.edge_ids();
    for i in (1..edges.len()).rev() {
        let j = r.below(i as u64 + 1) as usize;
        edges.swap(i, j);
    }
    for e in edges {
        let e = g.edge(e).unwrap();
        h.add_edge(map[&e.from], map[&e.to], g.strings.name(e.etype), vec![])
            .unwrap();
    }
    h
}

#[test]
fn with_identity_the_same_data_under_other_ids_gives_the_same_vectors_within_tolerance() {
    let mut g = Graph::memory();
    let mut r = Rng(21);
    random_graph(&mut g, &mut r, 120, 300);
    let mut h = shuffled_copy(&g, &mut r);
    let code = |g: &Graph, id: u64| g.node_prop(id, "code").unwrap().to_string();
    for db in [&mut g, &mut h] {
        setup(db);
        q(db, "CALL embed.fastrp(space: 'f', dims: 32, iterations: 3, seed: 5, identity: ['code'], types: ['X', 'Y'])");
        q(
            db,
            "CALL embed.fastrp(space: 'l', dims: 32, iterations: 3, seed: 5, start: 'labels')",
        );
    }
    // Tolerance: 1e-6 an element (sums of the same terms in another order,
    // rounded to 32 bits at each layer).
    const TOL: f64 = 1e-6;
    for space in ["f", "l"] {
        let (sg, sh) = (
            vector::space(&g, space).unwrap(),
            vector::space(&h, space).unwrap(),
        );
        let by_code = |db: &Graph, s: &vector::Space| -> BTreeMap<String, (u64, Vec<f32>)> {
            db.node_ids()
                .into_iter()
                .map(|id| {
                    (
                        code(db, id),
                        (id, vector::get(db, s, &Target::Id(id)).unwrap().0),
                    )
                })
                .collect()
        };
        let (a, b) = (by_code(&g, &sg), by_code(&h, &sh));
        assert_eq!(a.len(), b.len());
        let mut worst = 0.0f64;
        for (c, (_, va)) in &a {
            let vb = &b[c].1;
            for (x, y) in va.iter().zip(vb) {
                worst = worst.max((*x as f64 - *y as f64).abs());
            }
        }
        eprintln!("space {space}: largest difference {worst:e}");
        assert!(worst <= TOL, "{worst}");
        // The same nearest neighbours, named by code.
        for (c, (id, _)) in a.iter().take(40) {
            let near = |db: &mut Graph, id: u64| -> Vec<String> {
                let r = q(
                    db,
                    &format!("CALL vector.similar(space: '{space}', id: {id}, top: 5)"),
                );
                r.rows[..r.rows.len() - 1]
                    .iter()
                    .map(|row| code(db, row[0].as_i64().unwrap() as u64))
                    .collect()
            };
            let na = near(&mut g, *id);
            let nb = near(&mut h, b[c].0);
            assert_eq!(na, nb, "neighbours of {c}");
        }
    }
}

#[test]
fn nothing_is_written_but_vector_spaces_and_deleted_nodes_take_their_vectors() {
    let mut g = Graph::memory();
    let mut r = Rng(31);
    random_graph(&mut g, &mut r, 40, 90);
    setup(&mut g);
    source(&mut g, &mut r);
    let graph_before = query::export_jsonl(&g);
    let (nodes, edges) = (g.node_count(), g.edge_count());
    for (i, (_, call)) in jobs().into_iter().enumerate() {
        q(&mut g, &named(&call, &format!("s{i}")));
        q(
            &mut g,
            &format!(
                "{}, update: true)",
                named(&call, &format!("s{i}")).trim_end_matches(')')
            ),
        );
    }
    assert_eq!(query::export_jsonl(&g), graph_before);
    assert_eq!((g.node_count(), g.edge_count()), (nodes, edges));
    // A deleted node's vectors and its edges' vectors go with it.
    let victim = g
        .node_ids()
        .into_iter()
        .find(|&id| {
            g.degree(id, Dir::Both) > 0
                && g.node(id)
                    .unwrap()
                    .labels()
                    .iter()
                    .any(|&l| g.strings.name(l) == "A")
        })
        .unwrap();
    let its_edges: Vec<u64> = g
        .neighbors(victim, Dir::Both, None)
        .iter()
        .map(|a| a.edge)
        .collect();
    q(
        &mut g,
        &format!("MATCH (n) WHERE id(n) = {victim} DETACH DELETE n"),
    );
    for name in ["s0", "s1", "s2", "s3"] {
        let s = vector::space(&g, name).unwrap();
        assert!(vector::get(&g, &s, &Target::Id(victim)).is_none(), "{name}");
    }
    for name in ["s8", "s9"] {
        let s = vector::space(&g, name).unwrap();
        for e in &its_edges {
            assert!(vector::get(&g, &s, &Target::Id(*e)).is_none(), "{name}");
        }
    }
    // `check.run` finds nothing in the spaces embed wrote.
    q(&mut g, "CREATE EXTENSION check");
    let c = q(&mut g, "CALL check.run(checks: ['derived'])");
    let faults: Vec<_> = c
        .rows
        .iter()
        .filter(|row| row[1] == Value::from("fault"))
        .collect();
    assert!(faults.is_empty(), "{faults:?}");
}

#[test]
fn confirm_refuses_an_id_given_twice() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION vector");
    let id = g.add_node(&["A".into()], vec![]).unwrap();
    q(&mut g, "CALL vector.create(space: 't', dims: 2)");
    q(
        &mut g,
        &format!("CALL vector.put(space: 't', ids: [{id}], vectors: [[1, 2]], hashes: ['h'])"),
    );
    let before = g.revision();
    let e = err(
        &mut g,
        &format!("CALL vector.confirm(space: 't', ids: [{id}, {id}], hashes: ['h', 'h'])"),
    );
    assert!(e.contains("appears twice"), "{e}");
    assert_eq!(g.revision(), before);
    let r = q(
        &mut g,
        &format!("CALL vector.confirm(space: 't', ids: [{id}], hashes: ['h'])"),
    );
    assert!(r.message.unwrap().contains("1 vectors marked current"));
}

#[test]
fn arguments_are_checked_before_anything_is_written() {
    let mut g = Graph::memory();
    let mut r = Rng(1);
    random_graph(&mut g, &mut r, 10, 10);
    q(&mut g, "CREATE EXTENSION embed");
    let e = err(&mut g, "CALL embed.fastrp(space: 'f')");
    assert!(e.contains("CREATE EXTENSION vector"), "{e}");
    q(&mut g, "CREATE EXTENSION vector");
    for (call, says) in [
        (
            "CALL embed.fastrp(space: 'f', normalization: 0.3)",
            "normalization",
        ),
        (
            "CALL embed.fastrp(space: 'f', iterations: 2, weights: [1])",
            "weights",
        ),
        ("CALL embed.fastrp(space: 'f', mix: 0.5)", "mix"),
        ("CALL embed.fastrp(space: 'f', dir: 'up')", "dir"),
        ("CALL embed.fastrp(space: 'f', start: 'x')", "start"),
        ("CALL embed.propagate(space: 'f')", "from"),
        (
            "CALL embed.propagate(space: 'f', from: 'nope')",
            "no vector space",
        ),
        (
            "CALL embed.pool(space: 'f', from: 'nope')",
            "no vector space",
        ),
        ("CALL embed.fastrp(space: 'f', limit: 0)", "limit"),
        (
            "CALL embed.fastrp(space: 'f', update: true, otherwise: 'maybe')",
            "otherwise",
        ),
    ] {
        let before = g.revision();
        let e = err(&mut g, call);
        assert!(e.contains(says), "{call}: {e}");
        assert_eq!(g.revision(), before, "{call}");
    }
    q(&mut g, "CALL vector.create(space: 'src', dims: 4)");
    let e = err(
        &mut g,
        "CALL embed.fastrp(space: 'f', from: 'src', dims: 8)",
    );
    assert!(e.contains("dims"), "{e}");
    let e = err(
        &mut g,
        "CALL embed.pool(space: 'f', from: 'src', by: 'property')",
    );
    assert!(e.contains("key"), "{e}");
}

/// The vectors a fixed list of statements makes (`tests/embed_fixture.cypher`),
/// as a checksum of each vector's target and 32-bit floats read back
/// through `vector.get` as JSON. `bench/wasm/embed-check.mjs` runs the same
/// statements in the WebAssembly build and prints the same checksum.
#[test]
fn the_fixture_statements_give_the_pinned_vectors_through_json() {
    let mut g = Graph::memory();
    let text = include_str!("embed_fixture.cypher");
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        glider::api::query_json(&mut g, line).unwrap_or_else(|e| panic!("{line}: {e}"));
    }
    let node_ids: Vec<String> = g.node_ids().iter().map(|i| i.to_string()).collect();
    let edge_ids: Vec<String> = g.edge_ids().iter().map(|i| i.to_string()).collect();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |b: &[u8]| {
        for x in b {
            h ^= *x as u64;
            h = h.wrapping_mul(0x100_0000_01b3);
        }
    };
    for (space, targets) in [
        ("s0", format!("ids: [{}]", node_ids.join(", "))),
        ("s1", format!("ids: [{}]", node_ids.join(", "))),
        ("s2", format!("ids: [{}]", node_ids.join(", "))),
        ("s3", format!("ids: [{}]", node_ids.join(", "))),
        ("s4", "keys: ['k=0', 'k=1', 'k=2', 'k=3']".to_string()),
        ("s5", "keys: ['graph']".to_string()),
        ("s6", format!("ids: [{}]", edge_ids.join(", "))),
    ] {
        let json = glider::api::query_json(
            &mut g,
            &format!("CALL vector.get(space: '{space}', {targets})"),
        )
        .unwrap();
        let j = glider::value::parse_json(&json).unwrap();
        let rows = j.get("rows").unwrap().as_array().unwrap();
        // The last row is the end row of `glider::ext::slices`.
        for row in &rows[..rows.len() - 1] {
            let row = row.as_array().unwrap();
            eat(row[0].to_value().to_string().as_bytes());
            for x in row[4].as_array().unwrap_or(&[]) {
                let f = x.to_value().as_f64().unwrap();
                eat(&(f as f32).to_bits().to_le_bytes());
            }
        }
    }
    eprintln!("fixture checksum {h:016x}");
    assert_eq!(h, FIXTURE, "the vectors changed: {h:016x}");
}

const FIXTURE: u64 = 0xf93f_4a2d_7a97_7473;

fn scratch_dirs(path: &Path) -> Vec<String> {
    let mut d = path.as_os_str().to_os_string();
    d.push("-tmp");
    let dir = PathBuf::from(d).join("embed");
    let mut out: Vec<String> = std::fs::read_dir(&dir)
        .map(|r| {
            r.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

/// Carry a run on from a result to its end; returns the last result.
fn finish_from(g: &mut Graph, call: &str, mut r: QueryResult) -> QueryResult {
    while !done(&r) {
        assert!(end(&r).answered(), "{:?}", r.message);
        r = q(g, &cont(call, &r));
    }
    r
}

#[test]
fn a_runs_working_state_is_not_logged_and_lives_beside_the_database() {
    let path = temp("scratch");
    let mut g = Graph::open(&path, Sync::Off).unwrap();
    let mut r = Rng(17);
    random_graph(&mut g, &mut r, 400, 1200);
    setup(&mut g);
    g.checkpoint().unwrap();
    let (rev0, len0) = (g.revision(), g.file_len());
    let call = "CALL embed.fastrp(space: 'f', dims: 32, iterations: 4, limit: 300)";
    let first = q(&mut g, call);
    assert!(!done(&first));
    // Mid-run: one record in the database names the run; its working
    // state is a directory beside the database.
    let mut keys = Vec::new();
    g.ext_scan("embed", b"", &mut |k, _| {
        keys.push(k[0]);
        true
    });
    assert_eq!(keys, vec![b'p', b'r']);
    let dirs = scratch_dirs(&path);
    assert_eq!(dirs.len(), 1, "{dirs:?}");
    assert!(dirs[0].starts_with("run-"));
    // Layers in progress do not move the revision.
    let rev1 = g.revision();
    let second = q(&mut g, &cont(call, &first));
    assert_eq!(
        g.revision(),
        rev1,
        "a call that writes no vector logs nothing"
    );
    finish_from(&mut g, call, second);
    assert!(scratch_dirs(&path).is_empty());
    g.checkpoint().unwrap();
    let s = vector::space(&g, "f").unwrap();
    let bytes = vector::stats(&g, &s).bytes;
    let logged = g.revision() - rev0;
    let grown = g.file_len().saturating_sub(len0);
    eprintln!("vectors {bytes} bytes, log {logged}, file grew {grown}");
    assert!(logged < bytes * 3 / 2, "{logged} against {bytes}");
    assert!(grown < bytes * 3, "{grown} against {bytes}");
    drop(g);
    cleanup(&path);
}

#[test]
fn scratch_goes_when_a_run_is_refused_cancelled_or_restarted() {
    let path = temp("scratch-go");
    let mut g = Graph::open(&path, Sync::Off).unwrap();
    let mut r = Rng(18);
    random_graph(&mut g, &mut r, 200, 500);
    setup(&mut g);
    let call = "CALL embed.fastrp(space: 'f', dims: 8, iterations: 3, limit: 50)";
    let a = q(&mut g, call);
    assert_eq!(scratch_dirs(&path).len(), 1);
    // A call without after: starts again: the old run's state is gone.
    let b = q(&mut g, call);
    assert_eq!(scratch_dirs(&path).len(), 1);
    assert!(start_again(&q(&mut g, &cont(call, &a))));
    g.set_node_prop(g.node_ids()[0], "k", Value::Int(9))
        .unwrap();
    assert!(start_again(&q(&mut g, &cont(call, &b))));
    assert!(scratch_dirs(&path).is_empty());
    q(&mut g, call);
    q(&mut g, "CALL embed.cancel(space: 'f')");
    assert!(scratch_dirs(&path).is_empty());
    // A run whose first call was rolled back leaves a directory nothing
    // names; the next run removes it.
    for s in ["BEGIN", call, "ROLLBACK"] {
        q(&mut g, s);
    }
    assert_eq!(scratch_dirs(&path).len(), 1);
    run_all(&mut g, call, None);
    assert!(scratch_dirs(&path).is_empty());
    drop(g);
    cleanup(&path);
}

#[test]
fn after_a_crash_mid_run_the_run_says_it_must_start_again() {
    let path = temp("crash");
    let call = "CALL embed.fastrp(space: 'f', dims: 16, iterations: 3, limit: 400)";
    let last;
    {
        let mut g = Graph::open(&path, Sync::Always).unwrap();
        g.set_checkpoint_bytes(u64::MAX);
        let mut r = Rng(19);
        random_graph(&mut g, &mut r, 300, 700);
        setup(&mut g);
        // Into the last layer, so the space already holds some vectors.
        let a = q(&mut g, call);
        let b = q(&mut g, &cont(call, &a));
        assert!(!done(&b));
        assert!(vector::stats(&g, &vector::space(&g, "f").unwrap()).count > 0);
        last = b;
        std::mem::forget(g);
    }
    // Reopened (as a new process would): the run's state is not this
    // graph object's.
    let mut g = Graph::open_forced(&path, Sync::Always).unwrap();
    let r = q(&mut g, &cont(call, &last));
    assert!(start_again(&r), "{:?}", r.message);
    // The space is not said to be current meanwhile.
    let sp = q(&mut g, "CALL vector.spaces()");
    let ci = sp.columns.iter().position(|c| c == "current").unwrap();
    assert_ne!(sp.rows[0][ci], Value::from("yes"));
    let runs = q(&mut g, "CALL embed.runs()");
    assert_eq!(col(&runs, "can_carry_on"), Value::Bool(false));
    let fresh = q(&mut g, call);
    // The dead process's directory is gone; only the new run's is there.
    assert_eq!(scratch_dirs(&path).len(), 1);
    finish_from(&mut g, call, fresh);
    q(
        &mut g,
        "CALL embed.fastrp(space: 'g', dims: 16, iterations: 3)",
    );
    assert_eq!(vectors(&g, "f"), vectors(&g, "g"));
    drop(g);
    cleanup(&path);
}

#[test]
fn a_replica_taken_mid_run_says_the_run_must_start_again() {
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
    let mut r = Rng(20);
    random_graph(&mut g, &mut r, 200, 500);
    setup(&mut g);
    let call = "CALL embed.fastrp(space: 'f', dims: 8, iterations: 2, limit: 150)";
    let a = q(&mut g, call);
    let b = q(&mut g, &cont(call, &a));
    let (_, end_) = g.log_span().unwrap();
    let log = g.log_range(from, end_).unwrap();
    let refs: Vec<&[u8]> = parts.iter().map(|p| p.as_slice()).collect();
    let (mut m, _) = Graph::from_replica(&refs, &[(from, &log)], u64::MAX, 1 << 20).unwrap();
    assert!(start_again(&q(&mut m, &cont(call, &b))));
    // The source carries on; the replica starts again; both end alike.
    finish_from(&mut g, call, b);
    run_all(&mut m, call, None);
    assert_eq!(vectors(&g, "f"), vectors(&m, "f"));
    // An image of the source mid-run says the same.
    let c0 = q(&mut g, call);
    let snap = g.snapshot().unwrap();
    let mut image: Vec<u8> = Vec::new();
    snap.write_image(1 << 20, &mut |_, b| {
        image.extend_from_slice(&b);
        Ok(())
    })
    .unwrap();
    drop(snap);
    let mut c = Graph::from_bytes(&image).unwrap();
    assert!(start_again(&q(&mut c, &cont(call, &c0))));
    finish_from(&mut g, call, c0);
}

/// The base of an update is a position recorded inside the database: a
/// run finished inside a block that rolls back leaves no base, and an
/// update inside an open transaction sees that transaction's own pending
/// changes.
#[test]
fn positions_a_run_reads_follow_the_open_transaction_and_roll_back_with_it() {
    let mut g = Graph::memory();
    let mut r = Rng(23);
    random_graph(&mut g, &mut r, 80, 200);
    setup(&mut g);
    let call = "CALL embed.fastrp(space: 'f', dims: 8, iterations: 2)";
    let up = "CALL embed.fastrp(space: 'f', dims: 8, iterations: 2, update: true)";
    for s in ["BEGIN", call, "ROLLBACK"] {
        q(&mut g, s);
    }
    let e = err(&mut g, up);
    assert!(e.contains("cannot bring"), "{e}");
    q(&mut g, call);
    // Pending writes, then an update in the same transaction, then more
    // pending writes and another update: each equals a full run of what
    // the transaction sees.
    g.begin().unwrap();
    let ids = g.node_ids();
    g.add_edge(ids[1], ids[2], "X", vec![]).unwrap();
    g.set_node_prop(ids[3], "k", Value::Int(7)).unwrap();
    q(&mut g, up);
    q(
        &mut g,
        "CALL embed.fastrp(space: 'r1', dims: 8, iterations: 2)",
    );
    assert_eq!(vectors(&g, "f"), vectors(&g, "r1"));
    g.delete_node(ids[5]).unwrap();
    let res = q(&mut g, up);
    assert_eq!(col(&res, "mode"), Value::from("update"));
    q(
        &mut g,
        "CALL embed.fastrp(space: 'r2', dims: 8, iterations: 2)",
    );
    assert_eq!(vectors(&g, "f"), vectors(&g, "r2"));
    g.commit().unwrap();
    let res = q(&mut g, up);
    assert_eq!(col(&res, "recomputed"), Value::Int(0));
}

/// A full run grows the database and the log as putting the same number of
/// vectors with `vector::put` does, and no more: the run's working state
/// is not in the database.
#[test]
fn a_full_run_costs_the_database_what_putting_its_vectors_costs() {
    let make = || {
        let mut g = Graph::memory();
        let mut r = Rng(17);
        random_graph(&mut g, &mut r, 3000, 6000);
        setup(&mut g);
        g
    };
    let mut g = make();
    let (l0, r0) = (g.file_len(), g.revision());
    q(
        &mut g,
        "CALL embed.fastrp(space: 'f', dims: 64, iterations: 3)",
    );
    let (grew, logged) = (g.file_len() - l0, g.revision() - r0);
    let mut h = make();
    q(&mut h, "CALL vector.create(space: 'x', dims: 64)");
    let sx = vector::space(&h, "x").unwrap();
    let (l0, r0) = (h.file_len(), h.revision());
    let ids = h.node_ids();
    h.begin().unwrap();
    for c in ids.chunks(1000) {
        let items: Vec<vector::Item> = c
            .iter()
            .map(|&i| vector::Item {
                target: Target::Id(i),
                vector: vec![0.5; 64],
                hash: None,
            })
            .collect();
        vector::put(&mut h, &sx, &items).unwrap();
    }
    h.commit().unwrap();
    let (pgrew, plogged) = (h.file_len() - l0, h.revision() - r0);
    eprintln!("run: grew {grew}, logged {logged}; plain puts: grew {pgrew}, logged {plogged}");
    assert!(grew <= pgrew + pgrew / 20, "{grew} against {pgrew}");
    assert!(
        logged <= plogged + plogged / 20,
        "{logged} against {plogged}"
    );
}
