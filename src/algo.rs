//! Graph algorithms, written once against [`Adjacency`] and run either over
//! an in-memory [`Csr`] projection (fast) or over the page store itself
//! (any size). Per-node state lives in [`StateVec`]s, which spill to disk
//! when a memory budget is set and they do not fit it, so the same code
//! runs out of core with identical results.
//!
//! Everything is iterative: no recursion, so a million-node chain won't blow
//! the stack. Indices are dense positions, not node ids; a node's position
//! is its rank in ascending id order, and its neighbours come in the same
//! order in every view.
//!
//! Every algorithm keeps the running statement's budget ([`crate::meter`]):
//! each node it takes up counts one step, and each edge it looks at
//! another. The algorithms count, not the views, so a call takes the same
//! steps on every tier. Steps are counted in a local [`Tally`], reach the
//! meter [`crate::meter::CHUNK`] at a time and are all passed on when the
//! algorithm returns. A view going through a long neighbour list, and a
//! sort of one, look at the meter every [`crate::meter::SCAN`] entries, and
//! a pass over every node is counted [`crate::meter::SCAN`] nodes at a
//! time, so the work between two looks is bounded whatever the degree.
//! Once the budget is spent an algorithm returns with whatever partial
//! state it has; the statement then fails with the budget's error and
//! nothing it computed is used. Outside a metered statement nothing stops.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, VecDeque};

use crate::graph::Csr;
use crate::meter::{Count, Free, Tally, SCAN};
use crate::ooc::{SpillQueue, SpillStack, StateVec};

/// A graph as the algorithms see it: dense positions `0..len()`, and each
/// position's neighbours, in a fixed order.
pub trait Adjacency {
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn degree(&self, v: usize) -> usize;
    /// Visit `v`'s neighbours in order: (position, weight, edge id).
    fn each(&self, v: usize, f: &mut dyn FnMut(usize, f64, u64));
    /// `v`'s neighbour positions, in order.
    fn targets(&self, v: usize) -> Vec<usize> {
        let mut out = Vec::with_capacity(self.degree(v));
        self.each(v, &mut |t, _, _| out.push(t));
        out
    }
    fn has_negative_weights(&self) -> bool {
        let mut tally = Tally::new();
        let neg = (0..self.len()).any(|v| {
            if tally.spent(1) {
                return false;
            }
            let mut neg = false;
            self.each(v, &mut |_, w, _| {
                tally.add(1);
                neg |= w < 0.0
            });
            neg
        });
        tally.flush();
        neg
    }
}

impl Adjacency for Csr {
    fn len(&self) -> usize {
        Csr::len(self)
    }
    #[inline]
    fn degree(&self, v: usize) -> usize {
        Csr::degree(self, v)
    }
    #[inline]
    fn each(&self, v: usize, f: &mut dyn FnMut(usize, f64, u64)) {
        // Kept as small as it was: a look at the meter in here costs
        // pagerank a tenth (the callback stops being devirtualised). A hub's
        // list is still cut: the callbacks count each edge and, once the
        // statement is stopped, pass over the rest doing nothing.
        for i in self.range(v) {
            f(self.adj[i] as usize, self.weights[i], self.eids[i]);
        }
    }
    fn targets(&self, v: usize) -> Vec<usize> {
        let out = self.out(v);
        if out.len() > SCAN {
            return targets_long(out);
        }
        out.iter().map(|t| *t as usize).collect()
    }
    fn has_negative_weights(&self) -> bool {
        let mut tally = Tally::new();
        let neg = self
            .weights
            .chunks(SCAN)
            .any(|piece| !tally.spent(piece.len() as u64) && piece.iter().any(|w| *w < 0.0));
        tally.flush();
        neg
    }
}

#[cold]
#[inline(never)]
fn targets_long(out: &[u32]) -> Vec<usize> {
    let mut list = Vec::with_capacity(out.len());
    for (i, piece) in out.chunks(SCAN).enumerate() {
        if i > 0 && crate::meter::poll() {
            break;
        }
        list.extend(piece.iter().map(|t| *t as usize));
    }
    list
}

/// f64 ordered for use in a heap. Smaller comes out first (min-heap via Reverse).
#[derive(PartialEq)]
struct Weighted(f64, usize);

impl Eq for Weighted {}
impl PartialOrd for Weighted {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Weighted {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reversed: BinaryHeap is a max-heap, we want the smallest distance.
        other
            .0
            .total_cmp(&self.0)
            .then_with(|| other.1.cmp(&self.1))
    }
}

/// Neighbours of `v` other than itself, sorted and deduplicated: the
/// undirected, simple-graph view some algorithms need.
fn simple_nbrs<A: Adjacency + ?Sized>(a: &A, v: usize) -> Vec<usize> {
    let mut list: Vec<usize> = a.targets(v).into_iter().filter(|t| *t != v).collect();
    sort_unique(&mut list);
    list
}

/// Sort and deduplicate; a long list looks at the meter as it goes
/// ([`crate::meter::sort`]).
#[inline]
fn sort_unique(list: &mut Vec<usize>) {
    crate::meter::sort(list);
    list.dedup();
}

// ----------------------------------------------------------------- traversal

pub struct Visit {
    pub node: usize,
    pub depth: u32,
    pub parent: Option<usize>,
}

/// Breadth-first from `source`, handing each visit to `f` in order until
/// it returns false.
pub fn bfs_each<A: Adjacency + ?Sized>(
    a: &A,
    source: usize,
    max_depth: Option<u32>,
    f: &mut dyn FnMut(Visit) -> bool,
) {
    if crate::meter::active() {
        bfs_each_counted(a, source, max_depth, f, Tally::new())
    } else {
        bfs_each_counted(a, source, max_depth, f, Free)
    }
}

fn bfs_each_counted<A: Adjacency + ?Sized, C: Count>(
    a: &A,
    source: usize,
    max_depth: Option<u32>,
    f: &mut dyn FnMut(Visit) -> bool,
    mut tally: C,
) {
    let n = a.len();
    if source >= n {
        return;
    }
    let mut seen = StateVec::new(n, false);
    let mut q: SpillQueue<(u64, u32, u64)> = SpillQueue::new();
    seen.set(source, true);
    q.push_back((source as u64, 0, NO_PARENT));
    while let Some((v, d, parent)) = q.pop_front() {
        if tally.spent(1) {
            return;
        }
        let v = v as usize;
        let visit = Visit {
            node: v,
            depth: d,
            parent: (parent != NO_PARENT).then_some(parent as usize),
        };
        if !f(visit) {
            tally.flush();
            return;
        }
        if let Some(limit) = max_depth {
            if d >= limit {
                continue;
            }
        }
        a.each(v, &mut |t, _, _| {
            tally.add(1);
            if !seen.get(t) {
                seen.set(t, true);
                q.push_back((t as u64, d + 1, v as u64));
            }
        });
    }
    tally.flush();
}

pub fn bfs<A: Adjacency + ?Sized>(a: &A, source: usize, max_depth: Option<u32>) -> Vec<Visit> {
    let mut out = Vec::new();
    bfs_each(a, source, max_depth, &mut |v| {
        out.push(v);
        true
    });
    out
}

/// Depth-first from `source` (neighbours in order), handing each visit to
/// `f` until it returns false.
pub fn dfs_each<A: Adjacency + ?Sized>(
    a: &A,
    source: usize,
    max_depth: Option<u32>,
    f: &mut dyn FnMut(Visit) -> bool,
) {
    if crate::meter::active() {
        dfs_each_counted(a, source, max_depth, f, Tally::new())
    } else {
        dfs_each_counted(a, source, max_depth, f, Free)
    }
}

fn dfs_each_counted<A: Adjacency + ?Sized, C: Count>(
    a: &A,
    source: usize,
    max_depth: Option<u32>,
    f: &mut dyn FnMut(Visit) -> bool,
    mut tally: C,
) {
    let n = a.len();
    if source >= n {
        return;
    }
    let mut seen = StateVec::new(n, false);
    let mut stack: SpillStack<(u64, u32, u64)> = SpillStack::new();
    stack.push((source as u64, 0, NO_PARENT));
    while let Some((v, d, parent)) = stack.pop() {
        if tally.spent(1) {
            return;
        }
        let v = v as usize;
        if seen.get(v) {
            continue;
        }
        seen.set(v, true);
        let visit = Visit {
            node: v,
            depth: d,
            parent: (parent != NO_PARENT).then_some(parent as usize),
        };
        if !f(visit) {
            tally.flush();
            return;
        }
        if let Some(limit) = max_depth {
            if d >= limit {
                continue;
            }
        }
        // Reverse so the first neighbour is explored first.
        let targets = a.targets(v);
        tally.add(targets.len() as u64);
        for t in targets.into_iter().rev() {
            if !seen.get(t) {
                stack.push((t as u64, d + 1, v as u64));
            }
        }
    }
    tally.flush();
}

pub fn dfs<A: Adjacency + ?Sized>(a: &A, source: usize, max_depth: Option<u32>) -> Vec<Visit> {
    let mut out = Vec::new();
    dfs_each(a, source, max_depth, &mut |v| {
        out.push(v);
        true
    });
    out
}

/// Every node within `depth` hops of `source`, excluding the source.
pub fn k_hop<A: Adjacency + ?Sized>(a: &A, source: usize, depth: u32) -> Vec<(usize, u32)> {
    let mut out = Vec::new();
    bfs_each(a, source, Some(depth), &mut |v| {
        if v.depth > 0 {
            out.push((v.node, v.depth));
        }
        true
    });
    out
}

// ------------------------------------------------------------ shortest paths

pub struct Paths {
    pub dist: StateVec<f64>,
    pub parent: StateVec<u64>,
}

pub const NO_PARENT: u64 = u64::MAX;

impl Paths {
    fn new(n: usize) -> Paths {
        Paths {
            dist: StateVec::new(n, f64::INFINITY),
            parent: StateVec::new(n, NO_PARENT),
        }
    }

    pub fn path_to(&mut self, target: usize) -> Option<Vec<usize>> {
        if target >= self.dist.len() || !self.dist.get(target).is_finite() {
            return None;
        }
        let mut path = vec![target];
        let mut cur = target;
        while self.parent.get(cur) != NO_PARENT {
            cur = self.parent.get(cur) as usize;
            path.push(cur);
            if path.len() > self.dist.len() {
                return None; // defensive: cycle in parent chain
            }
        }
        path.reverse();
        Some(path)
    }
}

/// Unweighted single-source shortest paths (hop count).
pub fn bfs_paths<A: Adjacency + ?Sized>(a: &A, source: usize) -> Paths {
    if crate::meter::active() {
        bfs_paths_counted(a, source, Tally::new())
    } else {
        bfs_paths_counted(a, source, Free)
    }
}

fn bfs_paths_counted<A: Adjacency + ?Sized, C: Count>(a: &A, source: usize, mut tally: C) -> Paths {
    let n = a.len();
    let mut p = Paths::new(n);
    if source >= n {
        return p;
    }
    p.dist.set(source, 0.0);
    let mut q: SpillQueue<u64> = SpillQueue::new();
    q.push_back(source as u64);
    while let Some(v) = q.pop_front() {
        if tally.spent(1) {
            break;
        }
        let v = v as usize;
        let dv = p.dist.get(v);
        a.each(v, &mut |t, _, _| {
            tally.add(1);
            if !p.dist.get(t).is_finite() {
                p.dist.set(t, dv + 1.0);
                p.parent.set(t, v as u64);
                q.push_back(t as u64);
            }
        });
    }
    tally.flush();
    p
}

/// Weighted single-source shortest paths. Negative weights are rejected by the
/// caller; here they'd simply produce wrong answers, as with any Dijkstra.
pub fn dijkstra<A: Adjacency + ?Sized>(a: &A, source: usize) -> Paths {
    if crate::meter::active() {
        dijkstra_counted(a, source, Tally::new())
    } else {
        dijkstra_counted(a, source, Free)
    }
}

fn dijkstra_counted<A: Adjacency + ?Sized, C: Count>(a: &A, source: usize, mut tally: C) -> Paths {
    let n = a.len();
    let mut p = Paths::new(n);
    if source >= n {
        return p;
    }
    let mut heap = BinaryHeap::new();
    p.dist.set(source, 0.0);
    heap.push(Weighted(0.0, source));
    while let Some(Weighted(d, v)) = heap.pop() {
        if tally.spent(1) {
            break;
        }
        if d > p.dist.get(v) {
            continue; // stale entry
        }
        a.each(v, &mut |t, w, _| {
            tally.add(1);
            let nd = d + w;
            if nd < p.dist.get(t) {
                p.dist.set(t, nd);
                p.parent.set(t, v as u64);
                heap.push(Weighted(nd, t));
            }
        });
    }
    tally.flush();
    p
}

pub fn has_negative_weights<A: Adjacency + ?Sized>(a: &A) -> bool {
    a.has_negative_weights()
}

/// A* with a caller-supplied admissible heuristic. Falls back to Dijkstra
/// behaviour when the heuristic is zero everywhere.
pub fn astar<A: Adjacency + ?Sized, H: Fn(usize) -> f64>(
    a: &A,
    source: usize,
    target: usize,
    h: H,
) -> Option<Vec<usize>> {
    if crate::meter::active() {
        astar_counted(a, source, target, h, Tally::new())
    } else {
        astar_counted(a, source, target, h, Free)
    }
}

fn astar_counted<A: Adjacency + ?Sized, H: Fn(usize) -> f64, C: Count>(
    a: &A,
    source: usize,
    target: usize,
    h: H,
    mut tally: C,
) -> Option<Vec<usize>> {
    let n = a.len();
    if source >= n || target >= n {
        return None;
    }
    let mut p = Paths::new(n);
    let mut heap = BinaryHeap::new();
    p.dist.set(source, 0.0);
    heap.push(Weighted(h(source), source));
    while let Some(Weighted(_, v)) = heap.pop() {
        if tally.spent(1) {
            return None;
        }
        if v == target {
            break;
        }
        let gv = p.dist.get(v);
        a.each(v, &mut |t, w, _| {
            tally.add(1);
            let ng = gv + w;
            if ng < p.dist.get(t) {
                p.dist.set(t, ng);
                p.parent.set(t, v as u64);
                heap.push(Weighted(ng + h(t), t));
            }
        });
    }
    tally.flush();
    p.path_to(target)
}

// -------------------------------------------------------------- centralities

pub struct PageRank {
    pub scores: StateVec<f64>,
    pub iterations: u32,
    pub delta: f64,
}

pub fn pagerank<A: Adjacency + ?Sized>(
    a: &A,
    damping: f64,
    max_iter: u32,
    tolerance: f64,
) -> PageRank {
    if crate::meter::active() {
        pagerank_counted(a, damping, max_iter, tolerance, Tally::new())
    } else {
        pagerank_counted(a, damping, max_iter, tolerance, Free)
    }
}

fn pagerank_counted<A: Adjacency + ?Sized, C: Count>(
    a: &A,
    damping: f64,
    max_iter: u32,
    tolerance: f64,
    mut tally: C,
) -> PageRank {
    let n = a.len();
    if n == 0 {
        return PageRank {
            scores: StateVec::from_vec(Vec::new()),
            iterations: 0,
            delta: 0.0,
        };
    }
    let base = 1.0 / n as f64;
    let mut rank = StateVec::new(n, base);
    let mut next = StateVec::new(n, 0.0f64);
    // Out-degrees don't change between iterations: count them once.
    let mut deg = StateVec::new(n, 0u64);
    let mut iterations = 0;
    let mut delta = 0.0;
    for v in 0..n {
        if tally.spent(1) {
            break;
        }
        deg.set(v, a.degree(v) as u64);
    }

    'run: for it in 0..max_iter {
        iterations = it + 1;
        // Dangling nodes redistribute their mass evenly.
        let mut dangling = 0.0;
        // a pass over every node, counted a piece at a time
        for lo in (0..n).step_by(C::PIECE) {
            let hi = lo.saturating_add(C::PIECE).min(n);
            if tally.spent((hi - lo) as u64) {
                break 'run;
            }
            for v in lo..hi {
                if deg.get(v) == 0 {
                    dangling += rank.get(v);
                }
            }
        }
        let leak = damping * dangling * base;
        next.fill((1.0 - damping) * base + leak);
        for v in 0..n {
            let d = deg.get(v);
            if tally.spent(1 + d) {
                break 'run;
            }
            if d == 0 {
                continue;
            }
            let share = damping * rank.get(v) / d as f64;
            a.each(v, &mut |t, _, _| {
                let x = next.get(t);
                next.set(t, x + share);
            });
        }
        delta = 0.0;
        for lo in (0..n).step_by(C::PIECE) {
            let hi = lo.saturating_add(C::PIECE).min(n);
            if tally.spent((hi - lo) as u64) {
                break 'run;
            }
            for v in lo..hi {
                delta += (rank.get(v) - next.get(v)).abs();
            }
        }
        rank.swap(&mut next);
        if delta < tolerance {
            break;
        }
    }
    tally.flush();

    PageRank {
        scores: rank,
        iterations,
        delta,
    }
}

/// Brandes' algorithm, unweighted. O(n*m) — fine for graphs up to ~1e5 edges,
/// slow above that; sample with `sources` to approximate.
///
/// `rev` is the reverse of `a` (the same view with every edge flipped): the
/// backward pass walks a node's predecessors through it instead of keeping
/// per-node predecessor lists, so memory stays O(n).
pub fn betweenness_with<A: Adjacency + ?Sized, R: Adjacency + ?Sized>(
    a: &A,
    rev: &R,
    sources: Option<&[usize]>,
    normalize: bool,
) -> StateVec<f64> {
    if crate::meter::active() {
        betweenness_with_counted(a, rev, sources, normalize, Tally::new())
    } else {
        betweenness_with_counted(a, rev, sources, normalize, Free)
    }
}

fn betweenness_with_counted<A: Adjacency + ?Sized, R: Adjacency + ?Sized, C: Count>(
    a: &A,
    rev: &R,
    sources: Option<&[usize]>,
    normalize: bool,
    mut tally: C,
) -> StateVec<f64> {
    let n = a.len();
    let mut score = StateVec::new(n, 0.0f64);
    let mut sigma = StateVec::new(n, 0.0f64);
    let mut dist = StateVec::new(n, -1i64);
    let mut delta = StateVec::new(n, 0.0f64);
    let mut order = StateVec::new(n, 0u64);

    // false once the statement must stop
    let mut run = |s: usize| -> bool {
        if s >= n {
            return true;
        }
        // resetting the per-source arrays looks at every node
        if tally.spent(n as u64) {
            return false;
        }
        sigma.fill(0.0);
        dist.fill(-1);
        delta.fill(0.0);
        let mut len = 0usize;
        let mut q: SpillQueue<u64> = SpillQueue::new();
        sigma.set(s, 1.0);
        dist.set(s, 0);
        q.push_back(s as u64);
        while let Some(v) = q.pop_front() {
            if tally.spent(1) {
                return false;
            }
            let v = v as usize;
            order.set(len, v as u64);
            len += 1;
            let (dv, sv) = (dist.get(v), sigma.get(v));
            a.each(v, &mut |t, _, _| {
                tally.add(1);
                if dist.get(t) < 0 {
                    dist.set(t, dv + 1);
                    q.push_back(t as u64);
                }
                if dist.get(t) == dv + 1 {
                    let x = sigma.get(t);
                    sigma.set(t, x + sv);
                }
            });
        }
        for i in (0..len).rev() {
            if tally.spent(1) {
                return false;
            }
            let w = order.get(i) as usize;
            let coeff = (1.0 + delta.get(w)) / sigma.get(w);
            let dw = dist.get(w);
            // w's predecessors: nodes one level up with an edge into w, once
            // per such edge, as the forward pass counted them.
            rev.each(w, &mut |v, _, _| {
                tally.add(1);
                if dist.get(v) == dw - 1 && dw > 0 {
                    let x = delta.get(v);
                    delta.set(v, x + sigma.get(v) * coeff);
                }
            });
            if w != s {
                let x = score.get(w);
                score.set(w, x + delta.get(w));
            }
        }
        true
    };
    match sources {
        Some(srcs) => {
            for &s in srcs {
                if !run(s) {
                    return score;
                }
            }
        }
        None => {
            for s in 0..n {
                if !run(s) {
                    return score;
                }
            }
        }
    }

    if normalize && n > 2 {
        let scale = 1.0 / ((n - 1) * (n - 2)) as f64;
        for v in 0..n {
            if v % SCAN == 0 && tally.spent(SCAN.min(n - v) as u64) {
                return score;
            }
            let x = score.get(v);
            score.set(v, x * scale);
        }
    }
    tally.flush();
    score
}

/// Brandes over an in-memory projection (the reverse is built here).
pub fn betweenness(csr: &Csr, sources: Option<&[usize]>, normalize: bool) -> StateVec<f64> {
    let rev = csr.reversed();
    betweenness_with(csr, &rev, sources, normalize)
}

/// Closeness centrality: inverse of mean distance to reachable nodes, scaled by
/// the reachable fraction (Wasserman-Faust), so disconnected graphs behave.
pub fn closeness<A: Adjacency + ?Sized>(a: &A, weighted: bool) -> StateVec<f64> {
    if crate::meter::active() {
        closeness_counted(a, weighted, Tally::new())
    } else {
        closeness_counted(a, weighted, Free)
    }
}

fn closeness_counted<A: Adjacency + ?Sized, C: Count>(
    a: &A,
    weighted: bool,
    mut tally: C,
) -> StateVec<f64> {
    let n = a.len();
    let mut out = StateVec::new(n, 0.0f64);
    'run: for s in 0..n {
        // the search counts itself
        if tally.spent(1) {
            break;
        }
        let mut paths = if weighted {
            dijkstra(a, s)
        } else {
            bfs_paths(a, s)
        };
        let mut total = 0.0;
        let mut reached = 0usize;
        // then the distance to every node
        for v in 0..n {
            if v % SCAN == 0 && tally.spent(SCAN.min(n - v) as u64) {
                break 'run;
            }
            let d = paths.dist.get(v);
            if v != s && d.is_finite() {
                total += d;
                reached += 1;
            }
        }
        out.set(
            s,
            if reached > 0 && total > 0.0 {
                (reached as f64 / total) * (reached as f64 / (n.saturating_sub(1)).max(1) as f64)
            } else {
                0.0
            },
        );
    }
    tally.flush();
    out
}

pub fn degree_centrality<A: Adjacency + ?Sized>(a: &A) -> StateVec<f64> {
    if crate::meter::active() {
        degree_centrality_counted(a, Tally::new())
    } else {
        degree_centrality_counted(a, Free)
    }
}

fn degree_centrality_counted<A: Adjacency + ?Sized, C: Count>(
    a: &A,
    mut tally: C,
) -> StateVec<f64> {
    let n = a.len();
    let denom = (n.saturating_sub(1)).max(1) as f64;
    let mut out = StateVec::new(n, 0.0f64);
    for v in 0..n {
        if tally.spent(1) {
            break;
        }
        out.set(v, a.degree(v) as f64 / denom);
    }
    tally.flush();
    out
}

// ----------------------------------------------------------------- structure

pub const NONE: u64 = u64::MAX;

/// Connected components over the given view. Pass a `Dir::Both` view for
/// weakly connected components of a directed graph.
pub fn components<A: Adjacency + ?Sized>(a: &A) -> (StateVec<u64>, u64) {
    if crate::meter::active() {
        components_counted(a, Tally::new())
    } else {
        components_counted(a, Free)
    }
}

fn components_counted<A: Adjacency + ?Sized, C: Count>(
    a: &A,
    mut tally: C,
) -> (StateVec<u64>, u64) {
    let n = a.len();
    let mut comp = StateVec::new(n, NONE);
    let mut count = 0u64;
    let mut q: SpillQueue<u64> = SpillQueue::new();
    // the pass over every node, counted a piece at a time; the searches
    // count as they go
    'run: for s in 0..n {
        if C::COUNTS && s % SCAN == 0 && tally.spent(SCAN.min(n - s) as u64) {
            break;
        }
        if comp.get(s) != NONE {
            continue;
        }
        comp.set(s, count);
        q.push_back(s as u64);
        while let Some(v) = q.pop_front() {
            if tally.spent(1) {
                break 'run;
            }
            if C::COUNTS {
                a.each(v as usize, &mut |t, _, _| {
                    tally.add(1);
                    if comp.get(t) == NONE {
                        comp.set(t, count);
                        q.push_back(t as u64);
                    }
                });
            } else {
                // the callback as it was, capturing nothing more
                a.each(v as usize, &mut |t, _, _| {
                    if comp.get(t) == NONE {
                        comp.set(t, count);
                        q.push_back(t as u64);
                    }
                });
            }
        }
        count += 1;
    }
    tally.flush();
    (comp, count)
}

/// The call stack of an iterative DFS: (node, next neighbour) frames on a
/// spilling stack, with the neighbour lists of the topmost frames cached
/// within a byte limit and re-read for frames below it.
struct DfsFrames {
    frames: SpillStack<(u64, u64)>,
    /// Neighbour lists of the topmost `cache.len()` frames, oldest first.
    cache: VecDeque<Vec<usize>>,
    cache_bytes: usize,
    limit: usize,
}

impl DfsFrames {
    fn new() -> DfsFrames {
        let limit = match crate::ooc::budget_left() {
            None => usize::MAX,
            Some(b) => ((b / 4) as usize).clamp(4 << 10, 64 << 20),
        };
        DfsFrames {
            frames: SpillStack::new(),
            cache: VecDeque::new(),
            cache_bytes: 0,
            limit,
        }
    }

    fn push<A: Adjacency + ?Sized>(&mut self, a: &A, v: usize) {
        self.frames.push((v as u64, 0));
        self.cache_in(a.targets(v));
    }

    fn cache_in(&mut self, nbrs: Vec<usize>) {
        self.cache_bytes += nbrs.len() * 8;
        self.cache.push_back(nbrs);
        while self.cache_bytes > self.limit && self.cache.len() > 1 {
            let old = self.cache.pop_front().unwrap();
            self.cache_bytes -= old.len() * 8;
        }
    }

    /// The top frame's node and its next unvisited neighbour, if any
    /// (advancing past it).
    fn next<A: Adjacency + ?Sized>(&mut self, a: &A) -> Option<(usize, Option<usize>)> {
        let (v, i) = self.frames.pop()?;
        if self.cache.is_empty() {
            self.cache_in(a.targets(v as usize));
        }
        let nbrs = self.cache.back().unwrap();
        let w = nbrs.get(i as usize).copied();
        self.frames.push((v, if w.is_some() { i + 1 } else { i }));
        Some((v as usize, w))
    }

    /// Drop the top frame.
    fn pop(&mut self) {
        self.frames.pop();
        // The cache covers the topmost frames, so if anything is cached the
        // top frame is.
        if let Some(old) = self.cache.pop_back() {
            self.cache_bytes -= old.len() * 8;
        }
    }

    fn top(&mut self) -> Option<usize> {
        self.frames.last().map(|(v, _)| v as usize)
    }
}

/// Tarjan's strongly connected components, iterative.
pub fn strongly_connected<A: Adjacency + ?Sized>(a: &A) -> (StateVec<u64>, u64) {
    if crate::meter::active() {
        strongly_connected_counted(a, Tally::new())
    } else {
        strongly_connected_counted(a, Free)
    }
}

fn strongly_connected_counted<A: Adjacency + ?Sized, C: Count>(
    a: &A,
    mut tally: C,
) -> (StateVec<u64>, u64) {
    let n = a.len();
    let mut index = StateVec::new(n, NONE);
    let mut low = StateVec::new(n, 0u64);
    let mut on_stack = StateVec::new(n, false);
    let mut comp = StateVec::new(n, NONE);
    let mut stack: SpillStack<u64> = SpillStack::new();
    let mut next_index = 0u64;
    let mut count = 0u64;
    let mut call = DfsFrames::new();

    'run: for root in 0..n {
        if tally.spent(1) {
            break;
        }
        if index.get(root) != NONE {
            continue;
        }
        call.push(a, root);
        index.set(root, next_index);
        low.set(root, next_index);
        next_index += 1;
        stack.push(root as u64);
        on_stack.set(root, true);

        // one neighbour looked at, or one node finished, per round
        while let Some((v, next)) = call.next(a) {
            if tally.spent(1) {
                break 'run;
            }
            if let Some(w) = next {
                if index.get(w) == NONE {
                    index.set(w, next_index);
                    low.set(w, next_index);
                    next_index += 1;
                    stack.push(w as u64);
                    on_stack.set(w, true);
                    call.push(a, w);
                } else if on_stack.get(w) {
                    let l = low.get(v).min(index.get(w));
                    low.set(v, l);
                }
            } else {
                if low.get(v) == index.get(v) {
                    while let Some(w) = stack.pop() {
                        // a large component is many nodes to finish
                        if tally.spent(1) {
                            break 'run;
                        }
                        let w = w as usize;
                        on_stack.set(w, false);
                        comp.set(w, count);
                        if w == v {
                            break;
                        }
                    }
                    count += 1;
                }
                call.pop();
                if let Some(pv) = call.top() {
                    let l = low.get(pv).min(low.get(v));
                    low.set(pv, l);
                }
            }
        }
    }
    tally.flush();
    (comp, count)
}

/// Sorted, deduplicated neighbour lists, cached least-recently-used within
/// a byte limit (a quarter of the budget; unlimited without one).
struct NbrCache {
    lists: std::collections::HashMap<usize, (std::rc::Rc<Vec<usize>>, u64)>,
    order: std::collections::BTreeMap<u64, usize>,
    bytes: usize,
    limit: usize,
    tick: u64,
}

impl NbrCache {
    fn new() -> NbrCache {
        NbrCache {
            lists: std::collections::HashMap::new(),
            order: std::collections::BTreeMap::new(),
            bytes: 0,
            limit: crate::ooc::budget_left()
                .map(|b| (b / 4) as usize)
                .unwrap_or(usize::MAX),
            tick: 0,
        }
    }

    fn get<A: Adjacency + ?Sized>(&mut self, a: &A, v: usize) -> std::rc::Rc<Vec<usize>> {
        self.tick += 1;
        if let Some((list, t)) = self.lists.get_mut(&v) {
            self.order.remove(t);
            *t = self.tick;
            self.order.insert(self.tick, v);
            return list.clone();
        }
        let list = std::rc::Rc::new(simple_nbrs(a, v));
        let size = list.len() * 8 + 64;
        while self.bytes + size > self.limit {
            let Some((_, old)) = self.order.pop_first() else {
                break;
            };
            if let Some((l, _)) = self.lists.remove(&old) {
                self.bytes -= l.len() * 8 + 64;
            }
        }
        if self.bytes + size <= self.limit {
            self.bytes += size;
            self.lists.insert(v, (list.clone(), self.tick));
            self.order.insert(self.tick, v);
        }
        list
    }
}

/// Triangle count per node, on an undirected view. Returns (per-node, total).
/// Neighbour lists are fetched as needed, through a bounded cache, rather
/// than all held at once.
pub fn triangles<A: Adjacency + ?Sized>(a: &A) -> (StateVec<u64>, u64) {
    if crate::meter::active() {
        triangles_counted(a, Tally::new())
    } else {
        triangles_counted(a, Free)
    }
}

fn triangles_counted<A: Adjacency + ?Sized, C: Count>(a: &A, mut tally: C) -> (StateVec<u64>, u64) {
    let n = a.len();
    let mut counts = StateVec::new(n, 0u64);
    let mut total = 0u64;
    let mut cache = NbrCache::new();
    'run: for v in 0..n {
        let nv = cache.get(a, v);
        if tally.spent(1 + nv.len() as u64) {
            break;
        }
        for &u in nv.iter() {
            if u <= v {
                continue;
            }
            let nu = cache.get(a, u);
            // the intersection looks at both lists
            if tally.spent((nv.len() + nu.len()) as u64) {
                break 'run;
            }
            // Intersect the two sorted neighbour lists; two hubs' take a
            // look at the meter every so often.
            let big = nv.len() + nu.len() > SCAN;
            let (mut i, mut j, mut k) = (0usize, 0usize, 0usize);
            while i < nv.len() && j < nu.len() {
                if big {
                    k += 1;
                    if k % SCAN == 0 && tally.poll() {
                        break 'run;
                    }
                }
                match nv[i].cmp(&nu[j]) {
                    Ordering::Less => i += 1,
                    Ordering::Greater => j += 1,
                    Ordering::Equal => {
                        let w = nv[i];
                        if w > u {
                            for x in [v, u, w] {
                                let c = counts.get(x);
                                counts.set(x, c + 1);
                            }
                            total += 1;
                        }
                        i += 1;
                        j += 1;
                    }
                }
            }
        }
    }
    tally.flush();
    (counts, total)
}

/// Local clustering coefficient, given triangle counts from `triangles`.
pub fn clustering<A: Adjacency + ?Sized>(a: &A, tri: &mut StateVec<u64>) -> StateVec<f64> {
    if crate::meter::active() {
        clustering_counted(a, tri, Tally::new())
    } else {
        clustering_counted(a, tri, Free)
    }
}

fn clustering_counted<A: Adjacency + ?Sized, C: Count>(
    a: &A,
    tri: &mut StateVec<u64>,
    mut tally: C,
) -> StateVec<f64> {
    let n = a.len();
    let mut out = StateVec::new(n, 0.0f64);
    for v in 0..n {
        let k = simple_nbrs(a, v).len();
        if tally.spent(1 + k as u64) {
            break;
        }
        let k = k as f64;
        out.set(
            v,
            if k > 1.0 {
                2.0 * tri.get(v) as f64 / (k * (k - 1.0))
            } else {
                0.0
            },
        );
    }
    tally.flush();
    out
}

/// k-core decomposition (Batagelj-Zaveršnik): the core number of each node.
pub fn core_numbers<A: Adjacency + ?Sized>(a: &A) -> StateVec<u64> {
    if crate::meter::active() {
        core_numbers_counted(a, Tally::new())
    } else {
        core_numbers_counted(a, Free)
    }
}

fn core_numbers_counted<A: Adjacency + ?Sized, C: Count>(a: &A, mut tally: C) -> StateVec<u64> {
    let n = a.len();
    let mut deg = StateVec::new(n, 0u64);
    let mut max_deg = 0usize;
    for v in 0..n {
        if tally.spent(1) {
            return deg;
        }
        let d = a.degree(v);
        deg.set(v, d as u64);
        max_deg = max_deg.max(d);
    }
    // the bucket sort below looks at every node twice, a piece at a time
    let mut bin = vec![0usize; max_deg + 2];
    for v in 0..n {
        if v % SCAN == 0 && tally.spent(SCAN.min(n - v) as u64) {
            return deg;
        }
        bin[deg.get(v) as usize] += 1;
    }
    let mut start = 0usize;
    for b in bin.iter_mut() {
        let c = *b;
        *b = start;
        start += c;
    }
    let mut pos = StateVec::new(n, 0u64);
    let mut vert = StateVec::new(n, 0u64);
    for v in 0..n {
        if v % SCAN == 0 && tally.spent(SCAN.min(n - v) as u64) {
            return deg;
        }
        let d = deg.get(v) as usize;
        pos.set(v, bin[d] as u64);
        vert.set(bin[d], v as u64);
        bin[d] += 1;
    }
    for d in (1..bin.len()).rev() {
        bin[d] = bin[d - 1];
    }
    bin[0] = 0;

    for i in 0..n {
        let v = vert.get(i) as usize;
        let mut seen = a.targets(v);
        if tally.spent(1 + seen.len() as u64) {
            break;
        }
        sort_unique(&mut seen);
        for (k, u) in seen.into_iter().enumerate() {
            if k % SCAN == SCAN - 1 && tally.poll() {
                break;
            }
            let (du, dv) = (deg.get(u), deg.get(v));
            if du > dv {
                let du = du as usize;
                let pu = pos.get(u) as usize;
                let pw = bin[du];
                let w = vert.get(pw) as usize;
                if u != w {
                    pos.set(u, pw as u64);
                    pos.set(w, pu as u64);
                    vert.set(pu, w as u64);
                    vert.set(pw, u as u64);
                }
                bin[du] += 1;
                deg.set(u, du as u64 - 1);
            }
        }
    }
    tally.flush();
    deg
}

/// Kahn's topological sort: the order as positions. `None` when the graph
/// has a cycle.
pub fn topological_sort<A: Adjacency + ?Sized>(a: &A) -> Option<StateVec<u64>> {
    if crate::meter::active() {
        topological_sort_counted(a, Tally::new())
    } else {
        topological_sort_counted(a, Free)
    }
}

fn topological_sort_counted<A: Adjacency + ?Sized, C: Count>(
    a: &A,
    mut tally: C,
) -> Option<StateVec<u64>> {
    let n = a.len();
    let mut indeg = StateVec::new(n, 0u64);
    for v in 0..n {
        if tally.spent(1) {
            return None;
        }
        a.each(v, &mut |t, _, _| {
            tally.add(1);
            let x = indeg.get(t);
            indeg.set(t, x + 1);
        });
    }
    let mut q: SpillQueue<u64> = SpillQueue::new();
    for v in 0..n {
        if v % SCAN == 0 && tally.spent(SCAN.min(n - v) as u64) {
            return None;
        }
        if indeg.get(v) == 0 {
            q.push_back(v as u64);
        }
    }
    let mut order = StateVec::new(n, 0u64);
    let mut len = 0usize;
    while let Some(v) = q.pop_front() {
        if tally.spent(1) {
            return None;
        }
        order.set(len, v);
        len += 1;
        a.each(v as usize, &mut |t, _, _| {
            tally.add(1);
            let x = indeg.get(t) - 1;
            indeg.set(t, x);
            if x == 0 {
                q.push_back(t as u64);
            }
        });
    }
    tally.flush();
    if len == n {
        Some(order)
    } else {
        None
    }
}

/// Topological levels: each position's level is the length of the longest
/// path reaching it, so a node sits one level below its deepest
/// predecessor and the nodes of one level do not depend on each other.
/// Returns the levels and how many there are; `None` when the graph has a
/// cycle.
pub fn topological_levels<A: Adjacency + ?Sized>(a: &A) -> Option<(StateVec<u64>, u64)> {
    if crate::meter::active() {
        topological_levels_counted(a, Tally::new())
    } else {
        topological_levels_counted(a, Free)
    }
}

fn topological_levels_counted<A: Adjacency + ?Sized, C: Count>(
    a: &A,
    mut tally: C,
) -> Option<(StateVec<u64>, u64)> {
    let n = a.len();
    let mut indeg = StateVec::new(n, 0u64);
    for v in 0..n {
        if tally.spent(1) {
            return None;
        }
        a.each(v, &mut |t, _, _| {
            tally.add(1);
            let x = indeg.get(t);
            indeg.set(t, x + 1);
        });
    }
    let mut q: SpillQueue<u64> = SpillQueue::new();
    for v in 0..n {
        if v % SCAN == 0 && tally.spent(SCAN.min(n - v) as u64) {
            return None;
        }
        if indeg.get(v) == 0 {
            q.push_back(v as u64);
        }
    }
    let mut level = StateVec::new(n, 0u64);
    let mut seen = 0usize;
    let mut count = 0u64;
    while let Some(v) = q.pop_front() {
        if tally.spent(1) {
            return None;
        }
        seen += 1;
        // Final: every predecessor was popped before v's in-degree hit zero.
        let lv = level.get(v as usize);
        count = count.max(lv + 1);
        a.each(v as usize, &mut |t, _, _| {
            tally.add(1);
            if level.get(t) < lv + 1 {
                level.set(t, lv + 1);
            }
            let x = indeg.get(t) - 1;
            indeg.set(t, x);
            if x == 0 {
                q.push_back(t as u64);
            }
        });
    }
    tally.flush();
    if seen == n {
        Some((level, count))
    } else {
        None
    }
}

/// Transitive reduction of a DAG: the ids of the edges a longer path
/// already implies (and of every parallel edge after the first), so that
/// dropping them leaves the same reachability with the fewest edges.
/// `None` when the graph has a cycle. One walk of each node's descendants:
/// O(V·(V+E)) time, O(V) state.
pub fn transitive_reduction<A: Adjacency + ?Sized>(a: &A) -> Option<Vec<u64>> {
    if crate::meter::active() {
        transitive_reduction_counted(a, Tally::new())
    } else {
        transitive_reduction_counted(a, Free)
    }
}

fn transitive_reduction_counted<A: Adjacency + ?Sized, C: Count>(
    a: &A,
    mut tally: C,
) -> Option<Vec<u64>> {
    topological_sort(a)?;
    let n = a.len();
    const UNSEEN: u64 = u64::MAX;
    // seen[w] == u: w is reachable from u in two or more hops.
    let mut seen = StateVec::new(n, UNSEEN);
    // first[w] == u: an edge u->w was already kept.
    let mut first = StateVec::new(n, UNSEEN);
    let mut redundant = Vec::new();
    let mut stack: SpillStack<u64> = SpillStack::new();
    for u in 0..n {
        if tally.spent(1) {
            return None;
        }
        if a.degree(u) < 2 {
            continue;
        }
        let mark = u as u64;
        a.each(u, &mut |c, _, _| {
            if tally.spent(1) {
                return;
            }
            a.each(c, &mut |t, _, _| {
                tally.add(1);
                if seen.get(t) != mark {
                    seen.set(t, mark);
                    stack.push(t as u64);
                }
            });
        });
        while let Some(v) = stack.pop() {
            if tally.spent(1) {
                return None;
            }
            a.each(v as usize, &mut |t, _, _| {
                tally.add(1);
                if seen.get(t) != mark {
                    seen.set(t, mark);
                    stack.push(t as u64);
                }
            });
        }
        if tally.spent(0) {
            return None;
        }
        a.each(u, &mut |w, _, eid| {
            tally.add(1);
            if seen.get(w) == mark || first.get(w) == mark {
                redundant.push(eid);
            } else {
                first.set(w, mark);
            }
        });
    }
    tally.flush();
    Some(redundant)
}

pub fn find_cycle<A: Adjacency + ?Sized>(a: &A) -> Option<Vec<usize>> {
    if crate::meter::active() {
        find_cycle_counted(a, Tally::new())
    } else {
        find_cycle_counted(a, Free)
    }
}

fn find_cycle_counted<A: Adjacency + ?Sized, C: Count>(a: &A, mut tally: C) -> Option<Vec<usize>> {
    let n = a.len();
    // 0 = unvisited, 1 = on stack, 2 = done
    let mut state = StateVec::new(n, 0u8);
    let mut parent = StateVec::new(n, NO_PARENT);
    for root in 0..n {
        if tally.spent(1) {
            return None;
        }
        if state.get(root) != 0 {
            continue;
        }
        let mut call = DfsFrames::new();
        call.push(a, root);
        state.set(root, 1);
        // one neighbour looked at, or one node finished, per round
        while let Some((v, next)) = call.next(a) {
            if tally.spent(1) {
                return None;
            }
            match next {
                Some(w) => match state.get(w) {
                    0 => {
                        state.set(w, 1);
                        parent.set(w, v as u64);
                        call.push(a, w);
                    }
                    1 => {
                        // Walk back from v to w to recover the cycle.
                        let mut cycle = vec![w];
                        let mut cur = v;
                        while cur != w {
                            cycle.push(cur);
                            let p = parent.get(cur);
                            if p == NO_PARENT {
                                break;
                            }
                            cur = p as usize;
                        }
                        cycle.push(w);
                        cycle.reverse();
                        tally.flush();
                        return Some(cycle);
                    }
                    _ => {}
                },
                None => {
                    state.set(v, 2);
                    call.pop();
                }
            }
        }
    }
    tally.flush();
    None
}

/// Label propagation communities. Deterministic: ties break toward the
/// smallest community id, and nodes are swept in index order.
pub fn label_propagation<A: Adjacency + ?Sized>(a: &A, max_iter: u32) -> (StateVec<u64>, u64) {
    if crate::meter::active() {
        label_propagation_counted(a, max_iter, Tally::new())
    } else {
        label_propagation_counted(a, max_iter, Free)
    }
}

fn label_propagation_counted<A: Adjacency + ?Sized, C: Count>(
    a: &A,
    max_iter: u32,
    mut steps: C,
) -> (StateVec<u64>, u64) {
    let n = a.len();
    let mut labels = StateVec::new(n, 0u64);
    for v in 0..n {
        if v % SCAN == 0 && steps.spent(SCAN.min(n - v) as u64) {
            return (labels, 0);
        }
        labels.set(v, v as u64);
    }
    'run: for _ in 0..max_iter {
        let mut changed = false;
        for v in 0..n {
            let d = a.degree(v);
            if steps.spent(1 + d as u64) {
                break 'run;
            }
            if d == 0 {
                continue;
            }
            let mut tally: Vec<(u64, u32)> = Vec::new();
            a.each(v, &mut |t, _, _| {
                if steps.spent(0) {
                    return;
                }
                let l = labels.get(t);
                // the labels compared are looked at too
                match tally.iter().position(|(lab, _)| *lab == l) {
                    Some(i) => {
                        steps.add(i as u64);
                        tally[i].1 += 1
                    }
                    None => {
                        steps.add(tally.len() as u64);
                        tally.push((l, 1))
                    }
                }
            });
            if let Some(&(best, _)) = tally
                .iter()
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
            {
                if labels.get(v) != best {
                    labels.set(v, best);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    // Renumber densely, in order of first appearance. Labels are positions,
    // so the map is an array.
    let mut remap = StateVec::new(n, NONE);
    let mut count = 0u64;
    for v in 0..n {
        if steps.spent(1) {
            break;
        }
        let l = labels.get(v) as usize;
        let mut m = remap.get(l);
        if m == NONE {
            m = count;
            remap.set(l, m);
            count += 1;
        }
        labels.set(v, m);
    }
    steps.flush();
    (labels, count)
}

/// Kruskal minimum spanning forest over an undirected weighted view.
/// Returns the chosen edge ids and the total weight. Candidate edges are
/// sorted externally, so their number is not bounded by memory.
pub fn minimum_spanning_forest<A: Adjacency + ?Sized>(a: &A) -> (Vec<u64>, f64) {
    if crate::meter::active() {
        minimum_spanning_forest_counted(a, Tally::new())
    } else {
        minimum_spanning_forest_counted(a, Free)
    }
}

fn minimum_spanning_forest_counted<A: Adjacency + ?Sized, C: Count>(
    a: &A,
    mut tally: C,
) -> (Vec<u64>, f64) {
    use crate::storage::extsort::Sorter;
    let n = a.len();
    let dir = crate::ooc::temp_dir();
    let mut sorter = Sorter::new(&dir, "mst", 64 << 20).expect("mst sort");
    let mut seq = 0u64;
    for v in 0..n {
        if tally.spent(1) {
            return (Vec::new(), 0.0);
        }
        a.each(v, &mut |t, w, eid| {
            // stopped, the rest of a hub's list is passed over
            if tally.spent(1) {
                return;
            }
            if v < t {
                // Key: weight in total order, then arrival (a stable sort).
                let bits = w.to_bits();
                let k = if bits >> 63 == 1 {
                    !bits
                } else {
                    bits ^ (1 << 63)
                };
                let mut key = Vec::with_capacity(16);
                key.extend_from_slice(&k.to_be_bytes());
                key.extend_from_slice(&seq.to_be_bytes());
                let mut val = Vec::with_capacity(24);
                val.extend_from_slice(&(v as u64).to_le_bytes());
                val.extend_from_slice(&(t as u64).to_le_bytes());
                val.extend_from_slice(&eid.to_le_bytes());
                sorter.push(&key, &val).expect("mst sort");
                seq += 1;
            }
        });
    }
    let mut parent = StateVec::new(n, 0u64);
    for v in 0..n {
        if v % SCAN == 0 && tally.spent(SCAN.min(n - v) as u64) {
            return (Vec::new(), 0.0);
        }
        parent.set(v, v as u64);
    }
    fn find(parent: &mut StateVec<u64>, mut x: usize) -> usize {
        loop {
            let p = parent.get(x) as usize;
            if p == x {
                return x;
            }
            let gp = parent.get(p);
            parent.set(x, gp);
            x = gp as usize;
        }
    }

    let mut chosen = Vec::new();
    let mut total = 0.0;
    let mut it = sorter.finish().expect("mst sort");
    while let Some((key, val)) = it.next().expect("mst sort") {
        if tally.spent(1) {
            break;
        }
        let k = u64::from_be_bytes(key[..8].try_into().unwrap());
        let bits = if k >> 63 == 1 { k ^ (1 << 63) } else { !k };
        let w = f64::from_bits(bits);
        let v = u64::from_le_bytes(val[0..8].try_into().unwrap()) as usize;
        let t = u64::from_le_bytes(val[8..16].try_into().unwrap()) as usize;
        let eid = u64::from_le_bytes(val[16..24].try_into().unwrap());
        let (ra, rb) = (find(&mut parent, v), find(&mut parent, t));
        if ra != rb {
            parent.set(ra, rb as u64);
            chosen.push(eid);
            total += w;
        }
    }
    tally.flush();
    (chosen, total)
}

// ------------------------------------------------------------------ louvain

/// Communities by modularity, in levels, as [`louvain`] found them.
pub struct Louvain {
    /// Per level, finest first: each node of that level's graph (at level
    /// 0 a position of the view) to its community, which is a node of the
    /// next level's graph. Communities are numbered from 0 in the order of
    /// their first member by rank.
    pub maps: Vec<StateVec<u64>>,
    /// Per level: how many communities, and the partition's modularity.
    pub levels: Vec<(u64, f64)>,
}

impl Louvain {
    /// The community of position `v` at level `level` (0 the finest).
    pub fn community(&mut self, v: usize, level: usize) -> u64 {
        let mut x = v as u64;
        for map in self.maps.iter_mut().take(level + 1) {
            x = map.get(x as usize);
        }
        x
    }
}

/// A level of the louvain hierarchy: integer weights, so every sum and
/// every comparison is exact and the same on every tier and toolchain.
trait Level {
    fn n(&self) -> usize;
    /// The weighted degree: the sum of the weights of `v`'s entries.
    fn k(&mut self, v: usize) -> u64;
    /// How many entries `v` has, for the step count.
    fn entries(&mut self, v: usize) -> u64;
    fn each(&mut self, v: usize, f: &mut dyn FnMut(usize, u64));
}

/// The view itself: every entry weighs one, whatever the projection's
/// weights say.
struct Base<'a, A: ?Sized>(&'a A);

impl<A: Adjacency + ?Sized> Level for Base<'_, A> {
    fn n(&self) -> usize {
        self.0.len()
    }
    fn k(&mut self, v: usize) -> u64 {
        self.0.degree(v) as u64
    }
    fn entries(&mut self, v: usize) -> u64 {
        self.0.degree(v) as u64
    }
    fn each(&mut self, v: usize, f: &mut dyn FnMut(usize, u64)) {
        self.0.each(v, &mut |t, _, _| f(t, 1));
    }
}

/// A level made by collapsing the one below: one node per community, an
/// entry per pair of communities with an edge between them, weighing the
/// entries it stands for (a community's own entry: those inside it).
struct Agg {
    n: usize,
    k: StateVec<u64>,
    off: StateVec<u64>,
    adj: StateVec<u64>,
    w: StateVec<u64>,
}

impl Level for Agg {
    fn n(&self) -> usize {
        self.n
    }
    fn k(&mut self, v: usize) -> u64 {
        self.k.get(v)
    }
    fn entries(&mut self, v: usize) -> u64 {
        self.off.get(v + 1) - self.off.get(v)
    }
    fn each(&mut self, v: usize, f: &mut dyn FnMut(usize, u64)) {
        let (lo, hi) = (self.off.get(v), self.off.get(v + 1));
        for i in lo..hi {
            f(self.adj.get(i as usize) as usize, self.w.get(i as usize));
        }
    }
}

/// Communities by modularity with levels (Blondel, Guillaume, Lambiotte
/// and Lefebvre's method), over the view as an undirected graph: an edge
/// is an entry in each endpoint's list (a self-loop two in its own), each
/// weighing one. Deterministic, and exact: weights are integers, so the
/// gain of a move, `k_in(C) * 2m - k_v * tot(C)`, is compared in integer
/// arithmetic, never rounded.
///
/// Each level moves nodes one at a time, in `rank` order (position order
/// when None), to the neighbouring community with the largest gain,
/// staying put unless a move gains strictly, and among equal gains taking
/// the community whose first node has the smallest rank; sweeps repeat
/// until none moves, at most `max_iter` sweeps a level. Every move raises
/// the modularity, so a level never ends below where it started. The
/// communities found are then the nodes of the next level, numbered by
/// their first member in rank order, until a level merges nothing or
/// `max_levels` levels are made. Neighbour order never matters: what a
/// node sees is a sum per community. So with `rank` taken from content,
/// the communities and their numbers are the same for the same data
/// under other ids.
///
/// Per-node state is `StateVec`s, spilling past the budget; the levels
/// above the first hold one entry per pair of neighbouring communities.
pub fn louvain<A: Adjacency + ?Sized>(
    a: &A,
    rank: Option<&mut StateVec<u64>>,
    max_iter: u32,
    max_levels: u32,
) -> Louvain {
    if crate::meter::active() {
        louvain_counted(a, rank, max_iter, max_levels, Tally::new())
    } else {
        louvain_counted(a, rank, max_iter, max_levels, Free)
    }
}

fn louvain_counted<A: Adjacency + ?Sized, C: Count>(
    a: &A,
    rank: Option<&mut StateVec<u64>>,
    max_iter: u32,
    max_levels: u32,
    mut tally: C,
) -> Louvain {
    let n = a.len();
    let mut out = Louvain {
        maps: Vec::new(),
        levels: Vec::new(),
    };
    // The order nodes are taken in (rank -> position) and the tie-break
    // key of a level-0 community (the rank of the node that started it).
    let mut order = StateVec::new(n, 0u64);
    let mut ranks = StateVec::new(n, 0u64);
    match rank {
        Some(r) => {
            for v in 0..n {
                if v % SCAN == 0 && tally.spent(SCAN.min(n - v) as u64) {
                    return out;
                }
                let k = r.get(v);
                ranks.set(v, k);
                order.set(k as usize, v as u64);
            }
        }
        None => {
            for v in 0..n {
                if v % SCAN == 0 && tally.spent(SCAN.min(n - v) as u64) {
                    return out;
                }
                ranks.set(v, v as u64);
                order.set(v, v as u64);
            }
        }
    }
    let mut base = Base(a);
    let first = level(
        &mut base,
        Some((&mut order, &mut ranks)),
        max_iter,
        &mut tally,
    );
    drop(order);
    drop(ranks);
    let Some((map, mut agg, q)) = first else {
        tally.flush();
        return out;
    };
    out.levels.push((agg.n as u64, q));
    out.maps.push(map);
    let mut below = n;
    while (out.levels.len() as u32) < max_levels.max(1) && agg.n < below {
        below = agg.n;
        let Some((map, next, q)) = level(&mut agg, None, max_iter, &mut tally) else {
            break;
        };
        if next.n == below {
            // Nothing merged: the level is the one below again.
            break;
        }
        out.levels.push((next.n as u64, q));
        out.maps.push(map);
        agg = next;
    }
    tally.flush();
    out
}

/// One level: sweeps of moves, then the collapsed graph. None when the
/// statement was stopped.
fn level<L: Level, C: Count>(
    g: &mut L,
    mut order: Option<(&mut StateVec<u64>, &mut StateVec<u64>)>,
    max_iter: u32,
    tally: &mut C,
) -> Option<(StateVec<u64>, Agg, f64)> {
    let n = g.n();
    let mut k = StateVec::new(n, 0u64);
    let mut comm = StateVec::new(n, 0u64);
    let mut tot = StateVec::new(n, 0u64);
    let mut m2 = 0u64;
    for v in 0..n {
        if v % SCAN == 0 && tally.spent(SCAN.min(n - v) as u64) {
            return None;
        }
        let kv = g.k(v);
        k.set(v, kv);
        comm.set(v, v as u64);
        tot.set(v, kv);
        m2 += kv;
    }
    let mut nw = StateVec::new(n, 0u64);
    let mut touched: Vec<u64> = Vec::new();
    let big = m2 as i128;
    for _ in 0..max_iter.max(1) {
        let mut moved = false;
        for r in 0..n {
            let v = match order.as_mut() {
                Some((o, _)) => o.get(r) as usize,
                None => r,
            };
            let e = g.entries(v);
            if tally.spent(1 + e) {
                return None;
            }
            let kv = k.get(v);
            if kv == 0 {
                continue;
            }
            let cv = comm.get(v);
            touched.clear();
            g.each(v, &mut |t, w| {
                if t == v {
                    return;
                }
                let c = comm.get(t);
                let x = nw.get(c as usize);
                if x == 0 {
                    touched.push(c);
                }
                nw.set(c as usize, x + w);
            });
            let t_cv = tot.get(cv as usize) - kv;
            tot.set(cv as usize, t_cv);
            let gain = |win: u64, tt: u64| win as i128 * big - kv as i128 * tt as i128;
            let mut best = cv;
            let mut best_gain = gain(nw.get(cv as usize), t_cv);
            let mut best_tie = 0u64;
            for &c in &touched {
                if c == cv {
                    continue;
                }
                let gc = gain(nw.get(c as usize), tot.get(c as usize));
                let tie = match order.as_mut() {
                    Some((_, rk)) => rk.get(c as usize),
                    None => c,
                };
                if gc > best_gain || (gc == best_gain && best != cv && tie < best_tie) {
                    best = c;
                    best_gain = gc;
                    best_tie = tie;
                }
            }
            tally.add(touched.len() as u64);
            let tb = tot.get(best as usize);
            tot.set(best as usize, tb + kv);
            if best != cv {
                comm.set(v, best);
                moved = true;
            }
            for &c in &touched {
                nw.set(c as usize, 0);
            }
        }
        if !moved {
            break;
        }
    }
    drop(tot);
    // Number the communities by their first member in rank order.
    let mut label = StateVec::new(n, NONE);
    let mut map = StateVec::new(n, 0u64);
    let mut count = 0u64;
    for r in 0..n {
        if r % SCAN == 0 && tally.spent(SCAN.min(n - r) as u64) {
            return None;
        }
        let v = match order.as_mut() {
            Some((o, _)) => o.get(r) as usize,
            None => r,
        };
        let c = comm.get(v) as usize;
        let mut l = label.get(c);
        if l == NONE {
            l = count;
            label.set(c, l);
            count += 1;
        }
        map.set(v, l);
    }
    drop(label);
    drop(comm);
    let n2 = count as usize;
    // Members grouped by community, in rank order within each.
    let mut start = StateVec::new(n2 + 1, 0u64);
    for v in 0..n {
        if v % SCAN == 0 && tally.spent(SCAN.min(n - v) as u64) {
            return None;
        }
        let c = map.get(v) as usize;
        let s = start.get(c + 1);
        start.set(c + 1, s + 1);
    }
    for c in 0..n2 {
        let s = start.get(c) + start.get(c + 1);
        start.set(c + 1, s);
    }
    let mut fill = StateVec::new(n2, 0u64);
    let mut members = StateVec::new(n, 0u64);
    for r in 0..n {
        if r % SCAN == 0 && tally.spent(SCAN.min(n - r) as u64) {
            return None;
        }
        let v = match order.as_mut() {
            Some((o, _)) => o.get(r) as usize,
            None => r,
        };
        let c = map.get(v) as usize;
        let f = fill.get(c);
        let at = start.get(c) + f;
        fill.set(c, f + 1);
        members.set(at as usize, v as u64);
    }
    drop(fill);
    // The collapsed graph, and the modularity of this level's partition.
    let mut total = 0u64;
    for v in 0..n {
        if v % SCAN == 0 && tally.spent(SCAN.min(n - v) as u64) {
            return None;
        }
        total += g.entries(v);
    }
    let mut agg = Agg {
        n: n2,
        k: StateVec::new(n2, 0u64),
        off: StateVec::new(n2 + 1, 0u64),
        adj: StateVec::new(total as usize, 0u64),
        w: StateVec::new(total as usize, 0u64),
    };
    let mut nw = StateVec::new(n2, 0u64);
    let mut used = 0u64;
    let mut q = 0.0f64;
    let m2f = m2 as f64;
    for c in 0..n2 {
        let (lo, hi) = (start.get(c), start.get(c + 1));
        let mut kc = 0u64;
        touched.clear();
        for i in lo..hi {
            let v = members.get(i as usize) as usize;
            let e = g.entries(v);
            if tally.spent(1 + e) {
                return None;
            }
            kc += k.get(v);
            g.each(v, &mut |t, w| {
                let d = map.get(t);
                let x = nw.get(d as usize);
                if x == 0 {
                    touched.push(d);
                }
                nw.set(d as usize, x + w);
            });
        }
        crate::meter::sort(&mut touched);
        let mut inside = 0u64;
        for &d in &touched {
            let x = nw.get(d as usize);
            if d as usize == c {
                inside = x;
            }
            agg.adj.set(used as usize, d);
            agg.w.set(used as usize, x);
            used += 1;
            nw.set(d as usize, 0);
        }
        agg.off.set(c + 1, used);
        agg.k.set(c, kc);
        if m2 > 0 {
            let share = kc as f64 / m2f;
            q += inside as f64 / m2f - share * share;
        }
    }
    Some((map, agg, q))
}

// ------------------------------------------------------------------ steiner

/// A tree connecting given nodes, as [`steiner`] found it (positions of
/// the view).
pub struct Steiner {
    /// The tree's nodes, the given ones it connects included, ascending.
    pub nodes: Vec<usize>,
    /// The tree's edges: (one end, the other, edge id), by edge id.
    pub edges: Vec<(usize, usize, u64)>,
    /// Given nodes it does not connect: in no path from the nodes it does.
    pub unreached: Vec<usize>,
}

/// A small tree connecting the `terminals` (positions), by Mehlhorn's
/// construction of the Kou, Markowsky and Berman approximation, with
/// every edge counting one: grow a shortest-path region round every
/// terminal at once, join the regions along the cheapest edge between
/// each pair that touch, take a minimum spanning tree of the terminals
/// over those joins, and write each join out as its path through the two
/// regions. Its edges are at most `2 (1 - 1/l)` times the fewest any tree
/// connecting them has, `l` the leaves of such a tree (so under twice,
/// and exact for two terminals: a shortest path).
///
/// Terminals not connected to one another give one tree for the group
/// holding most of them (ties to the group of the first by rank); the
/// rest are `unreached`. Every choice between equals goes by `rank`
/// (position when None): which region reaches a node first at a distance,
/// through which parent, which join of two regions, and in which order
/// joins are taken; among parallel edges, by `tie(edge)` then edge id.
/// So with ranks and ties from content, the tree is the same for the same
/// data under other ids.
pub fn steiner<A: Adjacency + ?Sized>(
    a: &A,
    terminals: &[usize],
    rank: Option<&mut StateVec<u64>>,
    tie: &dyn Fn(u64) -> u64,
) -> std::io::Result<Steiner> {
    if crate::meter::active() {
        steiner_counted(a, terminals, rank, tie, Tally::new())
    } else {
        steiner_counted(a, terminals, rank, tie, Free)
    }
}

fn steiner_counted<A: Adjacency + ?Sized, C: Count>(
    a: &A,
    terminals: &[usize],
    mut rank: Option<&mut StateVec<u64>>,
    tie: &dyn Fn(u64) -> u64,
    mut tally: C,
) -> std::io::Result<Steiner> {
    use crate::storage::extsort::Sorter;
    let n = a.len();
    let empty = Steiner {
        nodes: Vec::new(),
        edges: Vec::new(),
        unreached: Vec::new(),
    };
    let rk = |v: usize, rank: &mut Option<&mut StateVec<u64>>| match rank {
        Some(r) => r.get(v),
        None => v as u64,
    };
    // Terminals by rank: their index is what every tie goes by.
    let mut terms: Vec<(u64, usize)> = terminals.iter().map(|&p| (rk(p, &mut rank), p)).collect();
    crate::meter::sort(&mut terms);
    terms.dedup();
    let t = terms.len();
    if t == 0 {
        return Ok(empty);
    }
    let mut dist = StateVec::new(n, u32::MAX);
    let mut src = StateVec::new(n, 0u32);
    let mut par = StateVec::new(n, NONE);
    let mut prank = StateVec::new(n, 0u64);
    let mut pedge = StateVec::new(n, 0u64);
    let mut cur: SpillQueue<u64> = SpillQueue::new();
    for (i, &(_, p)) in terms.iter().enumerate() {
        dist.set(p, 0);
        src.set(p, i as u32);
        cur.push_back(p as u64);
    }
    // Regions grow a layer at a time; a node reached at the same distance
    // from several nodes of the layer before keeps the least (region,
    // parent's rank, edge), whatever order the layer is in.
    let mut d = 0u32;
    while !cur.is_empty() {
        let mut next: SpillQueue<u64> = SpillQueue::new();
        while let Some(u) = cur.pop_front() {
            let u = u as usize;
            if tally.spent(1 + a.degree(u) as u64) {
                return Ok(empty);
            }
            let su = src.get(u);
            let ru = rk(u, &mut rank);
            a.each(u, &mut |w, _, e| {
                let dw = dist.get(w);
                if dw == u32::MAX {
                    dist.set(w, d + 1);
                    src.set(w, su);
                    par.set(w, u as u64);
                    prank.set(w, ru);
                    pedge.set(w, e);
                    next.push_back(w as u64);
                } else if dw == d + 1 {
                    let (sw, rw, ew) = (src.get(w), prank.get(w), pedge.get(w));
                    let better = (su, ru)
                        .cmp(&(sw, rw))
                        .then_with(|| (tie(e), e).cmp(&(tie(ew), ew)))
                        .is_lt();
                    if better {
                        src.set(w, su);
                        par.set(w, u as u64);
                        prank.set(w, ru);
                        pedge.set(w, e);
                    }
                }
            });
        }
        cur = next;
        d += 1;
    }
    // The cheapest edge between each pair of regions that touch.
    let dir = crate::ooc::temp_dir();
    let budget = (crate::ooc::budget_left().unwrap_or(64 << 20) / 4).max(64 << 10) as usize;
    let mut joins = Sorter::new(&dir, "steiner-joins", budget)?;
    for u in 0..n {
        if tally.spent(1 + a.degree(u) as u64) {
            return Ok(empty);
        }
        let du = dist.get(u);
        if du == u32::MAX {
            continue;
        }
        let su = src.get(u);
        let ru = rk(u, &mut rank);
        let mut found: Vec<(usize, u64)> = Vec::new();
        a.each(u, &mut |w, _, e| found.push((w, e)));
        for (w, e) in found {
            let dw = dist.get(w);
            let sw = src.get(w);
            if dw == u32::MAX || sw == su {
                continue;
            }
            let rw = rk(w, &mut rank);
            let len = du as u64 + dw as u64 + 1;
            // Seen from the region of the lower index.
            let (sa, sb, ra, rb, ua, ub) = if su < sw {
                (su, sw, ru, rw, u, w)
            } else {
                (sw, su, rw, ru, w, u)
            };
            let mut key = Vec::with_capacity(48);
            key.extend_from_slice(&sa.to_be_bytes());
            key.extend_from_slice(&sb.to_be_bytes());
            key.extend_from_slice(&len.to_be_bytes());
            key.extend_from_slice(&ra.to_be_bytes());
            key.extend_from_slice(&rb.to_be_bytes());
            key.extend_from_slice(&tie(e).to_be_bytes());
            key.extend_from_slice(&e.to_be_bytes());
            let mut val = Vec::with_capacity(16);
            val.extend_from_slice(&(ua as u64).to_be_bytes());
            val.extend_from_slice(&(ub as u64).to_be_bytes());
            joins.push(&key, &val)?;
        }
    }
    // The best join of each pair, then all of them by length for Kruskal.
    let mut sorted = joins.finish()?;
    let mut byl = Sorter::new(&dir, "steiner-kruskal", budget)?;
    let mut last: Option<[u8; 8]> = None;
    while let Some((k, v)) = sorted.next()? {
        if tally.spent(1) {
            return Ok(empty);
        }
        let pair: [u8; 8] = k[..8].try_into().unwrap();
        if last == Some(pair) {
            continue;
        }
        last = Some(pair);
        let mut key = k[8..16].to_vec();
        key.extend_from_slice(&k);
        byl.push(&key, &v)?;
    }
    let mut parent: Vec<u32> = (0..t as u32).collect();
    fn find(p: &mut [u32], mut x: u32) -> u32 {
        while p[x as usize] != x {
            let up = p[p[x as usize] as usize];
            p[x as usize] = up;
            x = up;
        }
        x
    }
    let mut chosen: Vec<(u32, u32, usize, usize, u64)> = Vec::new();
    let mut sorted = byl.finish()?;
    while let Some((k, v)) = sorted.next()? {
        if tally.spent(1) {
            return Ok(empty);
        }
        let sa = u32::from_be_bytes(k[8..12].try_into().unwrap());
        let sb = u32::from_be_bytes(k[12..16].try_into().unwrap());
        let e = u64::from_be_bytes(k[k.len() - 8..].try_into().unwrap());
        let (x, y) = (find(&mut parent, sa), find(&mut parent, sb));
        if x == y {
            continue;
        }
        parent[x.max(y) as usize] = x.min(y);
        let ua = u64::from_be_bytes(v[..8].try_into().unwrap()) as usize;
        let ub = u64::from_be_bytes(v[8..16].try_into().unwrap()) as usize;
        chosen.push((sa, sb, ua, ub, e));
    }
    // The group holding most terminals; ties to the first terminal's.
    let mut size = vec![0u32; t];
    for i in 0..t as u32 {
        let r = find(&mut parent, i);
        size[r as usize] += 1;
    }
    let mut group = find(&mut parent, 0);
    for i in 0..t as u32 {
        let r = find(&mut parent, i);
        if size[r as usize] > size[group as usize] {
            group = r;
        }
    }
    let mut in_tree = StateVec::new(n, false);
    let mut nodes: Vec<usize> = Vec::new();
    let mut edges: Vec<(usize, usize, u64)> = Vec::new();
    let mut walk = |x0: usize,
                    in_tree: &mut StateVec<bool>,
                    nodes: &mut Vec<usize>,
                    edges: &mut Vec<(usize, usize, u64)>,
                    tally: &mut C|
     -> bool {
        let mut x = x0;
        while !in_tree.get(x) {
            if tally.spent(1) {
                return false;
            }
            in_tree.set(x, true);
            nodes.push(x);
            if dist.get(x) == 0 {
                break;
            }
            let p = par.get(x) as usize;
            edges.push((x, p, pedge.get(x)));
            x = p;
        }
        true
    };
    for &(sa, _, ua, ub, e) in &chosen {
        if find(&mut parent, sa) != group {
            continue;
        }
        if !walk(ua, &mut in_tree, &mut nodes, &mut edges, &mut tally)
            || !walk(ub, &mut in_tree, &mut nodes, &mut edges, &mut tally)
        {
            return Ok(empty);
        }
        edges.push((ua, ub, e));
    }
    let mut unreached = Vec::new();
    for (i, &(_, p)) in terms.iter().enumerate() {
        if find(&mut parent, i as u32) == group {
            if !in_tree.get(p) {
                in_tree.set(p, true);
                nodes.push(p);
            }
        } else {
            unreached.push(p);
        }
    }
    crate::meter::sort(&mut nodes);
    edges.sort_by_key(|e| e.2);
    unreached.sort_unstable();
    tally.flush();
    Ok(Steiner {
        nodes,
        edges,
        unreached,
    })
}
