//! `Graph::ext_get_committed` and `Graph::ext_scan_after_committed` read an
//! extension's keyspace as the last commit left it while a transaction is
//! open (docs/DERIVED.md, "Positions handed out"). Tested where they are
//! most likely to be wrong: a transaction that rewrites and deletes the very
//! keys read, splits and merges the pages holding them, grows past the page
//! cache and spills, on both tiers; and after a rollback and after a commit,
//! when the two views agree again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use glider::graph::{Graph, OpenOptions};

const NS: &str = "t";

type Model = BTreeMap<Vec<u8>, Vec<u8>>;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

fn key(i: u64) -> Vec<u8> {
    format!("k{i:08}").into_bytes()
}

fn value(i: u64, round: u64, long: bool) -> Vec<u8> {
    let n = if long { 3_000 } else { 10 + (i % 40) as usize };
    let mut v = format!("{i}:{round}:").into_bytes();
    v.resize(n, b'a' + (round % 26) as u8);
    v
}

fn temp(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "glider-committed-{}-{}.db",
        name,
        std::process::id()
    ));
    cleanup(&p);
    p
}

fn cleanup(p: &Path) {
    let _ = std::fs::remove_file(p);
    let _ = std::fs::remove_file(glider::store::lock_path(p));
    for suffix in ["-wal", "-data", "-tmp"] {
        let mut d = p.as_os_str().to_os_string();
        d.push(suffix);
        let _ = std::fs::remove_dir_all(PathBuf::from(d));
    }
}

/// The whole keyspace in one view.
fn scan(g: &Graph, committed: bool) -> Model {
    let mut out = Model::new();
    let mut f = |k: &[u8], v: &[u8]| {
        out.insert(k.to_vec(), v.to_vec());
        true
    };
    if committed {
        g.ext_scan_after_committed(NS, b"", None, &mut f);
    } else {
        g.ext_scan_after(NS, b"", None, &mut f);
    }
    out
}

/// Every way of reading the committed view agrees with `model`: a whole
/// scan, scans started after keys present, absent and past the end, short
/// scans that stop early, a prefix, and a lookup of every key the model or
/// the open view holds.
fn assert_committed(g: &Graph, model: &Model, r: &mut Rng, what: &str) {
    assert!(
        scan(g, true) == *model,
        "{what}: a whole committed scan differs"
    );
    let keys: Vec<&Vec<u8>> = model.keys().collect();
    for _ in 0..20 {
        let start = if keys.is_empty() || r.below(3) == 0 {
            key(r.below(60_000))
        } else {
            keys[r.below(keys.len() as u64) as usize].clone()
        };
        let want: Vec<_> = model
            .range::<Vec<u8>, _>((
                std::ops::Bound::Excluded(&start),
                std::ops::Bound::Unbounded,
            ))
            .take(37)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mut got = Vec::new();
        g.ext_scan_after_committed(NS, b"", Some(&start), &mut |k, v| {
            got.push((k.to_vec(), v.to_vec()));
            got.len() < 37
        });
        assert!(
            got == want,
            "{what}: a committed scan after {:?} differs",
            String::from_utf8_lossy(&start)
        );
    }
    let prefix = b"k0001".to_vec();
    let mut got = Model::new();
    g.ext_scan_after_committed(NS, &prefix, None, &mut |k, v| {
        got.insert(k.to_vec(), v.to_vec());
        true
    });
    let want: Model = model
        .iter()
        .filter(|(k, _)| k.starts_with(&prefix))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    assert!(got == want, "{what}: a committed prefix scan differs");
    let open = scan(g, false);
    for k in model.keys().chain(open.keys()) {
        assert_eq!(
            g.ext_get_committed(NS, k).as_ref(),
            model.get(k),
            "{what}: committed lookup of {}",
            String::from_utf8_lossy(k)
        );
    }
}

/// One transaction's writes: rewrites (some long enough to overflow a
/// page), deletes of keys that exist, a run of new keys between existing
/// ones (splits), and a long range deleted (merges), in batches.
fn churn(g: &mut Graph, model: &mut Model, r: &mut Rng, round: u64, scale: u64) {
    let existing: Vec<Vec<u8>> = model.keys().cloned().collect();
    let mut puts = Vec::new();
    let mut dels = Vec::new();
    for (n, k) in existing.iter().enumerate() {
        let i: u64 = std::str::from_utf8(&k[1..]).unwrap().parse().unwrap();
        match r.below(6) {
            0 => {
                dels.push(k.clone());
                model.remove(k);
            }
            1 | 2 => {
                let v = value(i, round, r.below(20) == 0);
                puts.push((k.clone(), v.clone()));
                model.insert(k.clone(), v);
            }
            _ => {}
        }
        if n % 1_000 == 999 {
            g.ext_write(NS, std::mem::take(&mut puts), std::mem::take(&mut dels))
                .unwrap();
        }
    }
    g.ext_write(NS, std::mem::take(&mut puts), std::mem::take(&mut dels))
        .unwrap();
    // New keys between the old ones: odd numbers when the old are even.
    for b in 0..scale {
        let mut puts = Vec::new();
        for j in 0..1_000 {
            let i = 2 * (b * 1_000 + j) + 1 + 2 * scale * 1_000 * (round % 2);
            let v = value(i, round, false);
            puts.push((key(i), v.clone()));
            model.insert(key(i), v);
        }
        g.ext_write(NS, puts, Vec::new()).unwrap();
    }
    // A long range deleted.
    let from = key(r.below(40_000));
    let gone: Vec<Vec<u8>> = model
        .range(from..)
        .take(3_000)
        .map(|(k, _)| k.clone())
        .collect();
    for chunk in gone.chunks(1_000) {
        g.ext_write(NS, Vec::new(), chunk.to_vec()).unwrap();
    }
    for k in gone {
        model.remove(&k);
    }
}

fn exercise(mut g: Graph, what: &str, scale: u64) -> Graph {
    let mut r = Rng(0x9e37_79b9_7f4a_7c15);
    // Committed: even keys.
    let mut committed = Model::new();
    g.begin().unwrap();
    for b in 0..scale * 2 {
        let mut puts = Vec::new();
        for j in 0..1_000 {
            let i = 2 * (b * 1_000 + j);
            let v = value(i, 0, false);
            puts.push((key(i), v.clone()));
            committed.insert(key(i), v);
        }
        g.ext_write(NS, puts, Vec::new()).unwrap();
    }
    g.commit().unwrap();
    assert!(
        scan(&g, false) == committed && scan(&g, true) == committed,
        "{what}: after the load"
    );

    for round in 1..=3u64 {
        let what = format!("{what}, round {round}");
        // Open and pending: the committed view is what it was, while the
        // open view follows the writes; checked between writes too.
        let mut open = committed.clone();
        g.begin().unwrap();
        churn(&mut g, &mut open, &mut r, round, scale);
        assert!(g.log_end() > g.revision());
        assert!(scan(&g, false) == open, "{what}: the open view");
        assert_committed(&g, &committed, &mut r, &format!("{what}, pending"));
        churn(&mut g, &mut open, &mut r, round + 10, scale / 2 + 1);
        assert_committed(&g, &committed, &mut r, &format!("{what}, pending, more"));
        // Rolled back: both views are the committed state.
        g.rollback().unwrap();
        assert!(
            scan(&g, false) == committed,
            "{what}: open view after rollback"
        );
        assert_committed(&g, &committed, &mut r, &format!("{what}, rolled back"));
        // Again, committed: both views are the new state.
        let mut next = committed.clone();
        g.begin().unwrap();
        churn(&mut g, &mut next, &mut r, round + 20, scale);
        assert_committed(
            &g,
            &committed,
            &mut r,
            &format!("{what}, pending before commit"),
        );
        g.commit().unwrap();
        committed = next;
        assert!(
            scan(&g, false) == committed,
            "{what}: open view after commit"
        );
        assert_committed(&g, &committed, &mut r, &format!("{what}, committed"));
    }
    g
}

#[test]
fn committed_reads_see_what_the_last_commit_left_in_memory() {
    let g = Graph::memory_with_page_size(512, 1 << 30);
    exercise(g, "memory", 8);
}

/// A file whose cache is far smaller than one transaction's writes: the
/// pending pages are evicted and read back, and the committed pages under
/// them are read from disk.
#[test]
fn committed_reads_see_what_the_last_commit_left_in_a_file_that_spills() {
    let path = temp("spill");
    let g = Graph::open_opts(
        &path,
        OpenOptions {
            page_size: 1024,
            cache_size: 64 << 10,
            ..OpenOptions::default()
        },
    )
    .unwrap();
    let mut g = exercise(g, "file", 8);
    let stats = g.pager_stats();
    assert!(stats.evictions > 0, "the cache spilled: {stats:?}");
    // Reopened: the committed state is the durable one, both views agree.
    let want = scan(&g, false);
    g.checkpoint().unwrap();
    drop(g);
    let g = Graph::open_opts(
        &path,
        OpenOptions {
            page_size: 1024,
            cache_size: 64 << 10,
            ..OpenOptions::default()
        },
    )
    .unwrap();
    assert!(scan(&g, true) == want && scan(&g, false) == want);
    drop(g);
    cleanup(&path);
}
