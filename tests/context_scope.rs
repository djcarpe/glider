//! G15, property 1: a scope. A call with a scope answers byte for byte as
//! the same call without one answers on a copy of the graph from which
//! every node outside the scope has been deleted (same ids kept): every
//! column but `revision` (which names the database's state, and the copy
//! has been written to), the end row, the text, the counts, the omission
//! lines, the handles for expansion and the error messages. What may be
//! seen is worked out by the test from the data it generated, not by the
//! code under test.

mod context_common;

use context_common::*;
use glider::graph::Graph;
use glider::store::Sync;
use glider::value::Value;

/// A scope the test draws, and its own verdict on a node.
struct Drawn {
    labels: Option<Vec<String>>,
    values: Option<Vec<Value>>,
    args: String,
}

impl Drawn {
    fn sees(&self, n: &N) -> bool {
        if let Some(ls) = &self.labels {
            if !n.labels.iter().any(|l| ls.contains(l)) {
                return false;
            }
        }
        if let Some(vs) = &self.values {
            let Some((_, v)) = n.props.iter().find(|(k, _)| k == "group") else {
                return false;
            };
            // exact: the same type and the same value; a list is never one
            let same = |a: &Value, b: &Value| match (a, b) {
                (Value::Int(x), Value::Int(y)) => x == y,
                (Value::Float(x), Value::Float(y)) => x.to_bits() == y.to_bits(),
                (Value::Text(x), Value::Text(y)) => x == y,
                _ => false,
            };
            if !vs.iter().any(|x| same(x, v)) {
                return false;
            }
        }
        true
    }
}

fn draw(r: &mut Rng) -> Drawn {
    let mut d = Drawn {
        labels: None,
        values: None,
        args: String::new(),
    };
    let kind = r.below(3);
    if kind != 1 {
        let mut ls: Vec<String> = LABELS
            .iter()
            .filter(|_| r.chance(1, 2))
            .map(|s| s.to_string())
            .collect();
        if ls.is_empty() {
            ls.push("A".into());
        }
        d.args.push_str(&format!(
            ", scope_labels: [{}]",
            ls.iter()
                .map(|l| format!("'{l}'"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
        d.labels = Some(ls);
    }
    if kind != 0 {
        let all = [
            Value::Int(0),
            Value::Int(1),
            Value::Int(2),
            Value::Float(0.0),
            Value::Float(1.0),
            Value::Text("g0".into()),
            Value::Text("g1".into()),
            Value::Text("g2".into()),
        ];
        let mut vs: Vec<Value> = all.iter().filter(|_| r.chance(1, 3)).cloned().collect();
        if vs.is_empty() {
            vs.push(Value::Int(1));
        }
        d.args.push_str(&format!(
            ", scope_key: 'group', scope_values: [{}]",
            vs.iter().map(lit).collect::<Vec<_>>().join(", ")
        ));
        d.values = Some(vs);
    }
    d
}

/// A call's arguments, without a scope; `data: true` so that the reference
/// answers in the same shape.
fn call(r: &mut Rng, n: usize, vectors: bool) -> String {
    let mut a = vec!["data: true".to_string()];
    let id = |r: &mut Rng| 1 + r.below(n as u64 + 3);
    let nseeds = r.below(4);
    if nseeds > 0 {
        let s: Vec<String> = (0..nseeds)
            .map(|_| {
                let i = id(r);
                if r.chance(1, 3) {
                    format!("'n{i}'")
                } else {
                    i.to_string()
                }
            })
            .collect();
        a.push(format!("seeds: [{}]", s.join(", ")));
        if r.chance(1, 3) {
            let w: Vec<String> = (0..nseeds).map(|_| format!("{}", 1 + r.below(4))).collect();
            // a repeated seed must repeat its weight: give all the same
            let same = w.iter().all(|x| x == &w[0]) || r.chance(1, 2);
            let w = if same {
                vec![w[0].clone(); nseeds as usize]
            } else {
                w
            };
            a.push(format!("weights: [{}]", w.join(", ")));
        }
    }
    if nseeds == 0 || r.chance(1, 2) {
        a.push(format!(
            "query: '{} {}'",
            r.pick(WORDS),
            if r.chance(1, 2) { *r.pick(WORDS) } else { "" }
        ));
        if r.chance(1, 3) {
            a.push(format!("top: {}", 1 + r.below(5)));
        }
        if r.chance(1, 6) {
            a.push("label: 'A'".into());
        }
        if r.chance(1, 6) {
            a.push("keys: ['text']".into());
        }
        if r.chance(1, 6) {
            a.push(format!("scan: {}", 5 + r.below(40)));
        }
    }
    if vectors && r.chance(1, 2) {
        a.push("vector_space: 'v'".into());
        if r.chance(1, 2) {
            a.push(format!("vector_of: {}", id(r)));
        } else {
            let q: Vec<String> = (0..4)
                .map(|_| lit(&Value::Float((r.float() * 2.0 - 1.0) as f32 as f64)))
                .collect();
            a.push(format!("vector: [{}]", q.join(", ")));
        }
        if r.chance(1, 2) {
            a.push(format!("vector_top: {}", 1 + r.below(6)));
        }
        if r.chance(1, 4) {
            a.push("vector_weight: 3".into());
        }
    }
    a.push(format!("budget: {}", r.pick(&[32, 60, 150, 400, 1200])));
    a.push(format!(
        "format: '{}'",
        r.pick(&["text", "text", "json", "rows"])
    ));
    for (num, den, opt) in [
        (1, 5, "depth: 1"),
        (1, 6, "depth: 5"),
        (1, 5, "dir: 'out'"),
        (1, 6, "dir: 'in'"),
        (1, 5, "types: ['R', 'S']"),
        (1, 6, "type: 'T'"),
        (1, 4, "max_fanout: 3"),
        (1, 6, "labels: ['A', 'B']"),
        (1, 5, "normalize: 0"),
        (1, 6, "props: ['name']"),
        (1, 6, "exclude: ['text']"),
        (1, 6, "max_chars: 12"),
        (1, 5, "identity: 'code'"),
    ] {
        if r.chance(num, den) {
            a.push(opt.to_string());
        }
    }
    if r.chance(1, 4) {
        a.push(format!("seen: [{}, {}]", id(r), id(r)));
    }
    a.join(", ")
}

struct World {
    a: Graph,
    b: Graph,
}

fn world(
    r: &mut Rng,
    d: &Data,
    scope: &Drawn,
    index: bool,
    vectors: bool,
    file: Option<&str>,
) -> World {
    let open = |tag: &str| match file {
        Some(f) => {
            let p = temp(&format!("{f}-{tag}"));
            Graph::open(&p, Sync::Off).unwrap()
        }
        None => Graph::memory(),
    };
    let (mut a, mut b) = (open("a"), open("b"));
    let vecs: Vec<Vec<f64>> = (0..d.nodes.len())
        .map(|_| {
            (0..4)
                .map(|_| (r.float() * 2.0 - 1.0) as f32 as f64)
                .collect()
        })
        .collect();
    for g in [&mut a, &mut b] {
        load(g, d);
        // identity: checks each handle by these indexes
        for l in LABELS {
            ok(g, &format!("CREATE INDEX ON :{l}(code)"));
        }
        ok(g, "CREATE EXTENSION context");
        if index {
            ok(g, "CALL context.index()");
        }
        if vectors {
            ok(g, "CREATE EXTENSION vector");
            ok(
                g,
                "CALL vector.create(space: 'v', dims: 4, metric: 'cosine')",
            );
            let ids: Vec<String> = (1..=d.nodes.len()).map(|i| i.to_string()).collect();
            let vs: Vec<String> = vecs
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
                    ids.join(", "),
                    vs.join(", ")
                ),
            );
        }
    }
    for (i, n) in d.nodes.iter().enumerate() {
        if !scope.sees(n) {
            assert!(b.delete_node(i as u64 + 1).unwrap());
        }
    }
    World { a, b }
}

fn compare(seed: u64, rounds: usize, calls: usize, file: bool) -> (usize, usize) {
    let mut r = Rng(seed);
    let (mut answered, mut errors) = (0, 0);
    let mut hidden_writes = 0usize;
    for round in 0..rounds {
        let n = 12 + r.below(70) as usize;
        let hub = r.chance(1, 2);
        let d = generate(&mut r, n, hub);
        let scope = draw(&mut r);
        let index = r.chance(1, 2);
        let vectors = r.chance(2, 3);
        let tag = format!("s{seed}-{round}");
        let mut w = world(
            &mut r,
            &d,
            &scope,
            index,
            vectors,
            file.then_some(tag.as_str()),
        );
        for _ in 0..calls {
            let args = call(&mut r, n, vectors);
            let with = format!("CALL context.retrieve({args}{})", scope.args);
            let without = format!("CALL context.retrieve({args})");
            let ra = run(&mut w.a, &with);
            let rb = run(&mut w.b, &without);
            // The same scope on the copy lets everything there be seen, and
            // answers by the scope's rules: every byte the same, the
            // revision (withheld under a scope) included.
            let rs = run(&mut w.b, &with);
            assert_eq!(
                shown(&ra, &[], &[]),
                shown(&rs, &[], &[]),
                "round {round}, the same scope on the copy\n{with}"
            );
            match &ra {
                Ok(_) => answered += 1,
                Err(_) => errors += 1,
            }
            // Without a scope the copy gives the database's facts (the
            // revision, a space's record) and has no scope statistics.
            let sa = shown(&ra, &["revision", "statistics"], &["revision", "fresh"]);
            let sb = shown(&rb, &["revision", "statistics"], &["revision", "fresh"]);
            assert_eq!(
                sa, sb,
                "round {round}, index {index}, vectors {vectors}\n{with}\n-- on the copy without what is hidden --\n{without}"
            );
            let whole = shown(&ra, &[], &[]);
            // With the scope's statistics kept, the same bytes but for
            // the column that says where they came from.
            if index {
                let keep = format!("CALL context.keep_scope({})", &scope.args[2..]);
                ok(&mut w.a, &keep);
                let rk = run(&mut w.a, &with);
                assert_eq!(
                    shown(&rk, &["statistics"], &[]),
                    shown(&ra, &["statistics"], &[]),
                    "with kept statistics\n{with}"
                );
                if let Ok(r) = &rk {
                    if let Some(i) = r.columns.iter().position(|c| c == "statistics") {
                        assert_ne!(
                            r.rows[0][i],
                            glider::value::Value::Text("counted".into()),
                            "{with}"
                        );
                    }
                }
                ok(&mut w.a, &keep.replace("keep_scope", "drop_scope"));
            }
            // Writes to what is hidden change nothing the scoped call returns.
            hidden_write(&mut r, &mut w.a, &d, &scope, vectors);
            let again = shown(&run(&mut w.a, &with), &[], &[]);
            assert_eq!(
                whole, again,
                "a write to what is hidden changed the answer\n{with}"
            );
            hidden_writes += 1;
        }
        if file {
            for f in ["a", "b"] {
                cleanup(&temp(&format!("{tag}-{f}")));
            }
        }
    }
    assert!(hidden_writes > 0);
    (answered, errors)
}

/// One write to what the scope hides: a property of a hidden node, a new
/// hidden node, an edge from a visible node to a hidden one, a hidden
/// node's vector, or a hidden node deleted.
fn hidden_write(r: &mut Rng, g: &mut Graph, d: &Data, scope: &Drawn, vectors: bool) {
    let hidden: Vec<u64> = (0..d.nodes.len())
        .filter(|&i| !scope.sees(&d.nodes[i]) && g.node(i as u64 + 1).is_some())
        .map(|i| i as u64 + 1)
        .collect();
    let visible: Vec<u64> = (0..d.nodes.len())
        .filter(|&i| scope.sees(&d.nodes[i]))
        .map(|i| i as u64 + 1)
        .collect();
    match (r.below(5), hidden.is_empty()) {
        (0, false) => {
            let h = *r.pick(&hidden);
            g.set_node_prop(
                h,
                "note",
                Value::Text(format!(
                    "{} bolt torque",
                    "x".repeat(r.below(3000) as usize)
                )),
            )
            .unwrap();
        }
        (1, false) if !visible.is_empty() => {
            let (v, h) = (*r.pick(&visible), *r.pick(&hidden));
            g.add_edge(v, h, "R", Vec::new()).unwrap();
        }
        (2, false) if vectors => {
            let h = *r.pick(&hidden);
            ok(
                g,
                &format!(
                    "CALL vector.put(space: 'v', ids: [{h}], vectors: [[0.5, 0.25, 0.125, 1.0]])"
                ),
            );
        }
        (3, false) => {
            let h = *r.pick(&hidden);
            g.delete_node(h).unwrap();
        }
        _ => {
            // a new node no scope lets be seen: a label none names, no group
            g.add_node(
                &["Z".to_string()],
                vec![
                    ("name".to_string(), Value::Text("seal torque bolt".into())),
                    ("code".to_string(), Value::Text(format!("z{}", r.next()))),
                ],
            )
            .unwrap();
        }
    }
}

#[test]
fn a_scoped_call_answers_as_the_call_on_a_copy_without_what_is_hidden() {
    let (answered, errors) = compare(15, 40, 30, false);
    println!("{answered} answered, {errors} errors, all the same as on the copies");
    assert!(answered > 600, "most calls answer ({answered})");
    assert!(errors > 10, "errors are compared too ({errors})");
}

#[test]
fn a_scoped_call_on_a_file_answers_as_on_a_copy_without_what_is_hidden() {
    let (answered, _) = compare(1515, 6, 25, true);
    assert!(answered > 80);
}

/// The same call on one graph: a seed outside the scope is an id that
/// does not exist, and nothing about it (its count, its existence) shows.
#[test]
fn a_seed_outside_the_scope_is_like_an_id_that_does_not_exist() {
    let mut g = Graph::memory();
    ok(&mut g, "CREATE EXTENSION context");
    ok(
        &mut g,
        "CREATE (:Plant {name: 'one', plant: 'P1'})-[:HAS]->(:Line {name: 'a', plant: 'P1'})",
    );
    ok(
        &mut g,
        "CREATE (:Plant {name: 'two', plant: 'P2'})-[:HAS]->(:Line {name: 'b', plant: 'P2'})",
    );
    ok(
        &mut g,
        "MATCH (a {name: 'a'}), (b {name: 'b'}) CREATE (a)-[:NEXT]->(b)",
    );
    let scope = "scope_key: 'plant', scope_values: ['P1']";
    let hidden = run(
        &mut g,
        &format!("CALL context.retrieve(seeds: [3], {scope})"),
    );
    let missing = run(
        &mut g,
        &format!("CALL context.retrieve(seeds: [99], {scope})"),
    );
    assert_eq!(
        hidden.err().expect("refused"),
        missing.err().expect("refused")
    );
    // A visible seed next to a hidden one: the hidden is not shown, not
    // counted, not in the omissions, and the edge to it is not followed.
    let r = ok(
        &mut g,
        &format!("CALL context.retrieve(seeds: [2, 3], {scope})"),
    );
    let t = text_of(&r);
    assert!(
        !t.contains("n3") && !t.contains("n4") && !t.contains("NEXT"),
        "{t}"
    );
    assert_eq!(col(&r, "nodes"), &Value::Int(2));
    assert_eq!(col(&r, "reached"), &Value::Int(2));
    let all = ok(&mut g, "CALL context.retrieve(seeds: [2], data: true)");
    assert!(text_of(&all).contains("NEXT"));
}

#[test]
fn a_value_matches_only_exactly() {
    let mut g = Graph::memory();
    ok(&mut g, "CREATE EXTENSION context");
    let big = (1i64 << 53) + 1;
    ok(&mut g, &format!("CREATE (:X {{name: 'i', v: {big}}})"));
    ok(&mut g, "CREATE (:X {name: 'f', v: 9007199254740992.0})");
    ok(&mut g, "CREATE (:X {name: 'one', v: 1})");
    ok(&mut g, "CREATE (:X {name: 'onef', v: 1.0})");
    ok(&mut g, "CREATE (:X {name: 'list', v: [1]})");
    ok(&mut g, "CREATE (:X {name: 'text', v: '1'})");
    let seen = |g: &mut Graph, v: &str| -> Vec<i64> {
        let r = ok(
            g,
            &format!("CALL context.retrieve(seeds: [1, 2, 3, 4, 5, 6], scope_key: 'v', scope_values: [{v}], format: 'rows')"),
        );
        let mut ids: Vec<i64> = r.rows.iter().filter_map(|row| row[0].as_i64()).collect();
        ids.sort();
        ids
    };
    // 2^53 + 1 as an integer is not the float 2^53 the engine equates it with
    assert_eq!(seen(&mut g, &big.to_string()), vec![1]);
    assert_eq!(seen(&mut g, "9007199254740992.0"), vec![2]);
    assert_eq!(seen(&mut g, "1"), vec![3]);
    assert_eq!(seen(&mut g, "1.0"), vec![4]);
    assert_eq!(seen(&mut g, "'1'"), vec![6]);
    // a list value matches nothing, and a list is not a value to match
    assert!(run(
        &mut g,
        "CALL context.retrieve(seeds: [5], scope_key: 'v', scope_values: [[1]])"
    )
    .is_err());
}

#[test]
fn scope_options_are_checked_against_the_list() {
    let mut g = Graph::memory();
    ok(&mut g, "CREATE EXTENSION context");
    ok(&mut g, "CREATE (:A {name: 'x', plant: 'P1'})");
    for (args, says) in [
        ("scope_lables: ['A']", "no option 'scope_lables'"),
        (
            "scope_labels: ['A'], scope_value: ['P1']",
            "no option 'scope_value'",
        ),
        ("scope_key: 'plant'", "needs both"),
        ("scope_values: ['P1']", "needs both"),
        ("scope_labels: []", "lets nothing be seen"),
        (
            "scope_key: 'plant', scope_values: []",
            "lets nothing be seen",
        ),
        ("scope_key: 'plant', scope_values: [null]", "each value"),
        ("scope_labels: [1]", "label names"),
        ("data: true, budgte: 100", "no option 'budgte'"),
    ] {
        let e = fails(
            &mut g,
            &format!("CALL context.retrieve(seeds: [1], {args})"),
        );
        assert!(e.contains(says), "{args}: {e}");
    }
    // A call that asks for nothing new is not checked, as before.
    ok(&mut g, "CALL context.retrieve(seeds: [1], budgte: 100)");
}

/// Whether a space is fresh, when it must be counted, is counted over what
/// may be seen: a stale vector of a hidden node neither refuses a scoped
/// call nor shows in it.
#[test]
fn a_hidden_nodes_stale_vector_does_not_refuse_a_scoped_call() {
    let mut g = Graph::memory();
    ok(&mut g, "CREATE EXTENSION context");
    ok(&mut g, "CREATE EXTENSION changes");
    ok(&mut g, "CREATE EXTENSION vector");
    ok(
        &mut g,
        "CREATE (:I {name: 'a', plant: 'P1'})-[:R]->(:I {name: 'b', plant: 'P1'})",
    );
    ok(&mut g, "CREATE (:I {name: 'c', plant: 'P2'})");
    ok(
        &mut g,
        "CALL vector.create(space: 'v', dims: 2, metric: 'cosine', labels: ['I'])",
    );
    ok(&mut g, "CALL vector.put(space: 'v', ids: [1, 2, 3], vectors: [[1.0, 0.0], [0.5, 0.5], [0.0, 1.0]])");
    ok(&mut g, "CALL vector.complete(space: 'v')");
    ok(&mut g, "MATCH (n {name: 'c'}) SET n.name = 'changed'");
    let call = |scope: &str| {
        format!(
            "CALL context.retrieve(vector_space: 'v', vector: [1.0, 0.2], fresh: 'require'{scope})"
        )
    };
    let all = ok(&mut g, &call(""));
    assert_eq!(
        glider::ext::slices::end_of(&all).unwrap().reason,
        Some(glider::ext::slices::Reason::Stale)
    );
    let scoped = ok(&mut g, &call(", scope_key: 'plant', scope_values: ['P1']"));
    let end = glider::ext::slices::end_of(&scoped).unwrap();
    assert_eq!(end.reason, None);
    assert_eq!(end.fresh, Some(glider::ext::slices::Freshness::Fresh));
    assert!(!text_of(&scoped).contains("n3"));
}
