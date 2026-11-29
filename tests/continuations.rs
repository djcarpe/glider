//! A continuation never ends as complete when rows that should follow it
//! exist (docs/EXTENSIONS.md, "What a cursor is good for").
//!
//! One harness for every procedure that answers in slices from the graph
//! as it is now. For each, and several slice sizes: take the first slice;
//! apply one change around the row it stopped at (delete it, change it so
//! that it stops qualifying, make the row before it stop qualifying, add a
//! row that sorts before it, add one that sorts after it, delete the last
//! row); continue to the end. The reference is the whole answer asked
//! afresh, in one slice, on the changed graph, and the documented order of
//! its rows: every row of it that sorts after the row the first slice
//! stopped at is in the slices that followed, none is given twice, and the
//! last end row does not say fresh. Where the documents say a
//! continuation is refused instead (an answer whose rows are in an order
//! worked out from the graph at each call, once the graph is not the one
//! it read: `moved`), the harness expects exactly that refusal.

use std::cmp::Ordering;
use std::collections::BTreeSet;

use glider::ext::slices::{self, End};
use glider::graph::Graph;
use glider::query::{self, QueryResult};
use glider::value::Value;

fn q(g: &mut Graph, src: &str) -> QueryResult {
    query::execute(g, src).unwrap_or_else(|e| panic!("{src}: {e}"))
}

fn ids(g: &mut Graph, src: &str) -> Vec<u64> {
    q(g, src)
        .rows
        .iter()
        .map(|r| r[0].as_i64().unwrap() as u64)
        .collect()
}

/// A part of a sort key.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum K {
    I(i64),
    S(String),
}

type Key = Vec<K>;

fn int(v: &Value) -> i64 {
    match v {
        Value::Int(n) => *n,
        Value::Bool(b) => *b as i64,
        Value::Null => 0,
        Value::Text(t) => t.trim_start_matches(['n', 'e']).parse().unwrap_or(0),
        v => panic!("not a number: {v:?}"),
    }
}

fn text(v: &Value) -> String {
    match v {
        Value::Text(t) => t.clone(),
        v => v.to_string(),
    }
}

fn col(cols: &[String], name: &str) -> usize {
    cols.iter()
        .position(|c| c == name)
        .unwrap_or_else(|| panic!("no column {name} in {cols:?}"))
}

/// One sliced procedure, as the harness drives it.
struct Proc {
    name: &'static str,
    /// The call, with `{limit}` and `{after}` (`, after: ...`) to fill in.
    call: String,
    /// The refusal the documents say a continuation over a changed graph
    /// gets instead: `moved` (rows in an order worked out at each call),
    /// `replaced` (an `embed` run, whose answer is its own progress).
    refused: Option<&'static str>,
    /// The row's sort key in the documented order, from its own columns.
    key: Box<dyn Fn(&[String], &[Value]) -> Key>,
    /// Rows that are not part of the order (summary rows).
    skip: Box<dyn Fn(&[String], &[Value]) -> bool>,
    /// The node a row is about, for the changes.
    node: Box<dyn Fn(&[String], &[Value]) -> u64>,
    /// The six changes, as writes: delete the node, make it stop
    /// qualifying, make one before it stop qualifying, add one that sorts
    /// before it, add one that sorts after it, delete the last.
    delete: Box<dyn Fn(&mut Graph, u64)>,
    disqualify: Box<dyn Fn(&mut Graph, u64)>,
    add_before: Box<dyn Fn(&mut Graph, u64)>,
    add_after: Box<dyn Fn(&mut Graph)>,
}

const CHANGES: [&str; 6] = [
    "delete the anchor",
    "the anchor stops qualifying",
    "the row before stops qualifying",
    "a row sorting before it comes",
    "a row sorting after it comes",
    "the last row is deleted",
];

/// What a call answered: its own rows and end row, or an error.
fn ask(g: &mut Graph, src: &str) -> Result<(Vec<String>, Vec<Vec<Value>>, End, String), String> {
    match query::execute(g, src) {
        Ok(r) => {
            let (rows, end) = slices::split(&r).unwrap_or_else(|| panic!("{src}: no end row"));
            let mut cols = r.columns.clone();
            cols.pop();
            Ok((cols, rows, end, r.message.unwrap_or_default()))
        }
        Err(e) => Err(e.to_string()),
    }
}

fn lit(v: &Value) -> String {
    match v {
        Value::Int(n) => n.to_string(),
        Value::Text(t) => format!("'{t}'"),
        v => panic!("not a cursor: {v:?}"),
    }
}

/// The graph every procedure is asked about: spare nodes and proto
/// stations first (low ids, not qualifying), then stations of four designs
/// with parts of three kinds, chains along R, a kept colouring and a kept
/// dictionary, vectors, and the change journal.
fn graph() -> (Graph, u64) {
    let mut g = Graph::memory();
    for e in ["changes", "structure", "check", "vector", "embed"] {
        q(&mut g, &format!("CREATE EXTENSION {e}"));
    }
    let since = g.revision();
    for i in 0..8 {
        q(&mut g, &format!("CREATE (:Spare {{i: {i}}})"));
        station(&mut g, "Proto", 100 + i, 2 + i % 4);
        // a chain that is not one yet: two ways out
        q(
            &mut g,
            &format!("CREATE (:Cs {{i: {i}}}), (:Cx {{i: {i}, broken: true}}), (:Ce {{i: {i}}})"),
        );
    }
    for (x, s, e) in [("Cx", "Cs", "Ce")] {
        let xs = ids(
            &mut g,
            &format!("MATCH (n:{x}) RETURN id(n) ORDER BY id(n)"),
        );
        let ss = ids(
            &mut g,
            &format!("MATCH (n:{s}) RETURN id(n) ORDER BY id(n)"),
        );
        let es = ids(
            &mut g,
            &format!("MATCH (n:{e}) RETURN id(n) ORDER BY id(n)"),
        );
        for i in 0..xs.len() {
            g.add_edge(ss[i], xs[i], "R", vec![]).unwrap();
            g.add_edge(xs[i], es[i], "R", vec![]).unwrap();
            g.add_edge(xs[i], es[(i + 1) % es.len()], "R", vec![])
                .unwrap();
        }
    }
    for i in 0..24 {
        station(&mut g, "Station", i, 2 + i % 4);
        q(&mut g, &format!("CREATE (:Spare {{i: {}}})", 10 + i));
        chain(&mut g, i);
    }
    // one long chain, for its expansion
    let mut prev = g.add_node(&["Ls".into()], vec![]).unwrap();
    for _ in 0..30 {
        let x = g.add_node(&["Lx".into()], vec![]).unwrap();
        g.add_edge(prev, x, "L", vec![]).unwrap();
        prev = x;
    }
    let end = g.add_node(&["Le".into()], vec![]).unwrap();
    g.add_edge(prev, end, "L", vec![]).unwrap();
    // the first spares are not orphans: they have an edge
    let spares = ids(&mut g, "MATCH (n:Spare) RETURN id(n) ORDER BY id(n)");
    let st = ids(
        &mut g,
        "MATCH (s:Station) RETURN id(s) ORDER BY id(s) LIMIT 1",
    )[0];
    for &sp in &spares[..4] {
        g.add_edge(sp, st, "SEEN", vec![]).unwrap();
    }
    q(
        &mut g,
        "CALL structure.colors(depth: 1, labels: ['Station'], store: 'k')",
    );
    q(
        &mut g,
        "CALL structure.plan(types: ['HAS'], labels: ['Station'], store: 'd')",
    );
    q(
        &mut g,
        "CALL vector.create(space: 's', dims: 2, labels: ['Spare'])",
    );
    // vectors for the first spares, so that only the rest are missing
    let spares = ids(&mut g, "MATCH (n:Spare) RETURN id(n) ORDER BY id(n)");
    let some: Vec<String> = spares[..8].iter().map(|i| i.to_string()).collect();
    let vs: Vec<&str> = some.iter().map(|_| "[1, 0]").collect();
    q(
        &mut g,
        &format!(
            "CALL vector.put(space: 's', ids: [{}], vectors: [{}])",
            some.join(", "),
            vs.join(", ")
        ),
    );
    // vectors for every node, as the source of the embedding runs
    q(
        &mut g,
        "CALL embed.fastrp(space: 'P', dims: 4, iterations: 1, seed: 1)",
    );
    for name in ["b", "d", "f", "h", "j"] {
        q(
            &mut g,
            &format!("CALL vector.create(space: '{name}', dims: 2)"),
        );
    }
    (g, since)
}

/// A station of `parts` parts, each of a kind of its own.
fn station(g: &mut Graph, label: &str, i: i64, parts: i64) {
    let mut src = format!("CREATE (s:{label} {{code: 'S{i}'}})");
    for p in 0..parts {
        let kind = ["Part", "Bolt", "Nut"][(p % 3) as usize];
        src.push_str(&format!(
            ", (s)-[:HAS]->(:{kind} {{k: {p}, v: {}}})",
            i * 10 + p
        ));
    }
    q(g, &src);
}

fn chain(g: &mut Graph, i: i64) {
    let s = g
        .add_node(&["Cs".into()], vec![("i".into(), Value::Int(i))])
        .unwrap();
    let x = g
        .add_node(&["Cx".into()], vec![("i".into(), Value::Int(i))])
        .unwrap();
    let e = g
        .add_node(&["Ce".into()], vec![("i".into(), Value::Int(i))])
        .unwrap();
    g.add_edge(s, x, "R", vec![]).unwrap();
    g.add_edge(x, e, "R", vec![]).unwrap();
}

fn delete_node(g: &mut Graph, n: u64) {
    q(g, &format!("MATCH (n) WHERE id(n) = {n} DETACH DELETE n"));
}

fn relabel(g: &mut Graph, n: u64, from: &str, to: &str) {
    g.add_label(n, to).unwrap();
    g.remove_label(n, from).unwrap();
}

/// Delete `n`'s edges (out of it, or every one), `at_most` of them.
fn unlink(g: &mut Graph, n: u64, dir: glider::graph::Dir, at_most: usize) {
    let mut edges = Vec::new();
    g.for_each_adj(n, dir, None, |a| edges.push(a.edge));
    for e in edges.into_iter().take(at_most) {
        g.delete_edge(e).unwrap();
    }
}

/// The first node of `label` with an id below `n`, to make qualify.
fn below(g: &mut Graph, label: &str, n: u64) -> Option<u64> {
    ids(g, &format!("MATCH (x:{label}) RETURN id(x) ORDER BY id(x)"))
        .into_iter()
        .find(|&x| x < n)
}

fn by_id(c: &str) -> Box<dyn Fn(&[String], &[Value]) -> Key> {
    let c = c.to_string();
    Box::new(move |cols, r| vec![K::I(int(&r[col(cols, &c)]))])
}

fn node_at(c: &str) -> Box<dyn Fn(&[String], &[Value]) -> u64> {
    let c = c.to_string();
    Box::new(move |cols, r| int(&r[col(cols, &c)]) as u64)
}

fn no_skip() -> Box<dyn Fn(&[String], &[Value]) -> bool> {
    Box::new(|_, _| false)
}

/// The station-shaped changes, for every procedure about stations.
fn station_changes() -> (
    Box<dyn Fn(&mut Graph, u64)>,
    Box<dyn Fn(&mut Graph, u64)>,
    Box<dyn Fn(&mut Graph, u64)>,
    Box<dyn Fn(&mut Graph)>,
) {
    // A row that is not about one node (a template, a pattern, a
    // candidate) is changed through the last station.
    fn pick(g: &mut Graph, n: u64) -> u64 {
        if n != 0 {
            return n;
        }
        ids(
            g,
            "MATCH (s:Station) RETURN id(s) ORDER BY id(s) DESC LIMIT 1",
        )[0]
    }
    (
        Box::new(|g, n| {
            let n = pick(g, n);
            delete_node(g, n)
        }),
        Box::new(|g, n| {
            let n = pick(g, n);
            relabel(g, n, "Station", "Gone")
        }),
        Box::new(|g, n| {
            let n = if n == 0 { u64::MAX } else { n };
            if let Some(p) = below(g, "Proto", n) {
                relabel(g, p, "Proto", "Station");
            }
        }),
        Box::new(|g| station(g, "Station", 900, 3)),
    )
}

fn procs(g: &mut Graph, since: u64) -> Vec<Proc> {
    let stations = "labels: ['Station']";
    let hier = "types: ['HAS'], labels: ['Station']";
    // the template with most instances, and its roots
    let r = q(g, &format!("CALL structure.templates({hier})"));
    let (cols, rows) = (r.columns.clone(), r.rows.clone());
    let t = text(&rows[0][col(&cols, "template")]);
    let rd = q(g, "CALL structure.templates(dictionary: 'd')");
    let td = text(&rd.rows[0][col(&rd.columns, "template")]);
    let roots: Vec<String> = {
        let r = q(
            g,
            &format!("CALL structure.templates({hier}, instances: '{t}')"),
        );
        r.rows
            .iter()
            .filter(|row| row[1] != Value::Null)
            .map(|row| int(&row[1]).to_string())
            .collect()
    };
    let head = ids(g, "MATCH (x:Lx) RETURN id(x) ORDER BY id(x) LIMIT 1")[0];
    let template_order = {
        let cols = cols.clone();
        let order: Vec<(String, Key)> = rows
            .iter()
            .filter(|r| r[0] != Value::Null)
            .map(|r| {
                (
                    text(&r[col(&cols, "template")]),
                    vec![
                        K::I(-int(&r[col(&cols, "saving_tokens")])),
                        K::S(text(&r[col(&cols, "template")])),
                    ],
                )
            })
            .collect();
        move |id: &str| -> Key {
            order
                .iter()
                .find(|(t, _)| t == id)
                .map(|(_, k)| k.clone())
                .unwrap_or_else(|| vec![K::I(i64::MAX), K::S(id.into())])
        }
    };
    let order_star = std::rc::Rc::new(template_order);
    let o2 = order_star.clone();
    let mut out = Vec::new();
    let s = station_changes;
    let (d, dq, ab, aa) = s();
    out.push(Proc {
        name: "structure.colors",
        call: format!("CALL structure.colors(depth: 1, {stations}, limit: {{limit}}{{after}})"),
        refused: None,
        key: by_id("id"),
        skip: no_skip(),
        node: node_at("id"),
        delete: d,
        disqualify: dq,
        add_before: ab,
        add_after: aa,
    });
    let (d, dq, ab, aa) = s();
    out.push(Proc {
        name: "structure.classes",
        call: format!("CALL structure.classes(by: 'neighbours', {stations}, keys: ['code'], min_size: 1, limit: {{limit}}{{after}})"),
        refused: Some("moved"),
        key: Box::new(|c, r| vec![K::I(-int(&r[col(c, "size")])), K::I(int(&r[col(c, "first")]))]),
        skip: no_skip(),
        node: node_at("first"),
        delete: d,
        disqualify: dq,
        add_before: ab,
        add_after: aa,
    });
    let (d, dq, ab, aa) = s();
    out.push(Proc {
        name: "structure.read",
        call: "CALL structure.read(name: 'k', limit: {limit}{after})".into(),
        refused: None,
        key: by_id("id"),
        skip: no_skip(),
        node: node_at("id"),
        delete: d,
        disqualify: dq,
        add_before: ab,
        add_after: aa,
    });
    let (d, dq, ab, aa) = s();
    out.push(Proc {
        name: "structure.templates",
        call: format!("CALL structure.templates({hier}, limit: {{limit}}{{after}})"),
        refused: Some("moved"),
        key: Box::new(|c, r| {
            vec![
                K::I(-int(&r[col(c, "saving_tokens")])),
                K::S(text(&r[col(c, "template")])),
            ]
        }),
        skip: no_skip(),
        // a root of the template: its first instance
        node: Box::new(|_, _| 0),
        delete: d,
        disqualify: dq,
        add_before: ab,
        add_after: aa,
    });
    for (name, call) in [
        ("structure.templates(instances:)", format!("CALL structure.templates({hier}, instances: '{t}', limit: {{limit}}{{after}})")),
        ("structure.templates(dictionary:, instances:)", format!("CALL structure.templates(dictionary: 'd', instances: '{td}', limit: {{limit}}{{after}})")),
    ] {
        let (d, dq, ab, aa) = s();
        out.push(Proc {
            name: Box::leak(name.to_string().into_boxed_str()),
            call,
            refused: Some("moved"),
            key: by_id("root"),
            skip: no_skip(),
            node: node_at("root"),
            delete: d,
            disqualify: dq,
            add_before: ab,
            add_after: aa,
        });
    }
    let (d, dq, ab, aa) = s();
    out.push(Proc {
        name: "structure.templates(instances: '*')",
        call: format!(
            "CALL structure.templates({hier}, instances: '*', limit: {{limit}}{{after}})"
        ),
        refused: Some("moved"),
        key: Box::new(move |c, r| {
            let mut k = order_star(&text(&r[col(c, "template")]));
            k.push(K::I(int(&r[col(c, "root")])));
            k
        }),
        skip: no_skip(),
        node: node_at("root"),
        delete: d,
        disqualify: dq,
        add_before: ab,
        add_after: aa,
    });
    // `grouped: true` gives up to 100,000 roots a call, so it takes
    // more than one slice only on graphs larger than this one; it is of
    // the refused kind by the same rule as the other forms of `templates`.
    let _ = o2;
    let (d, dq, ab, aa) = s();
    out.push(Proc {
        name: "structure.paths",
        call: format!("CALL structure.paths({hier}, limit: {{limit}}{{after}})"),
        refused: Some("moved"),
        key: Box::new(|c, r| {
            vec![
                K::I(1 - int(&r[col(c, "maximal")])),
                K::I(-int(&r[col(c, "hops")])),
                K::I(-int(&r[col(c, "paths")])),
                K::S(text(&r[col(c, "path")])),
            ]
        }),
        skip: no_skip(),
        node: Box::new(|_, _| 0),
        delete: d,
        disqualify: dq,
        add_before: ab,
        add_after: aa,
    });
    let (d, dq, ab, aa) = s();
    out.push(Proc {
        name: "structure.plan",
        call: format!("CALL structure.plan({hier}, limit: {{limit}}{{after}})"),
        refused: Some("moved"),
        key: Box::new(|c, r| {
            vec![
                K::I(-int(&r[col(c, "chosen")])),
                K::I(-int(&r[col(c, "saving_tokens")])),
                K::S(text(&r[col(c, "id")])),
            ]
        }),
        skip: Box::new(|c, r| text(&r[col(c, "kind")]) == "total"),
        node: Box::new(|_, _| 0),
        delete: d,
        disqualify: dq,
        add_before: ab,
        add_after: aa,
    });
    let (d, dq, ab, aa) = s();
    out.push(Proc {
        name: "structure.expand(of: template)",
        call: format!(
            "CALL structure.expand(of: '{t}', root: [{}], {hier}, limit: {{limit}}{{after}})",
            roots.join(", ")
        ),
        refused: None,
        // the caller's order of roots, then each instance's own rows
        key: {
            let roots: Vec<i64> = roots.iter().map(|r| r.parse().unwrap()).collect();
            Box::new(move |c, r| {
                let root = int(&r[col(c, "root")]);
                vec![K::I(roots.iter().position(|&x| x == root).unwrap() as i64)]
            })
        },
        skip: no_skip(),
        node: node_at("root"),
        delete: d,
        disqualify: dq,
        add_before: ab,
        add_after: aa,
    });
    out.push(Proc {
        name: "structure.paths(kind: 'chains')",
        call: "CALL structure.paths(kind: 'chains', types: ['R'], limit: {limit}{after})".into(),
        refused: None,
        key: Box::new(|c, r| {
            vec![K::I(
                text(&r[col(c, "chain")])
                    .trim_start_matches("chain:")
                    .parse()
                    .unwrap(),
            )]
        }),
        skip: no_skip(),
        node: Box::new(|c, r| {
            text(&r[col(c, "chain")])
                .trim_start_matches("chain:")
                .parse()
                .unwrap()
        }),
        delete: Box::new(delete_node),
        // a second way out: no longer a chain
        disqualify: Box::new(|g, x| {
            let e = ids(g, "MATCH (e:Ce) RETURN id(e) ORDER BY id(e) LIMIT 1")[0];
            g.add_edge(x, e, "R", vec![]).unwrap();
        }),
        // a broken chain below it loses one of its two ways out
        add_before: Box::new(|g, x| {
            if let Some(b) = ids(
                g,
                "MATCH (x:Cx) WHERE x.broken = true RETURN id(x) ORDER BY id(x)",
            )
            .into_iter()
            .find(|&b| b < x)
            {
                unlink(g, b, glider::graph::Dir::Out, 1);
                q(g, &format!("MATCH (x) WHERE id(x) = {b} REMOVE x.broken"));
            }
        }),
        add_after: Box::new(|g| chain(g, 900)),
    });
    out.push(Proc {
        name: "structure.expand(of: chain)",
        call: format!(
            "CALL structure.expand(of: 'chain:{head}', types: ['L'], limit: {{limit}}{{after}})"
        ),
        refused: Some("moved"),
        key: Box::new(|_, _| vec![]),
        skip: no_skip(),
        node: node_at("id"),
        delete: Box::new(|g, _| {
            let x = ids(g, "MATCH (x:Lx) RETURN id(x) ORDER BY id(x)");
            delete_node(g, x[x.len() / 2]);
        }),
        disqualify: Box::new(|g, n| {
            q(
                g,
                &format!("MATCH (n) WHERE id(n) = {n} SET n.changed = true"),
            );
        }),
        add_before: Box::new(|g, _| {
            let x = ids(g, "MATCH (x:Lx) RETURN id(x) ORDER BY id(x)");
            q(
                g,
                &format!("MATCH (n) WHERE id(n) = {} SET n.changed = true", x[0]),
            );
        }),
        add_after: Box::new(|g| {
            q(g, "CREATE (:Unrelated)");
        }),
    });
    let spare_changes = || -> (
        Box<dyn Fn(&mut Graph, u64)>,
        Box<dyn Fn(&mut Graph, u64)>,
        Box<dyn Fn(&mut Graph, u64)>,
        Box<dyn Fn(&mut Graph)>,
    ) {
        (
            Box::new(delete_node),
            // an edge: no longer an orphan, and given a vector: not missing
            Box::new(|g, n| {
                let s = ids(g, "MATCH (s:Station) RETURN id(s) ORDER BY id(s) LIMIT 1")[0];
                g.add_edge(n, s, "SEEN", vec![]).unwrap();
                q(g, &format!("CALL vector.put(space: 's', ids: [{n}], vectors: [[0, 1]])"));
            }),
            // the lowest spare, which has a vector and an edge, loses both
            // (missing and an orphan now, below every row of the first slice)
            Box::new(|g, _| {
                let low = ids(g, "MATCH (s:Spare) RETURN id(s) ORDER BY id(s) LIMIT 1")[0];
                q(g, &format!("CALL vector.delete(space: 's', ids: [{low}])"));
                unlink(g, low, glider::graph::Dir::Both, usize::MAX);
            }),
            Box::new(|g| {
                q(g, "CREATE (:Spare {i: 900})");
            }),
        )
    };
    let (d, dq, ab, aa) = spare_changes();
    out.push(Proc {
        name: "check.run",
        call: "CALL check.run(checks: ['orphans'], labels: ['Spare'], limit: {limit}{after})"
            .into(),
        refused: None,
        key: by_id("id"),
        skip: Box::new(|c, r| text(&r[col(c, "severity")]) == "summary"),
        node: node_at("id"),
        delete: d,
        disqualify: dq,
        add_before: ab,
        add_after: aa,
    });
    let (d, dq, ab, aa) = spare_changes();
    out.push(Proc {
        name: "vector.stale",
        call: "CALL vector.stale(space: 's', limit: {limit}{after})".into(),
        refused: None,
        key: Box::new(|c, r| {
            vec![
                K::I((text(&r[col(c, "state")]) == "missing") as i64),
                K::I(int(&r[0])),
            ]
        }),
        skip: no_skip(),
        node: Box::new(|_, r| int(&r[0]) as u64),
        delete: d,
        disqualify: dq,
        add_before: ab,
        add_after: aa,
    });
    let (d, dq, ab, aa) = spare_changes();
    out.push(Proc {
        name: "changes.since",
        call: format!(
            "CALL changes.since(revision: {since}, kinds: ['node'], limit: {{limit}}{{after}})"
        ),
        refused: None,
        key: by_id("id"),
        skip: no_skip(),
        node: node_at("id"),
        delete: d,
        disqualify: dq,
        add_before: ab,
        add_after: aa,
    });
    // `embed`'s runs answer with their own progress, not rows read from
    // the graph: their continuation after a change of a node, an edge or a
    // space is refused as `replaced`.
    for run in [
        "CALL embed.fastrp(space: 'E', dims: 4, iterations: 2, seed: 3, labels: ['Station'], limit: {limit}{after})",
        "CALL embed.propagate(space: 'E2', from: 'P', labels: ['Station'], limit: {limit}{after})",
        "CALL embed.pool(space: 'E3', from: 'P', by: 'property', key: 'code', labels: ['Station'], limit: {limit}{after})",
        "CALL embed.edges(space: 'E4', from: 'P', types: ['HAS'], limit: {limit}{after})",
    ] {
        let (d, dq, ab, aa) = s();
        out.push(Proc {
            name: Box::leak(run.split('(').next().unwrap().trim_start_matches("CALL ").to_string().into_boxed_str()),
            call: run.to_string(),
            refused: Some("replaced"),
            key: Box::new(|_, _| vec![]),
            skip: no_skip(),
            node: Box::new(|_, _| 0),
            delete: d,
            disqualify: dq,
            add_before: ab,
            add_after: aa,
        });
    }
    // spaces are named, not nodes: the node is the row's place
    out.push(Proc {
        name: "vector.spaces",
        call: "CALL vector.spaces(limit: {limit}{after})".into(),
        refused: None,
        key: Box::new(|c, r| vec![K::S(text(&r[col(c, "space")]))]),
        skip: no_skip(),
        node: Box::new(|c, r| text(&r[col(c, "space")]).as_bytes()[0] as u64),
        delete: Box::new(|g, n| {
            let name = (n as u8 as char).to_string();
            q(g, &format!("CALL vector.drop(space: '{name}')"));
        }),
        disqualify: Box::new(|g, n| {
            let name = (n as u8 as char).to_string();
            q(g, &format!("CALL vector.drop(space: '{name}')"));
        }),
        add_before: Box::new(|g, n| {
            let name = format!("{}0", ((n as u8) - 1) as char);
            q(g, &format!("CALL vector.create(space: '{name}', dims: 3)"));
        }),
        add_after: Box::new(|g| {
            q(g, "CALL vector.create(space: 'zz', dims: 3)");
        }),
    });
    out
}

/// Run one case: the first slice, one change, the rest; what is wrong with
/// it, if anything.
fn case(p: &Proc, limit: usize, change: usize) -> Result<&'static str, String> {
    let (mut g, since) = graph();
    let _ = since;
    let first = p
        .call
        .replace("{limit}", &limit.to_string())
        .replace("{after}", "");
    let whole = p.call.replace("{limit}", "9999").replace("{after}", "");
    let (cols, rows, e1, _) = ask(&mut g, &first).map_err(|e| format!("first slice: {e}"))?;
    let Some(next) = e1.next.clone() else {
        return Ok("one slice");
    };
    let own: Vec<&Vec<Value>> = rows.iter().filter(|r| !(p.skip)(&cols, r)).collect();
    let Some(anchor) = own.last().map(|r| (p.key)(&cols, r)) else {
        return Ok("no rows in the first slice");
    };
    let anchor_row = own.last().unwrap().to_vec();
    let node = (p.node)(&cols, &anchor_row);
    // the last row of the whole answer, before the change
    let last_node = {
        let (c, r, _, _) = ask(&mut g, &whole).map_err(|e| format!("whole: {e}"))?;
        let r: Vec<_> = r.into_iter().filter(|x| !(p.skip)(&c, x)).collect();
        r.last().map(|x| (p.node)(&c, x)).unwrap_or(node)
    };
    let written = g.log_end();
    match change {
        0 => (p.delete)(&mut g, node),
        1 => (p.disqualify)(&mut g, node),
        2 => {
            let before = own.len().checked_sub(2).map(|i| (p.node)(&cols, own[i]));
            match before {
                Some(b) => (p.disqualify)(&mut g, b),
                None => (p.disqualify)(&mut g, node),
            }
        }
        3 => (p.add_before)(&mut g, node),
        4 => (p.add_after)(&mut g),
        _ => (p.delete)(&mut g, last_node),
    }
    if g.log_end() == written {
        return Err(format!("the change '{}' wrote nothing", CHANGES[change]));
    }
    // the rest of the answer
    let mut got: Vec<Vec<Value>> = Vec::new();
    let mut after = Some(next);
    let mut last = e1;
    let mut cont_cols = cols.clone();
    while let Some(c) = after {
        let src = p
            .call
            .replace("{limit}", &limit.to_string())
            .replace("{after}", &format!(", after: {}", lit(&c)));
        match ask(&mut g, &src) {
            Err(e) => {
                // a continuation may fail where the whole answer would
                return match ask(&mut g, &whole) {
                    Err(_) => Ok("an error, as the whole answer is"),
                    Ok(_) => {
                        // expand: a later root is not an instance now
                        if e.contains("is not an instance") {
                            Ok("an error naming the root")
                        } else {
                            Err(format!("an error the whole answer does not give: {e}"))
                        }
                    }
                };
            }
            Ok((c2, rows, end, msg)) => {
                if !end.answered() {
                    let json = end.json();
                    if let Some(why) = p.refused {
                        if json.contains(&format!("\"reason\":\"{why}\"")) {
                            return Ok(if why == "moved" {
                                "refused: moved"
                            } else {
                                "refused: replaced"
                            });
                        }
                    }
                    return Err(format!("refused unexpectedly: {json} {msg}"));
                }
                if !rows.is_empty() {
                    cont_cols = c2;
                }
                got.extend(rows.into_iter().filter(|r| !(p.skip)(&cont_cols, r)));
                after = end.next.clone();
                last = end;
            }
        }
    }
    if let Some(why) = p.refused {
        return Err(format!(
            "continued ({} rows) where the documents say a continuation over a changed graph is refused as {why}",
            got.len()
        ));
    }
    // the reference: the whole answer now, its rows after the anchor
    let (rc, rr, _, _) = match ask(&mut g, &whole) {
        Ok(x) => x,
        Err(_) => return Ok("the whole answer is an error now"),
    };
    let want: Vec<Vec<Value>> = rr
        .into_iter()
        .filter(|r| !(p.skip)(&rc, r))
        .filter(|r| (p.key)(&rc, r).cmp(&anchor) == Ordering::Greater)
        .collect();
    let mut seen = BTreeSet::new();
    for r in &got {
        let k = format!("{r:?}");
        if !seen.insert(k) {
            return Err(format!("a row given twice: {r:?}"));
        }
    }
    let missing: Vec<&Vec<Value>> = want.iter().filter(|r| !got.contains(r)).collect();
    if !missing.is_empty() {
        return Err(format!(
            "{} of {} rows after the anchor are missing (got {}, complete {}), first {:?}",
            missing.len(),
            want.len(),
            got.len(),
            last.complete_(),
            missing[0]
        ));
    }
    if last.json().contains("\"fresh\":\"fresh\"") {
        return Err(format!("the last end row says fresh: {}", last.json()));
    }
    Ok("continued")
}

/// Every sliced procedure, every change, three slice sizes.
#[test]
fn a_position_that_is_gone_is_not_the_end() {
    let (mut g, since) = graph();
    let list = procs(&mut g, since);
    let mut failures = Vec::new();
    let mut seen = 0;
    let mut refused = 0;
    let mut replaced = 0;
    for p in &list {
        for limit in [1, 2, 3] {
            for (c, what) in CHANGES.iter().enumerate() {
                match case(p, limit, c) {
                    Ok(how) => {
                        seen += 1;
                        if how == "refused: replaced" {
                            replaced += 1;
                        }
                        if how == "one slice" && limit == 1 {
                            failures.push(format!("{}: limit 1 gave one slice", p.name));
                        }
                        if how == "refused: moved" {
                            refused += 1;
                        }
                    }
                    Err(e) => failures.push(format!("{} limit {limit}, {what}: {e}", p.name)),
                }
            }
        }
    }
    let defective: BTreeSet<&str> = failures
        .iter()
        .map(|f| f.split([' ', ':']).next().unwrap())
        .collect();
    println!("{seen} cases, {refused} refused as moved, {replaced} as replaced; procedures with a defect: {defective:?}");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
