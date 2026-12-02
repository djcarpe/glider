//! Helpers shared by the quotient, louvain, ppr and steiner tests.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use glider::ext::slices::{self, End};
use glider::graph::{Graph, OpenOptions};
use glider::query::{self, QueryLimits, QueryResult};
use glider::value::Value;

pub fn temp(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("glider-g9-{}-{}.db", name, std::process::id()));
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

pub fn file(name: &str) -> (Graph, PathBuf) {
    let p = temp(name);
    (Graph::open_opts(&p, OpenOptions::default()).unwrap(), p)
}

pub fn raw(g: &mut Graph, src: &str) -> QueryResult {
    query::execute(g, src).unwrap_or_else(|e| panic!("{src}: {e}"))
}

pub fn err(g: &mut Graph, src: &str) -> String {
    match query::execute(g, src) {
        Ok(r) => panic!("{src}: expected an error, got {:?}", r.message),
        Err(e) => e.to_string(),
    }
}

/// A procedure's own rows and its end row, read from the data alone.
pub fn split(r: &QueryResult) -> (Vec<Vec<Value>>, End) {
    slices::split(r).unwrap_or_else(|| panic!("no end row: {:?}", r.columns))
}

/// Own rows of a call that must answer in one slice.
pub fn rows(g: &mut Graph, src: &str) -> Vec<Vec<Value>> {
    let (rows, end) = split(&raw(g, src));
    assert!(end.answered(), "{src}: {end:?}");
    rows
}

pub fn columns(g: &mut Graph, src: &str) -> Vec<String> {
    let mut c = raw(g, src).columns;
    c.pop();
    c
}

pub fn lit(v: &Value) -> String {
    match v {
        Value::Text(s) => format!("'{s}'"),
        v => v.to_string(),
    }
}

/// A whole answer in slices, following `next` from the data alone: its
/// rows, its last end row and the number of calls.
pub fn follow(
    g: &mut Graph,
    call: &str,
    args: &str,
    limit: usize,
) -> (Vec<Vec<Value>>, End, usize) {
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
        let (rows, end) = split(&raw(g, &format!("CALL {call}({a})")));
        calls += 1;
        assert!(end.answered(), "{call}({a}): {end:?}");
        assert!(rows.len() <= limit, "{call}({a}): {} rows", rows.len());
        all.extend(rows);
        match &end.next {
            Some(n) => after = Some(n.clone()),
            None => return (all, end, calls),
        }
        assert!(calls < 100_000, "{call}: slices do not end");
    }
}

pub fn steps(n: u64) -> QueryLimits {
    QueryLimits {
        max_steps: Some(n),
        ..QueryLimits::default()
    }
}

pub fn int(v: &Value) -> i64 {
    v.as_i64()
        .unwrap_or_else(|| panic!("not an integer: {v:?}"))
}

pub fn text(v: &Value) -> String {
    match v {
        Value::Text(s) => s.clone(),
        v => v.to_string(),
    }
}

pub fn col(cols: &[String], name: &str) -> usize {
    cols.iter()
        .position(|c| c == name)
        .unwrap_or_else(|| panic!("no column {name} in {cols:?}"))
}

/// Every row as text, for byte-for-byte comparison.
pub fn dump(rows: &[Vec<Value>]) -> String {
    let mut s = String::new();
    for row in rows {
        let cells: Vec<String> = row.iter().map(|v| v.to_json()).collect();
        s.push_str(&cells.join("\t"));
        s.push('\n');
    }
    s
}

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
    pub fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            let j = self.below(i as u64 + 1) as usize;
            v.swap(i, j);
        }
    }
}

/// A logical graph: nodes named by `code` (`c0`, `c1`, ...) with labels
/// and properties, and edges between codes. Loaded in a given order, it
/// gets ids by that order.
#[derive(Clone)]
pub struct Logical {
    pub nodes: Vec<(Vec<&'static str>, Vec<(&'static str, Value)>)>,
    pub edges: Vec<(usize, usize, &'static str, Vec<(&'static str, Value)>)>,
}

impl Logical {
    /// Into `g`, nodes in `order` (a permutation of the node indices) and
    /// edges in `eorder`; returns each node index's id.
    pub fn load(&self, g: &mut Graph, order: &[usize], eorder: &[usize]) -> Vec<u64> {
        let mut ids = vec![0u64; self.nodes.len()];
        g.begin().unwrap();
        for &i in order {
            let (labels, props) = &self.nodes[i];
            let labels: Vec<String> = labels.iter().map(|s| s.to_string()).collect();
            let mut p: Vec<(String, Value)> = props
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect();
            p.push(("code".into(), Value::Text(format!("c{i}"))));
            ids[i] = g.add_node(&labels, p).unwrap();
        }
        for &e in eorder {
            let (a, b, t, props) = &self.edges[e];
            let p: Vec<(String, Value)> = props
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect();
            g.add_edge(ids[*a], ids[*b], t, p).unwrap();
        }
        g.commit().unwrap();
        ids
    }

    pub fn load_in_order(&self, g: &mut Graph) -> Vec<u64> {
        let o: Vec<usize> = (0..self.nodes.len()).collect();
        let e: Vec<usize> = (0..self.edges.len()).collect();
        self.load(g, &o, &e)
    }

    pub fn load_shuffled(&self, g: &mut Graph, seed: u64) -> Vec<u64> {
        let mut r = Rng(seed);
        let mut o: Vec<usize> = (0..self.nodes.len()).collect();
        let mut e: Vec<usize> = (0..self.edges.len()).collect();
        r.shuffle(&mut o);
        r.shuffle(&mut e);
        self.load(g, &o, &e)
    }
}

const LABELS: [&str; 4] = ["A", "B", "C", "D"];
const TYPES: [&str; 3] = ["R", "S", "T"];

/// A random logical graph: `n` nodes of one or two labels with a few
/// properties, `m` edges of three types (self-loops and parallel edges
/// included), some nodes left alone.
pub fn random(seed: u64, n: usize, m: usize) -> Logical {
    let mut r = Rng(seed);
    let mut nodes = Vec::new();
    for _ in 0..n {
        let mut labels = vec![LABELS[r.below(4) as usize]];
        if r.below(4) == 0 {
            let l = LABELS[r.below(4) as usize];
            if !labels.contains(&l) {
                labels.push(l);
            }
        }
        let mut props = Vec::new();
        if r.below(3) > 0 {
            props.push(("kind", Value::Int(r.below(3) as i64)));
        }
        if r.below(2) == 0 {
            props.push((
                "size",
                Value::Text(["s", "m", "l"][r.below(3) as usize].into()),
            ));
        }
        if r.below(5) == 0 {
            props.push(("w", Value::Float(r.below(4) as f64 / 2.0)));
        }
        nodes.push((labels, props));
    }
    let mut edges = Vec::new();
    for _ in 0..m {
        let a = r.below(n as u64) as usize;
        // a few self-loops, otherwise mostly local so that communities form
        let b = if r.below(20) == 0 {
            a
        } else if r.below(4) == 0 {
            r.below(n as u64) as usize
        } else {
            (a + 1 + r.below(5) as usize) % n
        };
        let mut props = Vec::new();
        if r.below(3) == 0 {
            props.push(("since", Value::Int(r.below(3) as i64)));
        }
        edges.push((a, b, TYPES[r.below(3) as usize], props));
    }
    Logical { nodes, edges }
}
