//! Where `embed` keeps a run's scratch for a graph in memory, and that it
//! does not outlive what it belongs to: removed with its graph object
//! (dropped in the middle of a run included), nothing left by a process
//! that finished its runs, and what a killed process left never removed
//! by another process (which cannot prove it gone), even from another pid
//! namespace sharing the temp directory. One test in this file, because it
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

/// Run by the test below under `unshare -Urpf --mount-proc`: a whole run
/// of a memory graph in another pid namespace, sharing the temp directory.
#[test]
#[ignore]
fn child_runs_in_another_namespace() {
    if std::env::var("EMBED_SCRATCH_CHILD").is_err() {
        return;
    }
    let mut g = graph(10);
    let r = q(
        &mut g,
        "CALL embed.fastrp(space: 'f', dims: 4, iterations: 1)",
    );
    assert!(done(&r));
}

#[test]
fn scratch_does_not_outlive_its_graph_or_its_process() {
    let dir = tmp();
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var(if cfg!(windows) { "TMP" } else { "TMPDIR" }, &dir);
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
        .env(if cfg!(windows) { "TMP" } else { "TMPDIR" }, &dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success(), "the child aborts");
    let left = listing(&dir);
    assert_eq!(left.len(), 1, "{left:?}");
    let dead = dir.join(&left[0]);
    assert!(listing(&dead)[0].starts_with("run-"));
    // The next runs in another process (this one) never remove it: no
    // proof that a process is gone holds across pid namespaces, so what a
    // killed process left stays until an application clears it.
    let before = listing(&dead);
    let mut h = graph(100);
    let r = q(&mut h, CALL);
    assert!(done(&r));
    assert_eq!(
        listing(&dead),
        before,
        "another process's scratch is never touched"
    );
    std::fs::remove_dir_all(&dead).unwrap();

    // A live run in this process, and a run in another pid namespace
    // sharing the temp directory (where every process of this one looks
    // gone): this run's scratch is untouched and it carries on.
    let mut l = graph(2_000);
    let first = q(&mut l, CALL);
    assert!(!done(&first));
    let exe = std::env::current_exe().unwrap();
    let other = std::process::Command::new("unshare")
        .args(["-Urpf", "--mount-proc"])
        .arg(&exe)
        .args(["child_runs_in_another_namespace", "--exact", "--ignored"])
        .env("EMBED_SCRATCH_CHILD", "1")
        .env(if cfg!(windows) { "TMP" } else { "TMPDIR" }, &dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    match other {
        Ok(st) if st.success() => {
            let next = match slices::split(&first).unwrap().1.next {
                Some(glider::value::Value::Text(t)) => t,
                n => panic!("{n:?}"),
            };
            let r = q(&mut l, &format!("{}, after: '{next}')", CALL.trim_end_matches(')')));
            assert!(
                slices::split(&r).unwrap().1.answered(),
                "a run in another pid namespace removed this run's scratch: {:?}",
                r.message
            );
        }
        other => eprintln!(
            "SKIPPED the pid-namespace check: `unshare -Urpf --mount-proc` is not available here ({other:?})"
        ),
    }
    drop(l);
    drop(h);
    drop(g);
    let _ = std::fs::remove_dir_all(&dir);
}
