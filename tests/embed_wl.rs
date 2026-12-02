//! `embed.wl` (docs/DERIVED.md, "embed", wl): vectors that depend on
//! content only, whose inner products are the Weisfeiler-Lehman subtree
//! kernel, and whose updates recompute what a change can reach and
//! nothing else.
//!
//! The references here do not use `embed.wl`: colours come from
//! `structure.colors`, surroundings from a breadth-first walk over the
//! engine's adjacency, features from the hash as the documents define it.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use glider::ext::slices;
use glider::ext::structure::sip128;
use glider::ext::vector::{self, Target};
use glider::graph::Graph;
use glider::query::{self, QueryResult};
use glider::value::Value;
use glider::Dir;

fn q(g: &mut Graph, src: &str) -> QueryResult {
    query::execute(g, src).unwrap_or_else(|e| panic!("{src}: {e}"))
}

fn end(r: &QueryResult) -> slices::End {
    slices::split(r)
        .unwrap_or_else(|| panic!("no end row: {:?}", r.message))
        .1
}

fn col(r: &QueryResult, c: &str) -> usize {
    r.columns.iter().position(|x| x == c).unwrap()
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

/// A generated graph as data: nodes (label, k, t) and edges (from, to,
/// type), with repeated pieces so that some surroundings are alike.
struct Spec {
    nodes: Vec<(&'static str, i64, i64)>,
    edges: Vec<(usize, usize, &'static str)>,
}

fn spec(seed: u64, n: usize) -> Spec {
    let mut r = Rng(0x9e37 + seed * 7919);
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    // Copies of a small tree, so that alike surroundings occur.
    let copies = 3 + r.below(3) as usize;
    for _ in 0..copies {
        let root = nodes.len();
        nodes.push(("Line", 0, 1));
        for s in 0..3 {
            let st = nodes.len();
            nodes.push(("Station", s, 2));
            edges.push((root, st, "HAS"));
            for e in 0..2 {
                let el = nodes.len();
                nodes.push(("Element", e, 3));
                edges.push((st, el, "HAS"));
            }
        }
    }
    // Then random nodes and edges.
    let labels = ["Line", "Station", "Element", "Tool"];
    while nodes.len() < n {
        nodes.push((
            labels[r.below(4) as usize],
            r.below(3) as i64,
            r.below(2) as i64,
        ));
    }
    for _ in 0..n {
        let (a, b) = (r.below(n as u64) as usize, r.below(n as u64) as usize);
        edges.push((a, b, ["HAS", "USES"][r.below(2) as usize]));
    }
    Spec { nodes, edges }
}

/// Load a spec, its nodes and edges in the order `order` gives (a
/// permutation), padding ids with unrelated nodes deleted after, so that
/// ids differ from another load. Each node keeps its index in `i`, which
/// no colour reads.
fn load(s: &Spec, order: &[usize], pad: usize, g: &mut Graph) -> Vec<u64> {
    for _ in 0..pad {
        let x = g.add_node(&["Pad".into()], vec![]).unwrap();
        g.delete_node(x).unwrap();
    }
    let mut ids = vec![0u64; s.nodes.len()];
    for &i in order {
        let (l, k, t) = s.nodes[i];
        ids[i] = g
            .add_node(
                &[l.into()],
                vec![
                    ("k".into(), Value::Int(k)),
                    ("t".into(), Value::Int(t)),
                    ("i".into(), Value::Int(i as i64)),
                ],
            )
            .unwrap();
    }
    let mut eo: Vec<usize> = (0..s.edges.len()).collect();
    // Edges in reverse of the node order's parity.
    if order.first() != Some(&0) {
        eo.reverse();
    }
    for e in eo {
        let (a, b, t) = s.edges[e];
        g.add_edge(ids[a], ids[b], t, vec![]).unwrap();
    }
    for x in [
        "CREATE EXTENSION changes",
        "CREATE EXTENSION vector",
        "CREATE EXTENSION embed",
        "CREATE EXTENSION structure",
    ] {
        q(g, x);
    }
    ids
}

fn shuffled(n: usize, seed: u64) -> Vec<usize> {
    let mut v: Vec<usize> = (0..n).collect();
    let mut r = Rng(seed | 1);
    for i in (1..n).rev() {
        let j = r.below(i as u64 + 1) as usize;
        v.swap(i, j);
    }
    v
}

fn vec_of(g: &Graph, space: &str, t: &Target) -> Option<Vec<f32>> {
    let s = vector::space(g, space)?;
    vector::get(g, &s, t).map(|(v, _)| v)
}

fn bits(v: &[f32]) -> Vec<u32> {
    v.iter().map(|x| x.to_bits()).collect()
}

const CALLS: [&str; 4] = [
    "CALL embed.wl(space: 'N', depth: 2, dims: 256)",
    "CALL embed.wl(space: 'NB', depth: 3, dims: 128, dir: 'both', props: ['k'], types: ['HAS'])",
    "CALL embed.wl(space: 'S', depth: 2, dims: 256, by: 'property', key: 't')",
    "CALL embed.wl(space: 'G', depth: 3, dims: 256, by: 'graph', labels: ['Station', 'Element'])",
];

fn space_of(call: &str) -> String {
    let at = call.find("space: '").unwrap() + 8;
    call[at..].split('\'').next().unwrap().to_string()
}

/// Every vector of a space, by a content key: a node's `i`, or a set's key.
fn by_content(g: &Graph, space: &str, ids: &[u64]) -> BTreeMap<String, Vec<u32>> {
    let s = vector::space(g, space).unwrap();
    let back: HashMap<u64, usize> = ids.iter().enumerate().map(|(i, &id)| (id, i)).collect();
    let mut out = BTreeMap::new();
    let mut after: Option<Vec<u8>> = None;
    loop {
        let batch = vector::metas_after(g, &s, after.as_deref(), 1000);
        if batch.is_empty() {
            return out;
        }
        for (tb, _) in batch {
            let t = Target::from_bytes(s.of, &tb).unwrap();
            let key = match &t {
                Target::Id(id) => format!("node {}", back[id]),
                Target::Key(k) => k.clone(),
            };
            let v = vector::get(g, &s, &t).unwrap().0;
            out.insert(key, bits(&v));
            after = Some(tb);
        }
    }
}

#[test]
fn vectors_depend_on_content_only_across_ids_orders_tiers_and_databases() {
    let dir = std::env::temp_dir().join(format!("glider-wl-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for seed in 1..=4u64 {
        let s = spec(seed, 60);
        let n = s.nodes.len();
        let mut a = Graph::memory();
        let ia = load(&s, &(0..n).collect::<Vec<_>>(), 0, &mut a);
        let mut b = Graph::memory();
        let ib = load(&s, &shuffled(n, seed * 31), 17, &mut b);
        let path = dir.join(format!("c{seed}.db"));
        let mut c = Graph::open(&path, glider::Sync::Normal).unwrap();
        let ic = load(&s, &shuffled(n, seed * 77), 5, &mut c);
        // Another procedure's seed does not matter.
        q(
            &mut b,
            "CALL embed.fastrp(space: 'other', dims: 8, seed: 99)",
        );
        for call in CALLS {
            let name = space_of(call);
            q(&mut a, call);
            // In pieces in the copies, so the run's slicing does not matter.
            let mut r = q(
                &mut b,
                &format!("{}, limit: 7)", call.trim_end_matches(')')),
            );
            while !end(&r).complete_() {
                let next = match end(&r).next {
                    Some(Value::Text(t)) => t,
                    x => panic!("{x:?}"),
                };
                r = q(
                    &mut b,
                    &format!("{}, limit: 7, after: '{next}')", call.trim_end_matches(')')),
                );
            }
            q(&mut c, call);
            let (va, vb, vc) = (
                by_content(&a, &name, &ia),
                by_content(&b, &name, &ib),
                by_content(&c, &name, &ic),
            );
            assert!(!va.is_empty(), "{call}");
            assert_eq!(va, vb, "seed {seed} {call}: renamed and reordered");
            assert_eq!(va, vc, "seed {seed} {call}: on file");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Colours at depths 0..=d of every node, from `structure.colors`.
fn colours(g: &mut Graph, d: u8, extra: &str) -> Vec<HashMap<u64, u128>> {
    (0..=d)
        .map(|k| {
            let mut out = HashMap::new();
            let call = format!("CALL structure.colors(depth: {k}{extra}, limit: 10000)");
            let mut r = q(g, &call);
            loop {
                let (rows, e) = slices::split(&r).unwrap();
                for row in rows {
                    let (Value::Int(id), Value::Text(c)) = (&row[0], &row[1]) else {
                        panic!("{row:?}")
                    };
                    out.insert(*id as u64, u128::from_str_radix(c, 16).unwrap());
                }
                match e.next {
                    Some(Value::Text(t)) => {
                        r = q(g, &format!("{}, after: '{t}')", call.trim_end_matches(')')));
                    }
                    _ => break,
                }
            }
            out
        })
        .collect()
}

/// The nodes within `d` followed hops of `v`, with their distances.
fn ball(g: &Graph, v: u64, d: u8, dir: Dir, types: &[&str]) -> BTreeMap<u64, u8> {
    let mut seen = BTreeMap::new();
    seen.insert(v, 0u8);
    let mut frontier = vec![v];
    for hop in 1..=d {
        let mut next = Vec::new();
        for &u in &frontier {
            let mut nb = Vec::new();
            g.for_each_adj(u, dir, None, |a| {
                if types.is_empty() || types.contains(&g.strings.name(a.etype)) {
                    nb.push(a.other)
                }
            });
            for o in nb {
                if let std::collections::btree_map::Entry::Vacant(e) = seen.entry(o) {
                    e.insert(hop);
                    next.push(o);
                }
            }
        }
        frontier = next;
    }
    seen
}

type Feats = BTreeMap<(u8, u128), i64>;

fn node_feats(
    g: &Graph,
    cols: &[HashMap<u64, u128>],
    v: u64,
    d: u8,
    dir: Dir,
    types: &[&str],
) -> Feats {
    let mut f = Feats::new();
    for (u, hop) in ball(g, v, d, dir, types) {
        for k in 0..=(d - hop) {
            *f.entry((k, cols[k as usize][&u])).or_default() += 1;
        }
    }
    f
}

fn kernel(a: &Feats, b: &Feats) -> i64 {
    a.iter()
        .map(|(f, x)| x * b.get(f).copied().unwrap_or(0))
        .sum()
}

/// Element and sign of a feature, as the documents define them.
fn hashed(dims: usize, k: u8, c: u128) -> (usize, i64) {
    let mut b = vec![b'W', k];
    b.extend_from_slice(&c.to_be_bytes());
    let h = sip128(&b);
    (
        ((h as u64) % dims as u64) as usize,
        if h >> 127 == 1 { -1 } else { 1 },
    )
}

/// The inner product the hashed vectors must have: the kernel and the
/// collision terms.
fn hashed_dot(a: &Feats, b: &Feats, dims: usize) -> (i64, bool) {
    let mut va = vec![0i64; dims];
    let mut vb = vec![0i64; dims];
    let mut owner: HashMap<usize, (u8, u128)> = HashMap::new();
    let mut collide = false;
    for (fs, v) in [(a, &mut va), (b, &mut vb)] {
        for (&(k, c), &x) in fs {
            let (at, s) = hashed(dims, k, c);
            v[at] += s * x;
            if let Some(o) = owner.insert(at, (k, c)) {
                collide |= o != (k, c);
            }
        }
    }
    (va.iter().zip(&vb).map(|(x, y)| x * y).sum(), collide)
}

fn dot(a: &[f32], b: &[f32]) -> i64 {
    a.iter()
        .zip(b)
        .map(|(x, y)| (*x as f64 * *y as f64) as i64)
        .sum()
}

#[test]
fn inner_products_are_the_subtree_kernel_computed_directly() {
    let (mut exact, mut bounded, mut pairs) = (0, 0, 0);
    for seed in 1..=3u64 {
        let s = spec(seed, 40);
        let n = s.nodes.len();
        let mut g = Graph::memory();
        let ids = load(&s, &(0..n).collect::<Vec<_>>(), 0, &mut g);
        let d = 2u8;
        let cols = colours(&mut g, d, "");
        for dims in [8192usize, 64] {
            q(
                &mut g,
                &format!("CALL embed.wl(space: 'w{dims}', depth: {d}, dims: {dims})"),
            );
            let feats: Vec<Feats> = ids
                .iter()
                .map(|&v| node_feats(&g, &cols, v, d, Dir::Out, &[]))
                .collect();
            let vecs: Vec<Vec<f32>> = ids
                .iter()
                .map(|&v| vec_of(&g, &format!("w{dims}"), &Target::Id(v)).unwrap())
                .collect();
            for i in 0..n {
                // A vector is its features hashed, exactly.
                let (_, _) = hashed_dot(&feats[i], &feats[i], dims);
                for j in i..n {
                    let k = kernel(&feats[i], &feats[j]);
                    let got = dot(&vecs[i], &vecs[j]);
                    let (want, collide) = hashed_dot(&feats[i], &feats[j], dims);
                    // The vectors are the features hashed: the inner
                    // product is the kernel plus exactly the collision
                    // terms, and the kernel itself when nothing collides.
                    assert_eq!(got, want, "seed {seed} dims {dims} ({i}, {j})");
                    if !collide {
                        assert_eq!(got, k, "seed {seed} dims {dims} ({i}, {j})");
                        exact += 1;
                    }
                    // Feature hashing's bound: the error has mean zero and
                    // variance at most (|a|^2 |b|^2 + k^2) / dims.
                    let na: i64 = feats[i].values().map(|x| x * x).sum();
                    let nb: i64 = feats[j].values().map(|x| x * x).sum();
                    let sd = (((na * nb + k * k) as f64) / dims as f64).sqrt();
                    if ((got - k) as f64).abs() <= 3.0 * sd {
                        bounded += 1;
                    }
                    pairs += 1;
                }
            }
            q(&mut g, &format!("CALL vector.drop(space: 'w{dims}')"));
        }
        // Sets: the sum of the members' features at every depth.
        q(
            &mut g,
            &format!(
                "CALL embed.wl(space: 'ws', depth: {d}, dims: 8192, by: 'property', key: 'k')"
            ),
        );
        let mut sets: BTreeMap<i64, Feats> = BTreeMap::new();
        for (i, &v) in ids.iter().enumerate() {
            let f = sets.entry(s.nodes[i].1).or_default();
            for k in 0..=d {
                *f.entry((k, cols[k as usize][&v])).or_default() += 1;
            }
        }
        for (a, fa) in &sets {
            for (b, fb) in &sets {
                let va = vec_of(&g, "ws", &Target::Key(format!("k={a}"))).unwrap();
                let vb = vec_of(&g, "ws", &Target::Key(format!("k={b}"))).unwrap();
                let (want, collide) = hashed_dot(fa, fb, 8192);
                assert_eq!(dot(&va, &vb), want);
                if !collide {
                    assert_eq!(dot(&va, &vb), kernel(fa, fb));
                }
            }
        }
    }
    assert!(exact > pairs / 3, "few exact pairs: {exact} of {pairs}");
    // Chebyshev: at least 8/9 within three standard deviations.
    assert!(
        bounded * 9 >= pairs * 8,
        "{bounded} of {pairs} within the bound"
    );
}

#[test]
fn nodes_the_colours_tell_apart_have_different_vectors_and_alike_ones_the_same() {
    let s = spec(5, 60);
    let n = s.nodes.len();
    let mut g = Graph::memory();
    let ids = load(&s, &(0..n).collect::<Vec<_>>(), 0, &mut g);
    let d = 3u8;
    q(
        &mut g,
        &format!("CALL embed.wl(space: 'w', depth: {d}, dims: 1024)"),
    );
    let cols = colours(&mut g, d, "");
    let mut alike = 0;
    for i in 0..n {
        for j in (i + 1)..n {
            let (a, b) = (ids[i], ids[j]);
            let (va, vb) = (
                vec_of(&g, "w", &Target::Id(a)).unwrap(),
                vec_of(&g, "w", &Target::Id(b)).unwrap(),
            );
            if cols[d as usize][&a] != cols[d as usize][&b] {
                assert_ne!(bits(&va), bits(&vb), "nodes {i} and {j}");
            }
            let (fa, fb) = (
                node_feats(&g, &cols, a, d, Dir::Out, &[]),
                node_feats(&g, &cols, b, d, Dir::Out, &[]),
            );
            if fa == fb {
                assert_eq!(bits(&va), bits(&vb), "nodes {i} and {j}");
                alike += 1;
            }
        }
    }
    assert!(alike > 10, "the copies give alike surroundings: {alike}");
}

/// The nodes a change at `changed` can reach: within `d` hops against the
/// followed direction.
fn reached(g: &Graph, changed: &BTreeSet<u64>, d: u8) -> BTreeSet<u64> {
    let mut out = BTreeSet::new();
    for &c in changed {
        out.extend(ball(g, c, d, Dir::In, &[]).into_keys());
    }
    out
}

#[test]
fn an_update_recomputes_the_targets_a_change_can_reach_and_no_others() {
    let s = spec(6, 80);
    let n = s.nodes.len();
    let mut g = Graph::memory();
    let ids = load(&s, &(0..n).collect::<Vec<_>>(), 0, &mut g);
    let d = 2u8;
    let call =
        format!("CALL embed.wl(space: 'w', depth: {d}, dims: 256, labels: ['Station', 'Element'])");
    q(&mut g, &call);
    let mut r = Rng(42);
    for round in 0..8 {
        let mut changed = BTreeSet::new();
        for _ in 0..1 + r.below(3) {
            let (a, b) = (
                ids[r.below(n as u64) as usize],
                ids[r.below(n as u64) as usize],
            );
            if r.below(2) == 0 {
                q(
                    &mut g,
                    &format!("MATCH (x) WHERE id(x) = {a} SET x.k = {}", 10 + round),
                );
                changed.insert(a);
            } else {
                g.add_edge(a, b, "USES", vec![]).unwrap();
                changed.insert(a);
                changed.insert(b);
            }
        }
        let want = reached(&g, &changed, d)
            .into_iter()
            .filter(|&v| {
                g.node(v).is_some_and(|x| {
                    x.labels()
                        .iter()
                        .any(|&l| ["Station", "Element"].contains(&g.strings.name(l)))
                })
            })
            .count() as i64;
        let res = q(
            &mut g,
            &format!("{}, update: true)", call.trim_end_matches(')')),
        );
        let (rows, e) = slices::split(&res).unwrap();
        assert!(e.complete_());
        assert_eq!(rows[0][col(&res, "mode")], Value::from("update"));
        assert_eq!(
            rows[0][col(&res, "recomputed")].as_i64(),
            Some(want),
            "round {round}"
        );
        // And the result is a full run's.
        q(&mut g, &call.replace("'w'", "'ref'"));
        let (a, b) = (by_content(&g, "w", &ids), by_content(&g, "ref", &ids));
        assert_eq!(a, b, "round {round}");
        q(&mut g, "CALL vector.drop(space: 'ref')");
    }
}
