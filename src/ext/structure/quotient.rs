//! The graph of classes: `structure.quotient`, a summary that says it is
//! one.
//!
//! A partition puts every node in one class: by its labels alone
//! (`by: "labels"`), by its labels and the value of a property
//! (`by: "property", key:`), or by its labels and its colour, from a kept
//! colouring (`by: "colors", colors: "<name>"`) or one computed in the
//! call from the colour arguments. `labels:` names the nodes the property
//! or the colours split; every other node is classed by its labels alone
//! (a kept colouring splits the nodes it holds). The quotient is one row
//! per class and one per (class, edge type, class) that edges join:
//!
//! - a class row: its labels, what the partition says of it (`split`,
//!   `value`), its `members` (how many), the properties every member has
//!   with one value (`shared`), the others as `[key, distinct values,
//!   members having it]` (`differ`), and the edges leaving its members;
//! - an edge row: the two classes, the type, how many edges it stands for
//!   (`edges`), and the edges' properties shared and differing alike.
//!
//! Every row says what it leaves out as counts, and carries a `handle`
//! that `structure.expand(of:)` takes to give back exactly the members or
//! edges it stands for, read from the graph as it is, in slices. Nothing
//! here returns a class where members were asked for: a quotient is only
//! ever what `quotient` returns.
//!
//! **Exact.** Every node is in one class and every edge (between nodes
//! that exist) in one edge row, so the members add up to the nodes and
//! the edges to the edges. Classes are formed by an external sort of
//! (class key, id) and compared in full; values are compared as the
//! engine compares them (`1` equals `1.0`). A class's id and an edge
//! row's id are 128-bit hashes of what they are (labels, partition value,
//! type; never node ids), so the same data under other ids has the same
//! quotient, row for row.
//!
//! **Order.** Classes come largest first, then by id; then edge rows,
//! most edges first, then by id. A cursor names the last row's place in
//! that order, so a continuation carries on from it.
//!
//! **Kept (D3, D4, D10).** `store:` keeps the rows, an index of what each
//! handle stands for, and a record of the partition, the position it was
//! computed at, the code that wrote it, the keeping of the colouring it
//! was classed by, and a digest of everything kept. `name:` reads it back
//! in true slices, saying in the end row which keeping it read and whether
//! the database moved since: stale when a node or an edge changed (as a
//! colouring is), or when the colouring it was classed by was kept again
//! or dropped. Membership is never kept: expanding a kept quotient's
//! handle reads the graph now.
//!
//! **Bounds (D6).** Per-node state (an id, a class) and per-class state
//! (size, first member, hash, edges, rank) are `StateVec`s within the
//! extension's memory, spilling past it; classes, values and edges are
//! grouped by external sorts. Finding the quotient reads the whole graph,
//! so a slice of one computed in the call bounds what is returned, not
//! the work; a kept one is read in true slices.

use super::notation;
use super::{
    begin, canonical, colour_bytes, colour_hex, colour_prefix, compute, fresh_arg, index_of,
    is_fresh, keeping_of, limit_arg, names, seal, shown_at, sip128, sorter, split, step,
    store_name, u64_at, ColorArgs, Colour, Colouring, Fresh, Record, NS,
};
use crate::codec::{self, Reader};
use crate::ext::slices::{self, End};
use crate::ext::Args;
use crate::graph::{Dir, Error, Graph, Result};
use crate::ooc::StateVec;
use crate::query::QueryResult;
use crate::storage::extsort::Sorted;
use crate::value::Value;

/// The version of the code that writes kept quotients (D3).
pub const CODE: &str = "structure-quotient/1";

/// The notation a quotient is written in: `glider-compact/1` and class
/// lines, which a reader of version 1 refuses by its header.
pub const NOTATION: &str = "glider-compact/2";

/// What a reader needs to read a quotient's text.
pub const LEGEND: &str = "# Qk *n: a class of n distinct nodes, never one node and never one thing; :L the labels every member has; k=v a value every member has; ~k:d/h a key with d different values among the h members that have it; % classed apart by colour; !k none has the key k that classed them; ->e the edges leaving them. Ek Qa -T-> Qb *n: n edges of type T from members of Qa to members of Qb; {k=v} values every one of them has. To see what a line stands for: CALL structure.expand(of: \"h\"), h the line's expand handle, or, without one, the header's quotient, a dot and the line's name (Qk, Ek)\n";

/// The columns of a quotient's rows.
const COLUMNS: [&str; 14] = [
    "kind", "name", "id", "labels", "split", "value", "members", "edges", "from", "to", "type",
    "shared", "differ", "handle",
];

// ------------------------------------------------------------- partition

/// How a quotient puts nodes in classes.
#[derive(Clone, Debug)]
pub enum By {
    Labels,
    Property {
        key: String,
        labels: Vec<String>,
    },
    /// A kept colouring: the nodes it holds by colour, the rest by labels.
    Kept {
        name: String,
    },
    Colors(ColorArgs),
}

impl By {
    pub fn from(a: &Args) -> Result<By> {
        let by = a
            .str("by")
            .unwrap_or_else(|| "labels".into())
            .to_ascii_lowercase();
        let mut labels = names(a, "labels");
        labels.extend(a.str("label"));
        labels.sort();
        labels.dedup();
        match by.as_str() {
            "labels" => Ok(By::Labels),
            "property" => {
                let key = a.str("key").ok_or_else(|| {
                    Error::Msg(
                        "by: \"property\" needs key: the property whose values split the classes"
                            .into(),
                    )
                })?;
                Ok(By::Property { key, labels })
            }
            "colors" | "colours" => match store_name(a, "colors")? {
                Some(name) => Ok(By::Kept { name }),
                None => Ok(By::Colors(ColorArgs::from(a)?)),
            },
            other => Err(Error::Msg(format!(
                "by: '{other}' is not a partition; use \"labels\", \"property\" (with key:) or \"colors\" (with colors: a kept colouring, or the colour arguments)"
            ))),
        }
    }

    /// The partition as arguments, in one canonical form: what a kept
    /// quotient records, and what a handle's digest is of.
    pub fn args(&self) -> Args {
        let t = |s: &str| Value::Text(s.to_string());
        let list = |v: &[String]| Value::List(v.iter().map(|s| t(s)).collect());
        Args(match self {
            By::Labels => vec![("by".into(), t("labels"))],
            By::Property { key, labels } => vec![
                ("by".into(), t("property")),
                ("key".into(), t(key)),
                ("labels".into(), list(labels)),
            ],
            By::Kept { name } => vec![("by".into(), t("colors")), ("colors".into(), t(name))],
            By::Colors(ca) => {
                let mut v = vec![("by".into(), t("colors"))];
                match ca.depth {
                    super::Depth::Fixed(d) => v.push(("depth".into(), Value::Int(d as i64))),
                    super::Depth::Stable(cap) => {
                        v.push(("depth".into(), t("stable")));
                        v.push(("max_depth".into(), Value::Int(cap as i64)));
                    }
                }
                v.push(("types".into(), list(&ca.types)));
                v.push(("dir".into(), t(super::dir_name(ca.dir))));
                v.push(("props".into(), list(&ca.props)));
                v.push(("labels".into(), list(&ca.labels)));
                v
            }
        })
    }

    pub fn json(&self) -> String {
        let a = self.args();
        let mut s = String::from("{");
        for (i, (k, v)) in a.0.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            crate::value::write_json_string(k, &mut s);
            s.push(':');
            v.write_json(&mut s);
        }
        s.push('}');
        s
    }

    /// What a handle of a quotient computed in the call names it by.
    pub fn digest(&self) -> u64 {
        slices::digest("structure.quotient", &self.args())
    }
}

/// Puts a node in its class: the class key is its labels (by name,
/// sorted) and a tag, 0 for a node classed by its labels alone, 1 and the
/// value for a node split by a property (absent is a value), 2 and the
/// colour for a node split by colour.
pub struct Classifier<'a> {
    g: &'a Graph,
    by: &'a By,
    /// The label ids of the nodes the partition splits; None: every node.
    sel: Option<Vec<u32>>,
    key: Option<u32>,
    col: Option<Colouring>,
    kept: Option<Vec<u8>>,
}

impl<'a> Classifier<'a> {
    pub fn new(g: &'a Graph, by: &'a By) -> Result<Classifier<'a>> {
        let lookup = |labels: &[String]| -> Option<Vec<u32>> {
            (!labels.is_empty())
                .then(|| labels.iter().filter_map(|l| g.strings.lookup(l)).collect())
        };
        let mut c = Classifier {
            g,
            by,
            sel: None,
            key: None,
            col: None,
            kept: None,
        };
        match by {
            By::Labels => {}
            By::Property { key, labels } => {
                c.sel = lookup(labels);
                c.key = g.strings.lookup(key);
            }
            By::Kept { name } => {
                super::find_meta(g, name)?;
                c.kept = Some(colour_prefix(name));
            }
            By::Colors(ca) => c.col = Some(compute(g, ca)?),
        }
        Ok(c)
    }

    /// The class key of `id` into `out`; false when there is no such node.
    pub fn key_of(&mut self, id: u64, out: &mut Vec<u8>) -> bool {
        out.clear();
        let Some(node) = self.g.node_shared(id) else {
            return false;
        };
        let mut labels: Vec<&str> = node
            .labels()
            .iter()
            .map(|&l| self.g.strings.name(l))
            .collect();
        labels.sort_unstable();
        labels.dedup();
        out.extend_from_slice(&(labels.len() as u32).to_be_bytes());
        for l in &labels {
            super::put_str(out, l);
        }
        match self.by {
            By::Labels => out.push(0),
            By::Property { .. } => {
                let picked = match &self.sel {
                    None => true,
                    Some(ls) => node.labels().iter().any(|l| ls.contains(l)),
                };
                if picked {
                    out.push(1);
                    let v = self.key.and_then(|k| node.prop(k));
                    canonical(out, v.as_ref());
                } else {
                    out.push(0);
                }
            }
            By::Kept { .. } => {
                let mut k = self.kept.clone().unwrap_or_default();
                k.extend_from_slice(&id.to_be_bytes());
                match self.g.ext_get(NS, &k) {
                    Some(v) if v.len() == 16 => {
                        out.push(2);
                        out.extend_from_slice(&v);
                    }
                    _ => out.push(0),
                }
            }
            By::Colors(_) => {
                let col = self.col.as_mut().unwrap();
                match index_of(&mut col.ids, col.len, id) {
                    Some(p) if col.selected.get(p) => {
                        out.push(2);
                        out.extend_from_slice(&colour_bytes(col.colors.get(p)));
                    }
                    _ => out.push(0),
                }
            }
        }
        true
    }
}

/// The labels a class key names, and where its tag is.
fn key_labels(k: &[u8]) -> (Vec<String>, usize) {
    let n = u32::from_be_bytes(k[..4].try_into().unwrap()) as usize;
    let mut at = 4;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let len = u32::from_be_bytes(k[at..at + 4].try_into().unwrap()) as usize;
        out.push(String::from_utf8_lossy(&k[at + 4..at + 4 + len]).into_owned());
        at += 4 + len;
    }
    (out, at)
}

fn hex128(h: u128) -> String {
    colour_hex(split(h))
}

// -------------------------------------------------------------- building

/// A row as kept: its values, the ranks its text names (a class's own;
/// an edge row's two classes'), and what its handle stands for (a class
/// key; an edge row's two class keys and type).
struct Rec {
    values: Vec<Value>,
    ranks: (u64, u64),
    what: Vec<u8>,
}

impl Rec {
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        codec::put_varint(&mut out, self.values.len() as u64);
        for v in &self.values {
            codec::put_value(&mut out, v);
        }
        codec::put_varint(&mut out, self.ranks.0);
        codec::put_varint(&mut out, self.ranks.1);
        codec::put_bytes(&mut out, &self.what);
        out
    }

    fn decode(b: &[u8]) -> Option<Rec> {
        let mut r = Reader::new(b);
        let n = r.varint().ok()? as usize;
        if n != COLUMNS.len() {
            return None;
        }
        let mut values = Vec::with_capacity(n);
        for _ in 0..n {
            values.push(r.value().ok()?);
        }
        let ranks = (r.varint().ok()?, r.varint().ok()?);
        let len = r.varint().ok()? as usize;
        if r.remaining() != len {
            return None;
        }
        let what = b[b.len() - len..].to_vec();
        Some(Rec {
            values,
            ranks,
            what,
        })
    }
}

/// A quotient, its rows in order, and what they add up to.
struct Built {
    rows: Sorted,
    classes: u64,
    edge_rows: u64,
    nodes: u64,
    edges: u64,
    /// Property values and edges the rows do not state, only count.
    left_values: u64,
    /// Edges to a node that does not exist (a fault `check.run` names):
    /// in no row, and said so.
    dangling: u64,
}

/// One group of a sorted stream of (owner, key name, value) entries: the
/// owner (a class, or an edge row), the key, how many distinct values,
/// how many entries, and the first value.
struct Groups {
    it: Sorted,
    head: Option<(Vec<u8>, Vec<u8>)>,
    owner: fn(&[u8]) -> usize,
}

struct Group {
    key: String,
    distinct: u64,
    having: u64,
    first: Value,
}

impl Groups {
    fn new(mut it: Sorted, owner: fn(&[u8]) -> usize) -> Result<Groups> {
        let head = it.next().map_err(Error::Io)?;
        Ok(Groups { it, head, owner })
    }

    fn peek_owner(&self) -> Option<&[u8]> {
        self.head.as_ref().map(|(k, _)| &k[..(self.owner)(k)])
    }

    fn next(&mut self) -> Result<Option<Group>> {
        let Some((k, v)) = self.head.take() else {
            return Ok(None);
        };
        let o = (self.owner)(&k);
        let len = u32::from_be_bytes(k[o..o + 4].try_into().unwrap()) as usize;
        let at = o + 4 + len;
        let prefix = k[..at].to_vec();
        let mut g = Group {
            key: String::from_utf8_lossy(&k[o + 4..at]).into_owned(),
            distinct: 1,
            having: 1,
            first: Reader::new(&v).value().unwrap_or(Value::Null),
        };
        let mut last = k[at..].to_vec();
        loop {
            let next = self.it.next().map_err(Error::Io)?;
            match next {
                Some((k2, v2)) if k2.len() >= at && k2[..at] == prefix[..] => {
                    step(1)?;
                    g.having += 1;
                    if k2[at..] != last[..] {
                        g.distinct += 1;
                        last = k2[at..].to_vec();
                    }
                    drop(v2);
                }
                other => {
                    self.head = other;
                    return Ok(Some(g));
                }
            }
        }
    }
}

/// A class owner is its 8-byte index.
fn class_owner(_: &[u8]) -> usize {
    8
}

/// An edge row owner is (from class, type, to class).
fn edge_owner(k: &[u8]) -> usize {
    let len = u32::from_be_bytes(k[8..12].try_into().unwrap()) as usize;
    12 + len + 8
}

/// The shared and differing properties of one owner, by key name.
fn props_of(groups: &mut Groups, owner: &[u8], members: u64) -> Result<(Value, Value, u64)> {
    let mut shared: Vec<(String, Value)> = Vec::new();
    let mut differ: Vec<(String, u64, u64)> = Vec::new();
    let mut left = 0u64;
    while groups.peek_owner() == Some(owner) {
        let Some(g) = groups.next()? else { break };
        if g.distinct == 1 && g.having == members {
            shared.push((g.key, g.first));
        } else {
            left += g.having;
            differ.push((g.key, g.distinct, g.having));
        }
    }
    shared.sort_by(|a, b| a.0.cmp(&b.0));
    differ.sort_by(|a, b| a.0.cmp(&b.0));
    Ok((
        Value::List(
            shared
                .into_iter()
                .map(|(k, v)| Value::List(vec![Value::Text(k), v]))
                .collect(),
        ),
        Value::List(
            differ
                .into_iter()
                .map(|(k, d, h)| {
                    Value::List(vec![
                        Value::Text(k),
                        Value::Int(d as i64),
                        Value::Int(h as i64),
                    ])
                })
                .collect(),
        ),
        left,
    ))
}

fn order_key(kind: u8, count: u64, hash: u128) -> Vec<u8> {
    let mut k = vec![kind];
    k.extend_from_slice(&(u64::MAX - count).to_be_bytes());
    k.extend_from_slice(&hash.to_be_bytes());
    k
}

/// Compute the quotient of the whole graph under `by`, its handles
/// starting with `prefix`.
fn build(g: &Graph, by: &By, prefix: &str) -> Result<Built> {
    let mut cl = Classifier::new(g, by)?;
    let n = g.node_count();
    let mut ids = StateVec::new(n, 0u64);
    let mut len = 0usize;
    let mut sa = sorter(g, "quotient-classes")?;
    let mut key = Vec::new();
    let mut failed: Option<Error> = None;
    let mut over = false;
    g.scan_nodes(None, 0, usize::MAX, &mut |id| {
        if len == n {
            // more nodes than the count says: what follows would not add up
            over = true;
            return false;
        }
        if let Err(e) = step(1) {
            failed = Some(e);
            return false;
        }
        if !cl.key_of(id, &mut key) {
            return true;
        }
        ids.set(len, id);
        let mut k = key.clone();
        k.extend_from_slice(&id.to_be_bytes());
        let mut v = (len as u64).to_be_bytes().to_vec();
        v.extend_from_slice(&(key.len() as u32).to_be_bytes());
        if let Err(e) = sa.push(&k, &v) {
            failed = Some(Error::Io(e));
            return false;
        }
        len += 1;
        true
    });
    if let Some(e) = failed {
        return Err(e);
    }
    if over {
        return Err(Error::Msg(
            "the node count is behind the nodes, so no quotient of them would add up; CALL check.run(checks: ['counters']) names it".into(),
        ));
    }
    // Classes in key order: each position's class, each class's size,
    // first member and hash.
    let cap = len.max(1);
    let mut cls = StateVec::new(cap, 0u64);
    let mut size = StateVec::new(cap, 0u64);
    let mut first = StateVec::new(cap, 0u64);
    let mut hash = StateVec::new(cap, (0u64, 0u64));
    let mut classes = 0usize;
    let mut last: Option<Vec<u8>> = None;
    let mut sorted = sa.finish().map_err(Error::Io)?;
    while let Some((k, v)) = sorted.next().map_err(Error::Io)? {
        step(1)?;
        let pos = u64_at(&v, 0) as usize;
        let kl = u32::from_be_bytes(v[8..12].try_into().unwrap()) as usize;
        if last.as_deref() != Some(&k[..kl]) {
            hash.set(classes, split(sip128(&k[..kl])));
            first.set(classes, u64_at(&k, kl));
            last = Some(k[..kl].to_vec());
            classes += 1;
        }
        let ci = classes - 1;
        cls.set(pos, ci as u64);
        let sz = size.get(ci);
        size.set(ci, sz + 1);
    }
    drop(sorted);
    // Ranks: largest first, then by id.
    let mut rank = StateVec::new(classes.max(1), 0u64);
    let mut sr = sorter(g, "quotient-ranks")?;
    for ci in 0..classes {
        step(1)?;
        let h = super::join(hash.get(ci));
        sr.push(&order_key(0, size.get(ci), h), &(ci as u64).to_be_bytes())
            .map_err(Error::Io)?;
    }
    let mut sorted = sr.finish().map_err(Error::Io)?;
    let mut r = 0u64;
    while let Some((_, v)) = sorted.next().map_err(Error::Io)? {
        step(1)?;
        rank.set(u64_at(&v, 0) as usize, r);
        r += 1;
    }
    drop(sorted);
    // Values and edges.
    let mut sb = sorter(g, "quotient-values")?;
    let mut sc = sorter(g, "quotient-edges")?;
    let mut sd = sorter(g, "quotient-edge-values")?;
    let mut out_edges = StateVec::new(classes.max(1), 0u64);
    let mut adj = Vec::new();
    let mut dangling = 0u64;
    for v in 0..len {
        let id = ids.get(v);
        let ci = cls.get(v);
        let props = g.node_props(id);
        step(1 + props.len() as u64)?;
        for (k, val) in &props {
            let mut kk = ci.to_be_bytes().to_vec();
            super::put_str(&mut kk, k);
            canonical(&mut kk, Some(val));
            let mut enc = Vec::new();
            codec::put_value(&mut enc, val);
            sb.push(&kk, &enc).map_err(Error::Io)?;
        }
        adj.clear();
        let mut tally = crate::meter::Tally::new();
        g.for_each_adj_while(id, Dir::Out, None, |a| {
            if tally.spent(1) {
                return false;
            }
            adj.push(a);
            true
        });
        tally.flush();
        crate::meter::check()?;
        for a in &adj {
            let Some(w) = index_of(&mut ids, len, a.other) else {
                dangling += 1;
                continue;
            };
            let cj = cls.get(w);
            let mut gk = ci.to_be_bytes().to_vec();
            super::put_str(&mut gk, g.strings.name(a.etype));
            gk.extend_from_slice(&cj.to_be_bytes());
            sc.push(&gk, &a.edge.to_be_bytes()).map_err(Error::Io)?;
            let oe = out_edges.get(ci as usize);
            out_edges.set(ci as usize, oe + 1);
            for (k, val) in g.edge_props(a.edge) {
                step(1)?;
                let mut kk = gk.clone();
                super::put_str(&mut kk, &k);
                canonical(&mut kk, Some(&val));
                let mut enc = Vec::new();
                codec::put_value(&mut enc, &val);
                sd.push(&kk, &enc).map_err(Error::Io)?;
            }
        }
    }
    let mut so = sorter(g, "quotient-rows")?;
    let mut left_values = 0u64;
    // Class rows.
    let mut values = Groups::new(sb.finish().map_err(Error::Io)?, class_owner)?;
    let mut ck = Vec::new();
    for ci in 0..classes {
        step(1)?;
        let members = size.get(ci);
        let (shared, differ, left) = props_of(&mut values, &(ci as u64).to_be_bytes(), members)?;
        left_values += left;
        let f = first.get(ci);
        cl.key_of(f, &mut ck);
        let (labels, tag_at) = key_labels(&ck);
        let tag = ck[tag_at];
        let value = match (tag, by) {
            (1, By::Property { key, .. }) => g.node_prop(f, key).unwrap_or(Value::Null),
            (2, _) => {
                let c: Colour = (u64_at(&ck, tag_at + 1), u64_at(&ck, tag_at + 9));
                Value::Text(colour_hex(c))
            }
            _ => Value::Null,
        };
        let h = super::join(hash.get(ci));
        let hx = hex128(h);
        let rec = Rec {
            values: vec![
                Value::Text("class".into()),
                Value::Text(format!("Q{}", rank.get(ci) + 1)),
                Value::Text(hx.clone()),
                Value::List(labels.into_iter().map(Value::Text).collect()),
                Value::Bool(tag != 0),
                value,
                Value::Int(members as i64),
                Value::Int(out_edges.get(ci) as i64),
                Value::Null,
                Value::Null,
                Value::Null,
                shared,
                differ,
                Value::Text(format!("{prefix}c{hx}")),
            ],
            ranks: (rank.get(ci), 0),
            what: ck.clone(),
        };
        so.push(&order_key(0, members, h), &rec.encode())
            .map_err(Error::Io)?;
    }
    drop(values);
    // Edge rows.
    let mut evalues = Groups::new(sd.finish().map_err(Error::Io)?, edge_owner)?;
    let mut sorted = sc.finish().map_err(Error::Io)?;
    let mut head = sorted.next().map_err(Error::Io)?;
    let (mut edge_rows, mut edges) = (0u64, 0u64);
    let mut fk = Vec::new();
    let mut tk = Vec::new();
    while let Some((gk, _)) = head.take() {
        let mut count = 1u64;
        loop {
            let next = sorted.next().map_err(Error::Io)?;
            match next {
                Some((k2, _)) if k2 == gk => {
                    step(1)?;
                    count += 1;
                }
                other => {
                    head = other;
                    break;
                }
            }
        }
        step(1)?;
        edge_rows += 1;
        edges += count;
        let (shared, differ, left) = props_of(&mut evalues, &gk, count)?;
        left_values += left;
        let a = u64_at(&gk, 0) as usize;
        let tlen = u32::from_be_bytes(gk[8..12].try_into().unwrap()) as usize;
        let etype = String::from_utf8_lossy(&gk[12..12 + tlen]).into_owned();
        let b = u64_at(&gk, 12 + tlen) as usize;
        let (ha, hb) = (super::join(hash.get(a)), super::join(hash.get(b)));
        let mut eb = ha.to_be_bytes().to_vec();
        super::put_str(&mut eb, &etype);
        eb.extend_from_slice(&hb.to_be_bytes());
        let h = sip128(&eb);
        let hx = hex128(h);
        cl.key_of(first.get(a), &mut fk);
        cl.key_of(first.get(b), &mut tk);
        let mut what = Vec::new();
        codec::put_bytes(&mut what, &fk);
        codec::put_str(&mut what, &etype);
        codec::put_bytes(&mut what, &tk);
        let rec = Rec {
            values: vec![
                Value::Text("edge".into()),
                Value::Null,
                Value::Text(hx.clone()),
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Int(count as i64),
                Value::Text(hex128(ha)),
                Value::Text(hex128(hb)),
                Value::Text(etype),
                shared,
                differ,
                Value::Text(format!("{prefix}e{hx}")),
            ],
            ranks: (rank.get(a), rank.get(b)),
            what,
        };
        so.push(&order_key(1, count, h), &rec.encode())
            .map_err(Error::Io)?;
    }
    Ok(Built {
        rows: so.finish().map_err(Error::Io)?,
        classes: classes as u64,
        edge_rows,
        nodes: len as u64,
        edges,
        left_values,
        dangling,
    })
}

// --------------------------------------------------------------- writing

/// The header of a quotient's text: a kept one names itself, so that its
/// lines need no handle of their own.
pub fn header(base: Option<&str>) -> String {
    match base {
        Some(b) => format!("# {NOTATION} quotient {b}\n"),
        None => format!("# {NOTATION} quotient\n"),
    }
}

/// A row's line in the notation; with its handle written out, or (for a
/// kept quotient, whose header names it) without.
fn line(by: &By, rec: &Rec, with_handle: bool) -> String {
    let v = &rec.values;
    let mut s = String::new();
    let text = |x: &Value| match x {
        Value::Text(t) => t.clone(),
        _ => String::new(),
    };
    let props = |x: &Value, s: &mut String, braces: bool| {
        if let Value::List(items) = x {
            if braces && !items.is_empty() {
                s.push('{');
            }
            for (i, it) in items.iter().enumerate() {
                if let Value::List(kv) = it {
                    if braces {
                        if i > 0 {
                            s.push_str(", ");
                        }
                    } else {
                        s.push(' ');
                    }
                    notation::name(&text(&kv[0]), s);
                    s.push('=');
                    notation::value(&kv[1], s);
                }
            }
            if braces && !items.is_empty() {
                s.push('}');
            }
        }
    };
    let differ = |x: &Value, s: &mut String| {
        if let Value::List(items) = x {
            for it in items {
                if let Value::List(kdh) = it {
                    s.push_str(" ~");
                    notation::name(&text(&kdh[0]), s);
                    s.push_str(&format!(":{}/{}", kdh[1], kdh[2]));
                }
            }
        }
    };
    if text(&v[0]) == "class" {
        s.push_str(&format!("Q{} *{}", rec.ranks.0 + 1, v[6]));
        if let Value::List(ls) = &v[3] {
            if !ls.is_empty() {
                s.push(' ');
                for l in ls {
                    s.push(':');
                    notation::name(&text(l), &mut s);
                }
            }
        }
        if v[4] == Value::Bool(true) {
            match by {
                By::Property { key, .. } if v[5] == Value::Null => {
                    s.push_str(" !");
                    notation::name(key, &mut s);
                }
                By::Kept { .. } | By::Colors(_) => s.push_str(" %"),
                _ => {}
            }
        }
        props(&v[11], &mut s, false);
        differ(&v[12], &mut s);
        s.push_str(&format!(" ->{}", v[7]));
    } else {
        s.push_str(&format!("{} Q{} -", text(&v[1]), rec.ranks.0 + 1));
        notation::name(&text(&v[10]), &mut s);
        props(&v[11], &mut s, true);
        s.push_str(&format!("-> Q{} *{}", rec.ranks.1 + 1, v[7]));
        differ(&v[12], &mut s);
    }
    if with_handle {
        s.push_str(" expand ");
        crate::value::write_json_string(&text(&v[13]), &mut s);
    }
    s
}

// ------------------------------------------------------------ answering

/// Where the next slice starts: after this place in the order.
fn after_key(a: &Args) -> Result<Option<Vec<u8>>> {
    match a.get("after") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Text(t)) if t.len() == 50 => {
            let b: Option<Vec<u8>> = (0..25)
                .map(|i| u8::from_str_radix(&t[2 * i..2 * i + 2], 16).ok())
                .collect();
            b.map(Some).ok_or_else(|| bad_after(t))
        }
        Some(v) => Err(bad_after(&v.to_string())),
    }
}

fn bad_after(t: &str) -> Error {
    Error::Msg(format!(
        "after: '{t}' is not where a quotient's rows continue; pass back the end row's next as given"
    ))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Rows (or lines) after the cursor, from a stream of (order key, record).
struct Page {
    rows: Vec<Vec<Value>>,
    next: Option<String>,
}

/// The rows (or lines) of a quotient after `after`, from its stream of
/// (order key, record). Computed in the call, an edge row's name (`Ek`,
/// its place among the edge rows) is counted here, every row passing;
/// kept, the record has its name, and `base` (the kept quotient's handle)
/// turns its relative handle into a whole one.
fn page(
    by: &By,
    text: bool,
    base: Option<&str>,
    after: Option<&[u8]>,
    limit: usize,
    next: &mut dyn FnMut() -> Result<Option<(Vec<u8>, Vec<u8>)>>,
) -> Result<Page> {
    let mut rows: Vec<Vec<Value>> = Vec::new();
    // The text's first row is its header and legend (two lines), counted
    // in the slice like any row; after it the cursor names no row yet.
    let mut last: Option<Vec<u8>> = None;
    if text && after.is_none() {
        let mut head = header(base);
        head.push_str(LEGEND.trim_end());
        rows.push(vec![Value::Text(head)]);
        last = Some(vec![0u8; 25]);
    }
    let mut edge = 0u64;
    while let Some((k, v)) = next()? {
        step(1)?;
        let mut rec = Rec::decode(&v)
            .ok_or_else(|| Error::Msg("a quotient's row does not decode; keep it again".into()))?;
        if base.is_none() && rec.values[0] == Value::Text("edge".into()) {
            edge += 1;
            rec.values[1] = Value::Text(format!("E{edge}"));
        }
        if after.is_some_and(|a| k.as_slice() <= a) {
            continue;
        }
        if rows.len() == limit {
            return Ok(Page {
                rows,
                next: last.map(|l| hex(&l)),
            });
        }
        if let (Some(b), Value::Text(rel)) = (base, &rec.values[13]) {
            rec.values[13] = Value::Text(format!("{b}.{rel}"));
        }
        if text {
            rows.push(vec![Value::Text(line(by, &rec, base.is_none()))]);
        } else {
            rows.push(rec.values);
        }
        last = Some(k);
    }
    Ok(Page { rows, next: None })
}

fn columns(text: bool) -> Vec<String> {
    if text {
        vec!["line".into()]
    } else {
        COLUMNS.iter().map(|s| s.to_string()).collect()
    }
}

fn summary(classes: u64, nodes: u64, edge_rows: u64, edges: u64) -> String {
    format!(
        "{classes} classes stand for {nodes} nodes and {edge_rows} edge rows for {edges} edges; a summary, not the graph: a class is that many distinct nodes, never one node and never one thing, and each row counts what it leaves out; CALL structure.expand(of: <handle>) gives back exactly what a row stands for"
    )
}

/// `structure.quotient`: computed in the call, kept with `store:`, or a
/// kept one read with `name:`.
pub fn quotient(g: &mut Graph, a: &Args) -> Result<QueryResult> {
    let text = a.bool("text", false);
    let limit = limit_arg(a)?;
    let after = after_key(a)?;
    if let Some(name) = store_name(a, "name")? {
        return read(g, &name, a, text, after.as_deref(), limit);
    }
    let by = By::from(a)?;
    if let Some(name) = store_name(a, "store")? {
        if after.is_some() {
            return Err(Error::Msg(
                "store: keeps a whole quotient; read the kept one in slices with name:".into(),
            ));
        }
        return keep(g, &name, &by);
    }
    let prefix = format!("q-{:016x}-", by.digest());
    let mut built = build(g, &by, &prefix)?;
    let mut it = || built.rows.next().map_err(Error::Io);
    let p = page(&by, text, None, after.as_deref(), limit, &mut it)?;
    let mut r = QueryResult::table(columns(text), p.rows);
    let mut msg = summary(built.classes, built.nodes, built.edge_rows, built.edges);
    if built.dangling > 0 {
        msg.push_str(&format!(
            "; {} edges to nodes that do not exist are in no row (CALL check.run(checks: ['endpoints']) names them)",
            built.dangling
        ));
    }
    if let Some(n) = &p.next {
        msg.push_str(&format!(
            "; more: CALL structure.quotient again with after: '{n}' and the same arguments"
        ));
    }
    r.message = Some(msg);
    slices::finish(&mut r, &End::more(p.next.map(Value::Text)));
    Ok(r)
}

// ------------------------------------------------------------------ kept

/// What is kept about a quotient beside its rows.
#[derive(Clone, Debug)]
pub struct QMeta {
    pub at: u64,
    pub code: String,
    pub args: Args,
    /// The keeping of the colouring it was classed by.
    pub colouring: Option<u64>,
    pub classes: u64,
    pub edge_rows: u64,
    pub nodes: u64,
    pub edges: u64,
    pub left_values: u64,
    /// A digest of every row and index record kept, in order.
    pub content: u128,
}

impl QMeta {
    fn encode(&self) -> Vec<u8> {
        let mut out = vec![1u8];
        out.extend_from_slice(&self.at.to_be_bytes());
        codec::put_str(&mut out, &self.code);
        codec::put_varint(&mut out, self.args.0.len() as u64);
        for (k, v) in &self.args.0 {
            codec::put_str(&mut out, k);
            codec::put_value(&mut out, v);
        }
        match self.colouring {
            Some(k) => {
                out.push(1);
                out.extend_from_slice(&k.to_be_bytes());
            }
            None => out.push(0),
        }
        for x in [
            self.classes,
            self.edge_rows,
            self.nodes,
            self.edges,
            self.left_values,
        ] {
            out.extend_from_slice(&x.to_be_bytes());
        }
        out.extend_from_slice(&self.content.to_be_bytes());
        out
    }

    pub fn decode(b: &[u8]) -> Option<QMeta> {
        if b.first() != Some(&1) || b.len() < 9 {
            return None;
        }
        let at = u64_at(b, 1);
        let mut r = Reader::new(&b[9..]);
        let code = r.string().ok()?;
        let n = r.varint().ok()? as usize;
        let mut args = Vec::new();
        for _ in 0..n.min(64) {
            let k = r.string().ok()?;
            args.push((k, r.value().ok()?));
        }
        let rest = &b[b.len() - r.remaining()..];
        let (colouring, rest) = match rest.first()? {
            1 if rest.len() >= 9 => (Some(u64_at(rest, 1)), &rest[9..]),
            0 => (None, &rest[1..]),
            _ => return None,
        };
        if rest.len() != 5 * 8 + 16 {
            return None;
        }
        let x = |i: usize| u64_at(rest, 8 * i);
        Some(QMeta {
            at,
            code,
            args: Args(args),
            colouring,
            classes: x(0),
            edge_rows: x(1),
            nodes: x(2),
            edges: x(3),
            left_values: x(4),
            content: u128::from_be_bytes(rest[40..56].try_into().unwrap()),
        })
    }
}

/// A kept quotient's handle: `q.<name>~<keeping>`; its rows' handles are
/// this, a dot and the row's name.
fn kept_base(name: &str, raw: &[u8]) -> String {
    format!(
        "q.{name}~{}",
        slices::keeping_hex(slices::keeping("quotient", name, raw))
    )
}

pub fn meta_key(name: &str) -> Vec<u8> {
    let mut k = vec![b'q'];
    k.extend_from_slice(name.as_bytes());
    k
}

fn row_prefix(name: &str) -> Vec<u8> {
    let mut k = vec![b'r'];
    k.extend_from_slice(name.as_bytes());
    k.push(0);
    k
}

fn index_prefix(name: &str) -> Vec<u8> {
    let mut k = vec![b'u'];
    k.extend_from_slice(name.as_bytes());
    k.push(0);
    k
}

/// Whether a record of a kept quotient decodes, for `check.run`.
pub fn sound(k: &[u8], v: &[u8]) -> bool {
    match k.first() {
        Some(b'q') => QMeta::decode(v).is_some(),
        Some(b'r') => k.contains(&0) && Rec::decode(v).is_some(),
        Some(b'u') => k.contains(&0) && !v.is_empty(),
        _ => false,
    }
}

/// The kept quotient's record and the position it was kept at, for the
/// dispatcher; None when nothing is kept under the name.
pub fn raw_meta(g: &Graph, name: &str) -> Option<(Vec<u8>, u64, bool)> {
    let raw = g.ext_get(NS, &meta_key(name))?;
    let m = QMeta::decode(&raw)?;
    let fresh = fresh_of(g, &m);
    Some((raw, m.at, fresh))
}

/// Whether a kept quotient still describes the graph: no node or edge
/// changed since it was computed (as for a colouring), and the colouring
/// it was classed by is the keeping it was classed by.
fn fresh_of(g: &Graph, m: &QMeta) -> bool {
    if !is_fresh(g, m.at) {
        return false;
    }
    match (m.colouring, m.args.str("colors")) {
        (Some(k), Some(name)) => keeping_of(g, &Record::Colouring(name)).map(|x| x.kept) == Some(k),
        _ => true,
    }
}

pub fn find_meta(g: &Graph, name: &str) -> Result<QMeta> {
    let v = g.ext_get(NS, &meta_key(name)).ok_or_else(|| {
        Error::Msg(format!(
            "no quotient is kept as '{name}'; CALL structure.quotients() lists them, and CALL structure.quotient(store: '{name}', ...) keeps one"
        ))
    })?;
    QMeta::decode(&v).ok_or_else(|| {
        Error::Msg(format!(
            "the quotient kept as '{name}' does not decode; drop it and keep it again"
        ))
    })
}

pub fn stale_quotient(name: &str, revision: u64) -> String {
    format!(
        "the quotient kept as '{name}' was computed at revision {revision} and the database (or the colouring it was classed by) has changed since; keep it again with CALL structure.quotient(store: '{name}', ...), or read it with fresh: \"report\""
    )
}

/// Delete every row and index record of `name`, a batch at a time.
fn forget(g: &mut Graph, name: &str) -> Result<u64> {
    let mut gone = 0u64;
    for prefix in [row_prefix(name), index_prefix(name)] {
        loop {
            let mut keys: Vec<Vec<u8>> = Vec::new();
            g.ext_scan(NS, &prefix, &mut |k, _| {
                keys.push(k.to_vec());
                keys.len() < 4_096
            });
            if keys.is_empty() {
                break;
            }
            step(keys.len() as u64)?;
            gone += keys.len() as u64;
            g.ext_write(NS, Vec::new(), keys)?;
        }
    }
    Ok(gone)
}

fn fold(h: u128, k: &[u8], v: &[u8]) -> u128 {
    let mut b = h.to_be_bytes().to_vec();
    b.extend_from_slice(&(k.len() as u32).to_be_bytes());
    b.extend_from_slice(k);
    b.extend_from_slice(v);
    sip128(&b)
}

fn keep(g: &mut Graph, name: &str, by: &By) -> Result<QueryResult> {
    let colouring = match by {
        By::Kept { name: c } => Some(
            keeping_of(g, &Record::Colouring(c.clone()))
                .map(|k| k.kept)
                .ok_or_else(|| {
                    Error::Msg(format!(
                        "no colouring is kept as '{c}'; CALL structure.stored() lists them"
                    ))
                })?,
        ),
        _ => None,
    };
    let (start, from) = begin(g);
    let mut built = build(g, by, "")?;
    forget(g, name)?;
    let (rp, ip) = (row_prefix(name), index_prefix(name));
    let mut content = 0u128;
    let mut puts: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    let mut edge = 0u64;
    while let Some((k, v)) = built.rows.next().map_err(Error::Io)? {
        step(1)?;
        let mut rec =
            Rec::decode(&v).ok_or_else(|| Error::Msg("a quotient row did not decode".into()))?;
        // A kept row's handle is relative to the keeping (`Q3`, `E7`):
        // a reader writes it out with the keeping's own name and digest,
        // which hold a digest of these very rows.
        let (letter, k_) = if k[0] == 0 {
            ('Q', rec.ranks.0 + 1)
        } else {
            edge += 1;
            rec.values[1] = Value::Text(format!("E{edge}"));
            ('E', edge)
        };
        rec.values[13] = Value::Text(format!("{letter}{k_}"));
        let v = rec.encode();
        let mut rk = rp.clone();
        rk.extend_from_slice(&k);
        content = fold(content, &rk, &v);
        let mut ik = ip.clone();
        ik.push(letter as u8);
        ik.extend_from_slice(&k_.to_be_bytes());
        let mut iv = vec![k[0]];
        iv.extend_from_slice(&rec.what);
        content = fold(content, &ik, &iv);
        puts.push((ik, iv));
        puts.push((rk, v));
        if puts.len() >= 4_096 {
            g.ext_write(NS, std::mem::take(&mut puts), Vec::new())?;
        }
    }
    g.ext_write(NS, puts, Vec::new())?;
    let meta = QMeta {
        at: start,
        code: CODE.into(),
        args: by.args(),
        colouring,
        classes: built.classes,
        edge_rows: built.edge_rows,
        nodes: built.nodes,
        edges: built.edges,
        left_values: built.left_values,
        content,
    };
    let raw = meta.encode();
    seal(g, from, vec![(meta_key(name), raw.clone())], Vec::new())?;
    let kept = slices::keeping_hex(slices::keeping("quotient", name, &raw));
    let rows = vec![vec![
        Value::Text(name.to_string()),
        Value::Int(built.classes as i64),
        Value::Int(built.edge_rows as i64),
        Value::Int(built.nodes as i64),
        Value::Int(built.edges as i64),
        Value::Int(shown_at(g, start) as i64),
        Value::Text(kept),
    ]];
    let mut r = QueryResult::table(
        [
            "name",
            "classes",
            "edge_rows",
            "nodes",
            "edges",
            "revision",
            "kept",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
        rows,
    );
    r.message = Some(format!(
        "kept as '{name}': {}{}; read it with CALL structure.quotient(name: '{name}')",
        summary(built.classes, built.nodes, built.edge_rows, built.edges),
        if built.dangling > 0 {
            format!(
                "; {} edges to nodes that do not exist are in no row",
                built.dangling
            )
        } else {
            String::new()
        }
    ));
    r.touched = 1;
    Ok(r)
}

fn read(
    g: &mut Graph,
    name: &str,
    a: &Args,
    text: bool,
    after: Option<&[u8]>,
    limit: usize,
) -> Result<QueryResult> {
    let m = find_meta(g, name)?;
    let fresh = fresh_of(g, &m);
    if !fresh && fresh_arg(a)? == Fresh::Require {
        return Err(Error::Msg(stale_quotient(name, shown_at(g, m.at))));
    }
    let by = By::from(&m.args)?;
    let prefix = row_prefix(name);
    let mut from: Option<Vec<u8>> = after.map(|k| {
        let mut x = prefix.clone();
        x.extend_from_slice(k);
        x
    });
    let mut batch: std::collections::VecDeque<(Vec<u8>, Vec<u8>)> = Default::default();
    let mut done = false;
    let gr: &Graph = g;
    let mut it = || -> Result<Option<(Vec<u8>, Vec<u8>)>> {
        if batch.is_empty() && !done {
            gr.ext_scan_after(NS, &prefix, from.as_deref(), &mut |k, v| {
                batch.push_back((k[prefix.len()..].to_vec(), v.to_vec()));
                batch.len() < 512
            });
            match batch.back() {
                Some((k, _)) => {
                    let mut x = prefix.clone();
                    x.extend_from_slice(k);
                    from = Some(x);
                }
                None => done = true,
            }
        }
        Ok(batch.pop_front())
    };
    let raw = g.ext_get(NS, &meta_key(name)).unwrap_or_default();
    let base = kept_base(name, &raw);
    let p = page(&by, text, Some(&base), after, limit, &mut it)?;
    let mut r = QueryResult::table(columns(text), p.rows);
    let mut msg = format!(
        "the quotient kept as '{name}' at revision {} ({}): {}",
        shown_at(g, m.at),
        if fresh {
            "fresh: nothing it describes has changed since"
        } else {
            "stale: the database or its colouring has changed since"
        },
        summary(m.classes, m.nodes, m.edge_rows, m.edges)
    );
    if let Some(n) = &p.next {
        msg.push_str(&format!(
            "; more: CALL structure.quotient again with after: '{n}' and the same arguments"
        ));
    }
    r.message = Some(msg);
    slices::finish(&mut r, &End::more(p.next.map(Value::Text)));
    Ok(r)
}

/// `structure.quotients()`: the kept quotients.
pub fn listing(g: &mut Graph) -> Result<QueryResult> {
    let mut metas: Vec<(String, Vec<u8>)> = Vec::new();
    g.ext_scan(NS, b"q", &mut |k, v| {
        metas.push((String::from_utf8_lossy(&k[1..]).into_owned(), v.to_vec()));
        true
    });
    let mut rows = Vec::new();
    for (name, v) in metas {
        step(1)?;
        let kept = Value::Text(slices::keeping_hex(slices::keeping("quotient", &name, &v)));
        match QMeta::decode(&v) {
            Some(m) => {
                let fresh = fresh_of(g, &m);
                rows.push(vec![
                    Value::Text(name),
                    Value::Int(shown_at(g, m.at) as i64),
                    Value::Bool(fresh),
                    Value::Int(m.classes as i64),
                    Value::Int(m.edge_rows as i64),
                    Value::Int(m.nodes as i64),
                    Value::Int(m.edges as i64),
                    Value::Text(m.code.clone()),
                    Value::Text(By::from(&m.args).map(|b| b.json()).unwrap_or_default()),
                    kept,
                ]);
            }
            None => rows.push(vec![
                Value::Text(name),
                Value::Null,
                Value::Bool(false),
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Text("unreadable".into()),
                Value::Null,
                kept,
            ]),
        }
    }
    let n = rows.len();
    let mut r = QueryResult::table(
        [
            "name",
            "revision",
            "fresh",
            "classes",
            "edge_rows",
            "nodes",
            "edges",
            "code",
            "args",
            "kept",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
        rows,
    );
    r.message = Some(format!("{n} kept quotients"));
    Ok(r)
}

pub fn drop_quotient(g: &mut Graph, name: &str) -> Result<QueryResult> {
    find_meta(g, name)?;
    let (_, from) = begin(g);
    let gone = forget(g, name)?;
    seal(g, from, Vec::new(), vec![meta_key(name)])?;
    let mut r = QueryResult::message(format!(
        "dropped the quotient '{name}' ({} records)",
        gone + 1
    ));
    r.touched = 1;
    Ok(r)
}

// ---------------------------------------------------------------- expand

/// What a handle names.
enum Target {
    /// Members of the class with this key (kept) or this id (in the call).
    Class(Option<Vec<u8>>, u128),
    /// Edges of the row: (from key, type, to key) when kept, its id.
    Edges(Option<(Vec<u8>, String, Vec<u8>)>, u128),
}

/// The kept quotient a handle names, if it names one: `q.<name>~...`.
pub fn handle_name(of: &str) -> Option<String> {
    let rest = of.strip_prefix("q.")?;
    let (name, _) = rest.split_once('~')?;
    Some(name.to_string())
}

/// A length and that many bytes, as `codec::put_bytes` writes them.
fn read_bytes(r: &mut Reader<'_>) -> Option<Vec<u8>> {
    let n = r.varint().ok()? as usize;
    if n > r.remaining() {
        return None;
    }
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(r.u8().ok()?);
    }
    Some(out)
}

fn parse_hex128(t: &str) -> Option<u128> {
    (t.len() == 32 && t.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .then(|| u128::from_str_radix(t, 16).ok())
        .flatten()
}

fn bad_handle(of: &str) -> Error {
    Error::Msg(format!(
        "of: '{of}' is not a quotient's handle; pass a row's handle as structure.quotient gave it"
    ))
}

/// `structure.expand(of: <a quotient's handle>)`: exactly the members of
/// a class, or the edges of an edge row, from the graph as it is now, in
/// slices: members by id, edges by (from, edge id).
pub fn expand(g: &mut Graph, a: &Args, of: &str) -> Result<QueryResult> {
    let g: &Graph = g;
    let limit = limit_arg(a)?;
    let (by, target) = match handle_name(of) {
        Some(name) => {
            let m = find_meta(g, &name)?;
            let by = By::from(&m.args)?;
            let raw = g.ext_get(NS, &meta_key(&name)).unwrap_or_default();
            let tail = &of[2 + name.len() + 1..];
            let (kept, rel) = tail.split_once('.').ok_or_else(|| bad_handle(of))?;
            // A handle of another keeping names a row of rows no longer
            // kept: refused as data, never answered from this keeping.
            if format!("q.{name}~{kept}") != kept_base(&name, &raw) {
                let end = End::cannot(slices::Reason::Replaced, None);
                return Ok(slices::cannot(
                    &end,
                    Some(format!(
                        "of: '{of}' is a handle of a keeping of '{name}' that is no longer kept (it was kept again or dropped since); ask the quotient again for its handles"
                    )),
                ));
            }
            let (letter, k) = rel.split_at(1.min(rel.len()));
            let k: u64 = k.parse().map_err(|_| bad_handle(of))?;
            let kb = match letter {
                "Q" => 0u8,
                "E" => 1u8,
                _ => return Err(bad_handle(of)),
            };
            let mut ik = index_prefix(&name);
            ik.push(letter.as_bytes()[0]);
            ik.extend_from_slice(&k.to_be_bytes());
            let rec = g
                .ext_get(NS, &ik)
                .filter(|v| v.first() == Some(&kb))
                .ok_or_else(|| {
                    Error::Msg(format!(
                        "the quotient kept as '{name}' has no row {rel}; its rows are Q1 to Q{} and E1 to E{}",
                        m.classes, m.edge_rows
                    ))
                })?;
            let target = if kb == 0 {
                Target::Class(Some(rec[1..].to_vec()), 0)
            } else {
                let mut r = Reader::new(&rec[1..]);
                let f = read_bytes(&mut r).ok_or_else(|| bad_handle(of))?;
                let t = read_bytes(&mut r)
                    .and_then(|t| String::from_utf8(t).ok())
                    .ok_or_else(|| bad_handle(of))?;
                let to = read_bytes(&mut r).ok_or_else(|| bad_handle(of))?;
                Target::Edges(Some((f, t, to)), 0)
            };
            (by, target)
        }
        None => {
            let rest = of.strip_prefix("q-").ok_or_else(|| bad_handle(of))?;
            let (d, tail) = rest.split_once('-').ok_or_else(|| bad_handle(of))?;
            let by = By::from(a)?;
            if d != format!("{:016x}", by.digest()) {
                return Err(Error::Msg(format!(
                    "of: '{of}' is a handle of a quotient asked with another partition; pass the same by:, key:, colors: and colour arguments as the call that gave it, or keep the quotient (store:) and expand its handles"
                )));
            }
            if tail.len() != 33 {
                return Err(bad_handle(of));
            }
            let (kind, hx) = tail.split_at(1);
            let h = parse_hex128(hx).ok_or_else(|| bad_handle(of))?;
            let target = match kind {
                "c" => Target::Class(None, h),
                "e" => Target::Edges(None, h),
                _ => return Err(bad_handle(of)),
            };
            (by, target)
        }
    };
    let mut cl = Classifier::new(g, &by)?;
    let is_class = matches!(target, Target::Class(..));
    let mut rows: Vec<Vec<Value>> = Vec::new();
    let mut next: Option<Value> = None;
    let mut key = Vec::new();
    let mut other = Vec::new();
    // Members of a class (or of an edge row's source class), in id order
    // from `from`: by the class key's first label when the key is known.
    let first_label = |k: &[u8]| key_labels(k).0.into_iter().next();
    let node_row = |id: u64| -> Vec<Value> {
        let mut labels = g.node_labels(id);
        labels.sort();
        let mut props = g.node_props(id);
        notation::sort_props(&mut props);
        vec![
            Value::Text("node".into()),
            Value::Int(id as i64),
            Value::List(labels.into_iter().map(Value::Text).collect()),
            Value::Null,
            Value::Null,
            Value::Null,
            Value::List(
                props
                    .into_iter()
                    .map(|(k, v)| Value::List(vec![Value::Text(k), v]))
                    .collect(),
            ),
        ]
    };
    let matches =
        |cl: &mut Classifier, id: u64, want: &(Option<Vec<u8>>, u128), buf: &mut Vec<u8>| {
            if !cl.key_of(id, buf) {
                return false;
            }
            match &want.0 {
                Some(k) => buf == k,
                None => sip128(buf) == want.1,
            }
        };
    match target {
        Target::Class(k, h) => {
            let after = match a.get("after") {
                None | Some(Value::Null) => 0,
                Some(v) => v.as_i64().filter(|x| *x >= 0).ok_or_else(|| {
                    Error::Msg(format!(
                        "after: {v} is not where a class's members continue; pass back the end row's next as given"
                    ))
                })? as u64 + 1,
            };
            let lab = k
                .as_deref()
                .and_then(first_label)
                .and_then(|l| g.strings.lookup(&l));
            let want = (k, h);
            let mut failed: Option<Error> = None;
            let mut last = 0u64;
            g.scan_nodes(lab, after, usize::MAX, &mut |id| {
                if let Err(e) = step(1) {
                    failed = Some(e);
                    return false;
                }
                if !matches(&mut cl, id, &want, &mut key) {
                    return true;
                }
                if rows.len() == limit {
                    next = Some(Value::Int(last as i64));
                    return false;
                }
                rows.push(node_row(id));
                last = id;
                true
            });
            if let Some(e) = failed {
                return Err(e);
            }
        }
        Target::Edges(k, h) => {
            let (after_from, after_edge) = match a.get("after") {
                None | Some(Value::Null) => (0u64, None),
                Some(Value::Text(t)) => {
                    let bad = || {
                        Error::Msg(format!(
                            "after: '{t}' is not where an edge row's edges continue; pass back the end row's next as given"
                        ))
                    };
                    let (f, e) = t.split_once(':').ok_or_else(bad)?;
                    (
                        f.parse().map_err(|_| bad())?,
                        Some(e.parse::<u64>().map_err(|_| bad())?),
                    )
                }
                Some(v) => {
                    return Err(Error::Msg(format!(
                        "after: {v} is not where an edge row's edges continue; pass back the end row's next as given"
                    )))
                }
            };
            let (from_key, etype, to_key) = match &k {
                Some((f, t, to)) => (Some(f.clone()), Some(t.clone()), Some(to.clone())),
                None => (None, None, None),
            };
            let lab = from_key
                .as_deref()
                .and_then(first_label)
                .and_then(|l| g.strings.lookup(&l));
            let tid = etype.as_deref().and_then(|t| g.strings.lookup(t));
            if etype.is_some() && tid.is_none() {
                // No edge has the type now.
            } else {
                let mut failed: Option<Error> = None;
                let mut stop = false;
                let mut cands: Vec<crate::types::Adj> = Vec::new();
                g.scan_nodes(lab, after_from, usize::MAX, &mut |id| {
                    if let Err(e) = step(1) {
                        failed = Some(e);
                        return false;
                    }
                    if !cl.key_of(id, &mut key) {
                        return true;
                    }
                    if let Some(f) = &from_key {
                        if &key != f {
                            return true;
                        }
                    }
                    let fh = sip128(&key);
                    cands.clear();
                    let mut tally = crate::meter::Tally::new();
                    g.for_each_adj_while(id, Dir::Out, tid, |x| {
                        if tally.spent(1) {
                            return false;
                        }
                        cands.push(x);
                        true
                    });
                    tally.flush();
                    if let Err(e) = crate::meter::check() {
                        failed = Some(e);
                        return false;
                    }
                    cands.sort_by_key(|x| x.edge);
                    for x in &cands {
                        if id == after_from && after_edge.is_some_and(|e| x.edge <= e) {
                            continue;
                        }
                        if !cl.key_of(x.other, &mut other) {
                            continue;
                        }
                        let tname = g.strings.name(x.etype);
                        let hit = match (&to_key, &etype) {
                            (Some(tk), Some(_)) => &other == tk,
                            _ => {
                                let mut eb = fh.to_be_bytes().to_vec();
                                super::put_str(&mut eb, tname);
                                eb.extend_from_slice(&sip128(&other).to_be_bytes());
                                sip128(&eb) == h
                            }
                        };
                        if !hit {
                            continue;
                        }
                        if rows.len() == limit {
                            stop = true;
                            return false;
                        }
                        let mut props = g.edge_props(x.edge);
                        notation::sort_props(&mut props);
                        rows.push(vec![
                            Value::Text("edge".into()),
                            Value::Int(x.edge as i64),
                            Value::Null,
                            Value::Text(tname.to_string()),
                            Value::Int(id as i64),
                            Value::Int(x.other as i64),
                            Value::List(
                                props
                                    .into_iter()
                                    .map(|(k, v)| Value::List(vec![Value::Text(k), v]))
                                    .collect(),
                            ),
                        ]);
                    }
                    true
                });
                if let Some(e) = failed {
                    return Err(e);
                }
                if stop {
                    if let Some(last) = rows.last() {
                        next = Some(Value::Text(format!("{}:{}", last[4], last[1])));
                    }
                }
            }
        }
    }
    let n = rows.len();
    let mut r = QueryResult::table(
        ["kind", "id", "labels", "type", "from", "to", "props"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        rows,
    );
    let mut msg = format!(
        "{n} {} of {of}, as the graph has them now",
        if is_class { "members" } else { "edges" }
    );
    if let Some(v) = &next {
        msg.push_str(&format!(
            "; more: CALL structure.expand again with after: '{}' and the same arguments",
            match v {
                Value::Text(t) => t.clone(),
                v => v.to_string(),
            }
        ));
    }
    r.message = Some(msg);
    slices::finish(&mut r, &End::more(next));
    Ok(r)
}

/// The text of a kept quotient and what it leaves out (nodes, values,
/// edges), for `plan`'s lossy candidate.
pub fn kept_text(g: &Graph, name: &str) -> Result<(String, QMeta, u64)> {
    let m = find_meta(g, name)?;
    let by = By::from(&m.args)?;
    let raw = g.ext_get(NS, &meta_key(name)).unwrap_or_default();
    let mut text = header(Some(&kept_base(name, &raw)));
    text.push_str(LEGEND);
    let prefix = row_prefix(name);
    let mut after: Option<Vec<u8>> = None;
    let mut count = 0u64;
    loop {
        let mut batch: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        g.ext_scan_after(NS, &prefix, after.as_deref(), &mut |k, v| {
            batch.push((k.to_vec(), v.to_vec()));
            batch.len() < 512
        });
        let Some((last, _)) = batch.last() else { break };
        after = Some(last.clone());
        for (_, v) in &batch {
            step(1)?;
            let rec = Rec::decode(v).ok_or_else(|| {
                Error::Msg("a quotient's row does not decode; keep it again".into())
            })?;
            text.push_str(&line(&by, &rec, false));
            text.push('\n');
            count += 1;
        }
    }
    Ok((text, m, count))
}
