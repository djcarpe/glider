//! `embed.wl`: what a neighbourhood, a set of nodes or a graph is built
//! like, as the hashed, signed count of its colours (the
//! Weisfeiler-Lehman subtree features of Shervashidze et al., "Weisfeiler-
//! Lehman Graph Kernels", 2011, hashed to a fixed width as in Weinberger et
//! al., "Feature Hashing for Large Scale Multitask Learning", 2009).
//!
//! **Colours** are the structure extension's (`structure.colors` with the
//! same `types:`, `dir:` and `props:`): depth 0 hashes a node's labels and
//! the named properties, depth k+1 its depth-k colour, its number of
//! followed edges and the multiset of (direction, type, colour at the far
//! end). The code is shared ([`structure::colour0`], [`structure::refine`],
//! [`structure::edge_term`]), not copied: a colour here is a colour there.
//!
//! **Features.** The feature of a colour `c` at depth `k` is the SipHash
//! ([`structure::sip128`]) `h` of the byte `W`, `k` as one byte and `c` as
//! 16 bytes big-endian; it adds `+1` to element `lo(h) mod dims` when the
//! top bit of `h` is clear and `-1` when it is set (`lo` the low 64 bits).
//!
//! **Targets.**
//!
//! - A node (no `by:`): the nodes within `depth` followed hops of it (along
//!   `dir:`), each with its colours at the depths `k` with `k + hops <=
//!   depth`: the node's own colours at every depth, its neighbours' up to
//!   `depth - 1`, and so on. Every such colour depends only on the node's
//!   surroundings to `depth` hops, so the vector does: two nodes whose
//!   surroundings to `depth` are the same (as labelled, typed, directed
//!   graphs rooted at them, ids aside) have the same vector, bit for bit,
//!   in any database.
//! - A set (`by: "property"`, grouped by exact value as `embed.pool`
//!   groups): every member's colours at every depth from 0 to `depth`.
//! - The whole graph (`by: "graph"`): every node of `labels:`, likewise.
//!
//! The inner product of two targets' vectors is then the subtree kernel
//! between them, the number of pairs (one from each) of equal colours at
//! the same depth, plus, where two different features of the two share an
//! element, their signs' product times their counts: zero on average, and
//! exactly zero when no element holds two features present in both.
//! Counts are summed as integers and stored as 32-bit floats, exact while
//! an element's count is below 2^24 in magnitude.
//!
//! **Updates.** A node's colour at depth k depends on the nodes within k
//! hops along `dir:`; a node target's vector on those within `depth`. The
//! nodes the journal names since the base, widened `depth` times against
//! the followed direction, are every node whose colours or vector can have
//! changed; their colours need the colours below them further along, so
//! that set is widened `depth` times along it, and colours are computed
//! at depth k on the nodes within `depth - k` of it. A set is recomputed
//! when one of its members is reached (its members' colours with it); the
//! whole graph whenever anything changed.

use super::pool::{self, By, Pool};
use super::*;
use crate::ext::structure;

/// The scratch file of colours at depth `k` (16 bytes a node).
const COLOURS: u8 = 200;
/// Gathering the members of the sets an update touched.
const P_GATHER: u8 = 22;

/// What makes a node's contribution: the depth, the width, and where its
/// colours are in the run's scratch.
#[derive(Clone, Debug)]
pub(super) struct Features {
    pub depth: u8,
    pub dims: usize,
}

impl Features {
    fn colour(scr: &mut Scratch, k: u8, id: u64) -> Result<u128> {
        let mut b = [0u8; 16];
        scr.cell_get(COLOURS + k, id, &mut b)?;
        Ok(u128::from_be_bytes(b))
    }

    /// Element and sign of the feature of colour `c` at depth `k`.
    pub fn feature(dims: usize, k: u8, c: u128) -> (usize, f64) {
        let mut b = [0u8; 18];
        b[0] = b'W';
        b[1] = k;
        b[2..].copy_from_slice(&c.to_be_bytes());
        let h = structure::sip128(&b);
        let at = ((h as u64) % dims as u64) as usize;
        (at, if h >> 127 == 1 { -1.0 } else { 1.0 })
    }

    /// Add a node's colours at depths `0..=most` to `sum`.
    fn add_upto(&self, scr: &mut Scratch, id: u64, most: u8, sum: &mut [f64]) -> Result<()> {
        for k in 0..=most {
            let (at, s) = Self::feature(self.dims, k, Self::colour(scr, k, id)?);
            sum[at] += s;
        }
        step(most as u64 + 1)
    }

    /// A set member's contribution: its colours at every depth.
    pub fn add_node(&self, scr: &mut Scratch, id: u64, sum: &mut [f64]) -> Result<()> {
        self.add_upto(scr, id, self.depth, sum)
    }
}

pub(super) struct Wl {
    def: Space,
    f: Features,
    /// None: one vector a node; else the sets, through `embed.pool`'s
    /// grouping.
    set: Option<Pool>,
    types: Vec<String>,
    dir: Dir,
    props: Vec<String>,
    labels: Vec<String>,
    max_members: usize,
}

pub(super) fn wl(g: &Graph, a: &Args) -> Result<Wl> {
    let _ = g;
    let name = target_name(a)?;
    if a.get("from").is_some() {
        return Err(Error::Msg(
            "from: is not taken: embed.wl counts the graph's own colours, which come from labels, props: and edges".into(),
        ));
    }
    let depth = int_in(a, "depth", 3, 0, 16)? as u8;
    let dims = int_in(a, "dims", 512, 1, vector::MAX_DIMS as u64)? as usize;
    let dir = match a.str("dir") {
        None => Dir::Out,
        Some(_) => dir_arg(a, Dir::Out)?,
    };
    let types = sorted(a.strs("types"));
    let props = sorted(a.strs("props"));
    let labels = sorted(a.strs("labels"));
    let max_members = int_in(a, "max_members", 100_000, 1, 100_000_000)? as usize;
    let by = match a.str("by").map(|s| s.to_ascii_lowercase()).as_deref() {
        None | Some("node") => None,
        Some("property") => Some(By::Property(a.str("key").ok_or_else(|| {
            Error::Msg("key: name the property whose values make the sets".into())
        })?)),
        Some("graph") => Some(By::Graph),
        Some(b) => {
            return Err(Error::Msg(format!(
                "by: '{b}' is not one of node, property, graph (a node's surroundings are by: \"node\", to depth:)"
            )))
        }
    };
    let prefix = a.str("prefix").unwrap_or_else(|| match &by {
        Some(By::Property(k)) => k.clone(),
        _ => "graph".into(),
    });
    let mut j = Json::new()
        .s("algorithm", "wl")
        .s(
            "by",
            match &by {
                None => "node",
                Some(By::Property(_)) => "property",
                _ => "graph",
            },
        )
        .u("depth", depth as u64)
        .u("dims", dims as u64)
        .s("dir", dir_name(dir))
        .list("labels", &labels)
        .list("props", &props)
        .list("types", &types);
    match &by {
        None => j = j.u("max_members", max_members as u64),
        Some(By::Property(k)) => j = j.s("key", k).s("prefix", &prefix),
        Some(_) => j = j.s("prefix", &prefix),
    }
    let config = j.done();
    let (of, follows, space_labels) = match by {
        None => (Of::Node, Follows::Edges, labels.clone()),
        Some(_) => (Of::Key, Follows::Itself, Vec::new()),
    };
    let def = definition(
        &name,
        dims,
        Metric::Cosine,
        false,
        of,
        follows,
        space_labels,
        "wl",
        config,
        None,
        CODE_WL,
    );
    let f = Features { depth, dims };
    let set = by.map(|b| pool::for_wl(def.clone(), b, prefix, labels.clone(), f.clone()));
    Ok(Wl {
        def,
        f,
        set,
        types,
        dir,
        props,
        labels,
        max_members,
    })
}

/// What one call needs to compute colours.
struct Ctx {
    follow: Follow,
    select: Select,
    type_hash: Vec<Option<u128>>,
    prop_ids: Vec<Option<u32>>,
}

impl Wl {
    fn ctx(&self, g: &Graph) -> Ctx {
        Ctx {
            follow: Follow::new(g, &self.types, self.dir),
            select: Select::new(g, &self.labels),
            type_hash: structure::followed_types(g, &self.types),
            prop_ids: self.props.iter().map(|p| g.strings.lookup(p)).collect(),
        }
    }

    fn graph_sets(&self) -> bool {
        matches!(self.set.as_ref().map(|p| &p.by), Some(By::Graph))
    }

    /// Node `id`'s colour at depth `k` into the scratch, from its colour
    /// and its neighbours' at depth `k - 1` there. False for a node that
    /// does not exist.
    fn colour(&self, g: &Graph, scr: &mut Scratch, c: &Ctx, k: u8, id: u64) -> Result<bool> {
        let col = if k == 0 {
            let (mut buf, mut names) = (Vec::new(), Vec::new());
            match structure::colour0(g, id, &self.props, &c.prop_ids, &mut buf, &mut names) {
                Some(c0) => c0,
                None => return Ok(false),
            }
        } else {
            if g.node_shared(id).is_none() {
                return Ok(false);
            }
            let mut far: Vec<(u8, u128, u64)> = Vec::new();
            let mut tally = crate::meter::Tally::new();
            let mut stop = false;
            for &(tag, d) in structure::sides(self.dir) {
                g.for_each_adj_while(id, d, None, |a| {
                    let Some(Some(th)) = c.type_hash.get(a.etype as usize) else {
                        return true;
                    };
                    far.push((tag, *th, a.other));
                    if tally.spent(1) {
                        stop = true;
                        return false;
                    }
                    true
                });
                if stop {
                    break;
                }
            }
            if stop || tally.flush() {
                crate::meter::check()?;
            }
            let mut sum = 0u128;
            for &(tag, th, other) in &far {
                let oc = Features::colour(scr, k - 1, other)?;
                sum = sum.wrapping_add(structure::edge_term(tag, th, oc));
            }
            structure::refine(Features::colour(scr, k - 1, id)?, far.len() as u64, sum)
        };
        scr.cell_put(COLOURS + k, id, &col.to_be_bytes())?;
        Ok(true)
    }

    /// Colours at depth `run.level`: over every node, or over the nodes
    /// within `depth - level` of the reach set (`s`). True when done.
    fn layer(&self, g: &mut Graph, run: &mut Run, cx: &mut Cx, c: &Ctx, all: bool) -> Result<bool> {
        let k = run.level;
        if all {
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
                    self.colour(g, &mut cx.scr, c, k, id)?;
                    run.cursor = id.to_be_bytes().to_vec();
                }
            }
        }
        let most = self.f.depth - k;
        loop {
            let batch = cx.scr.set_scan(b's', set_cursor(run), SCAN)?;
            if batch.is_empty() {
                return Ok(true);
            }
            for (id, d) in batch {
                if !cx.take()? {
                    return Ok(false);
                }
                if d <= most {
                    self.colour(g, &mut cx.scr, c, k, id)?;
                }
                run.cursor = id.to_be_bytes().to_vec();
            }
        }
    }

    /// A node target's vector: its surroundings' colours, each node's up
    /// to `depth` less its distance.
    fn node(&self, g: &mut Graph, run: &mut Run, cx: &mut Cx, c: &Ctx, id: u64) -> Result<()> {
        let t = Target::Id(id);
        let target = cx.target.clone();
        if !c.select.picks(g, id) {
            if vector::has(g, &target, &t) {
                run.removed += 1;
                cx.out.remove(g, &target, t)?;
            }
            return Ok(());
        }
        run.recomputed += 1;
        let d = self.f.depth;
        let mut seen: BTreeMap<u64, u8> = BTreeMap::new();
        seen.insert(id, 0);
        let mut frontier = vec![id];
        for hop in 1..=d {
            let mut next = Vec::new();
            for &v in &frontier {
                let mut nb = Vec::new();
                c.follow.each(g, v, false, |a| nb.push(a.other))?;
                for o in nb {
                    if let std::collections::btree_map::Entry::Vacant(e) = seen.entry(o) {
                        e.insert(hop);
                        next.push(o);
                    }
                }
            }
            if seen.len() > self.max_members {
                return Err(Error::Msg(format!(
                    "the surroundings of node {id} to depth {d} hold more than {} nodes; give a smaller depth, fewer types, or a larger max_members:",
                    self.max_members
                )));
            }
            frontier = next;
        }
        let mut sum = vec![0.0f64; self.f.dims];
        for (&u, &hop) in &seen {
            self.f.add_upto(&mut cx.scr, u, d - hop, &mut sum)?;
        }
        if is_zero(&sum) {
            if vector::has(g, &target, &t) {
                run.removed += 1;
                cx.out.remove(g, &target, t)?;
            }
            return Ok(());
        }
        if run.update && same_counts(g, &target, &t, &sum) {
            return Ok(());
        }
        run.written += 1;
        cx.out.vector(g, &target, t, sum)
    }

    /// Every node target (a full run), or those the reach set names (an
    /// update).
    fn targets(&self, g: &mut Graph, run: &mut Run, cx: &mut Cx, c: &Ctx) -> Result<bool> {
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
                    self.node(g, run, cx, c, id)?;
                    run.cursor = id.to_be_bytes().to_vec();
                }
            }
        }
        loop {
            let batch = cx.scr.set_scan(b'a', set_cursor(run), SCAN)?;
            if batch.is_empty() {
                return Ok(true);
            }
            for (id, _) in batch {
                if !cx.take()? {
                    return Ok(false);
                }
                self.node(g, run, cx, c, id)?;
                run.cursor = id.to_be_bytes().to_vec();
            }
        }
    }

    /// Copy the reach set into the set colours are computed over, at
    /// distance 0.
    fn seed(&self, run: &mut Run, cx: &mut Cx) -> Result<bool> {
        loop {
            let batch = cx.scr.set_scan(b'a', set_cursor(run), SCAN)?;
            if batch.is_empty() {
                return Ok(true);
            }
            for (id, _) in batch {
                if !cx.take()? {
                    return Ok(false);
                }
                cx.scr.set_put(b's', id, 0)?;
                run.cursor = id.to_be_bytes().to_vec();
            }
        }
    }

    /// An update of sets: every member of every touched set into the set
    /// colours are computed over, at distance 0. `cursor` is the set under
    /// way, `acc` the last member read.
    fn gather(&self, g: &mut Graph, run: &mut Run, cx: &mut Cx) -> Result<bool> {
        let sid = cx.target.sid;
        loop {
            if run.cursor.is_empty() || run.level == 1 {
                let after = (!run.cursor.is_empty()).then(|| run.cursor.clone());
                let Some(tk) = cx
                    .scr
                    .key_scan(b't', after.as_deref(), 1)?
                    .into_iter()
                    .next()
                else {
                    return Ok(true);
                };
                run.cursor = tk;
                run.level = 0;
                run.acc.clear();
            }
            let gp = pool::group_prefix(sid, &run.cursor);
            loop {
                let after = (run.acc.len() == 8).then(|| {
                    let mut k = gp.clone();
                    k.extend_from_slice(&run.acc);
                    k
                });
                let ms = scan(g, &gp, after.as_deref(), SCAN);
                if ms.is_empty() {
                    break;
                }
                for (mk, _) in ms {
                    if !cx.take()? {
                        return Ok(false);
                    }
                    let id = u64::from_be_bytes(mk[mk.len() - 8..].try_into().unwrap());
                    mark_new(cx, b's', id, 0)?;
                    run.acc = id.to_be_bytes().to_vec();
                }
            }
            run.level = 1;
            run.acc.clear();
        }
    }
}

/// Whether the space already holds exactly these counts for `t`.
fn same_counts(g: &Graph, s: &Space, t: &Target, v: &[f64]) -> bool {
    let Some((old, _)) = vector::get(g, s, t) else {
        return false;
    };
    old.len() == v.len()
        && old
            .iter()
            .zip(v)
            .all(|(o, x)| o.to_bits() == (*x as f32).to_bits())
}

impl Job for Wl {
    fn procedure(&self) -> u8 {
        5
    }
    fn name(&self) -> &'static str {
        "wl"
    }
    fn definition(&self) -> &Space {
        &self.def
    }
    fn source(&self) -> Option<&Space> {
        None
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
        let d = self.f.depth;
        let sets = self.set.as_ref();
        loop {
            match run.phase {
                P_COLLECT => {
                    if run.cursor.is_empty() && sets.is_some() {
                        pool::seed_touched(g, cx)?;
                    }
                    if !collect(g, run, cx, &[Kind::Node, Kind::Adjacency], b'a')? {
                        return Ok(false);
                    }
                    cx.out.flush_ext(g)?;
                    if self.graph_sets() {
                        if cx.scr.set_scan(b'a', None, 1)?.is_empty() {
                            return Ok(true);
                        }
                        run.next(P_LAYER);
                    } else {
                        run.next(P_REACH);
                        run.level = 1;
                    }
                }
                P_REACH => {
                    if run.level > d {
                        run.next(if sets.is_some() { P_REGROUP } else { P_SEED });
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
                P_REGROUP => {
                    if !sets.unwrap().regroup(g, run, cx, &c.select)? {
                        return Ok(false);
                    }
                    cx.out.flush_ext(g)?;
                    run.next(P_GATHER);
                }
                P_GATHER => {
                    if !self.gather(g, run, cx)? {
                        return Ok(false);
                    }
                    run.next(P_SPREAD);
                    run.level = 1;
                }
                P_SEED => {
                    if !self.seed(run, cx)? {
                        return Ok(false);
                    }
                    run.next(P_SPREAD);
                    run.level = 1;
                }
                P_SPREAD => {
                    if run.level > d {
                        run.next(P_LAYER);
                        continue;
                    }
                    if !widen(g, run, cx, &c.follow, b's', false)? {
                        return Ok(false);
                    }
                    let l = run.level + 1;
                    run.next(P_SPREAD);
                    run.level = l;
                }
                P_LAYER => {
                    if run.level > d {
                        run.next(match sets.map(|p| &p.by) {
                            None => P_AT,
                            Some(By::Graph) => P_GRAPH,
                            Some(_) if run.update => P_GROUPS,
                            Some(_) => P_WIPE,
                        });
                        continue;
                    }
                    let all = !run.update || self.graph_sets();
                    if !self.layer(g, run, cx, &c, all)? {
                        return Ok(false);
                    }
                    let l = run.level + 1;
                    run.next(P_LAYER);
                    run.level = l;
                }
                P_AT => {
                    if !self.targets(g, run, cx, &c)? {
                        return Ok(false);
                    }
                    return Ok(true);
                }
                P_WIPE => {
                    if !sets.unwrap().wipe(g, run, cx)? {
                        return Ok(false);
                    }
                    run.next(P_MEMBERS);
                }
                P_MEMBERS => {
                    if !sets.unwrap().members(g, run, cx, &c.select)? {
                        return Ok(false);
                    }
                    cx.out.flush_ext(g)?;
                    run.next(P_GROUPS);
                }
                P_GROUPS => {
                    if !sets.unwrap().groups(g, run, cx)? {
                        return Ok(false);
                    }
                    if run.update {
                        return Ok(true);
                    }
                    run.next(P_PRUNE);
                }
                P_GRAPH => {
                    if !sets.unwrap().graph(g, run, cx, &c.select)? {
                        return Ok(false);
                    }
                    if run.update {
                        return Ok(true);
                    }
                    run.next(P_PRUNE);
                }
                P_PRUNE => return sets.unwrap().prune(g, run, cx),
                _ => return Ok(true),
            }
        }
    }
}
