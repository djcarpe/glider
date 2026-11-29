//! `identity:` for `context.retrieve` (G15, D7): references and the order
//! of everything follow a property that identifies a node, not its id, so
//! that two databases holding the same data under other ids write the
//! same text for the same call.
//!
//! Handles follow the compact notation's rule (`structure`'s
//! [`Names`]): a node is written `@key=value`, by the first identity key
//! it has, when no other node of the text's scope has that (key, value);
//! otherwise, or without a value, `n<id>` with the property kept on its
//! card. For `retrieve` the scope is every node the walk reached, which
//! holds every node the text writes. Ties in any ranking go to the lower
//! [`Ident::key`]: the first identity pair a node has, exactly encoded,
//! then its id, so they are decided by content wherever a value names one
//! node, and by id only between nodes that share one or have none.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::rc::Rc;

use super::scope::Scope;
use crate::ext::structure::notation::{self, Names};
use crate::graph::{Error, Graph, Result};
use crate::types::{id_map, IdMap};
use crate::value::Value;

pub(super) struct Ident {
    pub keys: Vec<String>,
    key_ids: Vec<Option<u32>>,
    cache: RefCell<IdMap<Rc<[u8]>>>,
    /// Set once the walk has reached what it reaches.
    pub names: Names,
}

impl Ident {
    pub fn new(g: &Graph, keys: Vec<String>) -> Ident {
        let key_ids = keys.iter().map(|k| g.strings.lookup(k)).collect();
        Ident {
            names: Names {
                identity: keys.clone(),
                shared: Default::default(),
            },
            keys,
            key_ids,
            cache: RefCell::new(id_map()),
        }
    }

    /// The first identity (key, value) node `id` has.
    pub fn first<'a>(&'a self, g: &Graph, id: u64) -> Option<(&'a str, Value)> {
        let n = g.node_shared(id)?;
        self.keys.iter().zip(&self.key_ids).find_map(|(k, kid)| {
            match kid.and_then(|kid| n.prop(kid)) {
                None | Some(Value::Null) => None,
                Some(v) => Some((k.as_str(), v)),
            }
        })
    }

    /// What a node sorts by among equals: its first identity pair, exactly
    /// encoded, then its id; a node without one after every node with one.
    pub fn key(&self, g: &Graph, id: u64) -> Rc<[u8]> {
        if let Some(k) = self.cache.borrow().get(&id) {
            return k.clone();
        }
        let mut b = match self.first(g, id) {
            Some((k, v)) => notation::pair(k, &v),
            None => vec![0xff],
        };
        b.extend_from_slice(&id.to_be_bytes());
        let k: Rc<[u8]> = b.into();
        self.cache.borrow_mut().insert(id, k.clone());
        k
    }

    pub fn cmp(&self, g: &Graph, a: u64, b: u64) -> Ordering {
        if a == b {
            return Ordering::Equal;
        }
        self.key(g, a).cmp(&self.key(g, b))
    }

    /// The handle of `id` in this text, and the identity key it carries
    /// (left off the card) when it is written by identity.
    pub fn handle(&self, g: &Graph, id: u64) -> (String, Option<String>) {
        let props = g.node_props(id);
        let skip = self.names.identity_key(&props).map(str::to_string);
        (self.names.handle_of(id, &props), skip)
    }

    /// `@key=value` as a node with this first identity pair is written,
    /// whether or not it is unique: what a caller passes back.
    pub fn written(k: &str, v: &Value) -> String {
        let mut s = String::from("@");
        notation::name(k, &mut s);
        s.push('=');
        notation::value(v, &mut s);
        s
    }
}

/// The labels a node that may be seen can carry for a handle's check:
/// the scope's when it names labels (every visible node has one of them),
/// otherwise every label of the database.
pub(super) fn labels_seen(g: &Graph, see: &Scope) -> Vec<String> {
    if see.on && !see.label_names.is_empty() {
        let mut ls = see.label_names.clone();
        ls.sort();
        ls.dedup();
        return ls;
    }
    g.stats().labels.into_iter().map(|(l, _)| l).collect()
}

/// A handle's value, read back from `@key=value` as handles write it
/// (text as JSON, an integer, a float with a point or an exponent,
/// `true`, `false`); None for anything else (a list), which is looked up
/// by a scan instead.
pub(super) fn handle_value(h: &str, key: &str) -> Option<Value> {
    let mut prefix = String::from("@");
    notation::name(key, &mut prefix);
    prefix.push('=');
    let rest = h.strip_prefix(&prefix)?;
    let v = if rest.starts_with('"') {
        match crate::value::parse_json(rest).ok()? {
            crate::value::Json::Text(t) => Value::Text(t),
            _ => return None,
        }
    } else if rest == "true" || rest == "false" {
        Value::Bool(rest == "true")
    } else if rest.contains(['.', 'e', 'E', 'N', 'n']) {
        Value::Float(rest.parse().ok()?)
    } else {
        Value::Int(rest.parse().ok()?)
    };
    (Ident::written(key, &v) == h).then_some(v)
}

/// The nodes that may be seen whose value of `key` is exactly `v`, by the
/// indexes on `key` of `labels`; None when one of them has no such index.
pub(super) fn holders(
    g: &Graph,
    see: &Scope,
    labels: &[String],
    key: &str,
    v: &Value,
) -> Result<Option<Vec<u64>>> {
    if labels.iter().any(|l| !g.has_index(l, key)) {
        return Ok(None);
    }
    let mut out: Vec<u64> = Vec::new();
    for l in labels {
        for id in g.indexed_lookup(l, key, v).unwrap_or_default() {
            crate::meter::step()?;
            // the index equates what the engine equates; a handle does not
            let exact = g.node_prop(id, key).is_some_and(|x| same(&x, v));
            if exact && see.sees(g, id) && !out.contains(&id) {
                out.push(id);
            }
        }
    }
    out.sort_unstable();
    Ok(Some(out))
}

fn same(a: &Value, b: &Value) -> bool {
    let (mut x, mut y) = (Vec::new(), Vec::new());
    crate::ext::structure::exact(&mut x, a);
    crate::ext::structure::exact(&mut y, b);
    x == y
}

impl Ident {
    /// Every handle written for `ids` names its node alone among what may
    /// be seen, or the error that names the value that prevents it, for
    /// the first of `ids` (in the answer's order) that fails. A lookup a
    /// node when every label a visible node can carry has an index on the
    /// identity key; otherwise one pass over what may be seen for all of
    /// them.
    pub fn check_all(&self, g: &Graph, see: &Scope, labels: &[String], ids: &[u64]) -> Result<()> {
        let mut pairs: Vec<(u64, String, Value)> = Vec::with_capacity(ids.len());
        for &id in ids {
            let Some((k, v)) = self.first(g, id) else {
                return Err(Error::Msg(format!(
                    "identity: a node this answer would show has no {}; every node an answer shows needs a value, or leave identity: out",
                    self.keys.join(" or ")
                )));
            };
            pairs.push((id, k.to_string(), v));
        }
        let mut counts: Vec<Option<usize>> = Vec::with_capacity(pairs.len());
        for (_, k, v) in &pairs {
            counts.push(holders(g, see, labels, k, v)?.map(|h| h.len()));
        }
        if counts.iter().any(|c| c.is_none()) {
            // no index for some label: count every pair in one pass
            let mut want: std::collections::HashMap<String, usize> = Default::default();
            let mut keys: Vec<(String, Option<u32>)> = Vec::new();
            for ((_, k, v), c) in pairs.iter().zip(&counts) {
                if c.is_none() {
                    want.insert(Ident::written(k, v), 0);
                    if !keys.iter().any(|(x, _)| x == k) {
                        keys.push((k.clone(), g.strings.lookup(k)));
                    }
                }
            }
            see.each(g, &mut |id| {
                let Some(n) = g.node_shared(id) else {
                    return Ok(true);
                };
                for (k, kid) in &keys {
                    if let Some(v) = kid.and_then(|kid| n.prop(kid)) {
                        if let Some(c) = want.get_mut(&Ident::written(k, &v)) {
                            *c += 1;
                        }
                    }
                }
                Ok(true)
            })?;
            for ((_, k, v), c) in pairs.iter().zip(counts.iter_mut()) {
                if c.is_none() {
                    *c = want.get(&Ident::written(k, v)).copied();
                }
            }
        }
        for ((_, k, v), c) in pairs.iter().zip(&counts) {
            let n = c.unwrap_or(0);
            if n != 1 {
                return Err(Error::Msg(format!(
                    "identity: {} is the value of {n} nodes that may be seen, so it would not name one; make {k} unique among them, or leave identity: out",
                    Ident::written(k, v)
                )));
            }
        }
        Ok(())
    }
}
