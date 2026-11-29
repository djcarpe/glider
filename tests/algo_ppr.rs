//! `CALL ppr(seeds:)`: personalised PageRank by name. It gives exactly the
//! scores `context.retrieve` ranks by for the same seeds and settings (one
//! implementation, two callers); with a fine epsilon it is personalised
//! PageRank as a power iteration written here computes it; weighted seeds
//! weigh; it answers in slices, is the same in memory and from a file, and
//! stops on a budget.

mod g9_common;

use std::collections::{BTreeMap, HashMap};

use g9_common::*;
use glider::graph::Graph;
use glider::query;
use glider::value::Value;

fn ppr(g: &mut Graph, args: &str) -> BTreeMap<u64, (f64, f64, i64)> {
    let (rows, end, _) = follow(g, "ppr", args, 9_999);
    assert!(end.complete_());
    rows.iter()
        .map(|r| {
            (
                int(&r[0]) as u64,
                (r[2].as_f64().unwrap(), r[3].as_f64().unwrap(), int(&r[4])),
            )
        })
        .collect()
}

fn graph(seed: u64, n: usize) -> (Graph, Vec<u64>) {
    let mut g = Graph::memory();
    let ids = random(seed, n, n * 3).load_in_order(&mut g);
    raw(&mut g, "CREATE EXTENSION IF NOT EXISTS context");
    (g, ids)
}

#[test]
fn ppr_gives_exactly_the_scores_context_retrieve_ranks_by() {
    let settings = [
        "",
        "budget: 1000",
        "alpha: 0.35, depth: 2, budget: 400",
        "dir: 'out', types: ['R', 'S']",
        "normalize: 0.5, max_fanout: 3",
        "normalize: 0, epsilon: 0.00001",
        "labels: ['A', 'B'], depth: 5",
        "dir: 'in', type: 'T', alpha: 0.6",
    ];
    for seed in 0..6u64 {
        let (mut g, ids) = graph(seed, 60);
        let seeds = format!(
            "[{}, {}]",
            ids[seed as usize],
            ids[(seed as usize * 7 + 3) % 60]
        );
        for s in settings {
            let sep = if s.is_empty() { "" } else { ", " };
            let mine = ppr(&mut g, &format!("seeds: {seeds}{sep}{s}"));
            let theirs = raw(
                &mut g,
                &format!("CALL context.retrieve(seeds: {seeds}, format: 'rows'{sep}{s})"),
            );
            assert!(!theirs.rows.is_empty());
            for row in &theirs.rows {
                let id = int(&row[0]) as u64;
                let score = row[2].as_f64().unwrap();
                let hops = int(&row[3]);
                if score == 0.0 {
                    continue;
                }
                let &(_, sc, h) = mine
                    .get(&id)
                    .unwrap_or_else(|| panic!("seed {seed} {s}: retrieve has n{id}, ppr does not"));
                // retrieve shows its score rounded to six places
                assert_eq!((sc * 1e6).round() / 1e6, score, "seed {seed} {s}: n{id}");
                assert_eq!(h, hops, "seed {seed} {s}: n{id}");
            }
        }
    }
}

/// Personalised PageRank by power iteration over the undirected
/// multigraph (an edge an entry in each endpoint's list, a self-loop two):
/// pi = alpha s + (1 - alpha) pi P.
fn reference(g: &mut Graph, seeds: &[(u64, f64)], alpha: f64) -> HashMap<u64, f64> {
    let e: Vec<(u64, u64)> = raw(g, "MATCH (a)-[r]->(b) RETURN id(a), id(b)")
        .rows
        .iter()
        .map(|r| (int(&r[0]) as u64, int(&r[1]) as u64))
        .collect();
    let mut adj: HashMap<u64, Vec<u64>> = HashMap::new();
    for &(a, b) in &e {
        adj.entry(a).or_default().push(b);
        adj.entry(b).or_default().push(a);
    }
    let total: f64 = seeds.iter().map(|s| s.1).sum();
    let s: HashMap<u64, f64> = seeds.iter().map(|&(id, w)| (id, w / total)).collect();
    let mut pi = s.clone();
    for _ in 0..3_000 {
        let mut next: HashMap<u64, f64> = s.iter().map(|(k, v)| (*k, alpha * v)).collect();
        for (u, x) in &pi {
            let list = &adj[u];
            let share = (1.0 - alpha) * x / list.len() as f64;
            for v in list {
                *next.entry(*v).or_default() += share;
            }
        }
        pi = next;
    }
    pi
}

/// A connected graph with no node alone, so that personalised PageRank
/// needs no rule for a node with nowhere to go.
fn connected(seed: u64, n: usize) -> (Graph, Vec<u64>) {
    let mut l = random(seed, n, n * 2);
    for i in 0..n {
        l.edges.push((i, (i + 1) % n, "R", vec![]));
    }
    let mut g = Graph::memory();
    let ids = l.load_in_order(&mut g);
    (g, ids)
}

#[test]
fn ppr_with_a_fine_epsilon_is_personalised_pagerank() {
    for seed in 0..5u64 {
        let (mut g, ids) = connected(seed, 40);
        let seeds = [(ids[0], 1.0), (ids[11], 3.0)];
        let fine = "epsilon: 0.000000001, depth: 100000, max_fanout: 100000, alpha: 0.25";
        let mine = ppr(
            &mut g,
            &format!("seeds: [[{}, 1], [{}, 3]], {fine}", ids[0], ids[11]),
        );
        let want = reference(&mut g, &seeds, 0.25);
        let total: f64 = mine.values().map(|x| x.0).sum();
        assert!(
            (total - 1.0).abs() < 1e-6,
            "seed {seed}: mass sums to {total}"
        );
        for (id, w) in &want {
            let got = mine.get(id).map_or(0.0, |x| x.0);
            assert!((got - w).abs() < 1e-6, "seed {seed} n{id}: {got} vs {w}");
        }
        // weights as a list beside the ids say the same
        let alt = ppr(
            &mut g,
            &format!("seeds: [{}, {}], weights: [1, 3], {fine}", ids[0], ids[11]),
        );
        assert_eq!(alt, mine);
        // and weights matter
        let even = ppr(&mut g, &format!("seeds: [{}, {}], {fine}", ids[0], ids[11]));
        assert_ne!(even, mine);
        // linear in its seeds
        let a = ppr(&mut g, &format!("seeds: [{}], {fine}", ids[0]));
        let b = ppr(&mut g, &format!("seeds: [{}], {fine}", ids[11]));
        for (id, x) in &mine {
            let mix = 0.25 * a.get(id).map_or(0.0, |v| v.0) + 0.75 * b.get(id).map_or(0.0, |v| v.0);
            assert!((x.0 - mix).abs() < 1e-6, "seed {seed} n{id}");
        }
    }
}

#[test]
fn ppr_answers_in_slices_by_mass_then_id_the_same_in_memory_and_from_a_file() {
    let l = random(9, 80, 240);
    let mut m = Graph::memory();
    let ids = l.load_in_order(&mut m);
    let (mut f, p) = file("ppr-tiers");
    l.load_in_order(&mut f);
    let args = format!("seeds: [{}, {}], depth: 4", ids[1], ids[40]);
    let (whole, _, calls) = follow(&mut m, "ppr", &args, 9_999);
    assert_eq!(calls, 1);
    assert!(whole.len() > 10);
    for w in whole.windows(2) {
        let (x, y) = (w[0][2].as_f64().unwrap(), w[1][2].as_f64().unwrap());
        assert!(x > y || (x == y && int(&w[0][0]) < int(&w[1][0])), "{w:?}");
    }
    let (sliced, end, calls) = follow(&mut m, "ppr", &args, 3);
    assert!(calls > 3);
    assert!(end.complete_());
    assert_eq!(dump(&sliced), dump(&whole));
    let (other, _, _) = follow(&mut f, "ppr", &args, 9_999);
    assert_eq!(dump(&other), dump(&whole));
    drop(f);
    cleanup(&p);
}

#[test]
fn ppr_refuses_seeds_it_cannot_use_and_stops_on_a_budget() {
    let (mut g, ids) = graph(4, 50);
    assert!(err(&mut g, "CALL ppr()").contains("needs seeds"));
    assert!(err(&mut g, "CALL ppr(seeds: [99999])").contains("does not exist"));
    assert!(err(&mut g, &format!("CALL ppr(seeds: [[{}, 0]])", ids[0])).contains("above 0"));
    assert!(err(
        &mut g,
        &format!("CALL ppr(seeds: [{}], weights: [1, 2])", ids[0])
    )
    .contains("one weight per seed"));
    let e = query::execute_capped(
        &mut g,
        &format!("CALL ppr(seeds: [{}])", ids[0]),
        &[],
        steps(5),
    )
    .err()
    .expect("5 steps are not enough");
    assert!(e.to_string().contains("budget of"), "{e}");
    let free = dump(&raw(&mut g, &format!("CALL ppr(seeds: [{}])", ids[0])).rows);
    let capped = query::execute_capped(
        &mut g,
        &format!("CALL ppr(seeds: [{}])", ids[0]),
        &[],
        steps(100_000_000),
    )
    .unwrap();
    assert_eq!(dump(&capped.rows), free);
    let _ = Value::Null;
}
