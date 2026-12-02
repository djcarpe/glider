//! `CALL louvain()`: communities by modularity with levels. Its modularity
//! is the definition's, computed here from the edges a query returns; it is
//! never worse than the trivial partitions; it finds planted communities;
//! it is the same on both tiers and, given `identity:`, for the same data
//! loaded in another order (communities and their numbers alike); it
//! answers in slices and stops on a budget.

mod g9_common;

use std::collections::{BTreeMap, BTreeSet, HashMap};

use g9_common::*;
use glider::graph::Graph;
use glider::query;
use glider::value::Value;

/// The undirected multigraph the definition reads: an edge a-b is an entry
/// in each endpoint's row, a self-loop two in its own.
fn edges(g: &mut Graph) -> Vec<(u64, u64)> {
    raw(g, "MATCH (a)-[r]->(b) RETURN id(a), id(b)")
        .rows
        .iter()
        .map(|r| (int(&r[0]) as u64, int(&r[1]) as u64))
        .collect()
}

fn node_ids(g: &mut Graph) -> Vec<u64> {
    raw(g, "MATCH (n) RETURN id(n)")
        .rows
        .iter()
        .map(|r| int(&r[0]) as u64)
        .collect()
}

/// Newman's modularity of a partition, from its definition:
/// Q = sum over communities c of L_c / m - (d_c / 2m)^2, with L_c the
/// edges inside c (a self-loop is one) and d_c the degrees in c (a
/// self-loop counts two).
fn modularity(e: &[(u64, u64)], part: &HashMap<u64, u64>) -> f64 {
    let m = e.len() as f64;
    if m == 0.0 {
        return 0.0;
    }
    let mut inside: BTreeMap<u64, f64> = BTreeMap::new();
    let mut deg: BTreeMap<u64, f64> = BTreeMap::new();
    for &(a, b) in e {
        *deg.entry(part[&a]).or_default() += 1.0;
        *deg.entry(part[&b]).or_default() += 1.0;
        if part[&a] == part[&b] {
            *inside.entry(part[&a]).or_default() += 1.0;
        }
    }
    deg.iter()
        .map(|(c, d)| inside.get(c).copied().unwrap_or(0.0) / m - (d / (2.0 * m)).powi(2))
        .sum()
}

/// Every node's levels, from one whole answer.
fn levels(g: &mut Graph, args: &str) -> BTreeMap<u64, Vec<i64>> {
    let (rows, end, _) = follow(g, "louvain", args, 9_999);
    assert!(end.complete_());
    rows.iter()
        .map(|r| {
            let Value::List(l) = &r[2] else { panic!() };
            (int(&r[0]) as u64, l.iter().map(int).collect())
        })
        .collect()
}

fn summary(g: &mut Graph, args: &str) -> Vec<(i64, i64, f64)> {
    let sep = if args.is_empty() { "" } else { ", " };
    rows(g, &format!("CALL louvain({args}{sep}summary: true)"))
        .iter()
        .map(|r| (int(&r[0]), int(&r[1]), r[2].as_f64().unwrap()))
        .collect()
}

#[test]
fn louvain_reports_the_modularity_the_definition_gives_and_is_never_worse_than_the_trivial_partitions(
) {
    for seed in 0..12u64 {
        let mut g = Graph::memory();
        let n = 20 + (seed as usize * 7) % 60;
        random(seed, n, n * 2).load_in_order(&mut g);
        // a node left alone, and one with only a self-loop
        raw(&mut g, "CREATE (:A {code: 'alone'})");
        raw(&mut g, "CREATE (x:B {code: 'loop'})-[:R]->(x)");
        let e = edges(&mut g);
        let ids = node_ids(&mut g);
        let lv = levels(&mut g, "");
        let sum = summary(&mut g, "");
        assert_eq!(lv.len(), ids.len());
        assert!(!sum.is_empty());
        for (l, &(level, count, q)) in sum.iter().enumerate() {
            assert_eq!(level, l as i64 + 1);
            let part: HashMap<u64, u64> = lv.iter().map(|(id, p)| (*id, p[l] as u64)).collect();
            let distinct: BTreeSet<u64> = part.values().copied().collect();
            assert_eq!(distinct.len() as i64, count, "seed {seed} level {level}");
            // numbered 0.. by first member in id order
            assert_eq!(distinct, (0..count as u64).collect());
            let mut seen = BTreeSet::new();
            for c in lv.values().map(|p| p[l]) {
                if seen.insert(c) {
                    assert_eq!(
                        c as usize,
                        seen.len() - 1,
                        "seed {seed}: numbered by first member"
                    );
                }
            }
            let want = modularity(&e, &part);
            assert!(
                (q - want).abs() < 1e-12,
                "seed {seed} level {level}: {q} vs {want}"
            );
        }
        let top = sum.last().unwrap().2;
        let singletons: HashMap<u64, u64> = ids.iter().map(|&i| (i, i)).collect();
        let one: HashMap<u64, u64> = ids.iter().map(|&i| (i, 0)).collect();
        assert!(top >= modularity(&e, &singletons) - 1e-12, "seed {seed}");
        assert!(top >= modularity(&e, &one) - 1e-12, "seed {seed}");
        assert!(top > 0.0, "seed {seed}: {top}");
        // levels coarsen: a community of a level lies inside one of the next
        for l in 1..sum.len() {
            let mut up: HashMap<i64, i64> = HashMap::new();
            for p in lv.values() {
                assert_eq!(*up.entry(p[l - 1]).or_insert(p[l]), p[l]);
            }
        }
    }
}

#[test]
fn louvain_finds_planted_cliques_joined_in_a_ring() {
    let mut g = Graph::memory();
    let k = 6;
    let mut ids: Vec<(usize, u64)> = Vec::new();
    for c in 0..4 {
        for i in 0..k {
            let id = g
                .add_node(
                    &["P".to_string()],
                    vec![("code".into(), Value::Text(format!("q{c}-{i}")))],
                )
                .unwrap();
            ids.push((c, id));
        }
    }
    for c in 0..4 {
        let members: Vec<u64> = ids.iter().filter(|x| x.0 == c).map(|x| x.1).collect();
        for i in 0..k {
            for j in i + 1..k {
                g.add_edge(members[i], members[j], "E", vec![]).unwrap();
            }
        }
        let next: Vec<u64> = ids
            .iter()
            .filter(|x| x.0 == (c + 1) % 4)
            .map(|x| x.1)
            .collect();
        g.add_edge(members[0], next[1], "E", vec![]).unwrap();
    }
    let lv = levels(&mut g, "");
    let mut groups: BTreeMap<i64, BTreeSet<u64>> = BTreeMap::new();
    for (id, p) in &lv {
        groups.entry(*p.last().unwrap()).or_default().insert(*id);
    }
    let want: BTreeSet<BTreeSet<u64>> = (0..4)
        .map(|c| ids.iter().filter(|x| x.0 == c).map(|x| x.1).collect())
        .collect();
    assert_eq!(groups.into_values().collect::<BTreeSet<_>>(), want);
    let sum = summary(&mut g, "");
    assert!((sum.last().unwrap().2 - 0.6875).abs() < 1e-12, "{sum:?}");
}

/// code -> levels, and the summary: what identity makes the same.
fn by_code(g: &mut Graph, args: &str) -> (BTreeMap<String, Vec<i64>>, Vec<(i64, i64, f64)>) {
    let (rows, end, _) = follow(g, "louvain", args, 9_999);
    assert!(end.complete_());
    let m = rows
        .iter()
        .map(|r| {
            let Value::List(l) = &r[2] else { panic!() };
            (text(&r[3]), l.iter().map(int).collect())
        })
        .collect();
    (m, summary(g, args))
}

#[test]
fn louvain_gives_the_same_communities_and_numbers_for_the_same_data_loaded_in_another_order() {
    for seed in 0..8u64 {
        let l = random(100 + seed, 70, 160);
        let mut a = Graph::memory();
        l.load_in_order(&mut a);
        let mut b = Graph::memory();
        l.load_shuffled(&mut b, seed);
        let (ma, sa) = by_code(&mut a, "identity: 'code'");
        let (mb, sb) = by_code(&mut b, "identity: 'code'");
        assert_eq!(ma, mb, "seed {seed}");
        assert_eq!(sa, sb, "seed {seed}");
    }
}

#[test]
fn louvain_is_the_same_on_both_tiers_in_memory_and_from_a_file() {
    let l = random(7, 90, 200);
    let mut m = Graph::memory();
    l.load_in_order(&mut m);
    let (mut f, p) = file("louvain-tiers");
    l.load_in_order(&mut f);
    let want = dump(&follow(&mut m, "louvain", "tier: 'mem'", 9_999).0);
    for g in [&mut m, &mut f] {
        for tier in ["mem", "ooc", "auto"] {
            let got = dump(&follow(g, "louvain", &format!("tier: '{tier}'"), 9_999).0);
            assert_eq!(got, want, "tier {tier}");
        }
        assert_eq!(summary(g, "tier: 'ooc'"), summary(g, "tier: 'mem'"));
    }
    drop(f);
    cleanup(&p);
}

#[test]
fn louvain_answers_in_slices_whose_cursor_names_a_node_id() {
    let mut g = Graph::memory();
    random(3, 120, 260).load_in_order(&mut g);
    let (whole, _, calls) = follow(&mut g, "louvain", "", 9_999);
    assert_eq!(calls, 1);
    let (sliced, end, calls) = follow(&mut g, "louvain", "", 7);
    assert!(calls > 10);
    assert_eq!(dump(&sliced), dump(&whole));
    assert_eq!(end.fresh, Some(glider::ext::slices::Freshness::Fresh));
    // a write between slices: the answer carries on from the id it names,
    // and says the database moved
    let r = raw(&mut g, "CALL louvain(limit: 5)");
    let (_, e) = split(&r);
    let next = e.next.unwrap();
    raw(&mut g, "CREATE (:A {code: 'new'})");
    let r = raw(
        &mut g,
        &format!("CALL louvain(limit: 5, after: {})", lit(&next)),
    );
    let (rows, e) = split(&r);
    assert_eq!(rows.len(), 5);
    assert_eq!(int(&rows[0][0]), int(&whole[5][0]));
    assert_eq!(e.fresh, Some(glider::ext::slices::Freshness::Stale));
    // the level asked for
    let r = rows_of(&mut g, "CALL louvain(level: 1, limit: 3)");
    assert_eq!(r[0][1], {
        let Value::List(l) = &r[0][2] else { panic!() };
        l[0].clone()
    });
    assert!(err(&mut g, "CALL louvain(level: 99)").contains("not a level"));
    assert!(err(&mut g, "CALL louvain(write: 'c')").contains("does not write"));
}

fn rows_of(g: &mut Graph, src: &str) -> Vec<Vec<Value>> {
    split(&raw(g, src)).0
}

#[test]
fn louvain_stops_on_a_step_budget_with_the_budgets_error_and_costs_nothing_without_one() {
    let mut g = Graph::memory();
    random(5, 300, 900).load_in_order(&mut g);
    for n in [1u64, 50, 400, 2_000] {
        let e = query::execute_capped(&mut g, "CALL louvain()", &[], steps(n))
            .err()
            .unwrap_or_else(|| panic!("{n} steps are not enough"));
        assert!(e.to_string().contains("budget of"), "{e}");
    }
    // a budget it does not reach changes nothing
    let free = dump(&raw(&mut g, "CALL louvain()").rows);
    let capped = dump(
        &query::execute_capped(&mut g, "CALL louvain()", &[], steps(100_000_000))
            .unwrap()
            .rows,
    );
    assert_eq!(free, capped);
}
