//! The `context` extension's full-text index: an inverted index in the
//! extension's own keyspace, built once by `CALL context.index()` and kept
//! current by the node write hook, in the writing transaction.
//!
//! ```text
//! !idx              -> labels, keys                (configuration)
//! s                 -> documents, total length     (for BM25)
//! f term            -> documents containing term
//! p term 0 node     -> weighted term frequency     (the postings)
//! l node            -> document length
//! ```
//!
//! Postings for one term are one range scan, in node order. A query reads
//! the postings of its terms rarest first, scores with BM25 without length
//! normalisation, and re-ranks the best few hundred exactly. Memory is the
//! accumulator for the postings read, capped per term.

use std::collections::HashMap;

use super::context::{key_rank, query_terms, terms};
use crate::codec::{put_str, put_varint, Reader};
use crate::graph::{Graph, Result};
use crate::types::id_map;
use crate::value::Value;

pub const NS: &str = "context";
const CONFIG: &[u8] = b"!idx";
const MAX_TERM: usize = 64;
/// Postings read per query term at most. A term in more documents than
/// this says little about any of them, and BM25 weights it near zero.
pub const MAX_POSTINGS: usize = 50_000;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Config {
    /// Index nodes with any of these labels; every node when empty.
    pub labels: Vec<String>,
    /// Index these text keys; every text property when empty.
    pub keys: Vec<String>,
}

impl Config {
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_varint(&mut out, self.labels.len() as u64);
        for l in &self.labels {
            put_str(&mut out, l);
        }
        put_varint(&mut out, self.keys.len() as u64);
        for k in &self.keys {
            put_str(&mut out, k);
        }
        out
    }

    fn decode(b: &[u8]) -> Option<Config> {
        let mut r = Reader::new(b);
        let mut c = Config::default();
        for _ in 0..r.varint().ok()? {
            c.labels.push(r.string().ok()?);
        }
        for _ in 0..r.varint().ok()? {
            c.keys.push(r.string().ok()?);
        }
        Some(c)
    }
}

pub fn config(g: &Graph) -> Option<Config> {
    Config::decode(&g.ext_get(NS, CONFIG)?)
}

/// A node's terms with weighted frequencies (names count double), and its
/// length in words; `None` when the index does not cover the node.
pub fn doc_terms(
    c: &Config,
    labels: &[String],
    props: &[(String, Value)],
) -> Option<(HashMap<String, u32>, u32)> {
    if !c.labels.is_empty() && !labels.iter().any(|l| c.labels.contains(l)) {
        return None;
    }
    let mut tf: HashMap<String, u32> = HashMap::new();
    let mut len = 0u32;
    for (k, v) in props {
        if k.starts_with('_') || (!c.keys.is_empty() && !c.keys.contains(k)) {
            continue;
        }
        let boost = if key_rank(k) == 0 { 2 } else { 1 };
        let mut text = |s: &str| {
            terms(s, |t| {
                len += 1;
                if t.len() <= MAX_TERM {
                    *tf.entry(t.to_string()).or_default() += boost;
                }
            })
        };
        match v {
            Value::Text(s) => text(s),
            Value::List(items) => {
                for x in items {
                    if let Value::Text(s) = x {
                        text(s);
                    }
                }
            }
            _ => {}
        }
    }
    if tf.is_empty() {
        return None;
    }
    Some((tf, len))
}

fn varint(b: &[u8]) -> u64 {
    Reader::new(b).varint().unwrap_or(0)
}

fn enc(v: u64) -> Vec<u8> {
    let mut out = Vec::new();
    put_varint(&mut out, v);
    out
}

fn posting_key(term: &str, node: u64) -> Vec<u8> {
    let mut k = Vec::with_capacity(term.len() + 10);
    k.push(b'p');
    k.extend_from_slice(term.as_bytes());
    k.push(0);
    k.extend_from_slice(&node.to_be_bytes());
    k
}

fn df_key(term: &str) -> Vec<u8> {
    let mut k = vec![b'f'];
    k.extend_from_slice(term.as_bytes());
    k
}

fn len_key(node: u64) -> Vec<u8> {
    let mut k = vec![b'l'];
    k.extend_from_slice(&node.to_be_bytes());
    k
}

fn stats(g: &Graph) -> (u64, u64) {
    match g.ext_get(NS, b"s") {
        Some(b) => {
            let mut r = Reader::new(&b);
            (r.varint().unwrap_or(0), r.varint().unwrap_or(0))
        }
        None => (0, 0),
    }
}

fn stats_val(docs: u64, total: u64) -> Vec<u8> {
    let mut out = Vec::new();
    put_varint(&mut out, docs);
    put_varint(&mut out, total);
    out
}

/// Keep the index right after one node changed: delete the postings it no
/// longer has, write the ones it now has, adjust document frequencies and
/// totals. One logged record.
/// A node's labels and properties, borrowed.
pub type NodeView<'a> = (&'a [String], &'a [(String, Value)]);

pub fn on_node_write(
    g: &mut Graph,
    c: &Config,
    id: u64,
    before: Option<NodeView<'_>>,
    after: Option<NodeView<'_>>,
) -> Result<()> {
    let old = before.and_then(|(l, p)| doc_terms(c, l, p));
    let new = after.and_then(|(l, p)| doc_terms(c, l, p));
    keep_scopes_on_write(
        g,
        before,
        after,
        old.as_ref().map(|d| d.1),
        new.as_ref().map(|d| d.1),
    )?;
    if old == new {
        return Ok(());
    }
    let (mut puts, mut dels) = (Vec::new(), Vec::new());
    let (mut docs, mut total) = stats(g);
    let empty = HashMap::new();
    let (old_tf, old_len) = old.as_ref().map(|(t, l)| (t, *l)).unwrap_or((&empty, 0));
    let (new_tf, new_len) = new.as_ref().map(|(t, l)| (t, *l)).unwrap_or((&empty, 0));
    for t in old_tf.keys().filter(|t| !new_tf.contains_key(*t)) {
        dels.push(posting_key(t, id));
        let df = g.ext_get(NS, &df_key(t)).map(|b| varint(&b)).unwrap_or(0);
        if df <= 1 {
            dels.push(df_key(t));
        } else {
            puts.push((df_key(t), enc(df - 1)));
        }
    }
    for (t, &f) in new_tf {
        match old_tf.get(t) {
            Some(&o) if o == f => {}
            Some(_) => puts.push((posting_key(t, id), enc(f as u64))),
            None => {
                puts.push((posting_key(t, id), enc(f as u64)));
                let df = g.ext_get(NS, &df_key(t)).map(|b| varint(&b)).unwrap_or(0);
                puts.push((df_key(t), enc(df + 1)));
            }
        }
    }
    if old.is_some() {
        docs = docs.saturating_sub(1);
        total = total.saturating_sub(old_len as u64);
    }
    if new.is_some() {
        docs += 1;
        total += new_len as u64;
        puts.push((len_key(id), enc(new_len as u64)));
    } else {
        dels.push(len_key(id));
    }
    puts.push((b"s".to_vec(), stats_val(docs, total)));
    g.ext_write(NS, puts, dels)
}

/// What `CALL context.index()` reports.
pub struct Built {
    pub docs: u64,
    pub terms: u64,
    pub postings: u64,
}

fn clear_data(g: &mut Graph) -> Result<()> {
    for prefix in [&b"p"[..], b"f", b"l", b"s", SCOPE, SCOPE_NAME] {
        loop {
            let mut batch = Vec::new();
            g.ext_scan(NS, prefix, &mut |k, _| {
                batch.push(k.to_vec());
                batch.len() < 4096
            });
            if batch.is_empty() {
                break;
            }
            crate::meter::steps(batch.len() as u64)?;
            g.ext_write(NS, Vec::new(), batch)?;
        }
    }
    Ok(())
}

/// (Re)build the index over every covered node. Document frequencies are
/// counted in memory and flushed into the tree when the table grows past
/// `flush_terms`, so memory is bounded by vocabulary, not graph size.
pub fn build(g: &mut Graph, c: &Config, flush_terms: usize) -> Result<Built> {
    clear_data(g)?;
    g.ext_write(NS, vec![(CONFIG.to_vec(), c.encode())], Vec::new())?;
    let label_ids: Vec<u32> = c
        .labels
        .iter()
        .filter_map(|l| g.strings.lookup(l))
        .collect();
    if !c.labels.is_empty() && label_ids.is_empty() {
        g.ext_write(NS, vec![(b"s".to_vec(), stats_val(0, 0))], Vec::new())?;
        return Ok(Built {
            docs: 0,
            terms: 0,
            postings: 0,
        });
    }
    let mut df: HashMap<String, u64> = HashMap::new();
    let (mut docs, mut total, mut postings) = (0u64, 0u64, 0u64);
    let mut seen = id_map::<()>();
    let flush_df = |g: &mut Graph, df: &mut HashMap<String, u64>| -> Result<()> {
        let mut puts = Vec::with_capacity(df.len());
        // one step per term's count, a write the size of a posting
        crate::meter::steps(df.len() as u64)?;
        for (t, n) in df.drain() {
            let had = g.ext_get(NS, &df_key(&t)).map(|b| varint(&b)).unwrap_or(0);
            puts.push((df_key(&t), enc(had + n)));
            if puts.len() >= 4096 {
                g.ext_write(NS, std::mem::take(&mut puts), Vec::new())?;
            }
        }
        g.ext_write(NS, puts, Vec::new())
    };
    // One pass per label (or one over all nodes); a node in two indexed
    // labels is indexed once.
    let passes: Vec<Option<u32>> = if label_ids.is_empty() {
        vec![None]
    } else {
        label_ids.into_iter().map(Some).collect()
    };
    let multi = passes.len() > 1;
    for label in passes {
        let mut from = 0u64;
        loop {
            let mut batch: Vec<u64> = Vec::new();
            let r = g.scan_nodes(label, from, 2048, &mut |id| {
                batch.push(id);
                true
            });
            let Some(&last) = batch.last() else { break };
            let mut puts = Vec::new();
            for id in &batch {
                crate::meter::step()?;
                if multi && seen.insert(*id, ()).is_some() {
                    continue;
                }
                let labels = g.node_labels(*id);
                let props = g.node_props(*id);
                let Some((tf, len)) = doc_terms(c, &labels, &props) else {
                    continue;
                };
                docs += 1;
                total += len as u64;
                for (t, f) in tf {
                    puts.push((posting_key(&t, *id), enc(f as u64)));
                    *df.entry(t).or_default() += 1;
                    postings += 1;
                }
                puts.push((len_key(*id), enc(len as u64)));
            }
            g.ext_write(NS, puts, Vec::new())?;
            if df.len() > flush_terms {
                flush_df(g, &mut df)?;
            }
            match r {
                Some((2048, _)) => from = last + 1,
                _ => break,
            }
        }
    }
    flush_df(g, &mut df)?;
    g.ext_write(
        NS,
        vec![(b"s".to_vec(), stats_val(docs, total))],
        Vec::new(),
    )?;
    let mut terms = 0u64;
    g.ext_scan(NS, b"f", &mut |_, _| {
        terms += 1;
        !crate::meter::spent(1)
    });
    crate::meter::check()?;
    Ok(Built {
        docs,
        terms,
        postings,
    })
}

pub fn drop_index(g: &mut Graph) -> Result<()> {
    clear_data(g)?;
    g.ext_write(NS, Vec::new(), vec![CONFIG.to_vec()])
}

// ------------------------------------------------------- kept scope statistics

/// The prefix of kept statistics for a scope (`context.keep_scope`):
/// `q` and the scope's canonical form -> its documents and their total
/// length, kept current by every node write, as the index's own `s` is.
const SCOPE: &[u8] = b"q";
/// `r` and the canonical form -> the scope as the caller gave it, JSON.
const SCOPE_NAME: &[u8] = b"r";

fn scope_key(canonical: &[u8]) -> Vec<u8> {
    let mut k = SCOPE.to_vec();
    k.extend_from_slice(canonical);
    k
}

/// The kept statistics of a scope: (documents, total length), None when
/// none are kept for it. One lookup; a record present is current, since
/// every write keeps it so in its own transaction and building or dropping
/// the index removes it.
pub fn scope_stats(g: &Graph, canonical: &[u8]) -> Option<(u64, u64)> {
    let b = g.ext_get(NS, &scope_key(canonical))?;
    let mut r = Reader::new(&b);
    Some((r.varint().ok()?, r.varint().ok()?))
}

pub fn keep_scope(
    g: &mut Graph,
    canonical: &[u8],
    shown: &str,
    docs: u64,
    total: u64,
) -> Result<()> {
    let mut name = SCOPE_NAME.to_vec();
    name.extend_from_slice(canonical);
    g.ext_write(
        NS,
        vec![
            (scope_key(canonical), stats_val(docs, total)),
            (name, shown.as_bytes().to_vec()),
        ],
        Vec::new(),
    )
}

/// The scope as `keep_scope` was given it.
pub fn scope_shown(g: &Graph, canonical: &[u8]) -> String {
    let mut name = SCOPE_NAME.to_vec();
    name.extend_from_slice(canonical);
    g.ext_get(NS, &name)
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_default()
}

pub fn drop_scope(g: &mut Graph, canonical: &[u8]) -> Result<bool> {
    let k = scope_key(canonical);
    if g.ext_get(NS, &k).is_none() {
        return Ok(false);
    }
    let mut name = SCOPE_NAME.to_vec();
    name.extend_from_slice(canonical);
    g.ext_write(NS, Vec::new(), vec![k, name])?;
    Ok(true)
}

/// Every kept scope: (canonical form, documents, total length).
pub fn scopes(g: &Graph) -> Vec<(Vec<u8>, u64, u64)> {
    let mut out = Vec::new();
    g.ext_scan(NS, SCOPE, &mut |k, v| {
        let mut r = Reader::new(v);
        if let (Ok(d), Ok(t)) = (r.varint(), r.varint()) {
            out.push((k[SCOPE.len()..].to_vec(), d, t));
        }
        true
    });
    out
}

/// After a node write, each kept scope's statistics: take off what the
/// node counted before if it could be seen then, add what it counts now if
/// it can be seen now. A database with no kept scope pays one seek.
fn keep_scopes_on_write(
    g: &mut Graph,
    before: Option<NodeView<'_>>,
    after: Option<NodeView<'_>>,
    old_len: Option<u32>,
    new_len: Option<u32>,
) -> Result<()> {
    let kept = scopes(g);
    if kept.is_empty() {
        return Ok(());
    }
    let mut puts = Vec::new();
    for (canonical, docs, total) in kept {
        let Some(scope) = super::context::scope::image(&canonical) else {
            continue;
        };
        let was = match (before, old_len) {
            (Some((l, p)), Some(n)) if scope.sees(l, p) => Some(n as u64),
            _ => None,
        };
        let now = match (after, new_len) {
            (Some((l, p)), Some(n)) if scope.sees(l, p) => Some(n as u64),
            _ => None,
        };
        if was == now {
            continue;
        }
        let (mut d, mut t) = (docs, total);
        if let Some(n) = was {
            d = d.saturating_sub(1);
            t = t.saturating_sub(n);
        }
        if let Some(n) = now {
            d += 1;
            t += n;
        }
        puts.push((scope_key(&canonical), stats_val(d, t)));
    }
    if puts.is_empty() {
        return Ok(());
    }
    g.ext_write(NS, puts, Vec::new())
}

/// BM25 through the index: (node, score) best first, the postings read,
/// and how many documents matched any term.
pub fn search(
    g: &Graph,
    q: &str,
    top: usize,
    label: Option<u32>,
) -> (Vec<(u64, f64)>, usize, usize) {
    let qt = query_terms(q);
    let (docs, total) = stats(g);
    let n = docs.max(1) as f64;
    let avg = (total as f64 / n).max(1.0);
    let (k1, b) = (1.2, 0.75);
    let mut terms: Vec<(String, u64)> = qt
        .into_iter()
        .filter_map(|t| {
            let df = g.ext_get(NS, &df_key(&t)).map(|b| varint(&b))?;
            Some((t, df))
        })
        .collect();
    terms.sort_by_key(|t| t.1);
    let mut acc = id_map::<(f64, Vec<(f64, u32)>)>();
    let mut read = 0usize;
    for (t, df) in &terms {
        let idf = (1.0 + (n - *df as f64 + 0.5) / (*df as f64 + 0.5)).ln();
        let mut prefix = vec![b'p'];
        prefix.extend_from_slice(t.as_bytes());
        prefix.push(0);
        let mut count = 0usize;
        g.ext_scan(NS, &prefix, &mut |k, v| {
            let node = u64::from_be_bytes(k[k.len() - 8..].try_into().unwrap());
            let f = varint(v) as u32;
            let e = acc.entry(node).or_insert((0.0, Vec::new()));
            // Without length normalisation for now; exact below.
            e.0 += idf * f as f64 * (k1 + 1.0) / (f as f64 + k1);
            e.1.push((idf, f));
            count += 1;
            // a posting is a node looked at; a stop is returned by the caller
            count < MAX_POSTINGS && !crate::meter::spent(1)
        });
        read += count;
    }
    let matched = acc.len();
    // (node, partial score, (idf, tf) per matched term)
    type Scored = (u64, f64, Vec<(f64, u32)>);
    let mut cands: Vec<Scored> = acc.into_iter().map(|(id, (s, tf))| (id, s, tf)).collect();
    cands.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    cands.truncate((top * 16).max(256));
    let phrase = q.trim().to_lowercase();
    let mut out: Vec<(u64, f64)> = cands
        .into_iter()
        .filter(|(id, _, _)| label.map_or(true, |l| g.has_label(*id, l)))
        .map(|(id, _, tf)| {
            let len = g
                .ext_get(NS, &len_key(id))
                .map(|b| varint(&b))
                .unwrap_or(avg as u64) as f64;
            let mut s: f64 = tf
                .iter()
                .map(|&(idf, f)| {
                    idf * f as f64 * (k1 + 1.0) / (f as f64 + k1 * (1.0 - b + b * len / avg))
                })
                .sum();
            for key in ["name", "title"] {
                if let Some(Value::Text(v)) = g.node_prop(id, key) {
                    if v.trim().to_lowercase() == phrase {
                        s += 10.0;
                    }
                }
            }
            (id, s)
        })
        .collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out.truncate(top);
    (out, read, matched)
}

/// The length the index records for a node's text, when it covers it.
pub fn doc_len(g: &Graph, id: u64) -> Option<u64> {
    g.ext_get(NS, &len_key(id)).map(|b| varint(&b))
}

/// What a search may see, for `context.retrieve(scope_...)`: only the
/// postings of nodes `sees` lets through count, and the statistics are
/// those of the visible documents alone (`docs`, their number and total
/// length, which the caller counts), so that the scores are those an
/// index over a graph holding only the visible nodes gives.
pub struct Within<'a> {
    pub sees: &'a dyn Fn(u64) -> bool,
    pub docs: (u64, u64),
}

/// How [`search_with`] reads and ranks.
pub struct Order<'a> {
    /// Ties to the node this puts first.
    pub cmp: &'a dyn Fn(u64, u64) -> std::cmp::Ordering,
    /// Read every posting of a term, not the first [`MAX_POSTINGS`] by
    /// id, so that which are read does not depend on ids
    /// (`retrieve(identity:)`).
    pub every: bool,
}

/// [`search`], within what may be seen, with ties to the node `cmp` puts
/// first.
pub fn search_with(
    g: &Graph,
    q: &str,
    top: usize,
    label: Option<u32>,
    within: Option<&Within<'_>>,
    order_by: &Order<'_>,
) -> (Vec<(u64, f64)>, usize, usize) {
    let cmp = order_by.cmp;
    let cap = if order_by.every {
        usize::MAX
    } else {
        MAX_POSTINGS
    };
    let qt = query_terms(q);
    let (docs, total) = match within {
        Some(w) => w.docs,
        None => stats(g),
    };
    let n = docs.max(1) as f64;
    let avg = (total as f64 / n).max(1.0);
    let (k1, b) = (1.2, 0.75);
    let prefix_of = |t: &str| {
        let mut prefix = vec![b'p'];
        prefix.extend_from_slice(t.as_bytes());
        prefix.push(0);
        prefix
    };
    // Within a scope a term's document frequency is its visible postings,
    // all of them counted; the first MAX_POSTINGS of them are kept, as an
    // index without the hidden nodes would read them.
    let mut kept: Vec<Vec<(u64, u32)>> = Vec::new();
    let mut read = 0usize;
    let mut terms: Vec<(String, u64)> = match within {
        None => qt
            .into_iter()
            .filter_map(|t| {
                let df = g.ext_get(NS, &df_key(&t)).map(|b| varint(&b))?;
                Some((t, df))
            })
            .collect(),
        Some(w) => {
            let mut out = Vec::new();
            for t in qt {
                if g.ext_get(NS, &df_key(&t)).is_none() {
                    continue;
                }
                let mut df = 0u64;
                let mut list = Vec::new();
                g.ext_scan(NS, &prefix_of(&t), &mut |k, v| {
                    // a posting is a node looked at; a stop is returned by the caller
                    if crate::meter::spent(1) {
                        return false;
                    }
                    read += 1;
                    let node = u64::from_be_bytes(k[k.len() - 8..].try_into().unwrap());
                    if !(w.sees)(node) {
                        return true;
                    }
                    df += 1;
                    if list.len() < cap {
                        list.push((node, varint(v) as u32));
                    }
                    true
                });
                if df > 0 {
                    out.push((t, df));
                    kept.push(list);
                }
            }
            out
        }
    };
    let mut order: Vec<usize> = (0..terms.len()).collect();
    order.sort_by_key(|&i| terms[i].1);
    terms = order.iter().map(|&i| terms[i].clone()).collect();
    let mut acc = id_map::<(f64, Vec<(f64, u32)>)>();
    for (slot, (t, df)) in terms.iter().enumerate() {
        let idf = (1.0 + (n - *df as f64 + 0.5) / (*df as f64 + 0.5)).ln();
        let mut add = |node: u64, f: u32| {
            let e = acc.entry(node).or_insert((0.0, Vec::new()));
            // Without length normalisation for now; exact below.
            e.0 += idf * f as f64 * (k1 + 1.0) / (f as f64 + k1);
            e.1.push((idf, f));
        };
        if within.is_some() {
            for &(node, f) in &kept[order[slot]] {
                add(node, f);
            }
            continue;
        }
        let mut count = 0usize;
        g.ext_scan(NS, &prefix_of(t), &mut |k, v| {
            let node = u64::from_be_bytes(k[k.len() - 8..].try_into().unwrap());
            add(node, varint(v) as u32);
            count += 1;
            // a posting is a node looked at; a stop is returned by the caller
            count < cap && !crate::meter::spent(1)
        });
        read += count;
    }
    let matched = acc.len();
    // (node, partial score, (idf, tf) per matched term)
    type Scored = (u64, f64, Vec<(f64, u32)>);
    let mut cands: Vec<Scored> = acc.into_iter().map(|(id, (s, tf))| (id, s, tf)).collect();
    cands.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| cmp(a.0, b.0)));
    cands.truncate((top * 16).max(256));
    let phrase = q.trim().to_lowercase();
    let mut out: Vec<(u64, f64)> = cands
        .into_iter()
        .filter(|(id, _, _)| label.map_or(true, |l| g.has_label(*id, l)))
        .map(|(id, _, tf)| {
            let len = g
                .ext_get(NS, &len_key(id))
                .map(|b| varint(&b))
                .unwrap_or(avg as u64) as f64;
            let mut s: f64 = tf
                .iter()
                .map(|&(idf, f)| {
                    idf * f as f64 * (k1 + 1.0) / (f as f64 + k1 * (1.0 - b + b * len / avg))
                })
                .sum();
            for key in ["name", "title"] {
                if let Some(Value::Text(v)) = g.node_prop(id, key) {
                    if v.trim().to_lowercase() == phrase {
                        s += 10.0;
                    }
                }
            }
            (id, s)
        })
        .collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| cmp(a.0, b.0)));
    out.truncate(top);
    (out, read, matched)
}

// ------------------------------------------------------------------- check

/// Where [`check`] is: its phase, what it has counted, and the last key it
/// looked at.
#[derive(Default)]
struct Checking {
    phase: u8,
    /// From the nodes: documents, total length, postings a rebuild makes.
    docs: u64,
    total: u64,
    postings: u64,
    /// From the index: postings stored; of those a rebuild makes, how many
    /// are missing; postings of nodes the index does not cover.
    stored: u64,
    missing: u64,
    orphans: u64,
    /// Postings of the term the cursor is in.
    run: u64,
    key: Option<Vec<u8>>,
}

impl Checking {
    fn encode(&self) -> Vec<u8> {
        let mut out = vec![self.phase];
        for v in [
            self.docs,
            self.total,
            self.postings,
            self.stored,
            self.missing,
            self.orphans,
            self.run,
        ] {
            put_varint(&mut out, v);
        }
        if let Some(k) = &self.key {
            out.push(1);
            out.extend_from_slice(k);
        } else {
            out.push(0);
        }
        out
    }

    fn decode(b: &[u8]) -> Option<Checking> {
        let mut r = Reader::new(b.get(1..)?);
        let mut c = Checking {
            phase: b[0],
            ..Checking::default()
        };
        for v in [
            &mut c.docs,
            &mut c.total,
            &mut c.postings,
            &mut c.stored,
            &mut c.missing,
            &mut c.orphans,
            &mut c.run,
        ] {
            *v = r.varint().ok()?;
        }
        let rest = &r.buf[r.pos..];
        c.key = match rest.first()? {
            0 => None,
            _ => Some(rest[1..].to_vec()),
        };
        Some(c)
    }

    fn next_phase(&mut self) {
        self.phase += 1;
        self.key = None;
        self.run = 0;
    }
}

const CHECK_BATCH: usize = 512;

/// A node's terms as a rebuild would index them; None when not covered.
fn expected(g: &Graph, c: &Config, id: u64) -> Option<(HashMap<String, u32>, u32)> {
    g.node(id)?;
    doc_terms(c, &g.node_labels(id), &g.node_props(id))
}

/// The nodes the index covers, after `after`, in id order, a batch at a
/// time.
fn covered_after(g: &Graph, c: &Config, after: Option<u64>) -> Vec<u64> {
    let from = after.map_or(0, |a| a + 1);
    if c.labels.is_empty() {
        return g.nodes_from(from, CHECK_BATCH);
    }
    let mut ids = Vec::new();
    let mut horizon = u64::MAX;
    for l in c.labels.iter().filter_map(|l| g.strings.lookup(l)) {
        let batch = g.label_members_from(l, from, CHECK_BATCH);
        if batch.len() == CHECK_BATCH {
            horizon = horizon.min(*batch.last().unwrap());
        }
        ids.extend(batch);
    }
    ids.sort_unstable();
    ids.dedup();
    ids.retain(|&i| i <= horizon);
    ids
}

fn term_list(terms: &[&str]) -> String {
    let mut s: Vec<String> = terms.iter().take(3).map(|t| format!("'{t}'")).collect();
    if terms.len() > 3 {
        s.push(format!("and {} more", terms.len() - 3));
    }
    s.join(", ")
}

/// Up to a batch of keys of `prefix` after `after`, with their values.
fn ext_batch(g: &Graph, prefix: &[u8], after: Option<&[u8]>) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut out = Vec::new();
    g.ext_scan_after(NS, prefix, after, &mut |k, v| {
        out.push((k.to_vec(), v.to_vec()));
        out.len() < CHECK_BATCH
    });
    out
}

/// The term and node of a posting key.
fn posting_parts(k: &[u8]) -> Option<(&[u8], u64)> {
    if k.len() < 10 || k[k.len() - 9] != 0 {
        return None;
    }
    let node = u64::from_be_bytes(k[k.len() - 8..].try_into().ok()?);
    Some((&k[1..k.len() - 9], node))
}

/// Check the index against what a rebuild over the graph would write, and
/// say which nodes and terms differ. In phases, each a walk in key order:
/// the covered nodes (every posting and length a rebuild makes is there);
/// the lengths (each is a covered node's); the postings (each term's count
/// is its document frequency, each node is covered); the document
/// frequencies (each has postings); the totals; and, only when the counts
/// say the index holds postings a rebuild would not make for nodes it does
/// cover, the postings again to name them. Writes nothing.
pub fn check(g: &Graph, c: &Config, probe: &mut crate::ext::check::Probe) -> Result<()> {
    let mut st = match probe.after() {
        Some(b) => Checking::decode(b).unwrap_or_default(),
        None => Checking::default(),
    };
    macro_rules! look {
        () => {
            if !probe.look()? {
                probe.stop_at(st.encode());
                return Ok(());
            }
        };
    }
    loop {
        match st.phase {
            0 => loop {
                let after = st
                    .key
                    .as_deref()
                    .and_then(|k| k.try_into().ok())
                    .map(u64::from_be_bytes);
                let ids = covered_after(g, c, after);
                if ids.is_empty() {
                    break;
                }
                for id in ids {
                    look!();
                    if let Some((tf, len)) = expected(g, c, id) {
                        st.docs += 1;
                        st.total += len as u64;
                        st.postings += tf.len() as u64;
                        let mut terms: Vec<(&String, &u32)> = tf.iter().collect();
                        terms.sort();
                        let (mut missing, mut differ) = (Vec::new(), Vec::new());
                        for (t, &f) in terms {
                            match g.ext_get(NS, &posting_key(t, id)) {
                                None => missing.push(t.as_str()),
                                Some(v) if varint(&v) != f as u64 => differ.push(t.as_str()),
                                Some(_) => {}
                            }
                        }
                        st.missing += missing.len() as u64;
                        let stored = g.ext_get(NS, &len_key(id)).map(|b| varint(&b));
                        let mut why = Vec::new();
                        if !missing.is_empty() {
                            why.push(format!("no postings for {}", term_list(&missing)));
                        }
                        if !differ.is_empty() {
                            why.push(format!("other frequencies for {}", term_list(&differ)));
                        }
                        match stored {
                            None => why.push(format!("no length (a rebuild writes {len})")),
                            Some(s) if s != len as u64 => {
                                why.push(format!("length {s} where a rebuild writes {len}"))
                            }
                            Some(_) => {}
                        }
                        if !why.is_empty() {
                            probe.found(
                                "stale_node",
                                format!("n{id}"),
                                format!("the text index differs for n{id}: {}", why.join("; ")),
                            );
                        }
                    }
                    st.key = Some(id.to_be_bytes().to_vec());
                }
            },
            1 => loop {
                let batch = ext_batch(g, b"l", st.key.as_deref());
                if batch.is_empty() {
                    break;
                }
                for (k, _) in batch {
                    look!();
                    if let Some(id) = k
                        .get(1..9)
                        .and_then(|b| b.try_into().ok())
                        .map(u64::from_be_bytes)
                    {
                        if g.node(id).is_none() {
                            probe.found(
                                "gone_node",
                                format!("n{id}"),
                                format!("the text index holds n{id}, which does not exist"),
                            );
                        } else if expected(g, c, id).is_none() {
                            probe.found(
                                "uncovered_node",
                                format!("n{id}"),
                                format!("the text index holds n{id}, which it does not cover (a rebuild leaves it out)"),
                            );
                        }
                    }
                    st.key = Some(k);
                }
            },
            2 => {
                let df_check = |probe: &mut crate::ext::check::Probe, term: &[u8], n: u64| {
                    let t = String::from_utf8_lossy(term);
                    let df = g.ext_get(NS, &df_key(&t)).map(|b| varint(&b));
                    if df != Some(n) {
                        probe.found(
                            "document_frequency",
                            t.to_string(),
                            format!(
                                "the text index counts term '{t}' in {} documents; it has {n} postings",
                                df.unwrap_or(0)
                            ),
                        );
                    }
                };
                loop {
                    let batch = ext_batch(g, b"p", st.key.as_deref());
                    if batch.is_empty() {
                        break;
                    }
                    for (k, _) in batch {
                        look!();
                        if let Some((term, node)) = posting_parts(&k) {
                            let prev = st.key.as_deref().and_then(posting_parts).map(|p| p.0);
                            if prev != Some(term) {
                                if let Some(p) = prev {
                                    df_check(probe, p, st.run);
                                }
                                st.run = 0;
                            }
                            st.run += 1;
                            st.stored += 1;
                            if g.ext_get(NS, &len_key(node)).is_none()
                                && expected(g, c, node).is_none()
                            {
                                st.orphans += 1;
                                let t = String::from_utf8_lossy(term);
                                let why = if g.node(node).is_none() {
                                    "which does not exist"
                                } else {
                                    "which it does not cover"
                                };
                                probe.found(
                                    "orphan_posting",
                                    format!("n{node}"),
                                    format!("the text index lists n{node} under '{t}', {why}"),
                                );
                            }
                        }
                        st.key = Some(k);
                    }
                }
                if let Some(p) = st
                    .key
                    .as_deref()
                    .and_then(posting_parts)
                    .map(|p| p.0.to_vec())
                {
                    df_check(probe, &p, st.run);
                }
            }
            3 => loop {
                let batch = ext_batch(g, b"f", st.key.as_deref());
                if batch.is_empty() {
                    break;
                }
                for (k, _) in batch {
                    look!();
                    let t = String::from_utf8_lossy(&k[1..]).to_string();
                    let mut prefix = vec![b'p'];
                    prefix.extend_from_slice(&k[1..]);
                    prefix.push(0);
                    let mut any = false;
                    g.ext_scan(NS, &prefix, &mut |_, _| {
                        any = true;
                        false
                    });
                    if !any {
                        let df = g.ext_get(NS, &k).map(|b| varint(&b)).unwrap_or(0);
                        probe.found(
                            "document_frequency",
                            t.clone(),
                            format!("the text index counts term '{t}' in {df} documents; it has no postings"),
                        );
                    }
                    st.key = Some(k);
                }
            },
            4 => {
                let (docs, total) = stats(g);
                if (docs, total) != (st.docs, st.total) {
                    probe.found(
                        "statistics",
                        NS,
                        format!(
                            "the text index counts {docs} documents of total length {total}; a rebuild counts {} and {}",
                            st.docs, st.total
                        ),
                    );
                }
                let accounted = st.postings - st.missing.min(st.postings) + st.orphans;
                if st.stored == accounted {
                    return Ok(());
                }
            }
            5 => {
                // Some covered node holds a posting a rebuild would not
                // write. Find them; the last few nodes' terms are kept.
                let mut cache: Vec<(u64, Option<HashMap<String, u32>>)> = Vec::new();
                loop {
                    let batch = ext_batch(g, b"p", st.key.as_deref());
                    if batch.is_empty() {
                        break;
                    }
                    for (k, _) in batch {
                        look!();
                        if let Some((term, node)) = posting_parts(&k) {
                            let terms = match cache.iter().position(|(n, _)| *n == node) {
                                Some(i) => &cache[i].1,
                                None => {
                                    if cache.len() == 64 {
                                        cache.remove(0);
                                    }
                                    cache.push((node, expected(g, c, node).map(|(tf, _)| tf)));
                                    &cache.last().unwrap().1
                                }
                            };
                            let t = String::from_utf8_lossy(term);
                            // Nodes it does not cover were named above.
                            if let Some(tf) = terms {
                                if !tf.contains_key(t.as_ref()) {
                                    probe.found(
                                        "extra_posting",
                                        format!("n{node}"),
                                        format!("the text index lists n{node} under '{t}', which n{node} does not contain"),
                                    );
                                }
                            }
                        }
                        st.key = Some(k);
                    }
                }
                return Ok(());
            }
            _ => return Ok(()),
        }
        st.next_phase();
    }
}
