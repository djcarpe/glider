//! Where `context.retrieve` starts from (G15): given seeds with weights,
//! handles by identity, and seeds from a vector search.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::rc::Rc;

use super::ident::Ident;
use super::scope::Scope;
use crate::ext::slices::{End, Reason};
use crate::ext::vector::{self, Metric, Of, Space, Target};
use crate::ext::Args;
use crate::graph::{Error, Graph, Result};
use crate::value::Value;

/// Where a seed came from, for the `seeds` column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Source {
    Given,
    Query,
    Vector,
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Source::Given => "given",
            Source::Query => "query",
            Source::Vector => "vector",
        }
    }
}

/// A node as a caller names it: an id (`12`, `"n12"`, `"12"`) or a handle
/// by identity (`'@code="P01"'`), which is looked up.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Name {
    Id(u64),
    Handle(String),
}

fn name_of(key: &str, v: &Value) -> Result<Name> {
    let bad = || {
        Error::Msg(format!(
            "{key}: expected node ids, nN or @key=value handles, got {v}"
        ))
    };
    match v {
        Value::Int(i) if *i >= 0 => Ok(Name::Id(*i as u64)),
        Value::Float(f)
            if f.is_finite()
                && *f >= 0.0
                && *f < 18_446_744_073_709_551_616.0
                && f.fract() == 0.0 =>
        {
            Ok(Name::Id(*f as u64))
        }
        Value::Text(s) => {
            let s = s.trim();
            if s.starts_with('@') {
                return Ok(Name::Handle(s.to_string()));
            }
            s.strip_prefix('n')
                .unwrap_or(s)
                .parse()
                .map(Name::Id)
                .map_err(|_| bad())
        }
        _ => Err(bad()),
    }
}

/// The nodes an option names, in order (repeats kept).
pub(super) fn names(a: &Args, key: &str) -> Result<Vec<Name>> {
    match a.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::List(items)) => items.iter().map(|v| name_of(key, v)).collect(),
        Some(v) => Ok(vec![name_of(key, v)?]),
    }
}

/// The key a handle names: `@key=...` or ``@`a key`=...``.
fn handle_key(h: &str) -> Option<String> {
    let rest = h.strip_prefix('@')?;
    if let Some(q) = rest.strip_prefix('`') {
        let mut key = String::new();
        let mut it = q.chars().peekable();
        while let Some(c) = it.next() {
            if c == '`' {
                if it.peek() == Some(&'`') {
                    it.next();
                    key.push('`');
                    continue;
                }
                return it.next().filter(|&c| c == '=').map(|_| key);
            }
            key.push(c);
        }
        return None;
    }
    let (k, _) = rest.split_once('=')?;
    (!k.is_empty()).then(|| k.to_string())
}

/// Resolve names to nodes that may be seen: an id stays an id (whether it
/// exists and may be seen is decided where it is used, as before); a
/// handle is every node that may be seen whose value of the handle's key,
/// written as handles write it, is the handle. One scan of what may be
/// seen, only when a handle is given. A handle that names nothing names
/// nothing (as an id that does not exist); one that names more than one
/// node is refused.
pub(super) fn resolve(
    g: &Graph,
    see: &Scope,
    key: &str,
    asked: &[Name],
) -> Result<HashMap<String, u64>> {
    let mut want: HashMap<String, Vec<u64>> = HashMap::new();
    let mut keys: Vec<(String, Option<u32>)> = Vec::new();
    let mut labels: Option<Vec<String>> = None;
    let mut scan = false;
    let mut scanned: std::collections::HashSet<String> = Default::default();
    for n in asked {
        if let Name::Handle(h) = n {
            let k = handle_key(h).ok_or_else(|| {
                Error::Msg(format!(
                    "{key}: '{h}' is not a handle; pass it as the text wrote it, @key=value"
                ))
            })?;
            if want.contains_key(h) {
                continue;
            }
            // by the indexes on the key, when every label a visible node
            // can carry has one; otherwise by a scan of what may be seen
            let ls = labels.get_or_insert_with(|| super::ident::labels_seen(g, see));
            let found = match super::ident::handle_value(h, &k) {
                Some(v) => super::ident::holders(g, see, ls, &k, &v)?,
                None => None,
            };
            match found {
                Some(ids) => {
                    want.insert(h.clone(), ids);
                }
                None => {
                    scan = true;
                    scanned.insert(h.clone());
                    if !keys.iter().any(|(x, _)| *x == k) {
                        let id = g.strings.lookup(&k);
                        keys.push((k, id));
                    }
                    want.insert(h.clone(), Vec::new());
                }
            }
        }
    }
    if want.is_empty() {
        return Ok(HashMap::new());
    }
    if scan {
        see.each(g, &mut |id| {
            let Some(n) = g.node_shared(id) else {
                return Ok(true);
            };
            for (k, kid) in &keys {
                if let Some(v) = kid.and_then(|kid| n.prop(kid)) {
                    if v == Value::Null {
                        continue;
                    }
                    let h = Ident::written(k, &v);
                    if scanned.contains(&h) {
                        if let Some(ids) = want.get_mut(&h) {
                            ids.push(id);
                        }
                    }
                }
            }
            Ok(true)
        })?;
    }
    let mut out = HashMap::new();
    for (h, ids) in want {
        match ids.len() {
            0 => {}
            1 => {
                out.insert(h, ids[0]);
            }
            n => {
                return Err(Error::Msg(format!(
                    "{key}: '{h}' is the value of {n} nodes that may be seen, so it names none of them; pass an nN handle, or make the value unique"
                )))
            }
        }
    }
    Ok(out)
}

/// The ids names resolve to, in order; a handle that names nothing is
/// left out, as an id that does not exist is when it is used.
pub(super) fn ids(names: &[Name], found: &HashMap<String, u64>) -> Vec<u64> {
    names
        .iter()
        .filter_map(|n| match n {
            Name::Id(id) => Some(*id),
            Name::Handle(h) => found.get(h).copied(),
        })
        .collect()
}

/// The given seeds with their weights (`weights:`, one a seed, in order;
/// 1 each without them). A weight must be a positive finite number: zero
/// would give a seed nothing to start with, and a negative or not-a-number
/// weight has no meaning. Weights are relative: they are divided by the
/// largest, so equal weights are each exactly 1, what an unweighted seed
/// weighs. A seed named twice keeps its first place; named twice with two
/// weights it is refused.
pub(super) fn given(g: &Graph, a: &Args, see: &Scope) -> Result<Vec<(u64, f64)>> {
    let asked = names(a, "seeds")?;
    let weights: Option<Vec<f64>> = match a.get("weights") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let items = match v {
                Value::List(items) => items.clone(),
                v => vec![v.clone()],
            };
            let mut ws = Vec::with_capacity(items.len());
            for (i, w) in items.iter().enumerate() {
                let x = match w {
                    Value::Int(i) => *i as f64,
                    Value::Float(f) => *f,
                    w => {
                        return Err(Error::Msg(format!(
                            "weights: expected numbers, got {w} for seed {}; give a positive number for each seed",
                            i + 1
                        )))
                    }
                };
                if !x.is_finite() || x <= 0.0 {
                    return Err(Error::Msg(format!(
                        "weights: seed {} has weight {}, and a weight must be a positive finite number; leave out a seed that should not count, and give the others their relative importance",
                        i + 1,
                        crate::value::Value::Float(x)
                    )));
                }
                ws.push(x);
            }
            if ws.len() != asked.len() {
                return Err(Error::Msg(format!(
                    "weights: gives {} weights for {} seeds; give one for each seed, in the same order",
                    ws.len(),
                    asked.len()
                )));
            }
            Some(ws)
        }
    };
    if let Some(ws) = &weights {
        for i in 0..asked.len() {
            for j in 0..i {
                if asked[i] == asked[j] && ws[i] != ws[j] {
                    return Err(Error::Msg(format!(
                        "seeds: seed {} is seed {} again with another weight; give each seed once, with the weight it should have",
                        j + 1,
                        i + 1
                    )));
                }
            }
        }
    }
    let found = resolve(g, see, "seeds", &asked)?;
    let max = weights
        .as_ref()
        .map(|ws| ws.iter().copied().fold(0.0f64, f64::max))
        .unwrap_or(1.0);
    let mut out = Vec::with_capacity(asked.len());
    for (i, n) in asked.iter().enumerate() {
        let id = match n {
            Name::Id(id) => *id,
            Name::Handle(h) => match found.get(h) {
                Some(&id) => id,
                None => continue,
            },
        };
        let w = weights.as_ref().map_or(1.0, |ws| ws[i] / max);
        out.push((id, w));
    }
    Ok(out)
}

/// What a vector search for seeds found.
pub(super) enum Found {
    /// Nodes with their weights, best first; the space searched; what the
    /// end row says about it.
    Seeds(Vec<(u64, f64)>, String, End),
    /// `fresh: "require"` and the space (or the vector searched from) is
    /// not fresh: the cannot-answer end row and why.
    Refused(End, String),
}

struct Best {
    score: f64,
    key: Rc<[u8]>,
    id: u64,
}

impl PartialEq for Best {
    fn eq(&self, o: &Self) -> bool {
        self.cmp(o) == Ordering::Equal
    }
}
impl Eq for Best {}
impl PartialOrd for Best {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
/// Greater is worse, so the heap's top is the one to drop: lower score,
/// then the higher key.
impl Ord for Best {
    fn cmp(&self, o: &Self) -> Ordering {
        o.score
            .total_cmp(&self.score)
            .then_with(|| self.key.cmp(&o.key))
    }
}

/// The weight a vector hit starts with, from its score: for `cosine` and
/// `dot` the score itself (a hit scoring 0 or less is not near and is not
/// a seed); for `l2`, whose score is the distance negated, 1 / (1 +
/// distance), in (0, 1].
pub(super) fn weight_of(metric: Metric, score: f64) -> f64 {
    match metric {
        Metric::L2 => 1.0 / (1.0 - score),
        _ => score,
    }
}

fn fresh_require(a: &Args) -> Result<bool> {
    match a.str("fresh").as_deref() {
        None | Some("report") => Ok(false),
        Some("require") => Ok(true),
        Some(o) => Err(Error::Msg(format!(
            "fresh: '{o}' is not one of report, require"
        ))),
    }
}

/// Seeds from a vector search in the same call: `vector_space:`, and the
/// query as `vector:` (a list of numbers) or `vector_of:` (a node whose
/// vector, in `vector_from:` or the same space, is the query), the
/// `vector_top:` (5) nearest. Only nodes that may be seen are candidates,
/// so a hidden node never takes a place among the nearest; the node
/// searched from is not one of them. Ties go to the lower id, or with
/// `identity:` the lower identity. None when no vector seeds are asked.
pub(super) fn search(
    g: &Graph,
    a: &Args,
    see: &Scope,
    ident: Option<&Ident>,
    facts: bool,
) -> Result<Option<Found>> {
    let asked =
        a.0.iter()
            .any(|(k, v)| k.starts_with("vector") && *v != Value::Null);
    let require = fresh_require(a)?;
    if !asked {
        if a.get("fresh").is_some_and(|v| *v != Value::Null) {
            return Err(Error::Msg(
                "fresh: says how fresh the vector space searched for seeds must be; give vector_space:, or leave fresh: out".into(),
            ));
        }
        return Ok(None);
    }
    let name = a.str("vector_space").ok_or_else(|| {
        Error::Msg("vector seeds need vector_space: (the space to search)".into())
    })?;
    let space = |n: &str| -> Result<Space> {
        vector::space(g, n).ok_or_else(|| {
            Error::Msg(format!(
                "there is no vector space '{n}'; CALL vector.spaces() lists them"
            ))
        })
    };
    let into = space(&name)?;
    if into.of != Of::Node {
        return Err(Error::Msg(format!(
            "space '{}' is about {}s, and seeds are nodes; search a node space",
            into.name,
            into.of.name()
        )));
    }
    let top = match a.get("vector_top") {
        None | Some(Value::Null) => 5,
        Some(Value::Int(n)) if (1..=9_999).contains(n) => *n as usize,
        _ => return Err(Error::Msg(
            "vector_top: give an integer from 1 to 9999 for how many nearest nodes become seeds"
                .into(),
        )),
    };
    let probes = match a.get("vector_probes") {
        None | Some(Value::Null) => None,
        Some(Value::Int(n)) if (1..=65536).contains(n) => Some(*n as usize),
        _ => {
            return Err(Error::Msg(
                "vector_probes: give an integer from 1 to 65536".into(),
            ))
        }
    };
    let given = a.get("vector").is_some_and(|v| *v != Value::Null);
    let of = names(a, "vector_of")?;
    let (q, from_node, from_state) = match (given, of.as_slice()) {
        (true, []) => {
            if a.get("vector_from").is_some_and(|v| *v != Value::Null) {
                return Err(Error::Msg(
                    "vector_from: names the space of vector_of:'s vector; with vector: give no vector_from:".into(),
                ));
            }
            let items = match a.get("vector") {
                Some(Value::List(items)) => items,
                _ => {
                    return Err(Error::Msg(
                        "vector: give the query vector as a list of numbers".into(),
                    ))
                }
            };
            let mut q = Vec::with_capacity(items.len());
            for x in items {
                q.push(match x {
                    Value::Int(i) => *i as f64,
                    Value::Float(f) => *f,
                    x => return Err(Error::Msg(format!("vector: expected numbers, got {x}"))),
                });
            }
            (vector::prepare(&into, &q)?, None, None)
        }
        (false, [n]) => {
            let from = match a.str("vector_from") {
                Some(f) => space(&f)?,
                None => into.clone(),
            };
            if let Some(why) = from.incomparable(&into) {
                return Err(Error::Msg(format!(
                    "vectors of space '{}' cannot be compared with those of '{}': they differ in {why}; vectors from different models or shapes are never compared",
                    from.name, into.name
                )));
            }
            let shown = match n {
                Name::Id(id) => format!("n{id}"),
                Name::Handle(h) => h.clone(),
            };
            let id = match n {
                Name::Id(id) => Some(*id),
                Name::Handle(h) => resolve(g, see, "vector_of", &of)?.get(h).copied(),
            }
            .filter(|&id| see.sees(g, id) && g.node(id).is_some());
            let got = id.and_then(|id| vector::get(g, &from, &Target::Id(id)).map(|v| (id, v)));
            let Some((id, (v, meta))) = got else {
                return Err(Error::Msg(format!(
                    "vector_of: {shown} has no vector in space '{}'; put one first, or pass vector:",
                    from.name
                )));
            };
            let state = vector::Judge::new(g, &from).judge(g, &id.to_be_bytes(), meta.revision);
            let q: Vec<f64> = v.iter().map(|x| *x as f64).collect();
            (vector::prepare(&into, &q)?, Some(id), Some(state))
        }
        (false, []) => {
            return Err(Error::Msg(
                "vector seeds need the query: vector: (a list of numbers) or vector_of: (a node whose vector is the query)".into(),
            ))
        }
        _ => {
            return Err(Error::Msg(
                "give one query for vector seeds: vector: or vector_of: (one node), not both".into(),
            ))
        }
    };
    // How the space stands, as `vector.search` says it (D4).
    let sees = |id: u64| see.sees(g, id);
    let keep: Option<&dyn Fn(u64) -> bool> = if see.on { Some(&sees) } else { None };
    let st = vector::standing(g, &into, require, false, from_state.as_ref(), keep)?;
    // Under a scope, what the space's record says about the database
    // (when it was recorded complete, whether anything at all has been
    // written since) moves with hidden writes: the end row gives it only
    // when asked for (`database_facts: true`), and otherwise a freshness
    // established for what may be seen (`fresh: "require"`), or unknown.
    let mut end = st.end;
    if !facts {
        end.revision = None;
        if !require {
            end.fresh = Some(crate::ext::slices::Freshness::Unknown);
        }
    }
    if let Some(why) = st.refusal {
        return Ok(Some(Found::Refused(
            End {
                reason: Some(Reason::Stale),
                ..end
            },
            why,
        )));
    }
    let key = |id: u64| -> Rc<[u8]> {
        match ident {
            Some(i) => i.key(g, id),
            None => Rc::from(&id.to_be_bytes()[..]),
        }
    };
    let hits = if let Some(probes) = probes {
        if into.metric != Metric::Cosine {
            return Err(Error::Msg(
                "vector_probes: indexed seeds require a cosine space".into(),
            ));
        }
        let opts = vector::Search {
            top,
            exclude: from_node.map(Target::Id),
            ..Default::default()
        };
        let allowed = |target: &Target| match target {
            Target::Id(id) => see.sees(g, *id),
            _ => false,
        };
        let found = if let Some(ident) = ident {
            let mut rank = |target: &Target| match target {
                Target::Id(id) => ident.key(g, *id).to_vec(),
                _ => Vec::new(),
            };
            vector::ann::search_ranked(g, &into, &q, &opts, probes, allowed, Some(&mut rank))?
        } else {
            vector::ann::search(g, &into, &q, &opts, probes, allowed)?
        };
        found
            .rows
            .into_iter()
            .filter_map(|(target, score)| match target {
                Target::Id(id) => Some((id, weight_of(into.metric, score))),
                _ => None,
            })
            .collect()
    } else {
        let mut heap: BinaryHeap<Best> = BinaryHeap::new();
        vector::each_score(g, &into, &q, &mut |id, score| {
            if Some(id) == from_node || !see.sees(g, id) {
                return Ok(true);
            }
            if heap.len() == top {
                let worst = heap.peek().unwrap();
                match score.total_cmp(&worst.score) {
                    Ordering::Less => return Ok(true),
                    Ordering::Equal if key(id) >= worst.key => return Ok(true),
                    _ => {}
                }
                heap.pop();
            }
            heap.push(Best {
                score,
                key: key(id),
                id,
            });
            Ok(true)
        })?;
        heap.into_sorted_vec()
            .into_iter()
            .map(|b| (b.id, weight_of(into.metric, b.score)))
            .collect()
    };
    let mut hits: Vec<(u64, f64)> = hits;
    hits.retain(|(_, w)| *w > 0.0);
    Ok(Some(Found::Seeds(hits, into.name.clone(), end)))
}

/// The end row of an answer that read no kept record: complete, with the
/// committed revision it read.
pub(super) fn plain_end(g: &Graph, facts: bool) -> End {
    End {
        revision: facts.then(|| g.revision()),
        ..End::complete()
    }
}
