#![cfg(unix)]
//! Three things run while a statement holds writes, each shown: a
//! replication poll and a snapshot taken inside a statement on the same
//! database, a legacy import inside one, and a block that a statement wrote
//! in failing at its COMMIT.
use std::cell::RefCell;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Once};

use glider::ext::{self, Args, Extension, Spec};
use glider::query::{self, QueryResult};
use glider::{Graph, Result, Value};

thread_local! {
    /// The image a procedure's snapshot wrote, for the test to load.
    static IMAGE: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

struct Inside;
impl Extension for Inside {
    fn name(&self) -> &str {
        "inside"
    }
    fn version(&self) -> &str {
        "1"
    }
    fn summary(&self) -> &str {
        "test extension: replication and imports inside a statement"
    }
    fn procedures(&self) -> &[Spec] {
        const P: &[Spec] = &[
            Spec {
                name: "replicate",
                args: "(fail)",
                doc: "sets x on half the nodes, polls replication, snapshots, then fails or not",
            },
            Spec {
                name: "legacy",
                args: "()",
                doc: "sets x on half the nodes, imports a legacy graph, then fails",
            },
        ];
        P
    }
    fn call(&self, g: &mut Graph, p: &str, a: &Args) -> Result<QueryResult> {
        let ids = g.node_ids();
        for id in &ids[..ids.len() / 2] {
            g.set_node_prop(*id, "x", Value::Int(1))?;
        }
        match p {
            "replicate" => {
                g.poll_replication()?;
                if !g.is_persistent() {
                    let snap = g.snapshot()?;
                    let mut bytes = Vec::new();
                    snap.write_image(1 << 20, &mut |_, b| {
                        bytes.extend_from_slice(&b);
                        Ok(())
                    })?;
                    IMAGE.with(|i| *i.borrow_mut() = bytes);
                }
                if a.bool("fail", false) {
                    return Err(glider::Error::Msg("failed after replicating".into()));
                }
                Ok(QueryResult::message("replicated"))
            }
            _ => {
                let mut old = glider::legacy::graph::Graph::memory();
                old.add_node(&["Old".into()], vec![]).unwrap();
                let r = g.import_legacy(&old);
                Err(glider::Error::Msg(format!(
                    "failed after the legacy import: {:?}",
                    r.map_err(|e| e.to_string())
                )))
            }
        }
    }
}

fn register() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| ext::register(Arc::new(Inside)));
}

fn nodes(g: &mut Graph, n: usize) {
    g.autocommit = false;
    for i in 0..n {
        g.add_node(&["N".into()], vec![("i".into(), Value::Int(i as i64))])
            .unwrap();
    }
    g.commit().unwrap();
    g.autocommit = true;
    query::execute(g, "CREATE EXTENSION inside").unwrap();
}

fn count(g: &mut Graph, src: &str) -> i64 {
    let r = query::execute(g, src).unwrap();
    r.rows.first().and_then(|r| r[0].as_i64()).unwrap_or(0)
}

fn xs(g: &mut Graph) -> i64 {
    count(g, "MATCH (n:N) WHERE n.x IS NOT NULL RETURN count(n)")
}

fn dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("glider-inside-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

// A replication poll inside a statement does nothing while the statement
// holds writes (it acts only between transactions), and a snapshot taken
// inside one is the committed state, without the statement's writes:
// neither makes any of the statement durable or visible to a replica. The
// statement then commits or fails as a whole as usual.
#[test]
fn a_replication_poll_and_a_snapshot_inside_a_statement_see_only_what_is_committed() {
    register();
    for fail in [true, false] {
        let mut g = Graph::memory();
        nodes(&mut g, 400);
        g.enable_log(1 << 20).unwrap();
        let r = query::execute(&mut g, &format!("CALL inside.replicate(fail: {fail})"));
        assert_eq!(r.is_err(), fail);
        let image = IMAGE.with(|i| std::mem::take(&mut *i.borrow_mut()));
        let mut copy = Graph::from_bytes(&image).unwrap();
        assert_eq!(
            xs(&mut copy),
            0,
            "the snapshot holds the statement's writes"
        );
        assert_eq!(xs(&mut g), if fail { 0 } else { 200 });
    }
    // and on a file, through a close and reopen
    let d = dir("poll");
    let path = d.join("db.glider");
    let mut g = Graph::open(&path, glider::Sync::Always).unwrap();
    nodes(&mut g, 400);
    let r = query::execute(&mut g, "CALL inside.replicate(fail: true)");
    assert!(r.is_err());
    drop(g);
    let mut g = Graph::open(&path, glider::Sync::Always).unwrap();
    assert_eq!(xs(&mut g), 0, "the poll made part of the statement durable");
    drop(g);
    let _ = std::fs::remove_dir_all(&d);
}

// A legacy import inside a statement is refused (it commits on its own),
// with the reason, and the statement stays whole.
#[test]
fn a_legacy_import_inside_a_statement_is_refused() {
    register();
    let d = dir("legacy");
    let path = d.join("db.glider");
    let mut g = Graph::open(&path, glider::Sync::Always).unwrap();
    nodes(&mut g, 400);
    let e = query::execute(&mut g, "CALL inside.legacy()")
        .err()
        .expect("the CALL fails")
        .to_string();
    assert!(e.contains("a legacy import commits on its own"), "{e}");
    assert!(
        e.contains("cannot run inside a statement on the same database"),
        "{e}"
    );
    drop(g);
    let mut g = Graph::open(&path, glider::Sync::Always).unwrap();
    assert_eq!(xs(&mut g), 0);
    assert_eq!(count(&mut g, "MATCH (n:Old) RETURN count(n)"), 0);
    drop(g);
    let _ = std::fs::remove_dir_all(&d);
}

// A block a statement wrote in fails at its COMMIT (the log cannot start
// the segment the commit marker needs: its directory was made read-only):
// COMMIT is an error, the block is over and rolled back, nothing of it is
// visible or durable, and the handle works on once the log can be written.
#[test]
fn a_block_that_fails_at_commit_keeps_nothing() {
    for api in [false, true] {
        let d = dir(&format!("commit-{api}"));
        let path = d.join("db.glider");
        // one-segment-per-record logs, so the commit marker opens a segment
        let opts = glider::OpenOptions {
            wal_segment: 64,
            sync: glider::Sync::Always,
            ..Default::default()
        };
        let mut g = Graph::open_opts(&path, opts).unwrap();
        query::execute(&mut g, "CREATE (:A)").unwrap();
        let big = format!("CREATE (:B {{s: '{}'}})", "x".repeat(300));
        if api {
            g.begin().unwrap();
        } else {
            query::execute(&mut g, "BEGIN").unwrap();
        }
        query::execute(&mut g, &big).unwrap();
        let wal = glider::storage::log::wal_dir(&path);
        std::fs::set_permissions(&wal, std::fs::Permissions::from_mode(0o555)).unwrap();
        let r = if api {
            g.commit().map_err(|e| e.to_string())
        } else {
            query::execute(&mut g, "COMMIT")
                .map(|_| ())
                .map_err(|e| e.to_string())
        };
        std::fs::set_permissions(&wal, std::fs::Permissions::from_mode(0o755)).unwrap();
        let e = r.expect_err("COMMIT failed");
        assert!(e.contains("Permission denied"), "{e}");
        assert!(g.autocommit, "the block is over");
        assert!(g.spent().is_none());
        assert_eq!(g.uncommitted(), 0);
        assert_eq!(count(&mut g, "MATCH (b:B) RETURN count(b)"), 0);
        // the handle works on
        query::execute(&mut g, "CREATE (:C)").unwrap();
        drop(g);
        let mut g = Graph::open(&path, glider::Sync::Always).unwrap();
        assert_eq!(
            count(&mut g, "MATCH (b:B) RETURN count(b)"),
            0,
            "half durable"
        );
        assert_eq!(count(&mut g, "MATCH (n:A) RETURN count(n)"), 1);
        assert_eq!(count(&mut g, "MATCH (n:C) RETURN count(n)"), 1);
        drop(g);
        let _ = std::fs::remove_dir_all(&d);
    }
}
