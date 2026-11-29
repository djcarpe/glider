//! The graph engine: a labelled property graph stored in B+trees on pages.
//!
//! Everything lives in the page store — in RAM for `:memory:`, on disk
//! otherwise — so capacity is RAM (up to `max_memory`) or disk respectively,
//! and a file-backed graph's memory use is a bounded page cache however large
//! the graph grows.
//!
//! Trees:
//!
//! ```text
//! catalog  'S' id            -> interned string
//!          'I' label key     -> index id, distinct values, entries
//!          'L' label         -> nodes with the label
//!          'T' type          -> edges of the type
//!          'X' name          -> installed extension's version
//! nodes    id                -> labels, properties
//! edges    id                -> from, to, type, properties
//! adj      node dir type edge -> other end          (dir 0 out, 1 in)
//! labels   label node        -> ()
//! types    type edge         -> ()
//! props    index value node  -> truncated?          (order-preserving value)
//! ext      name 0 key        -> value               (each extension's own keyspace)
//! ```
//!
//! Every mutation is an [`Op`]: logged to the write-ahead log, then applied
//! to the trees by [`apply`] — the same function recovery replays through.
//! A failure part-way (the graph is full, the disk is full) rolls the whole
//! transaction back, so the graph is never left half-changed.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use crate::codec;
use crate::storage::btree::Tree;
use crate::storage::db::{Db, DbConfig};
use crate::storage::keys;
use crate::storage::log::{Committed, MemLog, Recovery, SyncMode};
use crate::storage::pager::{self, Pager, Snapshot};
use crate::storage::{SError, SResult};
use crate::store::{Op, Sync};
use crate::value::Value;

pub use crate::types::{
    get_prop, id_map, id_set, Adj, Csr, Dir, Error, IdBuild, IdHasher, IdMap, IdSet, Interner,
    KeySample, Result, VKey,
};

const CATALOG: Tree = Tree { slot: 0, id: 1 };
const NODES: Tree = Tree { slot: 1, id: 2 };
const EDGES: Tree = Tree { slot: 2, id: 3 };
const ADJ: Tree = Tree { slot: 3, id: 4 };
const LABELS: Tree = Tree { slot: 4, id: 5 };
const TYPES: Tree = Tree { slot: 5, id: 6 };
const PROPS: Tree = Tree { slot: 6, id: 7 };
/// Extensions' keyspace. Files from before it have an empty root here.
const EXT: Tree = Tree { slot: 7, id: 8 };

const M_NEXT_NODE: usize = 0;
const M_NEXT_EDGE: usize = 1;
const M_NODES: usize = 2;
const M_EDGES: usize = 3;
const M_NEXT_INDEX: usize = 4;
/// On-disk layout version. 0: adjacency keyed (node, dir, edge) with the
/// type in the value. 1: the type is part of the key, so a typed expansion
/// or degree is a range scan.
const M_FORMAT: usize = 5;
const FORMAT: u64 = 1;

const OUT: u8 = 0;
const IN: u8 = 1;

/// Scans that modify what they scan work in batches of this many ids.
const BATCH: usize = 4096;
/// `index_count` stops counting here; the planner only needs to know which
/// side is smaller.
const COUNT_CAP: usize = 100_000;

// ---------------------------------------------------------------- options

/// How to open a database. `Default` is what `Graph::open` uses.
#[derive(Clone, Debug)]
pub struct OpenOptions {
    pub sync: Sync,
    /// Break a lock left behind by a writer that is definitely gone.
    pub force: bool,
    /// File-backed: bytes of page cache. RAM use is bounded by this plus
    /// query working memory, however large the database.
    pub cache_size: u64,
    /// File-backed: bytes of that cache kept for pages used often, which
    /// scans and other databases' need for memory then leave alone
    /// (docs/HOT.md). At most half the cache; 0, the default, is no hot set.
    pub hot_size: u64,
    /// `:memory:`: the most memory the graph may occupy. Default: the
    /// machine's physical memory.
    pub max_memory: u64,
    /// Page size for a new database (a power of two, 512..=32768).
    pub page_size: usize,
    /// Size of each segment file of a new database.
    pub segment_size: u64,
    /// Checkpoint after this many bytes of write-ahead log.
    pub checkpoint_bytes: u64,
    /// File-backed: memory algorithms may use for their projection and
    /// per-node state before spilling to `<db>-tmp/`. (`:memory:` uses the
    /// headroom left under `max_memory`.)
    pub work_mem: u64,
    /// Size of each write-ahead log segment file; the log is deleted a
    /// whole segment at a time once checkpointed (and shipped, when
    /// replicating).
    pub wal_segment: u64,
}

impl Default for OpenOptions {
    fn default() -> Self {
        OpenOptions {
            sync: Sync::Normal,
            force: false,
            cache_size: pager::DEFAULT_CACHE_BYTES,
            hot_size: 0,
            max_memory: pager::physical_memory(),
            page_size: crate::storage::page::DEFAULT_PAGE,
            segment_size: pager::DEFAULT_SEGMENT_BYTES,
            checkpoint_bytes: 256 << 20,
            work_mem: DEFAULT_WORK_MEM,
            wal_segment: crate::storage::log::DEFAULT_SEGMENT,
        }
    }
}

/// Default working memory for algorithms on a file-backed graph.
pub const DEFAULT_WORK_MEM: u64 = 256 << 20;

/// The smallest query workspace ([`Graph::query_memory`]), whatever `work_mem` says.
pub const MIN_QUERY_MEM: u64 = 64 << 10;

fn sync_mode(s: Sync) -> SyncMode {
    match s {
        Sync::Always => SyncMode::Always,
        Sync::Normal => SyncMode::Normal,
        Sync::Off => SyncMode::Off,
    }
}

impl From<SError> for Error {
    fn from(e: SError) -> Self {
        match e {
            SError::Io(e) => Error::Io(e),
            SError::Full(m) => Error::Full(m),
            SError::Corrupt(m) => Error::Msg(format!("database is damaged: {m}")),
        }
    }
}

// ------------------------------------------------------------------ views

/// One node, read out of the store.
#[derive(Clone, Debug)]
pub struct NodeRef {
    pub id: u64,
    labels: Vec<u32>,
    props: Vec<u8>,
}

impl NodeRef {
    pub fn labels(&self) -> &[u32] {
        &self.labels
    }
    pub fn has_label(&self, l: u32) -> bool {
        self.labels.contains(&l)
    }
    pub fn props(&self) -> Cow<'_, [(u32, Value)]> {
        Cow::Owned(codec::read_prop_ids(&self.props).unwrap_or_default())
    }
    pub fn prop(&self, key: u32) -> Option<Value> {
        codec::find_prop(&self.props, key).ok().flatten()
    }
}

/// One edge, read out of the store.
#[derive(Clone, Debug)]
pub struct EdgeRef {
    pub id: u64,
    pub from: u64,
    pub to: u64,
    pub etype: u32,
    props: Vec<u8>,
}

impl EdgeRef {
    pub fn props(&self) -> Cow<'_, [(u32, Value)]> {
        Cow::Owned(codec::read_prop_ids(&self.props).unwrap_or_default())
    }
    pub fn prop(&self, key: u32) -> Option<Value> {
        codec::find_prop(&self.props, key).ok().flatten()
    }
}

// --------------------------------------------------------------- records

fn node_key(id: u64) -> [u8; 8] {
    id.to_be_bytes()
}

fn encode_node(labels: &[u32], props: &[(u32, Value)]) -> Vec<u8> {
    let mut b = Vec::new();
    codec::put_varint(&mut b, labels.len() as u64);
    for l in labels {
        codec::put_varint(&mut b, *l as u64);
    }
    codec::put_prop_ids(&mut b, props);
    b
}

fn decode_node(b: &[u8]) -> SResult<(Vec<u32>, Vec<u8>)> {
    let mut r = codec::Reader::new(b);
    let n = r.varint().map_err(SError::Corrupt)? as usize;
    let mut labels = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        labels.push(r.varint().map_err(SError::Corrupt)? as u32);
    }
    Ok((labels, b[r.pos..].to_vec()))
}

fn encode_edge(from: u64, to: u64, t: u32, props: &[(u32, Value)]) -> Vec<u8> {
    let mut b = Vec::new();
    codec::put_varint(&mut b, from);
    codec::put_varint(&mut b, to);
    codec::put_varint(&mut b, t as u64);
    codec::put_prop_ids(&mut b, props);
    b
}

fn decode_edge(b: &[u8]) -> SResult<(u64, u64, u32, Vec<u8>)> {
    let mut r = codec::Reader::new(b);
    let from = r.varint().map_err(SError::Corrupt)?;
    let to = r.varint().map_err(SError::Corrupt)?;
    let t = r.varint().map_err(SError::Corrupt)? as u32;
    Ok((from, to, t, b[r.pos..].to_vec()))
}

fn props_of(run: &[u8]) -> SResult<Vec<(u32, Value)>> {
    codec::read_prop_ids(run).map_err(SError::Corrupt)
}

fn adj_key(node: u64, dir: u8, t: u32, edge: u64) -> [u8; 21] {
    let mut k = [0u8; 21];
    k[..8].copy_from_slice(&node.to_be_bytes());
    k[8] = dir;
    k[9..13].copy_from_slice(&t.to_be_bytes());
    k[13..].copy_from_slice(&edge.to_be_bytes());
    k
}

/// The prefix of a node's adjacency in one direction, optionally of one type.
fn adj_prefix(node: u64, dir: u8, t: Option<u32>) -> ([u8; 13], usize) {
    let mut k = [0u8; 13];
    k[..8].copy_from_slice(&node.to_be_bytes());
    k[8] = dir;
    match t {
        Some(t) => {
            k[9..].copy_from_slice(&t.to_be_bytes());
            (k, 13)
        }
        None => (k, 9),
    }
}

/// The edge id of an adjacency key: its last eight bytes in every layout,
/// which is what lets log replay detach nodes before an old file's
/// adjacency is rebuilt.
fn adj_edge(k: &[u8]) -> u64 {
    keys::get_u64(k, k.len() - 8)
}

fn adj_type(k: &[u8]) -> u32 {
    u32::from_be_bytes(k[9..13].try_into().unwrap())
}

fn adj_val(other: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(10);
    codec::put_varint(&mut v, other);
    v
}

fn pair_key(a: u32, b: u64) -> [u8; 12] {
    let mut k = [0u8; 12];
    k[..4].copy_from_slice(&a.to_be_bytes());
    k[4..].copy_from_slice(&b.to_be_bytes());
    k
}

fn cat_key(tag: u8, a: u32) -> [u8; 5] {
    let mut k = [tag, 0, 0, 0, 0];
    k[1..].copy_from_slice(&a.to_be_bytes());
    k
}

fn ext_key(name: &str) -> Vec<u8> {
    let mut k = Vec::with_capacity(1 + name.len());
    k.push(b'X');
    k.extend_from_slice(name.as_bytes());
    k
}

fn cat_key2(tag: u8, a: u32, b: u32) -> [u8; 9] {
    let mut k = [tag, 0, 0, 0, 0, 0, 0, 0, 0];
    k[1..5].copy_from_slice(&a.to_be_bytes());
    k[5..].copy_from_slice(&b.to_be_bytes());
    k
}

fn get_count(p: &Pager, key: &[u8]) -> SResult<u64> {
    Ok(CATALOG
        .get(p, key)?
        .map(|v| u64::from_le_bytes(v[..8].try_into().unwrap()))
        .unwrap_or(0))
}

fn add_count(p: &Pager, key: &[u8], delta: i64) -> SResult<()> {
    let n = (get_count(p, key)? as i64 + delta).max(0) as u64;
    if n == 0 {
        CATALOG.delete(p, key)?;
    } else {
        CATALOG.put(p, key, &n.to_le_bytes())?;
    }
    Ok(())
}

// ----------------------------------------------------------- index keys

/// A property index definition: its id, and what it covers.
#[derive(Clone, Copy, Debug)]
struct IndexDef {
    id: u32,
}

fn index_limit(p: &Pager) -> usize {
    crate::storage::btree::max_key(p.page_size()) - 4 - 8 - 1
}

/// The key prefix for (index, value): index id, then the value's
/// order-preserving encoding, cut to fit. Returns (prefix, truncated).
fn idx_prefix(p: &Pager, index: u32, v: &Value) -> (Vec<u8>, bool) {
    let mut k = Vec::with_capacity(32);
    k.extend_from_slice(&index.to_be_bytes());
    keys::put_value(&mut k, v);
    let limit = 4 + index_limit(p);
    if k.len() > limit {
        k.truncate(limit);
        (k, true)
    } else {
        (k, false)
    }
}

/// Index stats in the catalog: id, distinct values, entries.
fn index_stats(p: &Pager, l: u32, k: u32) -> SResult<Option<(u32, u64, u64)>> {
    Ok(CATALOG.get(p, &cat_key2(b'I', l, k))?.map(|v| {
        (
            u32::from_le_bytes(v[0..4].try_into().unwrap()),
            u64::from_le_bytes(v[4..12].try_into().unwrap()),
            u64::from_le_bytes(v[12..20].try_into().unwrap()),
        )
    }))
}

fn put_index_stats(p: &Pager, l: u32, k: u32, id: u32, distinct: u64, entries: u64) -> SResult<()> {
    let mut v = Vec::with_capacity(20);
    v.extend_from_slice(&id.to_le_bytes());
    v.extend_from_slice(&distinct.to_le_bytes());
    v.extend_from_slice(&entries.to_le_bytes());
    CATALOG.put(p, &cat_key2(b'I', l, k), &v)
}

// ---------------------------------------------------------- engine state

/// Index definitions, by (label, key).
type Indexes = HashMap<(u32, u32), IndexDef>;

/// What the engine keeps in memory besides pages: the interned strings (a
/// schema-sized table) and the index definitions. Both are rebuilt from the
/// catalog on open and after a rollback.
struct Schema<'a> {
    strings: &'a mut Interner,
    indexes: &'a mut Indexes,
    /// A string was added to the catalog: a change, even when the op that
    /// named it changed nothing else.
    interned: bool,
}

fn load_schema(p: &Pager) -> SResult<(Interner, Indexes)> {
    {
        let mut list = Vec::new();
        let mut c = CATALOG.seek(p, b"S")?;
        while let Some((k, v)) = c.next()? {
            if k[0] != b'S' {
                break;
            }
            let id = keys::get_u32(k, 1) as usize;
            if id != list.len() {
                return Err(SError::Corrupt(format!("string table has a gap at {id}")));
            }
            let s = v.load(p)?;
            list.push(
                String::from_utf8(s.into_owned())
                    .map_err(|_| SError::Corrupt("string is not utf-8".into()))?,
            );
        }
        let mut indexes = HashMap::new();
        let mut c = CATALOG.seek(p, b"I")?;
        while let Some((k, v)) = c.next()? {
            if k[0] != b'I' {
                break;
            }
            let l = keys::get_u32(k, 1);
            let key = keys::get_u32(k, 5);
            let v = v.load(p)?;
            indexes.insert(
                (l, key),
                IndexDef {
                    id: u32::from_le_bytes(v[0..4].try_into().unwrap()),
                },
            );
        }
        Ok((Interner::from_list(list), indexes))
    }
}

impl Schema<'_> {
    fn intern(&mut self, p: &Pager, s: &str) -> SResult<u32> {
        if let Some(id) = self.strings.lookup(s) {
            return Ok(id);
        }
        let id = self.strings.intern(s);
        CATALOG.put(p, &cat_key(b'S', id), s.as_bytes())?;
        self.interned = true;
        Ok(id)
    }

    /// Index entries (index id, value) a node with these labels and props
    /// contributes.
    fn entries(&self, labels: &[u32], props: &[(u32, Value)]) -> Vec<((u32, u32), u32, Value)> {
        let mut out = Vec::new();
        if self.indexes.is_empty() {
            return out;
        }
        for (&(l, k), def) in self.indexes.iter() {
            if labels.contains(&l) {
                if let Some(v) = get_prop(props, k) {
                    out.push(((l, k), def.id, v.clone()));
                }
            }
        }
        out
    }
}

/// Does any node other than `except` hold exactly `v` in this index? For a
/// value short enough to be stored whole, any entry under its prefix is
/// that value; a long, truncated one shares its prefix with other long
/// values, so each candidate is checked against the node itself.
fn value_indexed(p: &Pager, index: u32, key: u32, v: &Value, except: u64) -> SResult<bool> {
    let (prefix, truncated) = idx_prefix(p, index, v);
    let mut c = PROPS.seek(p, &prefix)?;
    while let Some((k, _)) = c.next()? {
        if !k.starts_with(&prefix) {
            return Ok(false);
        }
        if k.len() != prefix.len() + 8 {
            continue;
        }
        let node = keys::get_u64(k, prefix.len());
        if node == except {
            continue;
        }
        if !truncated {
            return Ok(true);
        }
        let same = node_record(p, node)?
            .and_then(|(_, run)| codec::find_prop(&run, key).ok().flatten())
            .map(|x| x.total_cmp(v) == std::cmp::Ordering::Equal)
            .unwrap_or(false);
        if same {
            return Ok(true);
        }
    }
    Ok(false)
}

fn idx_insert(p: &Pager, lk: (u32, u32), index: u32, v: &Value, node: u64) -> SResult<()> {
    let (prefix, truncated) = idx_prefix(p, index, v);
    let mut key = prefix;
    key.extend_from_slice(&node.to_be_bytes());
    if PROPS.contains(p, &key)? {
        return Ok(());
    }
    let fresh = !value_indexed(p, index, lk.1, v, node)?;
    PROPS.put(p, &key, &[truncated as u8])?;
    if let Some((id, d, e)) = index_stats(p, lk.0, lk.1)? {
        put_index_stats(p, lk.0, lk.1, id, d + fresh as u64, e + 1)?;
    }
    Ok(())
}

fn idx_remove(p: &Pager, lk: (u32, u32), index: u32, v: &Value, node: u64) -> SResult<()> {
    let (prefix, _) = idx_prefix(p, index, v);
    let mut key = prefix;
    key.extend_from_slice(&node.to_be_bytes());
    if !PROPS.delete(p, &key)? {
        return Ok(());
    }
    // The node's record may already hold its new value, so compare against
    // `v` itself rather than re-reading this node.
    let gone = !value_indexed(p, index, lk.1, v, node)?;
    if let Some((id, d, e)) = index_stats(p, lk.0, lk.1)? {
        put_index_stats(
            p,
            lk.0,
            lk.1,
            id,
            d.saturating_sub(gone as u64),
            e.saturating_sub(1),
        )?;
    }
    Ok(())
}

fn node_record(p: &Pager, id: u64) -> SResult<Option<(Vec<u32>, Vec<u8>)>> {
    match NODES.get(p, &node_key(id))? {
        Some(b) => Ok(Some(decode_node(&b)?)),
        None => Ok(None),
    }
}

fn edge_record(p: &Pager, id: u64) -> SResult<Option<(u64, u64, u32, Vec<u8>)>> {
    match EDGES.get(p, &node_key(id))? {
        Some(b) => Ok(Some(decode_edge(&b)?)),
        None => Ok(None),
    }
}

/// Write a node's new state, keeping labels, counts and indexes in step
/// with what it had before.
fn store_node(
    p: &Pager,
    sch: &Schema<'_>,
    id: u64,
    old: Option<(&[u32], &[(u32, Value)])>,
    labels: &[u32],
    props: &[(u32, Value)],
) -> SResult<()> {
    if let Some((ol, op)) = old {
        for (lk, ix, v) in sch.entries(ol, op) {
            idx_remove(p, lk, ix, &v, id)?;
        }
        for l in ol {
            if !labels.contains(l) {
                LABELS.delete(p, &pair_key(*l, id))?;
                add_count(p, &cat_key(b'L', *l), -1)?;
            }
        }
    }
    for l in labels {
        if !old.map(|(ol, _)| ol.contains(l)).unwrap_or(false) {
            LABELS.put(p, &pair_key(*l, id), &[])?;
            add_count(p, &cat_key(b'L', *l), 1)?;
        }
    }
    NODES.put(p, &node_key(id), &encode_node(labels, props))?;
    for (lk, ix, v) in sch.entries(labels, props) {
        idx_insert(p, lk, ix, &v, id)?;
    }
    Ok(())
}

fn remove_edge(p: &Pager, id: u64) -> SResult<bool> {
    let Some((from, to, t, _)) = edge_record(p, id)? else {
        return Ok(false);
    };
    ADJ.delete(p, &adj_key(from, OUT, t, id))?;
    ADJ.delete(p, &adj_key(to, IN, t, id))?;
    TYPES.delete(p, &pair_key(t, id))?;
    add_count(p, &cat_key(b'T', t), -1)?;
    EDGES.delete(p, &node_key(id))?;
    p.set_meta(M_EDGES, p.meta(M_EDGES).saturating_sub(1));
    Ok(true)
}

fn dedup(labels: &mut Vec<u32>) {
    let mut seen = BTreeSet::new();
    labels.retain(|l| seen.insert(*l));
}

fn set_prop(props: &mut Vec<(u32, Value)>, key: u32, value: Value) {
    match props.iter_mut().find(|(k, _)| *k == key) {
        Some(slot) => slot.1 = value,
        None => props.push((key, value)),
    }
}

/// Whether two values are the same value, not merely equal: `1` and `1.0`
/// compare equal but are different values to store.
fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Float(x), Value::Float(y)) => x.to_bits() == y.to_bits(),
        (Value::Text(x), Value::Text(y)) => x == y,
        (Value::List(_), Value::List(_)) => {
            let (mut x, mut y) = (Vec::new(), Vec::new());
            codec::put_value(&mut x, a);
            codec::put_value(&mut y, b);
            x == y
        }
        _ => false,
    }
}

/// Apply one op to the trees. The single implementation of every mutation:
/// the API calls it, and so does recovery. Returns whether the op changed
/// anything besides interning a string (which [`Schema::interned`]
/// records): an op that changes nothing writes nothing and is not logged.
fn apply(p: &Pager, sch: &mut Schema<'_>, op: &Op) -> SResult<bool> {
    let changed = match op {
        Op::NodeAdd { id, labels, props } => {
            let mut lids = Vec::with_capacity(labels.len());
            for l in labels {
                lids.push(sch.intern(p, l)?);
            }
            dedup(&mut lids);
            let mut pids = Vec::with_capacity(props.len());
            for (k, v) in props {
                let k = sch.intern(p, k)?;
                set_prop(&mut pids, k, v.clone());
            }
            let old = node_record(p, *id)?;
            let old_props = match &old {
                Some((_, run)) => Some(props_of(run)?),
                None => None,
            };
            if old.is_none() {
                p.set_meta(M_NODES, p.meta(M_NODES) + 1);
            }
            let old_ref = old
                .as_ref()
                .map(|(l, _)| (l.as_slice(), old_props.as_deref().unwrap_or(&[])));
            store_node(p, sch, *id, old_ref, &lids, &pids)?;
            if *id >= p.meta(M_NEXT_NODE) {
                p.set_meta(M_NEXT_NODE, id + 1);
            }
            true
        }
        Op::NodeDel { id } => {
            let Some((labels, run)) = node_record(p, *id)? else {
                return Ok(false);
            };
            // Detach, a batch at a time: never modify the adjacency tree
            // while a cursor is walking it.
            loop {
                let mut batch: Vec<Vec<u8>> = Vec::with_capacity(BATCH);
                {
                    let prefix = id.to_be_bytes();
                    let mut c = ADJ.seek(p, &prefix)?;
                    while let Some((k, _)) = c.next()? {
                        if !k.starts_with(&prefix) || batch.len() == BATCH {
                            break;
                        }
                        batch.push(k.to_vec());
                    }
                }
                if batch.is_empty() {
                    break;
                }
                for k in batch {
                    // An entry whose edge is already gone would otherwise
                    // be found again forever: remove it directly.
                    if !remove_edge(p, adj_edge(&k))? {
                        ADJ.delete(p, &k)?;
                    }
                }
            }
            let props = props_of(&run)?;
            for (lk, ix, v) in sch.entries(&labels, &props) {
                idx_remove(p, lk, ix, &v, *id)?;
            }
            for l in &labels {
                LABELS.delete(p, &pair_key(*l, *id))?;
                add_count(p, &cat_key(b'L', *l), -1)?;
            }
            NODES.delete(p, &node_key(*id))?;
            p.set_meta(M_NODES, p.meta(M_NODES).saturating_sub(1));
            true
        }
        Op::EdgeAdd {
            id,
            from,
            to,
            etype,
            props,
        } => {
            if !NODES.contains(p, &node_key(*from))? || !NODES.contains(p, &node_key(*to))? {
                return Ok(false);
            }
            let t = sch.intern(p, etype)?;
            let mut pids = Vec::with_capacity(props.len());
            for (k, v) in props {
                let k = sch.intern(p, k)?;
                set_prop(&mut pids, k, v.clone());
            }
            remove_edge(p, *id)?;
            EDGES.put(p, &node_key(*id), &encode_edge(*from, *to, t, &pids))?;
            ADJ.put(p, &adj_key(*from, OUT, t, *id), &adj_val(*to))?;
            ADJ.put(p, &adj_key(*to, IN, t, *id), &adj_val(*from))?;
            TYPES.put(p, &pair_key(t, *id), &[])?;
            add_count(p, &cat_key(b'T', t), 1)?;
            p.set_meta(M_EDGES, p.meta(M_EDGES) + 1);
            if *id >= p.meta(M_NEXT_EDGE) {
                p.set_meta(M_NEXT_EDGE, id + 1);
            }
            true
        }
        Op::EdgeDel { id } => remove_edge(p, *id)?,
        Op::NodeSet { id, key, value } => {
            let k = sch.intern(p, key)?;
            let Some((labels, run)) = node_record(p, *id)? else {
                return Ok(false);
            };
            let old = props_of(&run)?;
            // A value set to itself is still written, so that the pages are
            // touched as they always were; it is only not a change.
            let same = get_prop(&old, k).is_some_and(|v| same_value(v, value));
            let mut new = old.clone();
            set_prop(&mut new, k, value.clone());
            store_node(p, sch, *id, Some((&labels, &old)), &labels, &new)?;
            !same
        }
        Op::NodeUnset { id, key } => {
            let Some(k) = sch.strings.lookup(key) else {
                return Ok(false);
            };
            let Some((labels, run)) = node_record(p, *id)? else {
                return Ok(false);
            };
            let old = props_of(&run)?;
            if get_prop(&old, k).is_none() {
                return Ok(false);
            }
            let new: Vec<_> = old.iter().filter(|(pk, _)| *pk != k).cloned().collect();
            store_node(p, sch, *id, Some((&labels, &old)), &labels, &new)?;
            true
        }
        Op::EdgeSet { id, key, value } => {
            let k = sch.intern(p, key)?;
            let Some((from, to, t, run)) = edge_record(p, *id)? else {
                return Ok(false);
            };
            let mut props = props_of(&run)?;
            let same = get_prop(&props, k).is_some_and(|v| same_value(v, value));
            set_prop(&mut props, k, value.clone());
            EDGES.put(p, &node_key(*id), &encode_edge(from, to, t, &props))?;
            !same
        }
        Op::EdgeUnset { id, key } => {
            let Some(k) = sch.strings.lookup(key) else {
                return Ok(false);
            };
            let Some((from, to, t, run)) = edge_record(p, *id)? else {
                return Ok(false);
            };
            let mut props = props_of(&run)?;
            let before = props.len();
            props.retain(|(pk, _)| *pk != k);
            if props.len() == before {
                return Ok(false);
            }
            EDGES.put(p, &node_key(*id), &encode_edge(from, to, t, &props))?;
            true
        }
        Op::LabelAdd { id, label } => {
            let l = sch.intern(p, label)?;
            let Some((labels, run)) = node_record(p, *id)? else {
                return Ok(false);
            };
            if labels.contains(&l) {
                return Ok(false);
            }
            let props = props_of(&run)?;
            let mut new = labels.clone();
            new.push(l);
            store_node(p, sch, *id, Some((&labels, &props)), &new, &props)?;
            true
        }
        Op::LabelDel { id, label } => {
            let Some(l) = sch.strings.lookup(label) else {
                return Ok(false);
            };
            let Some((labels, run)) = node_record(p, *id)? else {
                return Ok(false);
            };
            if !labels.contains(&l) {
                return Ok(false);
            }
            let props = props_of(&run)?;
            let new: Vec<u32> = labels.iter().copied().filter(|x| *x != l).collect();
            store_node(p, sch, *id, Some((&labels, &props)), &new, &props)?;
            true
        }
        Op::IndexAdd { label, key } => {
            let l = sch.intern(p, label)?;
            let k = sch.intern(p, key)?;
            if sch.indexes.contains_key(&(l, k)) {
                return Ok(false);
            }
            let id = p.meta(M_NEXT_INDEX) as u32;
            p.set_meta(M_NEXT_INDEX, id as u64 + 1);
            put_index_stats(p, l, k, id, 0, 0)?;
            sch.indexes.insert((l, k), IndexDef { id });
            // Build it from the label's members. The label tree is not
            // modified meanwhile, so one cursor walks it throughout.
            let prefix = l.to_be_bytes();
            let mut c = LABELS.seek(p, &prefix)?;
            while let Some((key, _)) = c.next()? {
                if !key.starts_with(&prefix) {
                    break;
                }
                let node = keys::get_u64(key, 4);
                if let Some((_, run)) = node_record(p, node)? {
                    if let Some(v) = codec::find_prop(&run, k).map_err(SError::Corrupt)? {
                        idx_insert(p, (l, k), id, &v, node)?;
                    }
                }
            }
            true
        }
        Op::IndexDel { label, key } => {
            let (Some(l), Some(k)) = (sch.strings.lookup(label), sch.strings.lookup(key)) else {
                return Ok(false);
            };
            let Some(def) = sch.indexes.remove(&(l, k)) else {
                return Ok(false);
            };
            delete_prefix(p, PROPS, &def.id.to_be_bytes())?;
            CATALOG.delete(p, &cat_key2(b'I', l, k))?;
            true
        }
        Op::Counters {
            next_node,
            next_edge,
        } => {
            let (n, e) = (p.meta(M_NEXT_NODE), p.meta(M_NEXT_EDGE));
            if *next_node <= n && *next_edge <= e {
                return Ok(false);
            }
            p.set_meta(M_NEXT_NODE, n.max(*next_node));
            p.set_meta(M_NEXT_EDGE, e.max(*next_edge));
            true
        }
        Op::ExtensionAdd { name, version } => {
            if CATALOG.get(p, &ext_key(name))?.as_deref() == Some(version.as_bytes()) {
                return Ok(false);
            }
            CATALOG.put(p, &ext_key(name), version.as_bytes())?;
            true
        }
        Op::ExtensionDel { name } => {
            let installed = CATALOG.delete(p, &ext_key(name))?;
            let mut prefix = name.as_bytes().to_vec();
            prefix.push(0);
            delete_prefix(p, EXT, &prefix)? || installed
        }
        Op::ExtWrite { puts, dels } => {
            // Once something has changed, the rest need not be looked at.
            let mut changed = false;
            for k in dels {
                changed |= EXT.delete(p, k)?;
            }
            for (k, v) in puts {
                if !changed && EXT.get(p, k)?.as_deref() == Some(v.as_slice()) {
                    continue;
                }
                changed = true;
                EXT.put(p, k, v)?;
            }
            changed
        }
        // Like index definitions, installed extensions survive a CLEAR.
        Op::Clear => {
            for t in [NODES, EDGES, ADJ, LABELS, TYPES, PROPS] {
                t.clear(p)?;
            }
            delete_prefix(p, CATALOG, b"L")?;
            delete_prefix(p, CATALOG, b"T")?;
            clear_ext_data(p)?;
            let defs: Vec<_> = sch.indexes.iter().map(|(lk, d)| (*lk, d.id)).collect();
            for ((l, k), id) in defs {
                put_index_stats(p, l, k, id, 0, 0)?;
            }
            for m in [M_NEXT_NODE, M_NEXT_EDGE] {
                p.set_meta(m, 1);
            }
            p.set_meta(M_NODES, 0);
            p.set_meta(M_EDGES, 0);
            true
        }
    };
    Ok(changed)
}

/// Under CLEAR, extensions lose what they derived from the data and keep
/// their configuration: keys whose part after the name starts with `!`.
fn clear_ext_data(p: &Pager) -> SResult<()> {
    let mut after: Vec<u8> = Vec::new();
    loop {
        let mut batch = Vec::new();
        let mut last = None;
        {
            let mut c = EXT.seek(p, &after)?;
            while let Some((k, _)) = c.next()? {
                if batch.len() == BATCH {
                    break;
                }
                last = Some(k.to_vec());
                let config = k
                    .iter()
                    .position(|&b| b == 0)
                    .is_some_and(|i| k.get(i + 1) == Some(&b'!'));
                if !config {
                    batch.push(k.to_vec());
                }
            }
        }
        let Some(mut l) = last else { return Ok(()) };
        for k in batch {
            EXT.delete(p, &k)?;
        }
        l.push(0);
        after = l;
    }
}

/// Delete every key with `prefix`, a batch at a time. Returns whether there
/// were any.
fn delete_prefix(p: &Pager, t: Tree, prefix: &[u8]) -> SResult<bool> {
    let mut any = false;
    loop {
        let mut batch = Vec::new();
        {
            let mut c = t.seek(p, prefix)?;
            while let Some((k, _)) = c.next()? {
                if !k.starts_with(prefix) || batch.len() == BATCH {
                    break;
                }
                batch.push(k.to_vec());
            }
        }
        if batch.is_empty() {
            return Ok(any);
        }
        any = true;
        for k in batch {
            t.delete(p, &k)?;
        }
    }
}

/// A bulk load's values are held to the depth any stored value is.
fn check_props(props: &[(u32, Value)]) -> Result<()> {
    for (_, v) in props {
        crate::value::check_depth(v).map_err(Error::Msg)?;
    }
    Ok(())
}

fn op_record(op: &Op) -> Vec<u8> {
    op.encode_record()
}

fn replay(p: &Pager, sch: &mut Option<(Interner, Indexes)>, rec: &[u8]) -> SResult<()> {
    let op = Op::decode_record(rec).map_err(SError::Corrupt)?;
    if sch.is_none() {
        *sch = Some(load_schema(p)?);
    }
    let (strings, indexes) = sch.as_mut().expect("loaded");
    let mut sch = Schema {
        strings,
        indexes,
        interned: false,
    };
    apply(p, &mut sch, &op).map(|_| ())
}

/// Rewrite the adjacency tree in the current layout from the edge records,
/// for a file written before it. Runs once, on open: the edge records are
/// the source of truth and the layout stamp is checkpointed only after the
/// new tree is complete, so an interrupted rebuild simply runs again.
fn rebuild_adjacency(db: &mut Db) -> Result<()> {
    use crate::storage::btree::Builder;
    use crate::storage::extsort::Sorter;
    let p = db.pager();
    ADJ.clear(p)?;
    let io = |e: std::io::Error| Error::Io(e);
    let entries = |f: &mut dyn FnMut(&[u8], &[u8]) -> Result<()>| -> Result<()> {
        let mut c = EDGES.scan(p)?;
        while let Some((k, v)) = c.next()? {
            let id = keys::get_u64(k, 0);
            let (from, to, t, _) = decode_edge(&v.load(p)?)?;
            f(&adj_key(from, OUT, t, id), &adj_val(to))?;
            f(&adj_key(to, IN, t, id), &adj_val(from))?;
        }
        Ok(())
    };
    match db.path() {
        Some(path) => {
            let mut tmp = path.as_os_str().to_os_string();
            tmp.push("-tmp");
            let tmp = std::path::PathBuf::from(tmp);
            let mut sorter = Sorter::new(&tmp, "adj", 64 << 20).map_err(io)?;
            entries(&mut |k, v| sorter.push(k, v).map_err(io))?;
            let mut it = sorter.finish().map_err(io)?;
            let mut b = Builder::new(p, ADJ, 100);
            while let Some((k, v)) = it.next().map_err(io)? {
                b.push(&k, &v)?;
            }
            b.finish()?;
        }
        None => {
            let mut all = Vec::new();
            entries(&mut |k, v| {
                all.push((k.to_vec(), v.to_vec()));
                Ok(())
            })?;
            for (k, v) in all {
                ADJ.put(p, &k, &v)?;
            }
        }
    }
    p.set_meta(M_FORMAT, FORMAT);
    p.commit();
    if db.path().is_some() {
        db.checkpoint()?;
    }
    Ok(())
}

// ------------------------------------------------------------------ graph

pub struct Graph {
    db: Db,
    /// Labels, edge types and property keys, interned to u32.
    pub strings: Interner,
    indexes: Indexes,
    /// Commit after every mutating statement. Turn off for bulk loads.
    pub autocommit: bool,
    uncommitted: u64,
    /// The first storage error a read ran into (reads cannot return one).
    read_error: std::sync::Mutex<Option<String>>,
    work_mem: u64,
    /// The last node read. A query touches the same node several times in
    /// a row (pattern check, WHERE, each returned property); this makes the
    /// repeats free. Cleared by every write and rollback.
    last_node: std::sync::Mutex<Option<std::sync::Arc<NodeRef>>>,
    /// The same for edges.
    last_edge: std::sync::Mutex<Option<std::sync::Arc<EdgeRef>>>,
    /// Identifies this graph to the telemetry exporter's registry.
    tel_id: u64,
    /// Installed extensions that maintain state on writes; computed on
    /// first write, forgotten whenever installs or config may change.
    hooks: Option<Hooks>,
    /// How many write hooks are running: while any is, the graph itself
    /// may not be written, only extension keyspaces.
    in_hook: u32,
    /// How many statements are running on this database now: more than
    /// one when a procedure runs a statement on the database it was called
    /// on (see `query::atomically`). Per database, not per thread: a
    /// statement a procedure runs on another database is that database's
    /// outermost.
    pub(crate) statement_depth: u32,
    /// Set by a statement run inside another on this database that failed
    /// or panicked after writing: what failed and why. The outermost
    /// statement on this database then fails as a whole.
    pub(crate) inner_failed: Option<String>,
    /// A transaction block opened with [`Graph::begin`] (or `BEGIN`) is
    /// open: one the engine can see start, and so can mark spent.
    block: bool,
    /// Set when the engine rolled back the open block because a write or a
    /// hook failed: the explanation every further write, statement and
    /// COMMIT in it is refused with, until the caller ends the block.
    spent: Option<String>,
}

type Ext = std::sync::Arc<dyn crate::ext::Extension>;

/// The error for a failure that took the caller's open transaction with it.
fn rolled_back(e: Error) -> Error {
    const NOTE: &str = "(the transaction was rolled back)";
    let add = |m: String| {
        if m.ends_with(NOTE) {
            m
        } else {
            format!("{m} {NOTE}")
        }
    };
    match e {
        Error::Msg(m) => Error::Msg(add(m)),
        Error::Full(m) => Error::Full(add(m)),
        Error::Io(io) => Error::Io(std::io::Error::new(io.kind(), add(io.to_string()))),
    }
}

/// Who follows writes in this database.
#[derive(Clone, Default)]
struct Hooks {
    /// `wants_writes`: told about node writes.
    node: Vec<Ext>,
    /// `wants_edge_writes`: told about edge writes.
    edge: Vec<Ext>,
    /// Either: told about bulk writes.
    any: Vec<Ext>,
}

impl Drop for Graph {
    fn drop(&mut self) {
        crate::telemetry::forget_db(self.tel_id);
        // A run in pieces cannot be carried on by any other graph object.
        crate::ext::embed::scratch::graph_dropped(self.tel_id);
    }
}

impl Graph {
    fn init(mut db: Db) -> Result<Graph> {
        let p = db.pager();
        if p.meta(M_NEXT_NODE) == 0 {
            p.set_meta(M_NEXT_NODE, 1);
            p.set_meta(M_NEXT_EDGE, 1);
            p.set_meta(M_FORMAT, FORMAT);
            p.commit();
        }
        if p.meta(M_FORMAT) < FORMAT {
            rebuild_adjacency(&mut db)?;
        }
        let p = db.pager();
        let (strings, indexes) = load_schema(p)?;
        Ok(Graph {
            db,
            strings,
            indexes,
            autocommit: true,
            uncommitted: 0,
            read_error: std::sync::Mutex::new(None),
            work_mem: DEFAULT_WORK_MEM,
            last_node: std::sync::Mutex::new(None),
            last_edge: std::sync::Mutex::new(None),
            tel_id: crate::telemetry::next_db_id(),
            hooks: None,
            in_hook: 0,
            statement_depth: 0,
            inner_failed: None,
            block: false,
            spent: None,
        })
    }

    /// A graph in memory, allowed to grow to the machine's physical memory.
    pub fn memory() -> Graph {
        Graph::memory_with_limit(pager::physical_memory())
    }

    /// A graph in memory that may occupy at most `max_memory` bytes. Past
    /// that, writes fail with [`Error::Full`] and are rolled back; the graph
    /// stays usable.
    pub fn memory_with_limit(max_memory: u64) -> Graph {
        Graph::init(Db::memory(crate::storage::page::DEFAULT_PAGE, max_memory))
            .expect("empty memory graph")
    }

    /// A memory graph with a chosen page size: for tests that want splits
    /// and overflow to happen on small graphs.
    #[doc(hidden)]
    pub fn memory_with_page_size(page_size: usize, max_memory: u64) -> Graph {
        Graph::init(Db::memory(page_size, max_memory)).expect("empty memory graph")
    }

    /// Open a database file, creating it if absent.
    pub fn open(path: &Path, sync: Sync) -> Result<Graph> {
        Graph::open_opts(
            path,
            OpenOptions {
                sync,
                ..OpenOptions::default()
            },
        )
    }

    /// Open even if a lock file is present. Only when you know the previous
    /// writer is dead — two live writers corrupt the file.
    pub fn open_forced(path: &Path, sync: Sync) -> Result<Graph> {
        Graph::open_opts(
            path,
            OpenOptions {
                sync,
                force: true,
                ..OpenOptions::default()
            },
        )
    }

    pub fn open_opts(path: &Path, opts: OpenOptions) -> Result<Graph> {
        if let Some(kind) = crate::legacy::detect(path) {
            return Err(Error::Msg(format!(
                "{} is a {kind} glider database; convert it with `glider {} migrate`",
                path.display(),
                path.display()
            )));
        }
        let cfg = DbConfig {
            pager: pager::Config {
                page_size: opts.page_size,
                cache_bytes: opts.cache_size,
                max_memory: opts.max_memory,
                segment_bytes: opts.segment_size,
            },
            sync: sync_mode(opts.sync),
            checkpoint_bytes: opts.checkpoint_bytes,
            force: opts.force,
            wal_segment: opts.wal_segment,
            replay_buffer: opts.work_mem.min(64 << 20) as usize,
        };
        let mut sch: Option<(Interner, Indexes)> = None;
        let (db, _) = Db::open(path, &cfg, &mut |p, rec| replay(p, &mut sch, rec))?;
        // After recovery: replaying the log is not the workload.
        db.pager().set_hot_size(opts.hot_size);
        // What was hot when the database was last open, loaded before
        // `open` returns, so the first query finds it in memory.
        db.prewarm();
        let mut g = Graph::init(db)?;
        g.work_mem = opts.work_mem;
        Ok(g)
    }

    pub fn is_persistent(&self) -> bool {
        !self.db.is_memory()
    }

    pub fn path(&self) -> Option<&Path> {
        self.db.path()
    }

    fn pager(&self) -> &Pager {
        self.db.pager()
    }

    /// Bytes the database occupies: the file (and segments) for a
    /// file-backed graph, pages held for an in-memory one.
    pub fn file_len(&self) -> u64 {
        let p = self.pager();
        match p.memory_usage() {
            Some((used, _)) => used,
            None => p.high_water() * p.page_size() as u64,
        }
    }

    pub fn set_sync(&mut self, sync: Sync) {
        self.db.set_sync(sync_mode(sync));
    }

    /// Checkpoint automatically after this many bytes of log.
    pub fn set_checkpoint_bytes(&mut self, bytes: u64) {
        self.db.set_checkpoint_bytes(bytes);
    }

    /// An in-memory graph loaded from the bytes of a database file, for
    /// hosts without a filesystem (wasm). Edits live only in memory.
    pub fn from_bytes(bytes: &[u8]) -> Result<Graph> {
        if crate::legacy::detect_bytes(bytes) {
            let old = crate::legacy::graph::Graph::from_bytes(bytes)?;
            let mut g = Graph::memory();
            g.import_legacy(&old)?;
            return Ok(g);
        }
        if bytes.len() < crate::storage::page::MIN_PAGE * 2 {
            return Err(Error::Msg(format!(
                "file is too short to be a glider database ({} bytes)",
                bytes.len()
            )));
        }
        Graph::init(Db::from_image(bytes, pager::physical_memory())?)
    }

    /// Copy everything from a legacy-engine graph into this one, keeping
    /// ids: nodes, edges, indexes and id counters. Commits as it goes, so
    /// memory stays bounded by the source graph, not the copy. Each record
    /// goes through [`apply_op`](Graph::apply_op), so installed extensions
    /// hear about it.
    pub fn import_legacy(&mut self, old: &crate::legacy::graph::Graph) -> Result<()> {
        self.refuse_in_block("a legacy import")?;
        let auto = self.autocommit;
        self.autocommit = false;
        let r = (|| -> Result<()> {
            for (l, k, _) in old.indexes() {
                self.exec(Op::IndexAdd { label: l, key: k })?;
            }
            let mut n = 0u64;
            for id in old.node_ids() {
                self.apply_op(Op::NodeAdd {
                    id,
                    labels: old.node_labels(id),
                    props: old.node_props(id),
                })?;
                n += 1;
                if n % 50_000 == 0 {
                    self.commit_txn()?;
                }
            }
            for id in old.edge_ids() {
                let Some(e) = old.edge(id) else { continue };
                self.apply_op(Op::EdgeAdd {
                    id,
                    from: e.from,
                    to: e.to,
                    etype: old.edge_type_name(id).unwrap_or("").to_string(),
                    props: old.edge_props(id),
                })?;
                n += 1;
                if n % 50_000 == 0 {
                    self.commit_txn()?;
                }
            }
            let (next_node, next_edge) = crate::legacy::image::ImageSource::next_ids(old);
            self.exec(Op::Counters {
                next_node,
                next_edge,
            })?;
            self.commit_txn()
        })();
        self.restore_autocommit(auto);
        r
    }

    /// For a `:memory:` graph: change the memory limit.
    pub fn set_max_memory(&mut self, bytes: u64) {
        self.pager().set_max_memory(bytes);
    }

    /// Force everything committed so far down to the platter, whatever the
    /// sync mode says, and fold the log into the pages.
    pub fn checkpoint(&mut self) -> Result<()> {
        if self.pager().in_txn() {
            self.db.flush()?;
            return Ok(());
        }
        self.db.checkpoint()?;
        Ok(())
    }

    pub fn node_count(&self) -> usize {
        self.pager().meta(M_NODES) as usize
    }

    pub fn edge_count(&self) -> usize {
        self.pager().meta(M_EDGES) as usize
    }

    // ------------------------------------------------------------- errors

    /// A storage error on a read path. Reads return plain values, so a
    /// damaged page reads as absent and is recorded here; `query::execute`
    /// reports it instead of returning results.
    fn note<T: Default>(&self, r: SResult<T>) -> T {
        r.unwrap_or_else(|e| {
            let mut slot = self.read_error.lock().unwrap_or_else(|x| x.into_inner());
            if slot.is_none() {
                *slot = Some(e.to_string());
            }
            T::default()
        })
    }

    /// The first storage error a read hit, if any (cleared when read).
    pub fn integrity_error(&self) -> Option<String> {
        self.read_error
            .lock()
            .unwrap_or_else(|x| x.into_inner())
            .take()
    }

    // -------------------------------------------------------------- reads

    pub fn node(&self, id: u64) -> Option<NodeRef> {
        self.node_shared(id).map(|n| (*n).clone())
    }

    /// A node's record, shared with the one-entry read cache: repeated reads
    /// of the same node (pattern check, WHERE, each returned property) cost
    /// one lookup and no copies.
    pub fn node_shared(&self, id: u64) -> Option<std::sync::Arc<NodeRef>> {
        let mut last = self.last_node.lock().unwrap_or_else(|x| x.into_inner());
        if let Some(n) = last.as_ref().filter(|n| n.id == id) {
            return Some(n.clone());
        }
        let n = self
            .note(
                node_record(self.pager(), id)
                    .map(|r| r.map(|(labels, props)| NodeRef { id, labels, props })),
            )
            .map(std::sync::Arc::new);
        last.clone_from(&n);
        n
    }

    /// Visit node ids from `from` upward, all of them or one label's, up to
    /// `limit`, reading each record with one cursor walking the node tree in
    /// id order (a scan instead of a lookup per node) and leaving it in the
    /// read cache for whatever the caller does next. Returns how many ids
    /// were visited and the last one, or None when `f` stopped.
    /// [`Graph::scan_nodes`], looking at the running statement's meter
    /// every [`crate::meter::SCAN`] nodes and ending once it is stopped:
    /// for a procedure's scan of the whole graph that counts afterwards.
    pub(crate) fn scan_nodes_polled(
        &self,
        label: Option<u32>,
        from: u64,
        limit: usize,
        f: &mut dyn FnMut(u64) -> bool,
    ) -> Option<(usize, u64)> {
        let mut n = 0usize;
        self.scan_nodes(label, from, limit, &mut |id| {
            n += 1;
            if n % crate::meter::SCAN == 0 && crate::meter::poll() {
                return false;
            }
            f(id)
        })
    }

    /// [`Graph::for_each_adj`], looking at the running statement's meter
    /// every [`crate::meter::SCAN`] entries and ending once it is stopped,
    /// so that a hub's list is not read whole between two looks.
    pub(crate) fn for_each_adj_polled(
        &self,
        id: u64,
        dir: Dir,
        etype: Option<u32>,
        mut f: impl FnMut(Adj),
    ) {
        let mut n = 0usize;
        self.for_each_adj_while(id, dir, etype, |a| {
            n += 1;
            if n % crate::meter::SCAN == 0 && crate::meter::poll() {
                return false;
            }
            f(a);
            true
        });
    }

    pub fn scan_nodes(
        &self,
        label: Option<u32>,
        from: u64,
        limit: usize,
        f: &mut dyn FnMut(u64) -> bool,
    ) -> Option<(usize, u64)> {
        self.note((|| -> SResult<Option<(usize, u64)>> {
            let p = self.pager();
            let mut nodes = NODES.seek(p, &node_key(from))?;
            let mut at: Option<u64> = None; // the node cursor's current key
            let mut seen = 0usize;
            let mut last = from;
            // Ids to visit: the label tree's members, or the node tree itself.
            let mut members = match label {
                Some(l) => Some(LABELS.seek(p, &pair_key(l, from))?),
                None => None,
            };
            loop {
                if seen >= limit {
                    return Ok(Some((seen, last)));
                }
                let want = match members.as_mut() {
                    Some(c) => match c.next()? {
                        Some((k, _)) if k[..4] == label.unwrap().to_be_bytes() => {
                            keys::get_u64(k, 4)
                        }
                        _ => return Ok(Some((seen, last))),
                    },
                    None => match at {
                        None => 0,
                        Some(a) => a + 1,
                    },
                };
                // Walk the node cursor forward to `want`; a long way ahead,
                // seek instead.
                if label.is_some() && at.map_or(true, |a| want > a + 64 || want <= a) {
                    nodes = NODES.seek(p, &node_key(want))?;
                }
                let rec = loop {
                    match nodes.next()? {
                        None => return Ok(Some((seen, last))),
                        Some((k, v)) => {
                            let id = keys::get_u64(k, 0);
                            at = Some(id);
                            if id < want {
                                continue;
                            }
                            break (id, v.load(p)?.into_owned());
                        }
                    }
                };
                let (id, bytes) = rec;
                if label.is_some() && id != want {
                    // A label entry without a record cannot happen; skip it.
                    continue;
                }
                let (labels, props) = decode_node(&bytes)?;
                *self.last_node.lock().unwrap_or_else(|x| x.into_inner()) =
                    Some(std::sync::Arc::new(NodeRef { id, labels, props }));
                seen += 1;
                last = id;
                if !f(id) {
                    return Ok(None);
                }
            }
        })())
    }

    fn forget_reads(&self) {
        *self.last_node.lock().unwrap_or_else(|x| x.into_inner()) = None;
        *self.last_edge.lock().unwrap_or_else(|x| x.into_inner()) = None;
    }

    /// An edge's record, shared with the one-entry read cache.
    pub fn edge_shared(&self, id: u64) -> Option<std::sync::Arc<EdgeRef>> {
        let mut last = self.last_edge.lock().unwrap_or_else(|x| x.into_inner());
        if let Some(e) = last.as_ref().filter(|e| e.id == id) {
            return Some(e.clone());
        }
        let e = self
            .note(edge_record(self.pager(), id).map(|r| {
                r.map(|(from, to, etype, props)| EdgeRef {
                    id,
                    from,
                    to,
                    etype,
                    props,
                })
            }))
            .map(std::sync::Arc::new);
        last.clone_from(&e);
        e
    }

    /// Visit the edges of one type in id order, reading each record with one
    /// cursor over the edge tree and leaving it in the read cache. Stops
    /// when `f` returns false.
    pub fn scan_type_edges(&self, t: u32, f: &mut dyn FnMut(&EdgeRef) -> bool) {
        self.note((|| -> SResult<()> {
            let p = self.pager();
            let mut members = TYPES.seek(p, &pair_key(t, 0))?;
            let mut edges: Option<crate::storage::btree::Cursor<'_>> = None;
            let mut at: Option<u64> = None;
            while let Some((k, _)) = members.next()? {
                if k[..4] != t.to_be_bytes() {
                    break;
                }
                let want = keys::get_u64(k, 4);
                if at.map_or(true, |a| want > a + 64 || want <= a) {
                    edges = Some(EDGES.seek(p, &node_key(want))?);
                }
                let c = edges.as_mut().expect("positioned");
                let rec = loop {
                    match c.next()? {
                        None => return Ok(()),
                        Some((k, v)) => {
                            let id = keys::get_u64(k, 0);
                            at = Some(id);
                            if id < want {
                                continue;
                            }
                            break (id, v.load(p)?.into_owned());
                        }
                    }
                };
                if rec.0 != want {
                    continue;
                }
                let (from, to, etype, props) = decode_edge(&rec.1)?;
                let e = std::sync::Arc::new(EdgeRef {
                    id: want,
                    from,
                    to,
                    etype,
                    props,
                });
                *self.last_edge.lock().unwrap_or_else(|x| x.into_inner()) = Some(e.clone());
                if !f(&e) {
                    return Ok(());
                }
            }
            Ok(())
        })())
    }

    pub fn edge(&self, id: u64) -> Option<EdgeRef> {
        self.note(edge_record(self.pager(), id).map(|r| {
            r.map(|(from, to, etype, props)| EdgeRef {
                id,
                from,
                to,
                etype,
                props,
            })
        }))
    }

    fn keys_of(&self, t: Tree, prefix: &[u8], at: usize) -> Vec<u64> {
        self.note((|| -> SResult<Vec<u64>> {
            let mut out = Vec::new();
            let mut c = t.seek(self.pager(), prefix)?;
            while let Some((k, _)) = c.next()? {
                if !k.starts_with(prefix) {
                    break;
                }
                out.push(keys::get_u64(k, at));
            }
            Ok(out)
        })())
    }

    /// Every node id, ascending. Materialises the list; for very large
    /// graphs prefer [`Graph::nodes_from`].
    pub fn node_ids(&self) -> Vec<u64> {
        self.keys_of(NODES, &[], 0)
    }

    pub fn edge_ids(&self) -> Vec<u64> {
        self.keys_of(EDGES, &[], 0)
    }

    /// Up to `limit` node ids at or after `from`, ascending: pages through
    /// the graph without materialising it.
    pub fn nodes_from(&self, from: u64, limit: usize) -> Vec<u64> {
        self.note((|| -> SResult<Vec<u64>> {
            let mut out = Vec::new();
            let mut c = NODES.seek(self.pager(), &node_key(from))?;
            while let Some((k, _)) = c.next()? {
                if out.len() >= limit {
                    break;
                }
                out.push(keys::get_u64(k, 0));
            }
            Ok(out)
        })())
    }

    pub fn edges_from(&self, from: u64, limit: usize) -> Vec<u64> {
        self.note((|| -> SResult<Vec<u64>> {
            let mut out = Vec::new();
            let mut c = EDGES.seek(self.pager(), &node_key(from))?;
            while let Some((k, _)) = c.next()? {
                if out.len() >= limit {
                    break;
                }
                out.push(keys::get_u64(k, 0));
            }
            Ok(out)
        })())
    }

    /// Visit a node's adjacency: outgoing then incoming, each ordered by
    /// (type, edge id). With `etype`, only that type's entries are read.
    pub fn for_each_adj(&self, id: u64, dir: Dir, etype: Option<u32>, mut f: impl FnMut(Adj)) {
        self.for_each_adj_while(id, dir, etype, |a| {
            f(a);
            true
        });
    }

    /// `for_each_adj`, stopping as soon as `f` returns false. Returns false
    /// if it was stopped.
    pub fn for_each_adj_while(
        &self,
        id: u64,
        dir: Dir,
        etype: Option<u32>,
        mut f: impl FnMut(Adj) -> bool,
    ) -> bool {
        let sides: &[u8] = match dir {
            Dir::Out => &[OUT],
            Dir::In => &[IN],
            Dir::Both => &[OUT, IN],
        };
        for &d in sides {
            let r = (|| -> SResult<bool> {
                let (prefix, n) = adj_prefix(id, d, etype);
                let prefix = &prefix[..n];
                let mut c = ADJ.seek(self.pager(), prefix)?;
                while let Some((k, v)) = c.next()? {
                    if !k.starts_with(prefix) {
                        break;
                    }
                    let v = match v {
                        crate::storage::btree::Val::Inline(b) => b,
                        _ => return Err(SError::Corrupt("adjacency value overflowed".into())),
                    };
                    let other = codec::Reader::new(v).varint().map_err(SError::Corrupt)?;
                    if !f(Adj {
                        edge: adj_edge(k),
                        other,
                        etype: adj_type(k),
                    }) {
                        return Ok(false);
                    }
                }
                Ok(true)
            })();
            if !self.note(r.map(|go| !go)) {
                continue;
            }
            return false;
        }
        true
    }

    /// Up to `limit` of a node's adjacency entries (as `for_each_adj` orders
    /// them) into `out`, starting where an earlier call left off (`None`:
    /// at the start). Returns where to carry on, or `None` once the list is
    /// done: for reading a hub's list a piece at a time.
    pub(crate) fn adj_slice(
        &self,
        id: u64,
        dir: Dir,
        etype: Option<u32>,
        resume: Option<(usize, Vec<u8>)>,
        limit: usize,
        out: &mut Vec<Adj>,
    ) -> Option<(usize, Vec<u8>)> {
        let sides: &[u8] = match dir {
            Dir::Out => &[OUT],
            Dir::In => &[IN],
            Dir::Both => &[OUT, IN],
        };
        let first = resume.as_ref().map_or(0, |r| r.0);
        for (si, &d) in sides.iter().enumerate().skip(first) {
            let r = (|| -> SResult<Option<(usize, Vec<u8>)>> {
                let (prefix, n) = adj_prefix(id, d, etype);
                let prefix = &prefix[..n];
                let start = match &resume {
                    Some((rs, k)) if *rs == si => {
                        let mut k = k.clone();
                        k.push(0);
                        k
                    }
                    _ => prefix.to_vec(),
                };
                let mut c = ADJ.seek(self.pager(), &start)?;
                while let Some((k, v)) = c.next()? {
                    if !k.starts_with(prefix) {
                        break;
                    }
                    let v = match v {
                        crate::storage::btree::Val::Inline(b) => b,
                        _ => return Err(SError::Corrupt("adjacency value overflowed".into())),
                    };
                    let other = codec::Reader::new(v).varint().map_err(SError::Corrupt)?;
                    out.push(Adj {
                        edge: adj_edge(k),
                        other,
                        etype: adj_type(k),
                    });
                    if out.len() >= limit {
                        return Ok(Some((si, k.to_vec())));
                    }
                }
                Ok(None)
            })();
            if let Some(next) = self.note(r) {
                return Some(next);
            }
        }
        None
    }

    /// How many adjacency entries a node has in `dir`, optionally of one
    /// type. Counts keys without decoding them.
    pub fn degree_of(&self, id: u64, dir: Dir, etype: Option<u32>) -> usize {
        let sides: &[u8] = match dir {
            Dir::Out => &[OUT],
            Dir::In => &[IN],
            Dir::Both => &[OUT, IN],
        };
        let mut n = 0;
        for &d in sides {
            n += self.note((|| -> SResult<usize> {
                let (prefix, len) = adj_prefix(id, d, etype);
                let prefix = &prefix[..len];
                let mut c = ADJ.seek(self.pager(), prefix)?;
                let mut n = 0;
                while let Some((k, _)) = c.next()? {
                    if !k.starts_with(prefix) {
                        break;
                    }
                    n += 1;
                }
                Ok(n)
            })());
        }
        n
    }

    pub fn neighbors(&self, id: u64, dir: Dir, etype: Option<u32>) -> Vec<Adj> {
        let mut out = Vec::new();
        self.for_each_adj(id, dir, etype, |a| out.push(a));
        out
    }

    pub fn degree(&self, id: u64, dir: Dir) -> usize {
        self.degree_of(id, dir, None)
    }

    pub fn nodes_with_label(&self, label: &str) -> Vec<u64> {
        match self.strings.lookup(label) {
            Some(l) => self.label_member_ids(l),
            None => Vec::new(),
        }
    }

    /// Up to `limit` members of a label with id >= `from`, ascending.
    pub fn label_members_from(&self, l: u32, from: u64, limit: usize) -> Vec<u64> {
        self.note((|| -> SResult<Vec<u64>> {
            let prefix = l.to_be_bytes();
            let mut out = Vec::new();
            let mut c = LABELS.seek(self.pager(), &pair_key(l, from))?;
            while let Some((k, _)) = c.next()? {
                if !k.starts_with(&prefix) || out.len() >= limit {
                    break;
                }
                out.push(keys::get_u64(k, 4));
            }
            Ok(out)
        })())
    }

    /// Up to `limit` edges of a type with id >= `from`, ascending.
    pub fn type_members_from(&self, t: u32, from: u64, limit: usize) -> Vec<u64> {
        self.note((|| -> SResult<Vec<u64>> {
            let prefix = t.to_be_bytes();
            let mut out = Vec::new();
            let mut c = TYPES.seek(self.pager(), &pair_key(t, from))?;
            while let Some((k, _)) = c.next()? {
                if !k.starts_with(&prefix) || out.len() >= limit {
                    break;
                }
                out.push(keys::get_u64(k, 4));
            }
            Ok(out)
        })())
    }

    /// How many edges have a type. Reads one counter.
    pub fn type_count(&self, etype: &str) -> usize {
        match self.strings.lookup(etype) {
            Some(t) => self.note(get_count(self.pager(), &cat_key(b'T', t))) as usize,
            None => 0,
        }
    }

    /// At most `limit` adjacency entries, in `for_each_adj` order, without
    /// reading the rest of a hub's list.
    pub fn neighbors_limited(&self, id: u64, dir: Dir, limit: usize) -> Vec<Adj> {
        let mut out = Vec::new();
        let sides: &[Dir] = match dir {
            Dir::Both => &[Dir::Out, Dir::In],
            d => std::slice::from_ref(match d {
                Dir::Out => &Dir::Out,
                _ => &Dir::In,
            }),
        };
        for d in sides {
            let r = (|| -> SResult<()> {
                let (prefix, n) =
                    adj_prefix(id, if matches!(d, Dir::Out) { OUT } else { IN }, None);
                let prefix = &prefix[..n];
                let mut c = ADJ.seek(self.pager(), prefix)?;
                while let Some((k, v)) = c.next()? {
                    if !k.starts_with(prefix) || out.len() >= limit {
                        break;
                    }
                    let v = v.load(self.pager())?;
                    let other = codec::Reader::new(&v).varint().map_err(SError::Corrupt)?;
                    out.push(Adj {
                        edge: adj_edge(k),
                        other,
                        etype: adj_type(k),
                    });
                }
                Ok(())
            })();
            self.note(r);
        }
        out
    }

    pub fn label_member_ids(&self, l: u32) -> Vec<u64> {
        self.keys_of(LABELS, &l.to_be_bytes(), 4)
    }

    pub fn edges_with_type(&self, etype: &str) -> Vec<u64> {
        match self.strings.lookup(etype) {
            Some(t) => self.keys_of(TYPES, &t.to_be_bytes(), 4),
            None => Vec::new(),
        }
    }

    /// Node ids an index maps `value` to, ascending; None without an index.
    pub fn indexed_lookup(&self, label: &str, key: &str, value: &Value) -> Option<Vec<u64>> {
        let l = self.strings.lookup(label)?;
        let k = self.strings.lookup(key)?;
        let def = *self.indexes.get(&(l, k))?;
        Some(self.note(self.index_scan(def.id, k, value, usize::MAX)))
    }

    fn index_scan(&self, index: u32, key: u32, value: &Value, cap: usize) -> SResult<Vec<u64>> {
        let p = self.pager();
        let (prefix, truncated) = idx_prefix(p, index, value);
        let mut out = Vec::new();
        let mut c = PROPS.seek(p, &prefix)?;
        while let Some((k, _)) = c.next()? {
            if !k.starts_with(&prefix) || out.len() >= cap {
                break;
            }
            if k.len() != prefix.len() + 8 {
                continue;
            }
            let node = keys::get_u64(k, prefix.len());
            if truncated {
                // Several long values share a cut-down key: check this one.
                let same = node_record(p, node)?
                    .and_then(|(_, run)| codec::find_prop(&run, key).ok().flatten())
                    .map(|v| v.total_cmp(value) == std::cmp::Ordering::Equal)
                    .unwrap_or(false);
                if !same {
                    continue;
                }
            }
            out.push(node);
        }
        Ok(out)
    }

    /// How many nodes carry a label. Reads one counter.
    pub fn label_count(&self, label: &str) -> usize {
        match self.strings.lookup(label) {
            Some(l) => self.note(get_count(self.pager(), &cat_key(b'L', l))) as usize,
            None => 0,
        }
    }

    /// Size of one index bucket, counted up to a cap: the planner's
    /// estimate. None without an index.
    pub fn index_count(&self, label: &str, key: &str, value: &Value) -> Option<usize> {
        let l = self.strings.lookup(label)?;
        let k = self.strings.lookup(key)?;
        let def = *self.indexes.get(&(l, k))?;
        Some(
            self.note(self.index_scan(def.id, k, value, COUNT_CAP))
                .len(),
        )
    }

    pub fn has_index(&self, label: &str, key: &str) -> bool {
        match (self.strings.lookup(label), self.strings.lookup(key)) {
            (Some(l), Some(k)) => self.indexes.contains_key(&(l, k)),
            _ => false,
        }
    }

    /// Every index as (label, key, distinct values indexed).
    pub fn indexes(&self) -> Vec<(String, String, usize)> {
        let mut out: Vec<_> = self
            .indexes
            .keys()
            .map(|(l, k)| {
                let distinct = self
                    .note(index_stats(self.pager(), *l, *k))
                    .map(|(_, d, _)| d)
                    .unwrap_or(0);
                (
                    self.strings.name(*l).to_string(),
                    self.strings.name(*k).to_string(),
                    distinct as usize,
                )
            })
            .collect();
        out.sort();
        out
    }

    pub fn node_prop(&self, id: u64, key: &str) -> Option<Value> {
        let k = self.strings.lookup(key)?;
        self.node_shared(id)?.prop(k)
    }

    pub fn edge_prop(&self, id: u64, key: &str) -> Option<Value> {
        let k = self.strings.lookup(key)?;
        self.edge_shared(id)?.prop(k)
    }

    pub fn node_labels(&self, id: u64) -> Vec<String> {
        match self.node(id) {
            Some(n) => n
                .labels()
                .iter()
                .map(|l| self.strings.name(*l).to_string())
                .collect(),
            None => Vec::new(),
        }
    }

    pub fn has_label(&self, id: u64, label: u32) -> bool {
        self.node_shared(id)
            .map(|n| n.has_label(label))
            .unwrap_or(false)
    }

    pub fn node_props(&self, id: u64) -> Vec<(String, Value)> {
        match self.node(id) {
            Some(n) => n
                .props()
                .iter()
                .map(|(k, v)| (self.strings.name(*k).to_string(), v.clone()))
                .collect(),
            None => Vec::new(),
        }
    }

    pub fn edge_props(&self, id: u64) -> Vec<(String, Value)> {
        match self.edge(id) {
            Some(e) => e
                .props()
                .iter()
                .map(|(k, v)| (self.strings.name(*k).to_string(), v.clone()))
                .collect(),
            None => Vec::new(),
        }
    }

    pub fn edge_type_name(&self, id: u64) -> Option<&str> {
        let t = self.edge(id)?.etype;
        Some(self.strings.name(t))
    }

    /// Property keys seen on up to `per` members of each label and each
    /// relationship type, sorted. A sample, not a census: it is for hints
    /// such as autocomplete, and stays cheap on a graph of any size.
    pub fn sample_keys(&self, per: usize) -> (KeySample, KeySample) {
        let names = |ids: BTreeSet<u32>| -> Vec<String> {
            let mut v: Vec<String> = ids
                .into_iter()
                .map(|k| self.strings.name(k).to_string())
                .collect();
            v.sort();
            v
        };
        let node_keys = |ids: Vec<u64>| {
            let mut keys = BTreeSet::new();
            for id in ids {
                if let Some(n) = self.node(id) {
                    keys.extend(n.props().iter().map(|(k, _)| *k));
                }
            }
            keys
        };
        let first = |t: Tree, prefix: &[u8], at: usize| -> Vec<u64> {
            self.note((|| -> SResult<Vec<u64>> {
                let mut out = Vec::new();
                let mut c = t.seek(self.pager(), prefix)?;
                while let Some((k, _)) = c.next()? {
                    if !k.starts_with(prefix) || out.len() >= per {
                        break;
                    }
                    out.push(keys::get_u64(k, at));
                }
                Ok(out)
            })())
        };
        let mut nodes = vec![(String::new(), names(node_keys(self.nodes_from(0, per))))];
        for (l, _) in self.counts(b'L') {
            let ids = first(LABELS, &l.to_be_bytes(), 4);
            nodes.push((self.strings.name(l).to_string(), names(node_keys(ids))));
        }
        let mut edges = Vec::new();
        for (t, _) in self.counts(b'T') {
            let ids = first(TYPES, &t.to_be_bytes(), 4);
            let mut keys = BTreeSet::new();
            for id in ids {
                if let Some(e) = self.edge(id) {
                    keys.extend(e.props().iter().map(|(k, _)| *k));
                }
            }
            edges.push((self.strings.name(t).to_string(), names(keys)));
        }
        nodes.sort();
        edges.sort();
        (nodes, edges)
    }

    /// (id, count) for every label ('L') or type ('T') in the catalog.
    fn counts(&self, tag: u8) -> Vec<(u32, u64)> {
        self.note((|| -> SResult<Vec<(u32, u64)>> {
            let mut out = Vec::new();
            let mut c = CATALOG.seek(self.pager(), &[tag])?;
            while let Some((k, v)) = c.next()? {
                if k[0] != tag {
                    break;
                }
                let n = u64::from_le_bytes(v.load(self.pager())?[..8].try_into().unwrap());
                out.push((keys::get_u32(k, 1), n));
            }
            Ok(out)
        })())
    }

    // ------------------------------------------------------- transactions

    pub fn uncommitted(&self) -> u64 {
        self.uncommitted
    }

    /// Refuse an operation that has to commit on its own while a block
    /// opened with [`Graph::begin`] (or `BEGIN`) is open: it would commit
    /// the block's pending writes before the block's COMMIT, and a block
    /// that then failed would report "nothing was committed" about writes
    /// that are durable. In a transaction opened by assigning `autocommit`
    /// these operations commit what is pending, as they always did.
    pub(crate) fn refuse_in_block(&self, what: &str) -> Result<()> {
        // Run by a procedure while a statement runs on this database, it
        // would make part of that statement durable before it ends.
        if self.statement_depth > 0 {
            return Err(Error::Msg(format!(
                "{what} commits on its own, so it cannot run inside a statement on the \
                 same database: it would make part of that statement durable before the \
                 statement ends; run it on its own, outside any statement"
            )));
        }
        if self.block && !self.autocommit {
            return Err(Error::Msg(format!(
                "{what} commits on its own, so it cannot run inside a transaction block; \
                 end the block with COMMIT or ROLLBACK first"
            )));
        }
        Ok(())
    }

    /// Refuse transaction control while a statement runs on this database
    /// (a procedure calling it on the graph it was called on): it would
    /// commit or undo part of that statement, which is all or nothing.
    pub(crate) fn refuse_inside_statement(&self, what: &str) -> Result<()> {
        if self.statement_depth > 0 {
            return Err(Error::Msg(format!(
                "{what} cannot run inside a statement on the same database: a statement \
                 commits or rolls back as a whole when it ends; a procedure may run \
                 transaction control only on another database"
            )));
        }
        Ok(())
    }

    /// Open a transaction block: autocommit off until [`Graph::commit`] or
    /// [`Graph::rollback`] ends it (as `BEGIN` does for statements). This
    /// is the way to open a transaction: if the engine has to roll a block
    /// back because a write or a write hook failed inside it, the block is
    /// spent ([`Graph::spent`]) and nothing more can go into it or commit
    /// from it. A transaction opened by assigning `autocommit = false`
    /// keeps the older behaviour: the failing call's error says the
    /// transaction was rolled back, and the caller carries on in a new one.
    /// Assigning `autocommit` does not end a block opened here.
    pub fn begin(&mut self) -> Result<()> {
        self.refuse_inside_statement("BEGIN")?;
        if let Some(why) = self.spent() {
            return Err(Error::Msg(why.to_string()));
        }
        self.block = true;
        self.spent = None;
        self.autocommit = false;
        Ok(())
    }

    /// Make the open transaction durable (per the sync mode) and visible as
    /// the committed state. A block opened with [`Graph::begin`] ends here
    /// (autocommit back on); if the engine rolled it back (see
    /// [`Graph::spent`]) nothing is committed and this is an error that
    /// says why.
    pub fn commit(&mut self) -> Result<()> {
        self.refuse_inside_statement("COMMIT")?;
        if self.block {
            self.block = false;
            self.autocommit = true;
            if let Some(why) = self.spent.take() {
                self.rollback_quietly();
                return Err(Error::Msg(format!("nothing was committed: {why}")));
            }
        }
        self.commit_txn()
    }

    /// Commit the open transaction without ending a block: for the engine's
    /// own intermediate commits (imports in slices, autocommit).
    pub(crate) fn commit_txn(&mut self) -> Result<()> {
        if let Err(e) = self.db.commit() {
            self.rollback_quietly();
            return Err(e.into());
        }
        self.uncommitted = 0;
        Ok(())
    }

    /// Abandon everything since the last commit. A block opened with
    /// [`Graph::begin`] ends here, spent or not.
    pub fn rollback(&mut self) -> Result<()> {
        self.refuse_inside_statement("ROLLBACK")?;
        if self.block {
            self.block = false;
            self.autocommit = true;
        }
        self.spent = None;
        self.rollback_txn()
    }

    /// Roll back the open transaction without ending a block.
    pub(crate) fn rollback_txn(&mut self) -> Result<()> {
        self.forget_reads();
        self.hooks = None;
        self.db.rollback()?;
        (self.strings, self.indexes) = load_schema(self.pager())?;
        self.uncommitted = 0;
        Ok(())
    }

    fn rollback_quietly(&mut self) {
        self.forget_reads();
        self.hooks = None;
        let _ = self.db.rollback();
        if let Ok(s) = load_schema(self.pager()) {
            (self.strings, self.indexes) = s;
        }
        self.uncommitted = 0;
    }

    /// Why the caller's open transaction can no longer be committed: the
    /// engine rolled it back when a write or a write hook failed inside it.
    /// Writes, statements and COMMIT are refused with this until the caller
    /// ends the transaction (ROLLBACK, or a COMMIT that reports the error).
    pub fn spent(&self) -> Option<&str> {
        if !self.block || self.autocommit {
            return None;
        }
        self.spent.as_deref()
    }

    /// Put autocommit back after an internal transaction (a statement, an
    /// import, a batch). Back to on, no transaction of the caller's is open,
    /// so none can be spent.
    pub(crate) fn restore_autocommit(&mut self, auto: bool) {
        self.autocommit = auto;
    }

    /// Roll back after a failure, and if the caller had a block open (see
    /// [`Graph::begin`]), mark it spent. The error says what happened,
    /// whatever its kind.
    pub(crate) fn abandon(&mut self, e: Error) -> Error {
        self.rollback_quietly();
        let e = rolled_back(e);
        if self.block {
            self.spent = Some(format!(
                "the open transaction was rolled back by an earlier error ({e}); \
                 end it with ROLLBACK and run its writes again"
            ));
        }
        e
    }

    fn maybe_commit(&mut self) -> Result<()> {
        // Inside a statement nothing commits before it ends, even if a
        // procedure turned `autocommit` back on.
        if self.autocommit && self.statement_depth == 0 {
            self.commit_txn()
        } else {
            Ok(())
        }
    }

    /// Apply and log one op. A failure rolls the whole open transaction
    /// back, so nothing is left half-done.
    fn exec(&mut self, op: Op) -> Result<()> {
        self.exec_changed(op).map(|_| ())
    }

    /// [`Graph::exec`], saying whether the op changed anything. An op that
    /// changed nothing is not logged, so it moves neither the log nor the
    /// revision ([`Graph::revision`]); replaying the log without it gives
    /// the same state, since it did nothing.
    fn exec_changed(&mut self, op: Op) -> Result<bool> {
        if let Some(why) = self.spent() {
            return Err(Error::Msg(why.to_string()));
        }
        if self.in_hook > 0
            && !matches!(
                op,
                Op::ExtWrite { .. }
                    | Op::ExtensionAdd { .. }
                    | Op::ExtensionDel { .. }
                    | Op::IndexAdd { .. }
                    | Op::IndexDel { .. }
                    | Op::Counters { .. }
            )
        {
            return Err(Error::Msg(
                "a write hook may write only extension keyspaces (Graph::ext_write); \
                 it may not write a node, an edge, a label or a property, nor clear the graph"
                    .into(),
            ));
        }
        // Checked before anything is logged, so a refused value leaves the
        // transaction exactly as it was. Every value written passes here
        // (statements, the API, imports; recovery replays only what once
        // did), which is what keeps a too-deep list out of the log and the
        // pages.
        let values: &[(String, Value)] = match &op {
            Op::NodeAdd { props, .. } | Op::EdgeAdd { props, .. } => props,
            Op::NodeSet { value, .. } | Op::EdgeSet { value, .. } => {
                crate::value::check_depth(value).map_err(Error::Msg)?;
                &[]
            }
            _ => &[],
        };
        for (_, v) in values {
            crate::value::check_depth(v).map_err(Error::Msg)?;
        }
        self.forget_reads();
        let mut sch = Schema {
            strings: &mut self.strings,
            indexes: &mut self.indexes,
            interned: false,
        };
        // Applied first, logged after: a failure of either rolls the
        // transaction back, pages and log together, so the order is free.
        let r = apply(self.db.pager(), &mut sch, &op)
            .map(|changed| changed || sch.interned)
            .and_then(|changed| {
                if changed {
                    self.db.log(&op_record(&op))?;
                }
                Ok(changed)
            });
        let changed = match r {
            Ok(c) => c,
            Err(e) => return Err(self.abandon(e.into())),
        };
        self.uncommitted += 1;
        self.maybe_commit()?;
        Ok(changed)
    }

    fn node_exists(&self, id: u64) -> bool {
        self.note(NODES.contains(self.pager(), &node_key(id)))
    }

    fn edge_exists(&self, id: u64) -> bool {
        self.note(EDGES.contains(self.pager(), &node_key(id)))
    }

    // ---------------------------------------------------------- bulk load

    /// Build a new database at `path` from a stream of nodes and edges, far
    /// faster than inserting them one by one: nodes and edges arrive in id
    /// order and go straight into bottom-up tree builders; adjacency, label,
    /// type and index entries go through external sorts (spilling to
    /// `<db>-tmp/` in `work_mem`-sized runs) and are built the same way.
    /// Memory stays near `cache_size + work_mem` at any size.
    ///
    /// `path` must not exist. The load bypasses the write-ahead log: if it
    /// is interrupted, delete the file and run it again.
    pub fn bulk_load(
        path: &Path,
        src: &dyn crate::legacy::image::ImageSource,
        opts: OpenOptions,
        work_mem: usize,
    ) -> Result<Graph> {
        use crate::storage::btree::Builder;
        use crate::storage::extsort::Sorter;
        if std::fs::metadata(path)
            .map(|m| m.len() > 0)
            .unwrap_or(false)
        {
            return Err(Error::Msg(format!("{} already exists", path.display())));
        }
        let mut g = Graph::open_opts(path, opts)?;
        let tmp = {
            let mut t = path.as_os_str().to_os_string();
            t.push("-tmp");
            std::path::PathBuf::from(t)
        };
        let io = |e: std::io::Error| Error::Io(e);
        let r = (|| -> Result<()> {
            let p = g.db.pager();
            // Strings and index definitions.
            let strings = src.strings();
            for (i, s) in strings.iter().enumerate() {
                CATALOG.put(p, &cat_key(b'S', i as u32), s.as_bytes())?;
            }
            let defs = src.indexes();
            let per = (work_mem / 4).max(1 << 20);
            let mut labels_s = Sorter::new(&tmp, "labels", per).map_err(io)?;
            let mut types_s = Sorter::new(&tmp, "types", per).map_err(io)?;
            let mut adj_s = Sorter::new(&tmp, "adj", per).map_err(io)?;
            let mut props_s = Sorter::new(&tmp, "props", per).map_err(io)?;
            let mut label_counts: HashMap<u32, u64> = HashMap::new();
            let mut type_counts: HashMap<u32, u64> = HashMap::new();
            let mut err: Option<Error> = None;
            let (mut n, mut m, mut max_node, mut max_edge) = (0u64, 0u64, 0u64, 0u64);

            // Nodes.
            let mut b = Builder::new(p, NODES, 100);
            src.nodes(&mut |id, labels, props| {
                if err.is_some() {
                    return;
                }
                let r = (|| -> Result<()> {
                    check_props(props)?;
                    let mut ls = labels.to_vec();
                    dedup(&mut ls);
                    b.push(&node_key(id), &encode_node(&ls, props))?;
                    for l in &ls {
                        labels_s.push(&pair_key(*l, id), &[]).map_err(io)?;
                        *label_counts.entry(*l).or_default() += 1;
                    }
                    for (i, (l, k)) in defs.iter().enumerate() {
                        if !ls.contains(l) {
                            continue;
                        }
                        if let Some(v) = get_prop(props, *k) {
                            let (mut key, truncated) = idx_prefix(p, i as u32, v);
                            key.extend_from_slice(&id.to_be_bytes());
                            let mut val = vec![truncated as u8];
                            if truncated {
                                keys::put_value(&mut val, v);
                            }
                            props_s.push(&key, &val).map_err(io)?;
                        }
                    }
                    n += 1;
                    max_node = max_node.max(id);
                    if n % 1_000_000 == 0 {
                        p.commit();
                    }
                    Ok(())
                })();
                if let Err(e) = r {
                    err = Some(e);
                }
            })
            .map_err(io)?;
            if let Some(e) = err.take() {
                return Err(e);
            }
            b.finish()?;
            p.commit();

            // Edges.
            let mut b = Builder::new(p, EDGES, 100);
            src.edges(&mut |id, from, to, t, props| {
                if err.is_some() {
                    return;
                }
                let r = (|| -> Result<()> {
                    check_props(props)?;
                    b.push(&node_key(id), &encode_edge(from, to, t, props))?;
                    adj_s
                        .push(&adj_key(from, OUT, t, id), &adj_val(to))
                        .map_err(io)?;
                    adj_s
                        .push(&adj_key(to, IN, t, id), &adj_val(from))
                        .map_err(io)?;
                    types_s.push(&pair_key(t, id), &[]).map_err(io)?;
                    *type_counts.entry(t).or_default() += 1;
                    m += 1;
                    max_edge = max_edge.max(id);
                    if m % 1_000_000 == 0 {
                        p.commit();
                    }
                    Ok(())
                })();
                if let Err(e) = r {
                    err = Some(e);
                }
            })
            .map_err(io)?;
            if let Some(e) = err.take() {
                return Err(e);
            }
            b.finish()?;
            p.commit();

            // Sorted trees.
            for (sorter, tree) in [(adj_s, ADJ), (labels_s, LABELS), (types_s, TYPES)] {
                let mut it = sorter.finish().map_err(io)?;
                let mut b = Builder::new(p, tree, 100);
                let mut k = 0u64;
                while let Some((key, val)) = it.next().map_err(io)? {
                    b.push(&key, &val)?;
                    k += 1;
                    if k % 1_000_000 == 0 {
                        p.commit();
                    }
                }
                b.finish()?;
                p.commit();
            }
            // Property indexes, counting distinct values per index on the
            // way (entries arrive grouped by index, then value).
            let mut stats: Vec<(u64, u64)> = vec![(0, 0); defs.len()];
            {
                let mut it = props_s.finish().map_err(io)?;
                let mut b = Builder::new(p, PROPS, 100);
                let mut last: Option<(u32, Vec<u8>)> = None;
                let mut k = 0u64;
                while let Some((key, val)) = it.next().map_err(io)? {
                    let index = keys::get_u32(&key, 0);
                    // The value's identity: its full encoding.
                    let ident = if val.first() == Some(&1) {
                        val[1..].to_vec()
                    } else {
                        key[4..key.len() - 8].to_vec()
                    };
                    let st = &mut stats[index as usize];
                    st.1 += 1;
                    if last
                        .as_ref()
                        .map(|(i, v)| *i != index || *v != ident)
                        .unwrap_or(true)
                    {
                        st.0 += 1;
                    }
                    last = Some((index, ident));
                    b.push(&key, &val[..1])?;
                    k += 1;
                    if k % 1_000_000 == 0 {
                        p.commit();
                    }
                }
                b.finish()?;
            }
            for (i, (l, k)) in defs.iter().enumerate() {
                put_index_stats(p, *l, *k, i as u32, stats[i].0, stats[i].1)?;
            }
            for (l, c) in &label_counts {
                CATALOG.put(p, &cat_key(b'L', *l), &c.to_le_bytes())?;
            }
            for (t, c) in &type_counts {
                CATALOG.put(p, &cat_key(b'T', *t), &c.to_le_bytes())?;
            }
            let (next_node, next_edge) = src.next_ids();
            p.set_meta(M_NEXT_NODE, next_node.max(max_node + 1));
            p.set_meta(M_NEXT_EDGE, next_edge.max(max_edge + 1));
            p.set_meta(M_NODES, n);
            p.set_meta(M_EDGES, m);
            p.set_meta(M_NEXT_INDEX, defs.len() as u64);
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&tmp);
        r?;
        // The load went around the log. Its pages are made durable first;
        // then one record of what it set (the id counters, which replay
        // leaves as they are) moves the log, and the revision with it, past
        // the empty database the file began as, and a second checkpoint
        // folds that record in. A crash between the two reopens the loaded
        // pages at revision 0, as a load did before revisions; never the
        // empty file past 0.
        g.db.commit()?;
        g.db.checkpoint()?;
        let (next_node, next_edge) = (
            g.db.pager().meta(M_NEXT_NODE),
            g.db.pager().meta(M_NEXT_EDGE),
        );
        g.db.log(&op_record(&Op::Counters {
            next_node,
            next_edge,
        }))?;
        g.db.commit()?;
        g.db.checkpoint()?;
        (g.strings, g.indexes) = load_schema(g.db.pager())?;
        Ok(g)
    }

    // ---------------------------------------------------------- mutations

    /// Apply one logged operation with its explicit ids: for loaders and
    /// migrations that must reproduce ids exactly. Write hooks run as they
    /// do for the matching API call.
    #[doc(hidden)]
    pub fn apply_op(&mut self, op: Op) -> Result<()> {
        match op {
            Op::NodeAdd { id, .. }
            | Op::NodeSet { id, .. }
            | Op::NodeUnset { id, .. }
            | Op::LabelAdd { id, .. }
            | Op::LabelDel { id, .. } => self.exec_node(id, op),
            Op::NodeDel { id } => self.delete_node(id).map(|_| ()),
            Op::EdgeAdd { id, .. }
            | Op::EdgeDel { id }
            | Op::EdgeSet { id, .. }
            | Op::EdgeUnset { id, .. } => self.exec_edge(id, op),
            Op::Clear => self.clear(),
            Op::ExtensionAdd { name, version } => self.add_extension(&name, &version),
            Op::ExtensionDel { name } => self.drop_extension(&name),
            op @ Op::ExtWrite { .. } => {
                // Which keys are configuration is not known here.
                self.hooks = None;
                self.exec(op)
            }
            op @ (Op::IndexAdd { .. } | Op::IndexDel { .. } | Op::Counters { .. }) => self.exec(op),
        }
    }

    pub fn add_node(&mut self, labels: &[String], props: Vec<(String, Value)>) -> Result<u64> {
        let id = self.pager().meta(M_NEXT_NODE);
        self.exec_node(
            id,
            Op::NodeAdd {
                id,
                labels: labels.to_vec(),
                props,
            },
        )?;
        Ok(id)
    }

    pub fn add_edge(
        &mut self,
        from: u64,
        to: u64,
        etype: &str,
        props: Vec<(String, Value)>,
    ) -> Result<u64> {
        if !self.node_exists(from) {
            return Err(Error::Msg(format!("no node {}", from)));
        }
        if !self.node_exists(to) {
            return Err(Error::Msg(format!("no node {}", to)));
        }
        let id = self.pager().meta(M_NEXT_EDGE);
        self.exec_edge(
            id,
            Op::EdgeAdd {
                id,
                from,
                to,
                etype: etype.to_string(),
                props,
            },
        )?;
        Ok(id)
    }

    /// Delete a node and every edge it has. Extensions that follow edge
    /// writes hear about each edge, then the node.
    pub fn delete_node(&mut self, id: u64) -> Result<bool> {
        if !self.node_exists(id) {
            return Ok(false);
        }
        if self.write_hooks().edge.is_empty() {
            self.exec_node(id, Op::NodeDel { id })?;
        } else {
            self.unit(|g| {
                g.detach(id)?;
                g.exec_node(id, Op::NodeDel { id })
            })?;
        }
        Ok(true)
    }

    /// Delete a node's edges one at a time through the hooked path, a
    /// batch at a time: never modify the adjacency tree while walking it.
    fn detach(&mut self, id: u64) -> Result<()> {
        loop {
            let mut batch = Vec::new();
            self.for_each_adj_while(id, Dir::Both, None, |a| {
                // A self-loop is listed twice; an entry whose edge is gone
                // is left for the node's own delete to remove.
                if (a.other != id || !batch.contains(&a.edge)) && self.edge_exists(a.edge) {
                    batch.push(a.edge);
                }
                batch.len() < BATCH
            });
            if batch.is_empty() {
                return Ok(());
            }
            for e in batch {
                self.exec_edge(e, Op::EdgeDel { id: e })?;
            }
        }
    }

    pub fn delete_edge(&mut self, id: u64) -> Result<bool> {
        if !self.edge_exists(id) {
            return Ok(false);
        }
        self.exec_edge(id, Op::EdgeDel { id })?;
        Ok(true)
    }

    pub fn set_node_prop(&mut self, id: u64, key: &str, value: Value) -> Result<()> {
        if !self.node_exists(id) {
            return Err(Error::Msg(format!("no node {}", id)));
        }
        self.exec_node(
            id,
            Op::NodeSet {
                id,
                key: key.to_string(),
                value,
            },
        )
    }

    pub fn unset_node_prop(&mut self, id: u64, key: &str) -> Result<()> {
        self.exec_node(
            id,
            Op::NodeUnset {
                id,
                key: key.to_string(),
            },
        )
    }

    pub fn set_edge_prop(&mut self, id: u64, key: &str, value: Value) -> Result<()> {
        if !self.edge_exists(id) {
            return Err(Error::Msg(format!("no edge {}", id)));
        }
        self.exec_edge(
            id,
            Op::EdgeSet {
                id,
                key: key.to_string(),
                value,
            },
        )
    }

    pub fn unset_edge_prop(&mut self, id: u64, key: &str) -> Result<()> {
        self.exec_edge(
            id,
            Op::EdgeUnset {
                id,
                key: key.to_string(),
            },
        )
    }

    pub fn add_label(&mut self, id: u64, label: &str) -> Result<()> {
        if !self.node_exists(id) {
            return Err(Error::Msg(format!("no node {}", id)));
        }
        self.exec_node(
            id,
            Op::LabelAdd {
                id,
                label: label.to_string(),
            },
        )
    }

    pub fn remove_label(&mut self, id: u64, label: &str) -> Result<()> {
        self.exec_node(
            id,
            Op::LabelDel {
                id,
                label: label.to_string(),
            },
        )
    }

    pub fn create_index(&mut self, label: &str, key: &str) -> Result<()> {
        self.exec(Op::IndexAdd {
            label: label.to_string(),
            key: key.to_string(),
        })
    }

    pub fn drop_index(&mut self, label: &str, key: &str) -> Result<()> {
        self.exec(Op::IndexDel {
            label: label.to_string(),
            key: key.to_string(),
        })
    }

    /// Record that this database uses an extension (`CREATE EXTENSION`).
    /// Logged like any write, so it survives recovery and replicates.
    pub fn add_extension(&mut self, name: &str, version: &str) -> Result<()> {
        self.hooks = None;
        self.exec(Op::ExtensionAdd {
            name: name.to_string(),
            version: version.to_string(),
        })
    }

    /// Uninstall, deleting everything the extension kept in its keyspace.
    pub fn drop_extension(&mut self, name: &str) -> Result<()> {
        self.hooks = None;
        self.exec(Op::ExtensionDel {
            name: name.to_string(),
        })
    }

    fn ext_full_key(ns: &str, key: &[u8]) -> Vec<u8> {
        let mut k = Vec::with_capacity(ns.len() + 1 + key.len());
        k.extend_from_slice(ns.as_bytes());
        k.push(0);
        k.extend_from_slice(key);
        k
    }

    /// One value from extension `ns`'s keyspace. Sees the open transaction.
    pub fn ext_get(&self, ns: &str, key: &[u8]) -> Option<Vec<u8>> {
        self.note(EXT.get(self.pager(), &Self::ext_full_key(ns, key)))
    }

    /// [`Graph::ext_get`] in the committed state: the value as the last
    /// commit left it, not seeing the open transaction's writes. Outside a
    /// transaction the two are the same. For an answer that hands a caller
    /// a position (a revision it is complete up to), which must not
    /// depend on writes a rollback can take back.
    pub fn ext_get_committed(&self, ns: &str, key: &[u8]) -> Option<Vec<u8>> {
        let p = self.pager();
        self.note(EXT.get_at(p, EXT.committed_root(p), &Self::ext_full_key(ns, key)))
    }

    /// Keys of extension `ns` starting with `prefix`, in order, until `f`
    /// returns false. Keys are passed without the namespace.
    pub fn ext_scan(&self, ns: &str, prefix: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> bool) {
        self.ext_scan_after(ns, prefix, None, f)
    }

    /// [`Graph::ext_scan`], starting after the key `after` instead of at
    /// the start of the prefix: work over a keyspace can then be done in
    /// slices, each continuing where the last one stopped.
    pub fn ext_scan_after(
        &self,
        ns: &str,
        prefix: &[u8],
        after: Option<&[u8]>,
        f: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) {
        self.ext_scan_in(ns, prefix, after, false, f)
    }

    /// [`Graph::ext_scan_after`] in the committed state (see
    /// [`Graph::ext_get_committed`]).
    pub fn ext_scan_after_committed(
        &self,
        ns: &str,
        prefix: &[u8],
        after: Option<&[u8]>,
        f: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) {
        self.ext_scan_in(ns, prefix, after, true, f)
    }

    fn ext_scan_in(
        &self,
        ns: &str,
        prefix: &[u8],
        after: Option<&[u8]>,
        committed: bool,
        f: &mut dyn FnMut(&[u8], &[u8]) -> bool,
    ) {
        let full = Self::ext_full_key(ns, prefix);
        let from = match after {
            // The least key greater than `a` is `a` followed by a zero.
            Some(a) if a >= prefix => {
                let mut k = Self::ext_full_key(ns, a);
                k.push(0);
                k
            }
            _ => full.clone(),
        };
        let skip = ns.len() + 1;
        self.note((|| -> SResult<()> {
            let p = self.pager();
            let root = if committed {
                EXT.committed_root(p)
            } else {
                EXT.root(p)
            };
            let mut c = EXT.seek_at(p, root, &from)?;
            while let Some((k, v)) = c.next()? {
                if !k.starts_with(&full) {
                    break;
                }
                let v = v.load(p)?;
                if !f(&k[skip..], &v) {
                    break;
                }
            }
            Ok(())
        })())
    }

    /// Write to extension `ns`'s keyspace: deletes, then puts, as one
    /// logged record, so it commits, rolls back, recovers and replicates
    /// with the transaction it is part of. Keys starting with `!` are
    /// configuration and survive CLEAR; everything else counts as derived
    /// from the data and is wiped with it.
    pub fn ext_write(
        &mut self,
        ns: &str,
        puts: Vec<(Vec<u8>, Vec<u8>)>,
        dels: Vec<Vec<u8>>,
    ) -> Result<()> {
        if puts.is_empty() && dels.is_empty() {
            return Ok(());
        }
        let config = puts
            .iter()
            .map(|(k, _)| k)
            .chain(dels.iter())
            .any(|k| k.first() == Some(&b'!'));
        if config {
            self.hooks = None;
        }
        self.exec(Op::ExtWrite {
            puts: puts
                .into_iter()
                .map(|(k, v)| (Self::ext_full_key(ns, &k), v))
                .collect(),
            dels: dels
                .into_iter()
                .map(|k| Self::ext_full_key(ns, &k))
                .collect(),
        })
    }

    fn write_hooks(&mut self) -> &Hooks {
        if self.hooks.is_none() {
            let mut hooks = Hooks::default();
            for (name, _) in self.extensions() {
                if let Some(e) = crate::ext::find(&name) {
                    let (n, ed) = (e.wants_writes(self), e.wants_edge_writes(self));
                    if n {
                        hooks.node.push(e.clone());
                    }
                    if ed {
                        hooks.edge.push(e.clone());
                    }
                    if n || ed {
                        hooks.any.push(e);
                    }
                }
            }
            self.hooks = Some(hooks);
        }
        self.hooks.get_or_insert_with(Hooks::default)
    }

    /// Several writes, and the hooks that follow them, as one unit: with
    /// autocommit on they commit together, and a failure takes all of them
    /// back. Inside the caller's transaction a failure after something was
    /// written rolls that whole transaction back and says so: undoing only
    /// this unit is not possible, and a write must never become durable
    /// without the hook writes that belong with it.
    fn unit(&mut self, f: impl FnOnce(&mut Graph) -> Result<()>) -> Result<()> {
        let auto = self.autocommit;
        let start = self.uncommitted;
        self.autocommit = false;
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self)));
        self.autocommit = auto;
        let r = match r {
            Ok(r) => r,
            // A hook panicked: take its unit back, as for an error, before
            // the panic goes on to whoever catches it.
            Err(panic) => {
                if auto {
                    self.rollback_quietly();
                } else if self.uncommitted > start {
                    let _ = self.abandon(Error::Msg("a write hook panicked".into()));
                }
                std::panic::resume_unwind(panic)
            }
        };
        match r {
            Ok(()) => self.maybe_commit(),
            Err(e) if auto => {
                self.rollback_quietly();
                Err(e)
            }
            Err(e) if self.uncommitted > start => Err(self.abandon(e)),
            // Nothing was written (a refused value, or a failure that
            // already rolled the transaction back): the transaction is as
            // the caller left it.
            Err(e) => Err(e),
        }
    }

    fn node_image(&self, id: u64) -> Option<crate::ext::NodeImage> {
        self.node(id)?;
        Some(crate::ext::NodeImage {
            labels: self.node_labels(id),
            props: self.node_props(id),
        })
    }

    /// A node write, and the extension hooks that follow it, as one unit:
    /// with autocommit on they commit together, and a failing hook takes
    /// the write back with it.
    fn exec_node(&mut self, id: u64, op: Op) -> Result<()> {
        if self.write_hooks().node.is_empty() {
            return self.exec(op);
        }
        let hooks = self.write_hooks().node.clone();
        let before = self.node_image(id);
        self.unit(|g| {
            // A write that changed nothing has nothing to tell the hooks.
            if !g.exec_changed(op)? {
                return Ok(());
            }
            let after = g.node_image(id);
            // A replayed op on a node that does not exist (it may still
            // have logged a newly seen name) has nothing to report.
            if before.is_none() && after.is_none() {
                return Ok(());
            }
            g.in_hooks(|g| {
                for h in &hooks {
                    h.on_node_write(g, id, before.as_ref(), after.as_ref())?;
                }
                Ok(())
            })
        })
    }

    fn edge_image(&self, id: u64) -> Option<crate::ext::EdgeImage> {
        let e = self.edge(id)?;
        Some(crate::ext::EdgeImage {
            from: e.from,
            to: e.to,
            etype: self.strings.name(e.etype).to_string(),
            props: self.edge_props(id),
        })
    }

    /// An edge write and the hooks that follow it, as [`exec_node`] does
    /// for nodes. A write that touched no edge at all (absent before and
    /// after) calls nothing.
    fn exec_edge(&mut self, id: u64, op: Op) -> Result<()> {
        if self.write_hooks().edge.is_empty() {
            return self.exec(op);
        }
        let hooks = self.write_hooks().edge.clone();
        let before = self.edge_image(id);
        self.unit(|g| {
            // A write that changed nothing is not logged, does not move the
            // revision, and has nothing to tell the hooks.
            if !g.exec_changed(op)? {
                return Ok(());
            }
            let after = g.edge_image(id);
            if before.is_none() && after.is_none() {
                return Ok(());
            }
            g.in_hooks(|g| {
                for h in &hooks {
                    h.on_edge_write(g, id, before.as_ref(), after.as_ref())?;
                }
                Ok(())
            })
        })
    }

    /// The installed version of an extension, if this database has it.
    pub fn extension_version(&self, name: &str) -> Option<String> {
        self.note((|| -> SResult<Option<String>> {
            Ok(CATALOG
                .get(self.pager(), &ext_key(name))?
                .map(|v| String::from_utf8_lossy(&v).into_owned()))
        })())
    }

    /// Every installed extension as (name, version), by name.
    pub fn extensions(&self) -> Vec<(String, String)> {
        self.note((|| -> SResult<Vec<(String, String)>> {
            let mut out = Vec::new();
            let mut c = CATALOG.seek(self.pager(), b"X")?;
            while let Some((k, v)) = c.next()? {
                if k[0] != b'X' {
                    break;
                }
                let v = v.load(self.pager())?;
                out.push((
                    String::from_utf8_lossy(&k[1..]).into_owned(),
                    String::from_utf8_lossy(&v).into_owned(),
                ));
            }
            Ok(out)
        })())
    }

    /// Delete every node and edge, keeping index definitions and installed
    /// extensions. Extensions that follow writes are told with one
    /// [`on_bulk_write`](crate::ext::Extension::on_bulk_write).
    pub fn clear(&mut self) -> Result<()> {
        if self.write_hooks().any.is_empty() {
            return self.exec(Op::Clear);
        }
        let hooks = self.write_hooks().any.clone();
        // CLEAR always counts as a change, on an empty graph too: it resets
        // the id counters and wipes derived data. It is logged, moves the
        // revision and is reported.
        self.unit(|g| {
            g.exec(Op::Clear)?;
            g.in_hooks(|g| {
                for h in &hooks {
                    h.on_bulk_write(g, crate::ext::BulkWrite::Clear)?;
                }
                Ok(())
            })
        })
    }

    /// Run write hooks: while they run, only extension keyspaces may be
    /// written, so a hook can never set off hooks again.
    /// The count is restored on every way out, a panic included, so a
    /// handle whose embedder catches panics stays writable.
    fn in_hooks(&mut self, f: impl FnOnce(&mut Graph) -> Result<()>) -> Result<()> {
        self.in_hook += 1;
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self)));
        self.in_hook -= 1;
        match r {
            Ok(r) => r,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }

    /// Reclaim space: folds the log into the pages. (Pages freed by deletes
    /// are reused by later writes; the file does not shrink.) It commits
    /// what is pending, so it is refused inside a [`Graph::begin`] block.
    pub fn compact(&mut self) -> Result<u64> {
        self.refuse_in_block("COMPACT")?;
        let before = self.file_len();
        self.commit_txn()?;
        self.db.checkpoint()?;
        Ok(before)
    }

    // -------------------------------------------------------------- stats

    pub fn stats(&self) -> Stats {
        let name = |x: u32| self.strings.name(x).to_string();
        let mut labels: Vec<(String, usize)> = self
            .counts(b'L')
            .into_iter()
            .filter(|(_, n)| *n > 0)
            .map(|(l, n)| (name(l), n as usize))
            .collect();
        let mut edge_types: Vec<(String, usize)> = self
            .counts(b'T')
            .into_iter()
            .filter(|(_, n)| *n > 0)
            .map(|(t, n)| (name(t), n as usize))
            .collect();
        labels.sort();
        edge_types.sort();
        let ps = self.pager().stats();
        Stats {
            nodes: self.node_count(),
            edges: self.edge_count(),
            labels,
            edge_types,
            interned: self.strings.len(),
            file_bytes: self.file_len(),
            indexes: self.indexes(),
            memory: self.pager().memory_usage(),
            cache_pages: ps.resident_pages,
            hot_capacity: ps.hot_capacity,
            hot_pages: ps.hot_pages,
            hot_hits: ps.hot_hits,
            promotions: ps.promotions,
            demotions: ps.demotions,
            prewarmed: ps.prewarmed,
            page_size: self.pager().page_size() as u64,
            log_bytes: self.db.log_since_checkpoint(),
            revision: self.revision(),
            generation: self.generation(),
            integrity_error: None,
        }
    }

    // ---------------------------------------------------------------- csr

    /// Flatten into compressed sparse row form for the in-memory algorithm
    /// tier. Holds the whole projection in RAM.
    ///
    /// Each node and edge read counts a step against the running
    /// statement's budget ([`crate::meter`]); once it is spent the build
    /// stops and the projection is empty, for a statement that is failing
    /// anyway.
    pub fn csr(&self, dir: Dir, etype: Option<u32>, weight: Option<&str>) -> Csr {
        let empty = || Csr {
            ids: Vec::new(),
            pos: id_map(),
            off: vec![0],
            adj: Vec::new(),
            eids: Vec::new(),
            weights: Vec::new(),
        };
        let mut ids = Vec::new();
        let mut from = 0u64;
        loop {
            let page = self.nodes_from(from, 4096);
            let Some(&last) = page.last() else { break };
            if crate::meter::spent(page.len() as u64) {
                return empty();
            }
            ids.extend_from_slice(&page);
            from = last + 1;
        }
        let scan = crate::meter::SCAN;
        let mut pos: IdMap<u32> = id_map();
        pos.reserve(ids.len());
        for (i, id) in ids.iter().enumerate() {
            if i % scan == scan - 1 && crate::meter::poll() {
                return empty();
            }
            pos.insert(*id, i as u32);
        }
        let wkey = weight.and_then(|w| self.strings.lookup(w));
        let mut off = Vec::with_capacity(ids.len() + 1);
        let mut adj: Vec<u32> = Vec::new();
        let mut eids: Vec<u64> = Vec::new();
        let mut w: Vec<f64> = Vec::new();
        off.push(0u32);
        // The edges read here are not steps (the paged view reads none,
        // and the same call must take the same steps on both tiers), but
        // the meter is looked at every `SCAN` of them, hubs included.
        let mut read = 0usize;
        let mut stopped = false;
        for id in &ids {
            self.for_each_adj_while(*id, dir, etype, |a| {
                read += 1;
                if read % scan == 0 && crate::meter::poll() {
                    stopped = true;
                    return false;
                }
                let Some(p) = pos.get(&a.other) else {
                    return true;
                };
                adj.push(*p);
                eids.push(a.edge);
                w.push(match wkey {
                    Some(k) => self
                        .edge(a.edge)
                        .and_then(|e| e.prop(k))
                        .and_then(|v| v.as_f64())
                        .unwrap_or(1.0),
                    None => 1.0,
                });
                true
            });
            if stopped {
                return empty();
            }
            off.push(adj.len() as u32);
        }
        Csr {
            ids,
            pos,
            off,
            adj,
            eids,
            weights: w,
        }
    }

    /// Memory an algorithm may hold right now before it spills: `work_mem`
    /// for a file; for `:memory:`, the headroom under `max_memory`, never
    /// more than `work_mem`.
    pub fn algorithm_memory(&self) -> u64 {
        match self.pager().memory_usage() {
            Some((used, max)) => max.saturating_sub(used).min(self.work_mem),
            None => self.work_mem,
        }
    }

    /// Act on a replicator's pin now (keep unshipped log, start or end a
    /// hold for a base snapshot) instead of at the next commit. For a
    /// writer that may sit idle; does nothing inside a transaction.
    ///
    /// Every call reads the pin; a commit looks at most once a second, so
    /// that a busy writer does not read a file per transaction. A base asked
    /// of an idle writer is taken at the first call after the request: call
    /// this as often as a base should be quick to come.
    pub fn poll_replication(&mut self) -> Result<()> {
        if self.uncommitted > 0 {
            return Ok(());
        }
        Ok(self.db.poll_pin(true)?)
    }

    // ------------------------------------------------- memory replication

    /// Give a `:memory:` graph a log, so it can be replicated: from now on
    /// everything it commits is logged as a file logs it ([`MemLog`]), and
    /// kept until a replicator lets go of it ([`Graph::release_log`]) — up
    /// to `cap` bytes of committed log (`storage::log::DEFAULT_LOG_CAP` is
    /// the usual), past which it is dropped and the replicator takes a new
    /// base instead. The graph gets a generation if it has none. Only
    /// between transactions; a graph that already has a log keeps it as it
    /// is.
    pub fn enable_log(&mut self, cap: u64) -> Result<()> {
        if self.is_persistent() {
            return Err(Error::Msg(
                "a file database keeps its log on disk; replicate it with glider-stream".into(),
            ));
        }
        if self.uncommitted > 0 || self.pager().in_txn() {
            return Err(Error::Msg(
                "the log can only be enabled between transactions".into(),
            ));
        }
        Ok(self.db.enable_log(cap)?)
    }

    /// Which committed state of its lineage ([`Graph::generation`]) the
    /// graph is in: a number that grows with every committed transaction
    /// that changed something and with nothing else — not with an empty or
    /// rolled-back transaction, a write that changed nothing, a checkpoint,
    /// a reopen or a read. It is the committed position of the write-ahead
    /// log, so it is durable with the log, recovered with it, and the same
    /// on a replica restored to the same point. A memory graph without a
    /// log counts what a log would have written, and lives only as long as
    /// the graph does. Cheap: no I/O. See docs/DERIVED.md, "Revision".
    pub fn revision(&self) -> u64 {
        self.db.revision()
    }

    /// Where the log ends, counting the open transaction's records:
    /// [`Graph::revision`] when nothing is pending, and past it while a
    /// transaction has logged something. Each logged operation adds its
    /// record (`store::Op::encode_record`) and a frame of
    /// `storage::log::FRAME_BYTES`, and a commit adds one more frame, so
    /// derived data can say which revision its own write will commit at.
    pub fn log_end(&self) -> u64 {
        self.db.log_end()
    }

    /// A digest of the open transaction's logged records (a constant when
    /// nothing is pending): with [`Graph::revision`] and
    /// [`Graph::generation`] it tells one state of the open view from
    /// another without a position a rollback hands out again. Equal for
    /// equal pending writes over one committed state. Not a position, and
    /// not durable.
    pub fn pending_digest(&self) -> u64 {
        self.db.pending_digest()
    }

    /// The graph's lineage: the generation its replicas are filed under. A
    /// memory graph has one once it has a log; until then it is zeros.
    pub fn generation(&self) -> [u8; 16] {
        self.pager().generation()
    }

    /// Where a memory graph's log starts — below it, log has been let go of
    /// or dropped — and how far it is committed. None without a log in
    /// memory.
    pub fn log_span(&self) -> Option<(u64, u64)> {
        self.db.mem_log().map(|m| (m.start(), m.committed_lsn()))
    }

    /// How far committed log reaches from `from`, or [`Committed::Gone`]
    /// when the memory log does not hold `from` as a commit — the answer
    /// that calls for a new base, as `storage::log::committed_end` gives it
    /// for a file.
    pub fn log_committed_end(&self, from: u64) -> Result<Committed> {
        Ok(self.mem_log()?.committed_end(from))
    }

    /// The memory log's bytes `[from, to)`. Both ends must be commits it
    /// holds, so the bytes are whole transactions: a segment, as shipped.
    pub fn log_range(&self, from: u64, to: u64) -> Result<Vec<u8>> {
        let m = self.mem_log()?;
        let held = m.committed_lsn() - m.start();
        let mut out = Vec::with_capacity(to.saturating_sub(from).min(held) as usize);
        m.copy_range(from, to, &mut out)?;
        Ok(out)
    }

    /// Everything below `below` is shipped: the memory log lets go of it,
    /// up to the last commit at or before it.
    pub fn release_log(&mut self, below: u64) {
        self.db.release_log(below);
    }

    /// The committed state of a memory graph with a log, for a base: taken
    /// in the time it takes to copy the page table, leaving out whatever
    /// the open transaction has done, and written out
    /// ([`Snapshot::write_image`]) once the caller has let go of the graph.
    pub fn snapshot(&self) -> Result<Snapshot> {
        if self.is_persistent() {
            return Err(Error::Msg(
                "a file database's base is copied under a hold; replicate it with glider-stream"
                    .into(),
            ));
        }
        Ok(self.db.snapshot()?)
    }

    fn mem_log(&self) -> Result<&MemLog> {
        self.db.mem_log().ok_or_else(|| {
            Error::Msg("this graph keeps no log in memory (see Graph::enable_log)".into())
        })
    }

    /// A new generation for a memory graph with a log, its log carrying on
    /// at the same positions: for `stream::memory`, when the replica it
    /// ships to holds this lineage past where the graph is.
    pub(crate) fn new_lineage(&mut self) -> Result<[u8; 16]> {
        Ok(self.db.new_lineage()?)
    }

    /// A memory graph restored from a replica: the pages of a base, from
    /// its segment files' bytes in order (the database file first), then
    /// the log shipped after it — each segment with the position it starts
    /// at — replayed as opening a file replays its log, and stopping at a
    /// gap. The graph is on the replica's lineage, with a log that carries
    /// on from where the replay ended (`Recovery::end`), keeping at most
    /// `log_cap` bytes, so a replicator resumed against that replica ships
    /// only what is written from then on. A restore that does not fit in
    /// `max_memory` is [`Error::Full`] and leaves nothing behind.
    pub fn from_replica(
        base: &[&[u8]],
        log: &[(u64, &[u8])],
        max_memory: u64,
        log_cap: u64,
    ) -> Result<(Graph, Recovery)> {
        let mut sch: Option<(Interner, Indexes)> = None;
        let (db, rec) = Db::from_replica(base, log, max_memory, log_cap, &mut |p, r| {
            replay(p, &mut sch, r)
        })?;
        Ok((Graph::init(db)?, rec))
    }

    /// The workspace one query may hold for its result rows, sort buffer,
    /// DISTINCT/grouping state and collected lists; past it the query fails
    /// instead of growing. It is `work_mem`, but never below
    /// [`MIN_QUERY_MEM`], so `work_mem: 0` (spill every algorithm array)
    /// still answers small queries. Independent of `:memory:` page headroom.
    pub fn query_memory(&self) -> u64 {
        self.work_mem.max(MIN_QUERY_MEM)
    }

    pub fn set_work_mem(&mut self, bytes: u64) {
        self.work_mem = bytes;
    }

    /// Where algorithms and queries spill: `<db>-tmp/` beside a file,
    /// the system temp directory for `:memory:`.
    pub fn temp_dir(&self) -> std::path::PathBuf {
        match self.path() {
            Some(p) => {
                let mut t = p.as_os_str().to_owned();
                t.push("-tmp");
                t.into()
            }
            // Spill files are uniquely named and removed when dropped.
            None => crate::ooc::system_temp_dir(),
        }
    }

    /// Roughly what `csr()` would occupy for this projection.
    pub fn csr_bytes(&self, dir: Dir) -> u64 {
        let n = self.node_count() as u64;
        let m = self.edge_count() as u64 * if dir == Dir::Both { 2 } else { 1 };
        // ids + position map (with hash overhead) + offsets; per entry a
        // target, an edge id and a weight.
        n * (8 + 24 + 4) + m * (4 + 8 + 8)
    }

    /// The graph as algorithms see it. In memory (a [`Csr`]) when it fits
    /// the algorithm budget (see [`crate::ooc::with_budget`]), else read
    /// from the pages as it goes. `tier` forces one or the other.
    pub fn projection(
        &self,
        dir: Dir,
        etype: Option<u32>,
        weight: Option<&str>,
        tier: Tier,
    ) -> Projection<'_> {
        let est = self.csr_bytes(dir);
        let mem = match tier {
            Tier::Mem => true,
            Tier::Ooc => false,
            // Leave at least as much again for per-node state.
            Tier::Auto => crate::ooc::budget_left()
                .map(|b| est.saturating_mul(2) <= b)
                .unwrap_or(true),
        };
        if mem {
            crate::ooc::take(est);
            return Projection::Mem(self.csr(dir, etype, weight), est);
        }
        Projection::Paged(PagedView::new(self, dir, etype, weight))
    }

    /// Structural check of every tree: order, bounds, ownership, overflow
    /// chains. Returns the number of entries seen.
    pub fn verify_trees(&self) -> Result<u64> {
        let mut n = 0;
        for t in [CATALOG, NODES, EDGES, ADJ, LABELS, TYPES, PROPS, EXT] {
            n += t.check(self.pager())?.entries;
        }
        Ok(n)
    }

    // ------------------------------------------ raw reads, for `check`
    //
    // `ext::check` asks whether the trees agree with each other, so it has
    // to read them as stored, not through the views above (which skip what
    // cannot be). These read and never write; they are not an API.

    /// Up to `max` entries of `tree` whose keys start with `prefix` and are
    /// greater than `after` (from the prefix's start when None), in key
    /// order, values loaded; the batch also ends once it holds `max_bytes`.
    #[doc(hidden)]
    pub fn raw_batch(
        &self,
        tree: RawTree,
        prefix: &[u8],
        after: Option<&[u8]>,
        max: usize,
        max_bytes: usize,
    ) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.note((|| -> SResult<Vec<(Vec<u8>, Vec<u8>)>> {
            let p = self.pager();
            let from = match after {
                // The least key greater than `a` is `a` followed by a zero.
                Some(a) if a >= prefix => {
                    let mut f = a.to_vec();
                    f.push(0);
                    f
                }
                _ => prefix.to_vec(),
            };
            let mut out = Vec::new();
            let mut bytes = 0usize;
            let mut c = tree.tree().seek(p, &from)?;
            while let Some((k, v)) = c.next()? {
                if !k.starts_with(prefix) || out.len() >= max.max(1) || bytes >= max_bytes {
                    break;
                }
                let v = v.load(p)?.into_owned();
                bytes += k.len() + v.len();
                out.push((k.to_vec(), v));
            }
            Ok(out)
        })())
    }

    /// One entry of `tree`, as stored.
    #[doc(hidden)]
    pub fn raw_get(&self, tree: RawTree, key: &[u8]) -> Option<Vec<u8>> {
        self.note(tree.tree().get(self.pager(), key))
    }

    /// The counters kept beside the trees.
    #[doc(hidden)]
    pub fn raw_meta(&self) -> RawMeta {
        let p = self.pager();
        RawMeta {
            next_node: p.meta(M_NEXT_NODE),
            next_edge: p.meta(M_NEXT_EDGE),
            nodes: p.meta(M_NODES),
            edges: p.meta(M_EDGES),
            next_index: p.meta(M_NEXT_INDEX),
        }
    }

    /// Property index definitions as `(index id, label, key)`, by id.
    #[doc(hidden)]
    pub fn raw_indexes(&self) -> Vec<(u32, u32, u32)> {
        let mut v: Vec<_> = self
            .indexes
            .iter()
            .map(|(&(l, k), d)| (d.id, l, k))
            .collect();
        v.sort_unstable();
        v
    }

    /// The key prefix an index stores `v` under, and whether it was cut to
    /// fit a key (a node id follows it in the entry).
    #[doc(hidden)]
    pub fn raw_index_prefix(&self, index: u32, v: &Value) -> (Vec<u8>, bool) {
        idx_prefix(self.pager(), index, v)
    }

    /// A node record's labels and properties; None when it does not decode.
    #[doc(hidden)]
    pub fn raw_decode_node(bytes: &[u8]) -> Option<(Vec<u32>, Vec<(u32, Value)>)> {
        let (labels, run) = decode_node(bytes).ok()?;
        Some((labels, props_of(&run).ok()?))
    }

    /// An edge record's source, target, type and properties.
    #[doc(hidden)]
    pub fn raw_decode_edge(bytes: &[u8]) -> Option<(u64, u64, u32, Vec<(u32, Value)>)> {
        let (from, to, t, run) = decode_edge(bytes).ok()?;
        Some((from, to, t, props_of(&run).ok()?))
    }

    /// Page-cache and transaction statistics.
    pub fn pager_stats(&self) -> pager::Stats {
        self.pager().stats()
    }

    /// The page numbers of the hot set, hottest first (docs/HOT.md).
    pub fn hot_pages(&self) -> Vec<u64> {
        self.pager().hot_pages()
    }

    /// The hot set's bookkeeping holds together and names only live pages.
    #[doc(hidden)]
    pub fn check_hot_set(&self) -> std::result::Result<(), String> {
        self.pager().check_hot()
    }

    /// A short hot-set clock, for tests: ticks of `lookups` lookups.
    #[doc(hidden)]
    pub fn set_hot_tick(&self, lookups: u64) {
        self.pager().set_hot_tick(lookups);
    }

    /// Cheap state for telemetry: counts, cache and I/O counters, log and
    /// memory. Unlike `stats()` this walks nothing.
    pub fn telemetry(&self) -> crate::telemetry::DbMetrics {
        let p = self.pager();
        let ps = p.stats();
        crate::telemetry::DbMetrics {
            nodes: self.node_count() as u64,
            edges: self.edge_count() as u64,
            bytes: self.file_len(),
            // u64::MAX is "no limit" (wasm, where physical memory is unknown).
            memory_limit: p
                .memory_usage()
                .map(|(_, max)| max)
                .filter(|m| *m != u64::MAX),
            page_size: p.page_size() as u64,
            resident_pages: ps.resident_pages,
            allocated_pages: ps.allocated_pages,
            log_bytes: self.db.log_since_checkpoint(),
            page_reads: ps.reads,
            page_writes: ps.writes,
            page_hits: ps.hits,
            page_misses: ps.misses,
            evictions: ps.evictions,
            hot_pages: ps.hot_pages,
            hot_hits: ps.hot_hits,
            promotions: ps.promotions,
            demotions: ps.demotions,
            prewarmed: ps.prewarmed,
            commits: ps.commits,
            rollbacks: ps.rollbacks,
            checkpoints: ps.checkpoints,
        }
    }

    /// This graph's process-unique telemetry id.
    pub fn telemetry_id(&self) -> u64 {
        self.tel_id
    }

    /// How telemetry names this graph (`glider.db`): its path, or
    /// `:memory:<id>` for an in-memory graph.
    pub fn telemetry_name(&self) -> String {
        match self.path() {
            Some(p) => p.display().to_string(),
            None => format!(":memory:{}", self.tel_id),
        }
    }
}

pub struct Stats {
    pub nodes: usize,
    pub edges: usize,
    pub labels: Vec<(String, usize)>,
    pub edge_types: Vec<(String, usize)>,
    pub interned: usize,
    pub file_bytes: u64,
    pub indexes: Vec<(String, String, usize)>,
    /// `:memory:`: (bytes of pages held, max_memory).
    pub memory: Option<(u64, u64)>,
    /// Pages resident in memory right now.
    pub cache_pages: u64,
    /// The most pages the hot set may hold; 0 without one.
    pub hot_capacity: u64,
    /// Pages in the hot set now, all of them resident.
    pub hot_pages: u64,
    /// Lookups that found their page hot, since open.
    pub hot_hits: u64,
    /// Pages that joined and left the hot set, since open.
    pub promotions: u64,
    pub demotions: u64,
    /// Pages made hot at open from a previous open's list.
    pub prewarmed: u64,
    pub page_size: u64,
    /// Log a crash right now would replay.
    pub log_bytes: u64,
    /// [`Graph::revision`].
    pub revision: u64,
    /// [`Graph::generation`].
    pub generation: [u8; 16],
    pub integrity_error: Option<String>,
}

/// The trees [`Graph::raw_batch`] reads, laid out as the module
/// documentation says.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawTree {
    Catalog,
    Nodes,
    Edges,
    Adj,
    Labels,
    Types,
    Props,
}

impl RawTree {
    fn tree(self) -> Tree {
        match self {
            RawTree::Catalog => CATALOG,
            RawTree::Nodes => NODES,
            RawTree::Edges => EDGES,
            RawTree::Adj => ADJ,
            RawTree::Labels => LABELS,
            RawTree::Types => TYPES,
            RawTree::Props => PROPS,
        }
    }
}

/// The counters [`Graph::raw_meta`] reads.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawMeta {
    pub next_node: u64,
    pub next_edge: u64,
    pub nodes: u64,
    pub edges: u64,
    pub next_index: u64,
}

// ------------------------------------------------------ algorithm projections

/// Which representation an algorithm runs over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    /// In memory when it fits the budget, else from the pages.
    Auto,
    Mem,
    Ooc,
}

impl Tier {
    pub fn parse(s: &str) -> Option<Tier> {
        match s.to_ascii_lowercase().as_str() {
            "auto" => Some(Tier::Auto),
            "mem" | "memory" => Some(Tier::Mem),
            "ooc" | "disk" => Some(Tier::Ooc),
            _ => None,
        }
    }
}

/// A graph as the algorithms see it: an in-memory [`Csr`] or a view that
/// reads adjacency from the page store as it goes. Both number nodes by
/// ascending id and list neighbours in the same order, so every algorithm
/// gives the same answer on either.
pub enum Projection<'g> {
    /// The CSR and the bytes it charged to the algorithm budget.
    Mem(Csr, u64),
    Paged(PagedView<'g>),
}

impl Projection<'_> {
    pub fn is_paged(&self) -> bool {
        matches!(self, Projection::Paged(_))
    }

    /// The node id at dense position `v`.
    pub fn id(&self, v: usize) -> u64 {
        match self {
            Projection::Mem(c, _) => c.ids[v],
            Projection::Paged(p) => p.ids.borrow_mut().get(v),
        }
    }

    pub fn index_of(&self, id: u64) -> Option<usize> {
        match self {
            Projection::Mem(c, _) => c.index_of(id),
            Projection::Paged(p) => p.index_of(id),
        }
    }

    /// The same nodes with every edge reversed.
    pub fn reversed(&self) -> Projection<'_> {
        match self {
            Projection::Mem(c, _) => {
                let est = (c.adj.len() * 20 + c.ids.len() * 36) as u64;
                crate::ooc::take(est);
                Projection::Mem(c.reversed(), est)
            }
            Projection::Paged(p) => Projection::Paged(PagedView {
                g: p.g,
                dir: match p.dir {
                    Dir::Out => Dir::In,
                    Dir::In => Dir::Out,
                    Dir::Both => Dir::Both,
                },
                etype: p.etype,
                wkey: p.wkey,
                ids: p.ids.clone(),
                len: p.len,
            }),
        }
    }

    /// Dense position -> node id, detached from the graph (so the graph can
    /// be written to while results stream out).
    pub fn into_ids(mut self) -> crate::ooc::StateVec<u64> {
        let rc = match &mut self {
            Projection::Mem(c, _) => {
                return crate::ooc::StateVec::from_vec(std::mem::take(&mut c.ids))
            }
            Projection::Paged(p) => p.ids.clone(),
        };
        drop(self);
        match std::rc::Rc::try_unwrap(rc) {
            Ok(cell) => cell.into_inner(),
            Err(rc) => {
                let mut ids = rc.borrow_mut();
                let mut out = crate::ooc::StateVec::new(ids.len(), 0u64);
                for i in 0..ids.len() {
                    out.set(i, ids.get(i));
                }
                out
            }
        }
    }
}

impl Drop for Projection<'_> {
    fn drop(&mut self) {
        if let Projection::Mem(_, est) = self {
            crate::ooc::give(*est);
        }
    }
}

impl crate::algo::Adjacency for Projection<'_> {
    fn len(&self) -> usize {
        match self {
            Projection::Mem(c, _) => c.len(),
            Projection::Paged(p) => p.len,
        }
    }
    // The in-memory arms stay small enough to inline into an algorithm's
    // loop (and its callback to devirtualise); the paged arms, which read
    // the tree a piece at a time, are kept out of line.
    #[inline]
    fn degree(&self, v: usize) -> usize {
        match self {
            Projection::Mem(c, _) => c.degree(v),
            Projection::Paged(p) => p.degree(v),
        }
    }
    #[inline]
    fn each(&self, v: usize, f: &mut dyn FnMut(usize, f64, u64)) {
        match self {
            Projection::Mem(c, _) => c.each(v, f),
            Projection::Paged(p) => p.each(v, f),
        }
    }
    fn targets(&self, v: usize) -> Vec<usize> {
        match self {
            Projection::Mem(c, _) => crate::algo::Adjacency::targets(c, v),
            Projection::Paged(p) => {
                let mut out = Vec::new();
                p.each(v, &mut |t, _, _| out.push(t));
                out
            }
        }
    }
    fn has_negative_weights(&self) -> bool {
        match self {
            Projection::Mem(c, _) => crate::algo::Adjacency::has_negative_weights(c),
            Projection::Paged(p) => {
                // every edge counts, as the in-memory scan of weights counts
                let mut tally = crate::meter::Tally::new();
                let neg = (0..p.len).any(|v| {
                    let mut neg = false;
                    p.each(v, &mut |_, w, _| {
                        tally.add(1);
                        neg |= w < 0.0
                    });
                    neg || crate::meter::stopped()
                });
                tally.flush();
                neg && !crate::meter::stopped()
            }
        }
    }
}

/// Adjacency read straight from the ADJ tree. Holds only the dense
/// position -> id array (a [`StateVec`](crate::ooc::StateVec), so it spills
/// too); everything else comes through the page cache.
pub struct PagedView<'g> {
    g: &'g Graph,
    dir: Dir,
    etype: Option<u32>,
    wkey: Option<u32>,
    ids: std::rc::Rc<std::cell::RefCell<crate::ooc::StateVec<u64>>>,
    len: usize,
}

impl<'g> PagedView<'g> {
    pub fn new(g: &'g Graph, dir: Dir, etype: Option<u32>, weight: Option<&str>) -> PagedView<'g> {
        // The node count sizes the array; a damaged file whose tree
        // disagrees is cut or padded to it (integrity_error reports it).
        let n = g.node_count();
        let mut ids = crate::ooc::StateVec::new(n, 0u64);
        let mut len = 0usize;
        let mut from = 0u64;
        'scan: loop {
            let page = g.nodes_from(from, 4096);
            let Some(&last) = page.last() else { break };
            // a statement out of budget gets an empty view: it is failing
            if crate::meter::spent(page.len() as u64) {
                len = 0;
                break;
            }
            for id in page {
                if len == n {
                    break 'scan;
                }
                ids.set(len, id);
                len += 1;
            }
            from = last + 1;
        }
        let len = len.min(n);
        PagedView {
            g,
            dir,
            etype,
            wkey: weight.and_then(|w| g.strings.lookup(w)),
            ids: std::rc::Rc::new(std::cell::RefCell::new(ids)),
            len,
        }
    }

    /// Binary search of the ascending id array, trying the dense guess
    /// first (ids are usually close to contiguous).
    pub fn index_of(&self, id: u64) -> Option<usize> {
        if self.len == 0 {
            return None;
        }
        let mut ids = self.ids.borrow_mut();
        let first = ids.get(0);
        if id < first {
            return None;
        }
        let guess = id - first;
        if guess < self.len as u64 && ids.get(guess as usize) == id {
            return Some(guess as usize);
        }
        let (mut lo, mut hi) = (0usize, self.len.min(guess as usize + 1));
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match ids.get(mid).cmp(&id) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(mid),
            }
        }
        None
    }

    #[inline(never)]
    fn degree(&self, v: usize) -> usize {
        let id = self.ids.borrow_mut().get(v);
        let scan = crate::meter::SCAN;
        let mut n = 0;
        // a hub's count looks at the meter as it goes
        self.g.for_each_adj_while(id, self.dir, self.etype, |_| {
            n += 1;
            n % scan != 0 || !crate::meter::poll()
        });
        n
    }

    #[inline(never)]
    fn each(&self, v: usize, f: &mut dyn FnMut(usize, f64, u64)) {
        let id = self.ids.borrow_mut().get(v);
        // A hub's list is read and handed on a piece at a time, looking at
        // the meter between pieces.
        let mut list = Vec::new();
        let mut resume = None;
        loop {
            list.clear();
            resume = self.g.adj_slice(
                id,
                self.dir,
                self.etype,
                resume,
                crate::meter::SCAN,
                &mut list,
            );
            self.deliver(&list, f);
            if resume.is_none() || crate::meter::poll() {
                return;
            }
        }
    }
}

impl PagedView<'_> {
    fn deliver(&self, list: &[Adj], f: &mut dyn FnMut(usize, f64, u64)) {
        for &Adj { other, edge, .. } in list {
            let Some(t) = self.index_of(other) else {
                continue;
            };
            let w = match self.wkey {
                Some(k) => self
                    .g
                    .edge(edge)
                    .and_then(|e| e.prop(k))
                    .and_then(|v| v.as_f64())
                    .unwrap_or(1.0),
                None => 1.0,
            };
            f(t, w, edge);
        }
    }
}
