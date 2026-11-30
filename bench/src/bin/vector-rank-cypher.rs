//! Standalone cosine ranking benchmark. Inputs are headerless little-endian
//! f32 matrices with 384 columns; IDs start at 1. Every fifth ID is hidden.
//! Ground truth is one zero-based query number and one expected ID per line.
use glider::ext::vector::{self, Item, Target};
use glider::{query, Graph, Value};
use std::{
    collections::HashSet,
    env, fs,
    io::{self, BufReader, Read},
    time::Instant,
};

const D: usize = 384;
fn row(input: &mut impl Read) -> io::Result<Option<Vec<f64>>> {
    let mut bytes = [0u8; D * 4];
    if input.read(&mut bytes[..1])? == 0 {
        return Ok(None);
    }
    input.read_exact(&mut bytes[1..])?;
    Ok(Some(
        bytes
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()) as f64)
            .collect(),
    ))
}
fn add_node(g: &mut Graph, row_id: u64) -> u64 {
    let hidden = row_id % 5 == 0;
    let reason = row_id / 5 % 4;
    let mut labels = vec![
        "Context".to_owned(),
        "Doc".to_owned(),
        "AllowedDoc".to_owned(),
    ];
    if hidden && reason == 0 {
        labels.remove(2);
    }
    if hidden && reason == 3 {
        labels.remove(0);
    }
    let workspace = if hidden && reason == 1 {
        "other"
    } else {
        "team"
    };
    let mut props = vec![("ws".into(), Value::Text(workspace.into()))];
    if (hidden && reason == 2) || (!hidden && row_id % 7 == 0) {
        let owner = if hidden { "other" } else { "reader" };
        props.push(("visibility".into(), Value::Text("person".into())));
        props.push(("owner".into(), Value::Text(owner.into())));
    }
    g.add_node(&labels, props).unwrap()
}

fn main() {
    let args: Vec<_> = env::args().collect();
    assert_eq!(
        args.len(),
        4,
        "vector-rank-cypher rows.f32 queries.f32 expected.tsv"
    );
    let mut graph = Graph::memory();
    query::execute(&mut graph, "CREATE EXTENSION vector").unwrap();
    query::execute(&mut graph,"CALL vector.create(space: 'bench', dims: 384, of: 'node', metric: 'cosine', normalized: true)").unwrap();
    query::execute(&mut graph, "CALL vector.index(space: 'bench')").unwrap();
    let s = vector::space(&graph, "bench").unwrap();
    let start = Instant::now();
    let mut rows = BufReader::new(fs::File::open(&args[1]).unwrap());
    let mut i = 0u64;
    let mut batch = Vec::new();
    let mut first_node_id = None;
    while let Some(vector) = row(&mut rows).unwrap() {
        i += 1;
        let node_id = add_node(&mut graph, i);
        let first = *first_node_id.get_or_insert(node_id);
        assert_eq!(node_id - first + 1, i);
        batch.push(Item {
            target: Target::Id(node_id),
            vector,
            hash: None,
        });
        if batch.len() == 256 {
            vector::put(&mut graph, &s, &batch).unwrap();
            batch.clear();
        }
    }
    vector::put(&mut graph, &s, &batch).unwrap();
    println!(
        "indexed {i} rows in {:.3} seconds",
        start.elapsed().as_secs_f64()
    );
    let mut qs = BufReader::new(fs::File::open(&args[2]).unwrap());
    let mut queries = Vec::new();
    while let Some(q) = row(&mut qs).unwrap() {
        queries.push(Value::List(q.into_iter().map(Value::Float).collect()));
    }
    let mut expected = vec![HashSet::new(); queries.len()];
    for line in fs::read_to_string(&args[3]).unwrap().lines() {
        let (q, id) = line.split_once('\t').unwrap();
        expected[q.parse::<usize>().unwrap()].insert(id.parse::<u64>().unwrap());
    }
    assert_eq!(i, 500_000);
    assert_eq!(queries.len(), 30);
    assert!(expected.iter().all(|ids| ids.len() == 10));
    let first = first_node_id.unwrap();
    let base = "CALL vector.search(space: 'bench', vector: $q, top: 10, labels: ['Doc'], \
                scope_labels: ['AllowedDoc'], required_label: 'Context', \
                scope_workspaces: ['team'], scope_no_workspace: false, scope_owners: ['reader']";
    println!("tier=memory dims=384 vectors={i} admitted=400000 queries=30 top=10");
    for probes in [
        None,
        Some(64),
        Some(128),
        Some(256),
        Some(320),
        Some(384),
        Some(512),
    ] {
        let mode = probes.map_or_else(|| "exact".to_owned(), |p| format!("probes={p}"));
        let cypher = match probes {
            Some(p) => format!("{base}, probes: {p})"),
            None => format!("{base})"),
        };
        for round in 0..2 {
            let mut durations = Vec::new();
            let mut hits = 0;
            for (j, q) in queries.iter().enumerate() {
                let params = [("q".to_owned(), q.clone())];
                let start = Instant::now();
                let result = query::execute_with(&mut graph, &cypher, &params).unwrap();
                let ms = start.elapsed().as_secs_f64() * 1000.0;
                durations.push(ms);
                assert_eq!(result.columns.last().unwrap(), "slice");
                assert!(glider::ext::slices::end_of(&result).is_some());
                let ids: Vec<_> = result
                    .rows
                    .iter()
                    .filter_map(|row| {
                        let Value::Int(id) = row[0] else {
                            return None;
                        };
                        let row_id = id as u64 - first + 1;
                        assert_ne!(row_id % 5, 0);
                        Some(row_id)
                    })
                    .collect();
                assert_eq!(ids.len(), 10);
                let found = ids.iter().filter(|id| expected[j].contains(id)).count();
                hits += found;
                if round == 1 {
                    println!("query mode={mode} q={j} ms={ms:.6} hits={found} ids={ids:?}");
                }
            }
            if round == 1 {
                durations.sort_by(f64::total_cmp);
                let pct = |p: f64| {
                    let pos = p * (durations.len() - 1) as f64;
                    let lo = pos.floor() as usize;
                    durations[lo] + (durations[pos.ceil() as usize] - durations[lo]) * pos.fract()
                };
                println!(
                    "summary mode={mode} p50_ms={:.3} p95_ms={:.3} recall={:.3}",
                    pct(0.5),
                    pct(0.95),
                    hits as f64 / (10 * durations.len()) as f64
                );
            }
        }
    }
}
