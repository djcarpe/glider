//! G15, properties 6 and 7: budgets, and nothing changes for a caller who
//! asks for nothing new.
//!
//! - In the new shape the text never counts more than its budget by the
//!   extension's own count (`context.tokens`), in the text and the JSON
//!   forms, whatever the call.
//! - The new shape changes no answer that kept its budget: its text is the
//!   text the old shape gives, byte for byte, whenever that text is within
//!   its budget. Only answers that overran are cut back.
//! - The statement's step budget holds, a stop is an error, and a stopped
//!   call leaves nothing behind: a read writes nothing, so a block it
//!   stopped in stays open and unspent.

mod context_common;

use context_common::*;
use glider::graph::Graph;
use glider::query::{self, QueryLimits};

fn calls(r: &mut Rng, n: usize) -> String {
    let mut a = Vec::new();
    let k = r.below(4);
    if k > 0 {
        let s: Vec<String> = (0..k)
            .map(|_| (1 + r.below(n as u64)).to_string())
            .collect();
        a.push(format!("seeds: [{}]", s.join(", ")));
    }
    if k == 0 || r.chance(1, 3) {
        a.push(format!("query: '{} {}'", r.pick(WORDS), r.pick(WORDS)));
        a.push(format!("top: {}", 1 + r.below(8)));
    }
    a.push(format!(
        "budget: {}",
        r.pick(&[32, 33, 40, 50, 64, 90, 150, 300, 800])
    ));
    a.push(format!(
        "format: '{}'",
        r.pick(&["text", "text", "text", "json"])
    ));
    for (num, den, opt) in [
        (1, 3, "max_chars: 400"),
        (1, 4, "depth: 1"),
        (1, 3, "max_fanout: 4"),
        (1, 5, "normalize: 0"),
        (1, 5, "seen: [1, 2, 3]"),
    ] {
        if r.chance(num, den) {
            a.push(opt.to_string());
        }
    }
    a.join(", ")
}

fn budget_of(src: &str) -> usize {
    let i = src.find("budget: ").unwrap() + 8;
    src[i..].split(',').next().unwrap().trim().parse().unwrap()
}

#[test]
fn the_text_never_counts_more_than_its_budget_and_kept_budgets_change_nothing() {
    let mut r = Rng(66);
    let (mut over_before, mut cut, mut same, mut total) = (0, 0, 0, 0);
    for round in 0..40 {
        let (n, hub) = (10 + r.below(80) as usize, r.chance(1, 2));
        let d = generate(&mut r, n, hub);
        let mut g = Graph::memory();
        load(&mut g, &d);
        ok(&mut g, "CREATE EXTENSION context");
        if round % 2 == 0 {
            ok(&mut g, "CALL context.index()");
        }
        for _ in 0..40 {
            let args = calls(&mut r, d.nodes.len());
            let budget = budget_of(&args);
            let old = run(&mut g, &format!("CALL context.retrieve({args})"));
            let new = run(
                &mut g,
                &format!("CALL context.retrieve({args}, data: true)"),
            );
            let (Ok(old), Ok(new)) = (old, new) else {
                continue;
            };
            total += 1;
            let (t_old, t_new) = (text_of(&old), text_of(&new));
            let n_new = tokens(&t_new);
            assert!(n_new <= budget, "{n_new} > {budget}: {args}\n{t_new}");
            assert_eq!(col(&new, "tokens").as_i64(), Some(n_new as i64));
            if tokens(&t_old) > budget {
                over_before += 1;
                if t_old != t_new {
                    cut += 1;
                }
            } else {
                assert_eq!(t_old, t_new, "a kept budget changes nothing: {args}");
                same += 1;
            }
        }
    }
    println!(
        "{total} calls: {same} within their budget before (unchanged), {over_before} over it before, {cut} of them cut back"
    );
    assert!(
        over_before > 0,
        "the old shape overran its budget in some calls"
    );
    assert_eq!(cut, over_before);
}

fn steps(n: u64) -> QueryLimits {
    QueryLimits {
        max_steps: Some(n),
        ..QueryLimits::default()
    }
}

#[test]
fn a_stopped_call_is_an_error_and_leaves_nothing_behind() {
    let mut r = Rng(67);
    let d = generate(&mut r, 400, true);
    let mut g = Graph::memory();
    load(&mut g, &d);
    ok(&mut g, "CREATE EXTENSION context");
    ok(&mut g, "CALL context.index()");
    ok(&mut g, "CREATE EXTENSION vector");
    ok(
        &mut g,
        "CALL vector.create(space: 'v', dims: 2, metric: 'cosine')",
    );
    let ids: Vec<String> = (1..=400).map(|i| i.to_string()).collect();
    let vs: Vec<String> = (1..=400).map(|i| format!("[1.0, {}.0]", i % 7)).collect();
    ok(
        &mut g,
        &format!(
            "CALL vector.put(space: 'v', ids: [{}], vectors: [{}])",
            ids.join(", "),
            vs.join(", ")
        ),
    );
    let src = "CALL context.retrieve(query: 'bolt seal', seeds: ['@code=\"c0007\"'], scope_labels: ['A', 'B', 'C'], scope_key: 'group', scope_values: [0, 1, 'g1', 2.0], vector_space: 'v', vector: [1.0, 0.5], identity: 'code', budget: 2000)";
    let whole = match query::execute_capped(&mut g, src, &[], QueryLimits::default()) {
        Ok(r) => r,
        Err(e) => panic!("{e}"),
    };
    let rev = g.revision();
    let mut stopped = 0;
    for n in [1u64, 10, 50, 200, 800, 3000] {
        match query::execute_capped(&mut g, src, &[], steps(n)) {
            Err(e) => {
                assert!(e.to_string().contains("budget"), "{e}");
                stopped += 1;
            }
            Ok(r) => assert_eq!(
                r.rows, whole.rows,
                "a budget it did not reach changes nothing"
            ),
        }
        assert_eq!(g.revision(), rev);
    }
    assert!(stopped >= 3);
    // inside a block, a stopped read leaves the block open and unspent
    ok(&mut g, "BEGIN");
    ok(&mut g, "CREATE (:A {name: 'pending'})");
    assert!(query::execute_capped(&mut g, src, &[], steps(40)).is_err());
    ok(&mut g, "MATCH (n {name: 'pending'}) RETURN n");
    ok(&mut g, "COMMIT");
    assert_eq!(
        ok(&mut g, "MATCH (n {name: 'pending'}) RETURN count(n)").rows[0][0].as_i64(),
        Some(1)
    );
}
