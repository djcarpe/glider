//! What a whole-graph procedure costs, end to end through `CALL`: for
//! measuring that counting steps against the statement budget is cheap
//! (docs/DERIVED.md, "Budgets for procedures").
//!
//!   algobench [nodes] [edges] [runs]
//!
//! Builds an in-memory graph of `nodes` nodes and `edges` random edges
//! (default 200,000 and 1,200,000, from a fixed seed), then runs each
//! statement `runs` times (default 7) and prints the fastest and the median
//! run in milliseconds. With `BUDGET=1` every statement runs under a step
//! budget too large to be reached, so the meter is counting but never stops.
//! `ONLY=<name>` runs only the statements whose name starts with it.
//!
//! With `LOUVAIN=1` it races `algo::louvain` (no budget set, so its
//! counting compiles away) against `bare_louvain` below, the same
//! algorithm with no counting at all, and with `AA=1` the bare copy
//! against itself as the control.
//!
//! With `CORE=1` it instead times the algorithms themselves on one
//! in-memory projection, the engine's against a copy of the code as it was
//! before it counted steps (below), interleaved run by run in one process
//! so that the machine's load falls on both alike.
use std::time::Instant;

use glider::algo::{self, Adjacency};
use glider::graph::Graph;
use glider::ooc::{SpillQueue, StateVec};
use glider::query::{self, QueryLimits};
use glider::{Dir, Value};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |i: usize, d: u64| args.get(i).and_then(|s| s.parse().ok()).unwrap_or(d);
    let (nodes, edges, runs) = (arg(1, 200_000), arg(2, 1_200_000), arg(3, 7) as usize);
    let budget = std::env::var("BUDGET").map(|v| v == "1").unwrap_or(false);

    let mut g = Graph::memory();
    g.autocommit = false;
    let t = Instant::now();
    let ids: Vec<u64> = (0..nodes)
        .map(|i| {
            g.add_node(&["N".into()], vec![("i".into(), Value::Int(i as i64))])
                .unwrap()
        })
        .collect();
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    for _ in 0..edges {
        let (a, b) = (next() % nodes, next() % nodes);
        g.add_edge(ids[a as usize], ids[b as usize], "E", vec![])
            .unwrap();
    }
    g.commit().unwrap();
    g.autocommit = true;
    eprintln!(
        "graph: {nodes} nodes, {edges} edges in {:.1} s{}",
        t.elapsed().as_secs_f64(),
        if budget { "; under a step budget" } else { "" }
    );

    if std::env::var("CORE").map(|v| v == "1").unwrap_or(false) {
        core(&g, runs);
        return;
    }
    if std::env::var("LOUVAIN").map(|v| v == "1").unwrap_or(false) {
        louvain(&g, runs);
        return;
    }
    let limits = QueryLimits {
        max_rows: usize::MAX,
        max_bytes: u64::MAX,
        max_millis: None,
        max_steps: budget.then_some(u64::MAX / 2),
    };
    let from = ids[0];
    let bfs_walk = format!("CALL bfs(from: {from}, dir: \"both\", top: 100000000)");
    let bfs_mem = format!("CALL bfs(from: {from}, dir: \"both\", tier: \"mem\", top: 100000000)");
    let statements = [
        ("degree", "CALL degree(top: 10)"),
        ("pagerank", "CALL pagerank(top: 10)"),
        (
            "pagerank ooc",
            "CALL pagerank(top: 10, tier: \"ooc\", iterations: 5)",
        ),
        ("bfs walk", bfs_walk.as_str()),
        ("bfs mem", bfs_mem.as_str()),
        ("components", "CALL components(top: 10)"),
    ];
    let only = std::env::var("ONLY").ok();
    for (name, src) in statements {
        if only.as_deref().is_some_and(|o| !name.starts_with(o)) {
            continue;
        }
        let mut times = Vec::new();
        let mut rows = 0;
        for _ in 0..runs {
            let t = Instant::now();
            let r = query::execute_capped(&mut g, src, &[], limits).unwrap();
            times.push(t.elapsed().as_secs_f64() * 1e3);
            rows = r.rows.len();
        }
        times.sort_by(|a, b| a.total_cmp(b));
        println!(
            "{name:<14} min {:>8.1} ms  median {:>8.1} ms  ({rows} rows)",
            times[0],
            times[times.len() / 2]
        );
    }
}

/// Fastest of `runs` interleaved runs of `old` and `new`, in milliseconds.
fn race(runs: usize, old: &mut dyn FnMut() -> f64, new: &mut dyn FnMut() -> f64) -> (f64, f64) {
    let (mut a, mut b) = (f64::MAX, f64::MAX);
    let (mut x, mut y) = (0.0, 0.0);
    for _ in 0..runs {
        let t = Instant::now();
        x += old();
        a = a.min(t.elapsed().as_secs_f64() * 1e3);
        let t = Instant::now();
        y += new();
        b = b.min(t.elapsed().as_secs_f64() * 1e3);
    }
    assert_eq!(x, y, "the two must compute the same");
    (a, b)
}

fn core(g: &Graph, runs: usize) {
    let out = g.csr(Dir::Out, None, None);
    let both = g.csr(Dir::Both, None, None);
    let report = |name: &str, (a, b): (f64, f64)| {
        println!(
            "{name:<14} before {a:>8.1} ms  after {b:>8.1} ms  ({:+.1}%)",
            (b / a - 1.0) * 100.0
        )
    };
    report(
        "pagerank",
        race(
            runs,
            &mut || old_pagerank(&out, 0.85, 20).get(0),
            &mut || algo::pagerank(&out, 0.85, 20, 0.0).scores.get(0),
        ),
    );
    {
        // through the projection a CALL uses
        let proj = g.projection(Dir::Out, None, None, glider::graph::Tier::Mem);
        report(
            "pagerank proj",
            race(
                runs,
                &mut || old_pagerank(&proj, 0.85, 20).get(0),
                &mut || algo::pagerank(&proj, 0.85, 20, 0.0).scores.get(0),
            ),
        );
        if std::env::var("AA").is_ok() {
            report(
                "proj A/A",
                race(
                    runs,
                    &mut || old_pagerank(&proj, 0.85, 20).get(0),
                    &mut || old_pagerank(&proj, 0.85, 20).get(0),
                ),
            );
        }
    }
    if std::env::var("AA").is_ok() {
        // the old code against itself: how much the order of the race says
        report(
            "pagerank A/A",
            race(
                runs,
                &mut || old_pagerank(&out, 0.85, 20).get(0),
                &mut || old_pagerank(&out, 0.85, 20).get(0),
            ),
        );
    }
    report(
        "bfs",
        race(runs, &mut || old_bfs(&both, 0) as f64, &mut || {
            let mut n = 0;
            algo::bfs_each(&both, 0, None, &mut |_| {
                n += 1;
                true
            });
            n as f64
        }),
    );
    report(
        "components",
        race(runs, &mut || old_components(&both) as f64, &mut || {
            algo::components(&both).1 as f64
        }),
    );
    // bfs, components and k-core through the projection a CALL uses
    let pboth = g.projection(Dir::Both, None, None, glider::graph::Tier::Mem);
    report(
        "bfs proj",
        race(runs, &mut || old_bfs(&pboth, 0) as f64, &mut || {
            let mut n = 0;
            algo::bfs_each(&pboth, 0, None, &mut |_| {
                n += 1;
                true
            });
            n as f64
        }),
    );
    report(
        "components proj",
        race(runs, &mut || old_components(&pboth) as f64, &mut || {
            algo::components(&pboth).1 as f64
        }),
    );
    report(
        "kcore proj",
        race(
            runs,
            &mut || old_core_numbers(&pboth).get(7) as f64,
            &mut || algo::core_numbers(&pboth).get(7) as f64,
        ),
    );
}

fn old_core_numbers<A: Adjacency + ?Sized>(a: &A) -> StateVec<u64> {
    let n = a.len();
    let mut deg = StateVec::new(n, 0u64);
    let mut max_deg = 0usize;
    for v in 0..n {
        let d = a.degree(v);
        deg.set(v, d as u64);
        max_deg = max_deg.max(d);
    }
    let mut bin = vec![0usize; max_deg + 2];
    for v in 0..n {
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
        seen.sort_unstable();
        seen.dedup();
        for u in seen {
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
    deg
}

// The algorithms as they were before they counted steps, for `CORE=1`.

fn old_pagerank<A: Adjacency + ?Sized>(a: &A, damping: f64, max_iter: u32) -> StateVec<f64> {
    let n = a.len();
    let base = 1.0 / n as f64;
    let mut rank = StateVec::new(n, base);
    let mut next = StateVec::new(n, 0.0f64);
    let mut deg = StateVec::new(n, 0u64);
    for v in 0..n {
        deg.set(v, a.degree(v) as u64);
    }
    for _ in 0..max_iter {
        let mut dangling = 0.0;
        for v in 0..n {
            if deg.get(v) == 0 {
                dangling += rank.get(v);
            }
        }
        let leak = damping * dangling * base;
        next.fill((1.0 - damping) * base + leak);
        for v in 0..n {
            let d = deg.get(v);
            if d == 0 {
                continue;
            }
            let share = damping * rank.get(v) / d as f64;
            a.each(v, &mut |t, _, _| {
                let x = next.get(t);
                next.set(t, x + share);
            });
        }
        let mut delta = 0.0;
        for v in 0..n {
            delta += (rank.get(v) - next.get(v)).abs();
        }
        rank.swap(&mut next);
        if delta < 0.0 {
            break;
        }
    }
    rank
}

fn old_bfs<A: Adjacency + ?Sized>(a: &A, source: usize) -> usize {
    let n = a.len();
    let mut seen = StateVec::new(n, false);
    let mut q: SpillQueue<(u64, u32, u64)> = SpillQueue::new();
    seen.set(source, true);
    q.push_back((source as u64, 0, u64::MAX));
    let mut visits = 0;
    while let Some((v, d, _)) = q.pop_front() {
        let v = v as usize;
        visits += 1;
        a.each(v, &mut |t, _, _| {
            if !seen.get(t) {
                seen.set(t, true);
                q.push_back((t as u64, d + 1, v as u64));
            }
        });
    }
    visits
}

fn old_components<A: Adjacency + ?Sized>(a: &A) -> u64 {
    let n = a.len();
    let mut comp = StateVec::new(n, u64::MAX);
    let mut count = 0u64;
    let mut q: SpillQueue<u64> = SpillQueue::new();
    for s in 0..n {
        if comp.get(s) != u64::MAX {
            continue;
        }
        comp.set(s, count);
        q.push_back(s as u64);
        while let Some(v) = q.pop_front() {
            a.each(v as usize, &mut |t, _, _| {
                if comp.get(t) == u64::MAX {
                    comp.set(t, count);
                    q.push_back(t as u64);
                }
            });
        }
        count += 1;
    }
    count
}

// ------------------------------------------------------------- louvain

fn louvain(g: &Graph, runs: usize) {
    let p = g.projection(Dir::Both, None, None, glider::graph::Tier::Mem);
    let report = |name: &str, (a, b): (f64, f64)| {
        println!(
            "{name:<14} bare {a:>8.1} ms  engine {b:>8.1} ms  ({:+.2}%)",
            (b / a - 1.0) * 100.0
        )
    };
    let engine = || {
        let lv = algo::louvain(&p, None, 50, 32);
        lv.levels.last().map(|x| x.1).unwrap_or(0.0)
    };
    report(
        "louvain",
        race(runs, &mut || bare_louvain(&p), &mut || engine()),
    );
    if std::env::var("AA").is_ok() {
        report(
            "louvain A/A",
            race(runs, &mut || bare_louvain(&p), &mut || bare_louvain(&p)),
        );
    }
}

/// `algo::louvain` as written, without a single count: the reference
/// that counting with no budget set is measured against. Returns the top
/// level's modularity.
fn bare_louvain<A: Adjacency + ?Sized>(a: &A) -> f64 {
    // A level as (k, entries of each node as (target, weight)) in flat
    // StateVecs; level 0 is the view itself.
    struct Agg {
        n: usize,
        k: StateVec<u64>,
        off: StateVec<u64>,
        adj: StateVec<u64>,
        w: StateVec<u64>,
    }
    enum L<'a, A: ?Sized> {
        Base(&'a A),
        Agg(Box<Agg>),
    }
    impl<A: Adjacency + ?Sized> L<'_, A> {
        fn n(&self) -> usize {
            match self {
                L::Base(a) => a.len(),
                L::Agg(g) => g.n,
            }
        }
        fn k(&mut self, v: usize) -> u64 {
            match self {
                L::Base(a) => a.degree(v) as u64,
                L::Agg(g) => g.k.get(v),
            }
        }
        fn each(&mut self, v: usize, f: &mut dyn FnMut(usize, u64)) {
            match self {
                L::Base(a) => a.each(v, &mut |t, _, _| f(t, 1)),
                L::Agg(g) => {
                    let (lo, hi) = (g.off.get(v), g.off.get(v + 1));
                    for i in lo..hi {
                        f(g.adj.get(i as usize) as usize, g.w.get(i as usize));
                    }
                }
            }
        }
        fn entries(&mut self, v: usize) -> u64 {
            match self {
                L::Base(a) => a.degree(v) as u64,
                L::Agg(g) => g.off.get(v + 1) - g.off.get(v),
            }
        }
    }
    const NONE: u64 = u64::MAX;
    let mut g: L<'_, A> = L::Base(a);
    let mut below = usize::MAX;
    let mut q_top = 0.0;
    for level in 0..32 {
        let n = g.n();
        if level > 0 && n >= below {
            break;
        }
        below = n;
        let mut k = StateVec::new(n, 0u64);
        let mut comm = StateVec::new(n, 0u64);
        let mut tot = StateVec::new(n, 0u64);
        let mut m2 = 0u64;
        for v in 0..n {
            let kv = g.k(v);
            k.set(v, kv);
            comm.set(v, v as u64);
            tot.set(v, kv);
            m2 += kv;
        }
        let mut nw = StateVec::new(n, 0u64);
        let mut touched: Vec<u64> = Vec::new();
        let big = m2 as i128;
        for _ in 0..50 {
            let mut moved = false;
            for v in 0..n {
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
                for &c in &touched {
                    if c == cv {
                        continue;
                    }
                    let gc = gain(nw.get(c as usize), tot.get(c as usize));
                    if gc > best_gain || (gc == best_gain && best != cv && c < best) {
                        best = c;
                        best_gain = gc;
                    }
                }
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
        let mut label = StateVec::new(n, NONE);
        let mut map = StateVec::new(n, 0u64);
        let mut count = 0u64;
        for v in 0..n {
            let c = comm.get(v) as usize;
            let mut l = label.get(c);
            if l == NONE {
                l = count;
                label.set(c, l);
                count += 1;
            }
            map.set(v, l);
        }
        let n2 = count as usize;
        if level > 0 && n2 == n {
            break;
        }
        let mut start = StateVec::new(n2 + 1, 0u64);
        for v in 0..n {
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
        for v in 0..n {
            let c = map.get(v) as usize;
            let f = fill.get(c);
            members.set((start.get(c) + f) as usize, v as u64);
            fill.set(c, f + 1);
        }
        let mut total = 0u64;
        for v in 0..n {
            total += g.entries(v);
        }
        let mut agg = Agg {
            n: n2,
            k: StateVec::new(n2, 0u64),
            off: StateVec::new(n2 + 1, 0u64),
            adj: StateVec::new(total as usize, 0u64),
            w: StateVec::new(total as usize, 0u64),
        };
        let mut nw2 = StateVec::new(n2, 0u64);
        let mut used = 0u64;
        let mut q = 0.0f64;
        let m2f = m2 as f64;
        for c in 0..n2 {
            let mut kc = 0u64;
            touched.clear();
            for i in start.get(c)..start.get(c + 1) {
                let v = members.get(i as usize) as usize;
                kc += k.get(v);
                g.each(v, &mut |t, w| {
                    let d = map.get(t);
                    let x = nw2.get(d as usize);
                    if x == 0 {
                        touched.push(d);
                    }
                    nw2.set(d as usize, x + w);
                });
            }
            touched.sort_unstable();
            let mut inside = 0u64;
            for &d in &touched {
                let x = nw2.get(d as usize);
                if d as usize == c {
                    inside = x;
                }
                agg.adj.set(used as usize, d);
                agg.w.set(used as usize, x);
                used += 1;
                nw2.set(d as usize, 0);
            }
            agg.off.set(c + 1, used);
            agg.k.set(c, kc);
            if m2 > 0 {
                let share = kc as f64 / m2f;
                q += inside as f64 / m2f - share * share;
            }
        }
        q_top = q;
        g = L::Agg(Box::new(agg));
    }
    q_top
}
