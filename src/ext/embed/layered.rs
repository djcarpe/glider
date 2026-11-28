//! `embed.fastrp` and `embed.propagate`: vectors made layer by layer, each
//! node's from its neighbours' at the layer before.
//!
//! **FastRP** (Chen et al., "Fast and Accurate Network Embeddings via Very
//! Sparse Random Projection", 2019). For each node v:
//!
//! - the start N0(v) is a very sparse random vector R(v) (each element +1
//!   or -1 with probability 1/(2s) each, else 0, drawn from `seed:` and the
//!   node: its id, or with `identity:` its identity value, or with
//!   `start: "labels"` its label names), taken at unit length; with
//!   `from:`, mixed with the node's vector there: unit((1 - mix) R + mix F)
//!   when it has one; then scaled by deg(v)^normalization (the degree
//!   normalisation of the paper; degree counts followed edges, 0 counts as
//!   1);
//! - layer k (1..iterations): N_k(v) = unit(sum of N_{k-1}(u) over the
//!   followed edges (v, u)), zero when there are none. Averaging and
//!   summing differ only in length, which unit length removes;
//! - the vector: unit(self_weight unit(N0(v)) + sum_k weights[k-1] N_k(v)),
//!   or unit(N0(v)) when that sum is zero (a node with no followed edges).
//!
//! **Propagate.** H0(v) is v's vector in the source space (none: zero);
//! H_k(v) the mean of H_{k-1}(u) over the followed edges (v, u) whose far
//! end has one, weighted by `type_weights:`; the vector is the sum over
//! hops of weights[k] g(H_k(v)), where g is unit length in a cosine or
//! normalised source and nothing otherwise. A node with nothing within
//! reach has no vector.
//!
//! **Arithmetic.** Sums are loops in a fixed order (a node's edges as
//! `Follow::each` gives them), in 64-bit floats; every iterate is stored as
//! 32-bit floats between layers, the same whether a run stops between two
//! nodes or not, so a run in pieces, a run in one call and an update give
//! the same bits. The degree exponent is one of -1, -0.5, 0, 0.5, 1, so it
//! is computed with a square root and a division, which are correctly
//! rounded on every target (a general power is not).
//!
//! **Updates.** A node's vector depends on the nodes within `iterations`
//! hops along the followed direction (their starts, degrees and, with
//! `from:`, source vectors) and on the edges between them. The nodes
//! changed since the base (the journal's node and adjacency entries, and
//! source vectors put since) are the reach set at distance 0; widening it
//! `iterations` times against the followed direction gives every node
//! whose vector can have changed (a shortest path from such a node to a
//! changed one runs over unchanged edges, so the old graph and the new
//! agree on it). Their vectors need the layers below them on the nodes up
//! to `iterations - 1` hops further along, which is the second set; the
//! layers are computed over it alone, from the same per-node function.

use super::*;

pub(super) struct Layered {
    procedure: u8,
    def: Space,
    src: Option<Space>,
    types: Vec<String>,
    dir: Dir,
    labels: Vec<String>,
    /// Iterations (fastrp) or hops (propagate).
    k: u8,
    /// fastrp: one weight a layer from 1; propagate: one a hop from 0.
    weights: Vec<f64>,
    self_weight: f64,
    /// The degree exponent, as twice its value (-2..=2).
    beta2: i8,
    sparsity: u64,
    seed: u64,
    start_labels: bool,
    identity: Vec<String>,
    mix: f64,
    type_weights: Vec<(String, f64)>,
}

fn labels_and_types(a: &Args) -> (Vec<String>, Vec<String>) {
    (sorted(a.strs("labels")), sorted(a.strs("types")))
}

pub(super) fn fastrp(g: &Graph, a: &Args) -> Result<Layered> {
    let name = target_name(a)?;
    let src = source_arg(g, a, false)?;
    let dims = match &src {
        Some(s) => {
            let d = int_in(a, "dims", s.dims as u64, 1, vector::MAX_DIMS as u64)? as usize;
            if d != s.dims {
                return Err(Error::Msg(format!(
                    "dims: a start mixed from space '{}' has its {} dimensions; leave dims out or give {}",
                    s.name, s.dims, s.dims
                )));
            }
            d
        }
        None => int_in(a, "dims", 128, 1, vector::MAX_DIMS as u64)? as usize,
    };
    let k = int_in(a, "iterations", 3, 1, 16)? as u8;
    let weights = match floats(a, "weights")? {
        None => vec![1.0; k as usize],
        Some(w) if w.len() == k as usize => w,
        Some(w) => {
            return Err(Error::Msg(format!(
                "weights: give one weight for each of the {k} iterations, got {}",
                w.len()
            )))
        }
    };
    let self_weight = finite(a, "self_weight", 0.0)?;
    let beta = finite(a, "normalization", 0.0)?;
    let beta2 = match beta {
        b if b == -1.0 => -2,
        b if b == -0.5 => -1,
        b if b == 0.0 => 0,
        b if b == 0.5 => 1,
        b if b == 1.0 => 2,
        b => {
            return Err(Error::Msg(format!(
                "normalization: {b} is not one of -1, -0.5, 0, 0.5, 1 (powers computed with a square root and a division, the same on every target)"
            )))
        }
    };
    let sparsity = int_in(a, "sparsity", 3, 1, 1_000_000)?;
    let seed = a.get("seed").and_then(|v| v.as_i64()).unwrap_or(0) as u64;
    let start_labels = match a.str("start").map(|s| s.to_ascii_lowercase()).as_deref() {
        None | Some("node") => false,
        Some("labels") => true,
        Some(s) => {
            return Err(Error::Msg(format!(
                "start: '{s}' is not one of node, labels"
            )))
        }
    };
    let identity = a.strs("identity");
    let mix = match &src {
        Some(_) => finite(a, "mix", 0.5)?,
        None => {
            if a.get("mix").is_some() {
                return Err(Error::Msg(
                    "mix: says how much of the start comes from the space named by from:, so give from: too".into(),
                ));
            }
            0.0
        }
    };
    if !(0.0..=1.0).contains(&mix) {
        return Err(Error::Msg(format!("mix: expected 0 to 1, got {mix}")));
    }
    let dir = dir_arg(a, Dir::Both)?;
    let (labels, types) = labels_and_types(a);
    let config = Json::new()
        .s("algorithm", "fastrp")
        .u("dims", dims as u64)
        .s("dir", dir_name(dir))
        .raw("from", src.as_ref().map_or("null".into(), source_json))
        .list("identity", &identity)
        .u("iterations", k as u64)
        .list("labels", &labels)
        .n("mix", mix)
        .n("normalization", beta)
        .n("seed", seed as i64 as f64)
        .n("self_weight", self_weight)
        .u("sparsity", sparsity)
        .s("start", if start_labels { "labels" } else { "node" })
        .list("types", &types)
        .nums("weights", &weights)
        .done();
    let def = definition(
        &name,
        dims,
        Metric::Cosine,
        true,
        Of::Node,
        Follows::Edges,
        labels.clone(),
        "fastrp",
        config,
        None,
        CODE_FASTRP,
    );
    Ok(Layered {
        procedure: 1,
        def,
        src,
        types,
        dir,
        labels,
        k,
        weights,
        self_weight,
        beta2,
        sparsity,
        seed,
        start_labels,
        identity,
        mix,
        type_weights: Vec::new(),
    })
}

pub(super) fn propagate(g: &Graph, a: &Args) -> Result<Layered> {
    let name = target_name(a)?;
    let src = source_arg(g, a, true)?.unwrap();
    let k = int_in(a, "hops", 2, 1, 16)? as u8;
    let weights = match floats(a, "weights")? {
        None => (0..=k as i32).map(|i| 0.5f64.powi(i)).collect(),
        Some(w) if w.len() == k as usize + 1 => w,
        Some(w) => {
            return Err(Error::Msg(format!(
                "weights: give one weight for the node itself and one for each of the {k} hops ({}), got {}",
                k + 1,
                w.len()
            )))
        }
    };
    let mut type_weights = Vec::new();
    for item in match a.get("type_weights") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::List(l)) => l.clone(),
        Some(v) => {
            return Err(Error::Msg(format!(
                "type_weights: expected a list of [type, weight] pairs, got {v}"
            )))
        }
    } {
        match &item {
            Value::List(p) if p.len() == 2 => {
                let w = p[1].as_f64().filter(|w| w.is_finite() && *w > 0.0);
                match (&p[0], w) {
                    (Value::Text(t), Some(w)) => type_weights.push((t.clone(), w)),
                    _ => {
                        return Err(Error::Msg(format!(
                        "type_weights: expected [type, weight] with a weight above 0, got {item}"
                    )))
                    }
                }
            }
            _ => {
                return Err(Error::Msg(format!(
                    "type_weights: expected [type, weight] pairs, got {item}"
                )))
            }
        }
    }
    type_weights.sort_by(|x, y| x.0.cmp(&y.0));
    type_weights.dedup_by(|x, y| x.0 == y.0);
    let dir = dir_arg(a, Dir::Both)?;
    let (labels, types) = labels_and_types(a);
    let tw: Vec<String> = type_weights
        .iter()
        .map(|(t, w)| format!("[{},{}]", Value::Text(t.clone()).to_json(), num(*w)))
        .collect();
    let config = Json::new()
        .s("algorithm", "propagate")
        .s("dir", dir_name(dir))
        .raw("from", source_json(&src))
        .u("hops", k as u64)
        .list("labels", &labels)
        .raw("type_weights", format!("[{}]", tw.join(",")))
        .list("types", &types)
        .nums("weights", &weights)
        .done();
    let def = definition(
        &name,
        src.dims,
        src.metric,
        src.normalized,
        Of::Node,
        Follows::Edges,
        labels.clone(),
        "propagate",
        config,
        Some(&src),
        CODE_PROPAGATE,
    );
    Ok(Layered {
        procedure: 2,
        def,
        src: Some(src),
        types,
        dir,
        labels,
        k,
        weights,
        self_weight: 0.0,
        beta2: 0,
        sparsity: 3,
        seed: 0,
        start_labels: false,
        identity: Vec::new(),
        mix: 0.0,
        type_weights,
    })
}

fn row_key(num: u32, slot: u8, id: u64) -> Vec<u8> {
    let mut rest = [0u8; 9];
    rest[0] = slot;
    rest[1..].copy_from_slice(&id.to_be_bytes());
    key(b'w', num, &rest)
}

/// What one call needs beside the job: the edges followed, the nodes
/// selected, the weight of each edge type.
struct Ctx {
    follow: Follow,
    select: Select,
    type_weight: Vec<f64>,
}

impl Layered {
    fn fastrp(&self) -> bool {
        self.procedure == 1
    }

    fn ctx(&self, g: &Graph) -> Ctx {
        let mut type_weight = vec![1.0; g.strings.len()];
        for (t, w) in &self.type_weights {
            if let Some(i) = g.strings.lookup(t) {
                type_weight[i as usize] = *w;
            }
        }
        Ctx {
            follow: Follow::new(g, &self.types, self.dir),
            select: Select::new(g, &self.labels),
            type_weight,
        }
    }

    /// The random start of a node, before the degree scaling.
    fn start_key(&self, g: &Graph, id: u64) -> u64 {
        if self.start_labels {
            let mut names: Vec<&str> = g
                .node_shared(id)
                .map(|n| {
                    n.labels()
                        .iter()
                        .map(|&l| g.strings.name(l))
                        .collect::<Vec<&str>>()
                })
                .unwrap_or_default();
            names.sort_unstable();
            names.dedup();
            return key_hash(self.seed, b'l', names.join("\0").as_bytes());
        }
        match identity_of(g, &self.identity, id) {
            Some((k, v)) => {
                let mut b = k.into_bytes();
                b.push(0);
                b.extend_from_slice(v.to_json().as_bytes());
                key_hash(self.seed, b'i', &b)
            }
            None => key_hash(self.seed, b'n', &id.to_be_bytes()),
        }
    }

    /// N0 of fastrp, or H0 of propagate (None: zero).
    fn layer0(&self, g: &Graph, cx: &Ctx, id: u64) -> Option<Vec<f64>> {
        let d = self.def.dims;
        if !self.fastrp() {
            return source_vector(g, self.src.as_ref().unwrap(), id, false);
        }
        let mut r = vec![0.0; d];
        sparse(self.start_key(g, id), self.sparsity, &mut r);
        unit(&mut r);
        if let Some(f) = self
            .src
            .as_ref()
            .and_then(|s| source_vector(g, s, id, true))
        {
            let mut m: Vec<f64> = r
                .iter()
                .zip(&f)
                .map(|(x, y)| (1.0 - self.mix) * x + self.mix * y)
                .collect();
            if unit(&mut m) {
                r = m;
            }
        }
        if self.beta2 != 0 {
            let deg = cx.follow.degree(g, id).max(1) as f64;
            let f = match self.beta2 {
                -2 => 1.0 / deg,
                -1 => 1.0 / deg.sqrt(),
                1 => deg.sqrt(),
                _ => deg,
            };
            for x in r.iter_mut() {
                *x *= f;
            }
        }
        Some(r)
    }

    /// A node's iterate at layer `k` (1..), as stored by the layer that
    /// wrote it; zero rows are stored too, so an absent row is a fault.
    fn row(&self, g: &Graph, num: u32, k: u8, id: u64, out: &mut [f64]) -> Result<()> {
        let b = g.ext_get(NS, &row_key(num, k % 2, id));
        match b {
            Some(b) if unpack32(&b, out) => Ok(()),
            _ => Err(Error::Msg(format!(
                "the run has no layer {k} row for node {id}; CALL embed.cancel and run it again"
            ))),
        }
    }

    /// The layer below's value at `u`, for layer `k`.
    fn below(&self, g: &Graph, cx: &Ctx, num: u32, k: u8, u: u64) -> Result<Option<Vec<f64>>> {
        if k == 1 {
            return Ok(self.layer0(g, cx, u));
        }
        let mut v = vec![0.0; self.def.dims];
        self.row(g, num, k - 1, u, &mut v)?;
        Ok((!is_zero(&v)).then_some(v))
    }

    /// The contribution of a layer to the weighted sum.
    fn term(&self, h: &[f64]) -> Vec<f64> {
        let mut t = h.to_vec();
        if !self.fastrp() && unit_source(self.src.as_ref().unwrap()) {
            unit(&mut t);
        }
        t
    }

    /// Compute node `id` at layer `k`: store its iterate and the weighted
    /// sum, or at the last layer its vector.
    fn node(
        &self,
        g: &mut Graph,
        run: &mut Run,
        cx: &mut Cx,
        c: &Ctx,
        k: u8,
        id: u64,
    ) -> Result<()> {
        let d = self.def.dims;
        let mut nb: Vec<(u64, u32)> = Vec::new();
        c.follow.each(g, id, false, |a| nb.push((a.other, a.etype)));
        step(nb.len() as u64)?;
        let mut sum = vec![0.0f64; d];
        let mut wsum = 0.0f64;
        for &(u, t) in &nb {
            let Some(v) = self.below(g, c, run.num, k, u)? else {
                continue;
            };
            let w = if self.fastrp() {
                1.0
            } else {
                c.type_weight.get(t as usize).copied().unwrap_or(1.0)
            };
            for (s, x) in sum.iter_mut().zip(&v) {
                *s += w * x;
            }
            wsum += w;
        }
        let h = if self.fastrp() {
            if !unit(&mut sum) {
                sum.iter_mut().for_each(|x| *x = 0.0);
            }
            sum
        } else if wsum > 0.0 {
            sum.iter().map(|x| x / wsum).collect()
        } else {
            vec![0.0; d]
        };
        // The weighted sum so far.
        let mut acc = if k == 1 {
            if self.fastrp() {
                let mut s0 = vec![0.0; d];
                if self.self_weight != 0.0 {
                    if let Some(mut z) = self.layer0(g, c, id) {
                        unit(&mut z);
                        for (a, x) in s0.iter_mut().zip(&z) {
                            *a = self.self_weight * x;
                        }
                    }
                }
                s0
            } else {
                let mut s0 = vec![0.0; d];
                if let Some(h0) = self.layer0(g, c, id) {
                    let t = self.term(&h0);
                    for (a, x) in s0.iter_mut().zip(&t) {
                        *a = self.weights[0] * x;
                    }
                }
                s0
            }
        } else {
            let mut a = vec![0.0; d];
            self.row_acc(g, run.num, id, &mut a)?;
            a
        };
        let wk = if self.fastrp() {
            self.weights[k as usize - 1]
        } else {
            self.weights[k as usize]
        };
        if !is_zero(&h) {
            let t = self.term(&h);
            for (a, x) in acc.iter_mut().zip(&t) {
                *a += wk * x;
            }
        }
        if k < self.k {
            cx.out.put(g, row_key(run.num, k % 2, id), pack32(&h))?;
            cx.out.put(g, row_key(run.num, 2, id), pack32(&acc))?;
            return Ok(());
        }
        // The last layer: the vector.
        run.recomputed += 1;
        let t = Target::Id(id);
        let vector = if self.fastrp() {
            if is_zero(&acc) {
                let mut z = self.layer0(g, c, id).unwrap_or_else(|| vec![0.0; d]);
                unit(&mut z);
                Some(z)
            } else {
                Some(acc)
            }
        } else {
            (!is_zero(&acc)).then_some(acc)
        };
        let target = cx.target.clone();
        match vector.filter(|_| c.select.picks(g, id)) {
            Some(v) => {
                let changed_here = run.update
                    && g.ext_get(NS, &key(b'a', run.num, &id.to_be_bytes()))
                        .is_some_and(|m| m.first() == Some(&0));
                if run.update && !changed_here && same_as_stored(g, &target, &t, &v) {
                    return Ok(());
                }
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

    fn row_acc(&self, g: &Graph, num: u32, id: u64, out: &mut [f64]) -> Result<()> {
        match g.ext_get(NS, &row_key(num, 2, id)) {
            Some(b) if unpack32(&b, out) => Ok(()),
            _ => Err(Error::Msg(format!(
                "the run has no partial sum for node {id}; CALL embed.cancel and run it again"
            ))),
        }
    }

    /// One layer over every node (a full run) or over the nodes the layer
    /// needs (an update). True when the layer is done.
    fn layer(&self, g: &mut Graph, run: &mut Run, cx: &mut Cx, c: &Ctx) -> Result<bool> {
        let k = run.level;
        if !run.update {
            loop {
                let from = if run.cursor.is_empty() {
                    0
                } else {
                    run.cursor_u64().saturating_add(1)
                };
                let ids = node_batch(g, from, SCAN);
                if ids.is_empty() {
                    return Ok(true);
                }
                for id in ids {
                    if !cx.take()? {
                        return Ok(false);
                    }
                    self.node(g, run, cx, c, k, id)?;
                    run.cursor = id.to_be_bytes().to_vec();
                }
            }
        }
        // An update: the nodes within `self.k - k` hops of the reach set.
        let prefix = key(b's', run.num, &[]);
        let most = self.k - k;
        loop {
            let after = (!run.cursor.is_empty()).then(|| key(b's', run.num, &run.cursor));
            let batch = scan(g, &prefix, after.as_deref(), SCAN);
            if batch.is_empty() {
                return Ok(true);
            }
            for (key_, v) in batch {
                if !cx.take()? {
                    return Ok(false);
                }
                let id = u64::from_be_bytes(key_[5..13].try_into().unwrap());
                if v.first().is_some_and(|d| *d <= most) && g.node_shared(id).is_some() {
                    self.node(g, run, cx, c, k, id)?;
                }
                run.cursor = key_[5..].to_vec();
            }
        }
    }

    /// Copy the reach set into the set the layers need, at distance 0.
    fn seed(&self, g: &mut Graph, run: &mut Run, cx: &mut Cx) -> Result<bool> {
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
                let mut s = k.clone();
                s[0] = b's';
                cx.out.put(g, s, vec![0])?;
                run.cursor = k[5..].to_vec();
            }
        }
    }
}

/// Whether `v` is what the space already holds for `t`, as a put would
/// store it (normalised the way `vector::put` normalises).
fn same_as_stored(g: &Graph, s: &Space, t: &Target, v: &[f64]) -> bool {
    let Some((old, _)) = vector::get(g, s, t) else {
        return false;
    };
    let scale = if s.normalized { 1.0 / norm(v) } else { 1.0 };
    old.len() == v.len()
        && old
            .iter()
            .zip(v)
            .all(|(o, x)| o.to_bits() == ((x * scale) as f32).to_bits())
}

impl Job for Layered {
    fn procedure(&self) -> u8 {
        self.procedure
    }
    fn name(&self) -> &'static str {
        if self.fastrp() {
            "fastrp"
        } else {
            "propagate"
        }
    }
    fn definition(&self) -> &Space {
        &self.def
    }
    fn source(&self) -> Option<&Space> {
        self.src.as_ref()
    }
    fn first(&self, update: bool) -> u8 {
        if update {
            P_COLLECT
        } else {
            P_LAYER
        }
    }
    fn advance(&self, g: &mut Graph, run: &mut Run, cx: &mut Cx) -> Result<bool> {
        let c = self.ctx(g);
        if run.phase == P_LAYER && run.level == 0 {
            run.level = 1;
        }
        loop {
            match run.phase {
                P_COLLECT => {
                    if !collect(g, run, cx, &[Kind::Node, Kind::Adjacency], b'a')? {
                        return Ok(false);
                    }
                    run.next(P_SOURCE);
                }
                P_SOURCE => {
                    if !collect_source(g, run, cx, b'a')? {
                        return Ok(false);
                    }
                    cx.out.flush_ext(g)?;
                    run.next(P_REACH);
                    run.level = 1;
                }
                P_REACH => {
                    if run.level > self.k {
                        run.next(P_SEED);
                        continue;
                    }
                    if !widen(g, run, cx, &c.follow, b'a', true)? {
                        return Ok(false);
                    }
                    cx.out.flush_ext(g)?;
                    let l = run.level + 1;
                    run.next(P_REACH);
                    run.level = l;
                }
                P_SEED => {
                    if !self.seed(g, run, cx)? {
                        return Ok(false);
                    }
                    cx.out.flush_ext(g)?;
                    run.next(P_SPREAD);
                    run.level = 1;
                }
                P_SPREAD => {
                    if run.level >= self.k {
                        run.next(P_LAYER);
                        run.level = 1;
                        continue;
                    }
                    if !widen(g, run, cx, &c.follow, b's', false)? {
                        return Ok(false);
                    }
                    cx.out.flush_ext(g)?;
                    let l = run.level + 1;
                    run.next(P_SPREAD);
                    run.level = l;
                }
                P_LAYER => {
                    if run.level > self.k {
                        return Ok(true);
                    }
                    if !self.layer(g, run, cx, &c)? {
                        return Ok(false);
                    }
                    let target = cx.target.clone();
                    cx.out.flush(g, &target)?;
                    let l = run.level + 1;
                    run.next(P_LAYER);
                    run.level = l;
                }
                _ => return Ok(true),
            }
        }
    }
}
