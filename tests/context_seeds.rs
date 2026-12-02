//! G15, properties 2, 3 and 5: weighted seeds, seeds from a vector search
//! in the same call, and what a caller acts on as data.

mod context_common;

use context_common::*;
use glider::ext::slices::{self, Freshness, Reason};
use glider::ext::Args;
use glider::graph::Graph;
use glider::query;
use glider::value::Value;

fn graph(seed: u64, n: usize) -> (Graph, Data) {
    let mut r = Rng(seed);
    let d = generate(&mut r, n, true);
    let mut g = Graph::memory();
    load(&mut g, &d);
    ok(&mut g, "CREATE EXTENSION context");
    (g, d)
}

fn options(r: &mut Rng) -> String {
    let mut a = Vec::new();
    a.push(format!("budget: {}", r.pick(&[40, 120, 400, 1500])));
    a.push(format!("format: '{}'", r.pick(&["text", "json", "rows"])));
    for (num, den, opt) in [
        (1, 4, "depth: 1"),
        (1, 4, "max_fanout: 3"),
        (1, 4, "dir: 'out'"),
        (1, 5, "normalize: 0"),
        (1, 4, "query: 'bolt seal'"),
        (1, 5, "identity: 'code'"),
    ] {
        if r.chance(num, den) {
            a.push(opt.to_string());
        }
    }
    a.join(", ")
}

/// Equal weights, whatever they are, give exactly what no weights give,
/// in every column; weights that are all scaled by the same power of two
/// give exactly what the unscaled ones give (only their ratios count).
#[test]
fn equal_weights_give_exactly_what_unweighted_seeds_give() {
    let mut r = Rng(2);
    for round in 0..30 {
        let (mut g, d) = graph(100 + round, 20 + r.below(60) as usize);
        for _ in 0..12 {
            let k = 1 + r.below(4) as usize;
            let seeds: Vec<String> = (0..k)
                .map(|_| (1 + r.below(d.nodes.len() as u64)).to_string())
                .collect();
            let o = options(&mut r);
            let w = *r.pick(&["1", "0.3", "7", "0.000000001", "123456.789"]);
            let plain = format!(
                "CALL context.retrieve(seeds: [{}], data: true, {o})",
                seeds.join(", ")
            );
            let weighted = format!(
                "CALL context.retrieve(seeds: [{}], weights: [{}], {o})",
                seeds.join(", "),
                vec![w; k].join(", ")
            );
            assert_eq!(
                shown(&run(&mut g, &plain), &[], &[]),
                shown(&run(&mut g, &weighted), &[], &[]),
                "{weighted}"
            );
            let ws: Vec<u64> = (0..k).map(|_| 1 + r.below(9)).collect();
            let one = |f: u64| {
                format!(
                    "CALL context.retrieve(seeds: [{}], weights: [{}], {o})",
                    seeds.join(", "),
                    ws.iter()
                        .map(|x| (x * f).to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            // a seed repeated needs its weight repeated; skip those draws
            let a = run(&mut g, &one(1));
            if a.as_ref()
                .is_err_and(|e| e.contains("again with another weight"))
            {
                continue;
            }
            assert_eq!(shown(&a, &[], &[]), shown(&run(&mut g, &one(4)), &[], &[]));
        }
    }
}

/// Importance starts in proportion to the weights: with no walk (depth 0)
/// and no normalisation, a seed's score is its share of the weights.
#[test]
fn importance_starts_in_proportion_to_the_weights() {
    let (mut g, _) = graph(7, 30);
    let r = ok(
        &mut g,
        "CALL context.retrieve(seeds: [3, 9, 12], weights: [3, 1, 4], depth: 0, normalize: 0, format: 'rows', budget: 4000)",
    );
    let score = |id: i64| -> f64 {
        r.rows
            .iter()
            .find(|row| row[0] == Value::Int(id))
            .and_then(|row| row[2].as_f64())
            .unwrap()
    };
    assert_eq!(score(3), 0.375);
    assert_eq!(score(9), 0.125);
    assert_eq!(score(12), 0.5);
    // the seeds column says what each started with (relative to the largest)
    let s = match &r.rows[0][r.columns.iter().position(|c| c == "seed").unwrap()] {
        Value::Text(t) => t.clone(),
        v => panic!("{v:?}"),
    };
    assert_eq!(s, "{\"from\":\"given\",\"weight\":0.75}");
}

#[test]
fn weights_that_have_no_meaning_are_refused_with_what_to_pass() {
    let (mut g, _) = graph(8, 20);
    let with = |g: &mut Graph, w: Value| {
        query::execute_with(
            g,
            "CALL context.retrieve(seeds: [1, 2], weights: [1, $w])",
            &[("w".to_string(), w)],
        )
        .map_err(|e| e.to_string())
    };
    for w in [
        Value::Int(0),
        Value::Float(0.0),
        Value::Float(-0.0),
        Value::Int(-2),
        Value::Float(f64::NAN),
        Value::Float(f64::INFINITY),
        Value::Float(f64::NEG_INFINITY),
    ] {
        let e = with(&mut g, w.clone()).err().expect("refused");
        assert!(
            e.contains("seed 2") && e.contains("positive finite number") && e.contains("leave out"),
            "{w:?}: {e}"
        );
    }
    let e = with(&mut g, Value::Text("2".into()))
        .err()
        .expect("refused");
    assert!(e.contains("expected numbers"), "{e}");
    let e = fails(&mut g, "CALL context.retrieve(seeds: [1, 2], weights: [1])");
    assert!(e.contains("1 weights for 2 seeds"), "{e}");
    let e = fails(
        &mut g,
        "CALL context.retrieve(seeds: [1, 'n1'], weights: [1, 2])",
    );
    assert!(
        e.contains("seed 1 is seed 2 again with another weight"),
        "{e}"
    );
    // the same seed with the same weight is that seed once, as an
    // unweighted repeat always was
    assert_eq!(
        shown(
            &run(
                &mut g,
                "CALL context.retrieve(seeds: [1, 'n1', 2], weights: [2, 2, 1])"
            ),
            &[],
            &[]
        ),
        shown(
            &run(
                &mut g,
                "CALL context.retrieve(seeds: [1, 2], weights: [2, 1])"
            ),
            &[],
            &[]
        ),
    );
    let e = fails(
        &mut g,
        "CALL context.retrieve(seeds: [1], data: true, weightz: [1])",
    );
    assert!(e.contains("no option 'weightz'"), "{e}");
}

#[test]
fn numeric_node_ids_do_not_saturate_at_u64_max() {
    let (mut g, _) = graph(83, 20);
    let out_of_range = 18_446_744_073_709_551_616.0;
    for value in [out_of_range, f64::INFINITY, f64::NAN] {
        let args = Args(vec![("ids".into(), Value::Float(value))]);
        assert!(args.ids("ids").is_err(), "{value:?} was accepted as an id");
        let result = query::execute_with(
            &mut g,
            "CALL context.retrieve(seeds: [$id], data: true)",
            &[("id".into(), Value::Float(value))],
        );
        let error = result
            .err()
            .expect("invalid seed id must be rejected")
            .to_string();
        assert!(error.contains("seeds: expected node ids"), "{error}");
    }
    assert_eq!(
        Args(vec![("ids".into(), Value::Float(42.0))])
            .ids("ids")
            .unwrap(),
        vec![42]
    );
}

#[test]
fn vector_top_requires_an_integer_in_range() {
    let (mut g, _) = graph(84, 8);
    ok(&mut g, "CREATE EXTENSION vector");
    ok(
        &mut g,
        "CALL vector.create(space: 'v', dims: 2, metric: 'cosine')",
    );
    ok(
        &mut g,
        "CALL vector.put(space: 'v', ids: [1], vectors: [[1, 0]])",
    );
    for invalid in [
        Value::Int(0),
        Value::Int(-1),
        Value::Int(10_000),
        Value::Float(1.5),
        Value::Text("2".into()),
        Value::Bool(true),
    ] {
        let result = query::execute_with(
            &mut g,
            "CALL context.retrieve(vector_space: 'v', vector: [1, 0], vector_top: $top)",
            &[("top".into(), invalid.clone())],
        );
        let error = result
            .err()
            .expect("invalid top must be rejected")
            .to_string();
        assert!(
            error.contains("vector_top: give an integer"),
            "{invalid:?}: {error}"
        );
    }
}

/// A space with random vectors, some repeated (ties), for every node.
fn space(
    g: &mut Graph,
    r: &mut Rng,
    n: usize,
    name: &str,
    metric: &str,
    dims: usize,
) -> Vec<Vec<f64>> {
    if g.extension_version("vector").is_none() {
        ok(g, "CREATE EXTENSION vector");
    }
    ok(
        g,
        &format!("CALL vector.create(space: '{name}', dims: {dims}, metric: '{metric}')"),
    );
    let mut vs: Vec<Vec<f64>> = Vec::new();
    for i in 0..n {
        let v = if i > 3 && r.chance(1, 5) {
            vs[r.below(i as u64) as usize].clone()
        } else {
            (0..dims)
                .map(|_| ((r.below(9) as f64) - 4.0) / 4.0 + 0.125)
                .collect()
        };
        vs.push(v);
    }
    let ids: Vec<String> = (1..=n).map(|i| i.to_string()).collect();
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
            "CALL vector.put(space: '{name}', ids: [{}], vectors: [{}])",
            ids.join(", "),
            body.join(", ")
        ),
    );
    vs
}

/// The vector seeds' refs and weights from the `seeds` column, in order.
fn vector_seeds(r: &glider::query::QueryResult) -> Vec<(String, f64)> {
    let Value::Text(s) = col(r, "seeds") else {
        panic!()
    };
    let j = glider::value::parse_json(s).unwrap();
    let glider::value::Json::Array(items) = j else {
        panic!()
    };
    let mut out = Vec::new();
    for it in items {
        let glider::value::Json::Object(o) = it else {
            panic!()
        };
        let get = |k: &str| o.iter().find(|(x, _)| x == k).map(|(_, v)| v.clone());
        if matches!(get("from"), Some(glider::value::Json::Text(f)) if f == "vector") {
            let Some(glider::value::Json::Text(rf)) = get("ref") else {
                panic!()
            };
            let w = match get("weight") {
                Some(glider::value::Json::Float(x)) => x,
                Some(glider::value::Json::Int(x)) => x as f64,
                other => panic!("{other:?}"),
            };
            out.push((rf, w));
        }
    }
    out
}

/// Vector seeds are what `vector.search` (a query vector) and
/// `vector.similar` (a node's vector) rank first, ties to the lower id,
/// for every metric, with their scores as weights: cosine and dot the
/// score (a score of 0 or less is not a seed), l2 1 / (1 + distance).
#[test]
fn vector_seeds_are_the_nearest_with_their_scores_as_weights() {
    let mut r = Rng(31);
    for (round, metric) in ["cosine", "dot", "l2", "cosine", "l2", "dot"]
        .iter()
        .enumerate()
    {
        let (mut g, d) = graph(300 + round as u64, 40);
        let n = d.nodes.len();
        let name = format!("s{round}");
        space(&mut g, &mut r, n, &name, metric, 3);
        for _ in 0..10 {
            let top = 1 + r.below(8);
            let (ours, theirs) = if r.chance(1, 2) {
                let q: Vec<String> = (0..3)
                    .map(|_| lit(&Value::Float(((r.below(9) as f64) - 4.0) / 3.0 + 0.0625)))
                    .collect();
                (
                    format!("vector: [{}]", q.join(", ")),
                    format!(
                        "CALL vector.search(space: '{name}', vector: [{}], top: {top})",
                        q.join(", ")
                    ),
                )
            } else {
                let id = 1 + r.below(n as u64);
                (
                    format!("vector_of: {id}"),
                    format!("CALL vector.similar(space: '{name}', id: {id}, top: {top})"),
                )
            };
            let got = ok(
                &mut g,
                &format!("CALL context.retrieve(vector_space: '{name}', {ours}, vector_top: {top}, budget: 60)"),
            );
            let want = ok(&mut g, &theirs);
            let (rows, _) = slices::split(&want).unwrap();
            let expect: Vec<(String, f64)> = rows
                .iter()
                .map(|row| {
                    let s = row[1].as_f64().unwrap();
                    let w = if *metric == "l2" { 1.0 / (1.0 - s) } else { s };
                    (format!("n{}", row[0].as_i64().unwrap()), w)
                })
                .filter(|(_, w)| *w > 0.0)
                .collect();
            assert_eq!(vector_seeds(&got), expect, "{metric} {ours} top {top}");
            assert_eq!(col(&got, "space"), &Value::Text(name.clone()));
            // the end row says what vector.search's says of the space
            let (a, b) = (
                slices::end_of(&got).unwrap(),
                slices::end_of(&want).unwrap(),
            );
            assert_eq!((a.kept, a.revision, a.fresh), (b.kept, b.revision, b.fresh));
        }
    }
}

#[test]
fn indexed_vector_seeds_filter_visibility_before_ranking_and_keep_identity_ties() {
    let mut g = Graph::memory();
    ok(&mut g, "CREATE EXTENSION context");
    ok(&mut g, "CREATE EXTENSION vector");
    ok(
        &mut g,
        "CALL vector.create(space: 'v', dims: 2, metric: 'cosine')",
    );
    let mut ids = Vec::new();
    for i in 0..60 {
        let label = if i < 30 { "Hidden" } else { "Visible" };
        let id = g
            .add_node(
                &[label.into()],
                vec![
                    ("code".into(), Value::Text(format!("c{:02}", 59 - i))),
                    (
                        "group".into(),
                        Value::Text(if i % 2 == 0 { "eligible" } else { "other" }.into()),
                    ),
                ],
            )
            .unwrap();
        ids.push(id);
    }
    let all = ids
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let vectors = vec!["[1, 0]"; ids.len()].join(", ");
    ok(
        &mut g,
        &format!("CALL vector.put(space: 'v', ids: [{all}], vectors: [{vectors}])"),
    );
    ok(&mut g, "CALL vector.index(space: 'v')");
    let base = "vector_space: 'v', vector: [1, 0], vector_top: 2, scope_labels: ['Visible'], identity: 'code', depth: 0, budget: 100";
    let exact = ok(&mut g, &format!("CALL context.retrieve({base})"));
    let indexed = ok(
        &mut g,
        &format!("CALL context.retrieve({base}, vector_probes: 1)"),
    );
    assert_eq!(vector_seeds(&indexed), vector_seeds(&exact));
    assert_eq!(
        vector_seeds(&indexed)
            .iter()
            .map(|x| x.0.as_str())
            .collect::<Vec<_>>(),
        vec!["@code=\"c00\"", "@code=\"c01\""]
    );
    let scoped = format!("{base}, scope_key: 'group', scope_values: ['eligible']");
    let exact = ok(&mut g, &format!("CALL context.retrieve({scoped})"));
    let indexed = ok(
        &mut g,
        &format!("CALL context.retrieve({scoped}, vector_probes: 1)"),
    );
    assert_eq!(vector_seeds(&indexed), vector_seeds(&exact));
    assert_eq!(
        vector_seeds(&indexed)
            .iter()
            .map(|x| x.0.as_str())
            .collect::<Vec<_>>(),
        vec!["@code=\"c01\"", "@code=\"c03\""]
    );
    // The query node is excluded before the shortlist is filled.
    let from = ok(&mut g, &format!("CALL context.retrieve(vector_space: 'v', vector_of: {}, vector_top: 1, vector_probes: 1, scope_labels: ['Visible'], depth: 0)", ids[30]));
    assert_eq!(vector_seeds(&from)[0].0, format!("n{}", ids[31]));
}

#[test]
fn indexed_vector_seeds_require_an_applicable_index_and_default_stays_exact() {
    let mut g = Graph::memory();
    ok(&mut g, "CREATE EXTENSION context");
    ok(&mut g, "CREATE EXTENSION vector");
    ok(
        &mut g,
        "CALL vector.create(space: 'cos', dims: 2, metric: 'cosine')",
    );
    ok(
        &mut g,
        "CALL vector.create(space: 'dot', dims: 2, metric: 'dot')",
    );
    let id = g.add_node(&["Doc".into()], vec![]).unwrap();
    for space in ["cos", "dot"] {
        ok(
            &mut g,
            &format!("CALL vector.put(space: '{space}', ids: [{id}], vectors: [[1, 0]])"),
        );
    }
    let plain = ok(
        &mut g,
        "CALL context.retrieve(vector_space: 'cos', vector: [1, 0])",
    );
    assert_eq!(vector_seeds(&plain)[0].0, format!("n{id}"));
    let e = fails(
        &mut g,
        "CALL context.retrieve(vector_space: 'cos', vector: [1, 0], vector_probes: 1)",
    );
    assert!(e.contains("vector.index"), "{e}");
    let e = fails(
        &mut g,
        "CALL context.retrieve(vector_space: 'dot', vector: [1, 0], vector_probes: 1)",
    );
    assert!(e.contains("cosine"), "{e}");
    for bad in ["0", "65537", "1.5", "'1'"] {
        let e = fails(
            &mut g,
            &format!(
                "CALL context.retrieve(vector_space: 'cos', vector: [1, 0], vector_probes: {bad})"
            ),
        );
        assert!(e.contains("vector_probes"), "{e}");
    }
    ok(&mut g, "CALL vector.index(space: 'cos')");
    let exact = ok(
        &mut g,
        "CALL context.retrieve(vector_space: 'cos', vector: [1, 0])",
    );
    assert_eq!(vector_seeds(&exact), vector_seeds(&plain));
}

#[test]
fn vector_seeds_weigh_together_what_they_are_told_against_the_others() {
    let mut r = Rng(5);
    let (mut g, d) = graph(41, 30);
    space(&mut g, &mut r, d.nodes.len(), "v", "cosine", 3);
    let got = ok(
        &mut g,
        "CALL context.retrieve(seeds: [1, 2], weights: [2, 1], vector_space: 'v', vector_of: 5, vector_top: 4, vector_weight: 3, budget: 80)",
    );
    let total: f64 = vector_seeds(&got).iter().map(|s| s.1).sum();
    // the given weigh 1 and 0.5 (relative to the largest): 1.5 together
    assert!((total - 4.5).abs() < 1e-9, "{total}");
}

#[test]
fn fresh_require_refuses_as_data_and_spaces_that_differ_are_never_mixed() {
    let mut r = Rng(6);
    let (mut g, d) = graph(42, 25);
    let n = d.nodes.len();
    space(&mut g, &mut r, n, "v", "cosine", 3);
    let call =
        "CALL context.retrieve(vector_space: 'v', vector: [1.0, 0.5, 0.25], fresh: 'require')";
    // without the journal the vectors cannot be known fresh
    let refused = ok(&mut g, call);
    assert_eq!(refused.columns, vec![slices::COLUMN.to_string()]);
    let end = slices::end_of(&refused).unwrap();
    assert_eq!(end.reason, Some(Reason::Stale));
    assert!(end.kept.is_some());
    assert!(refused.message.unwrap().contains("not fresh"));
    // with the journal and the space recorded complete, it answers fresh
    ok(&mut g, "CREATE EXTENSION changes");
    ok(&mut g, "CALL vector.drop(space: 'v')");
    space(&mut g, &mut r, n, "v", "cosine", 3);
    ok(&mut g, "CALL vector.complete(space: 'v')");
    let fine = ok(&mut g, call);
    let end = slices::end_of(&fine).unwrap();
    assert_eq!((end.reason, end.fresh), (None, Some(Freshness::Fresh)));
    assert!(end.revision.is_some());
    // a node's vector is the query only within comparable spaces
    space(&mut g, &mut r, n, "w", "cosine", 4);
    let e = fails(
        &mut g,
        "CALL context.retrieve(vector_space: 'v', vector_of: 1, vector_from: 'w')",
    );
    assert!(e.contains("cannot be compared") && e.contains("dim"), "{e}");
    ok(
        &mut g,
        "CALL vector.create(space: 'm', dims: 3, metric: 'cosine', model: 'other')",
    );
    ok(
        &mut g,
        "CALL vector.put(space: 'm', ids: [1], vectors: [[1.0, 0.0, 0.0]])",
    );
    let e = fails(
        &mut g,
        "CALL context.retrieve(vector_space: 'v', vector_of: 1, vector_from: 'm')",
    );
    assert!(
        e.contains("cannot be compared") && e.contains("model"),
        "{e}"
    );
    // seeds are nodes: an edge or key space is refused
    ok(
        &mut g,
        "CALL vector.create(space: 'k', dims: 3, metric: 'cosine', of: 'key')",
    );
    let e = fails(
        &mut g,
        "CALL context.retrieve(vector_space: 'k', vector: [1.0, 0.0, 0.0])",
    );
    assert!(e.contains("seeds are nodes"), "{e}");
    let e = fails(
        &mut g,
        "CALL context.retrieve(vector_space: 'v', vector: [1.0, 0.0])",
    );
    assert!(e.contains("3"), "{e}");
    let e = fails(
        &mut g,
        "CALL context.retrieve(vector_space: 'nope', vector: [1.0, 0.0, 0.0])",
    );
    assert!(e.contains("no vector space 'nope'"), "{e}");
    let e = fails(
        &mut g,
        "CALL context.retrieve(seeds: [1], fresh: 'require', data: true)",
    );
    assert!(e.contains("vector_space"), "{e}");
}

/// What a caller acts on is in columns of the same statement, and a read
/// never writes.
#[test]
fn what_a_caller_acts_on_is_data_and_a_read_never_writes() {
    let mut r = Rng(9);
    let (mut g, d) = graph(43, 60);
    space(&mut g, &mut r, d.nodes.len(), "v", "cosine", 3);
    ok(&mut g, "CALL context.index()");
    let before = g.revision();
    let got = ok(
        &mut g,
        "CALL context.retrieve(seeds: [1], query: 'bolt', vector_space: 'v', vector_of: 2, budget: 120, max_fanout: 3)",
    );
    assert_eq!(g.revision(), before, "a read never writes");
    assert_eq!(
        got.columns,
        [
            "context",
            "nodes",
            "edges",
            "tokens",
            "budget",
            "revision",
            "reached",
            "seeds",
            "left_out",
            "expand",
            "space",
            "statistics",
            "slice"
        ]
    );
    assert_eq!(col(&got, "revision"), &Value::Int(before as i64));
    assert_eq!(col(&got, "budget"), &Value::Int(120));
    let t = text_of(&got);
    assert_eq!(col(&got, "tokens"), &Value::Int(tokens(&t) as i64));
    let Value::Text(left) = col(&got, "left_out") else {
        panic!()
    };
    assert!(
        left.contains("\"why\":[") && left.contains("budget"),
        "{left}"
    );
    // every handle the omission line names is in `expand`, with its counts
    let Value::Text(expand) = col(&got, "expand") else {
        panic!()
    };
    if let Some(line) = t.lines().find(|l| l.starts_with("# more:")) {
        for part in line["# more:".len()..].split(';') {
            let h = part.split_whitespace().next().unwrap();
            assert!(
                expand.contains(&format!("\"ref\":\"{h}\"")),
                "{h} in {expand}"
            );
        }
    }
    let end = slices::end_of(&got).unwrap();
    assert!(end.answered() && end.complete_() && end.kept.is_some());
    // without a space, the end row gives the committed revision read
    let plain = ok(&mut g, "CALL context.retrieve(seeds: [1], data: true)");
    let end = slices::end_of(&plain).unwrap();
    assert_eq!(
        (end.kept, end.revision, end.fresh),
        (None, Some(before), None)
    );
    assert_eq!(col(&plain, "space"), &Value::Null);
}
