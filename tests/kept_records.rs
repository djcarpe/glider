//! What a caller acts on is data. A read of a kept record (a colouring, a
//! dictionary, a vector space) says in its end row which keeping it read
//! and whether it is fresh, true of the same moment as its rows; a cursor
//! into a kept record is sealed to that keeping; an answer in slices that
//! is not about a kept record says when the database moved during it;
//! `structure.expand` answers in slices; `changes.release` says how much
//! it released and whether more is left (docs/EXTENSIONS.md, "Answers in
//! slices").

use std::path::{Path, PathBuf};

use glider::ext::slices::{self, End, Freshness, Reason};
use glider::graph::Graph;
use glider::query::{self, QueryResult};
use glider::value::Value;

fn temp(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("glider-kept-{}-{}.db", name, std::process::id()));
    cleanup(&p);
    p
}

fn cleanup(p: &Path) {
    let _ = std::fs::remove_file(p);
    let _ = std::fs::remove_file(glider::store::lock_path(p));
    for suffix in ["-wal", "-data", "-tmp", "-hot"] {
        let mut d = p.as_os_str().to_os_string();
        d.push(suffix);
        let d = PathBuf::from(d);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_file(&d);
    }
}

fn q(g: &mut Graph, src: &str) -> QueryResult {
    query::execute(g, src).unwrap_or_else(|e| panic!("{src}: {e}"))
}

fn end(r: &QueryResult) -> End {
    slices::split(r)
        .unwrap_or_else(|| panic!("no end row: {:?}", r.columns))
        .1
}

fn own(r: &QueryResult) -> Vec<Vec<Value>> {
    slices::split(r).unwrap().0
}

fn col(r: &QueryResult, name: &str) -> usize {
    r.columns
        .iter()
        .position(|c| c == name)
        .unwrap_or_else(|| panic!("no column {name} in {:?}", r.columns))
}

fn text(v: &Value) -> String {
    match v {
        Value::Text(t) => t.clone(),
        v => panic!("not text: {v:?}"),
    }
}

/// The value to pass as `after:` in a query's text.
fn lit(v: &Value) -> String {
    match v {
        Value::Int(n) => n.to_string(),
        Value::Text(t) => format!("'{t}'"),
        v => panic!("not a cursor: {v:?}"),
    }
}

/// `src` (with `{after}` where `, after: ...` goes) followed slice by
/// slice; every slice's end row. `between` runs after each slice but the
/// last.
fn follow(
    g: &mut Graph,
    src: &str,
    between: &mut dyn FnMut(&mut Graph),
) -> (Vec<Vec<Value>>, Vec<End>) {
    let mut rows = Vec::new();
    let mut ends = Vec::new();
    let mut after = String::new();
    loop {
        let r = q(g, &src.replace("{after}", &after));
        let e = end(&r);
        assert!(e.answered(), "{src}: {:?}", r.message);
        rows.extend(own(&r));
        ends.push(e.clone());
        match e.next {
            Some(n) => {
                after = format!(", after: {}", lit(&n));
                between(g);
            }
            None => return (rows, ends),
        }
        assert!(ends.len() < 10_000, "{src}: no end");
    }
}

fn graph(g: &mut Graph) {
    q(g, "CREATE EXTENSION IF NOT EXISTS structure");
    q(g, "CREATE EXTENSION IF NOT EXISTS check");
    // Forty stations of one design, three parts each; every part's value
    // its own.
    for i in 0..40 {
        q(
            g,
            &format!(
                "CREATE (s:Station {{code: 'S{i}'}}), (s)-[:HAS]->(:Part {{k: 0, v: {}}}), (s)-[:HAS]->(:Part {{k: 1, v: {}}}), (s)-[:HAS]->(:Part {{k: 2, v: {}}})",
                i * 10,
                i * 10 + 1,
                i * 10 + 2
            ),
        );
    }
}

fn stations(g: &mut Graph) -> Vec<i64> {
    q(g, "MATCH (s:Station) RETURN id(s) ORDER BY id(s)")
        .rows
        .iter()
        .map(|r| r[0].as_i64().unwrap())
        .collect()
}

/// The id of the template rooted at a Station that `templates(args)` lists.
fn station_template(g: &mut Graph, args: &str) -> String {
    let r = q(g, &format!("CALL structure.templates({args})"));
    let rows = own(&r);
    let row = rows
        .iter()
        .find(|row| row[col(&r, "root")] == Value::Text("Station".into()))
        .unwrap_or_else(|| panic!("no station template: {:?}", r.message));
    text(&row[col(&r, "template")])
}

fn stored_row(g: &mut Graph, procedure: &str, name: &str) -> (String, i64, bool) {
    let r = q(g, &format!("CALL structure.{procedure}()"));
    let row = r
        .rows
        .iter()
        .find(|row| row[0] == Value::Text(name.into()))
        .unwrap_or_else(|| panic!("{name} not listed"));
    (
        text(&row[col(&r, "kept")]),
        row[col(&r, "revision")].as_i64().unwrap(),
        row[col(&r, "fresh")] == Value::Bool(true),
    )
}

fn about(e: &End) -> (Option<String>, Option<u64>, Option<Freshness>) {
    (e.kept.clone(), e.revision, e.fresh)
}

/// A refusal as data: no column but `slice`, no row but the end row.
fn refused(g: &mut Graph, src: &str, reason: Reason) -> (End, String) {
    let r = q(g, src);
    assert_eq!(r.columns, [slices::COLUMN], "{src}");
    assert_eq!(r.rows.len(), 1, "{src}");
    let e = end(&r);
    assert_eq!(e.reason, Some(reason), "{src}: {:?}", r.message);
    assert!(!e.answered() && !e.complete_() && e.next.is_none());
    (e, r.message.unwrap())
}

fn kept_colouring_reads(g: &mut Graph) -> Vec<String> {
    let mut seen = Vec::new();
    graph(g);
    q(g, "CALL structure.colors(depth: 2, store: 'a')");
    let (k, rev, fresh) = stored_row(g, "stored", "a");
    assert!(fresh);
    let want = (Some(k.clone()), Some(rev as u64), Some(Freshness::Fresh));
    for src in [
        "CALL structure.read(name: 'a')",
        "CALL structure.read(name: 'a', fresh: 'require')",
        "CALL structure.classes(by: 'colors', colors: 'a')",
    ] {
        let r = q(g, src);
        assert!(!own(&r).is_empty(), "{src}");
        assert_eq!(about(&end(&r)), want, "{src}");
        seen.push(end(&r).json());
    }
    // A write: the same keeping, stale, still read with its rows.
    q(g, "CREATE (:Other)");
    assert!(!stored_row(g, "stored", "a").2);
    let stale = (Some(k.clone()), Some(rev as u64), Some(Freshness::Stale));
    for src in [
        "CALL structure.read(name: 'a')",
        "CALL structure.classes(by: 'colors', colors: 'a')",
    ] {
        let r = q(g, src);
        assert!(!own(&r).is_empty(), "{src}");
        assert_eq!(about(&end(&r)), stale, "{src}");
        seen.push(end(&r).json());
    }
    // `fresh: "require"` refuses it, as data that says which and why.
    for src in [
        "CALL structure.read(name: 'a', fresh: 'require')",
        "CALL structure.classes(by: 'colors', colors: 'a', fresh: 'require')",
    ] {
        let (e, msg) = refused(g, src, Reason::Stale);
        assert_eq!(about(&e), stale, "{src}");
        assert!(msg.contains("has changed since"), "{msg}");
        seen.push(e.json());
    }
    // Kept again: another keeping, fresh.
    q(g, "CALL structure.colors(depth: 2, store: 'a')");
    let (k2, _, fresh) = stored_row(g, "stored", "a");
    assert!(fresh);
    assert_ne!(k2, k, "keeping it again is another keeping");
    let r = q(g, "CALL structure.read(name: 'a')");
    assert_eq!(end(&r).kept, Some(k2));
    seen.push(end(&r).json());
    seen
}

/// Every read of a kept colouring says which keeping it read, the revision
/// it reflects and whether it is fresh, in the end row; the same on both
/// tiers.
#[test]
fn a_read_of_a_kept_colouring_says_which_keeping_and_whether_fresh_as_data() {
    let mut mem = Graph::memory();
    let m = kept_colouring_reads(&mut mem);
    let p = temp("colouring");
    let mut file = Graph::open(&p, glider::store::Sync::Normal).unwrap();
    let f = kept_colouring_reads(&mut file);
    drop(file);
    cleanup(&p);
    assert_eq!(m, f, "the tiers agree");
}

/// Every procedure that reads a kept dictionary says which keeping and
/// whether it is fresh; `fresh: "require"` refuses a stale one as data.
#[test]
fn every_procedure_reading_a_kept_dictionary_says_which_keeping_and_whether_fresh() {
    let mut g = Graph::memory();
    graph(&mut g);
    let args = "types: ['HAS'], labels: ['Station']";
    q(&mut g, &format!("CALL structure.plan({args}, store: 'd')"));
    let (k, rev, fresh) = stored_row(&mut g, "dictionaries", "d");
    assert!(fresh);
    let id = station_template(&mut g, "dictionary: 'd'");
    let root = stations(&mut g)[0];
    let reads = [
        "CALL structure.templates(dictionary: 'd')".to_string(),
        format!("CALL structure.templates(dictionary: 'd', instances: '{id}')"),
        "CALL structure.plan(dictionary: 'd', text: 'compact')".to_string(),
        format!("CALL structure.expand(of: '{id}', root: {root}, dictionary: 'd')"),
    ];
    for (state, fresh) in [("fresh", Freshness::Fresh), ("stale", Freshness::Stale)] {
        if state == "stale" {
            q(&mut g, "CREATE (:Other)");
        }
        for src in &reads {
            let r = q(&mut g, src);
            assert!(!own(&r).is_empty(), "{src}");
            assert_eq!(
                about(&end(&r)),
                (Some(k.clone()), Some(rev as u64), Some(fresh)),
                "{state}: {src}"
            );
            let req = src.replacen("dictionary: 'd'", "dictionary: 'd', fresh: 'require'", 1);
            if fresh == Freshness::Fresh {
                assert!(end(&q(&mut g, &req)).answered(), "{req}");
            } else {
                let (e, msg) = refused(&mut g, &req, Reason::Stale);
                assert_eq!(e.fresh, Some(Freshness::Stale));
                assert_eq!(e.kept, Some(k.clone()));
                assert!(msg.contains("has changed since"), "{msg}");
            }
        }
    }
}

/// A cursor into a kept colouring continues only the keeping it was
/// issued for: kept again or dropped between two slices, the continuation
/// is refused as data with a reason of its own, never answered with rows
/// of another keeping as one answer.
#[test]
fn a_cursor_into_a_kept_colouring_is_refused_once_it_is_kept_again_or_dropped() {
    let mut g = Graph::memory();
    graph(&mut g);
    q(&mut g, "CALL structure.colors(depth: 2, store: 'a')");
    let whole = own(&q(&mut g, "CALL structure.read(name: 'a')"));
    // Followed with nothing kept between: the whole answer.
    let (rows, ends) = follow(
        &mut g,
        "CALL structure.read(name: 'a', limit: 7{after})",
        &mut |_| {},
    );
    assert_eq!(rows, whole);
    assert!(ends.len() > 2);
    // A write between slices is not another keeping: it goes on, and says
    // the record went stale.
    let mut once = true;
    let (rows, ends) = follow(
        &mut g,
        "CALL structure.read(name: 'a', limit: 7{after})",
        &mut |g| {
            if std::mem::take(&mut once) {
                q(g, "CREATE (:Other)");
            }
        },
    );
    assert_eq!(rows, whole);
    assert_eq!(ends[0].fresh, Some(Freshness::Fresh));
    assert_eq!(ends.last().unwrap().fresh, Some(Freshness::Stale));
    for (what, change) in [
        ("kept again", "CALL structure.colors(depth: 1, store: 'a')"),
        ("dropped", "CALL structure.drop(name: 'a')"),
    ] {
        q(&mut g, "CALL structure.colors(depth: 2, store: 'a')");
        let first = q(&mut g, "CALL structure.read(name: 'a', limit: 7)");
        let next = end(&first).next.unwrap();
        q(&mut g, change);
        let src = format!(
            "CALL structure.read(name: 'a', limit: 7, after: {})",
            lit(&next)
        );
        let (e, msg) = refused(&mut g, &src, Reason::Replaced);
        assert!(msg.contains("kept again or dropped"), "{what}: {msg}");
        if what == "dropped" {
            assert_eq!(e.kept, None);
        } else {
            assert!(e.kept.is_some() && e.kept != end(&first).kept, "{what}");
        }
        // The same for classes over it.
        q(&mut g, "CALL structure.colors(depth: 2, store: 'a')");
        let first = q(
            &mut g,
            "CALL structure.classes(by: 'colors', colors: 'a', min_size: 1, limit: 1)",
        );
        let next = end(&first).next.unwrap();
        q(&mut g, change);
        refused(
            &mut g,
            &format!(
                "CALL structure.classes(by: 'colors', colors: 'a', min_size: 1, limit: 1, after: {})",
                lit(&next)
            ),
            Reason::Replaced,
        );
    }
    // A dictionary too.
    let args = "types: ['HAS'], labels: ['Station']";
    q(&mut g, &format!("CALL structure.plan({args}, store: 'd')"));
    let first = q(
        &mut g,
        "CALL structure.templates(dictionary: 'd', instances: '*', limit: 3)",
    );
    let next = end(&first).next.unwrap();
    q(&mut g, &format!("CALL structure.plan({args}, store: 'd')"));
    refused(
        &mut g,
        &format!(
            "CALL structure.templates(dictionary: 'd', instances: '*', limit: 3, after: {})",
            lit(&next)
        ),
        Reason::Replaced,
    );
}

/// An answer in slices that is not about a kept record goes on when the
/// database moves during it, and its end rows say so: `revision` is the
/// committed revision at its first slice and `fresh` turns `stale`, so no
/// such answer ends as plainly complete when what it describes changed.
#[test]
fn an_answer_in_slices_not_about_a_kept_record_says_when_the_database_moved_during_it() {
    let mut g = Graph::memory();
    graph(&mut g);
    q(&mut g, "CREATE EXTENSION changes");
    q(&mut g, "CREATE EXTENSION vector");
    q(
        &mut g,
        "CALL vector.create(space: 's', dims: 2, labels: ['Part'])",
    );
    let parts: Vec<i64> = q(&mut g, "MATCH (p:Part) RETURN id(p) ORDER BY id(p)")
        .rows
        .iter()
        .map(|r| r[0].as_i64().unwrap())
        .collect();
    let ids: Vec<String> = parts[..30].iter().map(|i| i.to_string()).collect();
    let vecs: Vec<&str> = parts[..30].iter().map(|_| "[1, 0]").collect();
    q(
        &mut g,
        &format!(
            "CALL vector.put(space: 's', ids: [{}], vectors: [{}])",
            ids.join(", "),
            vecs.join(", ")
        ),
    );
    let questions = [
        "CALL check.run(limit: 20{after})",
        "CALL structure.colors(depth: 2, limit: 9{after})",
        "CALL structure.classes(by: 'neighbours', labels: ['Part'], keys: ['k'], min_size: 1, limit: 1{after})",
        "CALL structure.templates(types: ['HAS'], labels: ['Station'], instances: '*', limit: 4{after})",
        "CALL vector.stale(space: 's', limit: 7{after})",
    ];
    for src in questions {
        // Nothing written: every slice is fresh and of one revision.
        let at = g.revision();
        let (whole, ends) = follow(&mut g, src, &mut |_| {});
        assert!(ends.len() > 1, "{src}: one slice");
        for e in &ends {
            assert_eq!(
                (e.revision, e.fresh),
                (Some(at), Some(Freshness::Fresh)),
                "{src}"
            );
            assert_eq!(e.kept, None);
        }
        // A write between slices: it goes on, and from then on says the
        // database moved since the first slice. An answer whose rows are
        // in an order worked out at each call (classes, templates) is
        // refused instead, as moved, since its place in the list cannot be
        // found again (G20).
        let ordered = src.contains("classes") || src.contains("templates");
        for inside in [false, true] {
            if inside {
                q(&mut g, "BEGIN");
            }
            if ordered {
                let first = q(&mut g, &src.replace("{after}", ""));
                let next = end(&first).next.unwrap();
                q(&mut g, "CREATE (:Note {n: 1})");
                let r = q(
                    &mut g,
                    &src.replace("{after}", &format!(", after: {}", lit(&next))),
                );
                let e = end(&r);
                assert_eq!(e.reason, Some(Reason::Moved), "{src}: {:?}", r.message);
                assert_eq!(e.fresh, Some(Freshness::Stale));
                assert!(e.next.is_none());
                if inside {
                    q(&mut g, "ROLLBACK");
                }
                continue;
            }
            let at = g.revision();
            let mut n = 0;
            let (_, ends) = follow(&mut g, src, &mut |g| {
                n += 1;
                if n == 1 {
                    q(g, &format!("CREATE (:Note {{n: {n}}})"));
                }
            });
            assert_eq!(ends[0].fresh, Some(Freshness::Fresh), "{src}");
            for e in &ends[1..] {
                assert_eq!(e.revision, Some(at), "{src}");
                assert_eq!(e.fresh, Some(Freshness::Stale), "{src} (inside: {inside})");
            }
            let last = ends.last().unwrap();
            assert!(last.complete_() && last.fresh == Some(Freshness::Stale));
            if inside {
                q(&mut g, "ROLLBACK");
            }
        }
        // Asked again from the start: one state, fresh.
        let (again, ends) = follow(&mut g, src, &mut |_| {});
        assert!(ends.iter().all(|e| e.fresh == Some(Freshness::Fresh)));
        if !src.contains("check.run") && !src.contains("colors") {
            assert_eq!(again, whole, "{src}");
        }
    }
}

/// `structure.expand` answers in slices: together its slices are exactly
/// what one call for everything gives, a slice holds whole instances
/// unless one instance alone is larger than the slice, and each row names
/// its root.
#[test]
fn expand_answers_in_slices_that_together_are_the_whole_answer() {
    let mut g = Graph::memory();
    graph(&mut g);
    let args = "types: ['HAS'], labels: ['Station']";
    let roots = stations(&mut g);
    let list = roots
        .iter()
        .map(|r| r.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    q(&mut g, &format!("CALL structure.plan({args}, store: 'd')"));
    for how in [args.to_string(), "dictionary: 'd'".to_string()] {
        let id = station_template(&mut g, &how);
        let base = format!("CALL structure.expand(of: '{id}', root: [{list}], {how}");
        let whole_r = q(&mut g, &format!("{base})"));
        let whole = own(&whole_r);
        assert!(end(&whole_r).complete_());
        // 7 rows an instance: the station, three parts, three edges.
        assert_eq!(whole.len(), roots.len() * 7);
        let root_col = col(&whole_r, "root");
        for limit in [1, 3, 6, 7, 8, 20, 279, 280, 1000] {
            let mut sizes = Vec::new();
            let mut slices_roots = Vec::new();
            let mut rows = Vec::new();
            let mut after = String::new();
            loop {
                let r = q(&mut g, &format!("{base}, limit: {limit}{after})"));
                let e = end(&r);
                let got = own(&r);
                sizes.push(got.len());
                slices_roots.push(
                    got.iter()
                        .map(|row| row[root_col].clone())
                        .collect::<Vec<_>>(),
                );
                rows.extend(got);
                match e.next {
                    Some(n) => after = format!(", after: {}", lit(&n)),
                    None => break,
                }
            }
            assert_eq!(rows, whole, "limit {limit}");
            assert!(
                sizes.iter().all(|&n| n <= limit && n > 0),
                "limit {limit}: {sizes:?}"
            );
            if limit >= 7 {
                // Whole instances: no root's rows in two slices.
                for (i, a) in slices_roots.iter().enumerate() {
                    for b in &slices_roots[i + 1..] {
                        assert!(a.iter().all(|r| !b.contains(r)), "limit {limit}: split");
                    }
                }
            }
        }
        // A root that is not an instance is refused at the first slice,
        // as one call for all of them would be, wherever it is.
        let parts = q(&mut g, "MATCH (p:Part) RETURN id(p) LIMIT 1").rows[0][0]
            .as_i64()
            .unwrap();
        let src =
            format!("CALL structure.expand(of: '{id}', root: [{list}, {parts}], {how}, limit: 3)");
        let e = match query::execute(&mut g, &src) {
            Ok(_) => panic!("{src}: a root that is not an instance was expanded"),
            Err(e) => e.to_string(),
        };
        assert!(e.contains("is not an instance"), "{e}");
    }
    // A chain's interior, in slices.
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION structure");
    q(&mut g, "CREATE (:A)");
    for i in 0..50 {
        q(&mut g, &format!("CREATE (:X {{i: {i}}})"));
    }
    q(&mut g, "CREATE (:B)");
    for a in 1..=51u64 {
        g.add_edge(a, a + 1, "H", vec![]).unwrap();
    }
    let base = "CALL structure.expand(of: 'chain:2', types: ['H']";
    let whole = own(&q(&mut g, &format!("{base})")));
    assert_eq!(whole.len(), 50 + 51);
    let (rows, ends) = follow(&mut g, &format!("{base}, limit: 13{{after}})"), &mut |_| {});
    assert_eq!(rows, whole);
    assert_eq!(ends.len(), 101usize.div_ceil(13));
}

/// `changes.release` says, as data, how many entries it released, whether
/// more are left to release and what the journal answers for now.
#[test]
fn release_says_how_much_it_released_and_whether_more_is_left_as_data() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION changes");
    for i in 0..20 {
        q(&mut g, &format!("CREATE (:N {{i: {i}}})"));
    }
    let top = g.revision();
    let entries = q(&mut g, "CALL changes.status()").rows[0][2]
        .as_i64()
        .unwrap();
    assert_eq!(entries, 20);
    let mut total = 0;
    loop {
        let r = q(
            &mut g,
            &format!("CALL changes.release(below: {top}, limit: 6)"),
        );
        assert_eq!(r.columns, ["released", "more", "oldest"]);
        let row = &r.rows[0];
        let n = row[0].as_i64().unwrap();
        total += n;
        assert_eq!(row[2], Value::Int(top as i64));
        let more = row[1] == Value::Bool(true);
        assert_eq!(more, r.message.unwrap().contains("more:"));
        if !more {
            break;
        }
        assert_eq!(n, 6);
    }
    assert_eq!(total, entries);
}

/// A search says which keeping of its space it searched and whether the
/// space is fresh, as data: from the record at a constant cost (`unknown`
/// where that cannot say), from a count where one was made; `fresh:
/// "require"` refuses as data.
#[test]
fn a_search_says_which_keeping_of_its_space_and_whether_it_is_fresh() {
    let mut g = Graph::memory();
    q(&mut g, "CREATE EXTENSION changes");
    q(&mut g, "CREATE EXTENSION vector");
    q(
        &mut g,
        "CALL vector.create(space: 's', dims: 2, labels: ['Doc'])",
    );
    let a = g
        .add_node(&["Doc".to_string()], vec![("t".into(), Value::from("a"))])
        .unwrap();
    q(
        &mut g,
        &format!("CALL vector.put(space: 's', ids: [{a}], vectors: [[1, 0]])"),
    );
    let search = "CALL vector.search(space: 's', vector: [1, 0])";
    let r = q(&mut g, search);
    assert_eq!(own(&r).len(), 1);
    let kept = {
        let s = q(&mut g, "CALL vector.spaces()");
        text(&own(&s)[0][col(&s, "kept")])
    };
    assert_eq!(end(&r).kept, Some(kept.clone()));
    assert_eq!(
        (end(&r).revision, end(&r).fresh),
        (None, Some(Freshness::Unknown))
    );
    q(&mut g, "CALL vector.complete(space: 's')");
    let since = {
        let s = q(&mut g, "CALL vector.spaces()");
        own(&s)[0][col(&s, "current_since")].as_i64().unwrap() as u64
    };
    let r = q(&mut g, search);
    assert_eq!(
        about(&end(&r)),
        (Some(kept.clone()), Some(since), Some(Freshness::Fresh))
    );
    // A change elsewhere: undetermined without a count, fresh with one.
    q(&mut g, "CREATE (:Other)");
    assert_eq!(end(&q(&mut g, search)).fresh, Some(Freshness::Unknown));
    let counted = format!("{}, counts: true)", search.trim_end_matches(')'));
    assert_eq!(end(&q(&mut g, &counted)).fresh, Some(Freshness::Fresh));
    // Its node changed: stale by a count, refused under require.
    g.set_node_prop(a, "t", Value::from("b")).unwrap();
    assert_eq!(end(&q(&mut g, &counted)).fresh, Some(Freshness::Stale));
    let req = format!("{}, fresh: 'require')", search.trim_end_matches(')'));
    let (e, msg) = refused(&mut g, &req, Reason::Stale);
    assert_eq!(about(&e), (Some(kept), Some(since), Some(Freshness::Stale)));
    assert!(msg.contains("not fresh"), "{msg}");
}

/// Every end row has every field, in the documented order, whatever the
/// procedure.
#[test]
fn every_end_row_has_the_same_fields_in_the_same_order() {
    let mut g = Graph::memory();
    graph(&mut g);
    q(&mut g, "CREATE EXTENSION changes");
    q(&mut g, "CREATE EXTENSION vector");
    q(&mut g, "CALL vector.create(space: 's', dims: 2)");
    q(&mut g, "CALL structure.colors(depth: 1, store: 'a')");
    let id = station_template(&mut g, "types: ['HAS'], labels: ['Station']");
    let root = stations(&mut g)[0];
    let order = [
        "answered",
        "complete",
        "next",
        "reason",
        "oldest",
        "watermark",
        "kept",
        "revision",
        "fresh",
    ];
    for src in [
        "CALL changes.since(revision: 0)".to_string(),
        "CALL changes.since(revision: 99999999)".to_string(),
        "CALL check.run(limit: 5)".to_string(),
        "CALL structure.colors(limit: 3)".to_string(),
        "CALL structure.read(name: 'a', limit: 3)".to_string(),
        format!(
            "CALL structure.expand(of: '{id}', root: {root}, types: ['HAS'], labels: ['Station'])"
        ),
        "CALL vector.spaces()".to_string(),
        "CALL vector.search(space: 's', vector: [1, 0])".to_string(),
    ] {
        let r = q(&mut g, &src);
        let json = r.rows.last().unwrap().last().unwrap().clone();
        let json = text(&json);
        let at: Vec<usize> = order
            .iter()
            .map(|k| {
                json.find(&format!("\"{k}\":"))
                    .unwrap_or_else(|| panic!("{src}: no {k} in {json}"))
            })
            .collect();
        assert!(at.windows(2).all(|w| w[0] < w[1]), "{src}: {json}");
        assert_eq!(json.matches("\":").count(), order.len(), "{src}: {json}");
    }
}
