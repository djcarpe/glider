//! Shared code for the benchmark binaries and their tests.

pub mod checks;
pub mod embed;
pub mod mfg;
pub mod structure;

/// A procedure's result without the end row and the `slice` column that a
/// procedure answering in slices adds (docs/EXTENSIONS.md, "Answers in
/// slices"); any other result as it is. The measurements count and read
/// the procedure's own rows.
/// In place, so that a measurement does not time a copy of the rows.
pub fn own_rows(mut r: glider::QueryResult) -> glider::QueryResult {
    if r.columns.last().map(String::as_str) == Some(glider::ext::slices::COLUMN) {
        r.rows.pop();
        for row in r.rows.iter_mut() {
            row.pop();
        }
        r.columns.pop();
    }
    r
}
