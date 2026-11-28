//! `embed.pool`: one vector for each group of nodes, the mean of its
//! members' vectors in a source space (each at unit length when that space
//! is cosine or normalised), stored in a space of keys:
//!
//! | `by:` | groups | key |
//! |---|---|---|
//! | `radius` | each node of `labels:` (all nodes without) and the nodes within `radius:` followed hops of it | `<prefix>:<id>`, or `<prefix>:<identity value>` with `identity:` (prefix `around`) |
//! | `property` | the nodes (of `labels:`) sharing a value of the property `key:` | `<prefix>=<value>` (prefix: the property's name) |
//! | `graph` | every node (of `labels:`) | `<prefix>` (`graph`) |
//!
//! Members are summed in ascending id order. A group none of whose members
//! has a vector has none. A radius group is held in memory while its mean
//! is taken, and refused past `max_members:` (100,000).
//!
//! **Updates.** A radius group changes with its members' vectors, labels
//! and edges: the centres within `radius:` hops (against the followed
//! direction) of a changed node. A property group changes with its
//! members and their vectors; which group a node was counted in is kept
//! (`m<space><id>`, and each group's members `M<space><key><id>`), so a
//! node that moved is taken out of its old group. The graph's vector is
//! computed again whole when any node changed.

use super::*;

#[derive(Clone, PartialEq)]
enum By {
    Radius(u8),
    Property(String),
    Graph,
}

pub(super) struct Pool {
    def: Space,
    src: Space,
    by: By,
    prefix: String,
    types: Vec<String>,
    dir: Dir,
    labels: Vec<String>,
    identity: Vec<String>,
    max_members: usize,
}

pub(super) fn pool(g: &Graph, a: &Args) -> Result<Pool> {
    let name = target_name(a)?;
    let src = source_arg(g, a, true)?.unwrap();
    let by = match a.str("by").map(|s| s.to_ascii_lowercase()).as_deref() {
        None | Some("radius") => By::Radius(int_in(a, "radius", 1, 0, 16)? as u8),
        Some("property") => By::Property(a.str("key").ok_or_else(|| {
            Error::Msg("key: name the property whose values make the groups".into())
        })?),
        Some("graph") => By::Graph,
        Some(b) => {
            return Err(Error::Msg(format!(
                "by: '{b}' is not one of radius, property, graph"
            )))
        }
    };
    let prefix = a.str("prefix").unwrap_or_else(|| match &by {
        By::Radius(_) => "around".into(),
        By::Property(k) => k.clone(),
        By::Graph => "graph".into(),
    });
    let max_members = int_in(a, "max_members", 100_000, 1, 100_000_000)? as usize;
    let dir = dir_arg(a, Dir::Both)?;
    let labels = sorted(a.strs("labels"));
    let types = sorted(a.strs("types"));
    let identity = a.strs("identity");
    let mut j = Json::new()
        .s("algorithm", "pool")
        .s(
            "by",
            match &by {
                By::Radius(_) => "radius",
                By::Property(_) => "property",
                By::Graph => "graph",
            },
        )
        .raw("from", source_json(&src))
        .list("labels", &labels)
        .s("pool", "mean")
        .s("prefix", &prefix);
    match &by {
        By::Radius(r) => {
            j = j
                .s("dir", dir_name(dir))
                .list("identity", &identity)
                .u("radius", *r as u64)
                .list("types", &types)
        }
        By::Property(k) => j = j.s("key", k),
        By::Graph => {}
    }
    let def = definition(
        &name,
        src.dims,
        src.metric,
        src.normalized,
        Of::Key,
        Follows::Itself,
        Vec::new(),
        "pool",
        j.done(),
        Some(&src),
        CODE_POOL,
    );
    Ok(Pool {
        def,
        src,
        by,
        prefix,
        types,
        dir,
        labels,
        identity,
        max_members,
    })
}

/// `m<space><id>`: the group a node was counted in.
fn member_key(sid: u32, id: u64) -> Vec<u8> {
    key(b'm', sid, &id.to_be_bytes())
}

/// `M<space><len><key>`: the members of a group, then the id.
fn group_prefix(sid: u32, k: &[u8]) -> Vec<u8> {
    let mut rest = (k.len() as u16).to_be_bytes().to_vec();
    rest.extend_from_slice(k);
    key(b'M', sid, &rest)
}

fn marker(tag: u8, num: u32, k: &[u8]) -> Vec<u8> {
    key(tag, num, k)
}

/// The running mean of a group, kept in `run.acc` between calls: how many
/// members had a vector, then the sums.
fn acc_load(run: &Run, d: usize) -> (u64, Vec<f64>) {
    if run.acc.len() != 8 + 8 * d {
        return (0, vec![0.0; d]);
    }
    let n = u64::from_be_bytes(run.acc[..8].try_into().unwrap());
    let v = run.acc[8..]
        .chunks_exact(8)
        .map(|c| f64::from_le_bytes(c.try_into().unwrap()))
        .collect();
    (n, v)
}

fn acc_save(run: &mut Run, n: u64, v: &[f64]) {
    let mut b = n.to_be_bytes().to_vec();
    for x in v {
        b.extend_from_slice(&x.to_le_bytes());
    }
    run.acc = b;
}

impl Pool {
    fn unit_len(&self) -> bool {
        unit_source(&self.src)
    }

    fn add(&self, g: &Graph, id: u64, n: &mut u64, sum: &mut [f64]) {
        if let Some(v) = source_vector(g, &self.src, id, self.unit_len()) {
            for (s, x) in sum.iter_mut().zip(&v) {
                *s += x;
            }
            *n += 1;
        }
    }

    /// Put a group's mean, or remove its vector when no member had one.
    fn finish(
        &self,
        g: &mut Graph,
        run: &mut Run,
        cx: &mut Cx,
        k: &[u8],
        n: u64,
        sum: &[f64],
    ) -> Result<()> {
        let t = Target::Key(String::from_utf8_lossy(k).into_owned());
        let target = cx.target.clone();
        run.recomputed += 1;
        let mean: Vec<f64> = sum.iter().map(|x| x / n.max(1) as f64).collect();
        if n == 0 || is_zero(&mean) {
            if vector::has(g, &target, &t) {
                run.removed += 1;
                cx.out.remove(g, &target, t)?;
            }
            return Ok(());
        }
        cx.out.put(g, marker(b'k', run.num, k), Vec::new())?;
        run.written += 1;
        cx.out.vector(g, &target, t, mean)
    }

    fn value_text(v: &Value) -> String {
        match v {
            Value::Text(t) => t.clone(),
            v => v.to_json(),
        }
    }

    /// A centre's key, when the node is a centre.
    fn centre_key(&self, g: &Graph, sel: &Select, id: u64) -> Option<String> {
        if !sel.picks(g, id) {
            return None;
        }
        if self.identity.is_empty() {
            return Some(format!("{}:{id}", self.prefix));
        }
        Some(match identity_of(g, &self.identity, id) {
            Some((_, v)) => format!("{}:{}", self.prefix, Self::value_text(&v)),
            None => format!("{}:{id}", self.prefix),
        })
    }

    /// A node's group under `by: "property"`, when it is in one.
    fn group_of(&self, g: &Graph, sel: &Select, id: u64) -> Option<String> {
        let By::Property(p) = &self.by else {
            return None;
        };
        if !sel.picks(g, id) {
            return None;
        }
        let v = g.node_prop(id, p).filter(|v| *v != Value::Null)?;
        Some(format!("{}={}", self.prefix, Self::value_text(&v)))
    }

    /// The surroundings of a centre and their mean.
    fn centre(
        &self,
        g: &mut Graph,
        run: &mut Run,
        cx: &mut Cx,
        f: &Follow,
        id: u64,
        k: &str,
    ) -> Result<()> {
        let By::Radius(r) = self.by else {
            unreachable!()
        };
        let kb = k.as_bytes();
        let mk = marker(b'k', run.num, kb);
        if cx.out.pend.contains(&mk) || g.ext_get(NS, &mk).is_some() {
            return Err(Error::Msg(format!(
                "two centres have the key '{k}': identity: must name a property no two centres share"
            )));
        }
        let mut seen = BTreeSet::new();
        seen.insert(id);
        let mut frontier = vec![id];
        for _ in 0..r {
            let mut next = Vec::new();
            for &v in &frontier {
                let mut nb = Vec::new();
                f.each(g, v, false, |a| nb.push(a.other));
                step(nb.len() as u64)?;
                for o in nb {
                    if seen.insert(o) {
                        next.push(o);
                    }
                }
            }
            if seen.len() > self.max_members {
                return Err(Error::Msg(format!(
                    "the surroundings of node {id} out to radius {r} hold more than {} nodes; give a smaller radius, fewer types, or a larger max_members:",
                    self.max_members
                )));
            }
            frontier = next;
        }
        let mut n = 0u64;
        let mut sum = vec![0.0; self.def.dims];
        for &m in &seen {
            self.add(g, m, &mut n, &mut sum);
        }
        step(seen.len() as u64)?;
        if !self.identity.is_empty() {
            cx.out.put(g, member_key(cx.target.sid, id), kb.to_vec())?;
        }
        self.finish(g, run, cx, kb, n, &sum)
    }

    /// Full run, radius: every node a centre of.
    fn centres_all(
        &self,
        g: &mut Graph,
        run: &mut Run,
        cx: &mut Cx,
        f: &Follow,
        sel: &Select,
    ) -> Result<bool> {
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
                if let Some(k) = self.centre_key(g, sel, id) {
                    self.centre(g, run, cx, f, id, &k)?;
                }
                run.cursor = id.to_be_bytes().to_vec();
            }
        }
    }

    /// Update, radius: the centres within reach of a change.
    fn centres_reached(
        &self,
        g: &mut Graph,
        run: &mut Run,
        cx: &mut Cx,
        f: &Follow,
        sel: &Select,
    ) -> Result<bool> {
        let prefix = key(b'a', run.num, &[]);
        let sid = cx.target.sid;
        loop {
            let after = (!run.cursor.is_empty()).then(|| key(b'a', run.num, &run.cursor));
            let batch = scan(g, &prefix, after.as_deref(), SCAN);
            if batch.is_empty() {
                return Ok(true);
            }
            for (km, _) in batch {
                if !cx.take()? {
                    return Ok(false);
                }
                let id = u64::from_be_bytes(km[5..13].try_into().unwrap());
                let old = if self.identity.is_empty() {
                    Some(format!("{}:{id}", self.prefix).into_bytes())
                } else {
                    g.ext_get(NS, &member_key(sid, id))
                };
                if let Some(o) = &old {
                    cx.out.put(g, marker(b't', run.num, o), Vec::new())?;
                }
                match self.centre_key(g, sel, id) {
                    Some(k) => self.centre(g, run, cx, f, id, &k)?,
                    None => {
                        if old.is_some() && !self.identity.is_empty() {
                            cx.out.del(g, member_key(sid, id))?;
                        }
                    }
                }
                run.cursor = km[5..].to_vec();
            }
        }
    }

    /// Full run: remove what the keeps of this space say (groups and
    /// members), a batch a step.
    fn wipe(&self, g: &mut Graph, run: &mut Run, cx: &mut Cx) -> Result<bool> {
        cx.out.flush_ext(g)?;
        let sid = cx.target.sid;
        for tag in [b'm', b'M'] {
            let prefix = key(tag, sid, &[]);
            loop {
                let batch = scan(g, &prefix, None, SCAN);
                if batch.is_empty() {
                    break;
                }
                let mut dels = Vec::new();
                for (k, _) in batch {
                    if !cx.take()? {
                        g.ext_write(NS, Vec::new(), dels)?;
                        return Ok(false);
                    }
                    dels.push(k);
                }
                g.ext_write(NS, Vec::new(), dels)?;
            }
        }
        let _ = run;
        Ok(true)
    }

    /// Full run, property: record each node's group.
    fn members(&self, g: &mut Graph, run: &mut Run, cx: &mut Cx, sel: &Select) -> Result<bool> {
        let sid = cx.target.sid;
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
                if let Some(k) = self.group_of(g, sel, id) {
                    self.join(g, run, cx, sid, id, k.as_bytes())?;
                }
                run.cursor = id.to_be_bytes().to_vec();
            }
        }
    }

    fn join(
        &self,
        g: &mut Graph,
        run: &mut Run,
        cx: &mut Cx,
        sid: u32,
        id: u64,
        k: &[u8],
    ) -> Result<()> {
        cx.out.put(g, member_key(sid, id), k.to_vec())?;
        let mut mk = group_prefix(sid, k);
        mk.extend_from_slice(&id.to_be_bytes());
        cx.out.put(g, mk, Vec::new())?;
        cx.out.put(g, marker(b't', run.num, k), Vec::new())
    }

    /// Update, property: move each changed node to the group it is in now.
    fn regroup(&self, g: &mut Graph, run: &mut Run, cx: &mut Cx, sel: &Select) -> Result<bool> {
        let prefix = key(b'a', run.num, &[]);
        let sid = cx.target.sid;
        loop {
            let after = (!run.cursor.is_empty()).then(|| key(b'a', run.num, &run.cursor));
            let batch = scan(g, &prefix, after.as_deref(), SCAN);
            if batch.is_empty() {
                return Ok(true);
            }
            for (km, _) in batch {
                if !cx.take()? {
                    return Ok(false);
                }
                let id = u64::from_be_bytes(km[5..13].try_into().unwrap());
                if let Some(old) = g.ext_get(NS, &member_key(sid, id)) {
                    let mut mk = group_prefix(sid, &old);
                    mk.extend_from_slice(&id.to_be_bytes());
                    cx.out.del(g, mk)?;
                    cx.out.del(g, member_key(sid, id))?;
                    cx.out.put(g, marker(b't', run.num, &old), Vec::new())?;
                }
                // Deletes go out before puts in one record: flush so a node
                // that stays in its group is put back after its removal.
                cx.out.flush_ext(g)?;
                if let Some(k) = self.group_of(g, sel, id) {
                    self.join(g, run, cx, sid, id, k.as_bytes())?;
                }
                run.cursor = km[5..].to_vec();
            }
        }
    }

    /// Each touched group's mean from its members, in id order. `cursor`
    /// is the group under way (`level` 0) or the last one finished
    /// (`level` 1); the running sum and the last member read are kept in
    /// the run between calls.
    fn groups(&self, g: &mut Graph, run: &mut Run, cx: &mut Cx) -> Result<bool> {
        let d = self.def.dims;
        let sid = cx.target.sid;
        let tprefix = key(b't', run.num, &[]);
        loop {
            if run.cursor.is_empty() || run.level == 1 {
                let after = (!run.cursor.is_empty()).then(|| key(b't', run.num, &run.cursor));
                let Some((tk, _)) = scan(g, &tprefix, after.as_deref(), 1).into_iter().next()
                else {
                    return Ok(true);
                };
                run.cursor = tk[5..].to_vec();
                run.level = 0;
                run.acc.clear();
            }
            let gk = run.cursor.clone();
            let mut last: Option<u64> = None;
            if run.acc.len() == 16 + 8 * d {
                last = Some(u64::from_be_bytes(run.acc[8 + 8 * d..].try_into().unwrap()));
                run.acc.truncate(8 + 8 * d);
            }
            let (mut n, mut sum) = acc_load(run, d);
            let gp = group_prefix(sid, &gk);
            loop {
                let after = last.map(|l| {
                    let mut k = gp.clone();
                    k.extend_from_slice(&l.to_be_bytes());
                    k
                });
                let ms = scan(g, &gp, after.as_deref(), SCAN);
                if ms.is_empty() {
                    break;
                }
                for (mk, _) in ms {
                    if !cx.take()? {
                        acc_save(run, n, &sum);
                        if let Some(l) = last {
                            run.acc.extend_from_slice(&l.to_be_bytes());
                        }
                        return Ok(false);
                    }
                    let id = u64::from_be_bytes(mk[mk.len() - 8..].try_into().unwrap());
                    self.add(g, id, &mut n, &mut sum);
                    last = Some(id);
                }
            }
            self.finish(g, run, cx, &gk, n, &sum)?;
            run.level = 1;
            run.acc.clear();
        }
    }

    /// The whole graph's mean.
    fn graph(&self, g: &mut Graph, run: &mut Run, cx: &mut Cx, sel: &Select) -> Result<bool> {
        let d = self.def.dims;
        let (mut n, mut sum) = acc_load(run, d);
        loop {
            let from = if run.cursor.is_empty() {
                0
            } else {
                run.cursor_u64().saturating_add(1)
            };
            let ids = node_batch(g, from, SCAN);
            if ids.is_empty() {
                break;
            }
            for id in ids {
                if !cx.take()? {
                    acc_save(run, n, &sum);
                    return Ok(false);
                }
                if sel.picks(g, id) {
                    self.add(g, id, &mut n, &mut sum);
                }
                run.cursor = id.to_be_bytes().to_vec();
            }
        }
        let k = self.prefix.clone().into_bytes();
        self.finish(g, run, cx, &k, n, &sum)?;
        Ok(true)
    }

    /// Remove the vectors of keys no longer made: in a full run, every key
    /// in the space this run did not write; in an update, the touched keys
    /// it did not write.
    fn prune(&self, g: &mut Graph, run: &mut Run, cx: &mut Cx) -> Result<bool> {
        cx.out.flush_ext(g)?;
        let target = cx.target.clone();
        loop {
            let batch: Vec<Vec<u8>> = if run.update {
                let after = (!run.cursor.is_empty()).then(|| key(b't', run.num, &run.cursor));
                scan(g, &key(b't', run.num, &[]), after.as_deref(), SCAN)
                    .into_iter()
                    .map(|(k, _)| k[5..].to_vec())
                    .collect()
            } else {
                let after = (!run.cursor.is_empty()).then(|| run.cursor.clone());
                vector::metas_after(g, &target, after.as_deref(), SCAN)
                    .into_iter()
                    .map(|(t, _)| t)
                    .collect()
            };
            if batch.is_empty() {
                return Ok(true);
            }
            for k in batch {
                if !cx.take()? {
                    return Ok(false);
                }
                let written = g.ext_get(NS, &marker(b'k', run.num, &k)).is_some();
                let t = Target::Key(String::from_utf8_lossy(&k).into_owned());
                if !written && vector::has(g, &target, &t) {
                    run.removed += 1;
                    cx.out.remove(g, &target, t)?;
                }
                run.cursor = k;
            }
        }
    }
}

impl Job for Pool {
    fn procedure(&self) -> u8 {
        3
    }
    fn name(&self) -> &'static str {
        "pool"
    }
    fn definition(&self) -> &Space {
        &self.def
    }
    fn source(&self) -> Option<&Space> {
        Some(&self.src)
    }
    fn first(&self, update: bool) -> u8 {
        match (&self.by, update) {
            (_, true) => P_COLLECT,
            (By::Graph, false) => P_GRAPH,
            (_, false) => P_WIPE,
        }
    }
    fn advance(&self, g: &mut Graph, run: &mut Run, cx: &mut Cx) -> Result<bool> {
        let f = Follow::new(g, &self.types, self.dir);
        let sel = Select::new(g, &self.labels);
        loop {
            match run.phase {
                P_COLLECT => {
                    let kinds: &[Kind] = match self.by {
                        By::Radius(_) => &[Kind::Node, Kind::Adjacency],
                        _ => &[Kind::Node],
                    };
                    if !collect(g, run, cx, kinds, b'a')? {
                        return Ok(false);
                    }
                    run.next(P_SOURCE);
                }
                P_SOURCE => {
                    if !collect_source(g, run, cx, b'a')? {
                        return Ok(false);
                    }
                    cx.out.flush_ext(g)?;
                    match self.by {
                        By::Radius(_) => {
                            run.next(P_REACH);
                            run.level = 1;
                        }
                        By::Property(_) => run.next(P_REGROUP),
                        By::Graph if run.affected > 0 => run.next(P_GRAPH),
                        By::Graph => return Ok(true),
                    }
                }
                P_REACH => {
                    let By::Radius(r) = self.by else {
                        unreachable!()
                    };
                    if run.level > r {
                        run.next(P_CENTRES);
                        continue;
                    }
                    if !widen(g, run, cx, &f, b'a', true)? {
                        return Ok(false);
                    }
                    cx.out.flush_ext(g)?;
                    let l = run.level + 1;
                    run.next(P_REACH);
                    run.level = l;
                }
                P_WIPE => {
                    if !self.wipe(g, run, cx)? {
                        return Ok(false);
                    }
                    match self.by {
                        By::Radius(_) => run.next(P_CENTRES),
                        _ => run.next(P_MEMBERS),
                    }
                }
                P_CENTRES => {
                    let done = if run.update {
                        self.centres_reached(g, run, cx, &f, &sel)?
                    } else {
                        self.centres_all(g, run, cx, &f, &sel)?
                    };
                    if !done {
                        return Ok(false);
                    }
                    run.next(P_PRUNE);
                }
                P_MEMBERS => {
                    if !self.members(g, run, cx, &sel)? {
                        return Ok(false);
                    }
                    cx.out.flush_ext(g)?;
                    run.next(P_GROUPS);
                }
                P_REGROUP => {
                    if !self.regroup(g, run, cx, &sel)? {
                        return Ok(false);
                    }
                    cx.out.flush_ext(g)?;
                    run.next(P_GROUPS);
                }
                P_GROUPS => {
                    if !self.groups(g, run, cx)? {
                        return Ok(false);
                    }
                    if run.update {
                        return Ok(true);
                    }
                    run.next(P_PRUNE);
                }
                P_GRAPH => {
                    if !self.graph(g, run, cx, &sel)? {
                        return Ok(false);
                    }
                    if run.update {
                        return Ok(true);
                    }
                    run.next(P_PRUNE);
                }
                P_PRUNE => {
                    return self.prune(g, run, cx);
                }
                _ => return Ok(true),
            }
        }
    }
}
