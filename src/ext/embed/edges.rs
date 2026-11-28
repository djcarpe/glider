//! `embed.edges`: a vector for each followed edge from its endpoints'
//! vectors in a source space and its type.
//!
//! With a and b the vectors of the edge's source and target (at unit
//! length when the source space is cosine or normalised), the edge's
//! vector is op(a, b) + type_weight T(type), where op is `mean` ((a+b)/2),
//! `hadamard` (a*b element by element) or `difference` (b-a, which keeps
//! the direction), and T(type) a random unit vector drawn from `seed:` and
//! the type's name, the same for every edge of the type. An edge one of
//! whose endpoints has no vector has none. An edge's vector changes with
//! the edge (its journal entry) and with its endpoints' vectors (source
//! vectors put since the base), which is what an update recomputes.

use super::*;

pub(super) struct Edges {
    def: Space,
    src: Space,
    types: Vec<String>,
    op: Op,
    type_weight: f64,
    seed: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Mean,
    Hadamard,
    Difference,
}

pub(super) fn edges(g: &Graph, a: &Args) -> Result<Edges> {
    let name = target_name(a)?;
    let src = source_arg(g, a, true)?.unwrap();
    let op = match a.str("op").map(|s| s.to_ascii_lowercase()).as_deref() {
        None | Some("mean") => Op::Mean,
        Some("hadamard") => Op::Hadamard,
        Some("difference") => Op::Difference,
        Some(o) => {
            return Err(Error::Msg(format!(
                "op: '{o}' is not one of mean, hadamard, difference"
            )))
        }
    };
    let type_weight = finite(a, "type_weight", 0.5)?;
    let seed = a.get("seed").and_then(|v| v.as_i64()).unwrap_or(0) as u64;
    let types = sorted(a.strs("types"));
    let config = Json::new()
        .s("algorithm", "edges")
        .raw("from", source_json(&src))
        .s(
            "op",
            match op {
                Op::Mean => "mean",
                Op::Hadamard => "hadamard",
                Op::Difference => "difference",
            },
        )
        .n("seed", seed as i64 as f64)
        .n("type_weight", type_weight)
        .list("types", &types)
        .done();
    let def = definition(
        &name,
        src.dims,
        src.metric,
        src.normalized,
        Of::Edge,
        Follows::Itself,
        Vec::new(),
        "edges",
        config,
        None,
        CODE_EDGES,
    );
    Ok(Edges {
        def,
        src,
        types,
        op,
        type_weight,
        seed,
    })
}

fn edge_mark(num: u32, id: u64) -> Vec<u8> {
    key(b'e', num, &id.to_be_bytes())
}

impl Edges {
    /// Compute edge `id`'s vector and put it, or remove the one it has.
    fn edge(
        &self,
        g: &mut Graph,
        run: &mut Run,
        cx: &mut Cx,
        follow: &Follow,
        id: u64,
    ) -> Result<()> {
        let Some(e) = g.edge_shared(id) else {
            return Ok(());
        };
        let t = Target::Id(id);
        let target = cx.target.clone();
        let unit_len = unit_source(&self.src);
        let v = if follow.ok(e.etype) {
            match (
                source_vector(g, &self.src, e.from, unit_len),
                source_vector(g, &self.src, e.to, unit_len),
            ) {
                (Some(a), Some(b)) => {
                    let mut v: Vec<f64> = match self.op {
                        Op::Mean => a.iter().zip(&b).map(|(x, y)| (x + y) / 2.0).collect(),
                        Op::Hadamard => a.iter().zip(&b).map(|(x, y)| x * y).collect(),
                        Op::Difference => a.iter().zip(&b).map(|(x, y)| y - x).collect(),
                    };
                    if self.type_weight != 0.0 {
                        let mut tv = vec![0.0; v.len()];
                        dense_unit(
                            key_hash(self.seed, b't', g.strings.name(e.etype).as_bytes()),
                            &mut tv,
                        );
                        for (x, y) in v.iter_mut().zip(&tv) {
                            *x += self.type_weight * y;
                        }
                    }
                    (!is_zero(&v)).then_some(v)
                }
                _ => None,
            }
        } else {
            None
        };
        run.recomputed += 1;
        match v {
            Some(v) => {
                run.written += 1;
                cx.out.vector(g, &target, t, v)?;
            }
            None => {
                if vector::has(g, &target, &t) {
                    run.removed += 1;
                    cx.out.remove(g, &target, t)?;
                }
            }
        }
        Ok(())
    }

    fn all(&self, g: &mut Graph, run: &mut Run, cx: &mut Cx, follow: &Follow) -> Result<bool> {
        loop {
            let from = if run.cursor.is_empty() {
                0
            } else {
                run.cursor_u64().saturating_add(1)
            };
            let ids = g.edges_from(from, SCAN);
            if ids.is_empty() {
                return Ok(true);
            }
            for id in ids {
                if !cx.take()? {
                    return Ok(false);
                }
                self.edge(g, run, cx, follow, id)?;
                run.cursor = id.to_be_bytes().to_vec();
            }
        }
    }

    /// The edges at every node whose source vector changed, into the set.
    fn at(&self, g: &mut Graph, run: &mut Run, cx: &mut Cx, follow: &Follow) -> Result<bool> {
        let prefix = key(b'a', run.num, &[]);
        loop {
            let after = (!run.cursor.is_empty()).then(|| key(b'a', run.num, &run.cursor));
            let batch = scan(g, &prefix, after.as_deref(), SCAN);
            if batch.is_empty() {
                return Ok(true);
            }
            for (k, _) in batch {
                if !cx.take()? {
                    return Ok(false);
                }
                let id = u64::from_be_bytes(k[5..13].try_into().unwrap());
                let mut es = Vec::new();
                g.for_each_adj(id, Dir::Both, None, |a| {
                    if follow.ok(a.etype) {
                        es.push(a.edge)
                    }
                });
                step(es.len() as u64)?;
                for e in es {
                    let m = edge_mark(run.num, e);
                    if !cx.out.pend.contains(&m) && g.ext_get(NS, &m).is_none() {
                        cx.out.put(g, m, Vec::new())?;
                    }
                }
                run.cursor = k[5..].to_vec();
            }
        }
    }

    fn marked(&self, g: &mut Graph, run: &mut Run, cx: &mut Cx, follow: &Follow) -> Result<bool> {
        let prefix = key(b'e', run.num, &[]);
        loop {
            let after = (!run.cursor.is_empty()).then(|| key(b'e', run.num, &run.cursor));
            let batch = scan(g, &prefix, after.as_deref(), SCAN);
            if batch.is_empty() {
                return Ok(true);
            }
            for (k, _) in batch {
                if !cx.take()? {
                    return Ok(false);
                }
                let id = u64::from_be_bytes(k[5..13].try_into().unwrap());
                run.affected += 1;
                self.edge(g, run, cx, follow, id)?;
                run.cursor = k[5..].to_vec();
            }
        }
    }
}

impl Job for Edges {
    fn procedure(&self) -> u8 {
        4
    }
    fn name(&self) -> &'static str {
        "edges"
    }
    fn definition(&self) -> &Space {
        &self.def
    }
    fn source(&self) -> Option<&Space> {
        Some(&self.src)
    }
    fn first(&self, update: bool) -> u8 {
        if update {
            P_COLLECT
        } else {
            P_EDGES
        }
    }
    fn advance(&self, g: &mut Graph, run: &mut Run, cx: &mut Cx) -> Result<bool> {
        let follow = Follow::new(g, &self.types, Dir::Both);
        loop {
            match run.phase {
                P_COLLECT => {
                    if !collect(g, run, cx, &[Kind::Edge], b'e')? {
                        return Ok(false);
                    }
                    run.affected = 0;
                    run.next(P_SOURCE);
                }
                P_SOURCE => {
                    if !collect_source(g, run, cx, b'a')? {
                        return Ok(false);
                    }
                    cx.out.flush_ext(g)?;
                    run.next(P_AT);
                }
                P_AT => {
                    if !self.at(g, run, cx, &follow)? {
                        return Ok(false);
                    }
                    cx.out.flush_ext(g)?;
                    run.affected = 0;
                    run.next(P_EDGES);
                }
                P_EDGES => {
                    let done = if run.update {
                        self.marked(g, run, cx, &follow)?
                    } else {
                        self.all(g, run, cx, &follow)?
                    };
                    return Ok(done);
                }
                _ => return Ok(true),
            }
        }
    }
}
