//! G15, property 4: identity. With `identity:` naming a property, every
//! reference in the output and the order of everything in it follow that
//! property and not node ids: the same data loaded twice in different
//! orders (so that every node has another id, and labels, keys and types
//! are first seen in another order) gives byte-identical output for the
//! same call, on both tiers, for random data and calls. Only `revision`
//! (the column and the end row's), which names the state of a database,
//! and the end row's `kept` (a space's identity, which holds the position
//! it was made at) are left out of the comparison.

mod context_common;

use context_common::*;
use glider::graph::Graph;
use glider::store::Sync;
use glider::value::Value;

/// A permutation of 0..n.
fn shuffled(r: &mut Rng, n: usize) -> Vec<usize> {
    let mut v: Vec<usize> = (0..n).collect();
    for i in (1..n).rev() {
        let j = r.below(i as u64 + 1) as usize;
        v.swap(i, j);
    }
    v
}

/// The same data with each node's labels and properties in another order.
fn reordered(r: &mut Rng, d: &Data) -> Data {
    let mut d = d.clone();
    for n in &mut d.nodes {
        let p = shuffled(r, n.props.len());
        n.props = p.iter().map(|&i| n.props[i].clone()).collect();
        n.labels.reverse();
    }
    d
}

fn code(d: &Data, i: usize) -> String {
    match &d.nodes[i]
        .props
        .iter()
        .find(|(k, _)| k == "code")
        .unwrap()
        .1
    {
        Value::Text(t) => format!("@code=\"{t}\""),
        _ => unreachable!(),
    }
}

/// A call naming nodes by their handles, so that it is the same call on
/// both databases.
fn call(r: &mut Rng, d: &Data, vectors: bool) -> String {
    let n = d.nodes.len();
    let mut a = vec!["identity: 'code'".to_string()];
    let k = r.below(4);
    if k > 0 {
        let s: Vec<String> = (0..k)
            .map(|_| {
                format!(
                    "'{}'",
                    code(d, r.below(n as u64) as usize).replace('\'', "\\'")
                )
            })
            .collect();
        a.push(format!("seeds: [{}]", s.join(", ")));
        if r.chance(1, 3) {
            a.push(format!("weights: [{}]", vec!["2"; k as usize].join(", ")));
        }
    }
    if k == 0 || r.chance(1, 2) {
        a.push(format!("query: '{} {}'", r.pick(WORDS), r.pick(WORDS)));
        if r.chance(1, 3) {
            a.push(format!("top: {}", 1 + r.below(6)));
        }
    }
    if vectors && r.chance(1, 2) {
        a.push("vector_space: 'v'".into());
        a.push(format!(
            "vector_of: '{}'",
            code(d, r.below(n as u64) as usize)
        ));
        a.push(format!("vector_top: {}", 1 + r.below(6)));
    }
    a.push(format!("budget: {}", r.pick(&[32, 80, 200, 600, 2000])));
    a.push(format!(
        "format: '{}'",
        r.pick(&["text", "text", "json", "rows"])
    ));
    for (num, den, opt) in [
        (1, 4, "depth: 1"),
        (1, 5, "depth: 5"),
        (1, 4, "dir: 'out'"),
        (1, 5, "types: ['R', 'T']"),
        (1, 3, "max_fanout: 3"),
        (1, 5, "normalize: 0"),
        (1, 5, "labels: ['A', 'C']"),
        (1, 4, "scope_labels: ['A', 'B', 'D']"),
    ] {
        if r.chance(num, den) {
            a.push(opt.to_string());
        }
    }
    if r.chance(1, 4) {
        a.push(format!("seen: ['{}']", code(d, r.below(n as u64) as usize)));
    }
    format!("CALL context.retrieve({})", a.join(", "))
}

fn prepare(g: &mut Graph, d: &Data, ids: &[u64], index: bool, vecs: Option<&[Vec<f64>]>) {
    ok(g, "CREATE EXTENSION context");
    if index {
        ok(g, "CALL context.index()");
    }
    if let Some(vs) = vecs {
        ok(g, "CREATE EXTENSION vector");
        ok(
            g,
            "CALL vector.create(space: 'v', dims: 3, metric: 'cosine')",
        );
        let id: Vec<String> = (0..d.nodes.len()).map(|i| ids[i].to_string()).collect();
        let body: Vec<String> = vs
            .iter()
            .map(|v| {
                format!(
                    "[{}]",
                    v.iter()
                        .map(|x| lit(&Value::Float(*x)))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })
            .collect();
        ok(
            g,
            &format!(
                "CALL vector.put(space: 'v', ids: [{}], vectors: [{}])",
                id.join(", "),
                body.join(", ")
            ),
        );
    }
}

#[test]
fn the_same_data_under_other_ids_gives_the_same_bytes_for_the_same_call() {
    let mut r = Rng(4);
    let mut compared = 0;
    for round in 0..30 {
        let n = 15 + r.below(80) as usize;
        let hub = r.chance(1, 2);
        let d = generate(&mut r, n, hub);
        let index = r.chance(1, 2);
        let vectors = r.chance(1, 2);
        // a few nodes share a vector, so that the search has ties
        let mut vecs: Vec<Vec<f64>> = Vec::new();
        for i in 0..n {
            let v = if i > 2 && r.chance(1, 4) {
                vecs[r.below(i as u64) as usize].clone()
            } else {
                (0..3)
                    .map(|_| (r.below(7) as f64 - 3.0) / 2.0 + 0.25)
                    .collect()
            };
            vecs.push(v);
        }
        let mut a = Graph::memory();
        let ia = load(&mut a, &d);
        prepare(&mut a, &d, &ia, index, vectors.then_some(&vecs[..]));
        let e = reordered(&mut r, &d);
        let (no, eo) = (shuffled(&mut r, n), shuffled(&mut r, d.edges.len()));
        let mut b = Graph::memory();
        let ib = load_in(&mut b, &e, &no, &eo);
        assert!((0..n).any(|i| ia[i] != ib[i]), "the ids differ");
        prepare(&mut b, &e, &ib, index, vectors.then_some(&vecs[..]));
        let path = temp(&format!("ident-{round}"));
        let mut c = Graph::open(&path, Sync::Off).unwrap();
        let ic = load_in(&mut c, &e, &no, &eo);
        prepare(&mut c, &e, &ic, index, vectors.then_some(&vecs[..]));
        for _ in 0..25 {
            let src = call(&mut r, &d, vectors);
            let x = shown(&run(&mut a, &src), &["revision"], &["revision", "kept"]);
            let y = shown(&run(&mut b, &src), &["revision"], &["revision", "kept"]);
            let z = shown(&run(&mut c, &src), &["revision"], &["revision", "kept"]);
            assert_eq!(x, y, "round {round}, index {index}\n{src}");
            assert_eq!(y, z, "the file tier, round {round}\n{src}");
            compared += 1;
        }
        drop(c);
        cleanup(&path);
    }
    assert_eq!(compared, 750);
}

/// Handles follow the compact notation's rule: `@key=value` when no other
/// node the walk reached has that value, `n<id>` with the value kept on
/// the card otherwise or without one; and every handle passed back names
/// its node.
#[test]
fn handles_follow_the_notation_and_name_their_node_when_passed_back() {
    let mut g = Graph::memory();
    ok(&mut g, "CREATE EXTENSION context");
    ok(
        &mut g,
        "CREATE (:S {name: 'one', code: 'X'})-[:R]->(:S {name: 'two', code: 'Y'})",
    );
    ok(
        &mut g,
        "MATCH (a {code: 'Y'}) CREATE (a)-[:R]->(:S {name: 'three', code: 'Y'})",
    );
    ok(
        &mut g,
        "MATCH (a {code: 'X'}) CREATE (a)-[:R]->(:S {name: 'four'})",
    );
    let r = ok(
        &mut g,
        "CALL context.retrieve(seeds: ['@code=\"X\"'], identity: 'code', budget: 400)",
    );
    let t = text_of(&r);
    assert!(t.contains("@code=\"X\":S name=\"one\"\n"), "{t}");
    assert!(
        t.contains("n2:S name=\"two\" code=\"Y\""),
        "a shared value keeps the id: {t}"
    );
    assert!(t.contains("n3:S name=\"three\" code=\"Y\""), "{t}");
    assert!(
        t.contains("n4:S name=\"four\""),
        "no value keeps the id: {t}"
    );
    assert!(t.contains("@code=\"X\" -R-> "), "{t}");
    // passing back: a unique handle names its node; a shared one is refused
    let e = fails(
        &mut g,
        "CALL context.retrieve(seeds: ['@code=\"Y\"'], identity: 'code')",
    );
    assert!(e.contains("names 2 nodes"), "{e}");
    let back = ok(
        &mut g,
        "CALL context.retrieve(seeds: ['@code=\"X\"'], data: true, depth: 0)",
    );
    assert!(text_of(&back).starts_with("# context: 1 nodes, 0 edges; seeds n1\n"));
    // a handle that names nothing is an id that does not exist
    let e = fails(
        &mut g,
        "CALL context.retrieve(seeds: ['@code=\"Z\"'], identity: 'code')",
    );
    assert!(e.contains("needs seeds"), "{e}");
    let e = fails(
        &mut g,
        "CALL context.retrieve(seeds: ['@code'], identity: 'code')",
    );
    assert!(e.contains("not a handle"), "{e}");
    // rows name a node written by identity by its handle alone
    let rows = ok(
        &mut g,
        "CALL context.retrieve(seeds: ['@code=\"X\"'], identity: 'code', format: 'rows')",
    );
    assert_eq!(rows.rows[0][0], Value::Null);
    assert_eq!(rows.rows[0][1], Value::Text("@code=\"X\"".into()));
    // scan: reads by id, which identity cannot follow
    let e = fails(
        &mut g,
        "CALL context.retrieve(query: 'one', scan: 3, identity: 'code')",
    );
    assert!(e.contains("scan:"), "{e}");
}
