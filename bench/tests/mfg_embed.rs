//! `embed` over a manufacturing graph: the stand-in text vectors are what
//! their documentation says, stations' nearest stations from the labels
//! start share their design, and every space brought up to date after
//! node and edge changes is byte for byte a full run's.

use std::collections::BTreeMap;
use std::io::BufReader;

use glider::ext::vector::{self, Target};
use glider::graph::Graph;
use glider::query;
use glider::value::{parse_json, Value};
use glider_bench::embed::{node_text, tokens, Bow};
use glider_bench::mfg::{generate, Config};
use glider_bench::structure::{self as shapes, DESIGN_TYPES};

fn gen(seed: u64, nodes: u64) -> (Graph, Vec<shapes::Station>) {
    let (mut g, mut t, mut q) = (Vec::new(), Vec::new(), Vec::new());
    generate(
        &Config {
            seed,
            nodes,
            faults: false,
        },
        &mut g,
        &mut t,
        &mut q,
    )
    .unwrap();
    let mut db = Graph::memory();
    query::import_jsonl_from(&mut db, &mut BufReader::new(&g[..]), 1 << 20).unwrap();
    let truth: Vec<_> = String::from_utf8(t)
        .unwrap()
        .lines()
        .filter(|l| l.starts_with("{\"kind\":\"station\""))
        .map(|l| parse_json(l).unwrap())
        .collect();
    (db, shapes::stations(&truth))
}

fn q(g: &mut Graph, s: &str) -> glider::query::QueryResult {
    query::execute(g, s).unwrap_or_else(|e| panic!("{s}: {e}"))
}

fn vectors(g: &Graph, name: &str) -> BTreeMap<Vec<u8>, Vec<u32>> {
    let s = vector::space(g, name).unwrap();
    let mut out = BTreeMap::new();
    let mut after: Option<Vec<u8>> = None;
    loop {
        let b = vector::metas_after(g, &s, after.as_deref(), 1000);
        if b.is_empty() {
            return out;
        }
        for (t, _) in b {
            let (v, _) = vector::get(g, &s, &Target::from_bytes(s.of, &t).unwrap()).unwrap();
            out.insert(t.clone(), v.iter().map(|x| x.to_bits()).collect());
            after = Some(t);
        }
    }
}

#[test]
fn the_stand_in_text_vectors_are_hashed_words_and_code_prefixes() {
    assert_eq!(
        tokens("Station 010 at P01-S3-L1-ST090, a"),
        vec![
            "station",
            "010",
            "at",
            "p01",
            "p01-s3",
            "p01-s3-l1",
            "p01-s3-l1-st090"
        ]
    );
    let (g, _) = gen(1, 2_000);
    let mut bow = Bow::new(64);
    for id in g.node_ids() {
        bow.count(&node_text(&g, id));
    }
    let id = g.nodes_with_label("WorkInstruction")[0];
    let a = bow.vector(&node_text(&g, id)).unwrap();
    let b = bow.vector(&node_text(&g, id)).unwrap();
    assert_eq!(a, b);
    let n: f64 = a.iter().map(|x| x * x).sum();
    assert!((n - 1.0).abs() < 1e-12);
    assert!(bow.vector("").is_none());
}

#[test]
fn from_the_labels_start_a_stations_nearest_stations_share_its_design() {
    let (mut g, stations) = gen(1, 3_000);
    for s in ["CREATE EXTENSION vector", "CREATE EXTENSION embed"] {
        q(&mut g, s);
    }
    q(
        &mut g,
        &format!(
            "CALL embed.fastrp(space: 'shape', dims: 64, iterations: 4, types: {}, dir: 'out', seed: 1, start: 'labels')",
            shapes::types_arg(DESIGN_TYPES)
        ),
    );
    let design: BTreeMap<u64, u64> = stations.iter().map(|s| (s.id, s.design)).collect();
    let (mut hits, mut n) = (0, 0);
    for s in &stations {
        let r = q(
            &mut g,
            &format!(
                "CALL vector.similar(space: 'shape', id: {}, top: 1, labels: ['Station'])",
                s.id
            ),
        );
        let near = r.rows[0][0].as_i64().unwrap() as u64;
        n += 1;
        if design[&near] == s.design {
            hits += 1;
        }
    }
    eprintln!("{hits} of {n} stations' nearest station shares its design");
    assert!(hits * 10 >= n * 9, "{hits} of {n}");
}

#[test]
fn by_their_colour_counts_a_stations_nearest_station_shares_its_design() {
    let (mut g, stations) = gen(2, 3_000);
    for s in ["CREATE EXTENSION vector", "CREATE EXTENSION embed"] {
        q(&mut g, s);
    }
    q(
        &mut g,
        &format!(
            "CALL embed.wl(space: 'built', depth: 4, dims: 1024, types: {}, dir: 'out', labels: ['Station'])",
            shapes::types_arg(DESIGN_TYPES)
        ),
    );
    let design: BTreeMap<u64, u64> = stations.iter().map(|s| (s.id, s.design)).collect();
    let (mut hits, mut n) = (0, 0);
    for s in &stations {
        let r = q(
            &mut g,
            &format!(
                "CALL vector.similar(space: 'built', id: {}, top: 1, labels: ['Station'])",
                s.id
            ),
        );
        let near = r.rows[0][0].as_i64().unwrap() as u64;
        n += 1;
        if design[&near] == s.design {
            hits += 1;
        }
    }
    eprintln!("{hits} of {n} stations' nearest station by wl shares its design");
    assert!(hits * 100 >= n * 98, "{hits} of {n}");
}

#[test]
fn every_space_brought_up_to_date_after_changes_is_a_full_runs_bytes() {
    let (mut g, _) = gen(2, 3_000);
    for s in [
        "CREATE EXTENSION changes",
        "CREATE EXTENSION vector",
        "CREATE EXTENSION embed",
    ] {
        q(&mut g, s);
    }
    let mut bow = Bow::new(32);
    let ids = g.node_ids();
    for &id in &ids {
        bow.count(&node_text(&g, id));
    }
    q(&mut g, "CALL vector.create(space: 'text', dims: 32)");
    let text = vector::space(&g, "text").unwrap();
    let items: Vec<vector::Item> = ids
        .iter()
        .filter_map(|&id| {
            bow.vector(&node_text(&g, id)).map(|v| vector::Item {
                target: Target::Id(id),
                vector: v,
                hash: None,
            })
        })
        .collect();
    vector::put(&mut g, &text, &items).unwrap();
    let design = shapes::types_arg(DESIGN_TYPES);
    let calls = [
        format!("CALL embed.fastrp(space: '{{}}', dims: 16, iterations: 4, types: {design}, dir: 'out')"),
        "CALL embed.propagate(space: '{}', from: 'text', hops: 2)".to_string(),
        "CALL embed.pool(space: '{}', from: 'text', by: 'radius', radius: 3, labels: ['Station'], dir: 'out')".to_string(),
        "CALL embed.edges(space: '{}', from: 'text', types: ['USES_TOOL'])".to_string(),
        format!("CALL embed.wl(space: '{{}}', depth: 4, dims: 256, types: {design}, dir: 'out', labels: ['Station'])"),
        format!("CALL embed.wl(space: '{{}}', depth: 2, dims: 64, types: {design}, by: 'property', key: 'scope')"),
    ];
    for (i, c) in calls.iter().enumerate() {
        q(&mut g, &c.replace("{}", &format!("s{i}")));
    }
    // Instruction texts, tool edges and a work element deleted.
    let wis = g.nodes_with_label("WorkInstruction");
    let tools = g.nodes_with_label("Tool");
    let wes = g.nodes_with_label("WorkElement");
    let mut items = Vec::new();
    for &id in wis.iter().step_by(97) {
        g.set_node_prop(id, "text", Value::from("Rewritten after audit"))
            .unwrap();
        items.push(vector::Item {
            target: Target::Id(id),
            vector: bow.vector(&node_text(&g, id)).unwrap(),
            hash: None,
        });
    }
    vector::put(&mut g, &text, &items).unwrap();
    for i in 0..20 {
        g.add_edge(
            wes[i * 13 % wes.len()],
            tools[i * 7 % tools.len()],
            "USES_TOOL",
            vec![],
        )
        .unwrap();
    }
    g.delete_node(wes[5]).unwrap();
    for (i, c) in calls.iter().enumerate() {
        let name = format!("s{i}");
        let up = format!(
            "{}, update: true, limit: 500)",
            c.replace("{}", &name).trim_end_matches(')')
        );
        let mut call = up.clone();
        loop {
            let r = q(&mut g, &call);
            assert_eq!(r.rows[0][2], Value::from("update"));
            let (_, end) = glider::ext::slices::split(&r).unwrap();
            if end.complete_() {
                break;
            }
            let Some(Value::Text(next)) = end.next else {
                panic!("{:?}", r.message)
            };
            call = format!("{}, after: '{next}')", up.trim_end_matches(')'));
        }
        q(&mut g, &c.replace("{}", "reference"));
        assert_eq!(vectors(&g, &name), vectors(&g, "reference"), "{c}");
        q(&mut g, "CALL vector.drop(space: 'reference')");
    }
}
