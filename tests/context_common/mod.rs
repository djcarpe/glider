//! Shared by the G15 tests of `context.retrieve`: a seeded generator of
//! small graphs whose truth the test holds (so that what may be seen is
//! worked out from the data, not by the code under test), and readers of
//! results.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use glider::graph::Graph;
use glider::query::{self, QueryResult};
use glider::value::Value;

/// splitmix64.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    pub fn chance(&mut self, num: u64, den: u64) -> bool {
        self.below(den) < num
    }
    pub fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len() as u64) as usize]
    }
    pub fn float(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

pub const WORDS: &[&str] = &[
    "torque", "seal", "bolt", "inspect", "weld", "wire", "panel", "door", "engine", "frame",
    "paint", "glass", "clip", "hose", "brake", "seat",
];
pub const LABELS: &[&str] = &["A", "B", "C", "D"];
pub const TYPES: &[&str] = &["R", "S", "T"];

/// One node of a generated graph.
#[derive(Clone, Debug)]
pub struct N {
    pub labels: Vec<String>,
    pub props: Vec<(String, Value)>,
}

/// A generated graph: nodes (node `i` gets id `i + 1` when loaded in
/// order into an empty database) and edges by node index.
#[derive(Clone, Debug)]
pub struct Data {
    pub nodes: Vec<N>,
    pub edges: Vec<(usize, usize, String, Vec<(String, Value)>)>,
}

fn words(r: &mut Rng, lo: u64, hi: u64) -> String {
    let n = lo + r.below(hi - lo + 1);
    (0..n).map(|_| *r.pick(WORDS)).collect::<Vec<_>>().join(" ")
}

/// A random graph of `n` nodes: labels A-D (one or two), a name and a
/// text from a few words, a unique `code`, a `group` that is an integer,
/// a float or a text (for scopes by value), now and then a list, a hidden
/// `_key`, a long title; edges of types R, S, T (some with properties,
/// some parallel, a self-loop) and, when `hub`, a node joined to many.
pub fn generate(r: &mut Rng, n: usize, hub: bool) -> Data {
    let mut nodes = Vec::with_capacity(n);
    for i in 0..n {
        let mut labels = vec![r.pick(LABELS).to_string()];
        if r.chance(1, 4) {
            let l = r.pick(LABELS).to_string();
            if !labels.contains(&l) {
                labels.push(l);
            }
        }
        let mut props = vec![
            (
                "name".to_string(),
                Value::Text(format!("{} {}", r.pick(WORDS), i)),
            ),
            ("text".to_string(), Value::Text(words(r, 1, 9))),
            (
                "code".to_string(),
                Value::Text(format!("c{:04}", (i * 7919) % 10007)),
            ),
        ];
        let group = match r.below(5) {
            0 => Value::Int(r.below(3) as i64),
            1 => Value::Float(r.below(3) as f64),
            2 => Value::Text(format!("g{}", r.below(3))),
            3 => Value::List(vec![Value::Int(r.below(3) as i64)]),
            _ => Value::Null,
        };
        if group != Value::Null {
            props.push(("group".to_string(), group));
        }
        if r.chance(1, 6) {
            props.push(("_key".to_string(), Value::Text("secret".into())));
        }
        if r.chance(1, 8) {
            props.push(("title".to_string(), Value::Text(words(r, 30, 60))));
        }
        if r.chance(1, 5) {
            props.push(("n".to_string(), Value::Int(r.below(100) as i64)));
        }
        nodes.push(N { labels, props });
    }
    let mut edges = Vec::new();
    for i in 0..n {
        for _ in 0..(1 + r.below(3)) {
            let j = r.below(n as u64) as usize;
            let t = r.pick(TYPES).to_string();
            let props = if r.chance(1, 4) {
                vec![("w".to_string(), Value::Int(r.below(50) as i64))]
            } else {
                Vec::new()
            };
            edges.push((i, j, t, props));
        }
    }
    if n > 3 {
        edges.push((1, 1, "R".into(), Vec::new()));
        edges.push((2, 3, "S".into(), Vec::new()));
        edges.push((2, 3, "S".into(), Vec::new()));
    }
    if hub && n > 10 {
        let h = r.below(n as u64) as usize;
        for j in 0..n {
            if j != h && r.chance(2, 3) {
                edges.push((j, h, "T".into(), Vec::new()));
            }
        }
    }
    Data { nodes, edges }
}

/// Load nodes in the order of `node_order` and edges in the order of
/// `edge_order` (indices into the data); returns the id of each node
/// index.
pub fn load_in(g: &mut Graph, d: &Data, node_order: &[usize], edge_order: &[usize]) -> Vec<u64> {
    let mut ids = vec![0u64; d.nodes.len()];
    for &i in node_order {
        let n = &d.nodes[i];
        ids[i] = g.add_node(&n.labels, n.props.clone()).unwrap();
    }
    for &e in edge_order {
        let (a, b, t, p) = &d.edges[e];
        g.add_edge(ids[*a], ids[*b], t, p.clone()).unwrap();
    }
    ids
}

pub fn load(g: &mut Graph, d: &Data) -> Vec<u64> {
    let no: Vec<usize> = (0..d.nodes.len()).collect();
    let eo: Vec<usize> = (0..d.edges.len()).collect();
    load_in(g, d, &no, &eo)
}

pub fn run(g: &mut Graph, src: &str) -> Result<QueryResult, String> {
    query::execute(g, src).map_err(|e| e.to_string())
}

pub fn ok(g: &mut Graph, src: &str) -> QueryResult {
    run(g, src).unwrap_or_else(|e| panic!("{src}: {e}"))
}

/// A result as text, with the columns named in `drop` and the end row's
/// fields named in `drop_end` left out: what two databases in two states
/// can be asked to agree on.
pub fn shown(r: &Result<QueryResult, String>, drop: &[&str], drop_end: &[&str]) -> String {
    let r = match r {
        Err(e) => return format!("ERROR: {e}"),
        Ok(r) => r,
    };
    let keep: Vec<usize> = (0..r.columns.len())
        .filter(|&i| !drop.contains(&r.columns[i].as_str()))
        .collect();
    let mut out = String::new();
    for &i in &keep {
        out.push_str(&r.columns[i]);
        out.push('|');
    }
    out.push('\n');
    for row in &r.rows {
        for &i in &keep {
            let v = &row[i];
            if r.columns[i] == "slice" {
                if let Value::Text(t) = v {
                    out.push_str(&end_without(t, drop_end));
                    out.push('|');
                    continue;
                }
            }
            out.push_str(&format!("{v:?}"));
            out.push('|');
        }
        out.push('\n');
    }
    out.push_str(&format!("message: {:?}\n", r.message));
    out
}

/// An end row's JSON without some of its fields.
pub fn end_without(json: &str, drop: &[&str]) -> String {
    let e = glider::ext::slices::End::parse(json).expect("an end row");
    let mut parts = vec![
        format!("reason={:?}", e.reason),
        format!("next={:?}", e.next),
        format!("oldest={:?}", e.oldest),
        format!("watermark={:?}", e.watermark),
    ];
    if !drop.contains(&"kept") {
        parts.push(format!("kept={:?}", e.kept));
    }
    if !drop.contains(&"revision") {
        parts.push(format!("revision={:?}", e.revision));
    }
    if !drop.contains(&"fresh") {
        parts.push(format!("fresh={:?}", e.fresh));
    }
    parts.join(",")
}

/// The column `name` of the first row.
pub fn col<'a>(r: &'a QueryResult, name: &str) -> &'a Value {
    let i = r
        .columns
        .iter()
        .position(|c| c == name)
        .unwrap_or_else(|| panic!("no column {name} in {:?}", r.columns));
    &r.rows[0][i]
}

pub fn text_of(r: &QueryResult) -> String {
    match col(r, "context") {
        Value::Text(t) => t.clone(),
        v => panic!("context is {v:?}"),
    }
}

/// `context.tokens` as the extension counts.
pub fn tokens(s: &str) -> usize {
    glider::ext::context::tokens(s)
}

pub fn temp(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("glider-g15-{}-{}.db", name, std::process::id()));
    cleanup(&p);
    p
}

pub fn cleanup(p: &Path) {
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

/// A value as a statement writes it.
pub fn lit(v: &Value) -> String {
    match v {
        Value::Text(t) => format!("'{}'", t.replace('\\', "\\\\").replace('\'', "\\'")),
        Value::Float(f) => {
            // no exponent: statements do not read one
            let s = format!("{f}");
            if s.contains('.') {
                s
            } else {
                format!("{s}.0")
            }
        }
        Value::List(xs) => format!("[{}]", xs.iter().map(lit).collect::<Vec<_>>().join(", ")),
        v => v.to_string(),
    }
}

/// The error a statement must give.
pub fn fails(g: &mut Graph, src: &str) -> String {
    match run(g, src) {
        Ok(_) => panic!("{src}: answered, and must fail"),
        Err(e) => e,
    }
}
