//! Standalone cosine ranking benchmark. Inputs are headerless little-endian
//! f32 matrices with 384 columns; IDs start at 1. Every fifth ID is hidden.
//! Ground truth is one zero-based query number and one expected ID per line.
use glider::ext::vector::{self, Item, Search, Target};
use glider::{query, Graph};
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
fn main() {
    let args: Vec<_> = env::args().collect();
    assert_eq!(
        args.len(),
        4,
        "vector-rank rows.f32 queries.f32 expected.tsv"
    );
    let mut graph = Graph::memory();
    query::execute(&mut graph, "CREATE EXTENSION vector").unwrap();
    query::execute(&mut graph,"CALL vector.create(space: 'bench', dims: 384, of: 'key', metric: 'cosine', normalized: true)").unwrap();
    query::execute(&mut graph, "CALL vector.index(space: 'bench')").unwrap();
    let s = vector::space(&graph, "bench").unwrap();
    let start = Instant::now();
    let mut rows = BufReader::new(fs::File::open(&args[1]).unwrap());
    let mut i = 0u64;
    let mut batch = Vec::new();
    while let Some(vector) = row(&mut rows).unwrap() {
        i += 1;
        batch.push(Item {
            target: Target::Key(i.to_string()),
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
        queries.push(vector::prepare(&s, &q).unwrap());
    }
    let mut expected = vec![HashSet::new(); queries.len()];
    for line in fs::read_to_string(&args[3]).unwrap().lines() {
        let (q, id) = line.split_once('\t').unwrap();
        expected[q.parse::<usize>().unwrap()].insert(id.to_owned());
    }
    let opts = Search {
        top: 10,
        ..Default::default()
    };
    for probes in [8, 16, 32, 64, 128, 256, 320, 384, 512] {
        for round in 0..2 {
            let mut ms = Vec::new();
            let mut correct = 0;
            let mut scored = 0;
            for (j, q) in queries.iter().enumerate() {
                let start = Instant::now();
                let found = vector::ann::search(&graph, &s, q, &opts, probes, |t| match t {
                    Target::Key(k) => k.parse::<u64>().unwrap() % 5 != 0,
                    _ => false,
                })
                .unwrap();
                ms.push(start.elapsed().as_secs_f64() * 1000.0);
                scored += found.scored;
                for (t, _) in found.rows {
                    let Target::Key(k) = t else { unreachable!() };
                    assert_ne!(k.parse::<u64>().unwrap() % 5, 0);
                    correct += usize::from(expected[j].contains(&k));
                }
            }
            if round == 1 {
                ms.sort_by(f64::total_cmp);
                let pct = |p: f64| {
                    let pos = p * (ms.len() - 1) as f64;
                    let lo = pos.floor() as usize;
                    ms[lo] + (ms[pos.ceil() as usize] - ms[lo]) * pos.fract()
                };
                println!(
                    "probes={probes} median_ms={:.3} p95_ms={:.3} recall={:.3} mean_scored={}",
                    pct(0.5),
                    pct(0.95),
                    correct as f64 / (10 * ms.len()) as f64,
                    scored / ms.len() as u64
                );
            }
        }
    }
}
