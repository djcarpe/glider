//! mfg-bench: the baseline over a manufacturing graph from `mfg-gen`.
//!
//!   mfg-bench --data DIR [--tiers memory,file] [--budgets 250,1000,4000]
//!             [--only stats,retrieve,check,structure,templates,changes,vector,embed,context,quotient,louvain,relate,...] [--dims 64,384,768]
//!             [--out FILE] [--label NAME] [--detail]
//!
//! Loads DIR/graph.jsonl into glider (in memory, and as a file in DIR), then
//! runs each measurement in [`MEASURES`] and appends one JSON object per
//! line to FILE (default `bench/results/mfg.jsonl`). Every line carries
//! `bench`, `label`, `dataset`, `seed`, `nodes_target`, `tier` and
//! `measure`; the rest depends on the measurement. The lines also go to
//! stderr.
//!
//! A later slice adds a measurement by writing a `fn(&mut Run) -> Result`
//! and listing it in [`MEASURES`]; it gets the loaded graph, the questions
//! and `emit`. Formats and baseline numbers: bench/KNOWLEDGE.md.

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions as FileOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use glider::graph::{Graph, OpenOptions};
use glider::query::{self, QueryResult};
use glider::value::{parse_json, Json, Value};
use glider_bench::checks::{self, Planted, Score};
use glider_bench::mfg::Obj;
use glider_bench::structure::{self as shapes, Station};

/// The measurements, in the order they run. Each sees the graph as the
/// previous one left it (`retrieve` installs the `context` extension and
/// its index).
const MEASURES: &[(&str, Measure)] = &[
    ("stats", stats),
    ("retrieve", retrieve),
    ("pagerank", pagerank),
    ("communities", communities),
    ("check", check),
    ("structure", structure),
    ("templates", templates),
    ("changes", changes),
    ("vector", vector),
    ("embed", embed),
    ("context", context),
    ("quotient", quotient),
    ("louvain", louvain),
    ("relate", relate),
];

type Measure = fn(&mut Run) -> Result<(), String>;

/// One question from questions.jsonl.
pub struct Question {
    pub id: String,
    pub kind: String,
    pub query: String,
    pub anchors: Vec<u64>,
    pub expected: BTreeSet<u64>,
}

/// What a measurement works with.
pub struct Run<'a> {
    pub g: Graph,
    pub tier: &'static str,
    pub questions: &'a [Question],
    pub budgets: Vec<usize>,
    pub detail: bool,
    /// What the generator planted, from truth.jsonl.
    pub planted: &'a Planted,
    /// Dimensions the `vector` measurement stores and searches.
    pub dims: Vec<usize>,
    /// Every station's design and whether it deviates, from truth.jsonl.
    pub stations: &'a [Station],
    meta: &'a Meta,
    out: &'a mut dyn Write,
}

struct Meta {
    label: String,
    dataset: String,
    seed: u64,
    nodes_target: u64,
}

impl Run<'_> {
    /// Write one result line: the common fields, then `fields`.
    pub fn emit(&mut self, measure: &str, fields: Obj) {
        let line = Obj::new()
            .s("bench", "mfg")
            .s("label", &self.meta.label)
            .s("dataset", &self.meta.dataset)
            .u("seed", self.meta.seed)
            .u("nodes_target", self.meta.nodes_target)
            .s("tier", self.tier)
            .s("measure", measure)
            .extend(fields)
            .done();
        writeln!(self.out, "{line}").expect("writing results");
    }

    /// Run a statement, timed in milliseconds.
    pub fn run(
        &mut self,
        src: &str,
        params: &[(String, Value)],
    ) -> Result<(QueryResult, f64), String> {
        let t = Instant::now();
        let r = query::execute_with(&mut self.g, src, params).map_err(|e| format!("{src}: {e}"))?;
        let ms = t.elapsed().as_secs_f64() * 1e3;
        Ok((glider_bench::own_rows(r), ms))
    }
}

fn arg(args: &[String], key: &str) -> Option<String> {
    args.iter()
        .position(|a| a == key)
        .and_then(|i| args.get(i + 1).cloned())
}

fn peak_rss_mb() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines().find(|l| l.starts_with("VmHWM:")).and_then(|l| {
                l.split_whitespace()
                    .nth(1)
                    .and_then(|v| v.parse::<u64>().ok())
            })
        })
        .map(|kb| kb / 1024)
        .unwrap_or(0)
}

fn ids(j: &Json, k: &str) -> Vec<u64> {
    j.get(k)
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_u64()).collect())
        .unwrap_or_default()
}

fn read_questions(path: &Path) -> Vec<Question> {
    let f = File::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    BufReader::new(f)
        .lines()
        .map(|l| {
            let j = parse_json(&l.expect("reading questions")).expect("a question line");
            let s = |k: &str| j.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
            Question {
                id: s("id"),
                kind: s("kind"),
                query: s("query"),
                anchors: ids(&j, "anchors"),
                expected: ids(&j, "ids").into_iter().collect(),
            }
        })
        .collect()
}

/// The planted facts of truth.jsonl, reading only the lines about them.
fn read_planted(path: &Path) -> Planted {
    let f = File::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let lines: Vec<Json> = BufReader::new(f)
        .lines()
        .map(|l| l.expect("reading truth"))
        .filter(|l| {
            l.starts_with("{\"kind\":\"fault\"")
                || l.starts_with("{\"kind\":\"duplicate\"")
                || l.starts_with("{\"kind\":\"lookalike\"")
        })
        .map(|l| parse_json(&l).expect("a truth line"))
        .collect();
    checks::planted(&lines)
}

/// The stations of truth.jsonl.
fn read_stations(path: &Path) -> Vec<Station> {
    let f = File::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let lines: Vec<Json> = BufReader::new(f)
        .lines()
        .map(|l| l.expect("reading truth"))
        .filter(|l| l.starts_with("{\"kind\":\"station\""))
        .map(|l| parse_json(&l).expect("a truth line"))
        .collect();
    shapes::stations(&lines)
}

fn read_meta(path: &Path, label: String) -> Meta {
    let f = File::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let first = BufReader::new(f)
        .lines()
        .next()
        .expect("a truth file")
        .expect("reading truth");
    let j = parse_json(&first).expect("a truth line");
    let u = |k: &str| j.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
    let dataset = path
        .parent()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    Meta {
        label,
        dataset,
        seed: u("seed"),
        nodes_target: u("nodes_target"),
    }
}

/// Files of the database at `path`: the file itself and anything beside it
/// whose name starts with its name (log, segments, spill directory).
fn db_files(path: &Path) -> Vec<PathBuf> {
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    let dir = path.parent().unwrap();
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().starts_with(&name))
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn bytes_on_disk(path: &Path) -> u64 {
    let mut total = 0;
    let mut stack = db_files(path);
    while let Some(p) = stack.pop() {
        match std::fs::metadata(&p) {
            Ok(m) if m.is_dir() => {
                if let Ok(rd) = std::fs::read_dir(&p) {
                    stack.extend(rd.filter_map(|e| e.ok()).map(|e| e.path()));
                }
            }
            Ok(m) => total += m.len(),
            Err(_) => {}
        }
    }
    total
}

fn remove_db(path: &Path) {
    for f in db_files(path) {
        let _ = std::fs::remove_dir_all(&f);
        let _ = std::fs::remove_file(&f);
    }
}

fn load(tier: &'static str, data: &Path) -> Result<(Graph, Obj, Option<PathBuf>), String> {
    let (mut g, path) = match tier {
        "memory" => (Graph::memory(), None),
        _ => {
            let p = data.join("mfg-bench.gldb");
            remove_db(&p);
            let g = Graph::open_opts(&p, OpenOptions::default()).map_err(|e| e.to_string())?;
            (g, Some(p))
        }
    };
    let src = data.join("graph.jsonl");
    let jsonl_bytes = std::fs::metadata(&src).map(|m| m.len()).unwrap_or(0);
    let mut r = BufReader::with_capacity(
        1 << 20,
        File::open(&src).map_err(|e| format!("{}: {e}", src.display()))?,
    );
    let t = Instant::now();
    let (n, e) = query::import_jsonl_from(&mut g, &mut r, 1 << 20).map_err(|e| e.to_string())?;
    let import_ms = t.elapsed().as_secs_f64() * 1e3;
    let t = Instant::now();
    g.checkpoint().map_err(|e| e.to_string())?;
    let checkpoint_ms = t.elapsed().as_secs_f64() * 1e3;
    let mut fields = Obj::new()
        .u("nodes", n as u64)
        .u("edges", e as u64)
        .u("jsonl_bytes", jsonl_bytes)
        .i("import_ms", import_ms as i64)
        .i("checkpoint_ms", checkpoint_ms as i64)
        .u("bytes", g.file_len());
    if let Some(p) = &path {
        fields = fields.u("bytes_on_disk", bytes_on_disk(p));
    }
    fields = fields.u("rss_peak_mb", peak_rss_mb());
    Ok((g, fields, path))
}

// ------------------------------------------------------------ measurements

fn stats(run: &mut Run) -> Result<(), String> {
    let (r, ms) = run.run("STATS", &[])?;
    let mut o = Obj::new();
    for row in &r.rows {
        let (Some(Value::Text(k)), Some(v)) = (row.first(), row.get(1)) else {
            continue;
        };
        o = match v {
            Value::Int(i) => o.i(k, *i),
            Value::Text(s) => o.s(k, s),
            v => o.s(k, &v.to_string()),
        };
    }
    run.emit(
        "stats",
        Obj::new().i("ms", ms as i64).raw("stats", &o.done()),
    );
    Ok(())
}

/// Node ids of the cards in a `context.retrieve` text answer: lines that
/// begin with a handle and a colon (`n12:Label ...`).
fn card_ids(text: &str) -> BTreeSet<u64> {
    let mut out = BTreeSet::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix('n') else {
            continue;
        };
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() && rest[digits.len()..].starts_with(':') {
            if let Ok(id) = digits.parse() {
                out.insert(id);
            }
        }
    }
    out
}

fn pct(v: &mut [f64], p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[((v.len() - 1) as f64 * p).round() as usize]
}

#[derive(Default)]
struct Tally {
    n: usize,
    recall: f64,
    precision: f64,
    tokens: f64,
    shown: f64,
    ms: Vec<f64>,
}

/// What `context.retrieve` returns for each question, by kind and budget,
/// from the question's anchors (`seeds`) and from its words (`query`).
/// Recall: expected ids among the cards shown. Precision: expected ids
/// among the cards shown that are not anchors (0 when there are none).
fn retrieve(run: &mut Run) -> Result<(), String> {
    if run.g.extension_version("context").is_none() {
        run.run("CREATE EXTENSION context", &[])?;
    }
    let (r, ms) = run.run("CALL context.index()", &[])?;
    run.emit(
        "context.index",
        Obj::new()
            .i("ms", ms as i64)
            .s("message", r.message.as_deref().unwrap_or("")),
    );
    let mut kinds: Vec<String> = run.questions.iter().map(|q| q.kind.clone()).collect();
    kinds.sort();
    kinds.dedup();
    let questions = run.questions;
    for mode in ["seeds", "query"] {
        for budget in run.budgets.clone() {
            let mut tallies: Vec<(String, Tally)> = kinds
                .iter()
                .map(|k| (k.clone(), Tally::default()))
                .chain(std::iter::once(("all".to_string(), Tally::default())))
                .collect();
            for q in questions {
                if q.expected.is_empty() {
                    continue;
                }
                let b = ("b".to_string(), Value::Int(budget as i64));
                let (src, params) = if mode == "seeds" {
                    let seeds = q.anchors.iter().map(|&a| Value::Int(a as i64)).collect();
                    (
                        "CALL context.retrieve(seeds: $s, budget: $b)",
                        vec![("s".to_string(), Value::List(seeds)), b],
                    )
                } else {
                    (
                        "CALL context.retrieve(query: $q, budget: $b)",
                        vec![("q".to_string(), Value::Text(q.query.clone())), b],
                    )
                };
                let (r, ms) = run.run(src, &params)?;
                let row = r.rows.first();
                let text = match row.and_then(|row| row.first()) {
                    Some(Value::Text(t)) => t.clone(),
                    _ => String::new(),
                };
                let tokens = row
                    .and_then(|row| row.get(3))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0) as f64;
                let shown = card_ids(&text);
                let anchors: BTreeSet<u64> = q.anchors.iter().copied().collect();
                let hit = q.expected.iter().filter(|i| shown.contains(i)).count();
                let others = shown.iter().filter(|i| !anchors.contains(i)).count();
                let others_hit = q
                    .expected
                    .iter()
                    .filter(|i| shown.contains(i) && !anchors.contains(i))
                    .count();
                let recall = hit as f64 / q.expected.len() as f64;
                let precision = if others == 0 {
                    0.0
                } else {
                    others_hit as f64 / others as f64
                };
                if run.detail {
                    run.emit(
                        "retrieve.question",
                        Obj::new()
                            .s("mode", mode)
                            .u("budget", budget as u64)
                            .s("question", &q.id)
                            .s("kind", &q.kind)
                            .u("expected", q.expected.len() as u64)
                            .u("shown", shown.len() as u64)
                            .u("hit", hit as u64)
                            .i("tokens", tokens as i64)
                            .raw("ms", &format!("{ms:.3}")),
                    );
                }
                for (k, t) in tallies.iter_mut() {
                    if k == &q.kind || k == "all" {
                        t.n += 1;
                        t.recall += recall;
                        t.precision += precision;
                        t.tokens += tokens;
                        t.shown += shown.len() as f64;
                        t.ms.push(ms);
                    }
                }
            }
            for (k, mut t) in tallies {
                if t.n == 0 {
                    continue;
                }
                let n = t.n as f64;
                run.emit(
                    "retrieve",
                    Obj::new()
                        .s("mode", mode)
                        .u("budget", budget as u64)
                        .s("kind", &k)
                        .u("questions", t.n as u64)
                        .raw("recall", &format!("{:.3}", t.recall / n))
                        .raw("precision", &format!("{:.3}", t.precision / n))
                        .raw("tokens", &format!("{:.0}", t.tokens / n))
                        .raw("shown", &format!("{:.1}", t.shown / n))
                        .raw("ms_p50", &format!("{:.3}", pct(&mut t.ms, 0.5)))
                        .raw("ms_max", &format!("{:.3}", pct(&mut t.ms, 1.0))),
                );
            }
        }
    }
    Ok(())
}

fn algorithm(run: &mut Run, name: &str) -> Result<(), String> {
    let (r, ms) = run.run(&format!("CALL {name}(top: 10)"), &[])?;
    run.emit(
        name,
        Obj::new()
            .i("ms", ms as i64)
            .s("message", r.message.as_deref().unwrap_or("")),
    );
    Ok(())
}

fn pagerank(run: &mut Run) -> Result<(), String> {
    algorithm(run, "pagerank")
}

fn communities(run: &mut Run) -> Result<(), String> {
    algorithm(run, "communities")
}

/// Resident memory now and its peak since the last reset, in MiB; the
/// reset (Linux: `clear_refs` 5) makes the peak the peak of what follows.
fn rss_mb() -> (u64, u64) {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let field = |name: &str| {
        s.lines()
            .find(|l| l.starts_with(name))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse::<u64>().ok())
            .map(|kb| kb / 1024)
            .unwrap_or(0)
    };
    (field("VmRSS:"), field("VmHWM:"))
}

fn reset_peak() {
    let _ = std::fs::write("/proc/self/clear_refs", "5");
}

/// `check.run`: each database check and each data check on its own, timed,
/// with the memory it added (peak resident during the call less resident
/// before), and the data checks scored against what was planted; then the
/// database checks in slices of 100,000 records.
fn check(run: &mut Run) -> Result<(), String> {
    run.run("CREATE EXTENSION IF NOT EXISTS check", &[])?;
    // The generated graph has no property index; give the index checks two
    // to read, one of them over long text that is cut to fit its keys.
    let (_, ms) = run.run("INDEX ON :WorkElement(code)", &[])?;
    let (_, ms2) = run.run("INDEX ON :WorkInstruction(text)", &[])?;
    run.emit(
        "check.indexes",
        Obj::new()
            .i("ms", (ms + ms2) as i64)
            .s("indexes", ":WorkElement(code), :WorkInstruction(text)"),
    );
    let p = run.planted;
    let mut cases: Vec<(String, String)> = [
        "endpoints",
        "adjacency",
        "membership",
        "counters",
        "indexes",
        "derived",
    ]
    .iter()
    .map(|c| (c.to_string(), format!("checks: ['{c}']")))
    .collect();
    cases.push(("all".into(), String::new()));
    cases.push(("orphans".into(), "checks: ['orphans']".into()));
    cases.push(("duplicates".into(), "checks: ['duplicates']".into()));
    for (label, (keys, _)) in &p.duplicates {
        let keys: Vec<String> = keys.iter().map(|k| format!("'{k}'")).collect();
        cases.push((
            format!("duplicates:{label}"),
            format!(
                "checks: ['duplicates'], label: '{label}', keys: [{}]",
                keys.join(", ")
            ),
        ));
    }
    cases.push((
        "required".into(),
        "checks: ['required'], label: 'Station', type: 'HAS_SIDE', dir: 'out'".into(),
    ));
    for (name, args) in cases {
        let (before, _) = rss_mb();
        reset_peak();
        let (r, ms) = run.run(&format!("CALL check.run({args})"), &[])?;
        let (_, peak) = rss_mb();
        let mut records = 0u64;
        let mut problems = 0u64;
        for row in &r.rows {
            if row[1] == Value::from("summary") {
                if let Value::Text(d) = &row[4] {
                    let j = parse_json(d).map_err(|e| e.to_string())?;
                    records += j.get("records").and_then(|v| v.as_u64()).unwrap_or(0);
                    problems += j.get("problems").and_then(|v| v.as_u64()).unwrap_or(0);
                }
            }
        }
        let f = checks::found(&r);
        let mut o = Obj::new()
            .s("check", &name)
            .i("ms", ms as i64)
            .u("records", records)
            .u("problems", problems)
            .u("faults", f.faults as u64)
            .u("rss_before_mb", before)
            .u("rss_added_mb", peak.saturating_sub(before));
        let score = |o: Obj, s: Score| {
            o.u("planted", s.planted as u64)
                .u("found", s.found as u64)
                .u("hit", s.hit as u64)
                .b("exact", s.exact())
        };
        if name == "orphans" {
            o = score(o, Score::of(&p.orphans, &f.orphans));
        } else if name == "duplicates" {
            o = score(o, Score::of(&p.parallel, &f.parallel));
        } else if let Some(label) = name.strip_prefix("duplicates:") {
            o = score(o, Score::of(&p.duplicates[label].1, &f.duplicates));
            let look = p.lookalikes.get(label).cloned().unwrap_or_default();
            o = o.u(
                "lookalikes_reported",
                look.intersection(&f.duplicates).count() as u64,
            );
        }
        run.emit("check", o);
    }
    // The database checks again, in slices.
    let (before, _) = rss_mb();
    reset_peak();
    let t = Instant::now();
    let (mut calls, mut rows) = (0u64, 0u64);
    let mut after: Option<String> = None;
    loop {
        let src = match &after {
            Some(c) => format!("CALL check.run(limit: 100000, after: '{c}')"),
            None => "CALL check.run(limit: 100000)".into(),
        };
        let (r, _) = run.run(&src, &[])?;
        calls += 1;
        rows += r
            .rows
            .iter()
            .filter(|row| row[1] != Value::from("summary"))
            .count() as u64;
        after = r
            .rows
            .iter()
            .find(|row| row[2] == Value::from("partial"))
            .and_then(|row| match &row[3] {
                Value::Text(c) => Some(c.clone()),
                _ => None,
            });
        if after.is_none() {
            break;
        }
    }
    let (_, peak) = rss_mb();
    run.emit(
        "check",
        Obj::new()
            .s("check", "all, slices of 100000")
            .i("ms", (t.elapsed().as_secs_f64() * 1e3) as i64)
            .u("calls", calls)
            .u("rows", rows)
            .u("rss_added_mb", peak.saturating_sub(before)),
    );
    Ok(())
}

/// Run a statement and measure it: (result, ms, resident before, peak
/// added during it), in MiB.
fn measured(run: &mut Run, src: &str) -> Result<(QueryResult, f64, u64, u64), String> {
    let (before, _) = rss_mb();
    reset_peak();
    let (r, ms) = run.run(src, &[])?;
    let (_, peak) = rss_mb();
    Ok((r, ms, before, peak.saturating_sub(before)))
}

/// `structure`: station colours over the hierarchy and the catalogue,
/// depth by depth; at each depth up to the design depth, kept and read back
/// in slices and scored against the designs; a colouring until stable; classes by
/// neighbours of the catalogue labels scored against the planted
/// duplicates and look-alikes; and classes by the kept colouring.
fn structure(run: &mut Run) -> Result<(), String> {
    run.run("CREATE EXTENSION IF NOT EXISTS structure", &[])?;
    let types = shapes::types_arg(shapes::DESIGN_TYPES);
    let base = format!("types: {types}, dir: 'out', labels: ['Station']");
    // Colours per depth, all nodes and stations.
    let (r, ms, before, added) = measured(
        run,
        &format!(
            "CALL structure.colors(depth: {}, {base}, summary: true)",
            shapes::DESIGN_DEPTH + 1
        ),
    )?;
    let counts: Vec<String> = r
        .rows
        .iter()
        .map(|row| format!("[{},{},{}]", row[0], row[1], row[2]))
        .collect();
    run.emit(
        "structure.colors",
        Obj::new()
            .s("what", "colours per depth")
            .u("depth", shapes::DESIGN_DEPTH as u64 + 1)
            .i("ms", ms as i64)
            .u("rss_before_mb", before)
            .u("rss_added_mb", added)
            .raw("depths", &format!("[{}]", counts.join(","))),
    );
    // The design depth, kept, then read back a slice at a time and scored;
    // and the depths before it, scored the same way.
    for depth in 1..=shapes::DESIGN_DEPTH {
        let name = format!("depth{depth}");
        let (r, ms, before, added) = measured(
            run,
            &format!("CALL structure.colors(depth: {depth}, {base}, limit: 1, store: '{name}')"),
        )?;
        let mut c = std::collections::BTreeMap::new();
        let mut after = 0i64;
        let t = Instant::now();
        let mut slices = 0u64;
        loop {
            let src =
                format!("CALL structure.read(name: '{name}', fresh: 'require', after: {after})");
            let (r, _) = run.run(&src, &[])?;
            if r.rows.is_empty() {
                break;
            }
            slices += 1;
            after = r.rows.last().unwrap()[0].as_i64().unwrap_or(0);
            c.extend(shapes::colours(&r));
        }
        let read_ms = t.elapsed().as_secs_f64() * 1e3;
        let rec = shapes::recovery(&c, run.stations);
        let o = Obj::new()
            .s("what", "design recovery")
            .u("depth", depth as u64)
            .i("ms", ms as i64)
            .u("rss_before_mb", before)
            .u("rss_added_mb", added)
            .s("message", r.message.as_deref().unwrap_or(""))
            .u("stations", c.len() as u64)
            .u("station_colours", rec.colours as u64)
            .u("designs", rec.designs as u64)
            .u("designs_whole", rec.whole as u64)
            .u("designs_alone", rec.alone as u64)
            .u("deviated", rec.deviated as u64)
            .u("deviated_apart", rec.apart as u64)
            .b("exact", rec.exact())
            .s("kept", &name)
            .i("read_ms", read_ms as i64)
            .u("read_slices", slices);
        run.emit("structure.colors", o);
    }
    // Until nothing changes.
    let (r, ms, before, added) = measured(
        run,
        &format!("CALL structure.colors(depth: 'stable', {base}, summary: true)"),
    )?;
    run.emit(
        "structure.colors",
        Obj::new()
            .s("what", "stable")
            .i("ms", ms as i64)
            .u("rss_before_mb", before)
            .u("rss_added_mb", added)
            .u("depths", r.rows.len() as u64)
            .s("message", r.message.as_deref().unwrap_or("")),
    );
    // Classes by neighbours of the catalogue, against the truth.
    let p = run.planted;
    for (label, (keys, pairs)) in &p.duplicates {
        let keys: Vec<&str> = keys.iter().map(|k| k.as_str()).collect();
        let (types, dir) = shapes::duplicate_types(label);
        let args = format!(
            "by: 'neighbours', labels: ['{label}'], keys: {}, types: {}, dir: '{dir}'",
            shapes::types_arg(&keys),
            shapes::types_arg(types)
        );
        let (r, ms, before, added) = measured(run, &format!("CALL structure.classes({args})"))?;
        let found = shapes::class_pairs(&r);
        let planted = shapes::closure(pairs);
        let s = Score::of(&planted, &found);
        let look = p.lookalikes.get(label).cloned().unwrap_or_default();
        let (sizes, _) = run.run(
            &format!("CALL structure.classes({args}, min_size: 1, summary: true)"),
            &[],
        )?;
        let dist: Vec<String> = shapes::sizes(&sizes)
            .iter()
            .map(|(s, n)| format!("[{s},{n}]"))
            .collect();
        run.emit(
            "structure.classes",
            Obj::new()
                .s("by", "neighbours")
                .s("label", label)
                .i("ms", ms as i64)
                .u("rss_before_mb", before)
                .u("rss_added_mb", added)
                .u("classes", r.rows.len() as u64)
                .u("planted", s.planted as u64)
                .u("found", s.found as u64)
                .u("hit", s.hit as u64)
                .b("exact", s.exact())
                .u("lookalikes", look.len() as u64)
                .u(
                    "lookalikes_reported",
                    look.intersection(&found).count() as u64,
                )
                .raw("sizes", &format!("[{}]", dist.join(","))),
        );
    }
    // Classes of stations by the kept colouring: the designs.
    let (r, ms, before, added) = measured(
        run,
        &format!(
            "CALL structure.classes(by: 'colors', colors: 'depth{}', fresh: 'require', min_size: 1, summary: true)",
            shapes::DESIGN_DEPTH
        ),
    )?;
    let dist: Vec<String> = shapes::sizes(&r)
        .iter()
        .map(|(s, n)| format!("[{s},{n}]"))
        .collect();
    run.emit(
        "structure.classes",
        Obj::new()
            .s("by", "colors")
            .s("label", "Station")
            .i("ms", ms as i64)
            .u("rss_before_mb", before)
            .u("rss_added_mb", added)
            .raw("sizes", &format!("[{}]", dist.join(","))),
    );
    Ok(())
}

/// A statement with parameters, timed, with the memory it added.
fn measured_with(
    run: &mut Run,
    src: &str,
    params: &[(String, Value)],
) -> Result<(QueryResult, f64, u64, u64), String> {
    let (before, _) = rss_mb();
    reset_peak();
    let (r, ms) = run.run(src, params)?;
    let (_, peak) = rss_mb();
    Ok((r, ms, before, peak.saturating_sub(before)))
}

fn cell(r: &QueryResult, row: usize, name: &str) -> Value {
    let c = r.columns.iter().position(|c| c == name).unwrap_or(0);
    r.rows
        .get(row)
        .and_then(|x| x.get(c))
        .cloned()
        .unwrap_or(Value::Null)
}

fn num(v: &Value) -> i64 {
    v.as_i64().unwrap_or(0)
}

/// Every `(template, root)` that `templates(instances: '*')` lists, read in
/// slices of the row cap.
fn all_instances(
    run: &mut Run,
    args: &str,
) -> Result<(std::collections::BTreeMap<String, BTreeSet<u64>>, f64, u64), String> {
    let mut sets = std::collections::BTreeMap::new();
    let mut after = 0usize;
    let mut ms = 0.0;
    let mut calls = 0;
    loop {
        let (r, t) = run.run(
            &format!(
                "CALL structure.templates({args}, instances: '*', grouped: true, after: {after})"
            ),
            &[],
        )?;
        ms += t;
        calls += 1;
        if r.rows.is_empty() {
            return Ok((sets, ms, calls));
        }
        after += shapes::instance_sets(&r.rows, &mut sets);
    }
}

/// `templates`: station templates scored against the designs; every
/// repeated shape and the ones nested in what the plan keeps; the long
/// hierarchy path and the chains; the plan of the whole graph, kept, and
/// of one station and one line, alone and with the kept dictionary;
/// every instance of the kept dictionary expanded and compared with the
/// graph.
fn templates(run: &mut Run) -> Result<(), String> {
    run.run("CREATE EXTENSION IF NOT EXISTS structure", &[])?;
    let types = shapes::types_arg(shapes::TEMPLATE_TYPES);
    let hier = format!("types: {types}");
    // Station templates against the designs.
    let stations_args = format!("{hier}, labels: ['Station']");
    let (r, ms, before, added) = measured(
        run,
        &format!("CALL structure.templates({stations_args}, limit: 1)"),
    )?;
    let (sets, list_ms, calls) = all_instances(run, &stations_args)?;
    let rec = shapes::template_recovery(&sets, run.stations);
    run.emit(
        "structure.templates",
        Obj::new()
            .s("what", "design recovery")
            .i("ms", ms as i64)
            .u("rss_before_mb", before)
            .u("rss_added_mb", added)
            .s("message", r.message.as_deref().unwrap_or(""))
            .u("templates", rec.templates as u64)
            .u("designs", rec.designs as u64)
            .u("designs_eligible", rec.eligible as u64)
            .u("designs_recovered", rec.recovered as u64)
            .u("deviated", rec.deviated as u64)
            .u("deviated_in_design", rec.deviated_in_design as u64)
            .u("deviation_templates", rec.other_templates as u64)
            .b("exact", rec.exact())
            .i("instances_ms", list_ms as i64)
            .u("instances_calls", calls),
    );
    // Every repeated shape, by root label.
    let (r, ms, before, added) = measured(
        run,
        &format!("CALL structure.templates({hier}, limit: 10000)"),
    )?;
    let mut by_label: std::collections::BTreeMap<String, (u64, u64, u64)> = Default::default();
    for i in 0..r.rows.len() {
        let e = by_label.entry(cell(&r, i, "root").to_string()).or_default();
        e.0 += 1;
        e.1 += num(&cell(&r, i, "instances")) as u64;
        e.2 = e.2.max(num(&cell(&r, i, "nodes")) as u64);
    }
    let labels: Vec<String> = by_label
        .iter()
        .map(|(l, (t, n, m))| format!("[\"{l}\",{t},{n},{m}]"))
        .collect();
    run.emit(
        "structure.templates",
        Obj::new()
            .s("what", "all shapes")
            .i("ms", ms as i64)
            .u("rss_before_mb", before)
            .u("rss_added_mb", added)
            .u("templates", r.rows.len() as u64)
            .raw("by_root", &format!("[{}]", labels.join(",")))
            .s("message", r.message.as_deref().unwrap_or("")),
    );
    // Path patterns and chains.
    let (r, ms, before, added) = measured(run, &format!("CALL structure.paths({hier}, limit: 5)"))?;
    run.emit(
        "structure.paths",
        Obj::new()
            .s("what", "patterns")
            .i("ms", ms as i64)
            .u("rss_before_mb", before)
            .u("rss_added_mb", added)
            .s("top", &cell(&r, 0, "path").to_string())
            .u("top_hops", num(&cell(&r, 0, "hops")) as u64)
            .u("top_paths", num(&cell(&r, 0, "paths")) as u64)
            .b("top_maximal", cell(&r, 0, "maximal") == Value::Bool(true))
            .s("message", r.message.as_deref().unwrap_or("")),
    );
    let (r, ms, _, _) = measured(
        run,
        &format!("CALL structure.paths({hier}, kind: 'chains')"),
    )?;
    run.emit(
        "structure.paths",
        Obj::new()
            .s("what", "chains")
            .i("ms", ms as i64)
            .u("chains_first_slice", r.rows.len() as u64)
            .s("first", &cell(&r, 0, "path").to_string()),
    );
    // The whole graph, planned and kept.
    let (r, ms, before, added) = measured(
        run,
        &format!("CALL structure.plan({hier}, store: 'mfg', limit: 10000)"),
    )?;
    let chosen: Vec<usize> = (1..r.rows.len())
        .filter(|&i| cell(&r, i, "chosen") == Value::Bool(true))
        .collect();
    let kind = |i: usize| cell(&r, i, "kind").to_string();
    let t_chosen = chosen.iter().filter(|&&i| kind(i) == "template").count();
    let p_chosen = chosen.iter().filter(|&&i| kind(i) == "pattern").count();
    let nested = chosen
        .iter()
        .filter(|&&i| num(&cell(&r, i, "nested_in")) > 0)
        .count();
    let nested_uses: i64 = chosen
        .iter()
        .filter(|&&i| num(&cell(&r, i, "nested_in")) > 0)
        .map(|&i| num(&cell(&r, i, "uses")))
        .sum();
    let (kept, _) = run.run("CALL structure.dictionaries()", &[])?;
    let stored = num(&cell(&kept, 0, "stored_bytes"));
    run.emit(
        "structure.plan",
        Obj::new()
            .s("what", "whole graph")
            .i("kept_stored_bytes", stored)
            .i("ms", ms as i64)
            .u("rss_before_mb", before)
            .u("rss_added_mb", added)
            .i("plain_bytes", num(&cell(&r, 0, "plain_bytes")))
            .i("plain_tokens", num(&cell(&r, 0, "plain_tokens")))
            .i("compact_bytes", num(&cell(&r, 0, "use_bytes")))
            .i("compact_tokens", num(&cell(&r, 0, "use_tokens")))
            .i("dictionary_bytes", num(&cell(&r, 0, "define_bytes")))
            .i("dictionary_tokens", num(&cell(&r, 0, "define_tokens")))
            .i("saving_tokens", num(&cell(&r, 0, "saving_tokens")))
            .i("uses", num(&cell(&r, 0, "uses")))
            .u("templates_chosen", t_chosen as u64)
            .u("templates_nested", nested as u64)
            .i("nested_standalone_uses", nested_uses)
            .u("patterns_chosen", p_chosen as u64)
            .u("candidates", r.rows.len() as u64 - 1)
            .s("dictionary", &cell(&r, 0, "id").to_string()),
    );
    // One station and one line: alone, and with the kept dictionary.
    let station = run
        .stations
        .iter()
        .find(|s| !s.deviated)
        .map(|s| s.id)
        .ok_or("no station")?;
    let mut line = None;
    run.g
        .for_each_adj(station, glider::graph::Dir::In, None, |a| {
            line = Some(a.other);
        });
    let line = line.ok_or("a station with no line")?;
    let below = &shapes::TEMPLATE_TYPES[4..];
    let mut line_types = vec!["HAS_STATION"];
    line_types.extend_from_slice(below);
    // A few hundred nodes scattered over the graph: ids from a fixed
    // stream, spread over the whole id range.
    let top = run.g.node_ids().last().copied().unwrap_or(1);
    let mut z = 0x9e37_79b9_7f4a_7c15u64;
    let mut scattered: Vec<u64> = Vec::new();
    while scattered.len() < 300 {
        z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut x = z;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        let id = 1 + (x ^ (x >> 31)) % top;
        if run.g.node_shared(id).is_some() {
            scattered.push(id);
        }
    }
    for (what, nodes) in [
        ("one station", shapes::subtree(&run.g, station, below)),
        ("one line", shapes::subtree(&run.g, line, &line_types)),
        ("300 scattered nodes", scattered),
    ] {
        let ids = Value::List(nodes.iter().map(|&n| Value::Int(n as i64)).collect());
        let params = vec![("nodes".to_string(), ids)];
        let (alone, ms_alone, _, _) = measured_with(
            run,
            &format!("CALL structure.plan({hier}, nodes: $nodes, limit: 1)"),
            &params,
        )?;
        // With the kept dictionary, from the selection alone: five runs.
        let mut times = Vec::new();
        let (mut kept, mut added) = (None, 0);
        for _ in 0..5 {
            let (r, ms, _, add) = measured_with(
                run,
                "CALL structure.plan(dictionary: 'mfg', nodes: $nodes, text: 'compact', limit: 1)",
                &params,
            )?;
            times.push(ms);
            added = added.max(add);
            kept = Some(r);
        }
        let kept = kept.unwrap();
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        // The same selection found over the whole graph: the same text.
        let (whole, ms_whole, _, _) = measured_with(
            run,
            "CALL structure.plan(dictionary: 'mfg', nodes: $nodes, text: 'compact', limit: 1, find: 'graph')",
            &params,
        )?;
        let same = cell(&kept, 0, "text") == cell(&whole, 0, "text");
        run.emit(
            "structure.plan",
            Obj::new()
                .s("what", what)
                .u("nodes", nodes.len() as u64)
                .i("plain_bytes", num(&cell(&alone, 0, "plain_bytes")))
                .i("plain_tokens", num(&cell(&alone, 0, "plain_tokens")))
                .i("alone_bytes", num(&cell(&alone, 0, "use_bytes")))
                .i("alone_tokens", num(&cell(&alone, 0, "use_tokens")))
                .b(
                    "alone_chosen",
                    cell(&alone, 0, "chosen") == Value::Bool(true),
                )
                .i("kept_bytes", num(&cell(&kept, 0, "use_bytes")))
                .i("kept_tokens", num(&cell(&kept, 0, "use_tokens")))
                .i("kept_uses", num(&cell(&kept, 0, "uses")))
                .i("ms_alone", ms_alone as i64)
                .raw("ms_kept_min", &format!("{:.2}", times[0]))
                .raw("ms_kept_median", &format!("{:.2}", times[2]))
                .u("kept_rss_added_mb", added)
                .i("ms_whole_graph_path", ms_whole as i64)
                .b("same_text_as_whole_graph_path", same),
        );
    }
    // Every instance of the kept dictionary, expanded and compared.
    let (sets, list_ms, calls) = all_instances(run, "dictionary: 'mfg'")?;
    let (before, _) = rss_mb();
    reset_peak();
    let t = Instant::now();
    let (mut roots, mut exact, mut expand_calls) = (0usize, 0usize, 0u64);
    for (id, members) in &sets {
        let members: Vec<u64> = members.iter().copied().collect();
        for chunk in members.chunks(1000) {
            let list = Value::List(chunk.iter().map(|&n| Value::Int(n as i64)).collect());
            let (r, _) = run.run(
                &format!("CALL structure.expand(of: '{id}', root: $roots, dictionary: 'mfg')"),
                &[("roots".to_string(), list)],
            )?;
            expand_calls += 1;
            let (n, x) = shapes::expansion_exact(&run.g, &r);
            roots += n;
            exact += x;
        }
    }
    let ms = t.elapsed().as_secs_f64() * 1e3;
    let (_, peak) = rss_mb();
    run.emit(
        "structure.expand",
        Obj::new()
            .s("what", "every instance of the kept dictionary")
            .u("templates", sets.len() as u64)
            .u("instances", roots as u64)
            .u("exact", exact as u64)
            .b("all_exact", roots == exact)
            .i("ms", ms as i64)
            .u("calls", expand_calls)
            .u("rss_before_mb", before)
            .u("rss_added_mb", peak.saturating_sub(before))
            .i("list_ms", list_ms as i64)
            .u("list_calls", calls),
    );
    Ok(())
}

// -------------------------------------------------------------------- main

/// Writes to time with and without the journal: node property sets, edge
/// adds, edge deletes, committed every `COMMIT_EVERY`; and `SINGLE` of
/// each, one transaction a write.
const WRITES: u64 = 100_000;
const COMMIT_EVERY: u64 = 1_000;
const SINGLE: u64 = 10_000;

/// One timed pass of `n` writes of one kind; returns writes a second and
/// log bytes a write. `round` makes every value new, so each write changes
/// something.
fn write_pass(
    g: &mut Graph,
    kind: &str,
    n: u64,
    every: u64,
    round: u64,
    edges: &mut Vec<u64>,
) -> Result<(f64, f64), String> {
    let nodes = g.node_count() as u64;
    let rev = g.revision();
    let t = Instant::now();
    g.autocommit = false;
    let mut x = 0x9e37_79b9_7f4a_7c15u64 ^ round;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        1 + x % nodes
    };
    for i in 0..n {
        let r = match kind {
            "node set" => g.set_node_prop(1 + i % nodes, "cx", Value::Int((round * n + i) as i64)),
            "edge add" => g
                .add_edge(next(), next(), "CHANGED", vec![])
                .map(|e| edges.push(e)),
            _ => g.delete_edge(edges[i as usize]).map(|_| ()),
        };
        r.map_err(|e| format!("{kind}: {e}"))?;
        if (i + 1) % every == 0 {
            g.commit().map_err(|e| e.to_string())?;
        }
    }
    g.commit().map_err(|e| e.to_string())?;
    g.autocommit = true;
    if kind == "edge delete" {
        edges.clear();
    }
    let s = t.elapsed().as_secs_f64();
    Ok((n as f64 / s, (g.revision() - rev) as f64 / n as f64))
}

/// `changes`: node and edge write throughput without and with the journal,
/// alternated (two rounds each), the log bytes a write and the bytes an
/// entry; then `since` over the whole journal in slices, `since` near its
/// end, and the questions other extensions ask.
fn changes(run: &mut Run) -> Result<(), String> {
    let n = WRITES.min(run.g.node_count() as u64);
    let mut edges = Vec::with_capacity(n as usize);
    let mut round = 0u64;
    for journal in [false, true, false, true] {
        if journal {
            run.run("CREATE EXTENSION changes", &[])?;
            run.run(&format!("CALL changes.cap(entries: {})", 10 * n), &[])?;
        }
        let from = run.g.revision();
        for (every, count) in [(COMMIT_EVERY, n), (1, SINGLE.min(n))] {
            for kind in ["node set", "edge add", "edge delete"] {
                round += 1;
                let (rate, log) = write_pass(&mut run.g, kind, count, every, round, &mut edges)?;
                run.emit(
                    "changes.write",
                    Obj::new()
                        .s("write", kind)
                        .b("journal", journal)
                        .u("round", round)
                        .u("writes", count)
                        .u("per_commit", every)
                        .u("per_s", rate as u64)
                        .raw("log_bytes_per_write", &format!("{log:.1}")),
                );
            }
        }
        if !journal {
            continue;
        }
        let (r, _) = run.run("CALL changes.status()", &[])?;
        let entries = r.rows[0][2].as_i64().unwrap_or(0) as u64;
        let bytes = r.rows[0][3].as_i64().unwrap_or(0) as u64;
        // since over everything, in slices of 10,000, by statement.
        let t = Instant::now();
        let (mut rows, mut calls) = (0u64, 0u64);
        let mut after = String::new();
        loop {
            let (r, _) = run.run(&format!("CALL changes.since(revision: {from}{after})"), &[])?;
            calls += 1;
            rows += r.rows.len() as u64;
            match r
                .message
                .as_deref()
                .and_then(|m| m.split("after: '").nth(1))
            {
                Some(c) => after = format!(", after: '{}'", c.trim_end_matches('\'')),
                None => break,
            }
        }
        let all_ms = t.elapsed().as_secs_f64() * 1e3;
        // since near the end: the last commit's changes.
        let last = run.g.revision();
        run.g
            .set_node_prop(1, "cx", Value::Int(-1))
            .map_err(|e| e.to_string())?;
        let (r, tail_ms) = run.run(&format!("CALL changes.since(revision: {last})"), &[])?;
        // The Rust questions: 1,000 ids, and whether anything changed.
        let ids: Vec<u64> = (1..=1_000).collect();
        let t = Instant::now();
        let hit =
            glider::ext::changes::changed(&run.g, from, glider::ext::changes::Kind::Node, &ids)
                .map(|v| v.iter().filter(|c| **c).count())
                .unwrap_or(0);
        let changed_us = t.elapsed().as_secs_f64() * 1e6;
        let t = Instant::now();
        let any = glider::ext::changes::changed_any(&run.g, last, glider::ext::changes::Kind::Edge);
        let any_us = t.elapsed().as_secs_f64() * 1e6;
        run.emit(
            "changes.read",
            Obj::new()
                .u("entries", entries)
                .u("bytes", bytes)
                .raw(
                    "bytes_per_entry",
                    &format!("{:.1}", bytes as f64 / entries.max(1) as f64),
                )
                .u("since_rows", rows)
                .u("since_calls", calls)
                .raw("since_all_ms", &format!("{all_ms:.1}"))
                .u("since_tail_rows", r.rows.len() as u64)
                .raw("since_tail_ms", &format!("{tail_ms:.2}"))
                .u("changed_ids", ids.len() as u64)
                .u("changed_hit", hit as u64)
                .raw("changed_us", &format!("{changed_us:.0}"))
                .b("changed_any_edge", any == Some(true))
                .raw("changed_any_us", &format!("{any_us:.1}")),
        );
        run.run("DROP EXTENSION changes", &[])?;
    }
    // At a small cap the journal sweeps all the time: node sets over every
    // node in 1,000-write transactions, then single writes, timing the
    // slowest one and the log bytes of the largest.
    run.run("CREATE EXTENSION changes", &[])?;
    let cap = (n / 5).max(1_000);
    run.run(&format!("CALL changes.cap(entries: {cap})"), &[])?;
    round += 1;
    let (rate, log) = write_pass(&mut run.g, "node set", n, COMMIT_EVERY, round, &mut edges)?;
    let (mut slowest, mut biggest) = (0f64, 0u64);
    let floor0 = glider::ext::changes::oldest(&run.g)
        .map(|f| f.0)
        .unwrap_or(0);
    let nodes = run.g.node_count() as u64;
    let t0 = Instant::now();
    for i in 0..SINGLE.min(n) {
        let before = run.g.log_end();
        let t = Instant::now();
        run.g
            .set_node_prop(1 + (i * 7919) % nodes, "cy", Value::Int(i as i64))
            .map_err(|e| e.to_string())?;
        slowest = slowest.max(t.elapsed().as_secs_f64() * 1e6);
        biggest = biggest.max(run.g.log_end() - before);
    }
    let single = SINGLE.min(n) as f64 / t0.elapsed().as_secs_f64();
    let s = glider::ext::changes::status(&run.g).ok_or("no journal")?;
    run.emit(
        "changes.cap",
        Obj::new()
            .u("cap", cap)
            .u("writes", n)
            .u("per_s", rate as u64)
            .raw("log_bytes_per_write", &format!("{log:.1}"))
            .u("single_per_s", single as u64)
            .raw("single_slowest_us", &format!("{slowest:.0}"))
            .u("single_biggest_log_bytes", biggest)
            .u("entries", s.entries)
            .b("floor_rose", s.floor > floor0),
    );
    run.run("DROP EXTENSION changes", &[])?;
    Ok(())
}

/// Seeded synthetic vector elements in [-1, 1).
struct Floats(u64);

impl Floats {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 52) as f64 - 1.0
    }
    fn vector(&mut self, dims: usize) -> Vec<f64> {
        (0..dims).map(|_| self.next()).collect()
    }
}

fn float_list(v: &[f64]) -> Value {
    Value::List(v.iter().map(|x| Value::Float(*x)).collect())
}

fn space_field(run: &mut Run, name: &str, col: &str) -> Result<i64, String> {
    let (r, _) = run.run("CALL vector.spaces()", &[])?;
    let at = r
        .columns
        .iter()
        .position(|c| c == col)
        .ok_or("no such column")?;
    r.rows
        .iter()
        .find(|row| row[0] == Value::from(name))
        .and_then(|row| row[at].as_i64())
        .ok_or_else(|| format!("no space {name}"))
}

/// Vectors per `vector.put` call in the measurement.
const PUT_BATCH: usize = 1_000;
/// Nodes given the same vectors as list properties, for the comparison.
const LIST_NODES: usize = 10_000;
/// Nodes changed before `vector.stale` is measured.
const STALE_CHANGES: usize = 100;

/// `vector`: for each of `--dims`, one vector for every node of the graph
/// (seeded synthetic values), with the change journal installed:
///
/// - `vector.bytes`: what the same vectors cost as list properties on the
///   first 10,000 nodes (log bytes and growth of the database), set in
///   1,000-node transactions and removed again before the space is made;
/// - `vector.put`: put through statements, 1,000 vectors a call with a
///   source hash each: `per_s`, log bytes, the space's bytes and the
///   database's growth, per vector and per dimension;
/// - `vector.search`: exact search from seeded queries, top 10, over every
///   vector and over the `WorkInstruction` nodes: latency (`ms_p50`,
///   `ms_max`), vectors scored a second, memory added during the call; and
///   the scan alone through the Rust API (no staleness tally);
/// - `vector.stale`: after changing 100 nodes, every stale row in slices
///   of 1,000: time, rows and calls;
///
/// then drops the space.
fn vector(run: &mut Run) -> Result<(), String> {
    use glider::ext::vector as vx;
    run.run("CREATE EXTENSION IF NOT EXISTS changes", &[])?;
    run.run("CREATE EXTENSION IF NOT EXISTS vector", &[])?;
    let ids = run.g.node_ids();
    let n = ids.len();
    let dims_list = run.dims.clone();
    for dims in dims_list {
        let mut rng = Floats(0x9e37_79b9_7f4a_7c15 ^ dims as u64);

        // The same vectors as list properties, on a sample of nodes.
        let k = LIST_NODES.min(n);
        let (rev0, len0) = (run.g.revision(), run.g.file_len());
        let t = Instant::now();
        for chunk in ids[..k].chunks(PUT_BATCH) {
            run.g.begin().map_err(|e| e.to_string())?;
            for &id in chunk {
                let v = rng.vector(dims);
                run.g
                    .set_node_prop(id, "embedding", float_list(&v))
                    .map_err(|e| e.to_string())?;
            }
            run.g.commit().map_err(|e| e.to_string())?;
        }
        let list_ms = t.elapsed().as_secs_f64() * 1e3;
        let list_log = (run.g.revision() - rev0) as f64 / k as f64;
        let list_grow = run.g.file_len().saturating_sub(len0) as f64 / k as f64;
        for chunk in ids[..k].chunks(PUT_BATCH) {
            run.g.begin().map_err(|e| e.to_string())?;
            for &id in chunk {
                run.g
                    .unset_node_prop(id, "embedding")
                    .map_err(|e| e.to_string())?;
            }
            run.g.commit().map_err(|e| e.to_string())?;
        }

        // A space over every node, put in batches through statements.
        let name = format!("bench{dims}");
        run.run(
            &format!(
                "CALL vector.create(space: '{name}', dims: {dims}, metric: 'cosine', labels: ['WorkInstruction'], model: 'synthetic', model_version: '1')"
            ),
            &[],
        )?;
        let (rev0, len0) = (run.g.revision(), run.g.file_len());
        let mut rng = Floats(0x9e37_79b9_7f4a_7c15 ^ dims as u64);
        let mut put_ms = 0.0;
        let src = format!("CALL vector.put(space: '{name}', ids: $ids, vectors: $vs, hashes: $hs)");
        for chunk in ids.chunks(PUT_BATCH) {
            let params = vec![
                (
                    "ids".to_string(),
                    Value::List(chunk.iter().map(|&id| Value::Int(id as i64)).collect()),
                ),
                (
                    "vs".to_string(),
                    Value::List(
                        chunk
                            .iter()
                            .map(|_| float_list(&rng.vector(dims)))
                            .collect(),
                    ),
                ),
                (
                    "hs".to_string(),
                    Value::List(
                        chunk
                            .iter()
                            .map(|id| Value::Text(format!("{id:016x}")))
                            .collect(),
                    ),
                ),
            ];
            let (_, ms) = run.run(&src, &params)?;
            put_ms += ms;
        }
        if run.tier == "file" {
            run.g.checkpoint().map_err(|e| e.to_string())?;
        }
        let log = (run.g.revision() - rev0) as f64 / n as f64;
        let grow = run.g.file_len().saturating_sub(len0) as f64 / n as f64;
        let bytes = space_field(run, &name, "bytes")? as f64 / n as f64;
        run.emit(
            "vector.bytes",
            Obj::new()
                .u("dims", dims as u64)
                .u("list_nodes", k as u64)
                .raw("list_log_per_vector", &format!("{list_log:.1}"))
                .raw("list_db_growth_per_vector", &format!("{list_grow:.1}"))
                .raw("list_per_s", &format!("{:.0}", k as f64 / list_ms * 1e3))
                .raw("space_bytes_per_vector", &format!("{bytes:.1}"))
                .raw(
                    "space_bytes_per_dim",
                    &format!("{:.3}", bytes / dims as f64),
                )
                .raw("put_log_per_vector", &format!("{log:.1}"))
                .raw("put_db_growth_per_vector", &format!("{grow:.1}")),
        );
        run.emit(
            "vector.put",
            Obj::new()
                .u("dims", dims as u64)
                .u("vectors", n as u64)
                .u("per_call", PUT_BATCH as u64)
                .i("ms", put_ms as i64)
                .raw("per_s", &format!("{:.0}", n as f64 / put_ms * 1e3)),
        );

        // Searches: every vector, then one label.
        let queries = if n > 500_000 { 5 } else { 20 };
        let space = vx::space(&run.g, &name).ok_or("space")?;
        // `vector.complete` counts the space and records it complete; after
        // it, a search reports that from one record.
        let (r, establish_ms) = run.run(&format!("CALL vector.complete(space: '{name}')"), &[])?;
        if r.rows.first().and_then(|row| row.get(1)) != Some(&Value::Bool(true)) {
            return Err(format!("the space should be complete: {:?}", r.message));
        }
        for labels in [None, Some("WorkInstruction")] {
            let mut counted = Vec::new();
            let mut required = Vec::new();
            let mut times = Vec::new();
            let mut scan = Vec::new();
            let mut scored = 0u64;
            let (before, _) = rss_mb();
            reset_peak();
            for _ in 0..queries {
                let qv = rng.vector(dims);
                let src = match labels {
                    None => format!("CALL vector.search(space: '{name}', vector: $q, top: 10)"),
                    Some(l) => format!(
                        "CALL vector.search(space: '{name}', vector: $q, top: 10, labels: ['{l}'])"
                    ),
                };
                let qp = [("q".to_string(), float_list(&qv))];
                let (r, ms) = run.run(&src, &qp)?;
                if r.rows.len() != 10 {
                    return Err(format!("search gave {} rows", r.rows.len()));
                }
                let msg = r.message.unwrap_or_default();
                if !msg.contains("space current: yes") {
                    return Err(format!("the space should be current: {msg}"));
                }
                times.push(ms);
                let with = |extra: &str| src.replace("top: 10", &format!("top: 10, {extra}"));
                let (_, ms) = run.run(&with("counts: true"), &qp)?;
                counted.push(ms);
                let (_, ms) = run.run(&with("fresh: 'require'"), &qp)?;
                required.push(ms);
                let opts = vx::Search {
                    top: 10,
                    labels: labels.map(|l| vec![l.to_string()]).unwrap_or_default(),
                    ..Default::default()
                };
                let pq = vx::prepare(&space, &qv).map_err(|e| e.to_string())?;
                let t = Instant::now();
                let f = vx::search(&run.g, &space, &pq, &opts).map_err(|e| e.to_string())?;
                scan.push(t.elapsed().as_secs_f64() * 1e3);
                scored = f.scored;
            }
            let (_, peak) = rss_mb();
            let p50 = pct(&mut times, 0.5);
            let scan50 = pct(&mut scan, 0.5);
            let counted50 = pct(&mut counted, 0.5);
            let required50 = pct(&mut required, 0.5);
            let max = times.iter().cloned().fold(0.0, f64::max);
            run.emit(
                "vector.search",
                Obj::new()
                    .u("dims", dims as u64)
                    .s("candidates", labels.unwrap_or("all"))
                    .u("scored", scored)
                    .u("queries", queries as u64)
                    .raw("ms_p50", &format!("{p50:.1}"))
                    .raw("ms_max", &format!("{max:.1}"))
                    .raw("scan_ms_p50", &format!("{scan50:.1}"))
                    .raw("counts_ms_p50", &format!("{counted50:.1}"))
                    .raw("require_ms_p50", &format!("{required50:.1}"))
                    .raw("establish_ms", &format!("{establish_ms:.1}"))
                    .raw("scored_per_s", &format!("{:.0}", scored as f64 / p50 * 1e3))
                    .raw(
                        "scan_scored_per_s",
                        &format!("{:.0}", scored as f64 / scan50 * 1e3),
                    )
                    .u("rss_before_mb", before)
                    .u("rss_added_mb", peak.saturating_sub(before)),
            );
        }

        // A small change, then every stale row in slices.
        let step = (n / STALE_CHANGES).max(1);
        for i in 0..STALE_CHANGES.min(n) {
            run.g
                .set_node_prop(ids[i * step], "touched", Value::Int(dims as i64))
                .map_err(|e| e.to_string())?;
        }
        // A search after a write says the space is undetermined, at a constant cost.
        let qv = rng.vector(dims);
        let (r, changed_ms) = run.run(
            &format!("CALL vector.search(space: '{name}', vector: $q, top: 10)"),
            &[("q".to_string(), float_list(&qv))],
        )?;
        let msg = r.message.unwrap_or_default();
        if !msg.contains("space current: undetermined") {
            return Err(format!(
                "the space should be undetermined after a write: {msg}"
            ));
        }
        let t = Instant::now();
        let mut after: Option<String> = None;
        let (mut rows, mut calls) = (0usize, 0usize);
        loop {
            calls += 1;
            let src = match &after {
                None => format!("CALL vector.stale(space: '{name}', limit: 1000)"),
                Some(a) => format!("CALL vector.stale(space: '{name}', limit: 1000, after: '{a}')"),
            };
            let (r, _) = run.run(&src, &[])?;
            rows += r.rows.len();
            let msg = r.message.unwrap_or_default();
            match msg.split("after: \"").nth(1) {
                Some(rest) => after = Some(rest.split('"').next().unwrap_or("").to_string()),
                None => break,
            }
        }
        let stale_ms = t.elapsed().as_secs_f64() * 1e3;
        run.emit(
            "vector.stale",
            Obj::new()
                .u("dims", dims as u64)
                .u("vectors", n as u64)
                .u("changed", STALE_CHANGES.min(n) as u64)
                .u("rows", rows as u64)
                .u("calls", calls as u64)
                .i("ms", stale_ms as i64)
                .raw("search_after_change_ms", &format!("{changed_ms:.1}")),
        );
        let (_, ms) = run.run(&format!("CALL vector.drop(space: '{name}')"), &[])?;
        run.emit(
            "vector.drop",
            Obj::new().u("dims", dims as u64).i("ms", ms as i64),
        );
        if run.tier == "file" {
            run.g.checkpoint().map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Dimensions of the stand-in text vectors, and of the structural ones.
const EMBED_TEXT_DIMS: usize = 128;
const EMBED_DIMS: usize = 64;
/// Nodes and edges changed before the spaces are brought up to date.
const EMBED_CHANGES: usize = 100;
/// Stations whose nearest neighbours are scored, at most.
const ALIKE_SAMPLE: usize = 1_000;
/// Stations and lines a pooled vector is looked for from, at most.
const POOL_PROBES: usize = 100;
/// The hierarchy under a station or a line, with the local instructions.
const UNDER: &[&str] = &[
    "HAS_STATION",
    "HAS_SIDE",
    "HAS_LOCATION",
    "HAS_ELEMENT",
    "HAS_INSTRUCTION",
];

/// Dimensions of the `embed.wl` spaces.
const WL_DIMS: usize = 1024;

/// What an `embed` call carried to its end cost.
struct Cost {
    r: QueryResult,
    ms: f64,
    calls: u64,
    rss_before: u64,
    rss_added: u64,
    /// The revision moved: log bytes, which is also what a replica is sent.
    log: u64,
    /// The database's bytes before and after (the file tier checkpointed
    /// both times, so the log is folded in).
    db_before: u64,
    db_after: u64,
    /// The largest the run's working directory was between two calls.
    scratch_peak: u64,
}

fn dir_bytes(p: &Path) -> u64 {
    let mut n = 0;
    let mut stack = vec![p.to_path_buf()];
    while let Some(d) = stack.pop() {
        if let Ok(rd) = std::fs::read_dir(&d) {
            for e in rd.flatten() {
                match e.metadata() {
                    Ok(m) if m.is_dir() => stack.push(e.path()),
                    // Bytes actually held: the row files are sparse.
                    Ok(m) => n += disk_bytes(&m),
                    Err(_) => {}
                }
            }
        }
    }
    n
}

#[cfg(unix)]
fn disk_bytes(m: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    m.blocks() * 512
}

#[cfg(not(unix))]
fn disk_bytes(m: &std::fs::Metadata) -> u64 {
    m.len()
}

fn scratch_dir(g: &Graph) -> PathBuf {
    if g.path().is_some() {
        g.temp_dir().join("embed")
    } else {
        std::env::temp_dir().join(format!("glider-embed-{}", std::process::id()))
    }
}

/// An `embed` call repeated until it is done.
fn embed_call(run: &mut Run, src: &str) -> Result<Cost, String> {
    if run.tier == "file" {
        run.g.checkpoint().map_err(|e| e.to_string())?;
    }
    let db_before = run.g.file_len();
    let (rss_before, _) = rss_mb();
    reset_peak();
    let rev = run.g.revision();
    let t = Instant::now();
    let mut calls = 0;
    let mut scratch_peak = 0;
    let mut call = src.to_string();
    let r = loop {
        // The end row says where the run stopped: read it, not the rows
        // `Run::run` keeps.
        let r = query::execute(&mut run.g, &call).map_err(|e| format!("{call}: {e}"))?;
        calls += 1;
        let (_, end) = glider::ext::slices::split(&r)
            .ok_or_else(|| format!("{call}: no end row in {:?}: {:?}", r.columns, r.rows))?;
        if end.complete_() {
            break r;
        }
        let Some(Value::Text(next)) = end.next else {
            return Err(format!("{src}: {:?}", r.message));
        };
        scratch_peak = scratch_peak.max(dir_bytes(&scratch_dir(&run.g)));
        call = format!("{}, after: '{next}')", src.trim_end_matches(')'));
    };
    let ms = t.elapsed().as_secs_f64() * 1e3;
    let (_, peak) = rss_mb();
    let log = run.g.revision() - rev;
    if run.tier == "file" {
        run.g.checkpoint().map_err(|e| e.to_string())?;
    }
    Ok(Cost {
        r,
        ms,
        calls,
        rss_before,
        rss_added: peak.saturating_sub(rss_before),
        log,
        db_before,
        db_after: run.g.file_len(),
        scratch_peak,
    })
}

fn embed_vectors(g: &Graph, name: &str) -> std::collections::BTreeMap<Vec<u8>, Vec<u32>> {
    use glider::ext::vector as vx;
    let s = vx::space(g, name).unwrap();
    let mut out = std::collections::BTreeMap::new();
    let mut after: Option<Vec<u8>> = None;
    loop {
        let batch = vx::metas_after(g, &s, after.as_deref(), 10_000);
        if batch.is_empty() {
            break;
        }
        for (t, _) in batch {
            let (v, _) = vx::get(g, &s, &vx::Target::from_bytes(s.of, &t).unwrap()).unwrap();
            out.insert(t.clone(), v.iter().map(|x| x.to_bits()).collect());
            after = Some(t);
        }
    }
    out
}

/// The best `top` of a space for a query, as targets.
fn nearest(
    g: &Graph,
    name: &str,
    q: &[f64],
    top: usize,
    labels: &[&str],
    exclude: Option<u64>,
) -> Result<Vec<glider::ext::vector::Target>, String> {
    use glider::ext::vector as vx;
    let s = vx::space(g, name).ok_or("no space")?;
    let q = vx::prepare(&s, q).map_err(|e| e.to_string())?;
    let found = vx::search(
        g,
        &s,
        &q,
        &vx::Search {
            top,
            labels: labels.iter().map(|l| l.to_string()).collect(),
            min_score: None,
            exclude: exclude.map(vx::Target::Id),
        },
    )
    .map_err(|e| e.to_string())?;
    Ok(found.rows.into_iter().map(|(t, _)| t).collect())
}

fn target_id(t: &glider::ext::vector::Target) -> u64 {
    match t {
        glider::ext::vector::Target::Id(i) => *i,
        glider::ext::vector::Target::Key(k) => k
            .rsplit(':')
            .next()
            .and_then(|x| x.parse().ok())
            .unwrap_or(0),
    }
}

/// Bring every space up to date and say what it cost against its full run,
/// and (to 150,000 nodes) whether it is a full run's bytes.
fn embed_updates(
    run: &mut Run,
    calls: &[(&str, &str, String)],
    full_ms: &std::collections::BTreeMap<String, f64>,
    round: &str,
    n: usize,
) -> Result<(), String> {
    for (proc_, space, call) in calls {
        let up = format!("{}, update: true)", call.trim_end_matches(')'));
        let c = embed_call(run, &up)?;
        let r = &c.r;
        let mut o = Obj::new()
            .s("round", round)
            .s("procedure", proc_)
            .s("space", space)
            .s("mode", &cell(r, 0, "mode").to_string())
            .i("ms", c.ms as i64)
            .i("full_ms", full_ms[*space] as i64)
            .u("calls", c.calls)
            .u("rss_before_mb", c.rss_before)
            .u("rss_added_mb", c.rss_added)
            .u("log_bytes", c.log)
            .u("db_bytes_before", c.db_before)
            .u("db_bytes_after", c.db_after)
            .i("affected", num(&cell(r, 0, "affected")))
            .i("recomputed", num(&cell(r, 0, "recomputed")))
            .i("written", num(&cell(r, 0, "written")))
            .i("removed", num(&cell(r, 0, "removed")));
        if n <= 150_000 {
            let reference = call.replacen(&format!("space: '{space}'"), "space: 'reference'", 1);
            embed_call(run, &reference)?;
            let exact = embed_vectors(&run.g, space) == embed_vectors(&run.g, "reference");
            run.run("CALL vector.drop(space: 'reference')", &[])?;
            o = o.b("exact", exact);
        }
        run.emit("embed.update", o);
    }
    Ok(())
}

/// `embed.sets`: lines and shops built alike. In the truth a line is the
/// multiset of its stations' designs, and a shop the multiset of its
/// lines' stations' designs (deviations aside); no two are equal at these
/// sizes, so "built alike" is graded: the truth similarity of two is the
/// overlap of their multisets (the sum over designs of the smaller count)
/// over the larger size. For each line (shop): whether the nearest other
/// line (shop) by vector is one of the most similar in the truth
/// (`p_at_1`), and the similarity of the nearest over the best there is
/// (`sim_ratio`, 1 when the nearest is as alike as any); by `embed.wl`
/// (`line_w`, `shop_w`) and by the label-start projection (`shape_l`),
/// and by chance (`chance_p_at_1`: the share of others that are most
/// similar, averaged). Exact classes (equal colours at the target's depth)
/// put every line and shop alone, so they say nothing here.
fn embed_sets(run: &mut Run) -> Result<(), String> {
    use glider::ext::vector as vx;
    use std::collections::BTreeMap;
    type Comp = BTreeMap<u64, u64>;
    let mut line_comp: BTreeMap<u64, Comp> = BTreeMap::new();
    for s in run.stations {
        *line_comp
            .entry(s.line)
            .or_default()
            .entry(s.design)
            .or_default() += 1;
    }
    let has_line = run.g.strings.lookup("HAS_LINE");
    let mut shop_comp: BTreeMap<u64, Comp> = BTreeMap::new();
    for (&l, c) in &line_comp {
        let mut shop = None;
        run.g
            .for_each_adj(l, glider::Dir::In, has_line, |a| shop = Some(a.other));
        if let Some(sh) = shop {
            let e = shop_comp.entry(sh).or_default();
            for (d, n) in c {
                *e.entry(*d).or_default() += n;
            }
        }
    }
    fn sim(a: &Comp, b: &Comp) -> f64 {
        let size = |c: &Comp| c.values().sum::<u64>();
        let over: u64 = a
            .iter()
            .map(|(d, n)| (*n).min(b.get(d).copied().unwrap_or(0)))
            .sum();
        over as f64 / size(a).max(size(b)).max(1) as f64
    }
    for (what, label, wl_space, comp) in [
        ("line", "Line", "line_w", &line_comp),
        ("shop", "Shop", "shop_w", &shop_comp),
    ] {
        if comp.len() < 2 {
            continue;
        }
        let ids: Vec<u64> = comp.keys().copied().collect();
        // Per target: the best similarity to another, and those reaching it.
        let mut best: BTreeMap<u64, (f64, Vec<u64>)> = BTreeMap::new();
        let mut chance = 0.0f64;
        for &a in &ids {
            let mut b = (-1.0f64, Vec::new());
            for &o in &ids {
                if o == a {
                    continue;
                }
                let x = sim(&comp[&a], &comp[&o]);
                if x > b.0 + 1e-12 {
                    b = (x, vec![o]);
                } else if (x - b.0).abs() <= 1e-12 {
                    b.1.push(o);
                }
            }
            chance += b.1.len() as f64 / (ids.len() - 1) as f64;
            best.insert(a, b);
        }
        for space in [wl_space, "shape_l"] {
            let s = vx::space(&run.g, space).ok_or("no space")?;
            let (mut p1, mut ratio) = (0.0f64, 0.0f64);
            for &id in &ids {
                let qv: Vec<f64> = vx::get(&run.g, &s, &vx::Target::Id(id))
                    .ok_or("a target without a vector")?
                    .0
                    .iter()
                    .map(|x| *x as f64)
                    .collect();
                let near = nearest(&run.g, space, &qv, 1, &[label], Some(id))?;
                let Some(n) = near.first().map(target_id) else {
                    continue;
                };
                let (b, top) = &best[&id];
                if top.contains(&n) {
                    p1 += 1.0;
                }
                ratio += if *b > 0.0 {
                    sim(&comp[&id], &comp[&n]) / b
                } else {
                    1.0
                };
            }
            let m = ids.len() as f64;
            run.emit(
                "embed.sets",
                Obj::new()
                    .s("of", what)
                    .s("space", space)
                    .u("targets", ids.len() as u64)
                    .raw("p_at_1", &format!("{:.3}", p1 / m))
                    .raw("sim_ratio", &format!("{:.3}", ratio / m))
                    .raw("chance_p_at_1", &format!("{:.3}", chance / m)),
            );
        }
    }
    Ok(())
}

/// `embed`: vectors computed from the graph, scored against its truth.
///
/// - `embed.text`: the stand-in text vectors (`glider_bench::embed`), one
///   per node with text, put into space `text`;
/// - `embed.run`: each procedure's full run (and `fastrp` in slices of
///   100,000 records): ms, calls, memory added, log bytes, vectors, bytes;
/// - `embed.alike`: stations' nearest stations under `fastrp`, from the
///   node start and from the labels start, scored against the designs
///   (precision at k, recall at k, R-precision), beside depth-4 colours;
/// - `embed.found`: the questions' stand-in vectors searched in `text` and
///   in `near` (`propagate` over every edge type): recall and precision of
///   the expected ids among the first k that are not anchors;
/// - `embed.pool`: a local instruction's text under a station (a line)
///   searched among the pooled station (line) vectors and, for comparison,
///   among stations (lines) in `text`;
/// - `embed.update`, in two rounds: `catalogue` (100 instruction texts,
///   standard ones among them, and 100 `USES_TOOL` edges change) and
///   `local` (100 local instruction texts and 100 `DEPENDS_ON` edges
///   between work elements), each space brought up to date: ms against
///   the full run's, nodes within reach, recomputed, written, and (to
///   150,000 nodes) whether it is byte for byte a full run's.
fn embed(run: &mut Run) -> Result<(), String> {
    use glider::ext::vector as vx;
    use glider_bench::embed::{self as ev, Bow};
    for e in ["changes", "vector", "embed", "structure"] {
        run.run(&format!("CREATE EXTENSION IF NOT EXISTS {e}"), &[])?;
    }
    let ids = run.g.node_ids();
    let n = ids.len();

    // The stand-in text vectors.
    let t = Instant::now();
    let mut bow = Bow::new(EMBED_TEXT_DIMS);
    for &id in &ids {
        bow.count(&ev::node_text(&run.g, id));
    }
    run.run(
        &format!("CALL vector.create(space: 'text', dims: {EMBED_TEXT_DIMS}, metric: 'cosine', model: 'standin-bow', model_version: '1')"),
        &[],
    )?;
    let text = vx::space(&run.g, "text").unwrap();
    let mut made = 0u64;
    for chunk in ids.chunks(vx::MAX_BATCH) {
        let items: Vec<vx::Item> = chunk
            .iter()
            .filter_map(|&id| {
                bow.vector(&ev::node_text(&run.g, id)).map(|v| vx::Item {
                    target: vx::Target::Id(id),
                    vector: v,
                    hash: None,
                })
            })
            .collect();
        made += items.len() as u64;
        vx::put(&mut run.g, &text, &items).map_err(|e| e.to_string())?;
    }
    let text_ms = t.elapsed().as_secs_f64() * 1e3;
    let text_bytes = space_field(run, "text", "bytes")?;
    run.emit(
        "embed.text",
        Obj::new()
            .u("dims", EMBED_TEXT_DIMS as u64)
            .u("vectors", made)
            .i("ms", text_ms as i64)
            .i("bytes", text_bytes),
    );

    // Full runs.
    let design = shapes::types_arg(shapes::DESIGN_TYPES);
    let under = shapes::types_arg(UNDER);
    let calls: Vec<(&str, &str, String)> = vec![
        ("fastrp", "shape", format!("CALL embed.fastrp(space: 'shape', dims: {EMBED_DIMS}, iterations: 4, types: {design}, dir: 'out', seed: 1)")),
        ("fastrp", "shape_l", format!("CALL embed.fastrp(space: 'shape_l', dims: {EMBED_DIMS}, iterations: 4, types: {design}, dir: 'out', seed: 1, start: 'labels')")),
        ("propagate", "near", "CALL embed.propagate(space: 'near', from: 'text', hops: 2, weights: [1, 0.5, 0.25])".into()),
        ("pool", "station_pool", format!("CALL embed.pool(space: 'station_pool', from: 'text', by: 'radius', radius: 4, labels: ['Station'], types: {under}, dir: 'out')")),
        ("pool", "line_pool", format!("CALL embed.pool(space: 'line_pool', from: 'text', by: 'radius', radius: 5, labels: ['Line'], types: {under}, dir: 'out')")),
        ("edges", "uses", "CALL embed.edges(space: 'uses', from: 'shape', types: ['USES_TOOL', 'CONSUMES'])".into()),
        ("wl", "shape_w", format!("CALL embed.wl(space: 'shape_w', depth: {}, dims: {WL_DIMS}, types: {design}, dir: 'out', labels: ['Station'])", shapes::DESIGN_DEPTH)),
        ("wl", "line_w", format!("CALL embed.wl(space: 'line_w', depth: {}, dims: {WL_DIMS}, types: {design}, dir: 'out', labels: ['Line'], max_members: 100000000)", shapes::DESIGN_DEPTH + 1)),
        ("wl", "shop_w", format!("CALL embed.wl(space: 'shop_w', depth: {}, dims: {WL_DIMS}, types: {design}, dir: 'out', labels: ['Shop'], max_members: 100000000)", shapes::DESIGN_DEPTH + 2)),
    ];
    let mut full_ms = std::collections::BTreeMap::new();
    for (proc_, space, call) in &calls {
        let c = embed_call(run, call)?;
        full_ms.insert(space.to_string(), c.ms);
        let vectors = space_field(run, space, "vectors")?;
        let bytes = space_field(run, space, "bytes")?;
        run.emit(
            "embed.run",
            Obj::new()
                .s("procedure", proc_)
                .s("space", space)
                .s("mode", "full")
                .i("ms", c.ms as i64)
                .u("calls", c.calls)
                .u("rss_before_mb", c.rss_before)
                .u("rss_added_mb", c.rss_added)
                .u("log_bytes", c.log)
                .u("db_bytes_before", c.db_before)
                .u("db_bytes_after", c.db_after)
                .u("algorithm_memory", run.g.algorithm_memory())
                .i("vectors", vectors)
                .i("bytes", bytes),
        );
    }
    // fastrp in slices.
    let sliced = format!("CALL embed.fastrp(space: 'shape_s', dims: {EMBED_DIMS}, iterations: 4, types: {design}, dir: 'out', seed: 1, limit: 100000)");
    let c = embed_call(run, &sliced)?;
    let same = embed_vectors(&run.g, "shape_s") == embed_vectors(&run.g, "shape");
    run.emit(
        "embed.run",
        Obj::new()
            .s("procedure", "fastrp")
            .s("space", "shape_s")
            .s("mode", "full, slices of 100000")
            .i("ms", c.ms as i64)
            .u("calls", c.calls)
            .u("rss_before_mb", c.rss_before)
            .u("rss_added_mb", c.rss_added)
            .u("log_bytes", c.log)
            .u("db_bytes_before", c.db_before)
            .u("db_bytes_after", c.db_after)
            .u("scratch_peak_bytes", c.scratch_peak)
            .b("same_as_one_call", same),
    );
    run.run("CALL vector.drop(space: 'shape_s')", &[])?;

    // Built alike: stations' nearest stations against their designs.
    let design_of: std::collections::BTreeMap<u64, u64> =
        run.stations.iter().map(|s| (s.id, s.design)).collect();
    let mut per_design: std::collections::BTreeMap<u64, usize> = std::collections::BTreeMap::new();
    for s in run.stations {
        *per_design.entry(s.design).or_default() += 1;
    }
    let stride = (run.stations.len() / ALIKE_SAMPLE).max(1);
    let sample: Vec<u64> = run.stations.iter().step_by(stride).map(|s| s.id).collect();
    // Depth-4 colours, the exact class to compare with.
    run.run(
        &format!("CALL structure.colors(depth: {}, types: {design}, dir: 'out', labels: ['Station'], limit: 1, store: 'embedcmp')", shapes::DESIGN_DEPTH),
        &[],
    )?;
    let mut colour = std::collections::BTreeMap::new();
    let mut after = 0i64;
    loop {
        let (r, _) = run.run(
            &format!("CALL structure.read(name: 'embedcmp', after: {after})"),
            &[],
        )?;
        if r.rows.is_empty() {
            break;
        }
        after = r.rows.last().unwrap()[0].as_i64().unwrap_or(0);
        colour.extend(shapes::colours(&r));
    }
    let mut by_colour: std::collections::BTreeMap<&str, Vec<u64>> =
        std::collections::BTreeMap::new();
    for s in run.stations {
        if let Some(c) = colour.get(&s.id) {
            by_colour.entry(c.as_str()).or_default().push(s.id);
        }
    }
    let (mut cp, mut cr, mut cp_n, mut alone) = (0.0, 0.0, 0usize, 0usize);
    for &id in &sample {
        let d = design_of[&id];
        let rel = per_design[&d] - 1;
        let same: Vec<u64> = colour
            .get(&id)
            .and_then(|c| by_colour.get(c.as_str()))
            .map(|v| v.iter().copied().filter(|&x| x != id).collect())
            .unwrap_or_default();
        let hit = same.iter().filter(|x| design_of[x] == d).count();
        if same.is_empty() {
            alone += 1;
        } else {
            cp += hit as f64 / same.len() as f64;
            cp_n += 1;
        }
        if rel > 0 {
            cr += hit as f64 / rel as f64;
        }
    }
    for space in ["shape", "shape_l", "shape_w"] {
        let t = Instant::now();
        let ks = [1usize, 5, 10, 50];
        let mut p = [0.0f64; 4];
        let mut rc = [0.0f64; 4];
        let (mut rp, mut with_rel) = (0.0f64, 0usize);
        let s = vx::space(&run.g, space).unwrap();
        for &id in &sample {
            let d = design_of[&id];
            let rel = per_design[&d] - 1;
            let q: Vec<f64> = vx::get(&run.g, &s, &vx::Target::Id(id))
                .ok_or("a station without a vector")?
                .0
                .iter()
                .map(|x| *x as f64)
                .collect();
            let top = rel.clamp(50, vx::MAX_ROWS);
            let near = nearest(&run.g, space, &q, top, &["Station"], Some(id))?;
            let hits: Vec<bool> = near
                .iter()
                .map(|t| design_of.get(&target_id(t)) == Some(&d))
                .collect();
            for (i, k) in ks.iter().enumerate() {
                let h = hits.iter().take(*k).filter(|x| **x).count() as f64;
                p[i] += h / (*k).min(hits.len()).max(1) as f64;
                if rel > 0 {
                    rc[i] += h / rel as f64;
                }
            }
            if rel > 0 {
                with_rel += 1;
                rp += hits.iter().take(rel).filter(|x| **x).count() as f64 / rel as f64;
            }
        }
        let m = sample.len().max(1) as f64;
        let wr = with_rel.max(1) as f64;
        let mut o = Obj::new()
            .s("space", space)
            .u("stations", run.stations.len() as u64)
            .u("sampled", sample.len() as u64);
        for (i, k) in ks.iter().enumerate() {
            o = o
                .raw(&format!("p_at_{k}"), &format!("{:.3}", p[i] / m))
                .raw(&format!("r_at_{k}"), &format!("{:.4}", rc[i] / wr));
        }
        o = o
            .raw("r_precision", &format!("{:.3}", rp / wr))
            .raw(
                "colour_precision",
                &format!("{:.3}", cp / cp_n.max(1) as f64),
            )
            .raw("colour_recall", &format!("{:.3}", cr / wr))
            .u("colour_alone", alone as u64)
            .i("ms", (t.elapsed().as_secs_f64() * 1e3) as i64);
        run.emit("embed.alike", o);
    }

    embed_sets(run)?;

    // Found by its surroundings: the questions.
    for space in ["text", "near"] {
        for k in [10usize, 50] {
            let mut by: std::collections::BTreeMap<String, (usize, f64, f64)> =
                std::collections::BTreeMap::new();
            for qn in run.questions {
                let Some(qv) = bow.vector(&qn.query) else {
                    continue;
                };
                let near = nearest(&run.g, space, &qv, k + qn.anchors.len(), &[], None)?;
                let found: Vec<u64> = near
                    .iter()
                    .map(target_id)
                    .filter(|i| !qn.anchors.contains(i))
                    .take(k)
                    .collect();
                let (r, p) = ev::recall_precision(&qn.expected, &found);
                for kind in [qn.kind.clone(), "all".into()] {
                    let e = by.entry(kind).or_default();
                    e.0 += 1;
                    e.1 += r;
                    e.2 += p;
                }
            }
            for (kind, (count, r, p)) in by {
                run.emit(
                    "embed.found",
                    Obj::new()
                        .s("space", space)
                        .u("k", k as u64)
                        .s("kind", &kind)
                        .u("questions", count as u64)
                        .raw("recall", &format!("{:.3}", r / count as f64))
                        .raw("precision", &format!("{:.3}", p / count as f64)),
                );
            }
        }
    }

    // A pooled vector found by a question about what is under it.
    let lines = run.g.nodes_with_label("Line");
    for (what, label, pooled, list) in [
        (
            "station",
            "Station",
            "station_pool",
            run.stations.iter().map(|s| s.id).collect::<Vec<_>>(),
        ),
        ("line", "Line", "line_pool", lines.clone()),
    ] {
        let stride = (list.len() / POOL_PROBES).max(1);
        let (mut probes, mut hit_pool, mut hit_text, mut design_top) = (0u64, 0u64, 0u64, 0u64);
        let wi = run.g.strings.lookup("WorkInstruction");
        for &id in list.iter().step_by(stride) {
            let sub = shapes::subtree(&run.g, id, UNDER);
            let Some(&inst) = sub
                .iter()
                .filter(|&&x| wi.is_some_and(|l| run.g.has_label(x, l)))
                .min()
            else {
                continue;
            };
            let Some(qv) = bow.vector(&ev::node_text(&run.g, inst)) else {
                continue;
            };
            probes += 1;
            let near = nearest(&run.g, pooled, &qv, 10, &[], None)?;
            if near.iter().any(|t| target_id(t) == id) {
                hit_pool += 1;
            }
            if what == "station" {
                if let Some(t) = near.first() {
                    if design_of.get(&target_id(t)) == design_of.get(&id) {
                        design_top += 1;
                    }
                }
            }
            let plain = nearest(&run.g, "text", &qv, 10, &[label], None)?;
            if plain.iter().any(|t| target_id(t) == id) {
                hit_text += 1;
            }
        }
        let mut o = Obj::new()
            .s("of", what)
            .u("probes", probes)
            .u("pooled_hit_at_10", hit_pool)
            .u("text_hit_at_10", hit_text);
        if what == "station" {
            o = o.u("pooled_same_design_at_1", design_top);
        }
        run.emit("embed.pool", o);
    }

    // Bring every space up to date after a hundred node and edge changes.
    let wis = run.g.nodes_with_label("WorkInstruction");
    let wes = run.g.nodes_with_label("WorkElement");
    let tools = run.g.nodes_with_label("Tool");
    let changed: Vec<u64> = wis
        .iter()
        .step_by((wis.len() / EMBED_CHANGES).max(1))
        .take(EMBED_CHANGES)
        .copied()
        .collect();
    let mut items = Vec::new();
    for &id in &changed {
        let old = run
            .g
            .node_prop(id, "text")
            .map(|v| v.to_string())
            .unwrap_or_default();
        run.g
            .set_node_prop(
                id,
                "text",
                Value::Text(format!("{old} Revised after audit.")),
            )
            .map_err(|e| e.to_string())?;
        if let Some(v) = bow.vector(&ev::node_text(&run.g, id)) {
            items.push(vx::Item {
                target: vx::Target::Id(id),
                vector: v,
                hash: None,
            });
        }
    }
    vx::put(&mut run.g, &text, &items).map_err(|e| e.to_string())?;
    for i in 0..EMBED_CHANGES.min(wes.len()) {
        let a = wes[(i * 7919) % wes.len()];
        let b = tools[(i * 104_729) % tools.len()];
        run.g
            .add_edge(a, b, "USES_TOOL", vec![])
            .map_err(|e| e.to_string())?;
    }
    embed_updates(run, &calls, &full_ms, "catalogue", n)?;

    // Then a hundred local instructions and a hundred dependencies between
    // work elements: changes away from the shared catalogue.
    let local: Vec<u64> = wis
        .iter()
        .copied()
        .filter(|&id| run.g.node_prop(id, "scope") == Some(Value::from("local")))
        .collect();
    let mut items = Vec::new();
    for &id in local
        .iter()
        .step_by((local.len() / EMBED_CHANGES).max(1))
        .take(EMBED_CHANGES)
    {
        let old = run
            .g
            .node_prop(id, "text")
            .map(|v| v.to_string())
            .unwrap_or_default();
        run.g
            .set_node_prop(id, "text", Value::Text(format!("{old} Checked twice.")))
            .map_err(|e| e.to_string())?;
        if let Some(v) = bow.vector(&ev::node_text(&run.g, id)) {
            items.push(vx::Item {
                target: vx::Target::Id(id),
                vector: v,
                hash: None,
            });
        }
    }
    vx::put(&mut run.g, &text, &items).map_err(|e| e.to_string())?;
    let step = (wes.len() / EMBED_CHANGES).max(2);
    for i in 0..EMBED_CHANGES.min(wes.len() / 2) {
        let a = wes[(i * step + 1).min(wes.len() - 1)];
        let b = wes[i * step];
        run.g
            .add_edge(a, b, "DEPENDS_ON", vec![])
            .map_err(|e| e.to_string())?;
    }
    embed_updates(run, &calls, &full_ms, "local", n)?;
    for space in [
        "shape",
        "shape_l",
        "near",
        "station_pool",
        "line_pool",
        "uses",
        "text",
        "shape_w",
        "line_w",
        "shop_w",
    ] {
        run.run(&format!("CALL vector.drop(space: '{space}')"), &[])?;
    }
    run.run("CALL structure.drop(name: 'embedcmp')", &[])?;
    if run.tier == "file" {
        run.g.checkpoint().map_err(|e| e.to_string())?;
    }
    Ok(())
}

// ---------------------------------------------------------------- context (G15)

/// Words of a text for the supplied text space: lowercase alphanumeric
/// runs of three characters or more.
fn space_words(s: &str, mut f: impl FnMut(&str)) {
    let mut w = String::new();
    for c in s.chars().chain(std::iter::once(' ')) {
        if c.is_alphanumeric() {
            w.extend(c.to_lowercase());
        } else {
            if w.len() >= 3 {
                f(&w);
            }
            w.clear();
        }
    }
}

fn fnv64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// The supplied text space's vector of a text: TF-IDF over its words,
/// hashed (FNV-1a) into `dims` with a sign from the hash, at unit length.
/// A lexical stand-in for a text model an application would run; None
/// when the text has no word the space knows.
fn embed_text(
    text: &str,
    idf: &std::collections::HashMap<String, f64>,
    dims: usize,
) -> Option<Vec<f64>> {
    let mut tf: std::collections::BTreeMap<String, f64> = std::collections::BTreeMap::new();
    space_words(text, |w| *tf.entry(w.to_string()).or_default() += 1.0);
    let mut v = vec![0.0f64; dims];
    for (w, n) in tf {
        let Some(&i) = idf.get(&w) else { continue };
        let h = fnv64(&w);
        let sign = if h >> 63 == 1 { -1.0 } else { 1.0 };
        v[(h % dims as u64) as usize] += sign * n * i;
    }
    let norm = v.iter().map(|x| x * x).sum::<f64>().sqrt();
    if norm == 0.0 {
        return None;
    }
    Some(v.iter().map(|x| x / norm).collect())
}

/// The plant each node belongs to (its code, `P01`), down the hierarchy
/// from each plant and, for a work order, through its line; `all` for the
/// catalogue every plant shares (the enterprise, suppliers, models, tools,
/// parts and standard instructions). Written as `_plant`, a key that is
/// never shown and never indexed, so that today's call reads the graph it
/// read before.
fn tag_plants(g: &mut Graph) -> Result<std::collections::HashMap<u64, String>, String> {
    use glider::graph::Dir;
    let mut plant: std::collections::HashMap<u64, String> = std::collections::HashMap::new();
    let down: Vec<u32> = [
        "HAS_SHOP",
        "HAS_LINE",
        "HAS_STATION",
        "HAS_SIDE",
        "HAS_LOCATION",
        "HAS_ELEMENT",
        "HAS_INSTRUCTION",
    ]
    .iter()
    .filter_map(|t| g.strings.lookup(t))
    .collect();
    for p in g.nodes_with_label("Plant") {
        let code = match g.node_prop(p, "code") {
            Some(Value::Text(c)) => c,
            _ => continue,
        };
        let mut stack = vec![p];
        while let Some(u) = stack.pop() {
            if plant.insert(u, code.clone()).is_some() {
                continue;
            }
            g.for_each_adj(u, Dir::Out, None, |a| {
                if down.contains(&a.etype) {
                    stack.push(a.other);
                }
            });
        }
    }
    let on_line = g.strings.lookup("ON_LINE");
    for o in g.nodes_with_label("WorkOrder") {
        let mut line = None;
        g.for_each_adj(o, Dir::Out, on_line, |a| line = Some(a.other));
        if let Some(c) = line.and_then(|l| plant.get(&l).cloned()) {
            plant.insert(o, c);
        }
    }
    let mut ids: Vec<u64> = Vec::new();
    g.scan_nodes(None, 0, usize::MAX, &mut |id| {
        ids.push(id);
        true
    });
    for chunk in ids.chunks(10_000) {
        g.begin().map_err(|e| e.to_string())?;
        for &id in chunk {
            let v = plant.get(&id).cloned().unwrap_or_else(|| "all".into());
            g.set_node_prop(id, "_plant", Value::Text(v))
                .map_err(|e| e.to_string())?;
        }
        g.commit().map_err(|e| e.to_string())?;
    }
    Ok(plant)
}

/// `context.retrieve` with what G15 added, against today's call, on the
/// same graph: recall and precision by kind of question at each budget for
/// the anchors (`seeds`) and the words (`query`), each as today, with a
/// scope (the plant of the question's anchors, and the catalogue), with
/// seeds from a supplied text space (a `WorkInstruction` anchor's vector,
/// otherwise the vector of the words), and with both. Under a scope,
/// `recall_visible` counts only the expected nodes the scope lets be seen.
fn context(run: &mut Run) -> Result<(), String> {
    if run.g.extension_version("context").is_none() {
        run.run("CREATE EXTENSION context", &[])?;
    }
    if glider::ext::text::config(&run.g).is_none() {
        run.run("CALL context.index()", &[])?;
    }
    let t = Instant::now();
    let plant = tag_plants(&mut run.g)?;
    let tag_ms = t.elapsed().as_secs_f64() * 1e3;
    // The supplied text space over the instructions' titles and texts.
    let dims = 128usize;
    let t = Instant::now();
    let wis = run.g.nodes_with_label("WorkInstruction");
    let text_of = |g: &Graph, id: u64| -> String {
        let mut s = String::new();
        for k in ["title", "text"] {
            if let Some(Value::Text(t)) = g.node_prop(id, k) {
                s.push_str(&t);
                s.push(' ');
            }
        }
        s
    };
    let mut df: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
    for &id in &wis {
        let mut seen = BTreeSet::new();
        space_words(&text_of(&run.g, id), |w| {
            if seen.insert(w.to_string()) {
                *df.entry(w.to_string()).or_default() += 1;
            }
        });
    }
    let n = wis.len().max(1) as f64;
    let idf: std::collections::HashMap<String, f64> = df
        .into_iter()
        .map(|(w, d)| (w, (n / d as f64).ln() + 1.0))
        .collect();
    if run.g.extension_version("vector").is_none() {
        run.run("CREATE EXTENSION vector", &[])?;
    }
    if glider::ext::vector::space(&run.g, "text").is_some() {
        run.run("CALL vector.drop(space: 'text')", &[])?;
    }
    run.run(
        &format!("CALL vector.create(space: 'text', dims: {dims}, metric: 'cosine', labels: ['WorkInstruction'], model: 'hashed tf-idf', model_version: '1')"),
        &[],
    )?;
    let space = glider::ext::vector::space(&run.g, "text").unwrap();
    let mut has_vector: BTreeSet<u64> = BTreeSet::new();
    for chunk in wis.chunks(5_000) {
        let items: Vec<glider::ext::vector::Item> = chunk
            .iter()
            .filter_map(|&id| {
                embed_text(&text_of(&run.g, id), &idf, dims).map(|v| {
                    has_vector.insert(id);
                    glider::ext::vector::Item {
                        target: glider::ext::vector::Target::Id(id),
                        vector: v,
                        hash: None,
                    }
                })
            })
            .collect();
        run.g.begin().map_err(|e| e.to_string())?;
        glider::ext::vector::put(&mut run.g, &space, &items).map_err(|e| e.to_string())?;
        run.g.commit().map_err(|e| e.to_string())?;
    }
    let space_ms = t.elapsed().as_secs_f64() * 1e3;
    run.emit(
        "context.setup",
        Obj::new()
            .raw("tag_ms", &format!("{tag_ms:.0}"))
            .u("instructions", wis.len() as u64)
            .u("vectors", has_vector.len() as u64)
            .u("dims", dims as u64)
            .raw("space_ms", &format!("{space_ms:.0}")),
    );
    let mut kinds: Vec<String> = run.questions.iter().map(|q| q.kind.clone()).collect();
    kinds.sort();
    kinds.dedup();
    let questions = run.questions;
    let visible = |plant_code: &str, id: u64| -> bool {
        match plant.get(&id) {
            Some(p) => p == plant_code,
            None => true,
        }
    };
    let modes = [
        "seeds",
        "query",
        "seeds+scope",
        "query+scope",
        "seeds+vector",
        "query+vector",
        "seeds+vector+scope",
        "query+vector+scope",
    ];
    for mode in modes {
        let scoped = mode.contains("scope");
        let vectored = mode.contains("vector");
        for budget in run.budgets.clone() {
            #[derive(Default)]
            struct T {
                n: usize,
                recall: f64,
                recall_visible: f64,
                visible_n: usize,
                precision: f64,
                tokens: f64,
                shown: f64,
                ms: Vec<f64>,
            }
            let mut tallies: Vec<(String, T)> = kinds
                .iter()
                .map(|k| (k.clone(), T::default()))
                .chain(std::iter::once(("all".to_string(), T::default())))
                .collect();
            for q in questions {
                if q.expected.is_empty() {
                    continue;
                }
                let code = q
                    .anchors
                    .iter()
                    .find_map(|a| plant.get(a).cloned())
                    .unwrap_or_else(|| "P01".into());
                let mut args = vec![format!("budget: {budget}")];
                let mut params: Vec<(String, Value)> = Vec::new();
                if mode.starts_with("seeds") {
                    args.push("seeds: $s".into());
                    params.push((
                        "s".into(),
                        Value::List(q.anchors.iter().map(|&a| Value::Int(a as i64)).collect()),
                    ));
                } else {
                    args.push("query: $q".into());
                    params.push(("q".into(), Value::Text(q.query.clone())));
                }
                if scoped {
                    args.push("scope_key: '_plant', scope_values: [$p, 'all']".into());
                    params.push(("p".into(), Value::Text(code.clone())));
                }
                if vectored {
                    let from = q.anchors.iter().find(|a| has_vector.contains(a)).copied();
                    match (mode.starts_with("seeds"), from) {
                        (true, Some(a)) => {
                            args.push("vector_space: 'text', vector_of: $a".into());
                            params.push(("a".into(), Value::Int(a as i64)));
                        }
                        _ => {
                            if let Some(v) = embed_text(&q.query, &idf, dims) {
                                args.push("vector_space: 'text', vector: $v".into());
                                params.push((
                                    "v".into(),
                                    Value::List(v.into_iter().map(Value::Float).collect()),
                                ));
                            }
                        }
                    }
                }
                if !scoped && !vectored {
                    args.push("data: true".into());
                }
                let src = format!("CALL context.retrieve({})", args.join(", "));
                let (r, ms) = match run.run(&src, &params) {
                    Ok(x) => x,
                    // a scope can leave nothing to start from: nothing shown
                    Err(e) if e.contains("nothing") || e.contains("needs seeds") => (
                        glider::query::QueryResult::table(
                            vec!["context".into(), "tokens".into()],
                            vec![vec![Value::Text(String::new()), Value::Int(0)]],
                        ),
                        0.0,
                    ),
                    Err(e) => return Err(e),
                };
                let at = |name: &str| r.columns.iter().position(|c| c == name);
                let row = r.rows.first();
                let text = match row.and_then(|row| row.first()) {
                    Some(Value::Text(t)) => t.clone(),
                    _ => String::new(),
                };
                let tokens = at("tokens")
                    .and_then(|i| row.and_then(|row| row.get(i)))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0) as f64;
                let shown = card_ids(&text);
                let anchors: BTreeSet<u64> = q.anchors.iter().copied().collect();
                let hit = q.expected.iter().filter(|i| shown.contains(i)).count();
                let expected_visible: Vec<u64> = q
                    .expected
                    .iter()
                    .copied()
                    .filter(|&i| visible(&code, i))
                    .collect();
                let hit_visible = expected_visible
                    .iter()
                    .filter(|i| shown.contains(i))
                    .count();
                let others = shown.iter().filter(|i| !anchors.contains(i)).count();
                let others_hit = q
                    .expected
                    .iter()
                    .filter(|i| shown.contains(i) && !anchors.contains(i))
                    .count();
                for (k, t) in tallies.iter_mut() {
                    if k == &q.kind || k == "all" {
                        t.n += 1;
                        t.recall += hit as f64 / q.expected.len() as f64;
                        if !expected_visible.is_empty() {
                            t.visible_n += 1;
                            t.recall_visible += hit_visible as f64 / expected_visible.len() as f64;
                        }
                        t.precision += if others == 0 {
                            0.0
                        } else {
                            others_hit as f64 / others as f64
                        };
                        t.tokens += tokens;
                        t.shown += shown.len() as f64;
                        t.ms.push(ms);
                    }
                }
            }
            for (k, mut t) in tallies {
                if t.n == 0 {
                    continue;
                }
                let n = t.n as f64;
                run.emit(
                    "context",
                    Obj::new()
                        .s("mode", mode)
                        .u("budget", budget as u64)
                        .s("kind", &k)
                        .u("questions", t.n as u64)
                        .raw("recall", &format!("{:.3}", t.recall / n))
                        .raw(
                            "recall_visible",
                            &format!("{:.3}", t.recall_visible / (t.visible_n.max(1)) as f64),
                        )
                        .raw("precision", &format!("{:.3}", t.precision / n))
                        .raw("tokens", &format!("{:.0}", t.tokens / n))
                        .raw("shown", &format!("{:.1}", t.shown / n))
                        .raw("ms_p50", &format!("{:.3}", pct(&mut t.ms, 0.5)))
                        .raw("ms_max", &format!("{:.3}", pct(&mut t.ms, 1.0))),
                );
            }
        }
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "-h" || a == "--help") || arg(&args, "--data").is_none() {
        eprintln!(
            "usage: mfg-bench --data DIR [--tiers memory,file] [--budgets 250,1000,4000] \
             [--only {}] [--dims 64,384,768] [--out FILE] [--label NAME] [--detail]",
            MEASURES.iter().map(|m| m.0).collect::<Vec<_>>().join(",")
        );
        std::process::exit(2);
    }
    let data = PathBuf::from(arg(&args, "--data").unwrap());
    let tiers: Vec<String> = arg(&args, "--tiers")
        .unwrap_or_else(|| "memory,file".into())
        .split(',')
        .map(String::from)
        .collect();
    let budgets: Vec<usize> = arg(&args, "--budgets")
        .unwrap_or_else(|| "250,1000,4000".into())
        .split(',')
        .map(|b| b.parse().expect("--budgets: a list of numbers"))
        .collect();
    let dims: Vec<usize> = arg(&args, "--dims")
        .unwrap_or_else(|| "64,384,768".into())
        .split(',')
        .map(|d| d.parse().expect("--dims: a list of numbers"))
        .collect();
    let only: Option<Vec<String>> =
        arg(&args, "--only").map(|s| s.split(',').map(String::from).collect());
    let out_path = arg(&args, "--out").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("results")
            .join("mfg.jsonl")
    });
    let label = arg(&args, "--label").unwrap_or_else(|| "baseline".into());
    let detail = args.iter().any(|a| a == "--detail");

    let questions = read_questions(&data.join("questions.jsonl"));
    let meta = read_meta(&data.join("truth.jsonl"), label);
    let planted = read_planted(&data.join("truth.jsonl"));
    let stations = read_stations(&data.join("truth.jsonl"));
    let mut buf: Vec<u8> = Vec::new();
    for tier in &tiers {
        let tier: &'static str = match tier.as_str() {
            "memory" => "memory",
            "file" => "file",
            other => panic!("unknown tier {other}: use memory or file"),
        };
        let (g, fields, path) = load(tier, &data).unwrap_or_else(|e| panic!("load: {e}"));
        let mut run = Run {
            g,
            tier,
            questions: &questions,
            budgets: budgets.clone(),
            detail,
            planted: &planted,
            dims: dims.clone(),
            stations: &stations,
            meta: &meta,
            out: &mut buf,
        };
        run.emit("load", fields);
        for (name, m) in MEASURES {
            if only.as_ref().is_some_and(|o| !o.iter().any(|x| x == name)) {
                continue;
            }
            m(&mut run).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        drop(run);
        if let Some(p) = path {
            remove_db(&p);
        }
    }
    let text = String::from_utf8(buf).unwrap();
    eprint!("{text}");
    if let Some(dir) = out_path.parent() {
        std::fs::create_dir_all(dir).expect("results directory");
    }
    let mut f = FileOptions::new()
        .create(true)
        .append(true)
        .open(&out_path)
        .unwrap_or_else(|e| panic!("{}: {e}", out_path.display()));
    f.write_all(text.as_bytes()).expect("writing results");
    eprintln!(
        "appended {} lines to {}",
        text.lines().count(),
        out_path.display()
    );
}

// ------------------------------------------------------------ quotient

/// Every row of an answer in slices, following its `next` (the harness's
/// `run` drops the end row, which says where the next slice starts).
fn all_slices(
    run: &mut Run,
    call: &str,
    args: &str,
) -> Result<(Vec<Vec<Value>>, f64, u64), String> {
    let mut rows = Vec::new();
    let mut after: Option<Value> = None;
    let mut calls = 0u64;
    let t = Instant::now();
    loop {
        let mut a = args.to_string();
        if let Some(n) = &after {
            let n = match n {
                Value::Text(s) => format!("'{s}'"),
                v => v.to_string(),
            };
            a.push_str(&format!(", after: {n}"));
        }
        let src = format!("CALL {call}({a})");
        let r = query::execute(&mut run.g, &src).map_err(|e| format!("{src}: {e}"))?;
        let (own, end) = glider::ext::slices::split(&r).ok_or("no end row")?;
        calls += 1;
        rows.extend(own);
        match end.next {
            Some(n) => after = Some(n),
            None => break,
        }
    }
    Ok((rows, t.elapsed().as_secs_f64() * 1e3, calls))
}

/// `structure.quotient` by station design (colours at the design depth,
/// stations split, every other node by its labels): computed in the call
/// and kept; whether each design's stations are exactly one class of
/// exactly their number; its text in tokens against the plain and compact
/// forms of the whole graph (and how `plan` weighs it); expanding a class
/// and an edge row.
fn quotient(run: &mut Run) -> Result<(), String> {
    use glider::ext::context::tokens;
    run.run("CREATE EXTENSION IF NOT EXISTS structure", &[])?;
    let types = shapes::types_arg(shapes::DESIGN_TYPES);
    let colour = format!(
        "types: {types}, dir: 'out', labels: ['Station'], depth: {}",
        shapes::DESIGN_DEPTH
    );
    let (r, ms, before, added) = measured(
        run,
        &format!("CALL structure.quotient(by: 'colors', {colour}, limit: 9999)"),
    )?;
    run.emit(
        "structure.quotient",
        Obj::new()
            .s("what", "by station design, in the call, first slice")
            .i("ms", ms as i64)
            .u("rss_before_mb", before)
            .u("rss_added_mb", added)
            .u("rows", r.rows.len() as u64)
            .s("message", r.message.as_deref().unwrap_or("")),
    );
    run.run(
        &format!("CALL structure.colors({colour}, store: 'designs', limit: 1)"),
        &[],
    )?;
    let (r, keep_ms, _, keep_added) = measured(
        run,
        "CALL structure.quotient(by: 'colors', colors: 'designs', store: 'plant')",
    )?;
    let (classes, edge_rows) = (num(&cell(&r, 0, "classes")), num(&cell(&r, 0, "edge_rows")));
    let (rows, read_ms, read_calls) = all_slices(run, "structure.quotient", "name: 'plant'")?;
    // The kept colouring, id -> colour.
    let (col_rows, _, _) = all_slices(run, "structure.read", "name: 'designs'")?;
    let colour_of: std::collections::HashMap<u64, String> = col_rows
        .iter()
        .map(|r| (num(&r[0]) as u64, r[1].to_string()))
        .collect();
    // Station classes by colour: members.
    let mut station_class: std::collections::HashMap<String, (i64, String, String)> =
        Default::default();
    let mut station_classes = 0u64;
    let (mut nodes, mut edges) = (0i64, 0i64);
    for r in &rows {
        if r[0] == Value::Text("class".into()) {
            nodes += num(&r[6]);
            if r[4] == Value::Bool(true) {
                station_classes += 1;
                station_class.insert(
                    r[5].to_string(),
                    (num(&r[6]), r[13].to_string(), r[2].to_string()),
                );
            }
        } else {
            edges += num(&r[7]);
        }
    }
    // Each design: its stations without a deviation share one colour, and
    // that colour's class has exactly them; no deviating station is in it.
    let mut designs: std::collections::BTreeMap<u64, (BTreeSet<String>, i64, u64)> =
        Default::default();
    for s in run.stations.iter() {
        let e = designs.entry(s.design).or_default();
        if s.deviated {
            e.2 += 1;
        } else {
            e.0.insert(colour_of.get(&s.id).cloned().unwrap_or_default());
            e.1 += 1;
        }
    }
    let deviated_colours: BTreeSet<String> = run
        .stations
        .iter()
        .filter(|s| s.deviated)
        .filter_map(|s| colour_of.get(&s.id).cloned())
        .collect();
    let mut exact = 0u64;
    let mut counts = Vec::new();
    for (d, (cols, n, dev)) in &designs {
        let ok = cols.len() == 1
            && station_class
                .get(cols.iter().next().unwrap())
                .is_some_and(|c| c.0 == *n)
            && !deviated_colours.contains(cols.iter().next().unwrap());
        exact += ok as u64;
        counts.push(format!("[{d},{n},{dev},{ok}]"));
    }
    let graph_nodes = run.g.node_count() as i64;
    let graph_edges = run.g.edge_count() as i64;
    run.emit(
        "structure.quotient",
        Obj::new()
            .s("what", "by station design, kept")
            .i("keep_ms", keep_ms as i64)
            .u("keep_rss_added_mb", keep_added)
            .i("read_ms", read_ms as i64)
            .u("read_slices", read_calls)
            .i("classes", classes)
            .i("edge_rows", edge_rows)
            .u("station_classes", station_classes)
            .u("designs", designs.len() as u64)
            .u("designs_exact", exact)
            .raw(
                "designs_n_deviated_exact",
                &format!("[{}]", counts.join(",")),
            )
            .b("nodes_add_up", nodes == graph_nodes)
            .b("edges_add_up", edges == graph_edges),
    );
    // Its text, against the plain and compact forms.
    let (lines, text_ms, _) = all_slices(run, "structure.quotient", "name: 'plant', text: true")?;
    let mut text = String::new();
    for l in &lines {
        if let Value::Text(t) = &l[0] {
            text.push_str(t);
            text.push('\n');
        }
    }
    let hier = format!("types: {}", shapes::types_arg(shapes::TEMPLATE_TYPES));
    let (r, plan_ms, _, _) = measured(
        run,
        &format!("CALL structure.plan({hier}, quotient: 'plant', limit: 10000)"),
    )?;
    let q = (1..r.rows.len())
        .find(|&i| cell(&r, i, "kind") == Value::Text("quotient".into()))
        .ok_or("no quotient candidate")?;
    let (r0, _, _, _) = measured(
        run,
        &format!("CALL structure.plan({hier}, quotient: 'plant', lambda: 0, limit: 10000)"),
    )?;
    let q0 = (1..r0.rows.len())
        .find(|&i| cell(&r0, i, "kind") == Value::Text("quotient".into()))
        .ok_or("no quotient candidate")?;
    run.emit(
        "structure.quotient",
        Obj::new()
            .s("what", "text against the plain and compact forms")
            .i("text_ms", text_ms as i64)
            .u("quotient_lines", lines.len() as u64)
            .u("quotient_bytes", text.len() as u64)
            .u("quotient_tokens", tokens(&text) as u64)
            .i("plain_tokens", num(&cell(&r, 0, "plain_tokens")))
            .i("compact_tokens", num(&cell(&r, 0, "use_tokens")))
            .i("dictionary_tokens", num(&cell(&r, 0, "define_tokens")))
            .i("plan_ms", plan_ms as i64)
            .b(
                "chosen_default_lambda",
                cell(&r, q, "chosen") == Value::Bool(true),
            )
            .b(
                "chosen_lambda_0",
                cell(&r0, q0, "chosen") == Value::Bool(true),
            )
            .s("left_out", &cell(&r, q, "left_out").to_string()),
    );
    // Expanding the largest station class and the largest edge row.
    let (big, big_id) = station_class
        .values()
        .max_by_key(|c| c.0)
        .map(|c| (c.1.clone(), c.2.clone()))
        .ok_or("no station class")?;
    let (members, ms, calls) = all_slices(run, "structure.expand", &format!("of: '{big}'"))?;
    let erow = rows
        .iter()
        .find(|r| r[0] == Value::Text("edge".into()) && r[8].to_string() == big_id)
        .map(|r| (r[13].to_string(), num(&r[7])))
        .ok_or("no edge row")?;
    let (got, ems, ecalls) = all_slices(run, "structure.expand", &format!("of: '{}'", erow.0))?;
    run.emit(
        "structure.quotient",
        Obj::new()
            .s("what", "expand")
            .u("class_members", members.len() as u64)
            .i("class_ms", ms as i64)
            .u("class_slices", calls)
            .i("edge_row_edges", erow.1)
            .u("edge_row_expanded", got.len() as u64)
            .i("edge_row_ms", ems as i64)
            .u("edge_row_slices", ecalls),
    );
    Ok(())
}

// ------------------------------------------------------------- louvain

/// Normalised mutual information of two labellings of the same items
/// (1: the same partition, 0: independent): 2 I(a; b) / (H(a) + H(b)).
fn nmi(a: &[u64], b: &[u64]) -> f64 {
    use std::collections::HashMap;
    let n = a.len() as f64;
    let mut ca: HashMap<u64, f64> = HashMap::new();
    let mut cb: HashMap<u64, f64> = HashMap::new();
    let mut cab: HashMap<(u64, u64), f64> = HashMap::new();
    for (x, y) in a.iter().zip(b) {
        *ca.entry(*x).or_default() += 1.0;
        *cb.entry(*y).or_default() += 1.0;
        *cab.entry((*x, *y)).or_default() += 1.0;
    }
    let h = |c: &HashMap<u64, f64>| -> f64 { c.values().map(|v| -(v / n) * (v / n).ln()).sum() };
    let i: f64 = cab
        .iter()
        .map(|((x, y), v)| (v / n) * ((v / n) / ((ca[x] / n) * (cb[y] / n))).ln())
        .sum();
    let (ha, hb) = (h(&ca), h(&cb));
    if ha + hb == 0.0 {
        1.0
    } else {
        2.0 * i / (ha + hb)
    }
}

/// The share of items not in the `before` group their `after` group
/// mostly came from: 0 when nothing moved.
fn moved(before: &[u64], after: &[u64]) -> f64 {
    use std::collections::HashMap;
    let mut overlap: HashMap<(u64, u64), u64> = HashMap::new();
    for (x, y) in before.iter().zip(after) {
        *overlap.entry((*y, *x)).or_default() += 1;
    }
    let mut best: HashMap<u64, u64> = HashMap::new();
    for ((y, _), n) in overlap {
        let b = best.entry(y).or_default();
        *b = (*b).max(n);
    }
    1.0 - best.values().sum::<u64>() as f64 / before.len().max(1) as f64
}

/// Purity: the share of items whose group's most common truth is theirs.
fn purity(found: &[u64], truth: &[u64]) -> f64 {
    use std::collections::HashMap;
    let mut c: HashMap<(u64, u64), u64> = HashMap::new();
    for (f, t) in found.iter().zip(truth) {
        *c.entry((*f, *t)).or_default() += 1;
    }
    let mut best: HashMap<u64, u64> = HashMap::new();
    for ((f, _), n) in c {
        let b = best.entry(f).or_default();
        *b = (*b).max(n);
    }
    best.values().sum::<u64>() as f64 / found.len().max(1) as f64
}

/// Each node's line and shop, from the hierarchy edges.
fn lines_and_shops(run: &mut Run) -> Result<std::collections::HashMap<u64, (u64, u64)>, String> {
    use std::collections::HashMap;
    let mut parent: HashMap<u64, u64> = HashMap::new();
    for t in &shapes::DESIGN_TYPES[..8] {
        let (r, _) = run.run(&format!("MATCH (a)-[:{t}]->(b) RETURN id(a), id(b)"), &[])?;
        for row in &r.rows {
            parent.insert(num(&row[1]) as u64, num(&row[0]) as u64);
        }
    }
    let (lines, _) = run.run("MATCH (l:Line) RETURN id(l)", &[])?;
    let lines: BTreeSet<u64> = lines.rows.iter().map(|r| num(&r[0]) as u64).collect();
    let mut out = HashMap::new();
    for &n in parent.keys() {
        let mut x = n;
        let mut line = None;
        let mut hops = 0;
        while hops < 32 {
            if lines.contains(&x) {
                line = Some(x);
                break;
            }
            match parent.get(&x) {
                Some(&p) => x = p,
                None => break,
            }
            hops += 1;
        }
        if let Some(l) = line {
            if let Some(&shop) = parent.get(&l) {
                out.insert(n, (l, shop));
            }
        }
    }
    Ok(out)
}

/// `louvain` against the generated hierarchy (how well lines and shops
/// are recovered) and against label propagation (`communities`) for time
/// and for stability: the same graph twice, and after one percent of the
/// edges are moved to other ends.
fn louvain(run: &mut Run) -> Result<(), String> {
    use glider::algo::Adjacency;
    use glider::graph::{Dir, Tier};
    let truth = lines_and_shops(run)?;
    let (r, ms, before, added) = measured(run, "CALL louvain(summary: true)")?;
    let levels: Vec<String> = r
        .rows
        .iter()
        .map(|row| {
            format!(
                "[{},{},{:.6}]",
                row[0],
                row[1],
                row[2].as_f64().unwrap_or(0.0)
            )
        })
        .collect();
    let (_, first_slice_ms, _, _) = measured(run, "CALL louvain(limit: 9999)")?;
    let (r_lp, lp_ms, _, lp_added) = measured(run, "CALL communities(top: 1)")?;
    let parts = |g: &Graph| -> (Vec<u64>, Vec<u64>, Vec<u64>, Vec<u64>, f64, f64) {
        let p = g.projection(Dir::Both, None, None, Tier::Auto);
        let t = Instant::now();
        let mut lv = glider::algo::louvain(&p, None, 50, 32);
        let l_ms = t.elapsed().as_secs_f64() * 1e3;
        let top = lv.levels.len().saturating_sub(1);
        let n = p.len();
        let ids: Vec<u64> = (0..n).map(|v| p.id(v)).collect();
        let louv: Vec<u64> = (0..n).map(|v| lv.community(v, top)).collect();
        let first: Vec<u64> = (0..n).map(|v| lv.community(v, 0)).collect();
        let t = Instant::now();
        let (mut lp, _) = glider::algo::label_propagation(&p, 20);
        let p_ms = t.elapsed().as_secs_f64() * 1e3;
        let lpv: Vec<u64> = (0..n).map(|v| lp.get(v)).collect();
        (ids, louv, first, lpv, l_ms, p_ms)
    };
    let (ids, louv, first, lp, api_ms, api_lp_ms) = parts(&run.g);
    let pick = |labels: &[u64], which: usize| -> (Vec<u64>, Vec<u64>) {
        let mut a = Vec::new();
        let mut b = Vec::new();
        for (i, id) in ids.iter().enumerate() {
            if let Some(&(l, s)) = truth.get(id) {
                a.push(labels[i]);
                b.push(if which == 0 { l } else { s });
            }
        }
        (a, b)
    };
    let score = |labels: &[u64]| -> String {
        let (a, l) = pick(labels, 0);
        let (_, s) = pick(labels, 1);
        let groups: BTreeSet<u64> = labels.iter().copied().collect();
        format!(
            "{{\"groups\":{},\"nmi_line\":{:.4},\"nmi_shop\":{:.4},\"purity_line\":{:.4},\"purity_shop\":{:.4},\"nodes_scored\":{}}}",
            groups.len(),
            nmi(&a, &l),
            nmi(&a, &s),
            purity(&a, &l),
            purity(&a, &s),
            a.len()
        )
    };
    let lines: BTreeSet<u64> = truth.values().map(|x| x.0).collect();
    let shops: BTreeSet<u64> = truth.values().map(|x| x.1).collect();
    run.emit(
        "louvain",
        Obj::new()
            .i("ms", ms as i64)
            .i("first_slice_ms", first_slice_ms as i64)
            .u("rss_before_mb", before)
            .u("rss_added_mb", added)
            .i("api_ms", api_ms as i64)
            .i("communities_ms", lp_ms as i64)
            .u("communities_rss_added_mb", lp_added)
            .i("communities_api_ms", api_lp_ms as i64)
            .s("communities_message", r_lp.message.as_deref().unwrap_or(""))
            .raw("levels", &format!("[{}]", levels.join(",")))
            .u("lines", lines.len() as u64)
            .u("shops", shops.len() as u64)
            .raw("louvain_top", &score(&louv))
            .raw("louvain_level1", &score(&first))
            .raw("label_propagation", &score(&lp)),
    );
    // Stability: the same graph again, then one percent of the edges moved.
    let (_, louv2, _, lp2, _, _) = parts(&run.g);
    let edges = run.g.edge_ids();
    let k = (edges.len() / 100).max(1);
    let n_ids = run.g.node_ids();
    let mut z = 0x2545_f491_4f6c_dd1du64;
    let mut next = || {
        z ^= z << 13;
        z ^= z >> 7;
        z ^= z << 17;
        z
    };
    run.g.begin().map_err(|e| e.to_string())?;
    for _ in 0..k {
        let e = edges[(next() % edges.len() as u64) as usize];
        let _ = run.g.delete_edge(e);
        let a = n_ids[(next() % n_ids.len() as u64) as usize];
        let b = n_ids[(next() % n_ids.len() as u64) as usize];
        run.g
            .add_edge(a, b, "REWIRED", vec![])
            .map_err(|e| e.to_string())?;
    }
    let (ids3, louv3, _, lp3, _, _) = parts(&run.g);
    run.g.rollback().map_err(|e| e.to_string())?;
    // compare over the nodes both runs saw (all of them: no node changed)
    assert_eq!(ids3, ids);
    run.emit(
        "louvain.stability",
        Obj::new()
            .u("edges_moved", k as u64)
            .raw(
                "same_graph",
                &format!(
                    "{{\"louvain_moved\":{:.4},\"label_propagation_moved\":{:.4}}}",
                    moved(&louv, &louv2),
                    moved(&lp, &lp2)
                ),
            )
            .raw(
                "one_percent_moved",
                &format!(
                    "{{\"louvain_nmi\":{:.4},\"louvain_moved\":{:.4},\"label_propagation_nmi\":{:.4},\"label_propagation_moved\":{:.4}}}",
                    nmi(&louv, &louv3),
                    moved(&louv, &louv3),
                    nmi(&lp, &lp3),
                    moved(&lp, &lp3)
                ),
            ),
    );
    Ok(())
}

// --------------------------------------------------------- ppr, steiner

/// `ppr` from a few stations and `steiner` over stations of different
/// lines and the tools they use: times and sizes.
fn relate(run: &mut Run) -> Result<(), String> {
    let picks: Vec<u64> = {
        let st: Vec<u64> = run.stations.iter().map(|s| s.id).collect();
        let step = (st.len() / 7).max(1);
        st.iter().step_by(step).take(7).copied().collect()
    };
    let list = |v: &[u64]| {
        v.iter()
            .map(|x| x.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };
    for (what, args) in [
        ("3 stations", format!("seeds: [{}]", list(&picks[..3]))),
        (
            "3 stations, weighted",
            format!(
                "seeds: [[{}, 3], [{}, 1], [{}, 1]]",
                picks[0], picks[1], picks[2]
            ),
        ),
        (
            "1 station, depth 6",
            format!("seeds: [{}], depth: 6", picks[0]),
        ),
    ] {
        let (r, ms, _, added) = measured(run, &format!("CALL ppr({args}, limit: 100)"))?;
        run.emit(
            "ppr",
            Obj::new()
                .s("what", what)
                .i("ms", ms as i64)
                .u("rss_added_mb", added)
                .u("rows", r.rows.len() as u64)
                .s("message", r.message.as_deref().unwrap_or("")),
        );
    }
    let tool = {
        let (r, _) = run.run("MATCH (t:Tool) RETURN id(t) LIMIT 2", &[])?;
        r.rows.iter().map(|x| num(&x[0]) as u64).collect::<Vec<_>>()
    };
    let mut seven = picks.clone();
    seven.extend(&tool);
    for (what, nodes) in [
        ("2 stations", picks[..2].to_vec()),
        ("7 stations and 2 tools", seven),
    ] {
        let (r, ms, _, added) = measured(
            run,
            &format!("CALL steiner(nodes: [{}], limit: 9999)", list(&nodes)),
        )?;
        let count = |k: &str| {
            r.rows
                .iter()
                .filter(|x| x[0] == Value::Text(k.into()))
                .count() as u64
        };
        run.emit(
            "steiner",
            Obj::new()
                .s("what", what)
                .i("ms", ms as i64)
                .u("rss_added_mb", added)
                .u("tree_nodes", count("node"))
                .u("tree_edges", count("edge"))
                .u("unreached", count("unreached"))
                .s("message", r.message.as_deref().unwrap_or("")),
        );
    }
    Ok(())
}
