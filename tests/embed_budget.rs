//! `embed` under a statement budget (docs/DERIVED.md, "embed"): a run in
//! pieces completes under any step or time budget that holds one record,
//! and ends as a full run's bytes; a budget too small for one record is
//! refused with a message saying so; a call stopped in the middle costs
//! only its own work.

use std::collections::BTreeMap;

use glider::ext::slices;
use glider::ext::vector::{self, Target};
use glider::graph::Graph;
use glider::query::{self, QueryLimits, QueryResult};
use glider::value::Value;

fn q(g: &mut Graph, src: &str) -> QueryResult {
    query::execute(g, src).unwrap_or_else(|e| panic!("{src}: {e}"))
}

fn capped(
    g: &mut Graph,
    src: &str,
    steps: Option<u64>,
    millis: Option<u64>,
) -> Result<QueryResult, String> {
    let limits = QueryLimits {
        max_steps: steps,
        max_millis: millis,
        ..QueryLimits::default()
    };
    query::execute_capped(g, src, &[], limits).map_err(|e| e.to_string())
}

fn end(r: &QueryResult) -> slices::End {
    slices::split(r)
        .unwrap_or_else(|| panic!("no end row: {:?}", r.message))
        .1
}

fn with(call: &str, extra: &str) -> String {
    format!("{}, {extra})", call.trim_end_matches(')'))
}

fn next_of(r: &QueryResult) -> String {
    match end(r).next {
        Some(Value::Text(t)) => t,
        n => panic!("no next: {n:?} {:?}", r.message),
    }
}

const REFUSED: &str = "too little for one record";
const STOPPED: &str = "statement stopped";

/// How a budgeted run went.
#[derive(Debug, Default)]
struct Went {
    calls: u64,
    stops: u64,
    refused: Option<String>,
}

/// Drive `call` to its end under a budget, following the cursor. A call
/// the budget stops is made again from the same cursor; a second stop at
/// the same cursor is a loop and fails the test.
fn drive(g: &mut Graph, call: &str, steps: Option<u64>, millis: Option<u64>) -> Went {
    let mut went = Went::default();
    let mut after: Option<String> = None;
    let mut stopped_at: Option<Option<String>> = None;
    for _ in 0..100_000 {
        let src = match &after {
            Some(a) => with(call, &format!("after: '{a}'")),
            None => call.to_string(),
        };
        went.calls += 1;
        match capped(g, &src, steps, millis) {
            Ok(r) => {
                stopped_at = None;
                let e = end(&r);
                if e.complete_() {
                    return went;
                }
                assert!(e.answered(), "{src}: {:?}", r.message);
                after = Some(next_of(&r));
            }
            Err(m) if m.contains(REFUSED) => {
                went.refused = Some(m);
                return went;
            }
            Err(m) if m.contains(STOPPED) => {
                went.stops += 1;
                assert!(
                    stopped_at.as_ref() != Some(&after),
                    "{src}: stopped twice at the same cursor under {steps:?} steps / {millis:?} ms: {m}"
                );
                stopped_at = Some(after.clone());
            }
            Err(m) => panic!("{src}: {m}"),
        }
    }
    panic!("{call} did not finish under {steps:?} steps / {millis:?} ms");
}

fn vectors(g: &Graph, name: &str) -> BTreeMap<Vec<u8>, Vec<u32>> {
    let s = vector::space(g, name).unwrap_or_else(|| panic!("no space {name}"));
    let mut out = BTreeMap::new();
    let mut after: Option<Vec<u8>> = None;
    loop {
        let batch = vector::metas_after(g, &s, after.as_deref(), 1000);
        if batch.is_empty() {
            return out;
        }
        for (t, _) in batch {
            let (v, _) = vector::get(g, &s, &Target::from_bytes(s.of, &t).unwrap()).unwrap();
            out.insert(t.clone(), v.iter().map(|x| x.to_bits()).collect());
            after = Some(t);
        }
    }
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
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    }
}

/// A graph with a hub late in id order (so that a record far bigger than
/// the ones before it comes in the middle of a run), a source space, and
/// every procedure's space made once.
fn world(seed: u64) -> (Graph, Rng, Vec<u64>) {
    world_of(seed, 48)
}

fn world_of(seed: u64, nodes: u64) -> (Graph, Rng, Vec<u64>) {
    let mut g = Graph::memory();
    let mut r = Rng(0x7e57 + seed * 7919);
    let mut ids = Vec::new();
    for i in 0..nodes {
        let l = ["A", "B"][r.below(2) as usize];
        ids.push(
            g.add_node(
                &[l.into()],
                vec![
                    ("code".into(), Value::Text(format!("c{i}"))),
                    ("k".into(), Value::Int(r.below(3) as i64)),
                ],
            )
            .unwrap(),
        );
    }
    for _ in 0..nodes * 3 / 2 {
        let (a, b) = (ids[r.below(nodes) as usize], ids[r.below(nodes) as usize]);
        g.add_edge(a, b, ["X", "Y"][r.below(2) as usize], vec![])
            .unwrap();
    }
    let hub = ids[(nodes * 5 / 6) as usize];
    for &o in &ids[..(nodes * 3 / 4) as usize] {
        g.add_edge(hub, o, "X", vec![]).unwrap();
    }
    for s in [
        "CREATE EXTENSION changes",
        "CREATE EXTENSION vector",
        "CREATE EXTENSION embed",
        "CALL vector.create(space: 'src', dims: 4)",
    ] {
        q(&mut g, s);
    }
    for &id in &ids {
        if r.below(4) > 0 {
            put(&mut g, id, (0..4).map(|_| r.unit()).collect());
        }
    }
    (g, r, ids)
}

fn put(g: &mut Graph, id: u64, v: Vec<f64>) {
    let s = vector::space(g, "src").unwrap();
    vector::put(
        g,
        &s,
        &[vector::Item {
            target: Target::Id(id),
            vector: v,
            hash: None,
        }],
    )
    .unwrap();
}

fn change(g: &mut Graph, r: &mut Rng, ids: &[u64]) {
    for _ in 0..4 {
        let (a, b) = (
            ids[r.below(ids.len() as u64) as usize],
            ids[r.below(ids.len() as u64) as usize],
        );
        match r.below(3) {
            0 => {
                g.add_edge(a, b, "X", vec![]).unwrap();
            }
            1 => {
                q(
                    g,
                    &format!("MATCH (n) WHERE id(n) = {a} SET n.k = {}", r.below(3)),
                );
            }
            _ => put(g, a, (0..4).map(|_| r.unit()).collect()),
        }
    }
}

/// One call of each procedure.
fn procedures() -> Vec<(&'static str, &'static str)> {
    vec![
        (
            "F",
            "CALL embed.fastrp(space: '{}', dims: 4, iterations: 2, seed: 3)",
        ),
        (
            "FM",
            "CALL embed.fastrp(space: '{}', from: 'src', mix: 0.5, iterations: 1, types: ['X'])",
        ),
        (
            "P",
            "CALL embed.propagate(space: '{}', from: 'src', hops: 2)",
        ),
        (
            "OK",
            "CALL embed.pool(space: '{}', from: 'src', by: 'property', key: 'k')",
        ),
        (
            "OR",
            "CALL embed.pool(space: '{}', from: 'src', by: 'radius', radius: 1, labels: ['A'])",
        ),
        (
            "OG",
            "CALL embed.pool(space: '{}', from: 'src', by: 'graph')",
        ),
        (
            "E",
            "CALL embed.edges(space: '{}', from: 'src', op: 'hadamard', type_weight: 0.3)",
        ),
    ]
}

/// The smallest step budget that carries `call` to its end, as space
/// `scratch` (dropped after): a call's own cost before its first record
/// depends a little on what else is in the database, so the runs it is
/// used for make the same space. Every smaller one tried is refused with
/// the message, never looped.
fn least(g: &mut Graph, call: &str, scratch: &str) -> u64 {
    let run = |g: &mut Graph, b: u64| {
        let name = scratch.to_string();
        let w = drive(g, &call.replace("{}", &name), Some(b), None);
        if vector::space(g, &name).is_some() {
            q(g, &format!("CALL vector.drop(space: '{name}')"));
        }
        w
    };
    // Measure where the runs it is used for start: a space dropped just
    // before, whose records the next call sweeps.
    q(g, &call.replace("{}", scratch));
    q(g, &format!("CALL vector.drop(space: '{scratch}')"));
    let (mut lo, mut hi) = (1u64, 1u64);
    loop {
        let w = run(g, hi);
        if w.refused.is_none() {
            break;
        }
        lo = hi;
        hi *= 2;
        assert!(hi < 1 << 24, "{call}: no budget holds it");
    }
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        let w = run(g, mid);
        if w.refused.is_some() {
            assert!(
                w.refused.as_deref().unwrap().contains("give max_steps"),
                "{w:?}"
            );
            lo = mid;
        } else {
            hi = mid;
        }
    }
    hi
}

#[test]
fn every_procedure_completes_under_a_step_budget_as_a_full_run() {
    let mut failures = Vec::new();
    for seed in 1..=3u64 {
        let (mut g, mut r, ids) = world(seed);
        for (n, c) in procedures() {
            let full = c.replace("{}", n);
            q(&mut g, &full);
            let b0 = least(&mut g, c, &format!("B_{n}"));
            for (i, b) in [b0, b0 + 1, b0 + 7, b0 * 2, b0 * 5].into_iter().enumerate() {
                // A full run in pieces under the budget.
                let _ = i;
                let name = format!("B_{n}");
                let w = drive(&mut g, &c.replace("{}", &name), Some(b), None);
                assert!(
                    w.refused.is_none(),
                    "{n} full under {b} (least {b0}): {w:?}"
                );
                if vectors(&g, &name) != vectors(&g, n) {
                    failures.push(format!("seed {seed} {n}: full run under {b} steps differs"));
                }
                q(&mut g, &format!("CALL vector.drop(space: '{name}')"));
            }
            // Updates in pieces, under budgets from the least upward,
            // each ending as a full run of the graph as it is then.
            let up = with(&full, "update: true");
            for b in [b0, b0 + 3, b0 * 3] {
                change(&mut g, &mut r, &ids);
                // An update can take more before and in its first records
                // than a full run (it reads the journal, and widens what
                // changed): a budget it refuses is doubled until one
                // holds it. A refused run may have done part of the
                // update; the next one carries on from what it wrote.
                let mut b = b;
                let w = loop {
                    let w = drive(&mut g, &up, Some(b), None);
                    match &w.refused {
                        None => break w,
                        Some(m) => assert!(m.contains("max_steps"), "{n}: {m}"),
                    }
                    b *= 2;
                    assert!(b < 1 << 24, "{n}: no budget holds the update");
                };
                assert!(w.refused.is_none(), "{n} update under {b}: {w:?}");
                let reference = format!("ref_{n}");
                q(&mut g, &c.replace("{}", &reference));
                if vectors(&g, n) != vectors(&g, &reference) {
                    failures.push(format!(
                        "seed {seed} {n}: update under {b} steps differs from a full run"
                    ));
                }
                q(&mut g, &format!("CALL vector.drop(space: '{reference}')"));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn every_procedure_completes_under_a_time_budget_as_a_full_run() {
    let mut failures = Vec::new();
    let (mut pieces, mut many) = (Vec::new(), 0);
    let (mut g, mut r, ids) = world_of(9, 12000);
    for (n, c) in procedures() {
        let full = c.replace("{}", n);
        q(&mut g, &full);
        for ms in [40u64, 100, 400, 2000] {
            let name = format!("{n}_t{ms}");
            let w = drive(&mut g, &c.replace("{}", &name), None, Some(ms));
            assert!(w.refused.is_none(), "{n} under {ms} ms: {w:?}");
            if ms == 40 {
                pieces.push(format!("{n}: {} calls, {} stopped", w.calls, w.stops));
                many += (w.calls > 2) as usize;
            }
            if vectors(&g, &name) != vectors(&g, n) {
                failures.push(format!("{n}: full run under {ms} ms differs"));
            }
            q(&mut g, &format!("CALL vector.drop(space: '{name}')"));
            change(&mut g, &mut r, &ids);
            let w = drive(&mut g, &with(&full, "update: true"), None, Some(ms));
            assert!(w.refused.is_none(), "{n} update under {ms} ms: {w:?}");
            let reference = format!("ref_{n}");
            q(&mut g, &c.replace("{}", &reference));
            if vectors(&g, n) != vectors(&g, &reference) {
                failures.push(format!("{n}: update under {ms} ms differs from a full run"));
            }
            q(&mut g, &format!("CALL vector.drop(space: '{reference}')"));
        }
    }
    // Under the smallest budget, the longer runs went in many pieces.
    assert!(many >= 3, "{pieces:?}");
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn a_budget_too_small_for_one_record_is_refused_with_a_message() {
    let (mut g, _, _) = world(4);
    let mut refused = 0;
    for (n, c) in procedures() {
        let b0 = least(&mut g, c, &format!("tiny_{n}"));
        if b0 < 2 {
            continue;
        }
        // A run under one step less goes as far as it can (records
        // smaller than its biggest fit), is stopped at most once at any
        // place, and is then refused, every time, saying why.
        let call = c.replace("{}", &format!("tiny_{n}"));
        for _ in 0..3 {
            let w = drive(&mut g, &call, Some(b0 - 1), None);
            let m = w
                .refused
                .unwrap_or_else(|| panic!("{n}: {} steps carried the run", b0 - 1));
            assert!(m.contains(REFUSED) && m.contains("max_steps"), "{n}: {m}");
        }
        if vector::space(&g, &format!("tiny_{n}")).is_some() {
            q(&mut g, &format!("CALL vector.drop(space: 'tiny_{n}')"));
        }
        refused += 1;
    }
    assert!(
        refused >= 4,
        "only {refused} procedures could be given too little"
    );
}

#[test]
fn a_stop_in_the_middle_of_a_call_costs_only_that_call() {
    let mut stopped = Vec::new();
    for (n, c) in procedures() {
        let (mut g, _, _) = world(5);
        q(&mut g, &c.replace("{}", n));
        let call = c.replace("{}", "S");
        // A first piece with no budget, then calls under budgets that
        // grow from far too small: a call knows nothing yet of how big a
        // record of this run is, so the first ones are stopped in the
        // middle (or, once a stop has taught it, refused), and each
        // stopped call is made again with more. Then the rest with none.
        let mut r = q(&mut g, &with(&call, "limit: 6"));
        let (mut stops, mut budget) = (0, 2u64);
        while !end(&r).complete_() {
            let next = with(&call, &format!("after: '{}'", next_of(&r)));
            if budget < 5000 {
                match capped(&mut g, &next, Some(budget), None) {
                    Err(m) if m.contains(STOPPED) => stops += 1,
                    Err(m) if m.contains(REFUSED) => {}
                    Err(m) => panic!("{n}: {m}"),
                    Ok(x) => {
                        r = x;
                        continue;
                    }
                }
                budget = budget * 3 / 2 + 1;
                continue;
            }
            r = q(&mut g, &next);
        }
        if stops > 0 {
            stopped.push(n);
        }
        assert_eq!(
            vectors(&g, "S"),
            vectors(&g, n),
            "{n}: a stopped call cost more than itself"
        );
    }
    // Records of fastrp, propagate and pools by radius look at edges and
    // grow past what the budget held; other pools' and edges' records
    // are a step or two each, and are refused before they are stopped.
    for n in ["F", "FM", "P", "OR"] {
        assert!(stopped.contains(&n), "{n} was never stopped: {stopped:?}");
    }
}

#[test]
fn a_run_that_spans_the_scratch_cache_still_ends_pieces_cleanly() {
    // A cache of a few pages: a call ends its piece before its changes
    // would have to be written back in the middle (which would make a
    // stop cost the run), and still completes under a budget.
    glider::ext::embed::scratch_pages(Some(8));
    let (mut g, _, _) = world(6);
    let c = "CALL embed.fastrp(space: '{}', dims: 64, iterations: 3, seed: 3)";
    q(&mut g, &c.replace("{}", "F"));
    let w = drive(&mut g, &c.replace("{}", "G"), Some(4000), None);
    glider::ext::embed::scratch_pages(None);
    assert!(w.refused.is_none(), "{w:?}");
    assert_eq!(vectors(&g, "G"), vectors(&g, "F"));
}
