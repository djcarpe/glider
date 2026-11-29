//! `embed`: vectors computed from the graph itself, with no model and no
//! dependency, written into `vector` spaces.
//!
//! ```text
//! CREATE EXTENSION changes            (to bring spaces up to date from what changed)
//! CREATE EXTENSION vector
//! CREATE EXTENSION embed
//! CALL embed.fastrp(space: "shape", dims: 64, iterations: 4, types: [...], dir: "out", seed: 1)
//! CALL embed.propagate(space: "near", from: "text", hops: 2, weights: [1, 0.5, 0.25], types: [...])
//! CALL embed.pool(space: "around", from: "text", by: "radius", radius: 2, labels: ["Station"])
//! CALL embed.edges(space: "links", from: "shape", op: "mean")
//! CALL embed.fastrp(..., update: true)          only what can have changed since the last run
//! CALL embed.fastrp(..., limit: 10000)          in pieces: then again with after: the end row's next
//! CALL embed.runs()                             runs in progress
//! CALL embed.cancel(space: "shape")             forget a run in progress
//! ```
//!
//! A vector is derived data (docs/DERIVED.md, D1): two nodes whose vectors
//! lie close together are candidates for a person or a rule to look at,
//! never the same thing. Nothing here writes the graph: the procedures
//! write vector spaces, and two kinds of small record in this extension's
//! keyspace.
//!
//! **What a run is.** Every procedure is a sequence of *phases*, each a
//! walk over node ids, edge ids or records in ascending order. Everything
//! a run needs between two records it handles (the iterates of `fastrp`
//! and `propagate`, the nodes within reach of a change, a partial sum, the
//! run's own cursor) is scratch, kept beside the database by [`scratch`]:
//! not logged, not replicated, not checkpointed, not moving the revision.
//! So a call can stop after any record (`limit:`), the next call carries
//! on, and one call without a limit is the same walk without the stops.
//! Between two calls the run checks that nothing it reads has changed
//! ([`quiet`]) and that its scratch is this graph object's; if not, the
//! call is refused and says the run must start again. A call writes its
//! scratch before its run record, and every write is one a redone call
//! makes again the same way, so a call that fails costs nothing but work.
//!
//! **Keyspace `embed`: only what must survive.**
//!
//! | key | value |
//! |---|---|
//! | `r<space>` | which run is in progress (its scratch token): written when it starts, removed when it ends |
//! | `d<space>` | the last finished run: the space's number and creation, and the position its result reflects, where updates start from |
//! | `p<space>` | what an unfinished run has written ([`Unfinished`]): an update may start again over it |
//! | `m<space><id>`, `M<space><len><key><id>` | pool by property (and radius with `identity:`): the group a node was counted in, and each group's members, which an update needs to take a node out of its old group |
//! | `T<space><key>` | pool: a group or key an unfinished run touched, so that an update started again recomputes it |
//!
//! None of it is configuration, so `CLEAR` wipes it. Every loop over
//! nodes, edges or records passes through [`step`], the one place the
//! statement budget (G2) is to be counted.

mod edges;
mod layered;
mod pool;
pub(crate) mod scratch;

use scratch::{fail_point, Scratch};
pub use scratch::{fail_write_after, scratch_pages, writes_counted};

use std::collections::{BTreeMap, BTreeSet};

use super::changes::{self, Kind};
use super::slices::{self, End, Reason};
use super::vector::{self, Follows, Metric, Of, Space, Target};
use super::{Args, Extension, Spec};
use crate::graph::{Error, Graph, Result};
use crate::query::QueryResult;
use crate::types::{Adj, Dir};
use crate::value::Value;

pub struct Embed;

/// The keyspace, and the extension's name.
pub const NS: &str = "embed";

/// The code versions recorded in the spaces each procedure writes (D3).
pub const CODE_FASTRP: &str = "embed-fastrp/1";
pub const CODE_PROPAGATE: &str = "embed-propagate/1";
pub const CODE_POOL: &str = "embed-pool/1";
pub const CODE_EDGES: &str = "embed-edges/1";

/// Records read from the keyspace at a time.
const SCAN: usize = 256;
/// Writes buffered before they go out as one record.
const FLUSH: usize = 2_048;
/// Vectors put in one call of `vector::put`.
const PUTS: usize = 1_000;

const PROCEDURES: &[Spec] = &[
    Spec {
        name: "fastrp",
        args: "(space, dims, iterations, weights, self_weight, normalization, sparsity, seed, types, dir, labels, start, identity, from, mix, update, otherwise, limit, after)",
        doc: "Random projections averaged over neighbours (FastRP) into a new space of unit vectors",
    },
    Spec {
        name: "propagate",
        args: "(space, from, hops, weights, type_weights, types, dir, labels, update, otherwise, limit, after)",
        doc: "Each node's vector from an existing space blended with its neighbours', by hop and edge type, in that space's dimensions",
    },
    Spec {
        name: "pool",
        args: "(space, from, by, radius, key, prefix, types, dir, labels, identity, max_members, update, otherwise, limit, after)",
        doc: "One vector for each group of nodes (a node's surroundings, a property value, the whole graph) from its members' vectors",
    },
    Spec {
        name: "edges",
        args: "(space, from, op, type_weight, seed, types, update, otherwise, limit, after)",
        doc: "A vector for each edge from its endpoints' vectors and its type",
    },
    Spec {
        name: "runs",
        args: "()",
        doc: "Runs in progress: their space, procedure, phase and counts",
    },
    Spec {
        name: "cancel",
        args: "(space)",
        doc: "Forget a run in progress (its records are removed in this call)",
    },
];

/// G2 (statement budgets): one statement step per node, edge or record a
/// procedure handles goes here, the only place this extension's loops
/// count.
#[inline]
fn step(n: u64) -> Result<()> {
    crate::meter::steps(n)
}

// ------------------------------------------------------------ randomness

/// SplitMix64's output function: a bijection of 64 bits that scrambles
/// every input bit into every output bit.
fn mix64(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A 64-bit key for `bytes` under `seed` and a tag saying what they are.
fn key_hash(seed: u64, tag: u8, bytes: &[u8]) -> u64 {
    let mut b = Vec::with_capacity(9 + bytes.len());
    b.extend_from_slice(&seed.to_be_bytes());
    b.push(tag);
    b.extend_from_slice(bytes);
    let h = super::structure::sip128(&b);
    (h >> 64) as u64 ^ h as u64
}

/// The sparse random vector of a key: each element +1 or -1 with
/// probability 1/(2s) each, else 0 (Achlioptas, Li et al.), never all
/// zeros (then one element, chosen by the key, is 1).
fn sparse(key: u64, s: u64, out: &mut [f64]) {
    let mut any = false;
    for (i, x) in out.iter_mut().enumerate() {
        let h = mix64(key ^ mix64(i as u64 + 1));
        *x = match h % (2 * s) {
            0 => 1.0,
            1 => -1.0,
            _ => 0.0,
        };
        any |= *x != 0.0;
    }
    if !any {
        let d = out.len() as u64;
        out[(key % d) as usize] = 1.0;
    }
}

/// A dense random unit vector for a key: every element +-1/sqrt(d).
fn dense_unit(key: u64, out: &mut [f64]) {
    let e = 1.0 / (out.len() as f64).sqrt();
    for (i, x) in out.iter_mut().enumerate() {
        *x = if mix64(key ^ mix64(i as u64 + 1)) & 1 == 0 {
            e
        } else {
            -e
        };
    }
}

// --------------------------------------------------------------- vectors

/// A sum in index order from +0.0 (see `vector::score` for why a library
/// sum is not used).
fn norm(v: &[f64]) -> f64 {
    let mut t = 0.0f64;
    for x in v {
        t += x * x;
    }
    t.sqrt()
}

/// `v` at unit length in place; false (and unchanged) when it is zero.
fn unit(v: &mut [f64]) -> bool {
    let n = norm(v);
    if n == 0.0 {
        return false;
    }
    for x in v.iter_mut() {
        *x /= n;
    }
    true
}

fn is_zero(v: &[f64]) -> bool {
    v.iter().all(|x| *x == 0.0)
}

fn pack32(v: &[f64]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 * v.len());
    for x in v {
        out.extend_from_slice(&(*x as f32).to_le_bytes());
    }
    out
}

fn unpack32(b: &[u8], out: &mut [f64]) -> bool {
    if b.len() != 4 * out.len() {
        return false;
    }
    for (x, c) in out.iter_mut().zip(b.chunks_exact(4)) {
        *x = f32::from_le_bytes([c[0], c[1], c[2], c[3]]) as f64;
    }
    true
}

/// A node's vector in a source space, as 64-bit floats, at unit length
/// when `unit_len` (a cosine or normalised source); None when it has none
/// or it is zero.
fn source_vector(g: &Graph, s: &Space, id: u64, unit_len: bool) -> Option<Vec<f64>> {
    let (v, _) = vector::get(g, s, &Target::Id(id))?;
    let mut v: Vec<f64> = v.into_iter().map(|x| x as f64).collect();
    if is_zero(&v) {
        return None;
    }
    if unit_len {
        unit(&mut v);
    }
    Some(v)
}

/// Whether a source space's vectors are taken at unit length.
fn unit_source(s: &Space) -> bool {
    s.normalized || s.metric == Metric::Cosine
}

// ----------------------------------------------------------- following

/// Which edges a procedure follows: types (all when none are named) and a
/// direction.
#[derive(Clone)]
struct Follow {
    types: Option<Vec<bool>>,
    dir: Dir,
}

fn flip(d: Dir) -> Dir {
    match d {
        Dir::Out => Dir::In,
        Dir::In => Dir::Out,
        Dir::Both => Dir::Both,
    }
}

impl Follow {
    fn new(g: &Graph, types: &[String], dir: Dir) -> Follow {
        let types = (!types.is_empty()).then(|| {
            let mut t = vec![false; g.strings.len()];
            for name in types {
                if let Some(i) = g.strings.lookup(name) {
                    t[i as usize] = true;
                }
            }
            t
        });
        Follow { types, dir }
    }

    fn ok(&self, etype: u32) -> bool {
        match &self.types {
            None => true,
            Some(t) => t.get(etype as usize).copied().unwrap_or(false),
        }
    }

    /// The followed edges at `id`: in the direction followed, or against
    /// it (`back`): the nodes whose vectors use this one's. Outgoing then
    /// incoming, each by (type, edge id): the same order on both tiers.
    /// One statement step an edge, counted as it goes, so that a hub's
    /// adjacency stops when the budget does.
    fn each(&self, g: &Graph, id: u64, back: bool, mut f: impl FnMut(Adj)) -> Result<()> {
        let d = if back { flip(self.dir) } else { self.dir };
        let mut tally = crate::meter::Tally::new();
        let mut stop = false;
        g.for_each_adj_while(id, d, None, |a| {
            if self.ok(a.etype) {
                f(a);
                if tally.spent(1) {
                    stop = true;
                    return false;
                }
            }
            true
        });
        if stop || tally.flush() {
            crate::meter::check()?;
        }
        Ok(())
    }

    /// Followed edges at `id`. Counted as [`Follow::each`]; a stop sticks
    /// and is returned by the statement's next step.
    fn degree(&self, g: &Graph, id: u64) -> u64 {
        let mut n = 0;
        let _ = self.each(g, id, false, |_| n += 1);
        n
    }
}

fn dir_arg(a: &Args, default: Dir) -> Result<Dir> {
    match a.str("dir").map(|d| d.to_ascii_lowercase()).as_deref() {
        None => Ok(default),
        Some("out") => Ok(Dir::Out),
        Some("in") => Ok(Dir::In),
        Some("both") => Ok(Dir::Both),
        Some(d) => Err(Error::Msg(format!(
            "dir: '{d}' is not one of out, in, both"
        ))),
    }
}

fn dir_name(d: Dir) -> &'static str {
    match d {
        Dir::Out => "out",
        Dir::In => "in",
        Dir::Both => "both",
    }
}

/// Labels that select nodes: none means every node.
struct Select {
    labels: Option<Vec<u32>>,
}

impl Select {
    fn new(g: &Graph, labels: &[String]) -> Select {
        Select {
            labels: (!labels.is_empty())
                .then(|| labels.iter().filter_map(|l| g.strings.lookup(l)).collect()),
        }
    }
    fn picks(&self, g: &Graph, id: u64) -> bool {
        let Some(node) = g.node_shared(id) else {
            return false;
        };
        match &self.labels {
            None => true,
            Some(ls) => node.labels().iter().any(|l| ls.contains(l)),
        }
    }
}

/// The value of the first of `keys` a node has, as JSON (so `"1"` and `1`
/// differ), with the key's name.
fn identity_of(g: &Graph, keys: &[String], id: u64) -> Option<(String, Value)> {
    let node = g.node_shared(id)?;
    for k in keys {
        if let Some(v) = g
            .strings
            .lookup(k)
            .and_then(|kid| node.prop(kid))
            .filter(|v| *v != Value::Null)
        {
            return Some((k.clone(), v));
        }
    }
    None
}

// --------------------------------------------------------------- config

/// A canonical JSON object written key by key, so the same arguments give
/// the same text (it is the space's `config`, D3).
struct Json(Vec<String>);

impl Json {
    fn new() -> Json {
        Json(Vec::new())
    }
    fn raw(mut self, k: &str, v: String) -> Json {
        self.0
            .push(format!("{}:{v}", Value::Text(k.into()).to_json()));
        self
    }
    fn s(self, k: &str, v: &str) -> Json {
        self.raw(k, Value::Text(v.into()).to_json())
    }
    fn n(self, k: &str, v: f64) -> Json {
        self.raw(k, num(v))
    }
    fn u(self, k: &str, v: u64) -> Json {
        self.raw(k, v.to_string())
    }
    fn list(self, k: &str, v: &[String]) -> Json {
        let items: Vec<String> = v.iter().map(|x| Value::Text(x.clone()).to_json()).collect();
        self.raw(k, format!("[{}]", items.join(",")))
    }
    fn nums(self, k: &str, v: &[f64]) -> Json {
        let items: Vec<String> = v.iter().map(|x| num(*x)).collect();
        self.raw(k, format!("[{}]", items.join(",")))
    }
    fn done(self) -> String {
        format!("{{{}}}", self.0.join(","))
    }
}

fn num(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// What a derived space records of the space it was computed from, so
/// that it says what made it and is refused for update when that space
/// was made again.
fn source_json(s: &Space) -> String {
    let o = |v: &Option<String>| {
        v.as_ref()
            .map_or("null".to_string(), |t| Value::Text(t.clone()).to_json())
    };
    Json::new()
        .s("space", &s.name)
        .u("created", s.created)
        .u("dims", s.dims as u64)
        .s("metric", s.metric.name())
        .raw("normalized", s.normalized.to_string())
        .raw("algorithm", o(&s.algorithm))
        .raw("config", o(&s.config))
        .raw("model", o(&s.model))
        .raw("model_version", o(&s.model_version))
        .s("code", &s.code)
        .done()
}

fn finite(a: &Args, key: &str, default: f64) -> Result<f64> {
    match a.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_f64()
            .filter(|x| x.is_finite())
            .ok_or_else(|| Error::Msg(format!("{key}: expected a finite number, got {v}"))),
    }
}

fn floats(a: &Args, key: &str) -> Result<Option<Vec<f64>>> {
    match a.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::List(items)) => items
            .iter()
            .map(|v| {
                v.as_f64()
                    .filter(|x| x.is_finite())
                    .ok_or_else(|| Error::Msg(format!("{key}: expected finite numbers, got {v}")))
            })
            .collect::<Result<Vec<_>>>()
            .map(Some),
        Some(v) => Err(Error::Msg(format!(
            "{key}: expected a list of numbers, got {v}"
        ))),
    }
}

fn int_in(a: &Args, key: &str, default: u64, lo: u64, hi: u64) -> Result<u64> {
    match a.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => match v.as_i64() {
            Some(i) if i >= lo as i64 && i <= hi as i64 => Ok(i as u64),
            _ => Err(Error::Msg(format!(
                "{key}: expected a whole number from {lo} to {hi}, got {v}"
            ))),
        },
    }
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v.dedup();
    v
}

fn source_arg(g: &Graph, a: &Args, required: bool) -> Result<Option<Space>> {
    let Some(name) = a.str("from") else {
        if required {
            return Err(Error::Msg(
                "from: name the vector space whose vectors this starts from".into(),
            ));
        }
        return Ok(None);
    };
    let s = vector::space(g, &name).ok_or_else(|| {
        Error::Msg(format!(
            "from: no vector space named '{name}'; CALL vector.spaces() lists them"
        ))
    })?;
    if s.of != Of::Node {
        return Err(Error::Msg(format!(
            "from: space '{name}' is about {}s, and this needs a space of nodes",
            s.of.name()
        )));
    }
    Ok(Some(s))
}

fn target_name(a: &Args) -> Result<String> {
    a.str("space")
        .ok_or_else(|| Error::Msg("space: name the vector space to write".into()))
}

/// A space definition as a procedure makes it (`sid` and `created` are set
/// when it is made).
#[allow(clippy::too_many_arguments)]
fn definition(
    name: &str,
    dims: usize,
    metric: Metric,
    normalized: bool,
    of: Of,
    follows: Follows,
    labels: Vec<String>,
    algorithm: &str,
    config: String,
    model: Option<&Space>,
    code: &str,
) -> Space {
    Space {
        name: name.to_string(),
        sid: 0,
        dims,
        metric,
        normalized,
        of,
        follows,
        labels,
        algorithm: Some(algorithm.into()),
        config: Some(config),
        model: model.and_then(|m| m.model.clone()),
        model_version: model.and_then(|m| m.model_version.clone()),
        code: code.into(),
        at: None,
        created: 0,
    }
}

// ------------------------------------------------------------- the run

/// A run in progress, kept in its scratch between calls.
#[derive(Clone, Debug, Default, PartialEq)]
struct Run {
    procedure: u8,
    /// The space's definition as JSON: a call continues a run only with
    /// the same arguments.
    config: String,
    update: bool,
    /// For an update: the position the space reflected before it.
    base: u64,
    phase: u8,
    level: u8,
    /// Where the current phase stopped (its meaning is the phase's).
    cursor: Vec<u8>,
    /// A partial sum carried between calls (pool).
    acc: Vec<u8>,
    written: u64,
    removed: u64,
    recomputed: u64,
    affected: u64,
    steps: u64,
    calls: u64,
    /// Why a full run was made when an update was asked for.
    why: String,
    /// The most steps and milliseconds one record of this run has taken
    /// under a budget, for later calls to end their pieces in time.
    max_steps: u64,
    max_ms: u64,
    /// A call of this run is under way: set (in the run's scratch) before
    /// a call writes anything, cleared when it ends. Found set, the last
    /// call failed or was stopped, and what it left beside the database
    /// cannot be trusted: the run must start again.
    busy: bool,
    /// The log's end when the call that wrote this record finished:
    /// nothing was written since when the log still ends there (or one
    /// commit marker later).
    end: u64,
}

const RUN_VERSION: u8 = 4;

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&(b.len() as u32).to_be_bytes());
    out.extend_from_slice(b);
}

struct Rd<'a>(&'a [u8], usize);

impl<'a> Rd<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.0.get(self.1..self.1.checked_add(n)?)?;
        self.1 += n;
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4)
            .map(|b| u32::from_be_bytes(b.try_into().unwrap()))
    }
    fn u64(&mut self) -> Option<u64> {
        self.take(8)
            .map(|b| u64::from_be_bytes(b.try_into().unwrap()))
    }
    fn bytes(&mut self) -> Option<Vec<u8>> {
        let n = self.u32()? as usize;
        self.take(n).map(|b| b.to_vec())
    }
}

impl Run {
    fn encode(&self) -> Vec<u8> {
        let mut out = vec![RUN_VERSION];
        out.push(self.procedure);
        out.push(self.update as u8);
        out.extend_from_slice(&self.base.to_be_bytes());
        out.push(self.phase);
        out.push(self.level);
        out.push(self.busy as u8);
        for n in [
            self.written,
            self.removed,
            self.recomputed,
            self.affected,
            self.steps,
            self.calls,
            self.end,
            self.max_steps,
            self.max_ms,
        ] {
            out.extend_from_slice(&n.to_be_bytes());
        }
        put_bytes(&mut out, self.config.as_bytes());
        put_bytes(&mut out, self.why.as_bytes());
        put_bytes(&mut out, &self.cursor);
        put_bytes(&mut out, &self.acc);
        out
    }

    fn decode(b: &[u8]) -> Option<Run> {
        let mut r = Rd(b, 0);
        if r.u8()? != RUN_VERSION {
            return None;
        }
        let mut run = Run {
            procedure: r.u8()?,
            update: r.u8()? == 1,
            base: r.u64()?,
            phase: r.u8()?,
            level: r.u8()?,
            busy: r.u8()? == 1,
            ..Run::default()
        };
        run.written = r.u64()?;
        run.removed = r.u64()?;
        run.recomputed = r.u64()?;
        run.affected = r.u64()?;
        run.steps = r.u64()?;
        run.calls = r.u64()?;
        run.end = r.u64()?;
        run.max_steps = r.u64()?;
        run.max_ms = r.u64()?;
        run.config = String::from_utf8(r.bytes()?).ok()?;
        run.why = String::from_utf8(r.bytes()?).ok()?;
        run.cursor = r.bytes()?;
        run.acc = r.bytes()?;
        (r.1 == b.len()).then_some(run)
    }

    fn cursor_u64(&self) -> u64 {
        self.cursor
            .as_slice()
            .try_into()
            .map(u64::from_be_bytes)
            .unwrap_or(0)
    }

    /// The next phase, from its start.
    fn next(&mut self, phase: u8) {
        self.phase = phase;
        self.level = 0;
        self.cursor.clear();
        self.acc.clear();
    }
}

fn run_key(name: &str) -> Vec<u8> {
    let mut k = b"r".to_vec();
    k.extend_from_slice(name.as_bytes());
    k
}

fn done_key(name: &str) -> Vec<u8> {
    let mut k = b"d".to_vec();
    k.extend_from_slice(name.as_bytes());
    k
}

/// What the last finished run of a space left: the space it wrote (number
/// and creation) and the position its result reflects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Done {
    sid: u32,
    created: u64,
    pos: u64,
}

fn load_done(g: &Graph, name: &str) -> Option<Done> {
    let b = g.ext_get(NS, &done_key(name))?;
    let mut r = Rd(&b, 0);
    let d = Done {
        sid: r.u32()?,
        created: r.u64()?,
        pos: r.u64()?,
    };
    (r.1 == b.len()).then_some(d)
}

fn done_value(d: &Done) -> Vec<u8> {
    let mut v = d.sid.to_be_bytes().to_vec();
    v.extend_from_slice(&d.created.to_be_bytes());
    v.extend_from_slice(&d.pos.to_be_bytes());
    v
}

/// What an unfinished run of a space has written to it so far
/// (`p<space>`, written by every call that wrote, removed when a run
/// finishes): whether it was an update and from which base, a digest of
/// its arguments, and the space's [`vector::Touched`] after its last
/// write. An update may start again from the last finished run over what
/// such an update wrote (it redoes a superset); a full run that did not
/// finish leaves no base at all (its start removed `d<space>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Unfinished {
    /// The space it wrote: its number and creation.
    sid: u32,
    created: u64,
    update: bool,
    config: u64,
    base: u64,
    put: u64,
    removed: u64,
}

fn unfinished_key(name: &str) -> Vec<u8> {
    let mut k = b"p".to_vec();
    k.extend_from_slice(name.as_bytes());
    k
}

fn load_unfinished(g: &Graph, name: &str) -> Option<Unfinished> {
    let b = g.ext_get(NS, &unfinished_key(name))?;
    let mut r = Rd(&b, 0);
    let u = Unfinished {
        sid: r.u32()?,
        created: r.u64()?,
        update: r.u8()? == 1,
        config: r.u64()?,
        base: r.u64()?,
        put: r.u64()?,
        removed: r.u64()?,
    };
    (r.1 == b.len()).then_some(u)
}

fn unfinished_value(u: &Unfinished) -> Vec<u8> {
    let mut v = u.sid.to_be_bytes().to_vec();
    v.extend_from_slice(&u.created.to_be_bytes());
    v.push(u.update as u8);
    for n in [u.config, u.base, u.put, u.removed] {
        v.extend_from_slice(&n.to_be_bytes());
    }
    v
}

fn digest_of(config: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in config.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Whether nothing has been written since `end` (the end of the run's own
/// record): the log ends there, or one commit marker later and committed.
fn untouched_since(g: &Graph, end: u64) -> bool {
    let now = g.log_end();
    now == end || (now == g.revision() && now == end + crate::storage::log::FRAME_BYTES)
}

/// Why a run cannot carry on from where its last call stopped, if it
/// cannot: something it reads changed since. Nothing written at all is
/// the cheap answer; otherwise the change journal must say that no node,
/// edge or adjacency changed, and the source and target spaces must not
/// have been written by anyone else.
fn quiet(g: &Graph, run: &Run, src: Option<&Space>, target: Option<&Space>) -> Option<String> {
    if untouched_since(g, run.end) {
        return None;
    }
    let since = run.end;
    if !changes::answers_open(g, since) {
        return Some(
            "the database was written to since this run's last call and the change journal cannot say what changed".to_string(),
        );
    }
    for kind in [Kind::Node, Kind::Edge, Kind::Adjacency] {
        match changes::changed_any(g, since, kind) {
            Some(false) => {}
            Some(true) => {
                return Some(format!(
                    "a {} changed since this run's last call",
                    kind.name()
                ))
            }
            None => {
                return Some(format!(
                    "the change journal cannot say whether a {} changed since this run's last call",
                    kind.name()
                ))
            }
        }
    }
    for (what, s) in [("source", src), ("target", target)] {
        let Some(s) = s else { continue };
        let now = vector::space(g, &s.name);
        if now.as_ref().map(|n| (n.sid, n.created)) != Some((s.sid, s.created)) {
            return Some(format!(
                "the {what} space '{}' was dropped or made again since this run's last call",
                s.name
            ));
        }
        let t = vector::touched(g, s);
        if t.put > since || t.removed > since {
            return Some(format!(
                "the {what} space '{}' was written since this run's last call",
                s.name
            ));
        }
    }
    None
}

/// Whether an update can be answered from the change journal, and from
/// which position: the last finished run's, when its space is the one
/// there now and nothing but this extension and the vector hooks wrote it
/// since, the journal answers for it, and the source lost no vector the
/// journal cannot explain.
fn update_base(
    g: &Graph,
    name: &str,
    config: &str,
    target: Option<&Space>,
    src: Option<&Space>,
) -> std::result::Result<u64, String> {
    let Some(t) = target else {
        return Err(format!("space '{name}' does not exist yet"));
    };
    let Some(d) = load_done(g, name) else {
        return Err(match load_unfinished(g, name) {
            Some(u) if !u.update => format!(
                "the last run of space '{name}' was a full run that did not finish, and what it changed cannot be told apart"
            ),
            _ => format!("no finished run of this extension wrote space '{name}'"),
        });
    };
    if (d.sid, d.created) != (t.sid, t.created) {
        return Err(format!(
            "space '{name}' was made again since the last finished run"
        ));
    }
    if d.pos > g.log_end() {
        return Err(format!(
            "the last finished run is at a position past this database's ({}): positions here went back",
            g.log_end()
        ));
    }
    let tt = vector::touched(g, t);
    if tt.put > d.pos || tt.removed > d.pos {
        // Written since: by this extension's own unfinished update from
        // the same base (which a new update redoes), or by something else.
        let ours = load_unfinished(g, name).is_some_and(|u| {
            (u.sid, u.created) == (t.sid, t.created)
                && u.update
                && u.config == digest_of(config)
                && u.base == d.pos
                && (u.put, u.removed) == (tt.put, tt.removed)
        });
        if !ours {
            return Err(format!(
                "space '{name}' was written by something else since the last finished run"
            ));
        }
    }
    if !changes::answers_open(g, d.pos) {
        return Err(
            "the change journal cannot answer for the position the last finished run left (CREATE EXTENSION changes before the run keeps one)".to_string(),
        );
    }
    let _ = src;
    Ok(d.pos)
}

// ------------------------------------------------------------- writing

/// Everything a call has buffered: records of this keyspace, and vectors
/// to put into or remove from the target space.
struct Out {
    puts: Vec<(Vec<u8>, Vec<u8>)>,
    /// The keys in `puts`, to ask whether one is pending.
    pend: std::collections::HashSet<Vec<u8>>,
    dels: Vec<Vec<u8>>,
    items: Vec<vector::Item>,
    gone: Vec<Target>,
    /// Vectors put or removed so far in this call (each a statement step
    /// in `vector`), to tell a record's own work from writing them.
    flushed: u64,
}

impl Out {
    fn new() -> Out {
        Out {
            flushed: 0,
            puts: Vec::new(),
            pend: std::collections::HashSet::new(),
            dels: Vec::new(),
            items: Vec::new(),
            gone: Vec::new(),
        }
    }
    fn put(&mut self, g: &mut Graph, k: Vec<u8>, v: Vec<u8>) -> Result<()> {
        self.pend.insert(k.clone());
        self.puts.push((k, v));
        self.maybe(g)
    }
    fn del(&mut self, g: &mut Graph, k: Vec<u8>) -> Result<()> {
        self.dels.push(k);
        self.maybe(g)
    }
    fn maybe(&mut self, g: &mut Graph) -> Result<()> {
        if self.puts.len() + self.dels.len() >= FLUSH {
            self.flush_ext(g)?;
        }
        Ok(())
    }
    fn flush_ext(&mut self, g: &mut Graph) -> Result<()> {
        let puts = std::mem::take(&mut self.puts);
        let dels = std::mem::take(&mut self.dels);
        self.pend.clear();
        if puts.is_empty() && dels.is_empty() {
            return Ok(());
        }
        fail_point()?;
        g.ext_write(NS, puts, dels)
    }
    fn vector(&mut self, g: &mut Graph, s: &Space, t: Target, v: Vec<f64>) -> Result<()> {
        self.items.push(vector::Item {
            target: t,
            vector: v,
            hash: None,
        });
        if self.items.len() >= PUTS {
            self.flush_vectors(g, s)?;
        }
        Ok(())
    }
    fn remove(&mut self, g: &mut Graph, s: &Space, t: Target) -> Result<()> {
        self.gone.push(t);
        if self.gone.len() >= PUTS {
            self.flush_vectors(g, s)?;
        }
        Ok(())
    }
    fn flush_vectors(&mut self, g: &mut Graph, s: &Space) -> Result<()> {
        let items = std::mem::take(&mut self.items);
        self.flushed += (items.len() + self.gone.len()) as u64;
        if !items.is_empty() {
            fail_point()?;
            vector::put(g, s, &items)?;
        }
        let gone = std::mem::take(&mut self.gone);
        if !gone.is_empty() {
            fail_point()?;
            vector::delete(g, s, &gone)?;
        }
        Ok(())
    }
    fn flush(&mut self, g: &mut Graph, s: &Space) -> Result<()> {
        self.flush_ext(g)?;
        self.flush_vectors(g, s)
    }
}

/// A key of this keyspace: a tag, a 4-byte number (a run or a space), then
/// the rest.
fn key(tag: u8, num: u32, rest: &[u8]) -> Vec<u8> {
    let mut k = Vec::with_capacity(5 + rest.len());
    k.push(tag);
    k.extend_from_slice(&num.to_be_bytes());
    k.extend_from_slice(rest);
    k
}

/// Up to `n` records under `prefix` after `after` (a whole key).
/// Up to `n` records under `prefix` after `after` (a whole key). A long
/// scan looks at the statement's budget every `meter::SCAN` records and
/// ends early once it is stopped (the next step then returns the error).
fn scan(g: &Graph, prefix: &[u8], after: Option<&[u8]>, n: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut out = Vec::new();
    g.ext_scan_after(NS, prefix, after, &mut |k, v| {
        out.push((k.to_vec(), v.to_vec()));
        if out.len() % crate::meter::SCAN == 0 && crate::meter::poll() {
            return false;
        }
        out.len() < n
    });
    out
}

/// Up to `n` node ids from `from` up.
fn node_batch(g: &Graph, from: u64, n: usize) -> Vec<u64> {
    let mut ids = Vec::with_capacity(n);
    g.scan_nodes(None, from, n, &mut |id| {
        ids.push(id);
        true
    });
    ids
}

/// What one call works with.
struct Cx {
    target: Space,
    /// The run's working state, beside the database.
    scr: Scratch,
    src: Option<Space>,
    out: Out,
    /// Records this call may still handle.
    left: u64,
    /// Records handled in this call.
    handled: u64,
    /// The statement's budget, when it has one.
    budget: Option<Budget>,
}

/// What a call watches to end its piece before the statement's budget runs
/// out: the most steps and time one record has taken (this run's, and
/// what the process has seen of runs of the same space and arguments), and
/// where the record under way started.
#[derive(Clone, Debug, Default)]
struct Budget {
    max_steps: u64,
    max_ms: u64,
    /// Steps left, and vectors written so far, when the record under way
    /// started.
    at_steps: Option<u64>,
    at_flushed: u64,
    #[cfg(not(target_arch = "wasm32"))]
    at_time: Option<std::time::Instant>,
    /// Milliseconds and steps left when the call started.
    ms_at_start: Option<u64>,
    steps_at_start: Option<u64>,
}

impl Budget {
    /// Fold the record that just ended into the most a record takes.
    fn close(&mut self, steps: Option<u64>, flushed: u64) {
        if let (Some(a), Some(now)) = (self.at_steps, steps) {
            let own = a
                .saturating_sub(now)
                .saturating_sub(flushed - self.at_flushed);
            self.max_steps = self.max_steps.max(own);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(t) = self.at_time {
            self.max_ms = self.max_ms.max(t.elapsed().as_millis() as u64 + 1);
        }
    }
}

/// A call stopped by the budget, in the middle of a record or after its
/// last: remember that a record may take all that was left when it
/// started, so that the next call refuses a budget that cannot hold it
/// rather than starting it again. Nothing beside the database has changed
/// (scratch pages are written back only at the end of a call), and the
/// statement rolls back what it wrote.
fn note_stop(cx: &Cx, cost_key: &(u64, String, u64)) {
    if !crate::meter::stopped() {
        return;
    }
    let Some(b) = &cx.budget else { return };
    // Stopped before its first record: no budget of this size holds the
    // call, so the next one is refused.
    let steps = match (cx.handled, b.at_steps) {
        (0, _) | (_, None) => b
            .steps_at_start
            .map_or(b.max_steps, |a| a.saturating_add(1)),
        (_, Some(a)) => a.saturating_add(1),
    };
    #[cfg(not(target_arch = "wasm32"))]
    let ms = b
        .at_time
        .map_or(b.max_ms, |t| t.elapsed().as_millis() as u64 + 1);
    #[cfg(target_arch = "wasm32")]
    let ms = b.max_ms;
    let mut c = costs().lock().unwrap_or_else(|e| e.into_inner());
    let entry = c.entry(cost_key.clone()).or_insert((0, 0, 0));
    entry.0 = entry.0.max(steps).max(b.max_steps);
    entry.1 = entry.1.max(ms).max(b.max_ms);
}

/// The most a record has taken, by graph object, space and arguments: kept
/// in the process, so that a run started again after a budget stopped its
/// first record knows to refuse a budget that cannot hold it.
fn costs() -> &'static std::sync::Mutex<BTreeMap<(u64, String, u64), (u64, u64, u64)>> {
    static COSTS: std::sync::OnceLock<
        std::sync::Mutex<BTreeMap<(u64, String, u64), (u64, u64, u64)>>,
    > = std::sync::OnceLock::new();
    COSTS.get_or_init(|| std::sync::Mutex::new(BTreeMap::new()))
}

impl Cx {
    /// Take one unit of work: false when the call's piece ends here, at
    /// its limit, or (under a budget) when its changes fill the scratch
    /// cache or when what is left could not hold another record of the
    /// largest size seen and the writes still to make. The first record of
    /// a call that a budget cannot hold is refused, with a message saying
    /// so, rather than started.
    fn take(&mut self) -> Result<bool> {
        if self.left == 0 {
            return Ok(false);
        }
        // Under a budget, end before a changed page must be written back
        // in the middle (which marks the run busy, so that a stop after it
        // would cost the run). With none there is no stop to guard
        // against, and the call goes on as before.
        if self.handled > 0 && self.budget.is_some() && self.scr.nearly_full() {
            return Ok(false);
        }
        if let Some(b) = self.budget.as_mut() {
            let (steps, ms) = crate::meter::remaining().unwrap_or((None, None));
            b.close(steps, self.out.flushed);
            let pending = (self.out.items.len() + self.out.gone.len()) as u64 + 1;
            if let Some(left) = steps {
                let need = b.max_steps + pending;
                if left <= need {
                    if self.handled > 0 {
                        return Ok(false);
                    }
                    if b.max_steps > 0 {
                        return Err(Error::Msg(format!(
                            "the statement's step budget leaves {left} steps, and a record of this run takes up to {} with {pending} more to write: too little for one record; give max_steps of more than {need} plus what the statement takes before the call",
                            b.max_steps
                        )));
                    }
                }
            }
            if let (Some(left), Some(start)) = (ms, b.ms_at_start) {
                if self.handled > 0 && (left * 2 < start || left < b.max_ms * 2) {
                    return Ok(false);
                }
                if self.handled == 0 && b.max_ms > 0 && left < b.max_ms {
                    return Err(Error::Msg(format!(
                        "the statement's time budget leaves {left} ms, and a record of this run takes up to {} ms: too little for one record; give max_millis of more than {}",
                        b.max_ms,
                        b.max_ms * 2
                    )));
                }
            }
            b.at_steps = steps;
            b.at_flushed = self.out.flushed;
            #[cfg(not(target_arch = "wasm32"))]
            {
                b.at_time = Some(std::time::Instant::now());
            }
        }
        step(1)?;
        self.left -= 1;
        self.handled += 1;
        Ok(true)
    }
}

/// A finished run's phase.
const CLEANUP: u8 = 250;

// Phases (a run's `phase`); each is a walk in ascending order.
/// Nodes the journal names since the base, into the reach set.
const P_COLLECT: u8 = 1;
/// Nodes whose source vector was put since the base, into the reach set.
const P_SOURCE: u8 = 2;
/// The reach set widened against the followed direction, a level a hop.
const P_REACH: u8 = 3;
/// The reach set copied into the set of nodes the layers need.
const P_SEED: u8 = 4;
/// That set widened along the followed direction.
const P_SPREAD: u8 = 5;
/// One layer of iterates (the last writes the vectors).
const P_LAYER: u8 = 6;
/// Pool: the groups kept for the space removed.
const P_WIPE: u8 = 10;
/// Pool: each node's group recorded.
const P_MEMBERS: u8 = 11;
/// Pool: each group's vector from its members.
const P_GROUPS: u8 = 12;
/// Pool: each centre's surroundings and their vector.
const P_CENTRES: u8 = 13;
/// Pool: changed nodes moved between groups.
const P_REGROUP: u8 = 14;
/// Pool: keys no longer made removed.
const P_PRUNE: u8 = 15;
/// Pool: the whole graph's vector.
const P_GRAPH: u8 = 16;
/// Edges: each edge's vector.
const P_EDGES: u8 = 20;
/// Edges: the edges at nodes whose source vector changed.
const P_AT: u8 = 21;

/// The procedures' common shape: what a job says about itself, and how it
/// moves its run along.
trait Job {
    fn procedure(&self) -> u8;
    fn name(&self) -> &'static str;
    /// The target space's definition.
    fn definition(&self) -> &Space;
    fn source(&self) -> Option<&Space>;
    /// The first phase of a full run and of an update.
    fn first(&self, update: bool) -> u8;
    /// Move the run along until its limit or its last phase; true when it
    /// has reached `CLEANUP`.
    fn advance(&self, g: &mut Graph, run: &mut Run, cx: &mut Cx) -> Result<bool>;
}

fn require_vector(g: &Graph) -> Result<()> {
    if g.extension_version(vector::NS).is_none() {
        return Err(Error::Msg(
            "embed writes vector spaces, and extension 'vector' is not installed in this database; run CREATE EXTENSION vector".into(),
        ));
    }
    Ok(())
}

const COLUMNS: &[&str] = &[
    "space",
    "procedure",
    "mode",
    "affected",
    "recomputed",
    "written",
    "removed",
    "calls",
    "why",
];

fn phase_name(phase: u8) -> &'static str {
    match phase {
        CLEANUP => "cleanup",
        P_COLLECT => "collect",
        P_SOURCE => "source",
        P_REACH => "reach",
        P_SEED => "seed",
        P_SPREAD => "spread",
        P_LAYER => "layer",
        P_WIPE => "wipe",
        P_MEMBERS => "members",
        P_GROUPS => "groups",
        P_CENTRES => "centres",
        P_REGROUP => "regroup",
        P_PRUNE => "prune",
        P_GRAPH => "graph",
        P_EDGES => "edges",
        P_AT => "at",
        _ => "?",
    }
}

/// Run a job's call: carry on its run, or start one (full, or an update
/// when asked and the journal can answer), within `limit:` records.
/// Run one call of a procedure. Under a budget, a call the budget stopped
/// before it started a record is remembered, so that the next call under
/// no more is refused at once rather than stopped there again.
fn drive(g: &mut Graph, a: &Args, job: &dyn Job) -> Result<QueryResult> {
    let Some((steps, _)) = crate::meter::remaining() else {
        return drive_run(g, a, job, &mut false);
    };
    let def = job.definition();
    let key = (
        g.telemetry_id(),
        def.name.clone(),
        digest_of(def.config.as_deref().unwrap_or_default()),
    );
    let before = costs()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .map_or(0, |c| c.2);
    if let Some(left) = steps {
        if before > 0 && left < before {
            return Err(Error::Msg(format!(
                "the statement's step budget leaves {left} steps, and this call takes {before} before its first record: too little for one record; give max_steps of more than {before} plus what the statement takes before the call"
            )));
        }
    }
    let mut reached = false;
    let r = drive_run(g, a, job, &mut reached);
    if r.is_err() && !reached && crate::meter::stopped() {
        if let Some(left) = steps {
            let mut c = costs().lock().unwrap_or_else(|e| e.into_inner());
            let e = c.entry(key).or_insert((0, 0, 0));
            e.2 = e.2.max(left.saturating_add(1));
        }
    }
    r
}

/// `reached`: set when a call that fails had started a record.
fn drive_run(g: &mut Graph, a: &Args, job: &dyn Job, reached: &mut bool) -> Result<QueryResult> {
    require_vector(g)?;
    sweep_orphans(g)?;
    let def = job.definition().clone();
    let name = def.name.clone();
    let config = def.config.clone().unwrap_or_default();
    let limit = match a.get("limit") {
        None | Some(Value::Null) => u64::MAX,
        Some(v) => match v.as_i64() {
            Some(n) if n >= 1 => n as u64,
            _ => {
                return Err(Error::Msg(format!(
                    "limit: expected a whole number of records a call handles, at least 1, got {v}"
                )))
            }
        },
    };
    if a.get("restart").is_some() {
        return Err(Error::Msg(
            "restart: is not taken; a call without after: starts a run again, and one with the next its last call gave carries it on".into(),
        ));
    }
    let update = a.bool("update", false);
    let otherwise = match a
        .str("otherwise")
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        None | Some("refuse") => false,
        Some("full") => true,
        Some(o) => {
            return Err(Error::Msg(format!(
                "otherwise: '{o}' is not one of full, refuse"
            )))
        }
    };

    let existing = vector::space(g, &name);
    let procedure = format!("embed.{}", job.name());
    // A run is carried on only through the cursor its last call gave,
    // sealed to the question it continues: other arguments are misuse.
    let given = slices::unseal(&procedure, a)?;
    let cursor = match given.get("after") {
        None | Some(Value::Null) => None,
        Some(Value::Text(t)) if t.starts_with("run:") => Some(t["run:".len()..].to_string()),
        Some(v) => {
            return Err(Error::Msg(format!(
                "after: '{v}' is not a cursor an embed call gave; pass back the end row's next as it was given, or call without after: to start the run"
            )))
        }
    };
    // The database holds only which run is in progress (its token); the
    // run itself, its cursor and its working state are beside it.
    let marker = g.ext_get(NS, &run_key(&name)).map(|b| marker_token(&b));
    // Why the run a cursor names cannot carry on: an answer, not misuse.
    let start_again = |why: String| {
        Ok(slices::cannot(
            &End::cannot(Reason::Replaced, None),
            Some(format!(
                "{why}, so the run on space '{name}' must start again: repeat the call without after:"
            )),
        ))
    };
    let mut carried: Option<(Run, Scratch)> = None;
    match (cursor, marker) {
        (None, Some(old)) => Scratch::remove(g, &old),
        (None, None) => {}
        (Some(_), None) => {
            return start_again(format!(
                "no run is in progress on space '{name}' (it finished, was replaced, or the call that started it was rolled back)"
            ))
        }
        (Some(token), Some(m)) if token != m => {
            return start_again(format!(
                "the run this cursor continues is no longer the one in progress on space '{name}'"
            ))
        }
        (Some(token), Some(_)) => {
            let mut scr = match Scratch::open(g, &token) {
                Ok(s) => s,
                Err(why) => {
                    return start_again(format!("a run was in progress on space '{name}' and {why}"))
                }
            };
            let run = match scr.run_get()?.and_then(|b| Run::decode(&b)) {
                Some(r) => r,
                None => {
                    Scratch::remove(g, &token);
                    return start_again(format!("the run on space '{name}' has no readable record"));
                }
            };
            if run.procedure != job.procedure() || run.config != config {
                return Err(Error::Msg(format!(
                    "after: continues a run of embed.{} with other arguments; pass it back with the arguments of the call that gave it",
                    procedure_name(run.procedure)
                )));
            }
            if run.busy {
                Scratch::remove(g, &token);
                return start_again(format!(
                    "the last call of the run on space '{name}' failed or was stopped before it ended"
                ));
            }
            if let Some(why) = quiet(g, &run, job.source(), existing.as_ref()) {
                Scratch::remove(g, &token);
                return start_again(why);
            }
            carried = Some((run, scr));
        }
    }
    let (mut run, scr, target) = match carried {
        Some((run, scr)) => {
            let target = existing.clone().ok_or_else(|| {
                Error::Msg(format!(
                    "space '{name}' is gone; call again without after: to start the run again"
                ))
            })?;
            (run, scr, target)
        }
        None => {
            // A new run: an update when asked for and answerable.
            let mut fresh = Run {
                procedure: job.procedure(),
                config: config.clone(),
                ..Run::default()
            };
            if update {
                match existing
                    .as_ref()
                    .filter(|e| e.config == def.config && e.algorithm == def.algorithm)
                    .ok_or_else(|| format!("space '{name}' does not exist with these arguments"))
                    .and_then(|e| update_base(g, &name, &config, Some(e), job.source()))
                {
                    Ok(base) => {
                        fresh.update = true;
                        fresh.base = base;
                    }
                    Err(why) if otherwise => fresh.why = format!("{why}; a full run was made"),
                    Err(why) => {
                        return Err(Error::Msg(format!(
                            "cannot bring space '{name}' up to date from what changed: {why}. Pass otherwise: 'full' to make a full run instead, or run it without update: true"
                        )))
                    }
                }
            }
            let (made, _) = vector::create(g, def.clone())?;
            let referenced: BTreeSet<String> = markers(g).into_iter().map(|(_, t)| t).collect();
            let scr = Scratch::create(g, &referenced)?;
            // A full run changes what an update relies on (a pool's
            // groups, every vector) from its first call: until it finishes
            // there is no base to update from.
            let t = vector::touched(g, &made);
            let u = Unfinished {
                sid: made.sid,
                created: made.created,
                update: fresh.update,
                config: digest_of(&config),
                base: fresh.base,
                put: t.put,
                removed: t.removed,
            };
            fail_point()?;
            g.ext_write(
                NS,
                vec![
                    (
                        run_key(&name),
                        format!("{}@{}:{}", scr.token, made.sid, made.created).into_bytes(),
                    ),
                    (unfinished_key(&name), unfinished_value(&u)),
                ],
                if fresh.update {
                    Vec::new()
                } else {
                    vec![done_key(&name)]
                },
            )?;
            fresh.phase = job.first(fresh.update);
            (fresh, scr, made)
        }
    };
    // Until it is done the space is not known to be current.
    vector::unmark(g, &target)?;
    let target = vector::space(g, &name).unwrap_or(target);
    run.calls += 1;
    let mut scr = scr;
    run.busy = true;
    scr.arm(run.encode());
    let before = g.log_end();
    let cost_key = (g.telemetry_id(), name.clone(), digest_of(&config));
    let budget = crate::meter::remaining().map(|(steps, ms)| {
        let seen = costs()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&cost_key)
            .map_or((0, 0), |c| (c.0, c.1));
        Budget {
            max_steps: run.max_steps.max(seen.0),
            max_ms: run.max_ms.max(seen.1),
            ms_at_start: ms,
            steps_at_start: steps,
            ..Budget::default()
        }
    });
    let mut cx = Cx {
        target,
        scr,
        src: job.source().cloned(),
        out: Out::new(),
        left: limit,
        handled: 0,
        budget,
    };
    let mut done = false;
    match job.advance(g, &mut run, &mut cx) {
        Ok(true) => {
            run.next(CLEANUP);
            done = true;
        }
        Ok(false) => {}
        Err(e) => {
            *reached = cx.handled > 0;
            note_stop(&cx, &cost_key);
            return Err(e);
        }
    }
    if let Some(b) = cx.budget.as_mut() {
        let steps = crate::meter::remaining().and_then(|r| r.0);
        b.close(steps, cx.out.flushed);
        run.max_steps = b.max_steps;
        run.max_ms = b.max_ms;
        let mut c = costs().lock().unwrap_or_else(|e| e.into_inner());
        let entry = c.entry(cost_key.clone()).or_insert((0, 0, 0));
        entry.0 = entry.0.max(b.max_steps);
        entry.1 = entry.1.max(b.max_ms);
    }
    let target = cx.target.clone();
    // The last writes, and a last look at the budget: nothing below may
    // be stopped, for the scratch files are written back below and a
    // statement stopped after that would roll back what they record.
    if let Err(e) = cx.out.flush(g, &target).and_then(|_| crate::meter::check()) {
        *reached = cx.handled > 0;
        note_stop(&cx, &cost_key);
        return Err(e);
    }
    run.steps += cx.handled;
    let stopped = (!done).then(|| {
        let at = if run.cursor.len() == 8 {
            format!(" after {}", run.cursor_u64())
        } else if run.cursor.is_empty() {
            String::new()
        } else {
            format!(" after record {}", hex(&run.cursor))
        };
        format!("{} {}{at}", phase_name(run.phase), run.level)
    });
    let token = cx.scr.token.clone();
    if done {
        // What a pool's unfinished updates said they touched is now
        // reflected.
        let mut dels = vec![run_key(&name), unfinished_key(&name)];
        dels.extend(
            scan(g, &key(b'T', target.sid, &[]), None, usize::MAX)
                .into_iter()
                .map(|(k, _)| k),
        );
        let pos = g.log_end();
        fail_point()?;
        g.ext_write(
            NS,
            vec![(
                done_key(&name),
                done_value(&Done {
                    sid: target.sid,
                    created: target.created,
                    pos,
                }),
            )],
            dels,
        )?;
        Scratch::remove(g, &token);
    } else {
        if g.log_end() != before {
            // This call wrote: say so, with where the space now stands.
            let t = vector::touched(g, &target);
            let u = Unfinished {
                sid: target.sid,
                created: target.created,
                update: run.update,
                config: digest_of(&config),
                base: run.base,
                put: t.put,
                removed: t.removed,
            };
            fail_point()?;
            g.ext_write(
                NS,
                vec![(unfinished_key(&name), unfinished_value(&u))],
                Vec::new(),
            )?;
        }
        // The run record goes last, so a call that fails leaves it busy
        // and the next call says the run must start again.
        run.busy = false;
        run.end = g.log_end();
        cx.scr.flush(&run.encode())?;
    }
    let mode = if run.update { "update" } else { "full" };
    let row = vec![
        Value::Text(name.clone()),
        Value::Text(job.name().into()),
        Value::Text(mode.into()),
        Value::Int(run.affected as i64),
        Value::Int(run.recomputed as i64),
        Value::Int(run.written as i64),
        Value::Int(run.removed as i64),
        Value::Int(run.calls as i64),
        if run.why.is_empty() {
            Value::Null
        } else {
            Value::Text(run.why.clone())
        },
    ];
    let mut r = QueryResult::table(COLUMNS.iter().map(|c| c.to_string()).collect(), vec![row]);
    r.touched = cx.handled as usize;
    let end = if done {
        End::complete()
    } else {
        End::more(Some(slices::seal(
            &procedure,
            a,
            &Value::Text(format!("run:{token}")),
        )))
    };
    r.message = Some(if done {
        format!(
            "{procedure} {mode} of space '{name}' is done after {} records in this call: {} vectors written, {} removed{}; it is not recorded complete: CALL vector.complete(space: '{name}') records it",
            cx.handled,
            run.written,
            run.removed,
            if run.update {
                format!(", {} recomputed of {} within reach of what changed", run.recomputed, run.affected)
            } else {
                String::new()
            }
        )
    } else {
        format!(
            "{procedure} {mode} of space '{name}' stopped at {} after {} records; to carry it on, repeat the call with after: set to the end row's next",
            stopped.unwrap_or_default(),
            cx.handled
        )
    });
    slices::finish(&mut r, &end);
    Ok(r)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn procedure_name(p: u8) -> &'static str {
    match p {
        1 => "fastrp",
        2 => "propagate",
        3 => "pool",
        4 => "edges",
        _ => "?",
    }
}

/// Remove a run's records and its run record, in this call.
/// The tokens of the runs this database says are in progress.
fn markers(g: &Graph) -> Vec<(String, String)> {
    scan(g, b"r", None, usize::MAX)
        .into_iter()
        .map(|(k, v)| {
            (
                String::from_utf8_lossy(&k[1..]).into_owned(),
                marker_token(&v),
            )
        })
        .collect()
}

/// The token of a run marker (`<token>@<space number>:<creation>`).
fn marker_token(v: &[u8]) -> String {
    let t = String::from_utf8_lossy(v);
    t.split('@').next().unwrap_or("").to_string()
}

/// The space a run marker belongs to: its number and creation.
fn marker_space(v: &[u8]) -> Option<(u32, u64)> {
    let t = String::from_utf8_lossy(v);
    let (sid, created) = t.split('@').nth(1)?.split_once(':')?;
    Some((sid.parse().ok()?, created.parse().ok()?))
}

/// What this extension keeps for spaces that are gone (dropped, or made
/// again under the same name with another number): by name (`d`, `p`,
/// `r`), the space's number and creation do not match; by number (`m`,
/// `M`, `T`), no space has it. Each with its key and why.
fn orphans(g: &Graph) -> Vec<(Vec<u8>, String)> {
    let live: BTreeMap<String, (u32, u64)> = vector::spaces(g)
        .into_iter()
        .map(|s| (s.name.clone(), (s.sid, s.created)))
        .collect();
    let sids: BTreeSet<u32> = live.values().map(|v| v.0).collect();
    let mut out = Vec::new();
    for tag in *b"dpr" {
        for (k, v) in scan(g, &[tag], None, usize::MAX) {
            let name = String::from_utf8_lossy(&k[1..]).into_owned();
            let owner = match tag {
                b'd' => load_done(g, &name).map(|d| (d.sid, d.created)),
                b'p' => load_unfinished(g, &name).map(|u| (u.sid, u.created)),
                _ => marker_space(&v),
            };
            if owner.is_none() || owner != live.get(&name).copied() {
                out.push((k, format!("a record of space '{name}', which is gone")));
            }
        }
    }
    // By number: skip from one space number to the next.
    for tag in *b"mMT" {
        let mut from: Option<Vec<u8>> = None;
        loop {
            let first = scan(g, &[tag], from.as_deref(), 1);
            let Some((k, _)) = first.into_iter().next() else {
                break;
            };
            let sid = u32::from_be_bytes(k[1..5].try_into().unwrap());
            let prefix = key(tag, sid, &[]);
            if !sids.contains(&sid) {
                for (k, _) in scan(g, &prefix, None, usize::MAX) {
                    out.push((k, format!("a record of space number {sid}, which is gone")));
                }
            }
            let mut last = prefix;
            last.extend_from_slice(&[0xff; 16]);
            from = Some(last);
        }
    }
    out
}

/// Remove what this extension keeps for spaces that are gone, and the
/// scratch of their runs.
fn sweep_orphans(g: &mut Graph) -> Result<()> {
    let gone = orphans(g);
    if gone.is_empty() {
        return Ok(());
    }
    for (k, _) in &gone {
        if k[0] == b'r' {
            if let Some(v) = g.ext_get(NS, k) {
                Scratch::remove(g, &marker_token(&v));
            }
        }
    }
    for chunk in gone.chunks(FLUSH) {
        step(chunk.len() as u64)?;
        g.ext_write(
            NS,
            Vec::new(),
            chunk.iter().map(|(k, _)| k.clone()).collect(),
        )?;
    }
    Ok(())
}

fn runs_proc(g: &Graph) -> Result<QueryResult> {
    let mut rows = Vec::new();
    for (name, token) in markers(g) {
        let run = Scratch::open(g, &token)
            .ok()
            .and_then(|mut s| s.run_get().ok().flatten())
            .and_then(|b| Run::decode(&b));
        rows.push(match run {
            Some(r) => vec![
                Value::Text(name),
                Value::Text(procedure_name(r.procedure).into()),
                Value::Text(if r.update { "update" } else { "full" }.into()),
                Value::Text(phase_name(r.phase).into()),
                Value::Int(r.level as i64),
                Value::Int(r.steps as i64),
                Value::Int(r.calls as i64),
                Value::Bool(true),
            ],
            None => vec![
                Value::Text(name),
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Bool(false),
            ],
        });
    }
    Ok(QueryResult::table(
        [
            "space",
            "procedure",
            "mode",
            "phase",
            "level",
            "handled",
            "calls",
            "can_carry_on",
        ]
        .iter()
        .map(|c| c.to_string())
        .collect(),
        rows,
    ))
}

fn cancel_proc(g: &mut Graph, a: &Args) -> Result<QueryResult> {
    let name = target_name(a)?;
    let Some(t) = g.ext_get(NS, &run_key(&name)) else {
        return Ok(QueryResult::message(format!(
            "no run in progress on space '{name}'"
        )));
    };
    Scratch::remove(g, &marker_token(&t));
    g.ext_write(NS, Vec::new(), vec![run_key(&name)])?;
    let mut q = QueryResult::message(format!(
        "the run on space '{name}' is forgotten; what it had written to the space stays, and the space is not recorded complete"
    ));
    q.touched = 1;
    Ok(q)
}

impl Extension for Embed {
    fn name(&self) -> &str {
        NS
    }
    fn version(&self) -> &str {
        "1.0"
    }
    fn summary(&self) -> &str {
        "vectors from the graph's structure (FastRP, propagation, pooling, edges) into vector spaces, kept up to date from what changed"
    }
    fn procedures(&self) -> &[Spec] {
        PROCEDURES
    }
    /// `check.run`'s `derived` check: records kept for spaces that are gone
    /// (`orphan`), which the next embed call removes.
    fn check(&self, g: &Graph, probe: &mut super::check::Probe) -> Result<bool> {
        if probe.after().is_some() {
            return Ok(true);
        }
        for (k, why) in orphans(g) {
            if !probe.look()? {
                return Ok(true);
            }
            probe.found(
                "orphan",
                hex(&k),
                format!("{why}; the next embed call removes it"),
            );
        }
        Ok(true)
    }
    fn call(&self, g: &mut Graph, procedure: &str, a: &Args) -> Result<QueryResult> {
        match procedure {
            "fastrp" => drive(g, a, &layered::fastrp(g, a)?),
            "propagate" => drive(g, a, &layered::propagate(g, a)?),
            "pool" => drive(g, a, &pool::pool(g, a)?),
            "edges" => drive(g, a, &edges::edges(g, a)?),
            "runs" => runs_proc(g),
            "cancel" => cancel_proc(g, a),
            _ => unreachable!("dispatch checks the procedure list"),
        }
    }
}

// ------------------------------------------------------- shared phases

/// Collect into the reach set (`a<run><id>`, distance 0) every node the
/// journal names since the base (`kinds`), then (phase `next_source`)
/// every node whose source vector was put since. Returns true when both
/// are done.
fn collect(g: &mut Graph, run: &mut Run, cx: &mut Cx, kinds: &[Kind], tag: u8) -> Result<bool> {
    loop {
        let after = (run.cursor.len() == 9).then(|| {
            let k = Kind::ALL[run.cursor[0] as usize % 3];
            (k, u64::from_be_bytes(run.cursor[1..].try_into().unwrap()))
        });
        let (list, more) = changes::since_open(g, run.base, kinds, after, SCAN).ok_or_else(|| {
            Error::Msg(
                "the change journal stopped answering for this update's base while it ran; repeat the call without after: to start again".into(),
            )
        })?;
        for e in &list {
            if !cx.take()? {
                return Ok(false);
            }
            if mark_new(cx, tag, e.id, 0)? {
                run.affected += 1;
            }
            let kb = Kind::ALL.iter().position(|k| *k == e.kind).unwrap() as u8;
            run.cursor = std::iter::once(kb).chain(e.id.to_be_bytes()).collect();
        }
        if !more {
            return Ok(true);
        }
    }
}

/// Every node whose vector in the source space was put after the base,
/// then (level 1) every node whose vector there was removed after it: the
/// source's metadata and tombstones are read only when the space was put
/// to (or had a vector removed) since.
fn collect_source(g: &mut Graph, run: &mut Run, cx: &mut Cx, tag: u8) -> Result<bool> {
    let Some(src) = cx.src.clone() else {
        return Ok(true);
    };
    let t = vector::touched(g, &src);
    while run.level < 2 {
        let gate = if run.level == 0 { t.put } else { t.removed };
        if gate > run.base {
            loop {
                let after = (!run.cursor.is_empty()).then(|| run.cursor.clone());
                let batch = if run.level == 0 {
                    vector::metas_after(g, &src, after.as_deref(), SCAN)
                } else {
                    vector::removed_after(g, &src, after.as_deref(), SCAN)
                };
                if batch.is_empty() {
                    break;
                }
                for (tb, rev) in batch {
                    if !cx.take()? {
                        return Ok(false);
                    }
                    if rev > run.base {
                        if let Ok(b) = <[u8; 8]>::try_from(tb.as_slice()) {
                            if mark_new(cx, tag, u64::from_be_bytes(b), 0)? {
                                run.affected += 1;
                            }
                        }
                    }
                    run.cursor = tb;
                }
            }
        }
        run.level += 1;
        run.cursor.clear();
    }
    Ok(true)
}

/// Mark `id` in a set with `dist` unless it is there already.
fn mark_new(cx: &mut Cx, tag: u8, id: u64, dist: u8) -> Result<bool> {
    if cx.scr.set_get(tag, id)?.is_some() {
        return Ok(false);
    }
    cx.scr.set_put(tag, id, dist)?;
    Ok(true)
}

/// The id a set walk stopped after.
fn set_cursor(run: &Run) -> Option<u64> {
    (run.cursor.len() == 8).then(|| run.cursor_u64())
}

/// One level of a breadth-first walk over a stored set: every member at
/// distance `level - 1` adds its neighbours (`back`: against the followed
/// direction) at distance `level`. Returns true when the level is done.
fn widen(
    g: &mut Graph,
    run: &mut Run,
    cx: &mut Cx,
    follow: &Follow,
    tag: u8,
    back: bool,
) -> Result<bool> {
    let want = run.level - 1;
    loop {
        let batch = cx.scr.set_scan(tag, set_cursor(run), SCAN)?;
        if batch.is_empty() {
            return Ok(true);
        }
        for (id, d) in batch {
            if !cx.take()? {
                return Ok(false);
            }
            if d == want {
                let mut nb = BTreeSet::new();
                follow.each(g, id, back, |a| {
                    nb.insert(a.other);
                })?;
                for o in nb {
                    if mark_new(cx, tag, o, run.level)? && tag == b'a' {
                        run.affected += 1;
                    }
                }
            }
            run.cursor = id.to_be_bytes().to_vec();
        }
    }
}
