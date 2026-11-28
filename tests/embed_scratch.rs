//! Where `embed` keeps a run's scratch for a graph in memory, and that it
//! does not outlive what it belongs to: removed with its graph object
//! (dropped in the middle of a run included), nothing left by a process
//! that finished its runs, and what a killed process left removed by a
//! later run where the platform can prove that process gone (Linux),
//! never anything that is not a run's. One test in this file, because it
//! points the process's temp directory elsewhere.

use std::path::{Path, PathBuf};

use glider::ext::slices;
use glider::graph::Graph;
use glider::query::{self, QueryResult};

fn q(g: &mut Graph, src: &str) -> QueryResult {
    query::execute(g, src).unwrap_or_else(|e| panic!("{src}: {e}"))
}

fn done(r: &QueryResult) -> bool {
    slices::split(r).unwrap().1.complete_()
}

fn graph(n: u64) -> Graph {
    let mut g = Graph::memory();
    let mut ids = Vec::new();
    for _ in 0..n {
        ids.push(g.add_node(&["A".into()], vec![]).unwrap());
    }
    for i in 0..n as usize {
        g.add_edge(ids[i], ids[(i * 7 + 1) % n as usize], "X", vec![])
            .unwrap();
    }
    for s in ["CREATE EXTENSION vector", "CREATE EXTENSION embed"] {
        q(&mut g, s);
    }
    g
}

fn tmp() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("embed-scratch")
}

fn listing(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(dir)
        .map(|r| {
            r.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

const CALL: &str = "CALL embed.fastrp(space: 'f', dims: 64, iterations: 3, limit: 500)";

/// Run by the test below in a child process: start a run, then die
/// without unwinding or dropping anything.
#[test]
#[ignore]
fn child_starts_a_run_and_is_killed() {
    if std::env::var("EMBED_SCRATCH_CHILD").is_err() {
        return;
    }
    let mut g = graph(2_000);
    let r = q(&mut g, CALL);
    assert!(!done(&r));
    std::process::abort();
}

#[test]
fn scratch_does_not_outlive_its_graph_or_its_process() {
    let dir = tmp();
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var("TMPDIR", &dir);
    let mine = format!("glider-embed-{}", std::process::id());

    // Dropped in the middle of a run: its scratch goes with it, and the
    // process's directory with that.
    {
        let mut g = graph(2_000);
        let r = q(&mut g, CALL);
        assert!(!done(&r));
        assert_eq!(listing(&dir), vec![mine.clone()]);
        assert_eq!(listing(&dir.join(&mine)).len(), 1);
    }
    assert!(listing(&dir).is_empty(), "{:?}", listing(&dir));

    // Runs carried to their end leave nothing.
    let mut g = graph(300);
    let mut r = q(&mut g, CALL);
    while !done(&r) {
        let next = match slices::split(&r).unwrap().1.next {
            Some(glider::value::Value::Text(t)) => t,
            n => panic!("{n:?}"),
        };
        r = q(
            &mut g,
            &format!("{}, after: '{next}')", CALL.trim_end_matches(')')),
        );
    }
    assert!(listing(&dir).is_empty(), "{:?}", listing(&dir));

    // A killed process leaves its run's scratch behind.
    let exe = std::env::current_exe().unwrap();
    let status = std::process::Command::new(exe)
        .args(["child_starts_a_run_and_is_killed", "--exact", "--ignored"])
        .env("EMBED_SCRATCH_CHILD", "1")
        .env("TMPDIR", &dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success(), "the child aborts");
    let left = listing(&dir);
    assert_eq!(left.len(), 1, "{left:?}");
    let dead = dir.join(&left[0]);
    assert!(listing(&dead)[0].starts_with("run-"));
    // Something that is not a run's, beside it and inside it.
    std::fs::create_dir_all(dir.join("glider-embed-notapid/run-x")).unwrap();
    std::fs::write(dead.join("keep.txt"), b"not embed's").unwrap();

    // The next run in another process (this one) removes the dead
    // process's runs where the platform proves it gone, and nothing else.
    let mut h = graph(100);
    let r = q(&mut h, CALL);
    assert!(done(&r));
    if cfg!(target_os = "linux") {
        assert_eq!(listing(&dead), vec!["keep.txt"], "only runs are removed");
    } else {
        assert!(listing(&dead).iter().any(|n| n.starts_with("run-")));
    }
    assert_eq!(
        listing(&dir.join("glider-embed-notapid")),
        vec!["run-x"],
        "a name that is not a process's is not touched"
    );
    std::fs::remove_file(dead.join("keep.txt")).unwrap();
    // With nothing of its own left, a dead process's directory goes.
    let r = q(
        &mut h,
        "CALL embed.fastrp(space: 'g', dims: 4, iterations: 1)",
    );
    assert!(done(&r));
    if cfg!(target_os = "linux") {
        assert!(!dead.exists());
    }
    drop(h);
    drop(g);
    let _ = std::fs::remove_dir_all(&dir);
}
