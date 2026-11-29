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

use crate::ext::structure::notation::{self, Names};
use crate::graph::{Graph, Result};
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

    /// Fix the text's scope: the nodes the walk reached.
    pub fn scope(&mut self, g: &Graph, reached: &mut dyn Iterator<Item = u64>) -> Result<()> {
        self.names = Names::scoped(g, self.keys.clone(), Some(reached))?;
        Ok(())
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
