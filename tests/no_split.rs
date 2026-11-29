//! Nothing run from inside a statement can make part of that statement
//! durable before it ends: every operation that commits on its own is
//! refused while a statement runs on the same graph, by statement and by
//! direct call, in every kind of transaction. From the fourth independent
//! review of the procedure budgets.
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once};

use glider::ext::{self, Args, Extension, Spec};
use glider::query::{self, QueryResult};
use glider::{Graph, Result, Value};

struct Split;
impl Extension for Split {
    fn name(&self) -> &str {
        "split"
    }
    fn version(&self) -> &str {
        "1"
    }
    fn summary(&self) -> &str {
        "test extension: tries to commit part of its statement"
    }
    fn procedures(&self) -> &[Spec] {
        const P: &[Spec] = &[Spec {
            name: "half",
            args: "(how)",
            doc: "sets x on half the nodes, tries something that commits on its own, then fails",
        }];
        P
    }
    fn call(&self, g: &mut Graph, _: &str, a: &Args) -> Result<QueryResult> {
        let ids = g.node_ids();
        for id in &ids[..ids.len() / 2] {
            g.set_node_prop(*id, "x", Value::Int(1))?;
        }
        let how = a.str("how").unwrap();
        let r: Result<String> = match how.as_str() {
            "COMPACT" | "CLEAR" | "CHECKPOINT" => {
                query::execute(g, &how).map(|r| format!("{:?}", r.message))
            }
            "compact()" => g.compact().map(|n| format!("compacted {n}")),
            "checkpoint()" => g.checkpoint().map(|_| "checkpointed".into()),
            "import" => {
                query::import_jsonl(g, "{\"type\":\"node\",\"labels\":[\"Imp\"],\"props\":{}}\n")
                    .map(|r| format!("{r:?}"))
            }
            "import from" => {
                let text = "{\"type\":\"node\",\"labels\":[\"Imp\"],\"props\":{}}\n";
                let mut reader = std::io::BufReader::new(text.as_bytes());
                query::import_jsonl_from(g, &mut reader, 1 << 16).map(|r| format!("{r:?}"))
            }
            "legacy" => {
                let mut old = glider::legacy::graph::Graph::memory();
                old.add_node(&["Old".into()], vec![]).unwrap();
                g.import_legacy(&old).map(|_| "imported".into())
            }
            "batch" => {
                query::execute_batch(g, &[("CREATE (:Bat)".into(), vec![])]).map(|n| format!("{n}"))
            }
            "autocommit" => {
                // turning autocommit back on from inside commits nothing
                g.autocommit = true;
                g.add_node(&["Auto".into()], vec![]).map(|_| "added".into())
            }
            _ => Ok("nothing".into()),
        };
        Err(glider::Error::Msg(format!(
            "failed after {how}: {:?}",
            r.map_err(|e| e.to_string())
        )))
    }
}

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("glider-nosplit-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn fresh(path: &Path, n: usize) -> Graph {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| ext::register(Arc::new(Split)));
    let mut g = Graph::open(path, glider::Sync::Always).unwrap();
    g.autocommit = false;
    for i in 0..n {
        g.add_node(&["N".into()], vec![("i".into(), Value::Int(i as i64))])
            .unwrap();
    }
    g.commit().unwrap();
    g.autocommit = true;
    query::execute(&mut g, "CREATE EXTENSION split").unwrap();
    g
}

fn count(g: &mut Graph, src: &str) -> i64 {
    let r = query::execute(g, src).unwrap();
    r.rows.first().and_then(|r| r[0].as_i64()).unwrap_or(0)
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Auto,
    BeginStmt,
    BeginApi,
    Field,
}

#[test]
fn nothing_inside_a_statement_commits_part_of_it() {
    let hows = [
        "COMPACT",
        "CLEAR",
        "compact()",
        "checkpoint()",
        "import",
        "import from",
        "legacy",
        "batch",
        "autocommit",
    ];
    let mut split = Vec::new();
    for kind in [Kind::Auto, Kind::BeginStmt, Kind::BeginApi, Kind::Field] {
        for how in hows {
            let d = dir(&format!("{kind:?}-{}", how.replace(['(', ')', ' '], "")));
            let path = d.join("db.glider");
            let mut g = fresh(&path, 2_000);
            match kind {
                Kind::Auto => {}
                Kind::BeginStmt => {
                    query::execute(&mut g, "BEGIN").unwrap();
                }
                Kind::BeginApi => g.begin().unwrap(),
                Kind::Field => g.autocommit = false,
            }
            let r = query::execute(&mut g, &format!("CALL split.half(how: \"{how}\")"));
            let e = r.err().expect("the CALL fails").to_string();
            // the refusals say why
            let refused = ["COMPACT", "compact()", "import", "import from", "legacy"];
            if refused.contains(&how) {
                assert!(
                    e.contains("cannot run inside a statement on the same database")
                        || e.contains("inside a transaction block"),
                    "{kind:?} {how}: {e}"
                );
            }
            // end the caller's transaction as its kind does
            match kind {
                Kind::Auto => {}
                Kind::BeginStmt => {
                    let _ = query::execute(&mut g, "COMMIT");
                }
                Kind::BeginApi | Kind::Field => {
                    let _ = g.commit();
                }
            }
            g.autocommit = true;
            drop(g);
            let mut g = Graph::open(&path, glider::Sync::Always).unwrap();
            let x = count(&mut g, "MATCH (n:N) WHERE n.x IS NOT NULL RETURN count(n)");
            let n = count(&mut g, "MATCH (n:N) RETURN count(n)");
            let extra = count(&mut g, "MATCH (n) RETURN count(n)") - n;
            if x != 0 || n != 2_000 || extra != 0 {
                split.push(format!(
                    "{kind:?} {how}: after reopen x on {x}, N {n}, other nodes {extra} ({e})"
                ));
            }
            drop(g);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
    assert!(split.is_empty(), "\n{}", split.join("\n"));
}
