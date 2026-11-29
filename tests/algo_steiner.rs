//! `CALL steiner(nodes:)`: a tree connecting the given nodes. It is a tree
//! of edges that exist, it holds every given node that can be connected to
//! the others and names the rest, its edges are within Mehlhorn's bound,
//! 2 (1 - 1/l) times the fewest, checked against the optimum found here by
//! brute force on small graphs, and it is the same on both tiers and, given
//! `identity:`, for the same data loaded in another order.

mod g9_common;

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use g9_common::*;
use glider::graph::Graph;
use glider::query;
use glider::value::Value;

struct Tree {
    nodes: BTreeSet<u64>,
    /// id -> (from, to, type)
    edges: BTreeMap<u64, (u64, u64, String)>,
    unreached: BTreeSet<u64>,
    missing: BTreeSet<u64>,
    given_flags: BTreeMap<u64, bool>,
}

fn steiner(g: &mut Graph, args: &str, limit: usize) -> (Tree, Vec<Vec<Value>>) {
    let (rows, end, _) = follow(g, "steiner", args, limit);
    assert!(end.complete_());
    let mut t = Tree {
        nodes: BTreeSet::new(),
        edges: BTreeMap::new(),
        unreached: BTreeSet::new(),
        missing: BTreeSet::new(),
        given_flags: BTreeMap::new(),
    };
    for r in &rows {
        let id = int(&r[1]) as u64;
        match text(&r[0]).as_str() {
            "node" => {
                t.nodes.insert(id);
                t.given_flags.insert(id, r[5] == Value::Bool(true));
            }
            "edge" => {
                t.edges
                    .insert(id, (int(&r[2]) as u64, int(&r[3]) as u64, text(&r[4])));
            }
            "unreached" => {
                t.unreached.insert(id);
            }
            "missing" => {
                t.missing.insert(id);
            }
            k => panic!("kind {k}"),
        }
    }
    (t, rows)
}

/// Every edge as the engine lists it: id -> (from, to, type).
fn all_edges(g: &mut Graph) -> BTreeMap<u64, (u64, u64, String)> {
    raw(g, "MATCH (a)-[r]->(b) RETURN id(r), id(a), id(b), type(r)")
        .rows
        .iter()
        .map(|r| {
            (
                int(&r[0]) as u64,
                (int(&r[1]) as u64, int(&r[2]) as u64, text(&r[3])),
            )
        })
        .collect()
}

fn all_nodes(g: &mut Graph) -> Vec<u64> {
    raw(g, "MATCH (n) RETURN id(n)")
        .rows
        .iter()
        .map(|r| int(&r[0]) as u64)
        .collect()
}

fn find(p: &mut HashMap<u64, u64>, x: u64) -> u64 {
    let mut r = x;
    while p[&r] != r {
        r = p[&r];
    }
    r
}

/// The checks every answer must pass.
fn check(g: &mut Graph, given: &[u64], t: &Tree) {
    let edges = all_edges(g);
    let nodes: BTreeSet<u64> = all_nodes(g).into_iter().collect();
    // a tree of edges that exist
    if !t.nodes.is_empty() {
        assert_eq!(
            t.edges.len() + 1,
            t.nodes.len(),
            "a tree has one edge fewer than nodes"
        );
    }
    let mut p: HashMap<u64, u64> = t.nodes.iter().map(|&n| (n, n)).collect();
    for (id, e) in &t.edges {
        assert_eq!(edges.get(id), Some(e), "edge {id} as the engine has it");
        assert!(t.nodes.contains(&e.0) && t.nodes.contains(&e.1));
        let (a, b) = (find(&mut p, e.0), find(&mut p, e.1));
        assert_ne!(a, b, "a cycle through edge {id}");
        p.insert(a, b);
    }
    let roots: BTreeSet<u64> = t.nodes.iter().map(|&n| find(&mut p, n)).collect();
    assert!(roots.len() <= 1, "connected");
    // which given nodes can be connected: the component holding most of
    // them, ties to the one holding the lowest id
    let mut adj: HashMap<u64, Vec<u64>> = HashMap::new();
    for e in edges.values() {
        adj.entry(e.0).or_default().push(e.1);
        adj.entry(e.1).or_default().push(e.0);
    }
    let mut comp: HashMap<u64, u64> = HashMap::new();
    for &s in &nodes {
        if comp.contains_key(&s) {
            continue;
        }
        let mut q = VecDeque::from([s]);
        comp.insert(s, s);
        while let Some(u) = q.pop_front() {
            for &v in adj.get(&u).map(|v| v.as_slice()).unwrap_or(&[]) {
                if let std::collections::hash_map::Entry::Vacant(e) = comp.entry(v) {
                    e.insert(s);
                    q.push_back(v);
                }
            }
        }
    }
    let present: BTreeSet<u64> = given
        .iter()
        .copied()
        .filter(|x| nodes.contains(x))
        .collect();
    let missing: BTreeSet<u64> = given
        .iter()
        .copied()
        .filter(|x| !nodes.contains(x))
        .collect();
    assert_eq!(t.missing, missing);
    let mut count: BTreeMap<u64, usize> = BTreeMap::new();
    for x in &present {
        *count.entry(comp[x]).or_default() += 1;
    }
    let top = count.values().max().copied();
    let best = present
        .iter()
        .find(|x| Some(count[&comp[x]]) == top)
        .map(|x| comp[x]);
    let connected: BTreeSet<u64> = present
        .iter()
        .copied()
        .filter(|x| Some(comp[x]) == best)
        .collect();
    let unreached: BTreeSet<u64> = present.difference(&connected).copied().collect();
    assert!(
        connected.is_subset(&t.nodes),
        "every connectable given node is in the tree"
    );
    assert_eq!(t.unreached, unreached);
    for (id, flag) in &t.given_flags {
        assert_eq!(*flag, present.contains(id));
    }
}

#[test]
fn steiner_is_a_tree_of_existing_edges_holding_every_given_node_that_can_be_connected() {
    for seed in 0..20u64 {
        let mut g = Graph::memory();
        let n = 30 + seed as usize * 3;
        let ids = random(seed, n, n).load_in_order(&mut g);
        // a second piece the first cannot reach
        let lone = g.add_node(&["A".to_string()], vec![]).unwrap();
        let mut r = Rng(seed);
        let mut given: Vec<u64> = (0..2 + r.below(6))
            .map(|_| ids[r.below(n as u64) as usize])
            .collect();
        given.push(lone);
        given.push(1_000_000);
        let list: Vec<String> = given.iter().map(|x| x.to_string()).collect();
        let (t, _) = steiner(&mut g, &format!("nodes: [{}]", list.join(", ")), 9_999);
        check(&mut g, &given, &t);
        let (t2, _) = steiner(&mut g, &format!("nodes: [{}]", list.join(", ")), 2);
        assert_eq!(t2.nodes, t.nodes);
        assert_eq!(t2.edges, t.edges);
    }
}

/// The fewest edges of a tree connecting `terms` in `adj` (n nodes): the
/// least |S| for which terms and S induce a connected subgraph, minus one.
fn optimum(n: usize, adj: &[Vec<usize>], terms: &[usize]) -> usize {
    let others: Vec<usize> = (0..n).filter(|v| !terms.contains(v)).collect();
    let mut best = usize::MAX;
    for mask in 0u32..(1 << others.len()) {
        let mut inside = vec![false; n];
        let mut k = terms.len();
        for &t in terms {
            inside[t] = true;
        }
        for (i, &v) in others.iter().enumerate() {
            if mask >> i & 1 == 1 {
                inside[v] = true;
                k += 1;
            }
        }
        if k > best {
            continue;
        }
        let mut seen = vec![false; n];
        let mut stack = vec![terms[0]];
        seen[terms[0]] = true;
        let mut reached = 1;
        while let Some(u) = stack.pop() {
            for &v in &adj[u] {
                if inside[v] && !seen[v] {
                    seen[v] = true;
                    reached += 1;
                    stack.push(v);
                }
            }
        }
        if reached == k {
            best = k - 1;
        }
    }
    best
}

#[test]
fn steiner_is_within_its_bound_of_the_optimum_found_by_brute_force() {
    let mut worst: f64 = 1.0;
    let mut cases = 0;
    for seed in 0..300u64 {
        let mut r = Rng(seed);
        let n = 6 + r.below(7) as usize;
        let m = n + r.below(n as u64 * 2) as usize;
        let mut g = Graph::memory();
        let ids: Vec<u64> = (0..n)
            .map(|_| g.add_node(&["V".to_string()], vec![]).unwrap())
            .collect();
        let mut adj = vec![Vec::new(); n];
        for _ in 0..m {
            let (a, b) = (r.below(n as u64) as usize, r.below(n as u64) as usize);
            g.add_edge(ids[a], ids[b], "E", vec![]).unwrap();
            adj[a].push(b);
            adj[b].push(a);
        }
        // terminals in the component of node 0
        let mut comp = vec![false; n];
        let mut stack = vec![0];
        comp[0] = true;
        while let Some(u) = stack.pop() {
            for &v in &adj[u] {
                if !comp[v] {
                    comp[v] = true;
                    stack.push(v);
                }
            }
        }
        let pool: Vec<usize> = (0..n).filter(|&v| comp[v]).collect();
        if pool.len() < 2 {
            continue;
        }
        let k = 2 + r.below((pool.len() as u64 - 1).min(4)) as usize;
        let mut terms: Vec<usize> = pool.clone();
        r.shuffle(&mut terms);
        terms.truncate(k);
        let opt = optimum(n, &adj, &terms);
        let list: Vec<String> = terms.iter().map(|&t| ids[t].to_string()).collect();
        let (t, _) = steiner(&mut g, &format!("nodes: [{}]", list.join(", ")), 9_999);
        let given: Vec<u64> = terms.iter().map(|&t| ids[t]).collect();
        check(&mut g, &given, &t);
        let got = t.edges.len();
        let bound = 2.0 * (1.0 - 1.0 / terms.len() as f64) * opt as f64;
        assert!(got >= opt, "seed {seed}: fewer edges than the optimum");
        assert!(
            got as f64 <= bound + 1e-9,
            "seed {seed}: {got} edges, optimum {opt}, bound {bound}"
        );
        if terms.len() == 2 {
            assert_eq!(
                got, opt,
                "seed {seed}: two nodes are joined by a shortest path"
            );
        }
        worst = worst.max(got as f64 / opt.max(1) as f64);
        cases += 1;
    }
    assert!(cases > 200);
    eprintln!("steiner: worst ratio to the optimum over {cases} graphs: {worst:.3}");
}

#[test]
fn steiner_is_the_same_on_both_tiers_and_for_the_same_data_loaded_in_another_order() {
    for seed in 0..10u64 {
        let l = random(40 + seed, 60, 80);
        let mut a = Graph::memory();
        let ia = l.load_in_order(&mut a);
        let mut b = Graph::memory();
        let ib = l.load_shuffled(&mut b, seed);
        let picks = [3usize, 17, 29, 41, 58];
        let la: Vec<String> = picks.iter().map(|&i| ia[i].to_string()).collect();
        let lb: Vec<String> = picks.iter().map(|&i| ib[i].to_string()).collect();
        let args_a = format!("nodes: [{}], identity: 'code'", la.join(", "));
        let args_b = format!("nodes: [{}], identity: 'code'", lb.join(", "));
        let (ta, ra) = steiner(&mut a, &args_a, 9_999);
        let (tb, rb) = steiner(&mut b, &args_b, 9_999);
        // the same tree, by identity: its nodes, and its edges' ends and types
        let code = |rows: &[Vec<Value>], kind: &str| -> BTreeSet<String> {
            rows.iter()
                .filter(|r| text(&r[0]) == kind)
                .map(|r| text(&r[6]))
                .collect()
        };
        assert_eq!(code(&ra, "node"), code(&rb, "node"), "seed {seed}");
        assert_eq!(
            code(&ra, "unreached"),
            code(&rb, "unreached"),
            "seed {seed}"
        );
        let by_id_a: HashMap<u64, usize> = ia.iter().enumerate().map(|(i, &x)| (x, i)).collect();
        let by_id_b: HashMap<u64, usize> = ib.iter().enumerate().map(|(i, &x)| (x, i)).collect();
        let ends = |t: &Tree, m: &HashMap<u64, usize>| -> BTreeSet<(usize, usize, String)> {
            t.edges
                .values()
                .map(|e| (m[&e.0], m[&e.1], e.2.clone()))
                .collect()
        };
        assert_eq!(ends(&ta, &by_id_a), ends(&tb, &by_id_b), "seed {seed}");
        // both tiers
        for tier in ["mem", "ooc"] {
            let (_, rt) = steiner(&mut a, &format!("{args_a}, tier: '{tier}'"), 9_999);
            assert_eq!(dump(&rt), dump(&ra), "seed {seed} tier {tier}");
        }
    }
    let l = random(5, 60, 90);
    let mut m = Graph::memory();
    let ids = l.load_in_order(&mut m);
    let (mut f, p) = file("steiner-file");
    l.load_in_order(&mut f);
    let args = format!("nodes: [{}, {}, {}]", ids[1], ids[30], ids[50]);
    assert_eq!(
        dump(&steiner(&mut m, &args, 9_999).1),
        dump(&steiner(&mut f, &args, 9_999).1)
    );
    drop(f);
    cleanup(&p);
}

#[test]
fn steiner_refuses_without_nodes_and_stops_on_a_budget() {
    let mut g = Graph::memory();
    let ids = random(2, 200, 400).load_in_order(&mut g);
    assert!(err(&mut g, "CALL steiner()").contains("needs nodes"));
    let src = format!(
        "CALL steiner(nodes: [{}, {}, {}])",
        ids[0], ids[90], ids[150]
    );
    let e = query::execute_capped(&mut g, &src, &[], steps(20))
        .err()
        .expect("20 steps are not enough");
    assert!(e.to_string().contains("budget of"), "{e}");
    let free = dump(&raw(&mut g, &src).rows);
    let capped = query::execute_capped(&mut g, &src, &[], steps(100_000_000)).unwrap();
    assert_eq!(dump(&capped.rows), free);
}
