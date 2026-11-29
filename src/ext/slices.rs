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
//! | `kept` | the keeping of the kept record the answer read (16 hex digits, new whenever it is kept again); null for an answer not about one |
//! | `revision` | the revision the kept record reflects; for another answer in slices, the committed revision at its first slice; null where neither applies |
//! | `fresh` | `"fresh"`, `"stale"` or `"unknown"`: whether what the answer describes still holds now; null where it does not apply |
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
    /// `fresh: "require"` was asked and the kept record (or the vector
    /// space) is not known to be fresh; the end row's `fresh` says which.
    Stale,
    /// What the cursor continues is gone: a kept record kept again or
    /// dropped since the answer's first slice, or an `embed` run that
    /// cannot be carried on (another run replaced it or it ended, the graph
    /// or its sources changed since its last call, its last call failed
    /// after writing beside the database, or its working state is not this
    /// database object's). Either way: ask again without `after:`.
    Replaced,
    /// The kept record was kept by an earlier version that does not record
    /// what it holds, so no slice of it can be told to come from the same
    /// keeping as the one before: its answer is given only whole, and this
    /// one does not fit in one slice. Keep it again.
    KeepAgain,
    /// The answer's rows are in an order worked out from the graph at each
    /// call, its cursor names a place in that order, and the graph has
    /// changed since the answer's first slice: where the cursor stopped
    /// cannot be found in the order now. Ask again from the start.
    Moved,
}

impl Reason {
    pub const ALL: [Reason; 12] = [
        Reason::NotInstalled,
        Reason::Installed,
        Reason::Released,
        Reason::Cap,
        Reason::Cleared,
        Reason::Reset,
        Reason::Ahead,
        Reason::Restarting,
        Reason::Stale,
        Reason::Replaced,
        Reason::KeepAgain,
        Reason::Moved,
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
            Reason::Stale => "stale",
            Reason::Replaced => "replaced",
            Reason::KeepAgain => "keep_again",
            Reason::Moved => "moved",
        }
    }

    pub fn parse(s: &str) -> Option<Reason> {
        Reason::ALL.into_iter().find(|r| r.name() == s)
    }
}

/// Whether what an answer describes still holds for the database now
/// (the end row's `fresh`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Freshness {
    /// Nothing that matters to it has changed.
    Fresh,
    /// Something that matters to it has changed (or, for an answer in
    /// slices not about a kept record, the database moved during it).
    Stale,
    /// The engine cannot tell.
    Unknown,
}

impl Freshness {
    pub fn name(self) -> &'static str {
        match self {
            Freshness::Fresh => "fresh",
            Freshness::Stale => "stale",
            Freshness::Unknown => "unknown",
        }
    }

    pub fn parse(s: &str) -> Option<Freshness> {
        [Freshness::Fresh, Freshness::Stale, Freshness::Unknown]
            .into_iter()
            .find(|f| f.name() == s)
    }

    pub fn of(fresh: bool) -> Freshness {
        if fresh {
            Freshness::Fresh
        } else {
            Freshness::Stale
        }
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
    /// The keeping of the kept record (a colouring, a dictionary, a vector
    /// space) the answer read: 16 hex digits that change whenever it is
    /// kept again ([`keeping`]); None for an answer not about one.
    pub kept: Option<String>,
    /// For a kept record, the revision it reflects; for another answer in
    /// slices, the committed revision at its first slice.
    pub revision: Option<u64>,
    /// Whether what the answer describes still holds now.
    pub fresh: Option<Freshness>,
}

impl End {
    /// The last slice of an answer.
    pub fn complete() -> End {
        End {
            reason: None,
            next: None,
            oldest: None,
            watermark: None,
            kept: None,
            revision: None,
            fresh: None,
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
            ",\"oldest\":{},\"watermark\":{},\"kept\":",
            num(self.oldest),
            num(self.watermark)
        ));
        match &self.kept {
            Some(k) => write_json_string(k, &mut out),
            None => out.push_str("null"),
        }
        out.push_str(&format!(",\"revision\":{},\"fresh\":", num(self.revision)));
        match self.fresh {
            Some(f) => write_json_string(f.name(), &mut out),
            None => out.push_str("null"),
        }
        out.push('}');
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
        let text = |k: &str| match get(k)? {
            Json::Text(s) => Some(s.clone()),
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
        // Every field is present, null where it does not apply.
        for k in ["oldest", "watermark", "kept", "revision", "fresh"] {
            get(k)?;
        }
        let fresh = match get("fresh")? {
            Json::Null => None,
            Json::Text(s) => Some(Freshness::parse(s)?),
            _ => return None,
        };
        let end = End {
            reason,
            next,
            oldest: num("oldest"),
            watermark: num("watermark"),
            kept: text("kept"),
            revision: num("revision"),
            fresh,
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

/// What a table's end row says, without copying its rows; None when the
/// table does not end with one.
pub fn end_of(r: &QueryResult) -> Option<End> {
    if r.columns.last().map(String::as_str) != Some(COLUMN) {
        return None;
    }
    match r.rows.last()?.last()? {
        Value::Text(json) => End::parse(json),
        _ => None,
    }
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
    fnv(text.bytes())
}

fn fnv(bytes: impl Iterator<Item = u8>) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// The identity of one keeping of a kept record: a digest of what kind
/// it is, its name and its metadata record exactly as stored, which holds
/// the position it was kept at, so keeping it again (even with the same
/// content) gives another. As the end row's `kept`, 16 hex digits.
pub fn keeping(kind: &str, name: &str, record: &[u8]) -> u64 {
    fnv(kind
        .bytes()
        .chain([0])
        .chain(name.bytes())
        .chain([0])
        .chain(record.iter().copied()))
}

/// [`keeping`] as the end row writes it.
pub fn keeping_hex(k: u64) -> String {
    format!("{k:016x}")
}

/// The database as an answer in slices sees it at the start of a call:
/// its committed revision and a digest of the state it reads: its lineage
/// and committed revision, which name one committed state of one database
/// (D2), and a digest of the open transaction's records
/// ([`Graph::pending_digest`](crate::graph::Graph::pending_digest)), which
/// tells its pending writes from any others. Never positions alone: a
/// rollback hands the open transaction's positions out again, to other
/// writes, but not its records' content. Only the digest leaves the
/// database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Now {
    pub revision: u64,
    pub state: u64,
}

pub fn now(g: &crate::graph::Graph) -> Now {
    let revision = g.revision();
    let mut b = revision.to_be_bytes().to_vec();
    b.extend_from_slice(&g.pending_digest().to_be_bytes());
    b.extend_from_slice(&(g.log_end() - revision).to_be_bytes());
    b.extend_from_slice(&g.generation());
    Now {
        revision,
        state: fnv(b.into_iter()),
    }
}

/// What a sealed cursor says beside its position: whether it is sealed to
/// a keeping of a kept record (`kept`, `state` its [`keeping`]) or to the
/// state its answer's first slice read (`state` that [`Now`]'s digest),
/// whether an end row of the answer has already said `stale` (which every
/// later one then says too), and the revision its end row reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Start {
    pub kept: bool,
    pub stale: bool,
    pub state: u64,
    pub revision: u64,
    /// For an answer about a kept record whose rows are in an order worked
    /// out from the graph, once the record was stale: the state the graph
    /// was in ([`Now`]'s digest), which a continuation must find again.
    pub graph: Option<u64>,
}

/// The cursor a call hands out for its next slice: the position `next`
/// (what the procedure's `after:` takes), the digest of its question and
/// what it is sealed to, as text:
/// `<position>@<question>-<mode><state>-<revision>-<check>`, a whole
/// number position written `#<n>`, digests as 16 hex digits, the mode `k`
/// (a keeping) or `f` (a state), in capitals once the answer has been
/// stale, and `check` a digest of everything before it. A capital `K` of
/// an answer whose order is worked out from the graph is followed, after
/// the revision, by `.` and the graph's state digest.
pub fn seal(procedure: &str, a: &Args, next: &Value, to: &Start) -> Value {
    let pos = match next {
        Value::Int(n) => format!("#{n}"),
        Value::Text(t) => t.clone(),
        v => v.to_string(),
    };
    let body = format!(
        "{pos}@{:016x}-{}{:016x}-{}",
        digest(procedure, a),
        match (to.kept, to.stale) {
            (true, false) => 'k',
            (true, true) => 'K',
            (false, false) => 'f',
            (false, true) => 'F',
        },
        to.state,
        to.revision
    );
    let body = match to.graph {
        Some(g) => format!("{body}.{g:016x}"),
        None => body,
    };
    let check = fnv(body.bytes());
    Value::Text(format!("{body}-{check:016x}"))
}

/// 16 lowercase hex digits, as [`seal`] writes them (and only so: a digest
/// retyped in capitals is a changed cursor).
fn hex16(d: &str) -> Option<u64> {
    if d.len() != 16 || !d.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    u64::from_str_radix(d, 16).ok()
}

/// Whether `t` is meant as a cursor [`seal`] made: after its last `@`, 16
/// hex digits and a `-`. A position a caller builds has no such tail.
fn looks_sealed(t: &str) -> bool {
    t.rsplit_once('@').is_some_and(|(_, rest)| {
        rest.len() > 17
            && rest.as_bytes()[..16].iter().all(u8::is_ascii_hexdigit)
            && rest.as_bytes()[16] == b'-'
    })
}

/// A cursor's parts: position, question digest and what it is sealed to;
/// None unless every part is well formed and its check digest, over all of
/// them, holds.
fn parse_cursor(t: &str) -> Option<(&str, u64, Start)> {
    let (body, check) = t.rsplit_once('-')?;
    if hex16(check)? != fnv(body.bytes()) {
        return None;
    }
    let (pos, rest) = body.rsplit_once('@')?;
    let mut parts = rest.splitn(3, '-');
    let q = hex16(parts.next()?)?;
    let s = parts.next()?;
    let (kept, stale) = match s.as_bytes().first()? {
        b'k' => (true, false),
        b'K' => (true, true),
        b'f' => (false, false),
        b'F' => (false, true),
        _ => return None,
    };
    let state = hex16(s.get(1..)?)?;
    let last = parts.next()?;
    let (revision, graph) = match last.split_once('.') {
        Some((r, g)) if kept && stale => (r, Some(hex16(g)?)),
        Some(_) => return None,
        None => (last, None),
    };
    if revision.is_empty() || !revision.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((
        pos,
        q,
        Start {
            kept,
            stale,
            state,
            revision: revision.parse().ok()?,
            graph,
        },
    ))
}

/// The arguments a procedure runs with, `after:` unsealed, and what the
/// cursor was sealed to. A cursor [`seal`] made is honoured only for the
/// question it was issued for, and only as it was given: asked with other
/// arguments it is misuse, and changed in any character (cut short,
/// retyped, its parts mixed with another's) it is malformed; both are
/// errors. Every part that decides what the next slice says (where it
/// starts, what it is sealed to, whether the answer was already stale) is
/// under one check digest. An `after:` that is not such a cursor is a
/// position the caller chose and is taken as it is, sealed to nothing
/// (these procedures' positions are in one database's records; see
/// docs/EXTENSIONS.md, "What a cursor is good for").
pub fn unseal(procedure: &str, a: &Args) -> crate::graph::Result<(Args, Option<Start>)> {
    let Some(Value::Text(t)) = a.get("after") else {
        return Ok((a.clone(), None));
    };
    let Some((pos, q, start)) = parse_cursor(t) else {
        if looks_sealed(t) {
            return Err(crate::graph::Error::Msg(format!(
                "after: '{t}' is not a cursor this database gave as it was given (it was cut short or changed); pass back the end row's next exactly, or ask from the start without after:"
            )));
        }
        return Ok((a.clone(), None));
    };
    if q != digest(procedure, a) {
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
    Ok((out, Some(start)))
}

/// Finish an answer in slices: say in its end row what it is true of, and
/// seal the next slice's position in the end row and in its message
/// (where the message names it after `after: `), so that what a caller is
/// handed, by either, continues only this question and only what this
/// slice read.
///
/// An end row that names a keeping (`kept`) is about a kept record: the
/// procedure has said its revision and freshness, and the cursor is sealed
/// to that keeping (a continuation of another keeping is refused, by the
/// procedure, as [`Reason::Replaced`]). Any other answer in slices is
/// sealed to the state its first slice read, `now` at the start of that
/// call: its end row's `revision` is the committed revision then, and
/// `fresh` is `fresh` while the database has not moved since, `stale` once
/// it has (its slices may then describe two states: ask again from the
/// start for one).
pub fn close(r: &mut QueryResult, procedure: &str, a: &Args, start: Option<Start>, now: Now) {
    close_ordered(r, procedure, a, start, now, false)
}

/// [`close`] for an answer whose rows are in an order worked out from the
/// graph at each call (`ordered`): a cursor about a kept record that has
/// been stale then also carries the graph's state, so that a continuation
/// can tell whether the order it stopped in is still the order (it is
/// [`Reason::Moved`] otherwise; see [`moved`]).
pub fn close_ordered(
    r: &mut QueryResult,
    procedure: &str,
    a: &Args,
    start: Option<Start>,
    now: Now,
    ordered: bool,
) {
    let Some(mut end) = end_of(r) else { return };
    if !end.answered() {
        return;
    }
    // Once an end row of the answer said stale, every later one does: a
    // slice that read another state stays in the answer whatever the state
    // is now.
    let was_stale = start.is_some_and(|s| s.stale);
    let to = match &end.kept {
        Some(k) => {
            if was_stale && start.is_some_and(|s| s.kept) {
                end.fresh = Some(Freshness::Stale);
            }
            let stale = end.fresh != Some(Freshness::Fresh);
            Start {
                kept: true,
                stale,
                state: hex16(k).unwrap_or(0),
                revision: end.revision.unwrap_or(0),
                graph: (ordered && stale).then(|| start.and_then(|s| s.graph).unwrap_or(now.state)),
            }
        }
        None => {
            let first = match start {
                Some(s) if !s.kept => s,
                _ => Start {
                    kept: false,
                    stale: false,
                    state: now.state,
                    revision: now.revision,
                    graph: None,
                },
            };
            let stale = first.stale || first.state != now.state;
            end.revision = Some(first.revision);
            end.fresh = Some(Freshness::of(!stale));
            Start { stale, ..first }
        }
    };
    if let Some(next) = end.next.clone() {
        let token = seal(procedure, a, &next, &to);
        let raw = match &next {
            Value::Text(t) => t.clone(),
            v => v.to_string(),
        };
        if let (Some(m), Value::Text(tok)) = (r.message.as_mut(), &token) {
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
        end.next = Some(token);
    }
    set_end(r, &end);
}

/// Whether a continuation of an answer whose rows are in an order worked
/// out from the graph at each call would read another order than the
/// slices before it: the graph's state is not the one they read (for an
/// answer not about a kept record, the state its first slice read; for
/// one about a kept record, the state the cursor carries once the record
/// was stale, or else a record that was fresh and is not now), or a slice
/// before already read another one. Such a continuation is refused as
/// [`Reason::Moved`]: a place in a list cannot be found again in another
/// list.
pub fn moved(start: &Start, now: Now, fresh_now: Option<bool>) -> bool {
    if start.kept {
        match start.graph {
            Some(g) => g != now.state,
            None => start.stale || fresh_now == Some(false),
        }
    } else {
        start.stale || start.state != now.state
    }
}

/// Replace a table's end row with `end`.
pub fn set_end(r: &mut QueryResult, end: &End) {
    if let Some(last) = r.rows.last_mut().and_then(|row| row.last_mut()) {
        *last = Value::Text(end.json());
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
            End {
                kept: Some(keeping_hex(keeping("colouring", "a", b"x"))),
                revision: Some(12),
                fresh: Some(Freshness::Stale),
                ..End::cannot(Reason::Stale, None)
            },
            End {
                revision: Some(5),
                fresh: Some(Freshness::Unknown),
                ..End::more(Some(Value::Text("node:7".into())))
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
            r#"{"answered":true,"complete":true,"next":null,"reason":null,"oldest":null,"watermark":null,"kept":null,"revision":null,"fresh":null}"#
        );
        for r in Reason::ALL {
            assert_eq!(Reason::parse(r.name()), Some(r));
        }
    }

    #[test]
    fn a_cursor_reads_back_what_it_is_sealed_to() {
        let a = Args(vec![("name".into(), Value::Text("x".into()))]);
        for (next, to) in [
            (
                Value::Int(42),
                Start {
                    kept: true,
                    stale: false,
                    state: 7,
                    revision: 3,
                    graph: None,
                },
            ),
            (
                Value::Text("p-q@r".into()),
                Start {
                    kept: false,
                    stale: true,
                    state: u64::MAX,
                    revision: 0,
                    graph: None,
                },
            ),
            (
                Value::Int(9),
                Start {
                    kept: true,
                    stale: true,
                    state: 5,
                    revision: 2,
                    graph: Some(0xabc),
                },
            ),
        ] {
            let tok = seal("read", &a, &next, &to);
            let mut asked = a.clone();
            asked.0.push(("after".into(), tok));
            let (args, start) = unseal("read", &asked).unwrap();
            assert_eq!(args.get("after"), Some(&next));
            assert_eq!(start, Some(to));
        }
    }
}
