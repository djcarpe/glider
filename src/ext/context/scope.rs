//! What a caller of `context.retrieve` may see (G15).
//!
//! A scope is an allow-list: a node may be seen when it has one of
//! `scope_labels:` (when given) and its value of `scope_key:` is exactly
//! one of `scope_values:` (when given). Everything else is not there for
//! the call: not visited, not counted, not scored, not mentioned, and an
//! edge to it is not followed. The call then answers as it would on a copy
//! of the graph from which every node outside the scope had been deleted.
//!
//! Exact means the same value of the same type, bit for bit: `1` is not `1.0`, `0.0` is
//! not `-0.0`, and a list value matches nothing. The engine's own
//! comparison equates an integer with a float, which past 2^53 is not
//! exact, so it is not used here.

use std::cell::RefCell;

use crate::ext::Args;
use crate::graph::{Error, Graph, Result};
use crate::types::IdMap;
use crate::value::Value;

/// The options of `retrieve`, every one of them: a call that uses any
/// option G15 added is checked against this list, so that a misspelt
/// option (a scope above all) is refused instead of ignored. A call that
/// uses none of them is not checked, as before.
pub(super) const OPTIONS: &[&str] = &[
    "query",
    "seeds",
    "budget",
    "depth",
    "types",
    "type",
    "dir",
    "labels",
    "props",
    "exclude",
    "seen",
    "format",
    "alpha",
    "normalize",
    "max_chars",
    "max_fanout",
    "epsilon",
    "top",
    "label",
    "keys",
    "scan",
    // G15
    "weights",
    "scope_labels",
    "scope_key",
    "scope_values",
    "vector_space",
    "vector",
    "vector_of",
    "vector_from",
    "vector_top",
    "vector_probes",
    "vector_weight",
    "fresh",
    "identity",
    "data",
    "database_facts",
];

/// The options G15 added; `fresh` is not among them, since a call before
/// G15 could pass it (it was ignored, and still is unless a vector space
/// is searched).
const NEW: &[&str] = &[
    "weights",
    "scope_labels",
    "scope_key",
    "scope_values",
    "vector_space",
    "vector",
    "vector_of",
    "vector_from",
    "vector_top",
    "vector_probes",
    "vector_weight",
    "identity",
    "data",
    "database_facts",
];

/// Whether the call asks for anything G15 added: an option it added,
/// given a value other than null (`data: false` aside), or any option
/// whose name begins with `scope`. That one is the exception to "a call
/// that asks for nothing new is not checked": a misspelt scope
/// (`scope_lables:`) ignored would show what the caller meant to hide, so
/// it is refused instead.
pub(super) fn asks_new(a: &Args) -> bool {
    a.0.iter().any(|(k, v)| {
        if k.starts_with("scope") {
            return true;
        }
        if *v == Value::Null || (k == "data" && !v.truthy()) {
            return false;
        }
        NEW.contains(&k.as_str())
    })
}

/// Every option is one `retrieve` knows.
pub(super) fn check_options(a: &Args) -> Result<()> {
    for (k, _) in &a.0 {
        if !OPTIONS.contains(&k.as_str()) {
            let hint = if k.starts_with("scope") {
                "; a scope is scope_labels:, scope_key: and scope_values:"
            } else if k.starts_with("vector") {
                "; vector seeds are vector_space:, vector: or vector_of:, vector_from:, vector_top:, vector_probes: and vector_weight:"
            } else {
                ""
            };
            return Err(Error::Msg(format!(
                "retrieve has no option '{k}'{hint}; CALL context.help() lists them"
            )));
        }
    }
    Ok(())
}

/// What may be seen.
#[derive(Clone, Debug, Default)]
pub(super) struct Scope {
    /// False: everything may be seen (no scope given); nothing is checked.
    pub on: bool,
    /// Some: a node needs one of these labels (string ids; a name the
    /// database has never seen is `u32::MAX`, which no node has).
    labels: Option<Vec<u32>>,
    /// Some: a node's value of this key (its string id, `None` when the
    /// database has never seen the key) must be one of `values`.
    key: Option<Option<u32>>,
    /// The allowed values.
    values: Vec<Value>,
    /// The label names, for scanning their members.
    pub label_names: Vec<String>,
    /// The key's name.
    key_name: Option<String>,
    /// What the walk has asked already (a node is asked once for each
    /// adjacency entry that reaches it), up to [`REMEMBER`] nodes.
    known: RefCell<IdMap<bool>>,
}

/// The most nodes a call remembers the answer for.
const REMEMBER: usize = 1 << 20;

/// The same value of the same type, bit for bit for a float: what
/// the encoding `structure` compares values by makes alike.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Float(x), Value::Float(y)) => {
            x.to_bits() == y.to_bits() || (x.is_nan() && y.is_nan())
        }
        (Value::Text(x), Value::Text(y)) => x == y,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        _ => false,
    }
}

impl Scope {
    pub fn from(g: &Graph, a: &Args) -> Result<Scope> {
        let mut s = Scope::default();
        let present = |k: &str| a.get(k).is_some_and(|v| *v != Value::Null);
        if present("scope_labels") {
            let names = match a.get("scope_labels") {
                Some(Value::List(items)) => items
                    .iter()
                    .map(|v| match v {
                        Value::Text(t) => Ok(t.clone()),
                        v => Err(Error::Msg(format!(
                            "scope_labels: expected label names, got {v}"
                        ))),
                    })
                    .collect::<Result<Vec<String>>>()?,
                Some(Value::Text(t)) => vec![t.clone()],
                Some(v) => {
                    return Err(Error::Msg(format!(
                        "scope_labels: expected a label name or a list of them, got {v}"
                    )))
                }
                None => unreachable!(),
            };
            if names.is_empty() {
                return Err(Error::Msg(
                    "scope_labels: [] lets nothing be seen; name the labels that may be seen, or leave it out".into(),
                ));
            }
            s.labels = Some(
                names
                    .iter()
                    .map(|n| g.strings.lookup(n).unwrap_or(u32::MAX))
                    .collect(),
            );
            s.label_names = names;
            s.on = true;
        }
        match (present("scope_key"), present("scope_values")) {
            (false, false) => {}
            (true, false) | (false, true) => {
                return Err(Error::Msg(
                    "a scope by value needs both scope_key: (the property) and scope_values: (the values that may be seen)".into(),
                ))
            }
            (true, true) => {
                let key = match a.get("scope_key") {
                    Some(Value::Text(k)) => k.clone(),
                    Some(v) => {
                        return Err(Error::Msg(format!(
                            "scope_key: expected a property name, got {v}"
                        )))
                    }
                    None => unreachable!(),
                };
                let values = match a.get("scope_values") {
                    Some(Value::List(items)) => items.clone(),
                    Some(v) => vec![v.clone()],
                    None => unreachable!(),
                };
                if values.is_empty() {
                    return Err(Error::Msg(
                        "scope_values: [] lets nothing be seen; give the values that may be seen, or leave the scope by value out".into(),
                    ));
                }
                for v in &values {
                    if matches!(v, Value::Null | Value::List(_)) {
                        return Err(Error::Msg(format!(
                            "scope_values: each value must be a text, a number or a boolean, matched exactly; got {v}"
                        )));
                    }
                }
                s.key = Some(g.strings.lookup(&key));
                s.key_name = Some(key);
                s.values = values;
                s.on = true;
            }
        }
        Ok(s)
    }

    /// What the scope is, as bytes that are the same exactly when two
    /// scopes let the same nodes be seen by their definition: the labels
    /// sorted and once each, the key, the values exactly encoded, sorted
    /// and once each. The key of its kept statistics.
    pub fn canonical(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let put = |b: &[u8], out: &mut Vec<u8>| {
            out.extend_from_slice(&(b.len() as u32).to_be_bytes());
            out.extend_from_slice(b);
        };
        let mut labels = self.label_names.clone();
        labels.sort();
        labels.dedup();
        out.push(self.labels.is_some() as u8);
        out.extend_from_slice(&(labels.len() as u32).to_be_bytes());
        for l in &labels {
            put(l.as_bytes(), &mut out);
        }
        match &self.key_name {
            None => out.push(0),
            Some(k) => {
                out.push(1);
                put(k.as_bytes(), &mut out);
                let mut vs: Vec<Vec<u8>> = self
                    .values
                    .iter()
                    .map(|v| {
                        let mut b = Vec::new();
                        crate::ext::structure::exact(&mut b, v);
                        b
                    })
                    .collect();
                vs.sort();
                vs.dedup();
                out.extend_from_slice(&(vs.len() as u32).to_be_bytes());
                for v in &vs {
                    put(v, &mut out);
                }
            }
        }
        out
    }
}

/// The scope a [`Scope::canonical`] form describes, for judging node
/// images (labels and properties by name) as a write hook sees them.
pub(crate) fn image(b: &[u8]) -> Option<Image> {
    let mut at = 0usize;
    let u32_at = |at: &mut usize| -> Option<u32> {
        let v = u32::from_be_bytes(b.get(*at..*at + 4)?.try_into().ok()?);
        *at += 4;
        Some(v)
    };
    let bytes = |at: &mut usize| -> Option<Vec<u8>> {
        let n = u32_at(at)? as usize;
        let v = b.get(*at..*at + n)?.to_vec();
        *at += n;
        Some(v)
    };
    let has_labels = *b.first()? == 1;
    at += 1;
    let n = u32_at(&mut at)?;
    let mut labels = Vec::new();
    for _ in 0..n {
        labels.push(String::from_utf8(bytes(&mut at)?).ok()?);
    }
    let mut key = None;
    let mut values = Vec::new();
    match *b.get(at)? {
        0 => at += 1,
        _ => {
            at += 1;
            key = Some(String::from_utf8(bytes(&mut at)?).ok()?);
            let n = u32_at(&mut at)?;
            for _ in 0..n {
                values.push(bytes(&mut at)?);
            }
        }
    }
    (at == b.len()).then_some(Image {
        labels: has_labels.then_some(labels),
        key,
        values,
    })
}

impl Scope {
    /// Whether node `id` may be seen (and exists).
    #[inline]
    pub fn sees(&self, g: &Graph, id: u64) -> bool {
        !self.on || self.remembered(g, id)
    }

    fn remembered(&self, g: &Graph, id: u64) -> bool {
        if let Some(&k) = self.known.borrow().get(&id) {
            return k;
        }
        let k = self.check(g, id);
        let mut known = self.known.borrow_mut();
        if known.len() < REMEMBER {
            known.insert(id, k);
        }
        k
    }

    fn check(&self, g: &Graph, id: u64) -> bool {
        let Some(n) = g.node_shared(id) else {
            return false;
        };
        if let Some(ls) = &self.labels {
            if !ls.iter().any(|&l| n.has_label(l)) {
                return false;
            }
        }
        if let Some(key) = self.key {
            let Some(v) = key.and_then(|k| n.prop(k)) else {
                return false;
            };
            if !self.values.iter().any(|x| same(x, &v)) {
                return false;
            }
        }
        true
    }

    /// Every node that may be seen, each once: label by label in id order
    /// from the scope's labels' members when it has labels, every node in
    /// id order otherwise; `f` false stops. A node looked at is a step.
    pub fn each(&self, g: &Graph, f: &mut dyn FnMut(u64) -> Result<bool>) -> Result<()> {
        let labels: Vec<Option<u32>> = match &self.labels {
            Some(ls) => ls.iter().map(|&l| Some(l)).collect(),
            None => vec![None],
        };
        let mut err = None;
        let mut stop = false;
        for (i, &l) in labels.iter().enumerate() {
            if l == Some(u32::MAX) {
                continue;
            }
            let mut from = 0u64;
            loop {
                let mut last = None;
                let r = g.scan_nodes(l, from, 4096, &mut |id| {
                    last = Some(id);
                    if let Err(e) = crate::meter::step() {
                        err = Some(e);
                        return false;
                    }
                    // a node with an earlier scope label was given already
                    if labels[..i]
                        .iter()
                        .any(|&p| p.is_some_and(|p| g.has_label(id, p)))
                    {
                        return true;
                    }
                    if !self.check(g, id) {
                        return true;
                    }
                    match f(id) {
                        Ok(true) => true,
                        Ok(false) => {
                            stop = true;
                            false
                        }
                        Err(e) => {
                            err = Some(e);
                            false
                        }
                    }
                });
                if let Some(e) = err.take() {
                    return Err(e);
                }
                if stop {
                    return Ok(());
                }
                match (r, last) {
                    (Some((4096, _)), Some(l)) => from = l + 1,
                    _ => break,
                }
            }
        }
        Ok(())
    }
}

/// A scope as a write hook judges it: by the names in a node's image.
pub(crate) struct Image {
    labels: Option<Vec<String>>,
    key: Option<String>,
    /// Exactly encoded.
    values: Vec<Vec<u8>>,
}

impl Image {
    pub(crate) fn sees(&self, labels: &[String], props: &[(String, Value)]) -> bool {
        if let Some(ls) = &self.labels {
            if !labels.iter().any(|l| ls.contains(l)) {
                return false;
            }
        }
        if let Some(k) = &self.key {
            let Some((_, v)) = props.iter().find(|(pk, _)| pk == k) else {
                return false;
            };
            if matches!(v, Value::Null | Value::List(_)) {
                return false;
            }
            let mut b = Vec::new();
            crate::ext::structure::exact(&mut b, v);
            if !self.values.contains(&b) {
                return false;
            }
        }
        true
    }
}
