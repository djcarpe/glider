//! The statements of `bench/wasm/slices-script.json` (answers in slices,
//! with a transaction rolled back between two slices of each, kept
//! records, `fresh: "require"`, a release and a dictionary's templates),
//! run natively: every result's JSON, in order, digested. The same script
//! run in the wasm32 build by `bench/wasm/slices-check.mjs` must give the
//! same digest, pinned in both (D7: the same bytes on every build). A
//! change to what these statements answer changes it: run this test, and
//! pin the digest it prints in both places.

use glider::graph::Graph;
use glider::query;
use glider::value::{parse_json, Json, Value};

/// FNV-1a over the bytes, 64 bits: what `slices-check.mjs` computes too.
fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

pub const PINNED: &str = "198604b7cde3c85c";

#[test]
fn the_slices_script_gives_the_pinned_bytes() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/bench/wasm/slices-script.json");
    let script = std::fs::read_to_string(path).unwrap();
    let Json::Array(statements) = parse_json(&script).unwrap() else {
        panic!("the script is a list of statements")
    };
    let mut g = Graph::memory();
    let mut out = String::new();
    let run = |g: &mut Graph, src: &str, out: &mut String| {
        let r = query::execute(g, src).unwrap_or_else(|e| panic!("{src}: {e}"));
        out.push_str(&r.to_json());
        out.push('\n');
        r
    };
    for s in statements {
        let Json::Text(s) = s else { panic!() };
        // `SLICES <call>`: every slice of it, the second inside a
        // transaction with a write that is then rolled back.
        if let Some(call) = s.strip_prefix("SLICES ") {
            let mut after: Option<String> = None;
            for i in 0..100 {
                if i == 1 {
                    run(&mut g, "BEGIN", &mut out);
                    run(&mut g, "MATCH (s:S) WHERE s.i = 1 SET s.v = 2", &mut out);
                }
                let a = after
                    .as_ref()
                    .map_or(String::new(), |a| format!(", after: '{a}'"));
                let r = run(&mut g, &call.replace("{after}", &a), &mut out);
                if i == 1 {
                    run(&mut g, "ROLLBACK", &mut out);
                }
                after = match glider::ext::slices::split(&r).unwrap().1.next {
                    Some(Value::Text(t)) => Some(t),
                    Some(v) => Some(v.to_string()),
                    None => None,
                };
                if after.is_none() {
                    break;
                }
            }
        } else {
            run(&mut g, &s, &mut out);
        }
    }
    let got = format!("{:016x}", fnv(out.as_bytes()));
    println!(
        "slices script: {} results, digest {got}",
        out.lines().count()
    );
    assert!(
        out.contains(r#"fresh\":\"stale"#),
        "a slice across a rollback says stale"
    );
    assert_eq!(
        got, PINNED,
        "pin {got} here and in bench/wasm/slices-check.mjs"
    );
}
