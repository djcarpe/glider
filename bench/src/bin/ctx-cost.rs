//! ctx-cost: what a `context.retrieve` call costs, for comparing two builds.
//!
//!   ctx-cost --data DIR [--sweeps 7] [--label NAME] [--new]
//!
//! Loads DIR/graph.jsonl (from `mfg-gen`) into memory, builds the text
//! index, then times sweeps over every question of DIR/questions.jsonl:
//! today's call (`seeds:` the anchors, `query:` the words) at budgets 250,
//! 1,000 and 4,000, which every build since the baseline answers, so the
//! same binary built from two trees compares them. With `--new` (a build
//! with G15), the same sweep with a scope (`scope_key: "_plant"`, every
//! node tagged with one of four values) and with `identity: "code"` too.
//! Prints one JSON line per sweep kind: the per-sweep times in ms, their
//! minimum and median, and a digest of every answer (two builds that
//! answer alike print the same digest). Pin it to one core (`taskset -c
//! N`) and alternate the builds; see bench/KNOWLEDGE.md, "Context".

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::time::Instant;

use glider::graph::Graph;
use glider::query;
use glider::value::{parse_json, Value};

fn arg(args: &[String], key: &str) -> Option<String> {
    args.iter()
        .position(|a| a == key)
        .and_then(|i| args.get(i + 1).cloned())
}

fn fnv(h: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *h ^= b as u64;
        *h = h.wrapping_mul(0x0100_0000_01b3);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let data = PathBuf::from(arg(&args, "--data").expect("--data DIR"));
    let sweeps: usize = arg(&args, "--sweeps").map_or(7, |s| s.parse().unwrap());
    let label = arg(&args, "--label").unwrap_or_else(|| "build".into());
    let new = args.iter().any(|a| a == "--new");
    // `--only seeds` or `--only query`: one form of the call alone
    let only = arg(&args, "--only");
    let mut g = Graph::memory();
    let mut r = BufReader::with_capacity(1 << 20, File::open(data.join("graph.jsonl")).unwrap());
    query::import_jsonl_from(&mut g, &mut r, 1 << 20).unwrap();
    query::execute(&mut g, "CREATE EXTENSION context").unwrap();
    query::execute(&mut g, "CALL context.index()").unwrap();
    let mut questions: Vec<(Vec<i64>, String)> = Vec::new();
    for l in BufReader::new(File::open(data.join("questions.jsonl")).unwrap()).lines() {
        let j = parse_json(&l.unwrap()).unwrap();
        let anchors = j
            .get("anchors")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_u64())
                    .map(|x| x as i64)
                    .collect()
            })
            .unwrap_or_default();
        let q = j
            .get("query")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        questions.push((anchors, q));
    }
    if new {
        // four values, so that a scope hides about three quarters
        let mut ids = Vec::new();
        g.scan_nodes(None, 0, usize::MAX, &mut |id| {
            ids.push(id);
            true
        });
        for chunk in ids.chunks(10_000) {
            g.begin().unwrap();
            for &id in chunk {
                g.set_node_prop(id, "_plant", Value::Text(format!("P{}", id % 4)))
                    .unwrap();
            }
            g.commit().unwrap();
        }
    }
    // (name, extra arguments, a scope to keep first, one sweep only)
    let value = "scope_key: '_plant', scope_values: ['P1']";
    let labels = "scope_labels: ['WorkInstruction', 'WorkElement', 'Tool', 'Part']";
    let kinds: Vec<(String, String, Option<&str>, bool)> = if new {
        vec![
            ("today".into(), String::new(), None, false),
            (
                "value_scope_counted".into(),
                format!(", {value}"),
                None,
                true,
            ),
            (
                "value_scope_kept".into(),
                format!(", {value}"),
                Some(value),
                false,
            ),
            (
                "label_scope_counted".into(),
                format!(", {labels}"),
                None,
                true,
            ),
            (
                "label_scope_kept".into(),
                format!(", {labels}"),
                Some(labels),
                false,
            ),
            ("today_again".into(), String::new(), None, false),
        ]
    } else {
        vec![("today".into(), String::new(), None, false)]
    };
    for (kind, extra, keep, once) in kinds {
        if let Some(sc) = keep {
            let t = Instant::now();
            query::execute(&mut g, &format!("CALL context.keep_scope({sc})")).unwrap();
            eprintln!(
                "keep_scope({sc}): {:.0} ms",
                t.elapsed().as_secs_f64() * 1e3
            );
        }
        let sweeps = if once { 1 } else { sweeps };
        let mut times = Vec::new();
        let mut digest = 0xcbf2_9ce4_8422_2325u64;
        for sweep in 0..sweeps {
            let t = Instant::now();
            for (anchors, q) in &questions {
                for budget in [250, 1000, 4000] {
                    for mode in 0..2 {
                        if only.as_deref() == Some(["seeds", "query"][1 - mode]) {
                            continue;
                        }
                        let (src, params) = if mode == 0 {
                            if anchors.is_empty() {
                                continue;
                            }
                            (
                                format!(
                                    "CALL context.retrieve(seeds: $s, budget: {budget}{extra})"
                                ),
                                vec![(
                                    "s".to_string(),
                                    Value::List(anchors.iter().map(|&a| Value::Int(a)).collect()),
                                )],
                            )
                        } else {
                            (
                                format!(
                                    "CALL context.retrieve(query: $q, budget: {budget}{extra})"
                                ),
                                vec![("q".to_string(), Value::Text(q.clone()))],
                            )
                        };
                        let out = match query::execute_with(&mut g, &src, &params) {
                            Ok(r) => match r.rows.first().and_then(|row| row.first()) {
                                Some(Value::Text(t)) => t.clone(),
                                _ => String::new(),
                            },
                            Err(e) => e.to_string(),
                        };
                        if sweep == 0 {
                            fnv(&mut digest, out.as_bytes());
                        }
                    }
                }
            }
            times.push(t.elapsed().as_secs_f64() * 1e3);
        }
        let mut sorted = times.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        println!(
            "{{\"bench\":\"ctx-cost\",\"label\":\"{label}\",\"data\":\"{}\",\"kind\":\"{kind}\",\"questions\":{},\"min_ms\":{:.2},\"median_ms\":{:.2},\"max_ms\":{:.2},\"sweeps_ms\":[{}],\"digest\":\"{digest:016x}\"}}",
            data.file_name().unwrap().to_string_lossy(),
            questions.len(),
            sorted[0],
            sorted[sorted.len() / 2],
            sorted[sorted.len() - 1],
            times.iter().map(|t| format!("{t:.2}")).collect::<Vec<_>>().join(",")
        );
    }
}
