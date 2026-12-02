//! The answers of `louvain`, `steiner` and `structure.quotient` on one
//! fixed graph, pinned: the same bytes on every toolchain and tier (run
//! with the oldest supported Rust as well as the newest).

mod g9_common;

use g9_common::*;
use glider::graph::Graph;

fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn answers(g: &mut Graph, ids: &[u64]) -> Vec<(String, u64)> {
    raw(g, "CREATE EXTENSION IF NOT EXISTS structure");
    let calls = [
        ("louvain", String::new()),
        ("louvain", "summary: true".to_string()),
        (
            "steiner",
            format!(
                "nodes: [{}, {}, {}, {}]",
                ids[3], ids[50], ids[90], ids[140]
            ),
        ),
        (
            "structure.quotient",
            "by: 'property', key: 'kind'".to_string(),
        ),
        (
            "structure.quotient",
            "by: 'colors', depth: 2, text: true".to_string(),
        ),
    ];
    calls
        .iter()
        .map(|(c, a)| {
            let (rows, _, _) = follow(g, c, a, 9_999);
            (format!("{c}({a})"), fnv(&dump(&rows)))
        })
        .collect()
}

#[test]
fn the_answers_on_a_fixed_graph_are_pinned() {
    let l = random(2024, 160, 380);
    let mut m = Graph::memory();
    let ids = l.load_in_order(&mut m);
    let got = answers(&mut m, &ids);
    let (mut f, p) = file("pinned");
    let fids = l.load_in_order(&mut f);
    assert_eq!(answers(&mut f, &fids), got, "both tiers");
    drop(f);
    cleanup(&p);
    for (call, h) in &got {
        eprintln!("{call}: {h:016x}");
    }
    let want: Vec<u64> = vec![
        0x99db_6eb5_24a1_00c1,
        0x6e81_c713_59f9_14d3,
        0xf8f6_f19a_4ca8_c5bb,
        0x3662_7cf1_27c3_e08e,
        0xab6c_a0fa_30cd_9a91,
    ];
    let digests: Vec<u64> = got.iter().map(|x| x.1).collect();
    assert_eq!(digests, want);
}
