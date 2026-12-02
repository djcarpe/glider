//! What an `embed` call's end row says, what its cursor is good for, and
//! that nothing a rollback, a recovery or a copy hands out again makes two
//! runs, or two calls of one, look the same (docs/DERIVED.md, D10 and
//! "embed").

use std::collections::BTreeMap;

use glider::ext::slices::{self, End, Freshness, Reason};
use glider::ext::vector::{self, Target};
use glider::graph::Graph;
use glider::query::{self, QueryResult};
use glider::value::Value;

fn q(g: &mut Graph, src: &str) -> QueryResult {
    query::execute(g, src).unwrap_or_else(|e| panic!("{src}: {e}"))
}

fn end(r: &QueryResult) -> End {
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

fn after(call: &str, cursor: &str) -> String {
    with(call, &format!("after: '{cursor}'"))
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

fn world() -> Graph {
    let mut g = Graph::memory();
    let mut ids = Vec::new();
    for i in 0..60u64 {
        ids.push(
            g.add_node(
                &[["A", "B"][(i % 2) as usize].into()],
                vec![("k".into(), Value::Int((i % 3) as i64))],
            )
            .unwrap(),
        );
    }
    let mut x = 11u64;
    for _ in 0..120 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let (a, b) = (ids[(x % 60) as usize], ids[((x >> 20) % 60) as usize]);
        g.add_edge(a, b, "R", vec![]).unwrap();
    }
    for s in [
        "CREATE EXTENSION changes",
        "CREATE EXTENSION vector",
        "CREATE EXTENSION embed",
        "CALL vector.create(space: 'src', dims: 4)",
    ] {
        q(&mut g, s);
    }
    let s = vector::space(&g, "src").unwrap();
    let items: Vec<vector::Item> = ids
        .iter()
        .enumerate()
        .map(|(i, &id)| vector::Item {
            target: Target::Id(id),
            vector: (0..4).map(|d| ((i * 7 + d) % 11) as f64 - 5.0).collect(),
            hash: None,
        })
        .collect();
    vector::put(&mut g, &s, &items).unwrap();
    g
}

const CALLS: [&str; 6] = [
    "CALL embed.wl(space: 'S', depth: 2, dims: 16)",
    "CALL embed.wl(space: 'S', depth: 1, dims: 16, by: 'property', key: 'k')",
    "CALL embed.fastrp(space: 'S', dims: 4, iterations: 2, seed: 3)",
    "CALL embed.propagate(space: 'S', from: 'src', hops: 2)",
    "CALL embed.pool(space: 'S', from: 'src', by: 'property', key: 'k')",
    "CALL embed.edges(space: 'S', from: 'src', op: 'mean', type_weight: 0)",
];

/// The `kept` column `vector.spaces` gives for a space.
fn kept_of(g: &mut Graph, space: &str) -> Option<String> {
    let r = q(g, "CALL vector.spaces()");
    let (rows, _) = slices::split(&r).unwrap();
    let col = |c: &str| r.columns.iter().position(|x| x == c).unwrap();
    rows.iter()
        .find(|row| row[col("space")] == Value::Text(space.into()))
        .and_then(|row| match &row[col("kept")] {
            Value::Text(t) => Some(t.clone()),
            _ => None,
        })
}

#[test]
fn the_end_row_names_the_space_written_and_never_says_fresh() {
    for call in CALLS {
        let mut g = world();
        let lim = with(call, "limit: 7");
        let mut r = q(&mut g, &lim);
        let mut slices_seen = 0;
        let mut kept = None;
        loop {
            let e = end(&r);
            assert!(e.answered(), "{call}: {:?}", r.message);
            slices_seen += 1;
            // The space written, by the keeping `vector.spaces` and
            // `vector.search` name it by; the same keeping every slice.
            let k = e.kept.clone().expect("kept");
            assert_eq!(Some(&k), kept_of(&mut g, "S").as_ref(), "{call}");
            if let Some(k0) = &kept {
                assert_eq!(&k, k0, "{call}: another keeping in the middle of a run");
            }
            kept = Some(k);
            assert!(e.revision.is_some(), "{call}");
            if e.complete_() {
                // Finished, but not recorded complete: unknown, as
                // `vector.search` says until `vector.complete`.
                assert_eq!(e.fresh, Some(Freshness::Unknown), "{call}");
                break;
            }
            // In the middle of a run the space is part written.
            assert_eq!(e.fresh, Some(Freshness::Stale), "{call}");
            r = q(&mut g, &after(&lim, &next_of(&r)));
        }
        assert!(slices_seen > 2, "{call}: {slices_seen}");
        // Dropped and made again, the space is another keeping.
        q(&mut g, "CALL vector.drop(space: 'S')");
        let r = q(&mut g, call);
        assert_ne!(end(&r).kept, kept, "{call}");
    }
}

#[test]
fn a_run_cursor_changed_cut_or_spliced_is_refused_never_continued() {
    for call in CALLS {
        let mut g = world();
        let lim = with(call, "limit: 5");
        let r1 = q(&mut g, &lim);
        let c1 = next_of(&r1);
        assert!(
            c1.rsplit_once('-')
                .is_some_and(|(_, d)| d.len() == 16
                    && d.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))),
            "{c1}"
        );
        let r2 = q(&mut g, &after(&lim, &c1));
        let c2 = next_of(&r2);
        let refused = |g: &mut Graph, t: &str| match query::execute(g, &after(&lim, t)) {
            Err(e) => e.to_string(),
            Ok(r) => panic!("{call}: '{t}' was taken: {:?}", r.message),
        };
        // Every character changed, one at a time (quotes aside).
        for i in 0..c2.len() {
            let mut b = c2.clone().into_bytes();
            if b[i] == b'\'' {
                continue;
            }
            b[i] = match b[i] {
                b'0' => b'1',
                b'a' => b'b',
                b'-' => b'_',
                b'@' => b'#',
                b':' => b';',
                x if x.is_ascii_lowercase() => x.to_ascii_uppercase(),
                _ => b'0',
            };
            let t = String::from_utf8(b).unwrap();
            let m = refused(&mut g, &t);
            assert!(!m.is_empty(), "{call}: {t}");
        }
        // Cut short at every length.
        for n in 1..c2.len() {
            refused(&mut g, &c2[..n]);
        }
        // Spliced: one cursor's position with another's seal, both ways.
        let (p1, s1) = c1.split_once('@').unwrap();
        let (p2, s2) = c2.split_once('@').unwrap();
        if p1 != p2 {
            refused(&mut g, &format!("{p1}@{s2}"));
            refused(&mut g, &format!("{p2}@{s1}"));
        }
        // A position typed without a seal is not a cursor an embed call
        // gave.
        refused(&mut g, p2);
        // The cursor as given still carries the run to a full run's end.
        let mut r = q(&mut g, &after(&lim, &c2));
        while !end(&r).complete_() {
            r = q(&mut g, &after(&lim, &next_of(&r)));
        }
        q(&mut g, &call.replace("'S'", "'R'"));
        assert_eq!(vectors(&g, "S"), vectors(&g, "R"), "{call}");
    }
}

#[test]
fn a_call_rolled_back_after_it_returned_is_never_carried_on() {
    // D10: the run's record beside the database said where the log ended
    // after its last call; a rollback hands those positions out again.
    // Each call that writes puts a new nonce in the database's marker, so
    // a rolled-back call's record no longer matches it, however the log
    // positions line up.
    for call in CALLS {
        let mut g = world();
        let lim = with(call, "limit: 3");
        let written = |r: &QueryResult| {
            let (rows, _) = slices::split(r).unwrap();
            let c = r.columns.iter().position(|x| x == "written").unwrap();
            rows[0][c].as_i64().unwrap()
        };
        let mut r = q(&mut g, &lim);
        let (c1, c2) = loop {
            assert!(
                !end(&r).complete_(),
                "{call}: no call both wrote and left more"
            );
            let c1 = next_of(&r);
            q(&mut g, "BEGIN");
            let r2 = q(&mut g, &after(&lim, &c1));
            if written(&r2) > written(&r) && !end(&r2).complete_() {
                // This call wrote vectors and left the run going: roll it
                // back after it returned.
                let c2 = next_of(&r2);
                q(&mut g, "ROLLBACK");
                break (c1, c2);
            }
            q(&mut g, "COMMIT");
            r = r2;
        };
        // Neither the cursor the rolled-back call was given nor the one
        // before it carries the run on: the run's record says the call
        // happened, the database says it did not, whatever positions the
        // log is at.
        for c in [&c1, &c2] {
            let r = q(&mut g, &after(&lim, c));
            assert_eq!(
                end(&r).reason,
                Some(Reason::Replaced),
                "{call}: {:?}",
                r.message
            );
        }
        // Started again, the run is a full run.
        let mut r = q(&mut g, &lim);
        while !end(&r).complete_() {
            r = q(&mut g, &after(&lim, &next_of(&r)));
        }
        q(&mut g, &call.replace("'S'", "'R'"));
        assert_eq!(vectors(&g, "S"), vectors(&g, "R"), "{call}");
    }
}

#[test]
fn an_older_cursor_of_a_run_is_refused_once_a_later_call_gave_another() {
    for call in CALLS {
        let mut g = world();
        let lim = with(call, "limit: 4");
        let c1 = next_of(&q(&mut g, &lim));
        let c2 = next_of(&q(&mut g, &after(&lim, &c1)));
        let r = q(&mut g, &after(&lim, &c1));
        assert_eq!(
            end(&r).reason,
            Some(Reason::Replaced),
            "{call}: {:?}",
            r.message
        );
        // The latest still carries the run to a full run's end.
        let mut r = q(&mut g, &after(&lim, &c2));
        while !end(&r).complete_() {
            r = q(&mut g, &after(&lim, &next_of(&r)));
        }
        q(&mut g, &call.replace("'S'", "'R'"));
        assert_eq!(vectors(&g, "S"), vectors(&g, "R"), "{call}");
    }
}

#[test]
fn a_space_a_run_is_writing_or_left_cut_short_never_searches_fresh() {
    for call in CALLS {
        let mut g = world();
        q(&mut g, call);
        q(&mut g, "CALL vector.complete(space: 'S')");
        let dims = vector::space(&g, "S").unwrap().dims;
        let qv = (0..dims)
            .map(|i| format!("{}.5", i))
            .collect::<Vec<_>>()
            .join(", ");
        let search = format!("CALL vector.search(space: 'S', vector: [{qv}], top: 3)");
        let fresh = |g: &mut Graph| end(&q(g, &search)).fresh;
        assert_eq!(
            fresh(&mut g),
            Some(Freshness::Fresh),
            "{call}: recorded complete"
        );
        // A full run again, in pieces: in the middle, and once abandoned.
        let lim = with(call, "limit: 4");
        let r = q(&mut g, &lim);
        assert!(!end(&r).complete_(), "{call}");
        assert_ne!(
            fresh(&mut g),
            Some(Freshness::Fresh),
            "{call}: in the middle of a run"
        );
        // Cut short: the run is left, and something else is written.
        q(&mut g, "CREATE (:Z)");
        assert_ne!(fresh(&mut g), Some(Freshness::Fresh), "{call}: cut short");
        let counted = q(&mut g, &with(&search, "counts: true"));
        assert_ne!(
            end(&counted).fresh,
            Some(Freshness::Fresh),
            "{call}: counted"
        );
        // An update cut short, after the space was recorded complete.
        q(&mut g, call);
        q(&mut g, "CALL vector.complete(space: 'S')");
        q(&mut g, "MATCH (n:A) SET n.k = 9");
        let r = q(&mut g, &with(&with(call, "update: true"), "limit: 1"));
        if !end(&r).complete_() {
            assert_ne!(
                fresh(&mut g),
                Some(Freshness::Fresh),
                "{call}: update in the middle"
            );
        }
    }
}

#[test]
fn embed_cancel_sweeps_what_a_dropped_space_left() {
    let mut g = world();
    let call = "CALL embed.pool(space: 'S', from: 'src', by: 'property', key: 'k')";
    q(&mut g, call);
    q(&mut g, "MATCH (n:A) SET n.k = 7");
    let r = q(&mut g, &with(&with(call, "update: true"), "limit: 2"));
    assert!(!end(&r).complete_());
    q(&mut g, "CALL vector.drop(space: 'S')");
    let mut left = 0;
    g.ext_scan("embed", b"", &mut |_, _| {
        left += 1;
        true
    });
    assert!(left > 0, "the drop left the run's records");
    q(&mut g, "CALL embed.cancel(space: 'S')");
    let mut keys = Vec::new();
    g.ext_scan("embed", b"", &mut |k, _| {
        keys.push(k[0] as char);
        true
    });
    assert!(keys.is_empty(), "left after cancel: {keys:?}");
}
