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
/// the budget stops is made again from the same cursor; under a step budget
/// a second stop at the same cursor is a loop and fails the test (under a
/// time budget, a busy machine can stop the same record again: five times
/// is a loop).
fn drive(g: &mut Graph, call: &str, steps: Option<u64>, millis: Option<u64>) -> Went {
    // What dropped spaces left is swept by the next embed call, which then
    // takes steps for it: sweep it first, so that a budget measured for
    // one run means the same for the next.
    q(g, "CALL embed.cancel(space: '-')");
    let mut went = Went::default();
    let mut after: Option<String> = None;
    let mut stopped_at: Option<Option<String>> = None;
    let mut same = 0;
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
                if stopped_at.as_ref() == Some(&after) {
                    same += 1;
                } else {
                    same = 0;
                }
                assert!(
                    same < if steps.is_some() { 1 } else { 5 },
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
        ("W", "CALL embed.wl(space: '{}', depth: 2, dims: 32)"),
        (
            "WP",
            "CALL embed.wl(space: '{}', depth: 2, dims: 32, by: 'property', key: 'k', dir: 'both')",
        ),
        (
            "WG",
            "CALL embed.wl(space: '{}', depth: 1, dims: 32, by: 'graph')",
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

/// Runs `f` with this thread's time budgets on the test clock and each
/// record taking what `cost` says (in ms, by the count of records started),
/// so that what a time budget sees is the test's, never the machine's.
fn on_test_clock<T>(cost: impl FnMut(u64) -> u64 + 'static, f: impl FnOnce() -> T) -> T {
    glider::meter::test_clock(true);
    glider::ext::embed::on_record(Some(Box::new(cost)));
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    glider::ext::embed::on_record(None);
    glider::meter::test_clock(false);
    r.unwrap_or_else(|p| std::panic::resume_unwind(p))
}

#[test]
fn every_procedure_completes_under_a_time_budget_as_a_full_run() {
    // Records of 1 to 3 ms on the test clock, under budgets from 25 ms up:
    // every run goes in pieces, and every full run and update ends as a
    // full run's bytes.
    let mut failures = Vec::new();
    let (mut g, mut r, ids) = world(9);
    for (n, c) in procedures() {
        let full = c.replace("{}", n);
        q(&mut g, &full);
        for ms in [25u64, 60, 250] {
            let name = format!("{n}_t{ms}");
            let w = on_test_clock(
                |i| 1 + i % 3,
                || drive(&mut g, &c.replace("{}", &name), None, Some(ms)),
            );
            assert!(w.refused.is_none(), "{n} under {ms} ms: {w:?}");
            if ms == 25 {
                assert!(w.calls > 2, "{n} under {ms} ms went in {} calls", w.calls);
            }
            if vectors(&g, &name) != vectors(&g, n) {
                failures.push(format!("{n}: full run under {ms} ms differs"));
            }
            q(&mut g, &format!("CALL vector.drop(space: '{name}')"));
            change(&mut g, &mut r, &ids);
            let w = on_test_clock(
                |i| 1 + i % 3,
                || drive(&mut g, &with(&full, "update: true"), None, Some(ms)),
            );
            assert!(w.refused.is_none(), "{n} update under {ms} ms: {w:?}");
            let reference = format!("ref_{n}");
            q(&mut g, &c.replace("{}", &reference));
            if vectors(&g, n) != vectors(&g, &reference) {
                failures.push(format!("{n}: update under {ms} ms differs from a full run"));
            }
            q(&mut g, &format!("CALL vector.drop(space: '{reference}')"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn pauses_of_any_length_anywhere_never_stop_a_run_with_time_enough() {
    // Records of 1 ms under 100 ms, and pauses of 150 ms to 10 s (longer
    // than the budget) at chosen records: the call a pause falls in is
    // stopped, or ends early; the run completes, every time, and equals a
    // full run. Then a fresh run, and the same run again, are never refused
    // for what the pauses measured.
    let (mut g, _, _) = world(10);
    for (n, c) in procedures() {
        q(&mut g, &c.replace("{}", n));
        for (k, pauses) in [
            vec![(3u64, 150u64)],
            vec![(0, 10_000)],
            vec![(1, 1_000), (2, 1_000)],
            vec![(5, 400), (6, 400), (7, 400), (40, 2_000)],
            vec![(10, 5_000), (60, 5_000), (61, 5_000), (62, 5_000)],
        ]
        .into_iter()
        .enumerate()
        {
            let name = format!("{n}_p{k}");
            let call = c.replace("{}", &name);
            let ps = pauses.clone();
            let w = on_test_clock(
                move |i| ps.iter().find(|p| p.0 == i).map_or(1, |p| p.1),
                || drive(&mut g, &call, None, Some(100)),
            );
            assert!(w.refused.is_none(), "{n} {pauses:?}: {w:?}");
            assert_eq!(vectors(&g, &name), vectors(&g, n), "{n} {pauses:?}");
            // Nothing the pauses measured outlives them.
            q(&mut g, &format!("CALL vector.drop(space: '{name}')"));
            let w = on_test_clock(|_| 1, || drive(&mut g, &call, None, Some(100)));
            assert!(w.refused.is_none() && w.stops == 0, "{n} again: {w:?}");
            q(&mut g, &format!("CALL vector.drop(space: '{name}')"));
        }
    }
}

#[test]
fn a_time_budget_too_small_is_said_within_a_few_calls_with_a_number() {
    // Records of 50 ms under 30 ms: no record can finish. The caller does
    // what the documents say (repeat a stopped call; on "too little", give
    // more): within six calls it is told, with a number that works.
    let (mut g, _, _) = world(11);
    for (n, c) in procedures() {
        let call = c.replace("{}", &format!("small_{n}"));
        let w = on_test_clock(|_| 50, || drive(&mut g, &call, None, Some(30)));
        assert!(w.calls <= 6, "{n}: {w:?}");
        let m = w.refused.unwrap_or_else(|| panic!("{n}: not refused"));
        let more: u64 = m
            .rsplit("max_millis of more than ")
            .next()
            .and_then(|t| {
                t.trim_end_matches(|c: char| !c.is_ascii_digit())
                    .parse()
                    .ok()
            })
            .unwrap_or_else(|| panic!("{n}: no number in {m}"));
        // Said once: the same call tries again after it, and is refused
        // again only after as many stops.
        let w2 = on_test_clock(|_| 50, || drive(&mut g, &call, None, Some(30)));
        assert!(w2.refused.is_some() && w2.calls <= 6, "{n}: {w2:?}");
        // Records of 50 ms fit a budget of more than the number given
        // (twice what the stopped calls had, so 61 ms or more).
        let w3 = on_test_clock(
            |_| 50,
            || drive(&mut g, &call, None, Some(more.max(110) + 1)),
        );
        assert!(w3.refused.is_none(), "{n} under {}: {w3:?}", more + 1);
        q(&mut g, &format!("CALL vector.drop(space: 'small_{n}')"));
    }
}

#[test]
fn what_the_process_remembers_goes_with_the_run_and_the_graph() {
    for i in 0..200u64 {
        let (mut g, _, _) = world(20 + i % 3);
        let id = g.telemetry_id();
        // A run stopped by its step budget is remembered, and one stopped
        // by time; finishing forgets the first, an answer the second, and
        // dropping the graph object forgets both.
        for (n, c) in procedures().into_iter().take(3) {
            let call = c.replace("{}", n);
            let _ = capped(&mut g, &call, Some(2), None);
            on_test_clock(
                |_| 500,
                || {
                    let _ = capped(&mut g, &c.replace("{}", &format!("t{n}")), None, Some(10));
                },
            );
        }
        let held = glider::ext::embed::remembered(id);
        assert!(held > 0 && held <= 6, "remembered {held}");
        if i % 2 == 0 {
            // Finished, a run is forgotten; an answer forgets the stops.
            for (n, c) in procedures().into_iter().take(3) {
                q(&mut g, &c.replace("{}", n));
                on_test_clock(
                    |_| 1,
                    || {
                        q(&mut g, &c.replace("{}", &format!("t{n}")));
                    },
                );
            }
            assert_eq!(
                glider::ext::embed::remembered(id),
                0,
                "round {i}: after the runs finished"
            );
        }
        drop(g);
        assert_eq!(glider::ext::embed::remembered(id), 0, "round {i}");
    }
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
    for n in ["F", "FM", "P", "OR", "W"] {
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
