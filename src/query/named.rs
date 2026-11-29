//! Three algorithms by name that answer in slices (docs/EXTENSIONS.md,
//! "Answers in slices"): `louvain` (communities by modularity, with
//! levels), `ppr` (personalised PageRank from weighted seeds, the one
//! `context.retrieve` computes) and `steiner` (a small tree connecting
//! given nodes).
//!
//! Each computes its whole answer in every call and returns the rows
//! after its cursor, in an order documented as a key: `louvain` by node
//! id, `ppr` by mass then id, `steiner` by kind then id. A cursor names
//! the last row's key, so a continuation carries on from there whatever
//! changed in between, and its end row says `fresh: "stale"` when the
//! database moved (the cursor is sealed to the state its first slice
//! read, as every answer computed in the call is).

use crate::algo::{self, Adjacency};
use crate::ext::slices::{self, End};
use crate::ext::Args;
use crate::graph::{Dir, Error, Graph, Result, Tier};
use crate::ooc::StateVec;
use crate::value::Value;

use super::{label_of, CountedRows, QueryResult};

/// Rows a call gives of its own at most; one of the 10,000 is the end row.
const MAX_ROWS: usize = 9_999;

/// Run one of the three as an answer in slices: the cursor unsealed for
/// the body, the end row sealed after it.
pub(super) fn sliced(
    g: &mut Graph,
    name: &str,
    args: &[(String, Value)],
    dir: Dir,
    etype: Option<u32>,
    tier: Tier,
) -> Result<QueryResult> {
    let asked = Args(args.to_vec());
    let now = slices::now(g);
    let (a, start) = slices::unseal(name, &asked)?;
    if a.get("write").is_some() {
        return Err(Error::Msg(format!(
            "{name} does not write: it answers in slices; read its rows and SET what you need"
        )));
    }
    let mut r = match name {
        "louvain" => louvain(g, &a, dir, etype, tier)?,
        "ppr" => ppr(g, &a)?,
        _ => steiner(g, &a, dir, etype, tier)?,
    };
    slices::close(&mut r, name, &asked, start, now);
    Ok(r)
}

fn limit(a: &Args) -> Result<usize> {
    match a.get("limit") {
        None | Some(Value::Null) => Ok(MAX_ROWS),
        Some(v) => match v.as_i64() {
            Some(n) if n >= 1 => Ok((n as usize).min(MAX_ROWS)),
            _ => Err(Error::Msg(format!(
                "limit: {v} is not a number of rows; give 1 or more"
            ))),
        },
    }
}

fn end(r: &mut QueryResult, next: Option<Value>) {
    slices::finish(r, &End::more(next));
}

/// The identity keys (`identity: "code"` or a list, the first a node has
/// winning).
fn identity_keys(a: &Args) -> Vec<String> {
    a.strs("identity")
}

/// The value a node is known by: its first identity key's value.
fn identity_of(g: &Graph, keys: &[String], id: u64) -> Value {
    for k in keys {
        if let Some(v) = g.node_prop(id, k) {
            if v != Value::Null {
                return v;
            }
        }
    }
    Value::Null
}

/// Each position's rank when nodes are ordered by identity (the first key
/// a node has, then its value as the engine compares values), nodes
/// without one after them by id; None without `identity:`. With every
/// node identified, ranks follow content alone.
fn identity_rank<A: Adjacency + ?Sized>(
    g: &Graph,
    p: &A,
    ids: &dyn Fn(usize) -> u64,
    keys: &[String],
) -> Result<Option<StateVec<u64>>> {
    if keys.is_empty() {
        return Ok(None);
    }
    let n = p.len();
    let budget = (g.algorithm_memory() / 4).max(64 << 10) as usize;
    let mut s = crate::storage::extsort::Sorter::new(&g.temp_dir(), "identity-rank", budget)
        .map_err(Error::Io)?;
    for v in 0..n {
        crate::meter::step()?;
        let id = ids(v);
        let mut key = Vec::new();
        let found = keys.iter().enumerate().find_map(|(i, k)| {
            g.node_prop(id, k)
                .filter(|v| *v != Value::Null)
                .map(|v| (i, v))
        });
        match found {
            Some((i, val)) => {
                key.push(0);
                key.extend_from_slice(&(i as u32).to_be_bytes());
                crate::ext::structure::canonical(&mut key, Some(&val));
            }
            None => key.push(1),
        }
        key.extend_from_slice(&id.to_be_bytes());
        s.push(&key, &(v as u64).to_be_bytes()).map_err(Error::Io)?;
    }
    let mut rank = StateVec::new(n, 0u64);
    let mut sorted = s.finish().map_err(Error::Io)?;
    let mut r = 0u64;
    while let Some((_, v)) = sorted.next().map_err(Error::Io)? {
        crate::meter::step()?;
        rank.set(u64::from_be_bytes(v[..8].try_into().unwrap()) as usize, r);
        r += 1;
    }
    Ok(Some(rank))
}

// ------------------------------------------------------------------ louvain

fn louvain(
    g: &mut Graph,
    a: &Args,
    dir: Dir,
    etype: Option<u32>,
    tier: Tier,
) -> Result<QueryResult> {
    let g: &Graph = g;
    let iterations = a.usize("iterations", 50).clamp(1, 10_000) as u32;
    let max_levels = a.usize("levels", 32).clamp(1, 1_000) as u32;
    let summary = a.bool("summary", false);
    let keys = identity_keys(a);
    let limit = limit(a)?;
    let after = match a.get("after") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_i64().filter(|n| *n >= 0).ok_or_else(|| {
            Error::Msg(format!(
                "after: {v} is not where louvain's rows continue; pass back the end row's next as given"
            ))
        })? as u64),
    };
    let p = g.projection(dir, etype, None, tier);
    let mut rank = identity_rank(g, &p, &|v| p.id(v), &keys)?;
    let mut lv = algo::louvain(&p, rank.as_mut(), iterations, max_levels);
    drop(rank);
    crate::meter::check()?;
    let n = p.len();
    let levels = lv.levels.len();
    let pick = match a.get("level") {
        None | Some(Value::Null) => levels,
        Some(v) => match v.as_i64() {
            Some(l) if l >= 1 && (l as usize) <= levels => l as usize,
            _ => {
                return Err(Error::Msg(format!(
                    "level: {v} is not a level of this answer; it has levels 1 to {levels}"
                )))
            }
        },
    };
    let (top_count, top_q) = lv.levels.last().copied().unwrap_or((n as u64, 0.0));
    let mut rows: Vec<Vec<Value>> = Vec::new();
    let mut next = None;
    let columns: Vec<String> = if summary {
        for (i, (c, q)) in lv.levels.iter().enumerate() {
            rows.push(vec![
                Value::Int(i as i64 + 1),
                Value::Int(*c as i64),
                Value::Float(*q),
            ]);
        }
        vec!["level".into(), "communities".into(), "modularity".into()]
    } else {
        let mut from = 0usize;
        if let Some(after) = after {
            // the first position past `after`, by bisection (ids ascend)
            let (mut lo, mut hi) = (0usize, n);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if p.id(mid) <= after {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            from = lo;
        }
        for v in from..n {
            crate::meter::step()?;
            if rows.len() == limit {
                next = rows.last().map(|r: &Vec<Value>| r[0].clone());
                break;
            }
            let id = p.id(v);
            let path: Vec<Value> = (0..levels)
                .map(|l| Value::Int(lv.community(v, l) as i64))
                .collect();
            let mut row = vec![
                Value::Int(id as i64),
                path.get(pick.saturating_sub(1))
                    .cloned()
                    .unwrap_or(Value::Int(v as i64)),
                Value::List(path),
            ];
            if !keys.is_empty() {
                row.push(identity_of(g, &keys, id));
            }
            rows.push(row);
        }
        let mut c: Vec<String> = vec!["id".into(), "community".into(), "levels".into()];
        if !keys.is_empty() {
            c.push("identity".into());
        }
        c
    };
    let mut r = QueryResult::table(columns, rows);
    let mut msg = format!(
        "{levels} levels; the top has {top_count} communities, modularity {top_q:.6}{}; communities are by modularity, deterministic, not the best partition and not stable under small changes",
        if pick < levels {
            format!("; community is level {pick}'s")
        } else {
            String::new()
        }
    );
    if let Some(Value::Int(last)) = &next {
        msg.push_str(&format!("; more: CALL louvain again with after: {last}"));
    }
    r.message = Some(msg);
    end(&mut r, next);
    Ok(r)
}

// ---------------------------------------------------------------------- ppr

/// Seeds as given: ids (`12`, `"n12"`), or `[id, weight]` pairs, with
/// `weights:` beside a list of ids. Each seed once, the first time it is
/// given; every seed must exist and weigh more than nothing.
fn seeds(g: &Graph, a: &Args) -> Result<Vec<(u64, f64)>> {
    let items: Vec<Value> = match a.get("seeds") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::List(l)) => l.clone(),
        Some(v) => vec![v.clone()],
    };
    let weights: Vec<Value> = match a.get("weights") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::List(l)) => l.clone(),
        Some(v) => vec![v.clone()],
    };
    if !weights.is_empty() && weights.len() != items.len() {
        return Err(Error::Msg(format!(
            "weights: has {} values for {} seeds; give one weight per seed, or [id, weight] pairs as seeds:",
            weights.len(),
            items.len()
        )));
    }
    let one = |v: &Value| -> Option<u64> {
        match v {
            Value::Int(i) if *i >= 0 => Some(*i as u64),
            Value::Float(f) if *f >= 0.0 && f.fract() == 0.0 => Some(*f as u64),
            Value::Text(s) => {
                let s = s.trim();
                s.strip_prefix('n').unwrap_or(s).parse().ok()
            }
            _ => None,
        }
    };
    let mut out: Vec<(u64, f64)> = Vec::new();
    let mut seen = crate::types::id_set();
    for (i, item) in items.iter().enumerate() {
        let (id, w) = match item {
            Value::List(pair) if pair.len() == 2 => (one(&pair[0]), pair[1].as_f64()),
            v => (
                one(v),
                match weights.get(i) {
                    Some(w) => w.as_f64(),
                    None => Some(1.0),
                },
            ),
        };
        let id = id.ok_or_else(|| {
            Error::Msg(format!(
                "seeds: {item} is not a node id or an [id, weight] pair"
            ))
        })?;
        let w = w.filter(|w| w.is_finite() && *w > 0.0).ok_or_else(|| {
            Error::Msg(format!(
                "seeds: the weight of node {id} is not a number above 0"
            ))
        })?;
        if g.node(id).is_none() {
            return Err(Error::Msg(format!(
                "seeds: node {id} does not exist; pass ids of existing nodes"
            )));
        }
        if seen.insert(id) {
            out.push((id, w));
        }
    }
    if out.is_empty() {
        return Err(Error::Msg(
            "ppr needs seeds: node ids, or [id, weight] pairs".into(),
        ));
    }
    Ok(out)
}

fn ppr(g: &mut Graph, a: &Args) -> Result<QueryResult> {
    use crate::ext::context::{ppr as push, rank_score, Push, Walk};
    let g: &Graph = g;
    let seeds = seeds(g, a)?;
    let walk = Walk::from(g, a)?;
    let o = Push::from(g, a);
    let beta = a.f64("normalize", 1.0).clamp(0.0, 1.0);
    let limit = limit(a)?;
    // A cursor names (mass, id), the key of the order the rows come in.
    let after: Option<(f64, u64)> = match a.get("after") {
        None | Some(Value::Null) => None,
        Some(Value::Text(t)) => {
            let bad = || {
                Error::Msg(format!(
                    "after: '{t}' is not where ppr's rows continue; pass back the end row's next as given"
                ))
            };
            let (m, id) = t.split_once(':').ok_or_else(bad)?;
            let bits = u64::from_str_radix(m, 16).map_err(|_| bad())?;
            Some((f64::from_bits(bits), id.parse().map_err(|_| bad())?))
        }
        Some(v) => {
            return Err(Error::Msg(format!(
                "after: {v} is not where ppr's rows continue; pass back the end row's next as given"
            )))
        }
    };
    let (mass, capped) = push(g, &walk, &seeds, &o)?;
    // Mass is never negative, so its bits order as it does: (MAX - bits,
    // id) sorts by mass, highest first, then by id.
    let mut keyed: Vec<(u64, u64)> = Vec::with_capacity(mass.len());
    for (&id, m) in mass.iter() {
        crate::meter::step()?;
        let x = m.p + m.r;
        if x > 0.0 {
            keyed.push((u64::MAX - x.to_bits(), id));
        }
    }
    crate::meter::sort(&mut keyed);
    let all: Vec<(f64, u64)> = keyed
        .into_iter()
        .map(|(k, id)| (f64::from_bits(u64::MAX - k), id))
        .collect();
    let reached = all.len();
    let from = match after {
        None => 0,
        Some((m, id)) => all
            .iter()
            .position(|&(x, y)| x.total_cmp(&m).is_lt() || (x == m && y > id))
            .unwrap_or(all.len()),
    };
    let mut buf = Vec::new();
    let mut rows = Vec::new();
    let mut next = None;
    for &(x, id) in &all[from..] {
        if rows.len() == limit {
            let (lx, lid) = all[from + rows.len() - 1];
            next = Some(Value::Text(format!("{:016x}:{lid}", lx.to_bits())));
            break;
        }
        crate::meter::step()?;
        let m = &mass[&id];
        let score = rank_score(g, &walk, m, id, beta, o.max_fanout, &mut buf);
        rows.push(vec![
            Value::Int(id as i64),
            label_of(g, id),
            Value::Float(x),
            Value::Float(score),
            Value::Int(m.hops as i64),
        ]);
    }
    let mut r = QueryResult::table(
        vec![
            "id".into(),
            "node".into(),
            "mass".into(),
            "score".into(),
            "hops".into(),
        ],
        rows,
    );
    let mut msg = format!(
        "personalised PageRank from {} seeds by local push: {reached} nodes reached{}; mass is the estimate, score what context.retrieve ranks by",
        seeds.len(),
        if capped { " (the walk hit its memory cap)" } else { "" }
    );
    if let Some(Value::Text(t)) = &next {
        msg.push_str(&format!("; more: CALL ppr again with after: '{t}'"));
    }
    r.message = Some(msg);
    end(&mut r, next);
    Ok(r)
}

// ------------------------------------------------------------------ steiner

/// The order of a steiner answer's rows: its nodes, its edges, the given
/// nodes it cannot connect, the given ids that are no node.
const KINDS: [&str; 4] = ["node", "edge", "unreached", "missing"];

fn steiner(
    g: &mut Graph,
    a: &Args,
    dir: Dir,
    etype: Option<u32>,
    tier: Tier,
) -> Result<QueryResult> {
    let g: &Graph = g;
    let given = a.ids("nodes")?;
    if given.is_empty() {
        return Err(Error::Msg(
            "steiner needs nodes: the ids of the nodes to connect".into(),
        ));
    }
    let keys = identity_keys(a);
    let limit = limit(a)?;
    let after: Option<(usize, u64)> = match a.get("after") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let t = v.to_string();
            let bad = || {
                Error::Msg(format!(
                    "after: {v} is not where steiner's rows continue; pass back the end row's next as given"
                ))
            };
            let (k, id) = t.split_once(':').ok_or_else(bad)?;
            let k = KINDS.iter().position(|x| *x == k).ok_or_else(bad)?;
            Some((k, id.parse().map_err(|_| bad())?))
        }
    };
    let p = g.projection(dir, etype, None, tier);
    let mut terms = Vec::new();
    let mut missing: Vec<u64> = Vec::new();
    for &id in &given {
        crate::meter::step()?;
        match p.index_of(id) {
            Some(v) => terms.push(v),
            None => missing.push(id),
        }
    }
    missing.sort_unstable();
    missing.dedup();
    let mut rank = identity_rank(g, &p, &|v| p.id(v), &keys)?;
    // Among parallel edges, by type and properties, then id.
    let tie = |e: u64| -> u64 {
        let mut b = Vec::new();
        if let Some(t) = g.edge_type_name(e) {
            b.extend_from_slice(t.as_bytes());
        }
        b.push(0);
        let mut props = g.edge_props(e);
        props.sort_by(|x, y| x.0.cmp(&y.0));
        for (k, v) in props {
            b.extend_from_slice(k.as_bytes());
            b.push(0);
            crate::ext::structure::canonical(&mut b, Some(&v));
        }
        crate::ext::structure::sip128(&b) as u64
    };
    let st = algo::steiner(&p, &terms, rank.as_mut(), &tie).map_err(Error::Io)?;
    drop(rank);
    crate::meter::check()?;
    let given_set: std::collections::HashSet<u64> = given.iter().copied().collect();
    // (kind, id, row)
    let mut all: Vec<(usize, u64)> = Vec::new();
    for &v in &st.nodes {
        all.push((0, p.id(v)));
    }
    for &(_, _, e) in &st.edges {
        all.push((1, e));
    }
    for &v in &st.unreached {
        all.push((2, p.id(v)));
    }
    for &id in &missing {
        all.push((3, id));
    }
    let (nodes, edges, unreached) = (st.nodes.len(), st.edges.len(), st.unreached.len());
    drop(p);
    let from = match after {
        None => 0,
        Some(k) => all.iter().position(|x| *x > k).unwrap_or(all.len()),
    };
    let mut rows = Vec::new();
    let mut next = None;
    for &(k, id) in &all[from..] {
        if rows.len() == limit {
            let (lk, lid) = all[from + rows.len() - 1];
            next = Some(Value::Text(format!("{}:{lid}", KINDS[lk])));
            break;
        }
        let (f, t, ty) = if k == 1 {
            match g.edge(id) {
                Some(e) => (
                    Value::Int(e.from as i64),
                    Value::Int(e.to as i64),
                    Value::Text(g.edge_type_name(id).unwrap_or("").to_string()),
                ),
                None => (Value::Null, Value::Null, Value::Null),
            }
        } else {
            (Value::Null, Value::Null, Value::Null)
        };
        let mut row = vec![
            Value::Text(KINDS[k].into()),
            Value::Int(id as i64),
            f,
            t,
            ty,
            if k == 1 {
                Value::Null
            } else {
                Value::Bool(given_set.contains(&id))
            },
        ];
        if !keys.is_empty() {
            row.push(if k == 1 || k == 3 {
                Value::Null
            } else {
                identity_of(g, &keys, id)
            });
        }
        rows.push(row);
    }
    let rows = rows.into_iter().counted()?;
    let mut columns: Vec<String> = ["kind", "id", "from", "to", "type", "given"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    if !keys.is_empty() {
        columns.push("identity".into());
    }
    let mut r = QueryResult::table(columns, rows);
    let mut msg = format!(
        "a tree of {nodes} nodes and {edges} edges connects {} of the {} nodes given (Mehlhorn's construction: at most 2(1 - 1/l) times the fewest edges, l the leaves of a smallest tree)",
        terms_connected(&given_set, &all),
        given_set.len()
    );
    if unreached > 0 {
        msg.push_str(&format!(
            "; {unreached} cannot be connected to them (kind unreached)"
        ));
    }
    if !missing.is_empty() {
        msg.push_str(&format!("; {} are no node (kind missing)", missing.len()));
    }
    if let Some(Value::Text(t)) = &next {
        msg.push_str(&format!("; more: CALL steiner again with after: '{t}'"));
    }
    r.message = Some(msg);
    end(&mut r, next);
    Ok(r)
}

/// How many of the given nodes the tree holds.
fn terms_connected(given: &std::collections::HashSet<u64>, all: &[(usize, u64)]) -> usize {
    all.iter()
        .filter(|(k, id)| *k == 0 && given.contains(id))
        .count()
}
