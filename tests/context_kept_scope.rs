//! G15, after the first review: what a scoped call returns does not move
//! when only hidden things change, and a scope's text statistics are a
//! kept record (`context.keep_scope`), current after every write, used
//! only for the scope it was kept for.

mod context_common;

use context_common::*;
use glider::graph::Graph;
use glider::value::Value;

fn statistics(r: &glider::query::QueryResult) -> Value {
    col(r, "statistics").clone()
}

/// The reviewer's finding: two writes to a hidden node, of about 2,000
/// and 20,000 bytes, moved the `revision` column by their sizes. Now every
/// byte of the scoped answer stays as it was, and the database's facts
/// come back only when asked for by name.
#[test]
fn writes_to_what_is_hidden_change_nothing_a_scoped_call_returns() {
    let mut g = Graph::memory();
    for s in [
        "CREATE EXTENSION changes",
        "CREATE EXTENSION vector",
        "CREATE EXTENSION context",
    ] {
        ok(&mut g, s);
    }
    let node = |g: &mut Graph, name: &str, plant: i64| {
        g.add_node(
            &["P".to_string()],
            vec![
                ("name".to_string(), Value::Text(name.into())),
                ("plant".to_string(), Value::Int(plant)),
            ],
        )
        .unwrap()
    };
    let a = node(&mut g, "torque seal", 1);
    let b = node(&mut g, "torque bolt", 1);
    let h = node(&mut g, "other tenant", 2);
    g.add_edge(a, b, "X", vec![]).unwrap();
    ok(&mut g, "CALL context.index()");
    ok(&mut g, "CALL vector.create(space: 'v', dims: 2)");
    ok(
        &mut g,
        &format!("CALL vector.put(space: 'v', ids: [{a}, {b}, {h}], vectors: [[1.0, 0.0], [1.0, 1.0], [0.0, 1.0]])"),
    );
    ok(&mut g, "CALL vector.complete(space: 'v')");
    let scope = "scope_key: 'plant', scope_values: [1]";
    for extra in [
        "",
        ", query: 'torque'",
        ", fresh: 'require'",
        ", format: 'rows'",
    ] {
        let call = format!(
            "CALL context.retrieve(seeds: [{a}], budget: 400, vector_space: 'v', vector_of: {a}, {scope}{extra})"
        );
        let before = shown(&run(&mut g, &call), &[], &[]);
        g.set_node_prop(h, "note", Value::Text("x".repeat(2000)))
            .unwrap();
        assert_eq!(before, shown(&run(&mut g, &call), &[], &[]), "{call}");
        g.set_node_prop(h, "note", Value::Text("y torque".repeat(2500)))
            .unwrap();
        ok(
            &mut g,
            &format!("CALL vector.put(space: 'v', ids: [{h}], vectors: [[0.5, 1.0]])"),
        );
        assert_eq!(before, shown(&run(&mut g, &call), &[], &[]), "{call}");
        let r = ok(&mut g, &call);
        let rev = r.columns.iter().position(|c| c == "revision").unwrap();
        assert_eq!(
            r.rows[0][rev],
            Value::Null,
            "withheld under a scope: {call}"
        );
    }
    // asked for by name, the database's facts are given
    let r = ok(
        &mut g,
        &format!("CALL context.retrieve(seeds: [{a}], {scope}, database_facts: true)"),
    );
    assert_eq!(col(&r, "revision"), &Value::Int(g.revision() as i64));
    let end = glider::ext::slices::end_of(&r).unwrap();
    assert_eq!(end.revision, Some(g.revision()));
    // without a scope there is nothing to hide: given as before
    let r = ok(
        &mut g,
        &format!("CALL context.retrieve(seeds: [{a}], data: true)"),
    );
    assert_eq!(col(&r, "revision"), &Value::Int(g.revision() as i64));
}

/// The kept statistics of a scope are what counting them gives, after
/// every kind of write, a rollback, `CLEAR` and building the index again;
/// a record kept for one scope is used for that scope (whatever the order
/// it was named in) and no other.
#[test]
fn kept_scope_statistics_stay_what_counting_gives_and_serve_only_their_scope() {
    let mut r = Rng(77);
    let d = generate(&mut r, 60, true);
    let mut g = Graph::memory();
    load(&mut g, &d);
    ok(&mut g, "CREATE EXTENSION context");
    ok(&mut g, "CALL context.index()");
    let scopes = [
        "scope_labels: ['A', 'B']",
        "scope_key: 'group', scope_values: [1, 'g1', 0.0]",
        "scope_labels: ['C'], scope_key: 'group', scope_values: [2]",
    ];
    for s in scopes {
        ok(&mut g, &format!("CALL context.keep_scope({s})"));
    }
    let kept = |g: &mut Graph| -> Vec<(String, i64, i64)> {
        let r = ok(g, "CALL context.scopes()");
        let mut v: Vec<(String, i64, i64)> = r
            .rows
            .iter()
            .map(|row| {
                (
                    row[0].to_string(),
                    row[1].as_i64().unwrap(),
                    row[2].as_i64().unwrap(),
                )
            })
            .collect();
        v.sort();
        v
    };
    let recount = |g: &mut Graph| -> Vec<(String, i64, i64)> {
        let mut out = Vec::new();
        for s in scopes {
            ok(g, &format!("CALL context.drop_scope({s})"));
            let r = ok(g, &format!("CALL context.keep_scope({s})"));
            out.push((
                r.rows[0][0].to_string(),
                r.rows[0][1].as_i64().unwrap(),
                r.rows[0][2].as_i64().unwrap(),
            ));
        }
        out.sort();
        out
    };
    let n = d.nodes.len() as u64;
    for step in 0..200 {
        let id = 1 + r.below(n + 5);
        let w = r.below(9);
        let res = match w {
            0 => g.set_node_prop(
                id,
                "text",
                Value::Text(format!("{} {}", r.pick(WORDS), r.pick(WORDS))),
            ),
            1 => g.set_node_prop(id, "group", Value::Int(r.below(3) as i64)),
            2 => g.set_node_prop(id, "group", Value::Float(r.below(2) as f64)),
            3 => g.unset_node_prop(id, "group"),
            4 => g.add_label(id, r.pick(LABELS)),
            5 => g.remove_label(id, r.pick(LABELS)),
            6 => g.delete_node(id).map(|_| ()),
            7 => g
                .add_node(
                    &[r.pick(LABELS).to_string()],
                    vec![
                        (
                            "name".to_string(),
                            Value::Text(format!("{} new", r.pick(WORDS))),
                        ),
                        ("group".to_string(), Value::Text("g1".into())),
                    ],
                )
                .map(|_| ()),
            _ => {
                // a transaction that changes things and is rolled back
                g.begin().unwrap();
                let _ = g.set_node_prop(id, "group", Value::Int(1));
                let _ = g.add_label(id, "A");
                g.rollback()
            }
        };
        let _ = res;
        if step % 20 == 19 {
            let k = kept(&mut g);
            assert_eq!(k, recount(&mut g), "step {step}");
        }
    }
    // a record serves its scope, named in any order, and no other
    let call = |s: &str| format!("CALL context.retrieve(query: 'bolt seal', {s})");
    assert_eq!(
        statistics(&ok(&mut g, &call("scope_labels: ['B', 'A', 'A']"))),
        Value::Text("kept".into())
    );
    assert_eq!(
        statistics(&ok(
            &mut g,
            &call("scope_key: 'group', scope_values: [0.0, 'g1', 1]")
        )),
        Value::Text("kept".into())
    );
    for other in [
        "scope_labels: ['A']",
        "scope_key: 'group', scope_values: [1, 'g1', 0]",
        "scope_key: 'group', scope_values: [1, 'g1']",
        "scope_labels: ['C', 'D'], scope_key: 'group', scope_values: [2]",
    ] {
        let r = run(&mut g, &call(other));
        if let Ok(r) = r {
            assert_eq!(statistics(&r), Value::Text("counted".into()), "{other}");
        }
    }
    // without words, or without a scope, there are no scope statistics
    assert_eq!(
        statistics(&ok(
            &mut g,
            "CALL context.retrieve(seeds: [1], scope_labels: ['A', 'B'])"
        )),
        Value::Null
    );
    // building the index again, dropping it and CLEAR take the records away
    ok(&mut g, "CALL context.index()");
    assert!(kept(&mut g).is_empty());
    for s in scopes {
        ok(&mut g, &format!("CALL context.keep_scope({s})"));
    }
    ok(&mut g, "CLEAR");
    assert!(kept(&mut g).is_empty());
    ok(&mut g, "CALL context.keep_scope(scope_labels: ['A'])");
    ok(&mut g, "CALL context.unindex()");
    assert!(kept(&mut g).is_empty());
    let e = fails(&mut g, "CALL context.keep_scope(scope_labels: ['A'])");
    assert!(e.contains("no text index"), "{e}");
    let e = fails(&mut g, "CALL context.keep_scope()");
    assert!(e.contains("give the scope"), "{e}");
}
