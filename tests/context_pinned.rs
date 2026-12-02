//! Nothing changes for a caller who asks for nothing new (G15, property
//! 7): the calls of `bench/wasm/context-script.json` (a generated graph,
//! then about five hundred calls of `context.retrieve`, `search`, `paths`,
//! `schema` and the functions, without the text index, with it and after
//! dropping it, errors included) give exactly the bytes they gave before
//! G15, pinned here and in `bench/wasm/context-check.mjs`, on both tiers,
//! on every toolchain and in the wasm32 build. The digest was taken on the
//! code before G15 changed anything; it must never change.

use std::path::{Path, PathBuf};

use glider::graph::Graph;
use glider::query;
use glider::store::Sync;
use glider::value::{parse_json, Json};

/// FNV-1a over the bytes, 64 bits: what `context-check.mjs` computes too.
fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

pub const PINNED: &str = "11000b3cd4ff4fcf";

fn temp(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("glider-ctxpin-{}-{}.db", name, std::process::id()));
    cleanup(&p);
    p
}

fn cleanup(p: &Path) {
    let _ = std::fs::remove_file(p);
    let _ = std::fs::remove_file(glider::store::lock_path(p));
    for suffix in ["-wal", "-data", "-tmp", "-hot"] {
        let mut d = p.as_os_str().to_os_string();
        d.push(suffix);
        let d = PathBuf::from(d);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_file(&d);
    }
}

/// Every statement's result as JSON (an error as `ERROR: <message>`), one
/// a line.
pub fn run_script(g: &mut Graph) -> String {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/bench/wasm/context-script.json"
    );
    let script = std::fs::read_to_string(path).unwrap();
    let Json::Array(statements) = parse_json(&script).unwrap() else {
        panic!("the script is a list of statements")
    };
    let mut out = String::new();
    for s in statements {
        let Json::Text(s) = s else { panic!() };
        if s == "CALL context.index()" {
            // its message says how long it took, which no two runs share
            query::execute(g, &s).unwrap();
            out.push_str("indexed\n");
            continue;
        }
        match query::execute(g, &s) {
            Ok(r) => out.push_str(&r.to_json()),
            Err(e) => {
                out.push_str("ERROR: ");
                out.push_str(&e.to_string());
            }
        }
        out.push('\n');
    }
    out
}

#[test]
fn calls_that_ask_for_nothing_new_give_the_bytes_they_gave_before() {
    let mut g = Graph::memory();
    let memory = run_script(&mut g);
    let path = temp("file");
    let file = {
        let mut f = Graph::open(&path, Sync::Off).unwrap();
        run_script(&mut f)
    };
    cleanup(&path);
    // GLIDER_CONTEXT_DUMP=<file> writes the results, to compare two builds
    if let Ok(p) = std::env::var("GLIDER_CONTEXT_DUMP") {
        std::fs::write(p, &memory).unwrap();
    }
    let got = format!("{:016x}", fnv(memory.as_bytes()));
    println!(
        "context script: {} results, {} errors, digest {got}",
        memory.lines().count(),
        memory.lines().filter(|l| l.starts_with("ERROR: ")).count()
    );
    for (i, (m, f)) in memory.lines().zip(file.lines()).enumerate() {
        assert_eq!(m, f, "statement {i}: the tiers differ");
    }
    assert_eq!(memory, file, "the tiers give the same bytes");
    assert_eq!(
        got, PINNED,
        "the pinned bytes of calls that ask for nothing new"
    );
}
