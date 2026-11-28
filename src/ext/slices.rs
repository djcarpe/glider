//! The end of an answer given in slices: one shape, as data, for every
//! procedure that answers a piece at a time (`changes.since`, `check.run`,
//! and the slice-taking procedures of `structure`).
//!
//! Such a procedure's table has its own columns followed by one more,
//! [`COLUMN`] (`slice`), and its rows are its own rows followed by exactly
//! one *end row*. The end row is the only row whose `slice` is not null:
//! every other column of it is null, and `slice` holds a JSON object with
//! these fields, always all of them, in this order:
//!
//! | field | value |
//! |---|---|
//! | `answered` | `false` when the procedure cannot answer the question (then there are no other rows), else `true` |
//! | `complete` | `true` when this slice ends the answer: with the slices before it, it is the whole answer |
//! | `next` | what to pass as `after:` (with the same other arguments) for the next slice, or null when there is none |
//! | `reason` | null when answered; otherwise one of [`Reason`]'s names |
//! | `oldest` | the journal only: the oldest revision it can answer for, where there is one; null otherwise |
//! | `watermark` | the journal only: the committed revision the answer is complete up to; null otherwise |
//!
//! An empty answer is `answered: true, complete: true` with no other rows;
//! a question that cannot be answered is `answered: false` with a reason,
//! and its table has *none of the procedure's own columns*: `slice` is its
//! only column and the end row its only row ([`cannot`]). A caller that
//! reads the procedure's columns by name and ignores the end row then
//! fails to find them, instead of reading "nothing" as an empty answer.
//! The two differ in the data, never only in a message. A bad argument is
//! still an error. The message beside the table says the same in words;
//! its wording is not part of the contract.

use super::Args;
use crate::query::QueryResult;
use crate::value::{write_json_string, Value};

/// The column that marks the end row.
pub const COLUMN: &str = "slice";

/// Why a question cannot be answered: a fixed set, named in the end row's
/// `reason`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// There is no journal in the committed state: it is not installed, or
    /// it is installed only by the open transaction.
    NotInstalled,
    /// The revision is before the journal was installed.
    Installed,
    /// Changes at or below `oldest` were released.
    Released,
    /// The cap pushed out changes at or below `oldest`.
    Cap,
    /// The graph was cleared (or written in bulk) at `oldest`; everything
    /// before must be rebuilt.
    Cleared,
    /// The journal's state was lost and it started again at `oldest`.
    Reset,
    /// The revision is past the committed revision (the end of the log
    /// does not count: an open transaction's positions are not revisions).
    Ahead,
    /// Positions went back (a copy of a later state, another line of
    /// history): the journal is forgetting what it holds and answers
    /// nothing until it starts again.
    Restarting,
    /// What the cursor continues is gone: for `embed`, the run it
    /// continues cannot be carried on (another run replaced it or it
    /// ended, the graph or its sources changed since its last call, its
    /// last call failed, or its working state is not this database
    /// object's). Ask again from the start, without `after:`.
    Replaced,
}

impl Reason {
    pub const ALL: [Reason; 9] = [
        Reason::NotInstalled,
        Reason::Installed,
        Reason::Released,
        Reason::Cap,
        Reason::Cleared,
        Reason::Reset,
        Reason::Ahead,
        Reason::Restarting,
        Reason::Replaced,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Reason::NotInstalled => "not_installed",
            Reason::Installed => "installed",
            Reason::Released => "released",
            Reason::Cap => "cap",
            Reason::Cleared => "cleared",
            Reason::Reset => "reset",
            Reason::Ahead => "ahead",
            Reason::Restarting => "restarting",
            Reason::Replaced => "replaced",
        }
    }

    pub fn parse(s: &str) -> Option<Reason> {
        Reason::ALL.into_iter().find(|r| r.name() == s)
    }
}

/// What the end row says.
#[derive(Clone, Debug, PartialEq)]
pub struct End {
    /// Some: the question cannot be answered, and why.
    pub reason: Option<Reason>,
    /// What to pass as `after:` for the next slice; None: there is none.
    pub next: Option<Value>,
    pub oldest: Option<u64>,
    pub watermark: Option<u64>,
}

impl End {
    /// The last slice of an answer.
    pub fn complete() -> End {
        End {
            reason: None,
            next: None,
            oldest: None,
            watermark: None,
        }
    }

    /// A slice with more to follow from `next`; or the last one when
    /// `next` is None.
    pub fn more(next: Option<Value>) -> End {
        End {
            next,
            ..End::complete()
        }
    }

    /// The question cannot be answered.
    pub fn cannot(reason: Reason, oldest: Option<u64>) -> End {
        End {
            reason: Some(reason),
            oldest,
            ..End::complete()
        }
    }

    pub fn answered(&self) -> bool {
        self.reason.is_none()
    }

    pub fn complete_(&self) -> bool {
        self.answered() && self.next.is_none()
    }

    /// The JSON object the end row holds.
    pub fn json(&self) -> String {
        let num = |v: Option<u64>| v.map_or("null".to_string(), |v| v.to_string());
        let mut out = format!(
            "{{\"answered\":{},\"complete\":{},\"next\":",
            self.answered(),
            self.complete_()
        );
        match &self.next {
            Some(v) => v.write_json(&mut out),
            None => out.push_str("null"),
        }
        out.push_str(",\"reason\":");
        match self.reason {
            Some(r) => write_json_string(r.name(), &mut out),
            None => out.push_str("null"),
        }
        out.push_str(&format!(
            ",\"oldest\":{},\"watermark\":{}}}",
            num(self.oldest),
            num(self.watermark)
        ));
        out
    }

    /// Read an end row's JSON back.
    pub fn parse(json: &str) -> Option<End> {
        use crate::value::{parse_json, Json};
        let j = parse_json(json).ok()?;
        if !matches!(j, Json::Object(_)) {
            return None;
        }
        let get = |k: &str| j.get(k);
        let num = |k: &str| match get(k)? {
            Json::Int(n) if *n >= 0 => Some(*n as u64),
            _ => None,
        };
        let reason = match get("reason")? {
            Json::Null => None,
            Json::Text(s) => Some(Reason::parse(s)?),
            _ => return None,
        };
        let next = match get("next")? {
            Json::Null => None,
            j => Some(j.to_value()),
        };
        let end = End {
            reason,
            next,
            oldest: num("oldest"),
            watermark: num("watermark"),
        };
        let flag = |k: &str| match get(k)? {
            Json::Bool(b) => Some(*b),
            _ => None,
        };
        (flag("answered")? == end.answered() && flag("complete")? == end.complete_()).then_some(end)
    }
}

/// Add the `slice` column and the end row to a procedure's table.
pub fn finish(r: &mut QueryResult, end: &End) {
    for row in r.rows.iter_mut() {
        row.push(Value::Null);
    }
    let width = r.columns.len();
    r.columns.push(COLUMN.to_string());
    let mut last = vec![Value::Null; width];
    last.push(Value::Text(end.json()));
    r.rows.push(last);
}

/// The whole result of a question that cannot be answered: no column but
/// `slice`, no row but the end row, and the message that says why.
pub fn cannot(end: &End, message: Option<String>) -> QueryResult {
    debug_assert!(!end.answered());
    let mut r = QueryResult::table(Vec::new(), Vec::new());
    r.message = message;
    finish(&mut r, end);
    r
}

/// A procedure's own rows (without the `slice` column) and what its end
/// row says; None when the table does not have the shape.
pub fn split(r: &QueryResult) -> Option<(Vec<Vec<Value>>, End)> {
    let at = r.columns.iter().position(|c| c == COLUMN)?;
    if at + 1 != r.columns.len() {
        return None;
    }
    let (last, rows) = r.rows.split_last()?;
    let Value::Text(json) = last.get(at)? else {
        return None;
    };
    if last[..at].iter().any(|v| *v != Value::Null) {
        return None;
    }
    let mut own = Vec::with_capacity(rows.len());
    for row in rows {
        if row.get(at) != Some(&Value::Null) {
            return None;
        }
        own.push(row[..at].to_vec());
    }
    Some((own, End::parse(json)?))
}

// ------------------------------------------------- cursors for a question

/// A digest of a call's question: the procedure and every argument but
/// `after:` and `limit:` (which say where and how much, not what), by
/// name, values as JSON. The same on every tier and toolchain.
pub fn digest(procedure: &str, a: &Args) -> u64 {
    let mut args: Vec<(&String, &Value)> =
        a.0.iter()
            .filter(|(k, _)| k != "after" && k != "limit")
            .map(|(k, v)| (k, v))
            .collect();
    args.sort_by(|x, y| x.0.cmp(y.0));
    let mut text = procedure.to_string();
    for (k, v) in args {
        text.push('\0');
        text.push_str(k);
        text.push('=');
        v.write_json(&mut text);
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// The cursor a call hands out for its next slice: the position `next`
/// (what the procedure's `after:` takes) and the digest of its question,
/// as text: `<position>@<digest>`, a whole number written `#<n>`.
pub fn seal(procedure: &str, a: &Args, next: &Value) -> Value {
    let pos = match next {
        Value::Int(n) => format!("#{n}"),
        Value::Text(t) => t.clone(),
        v => v.to_string(),
    };
    Value::Text(format!("{pos}@{:016x}", digest(procedure, a)))
}

/// The arguments a procedure runs with, `after:` unsealed. A cursor
/// [`seal`] made is honoured only for the question it was issued for:
/// asked with other arguments it is misuse, an error. An `after:` that is
/// not such a cursor is a position the caller chose and is taken as it
/// is (these procedures' positions are in one database's records; see
/// docs/EXTENSIONS.md, "What a cursor is good for").
pub fn unseal(procedure: &str, a: &Args) -> crate::graph::Result<Args> {
    let Some(Value::Text(t)) = a.get("after") else {
        return Ok(a.clone());
    };
    let Some((pos, d)) = t.rsplit_once('@') else {
        return Ok(a.clone());
    };
    if d.len() != 16 || !d.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(a.clone());
    }
    if u64::from_str_radix(d, 16).ok() != Some(digest(procedure, a)) {
        return Err(crate::graph::Error::Msg(format!(
            "after: '{t}' continues another question (other arguments than the call that gave it); pass it back with the same arguments, or ask from the start without after:"
        )));
    }
    let value = match pos.strip_prefix('#').and_then(|n| n.parse::<i64>().ok()) {
        Some(n) => Value::Int(n),
        None => Value::Text(pos.to_string()),
    };
    let mut out = a.clone();
    for (k, v) in out.0.iter_mut() {
        if k == "after" {
            *v = value.clone();
        }
    }
    Ok(out)
}

/// Seal the next slice's position in a result's end row and in its
/// message (where the message names it after `after: `), so that what a
/// caller is handed, by either, continues only this question.
pub fn seal_result(r: &mut QueryResult, procedure: &str, a: &Args) {
    let Some((_, end)) = split(r) else { return };
    let Some(next) = end.next.clone() else { return };
    let token = seal(procedure, a, &next);
    let Value::Text(tok) = &token else { return };
    let raw = match &next {
        Value::Text(t) => t.clone(),
        v => v.to_string(),
    };
    if let Some(m) = r.message.as_mut() {
        // The quoting the message used, or single quotes for a number,
        // which the cursor no longer is.
        for (pat, q) in [
            (format!("after: \"{raw}\""), '"'),
            (format!("after: '{raw}'"), '\''),
            (format!("after: {raw}"), '\''),
        ] {
            if let Some(at) = m.find(&pat) {
                m.replace_range(at..at + pat.len(), &format!("after: {q}{tok}{q}"));
                break;
            }
        }
    }
    let sealed = End {
        next: Some(token),
        ..end
    };
    if let Some(last) = r.rows.last_mut().and_then(|row| row.last_mut()) {
        *last = Value::Text(sealed.json());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_end_row_reads_back_as_written() {
        for end in [
            End::complete(),
            End::more(Some(Value::Text("node:7".into()))),
            End::more(Some(Value::Int(42))),
            End::cannot(Reason::Released, Some(1234)),
            End::cannot(Reason::NotInstalled, None),
            End {
                watermark: Some(99),
                oldest: Some(3),
                ..End::complete()
            },
        ] {
            assert_eq!(End::parse(&end.json()), Some(end.clone()), "{}", end.json());
            let mut r = QueryResult::table(
                vec!["a".into(), "b".into()],
                vec![vec![Value::Int(1), Value::Null]],
            );
            finish(&mut r, &end);
            let (rows, back) = split(&r).unwrap();
            assert_eq!(rows, vec![vec![Value::Int(1), Value::Null]]);
            assert_eq!(back, end);
        }
        assert_eq!(
            End::complete().json(),
            r#"{"answered":true,"complete":true,"next":null,"reason":null,"oldest":null,"watermark":null}"#
        );
        for r in Reason::ALL {
            assert_eq!(Reason::parse(r.name()), Some(r));
        }
    }
}
