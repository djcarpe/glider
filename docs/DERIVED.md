# Derived data

A graph is worth more with things computed from it: a full-text index, a
ranking, the communities it falls into, the shapes that repeat in it, a
vector per node to search by likeness. This note is the design for holding
those things inside a glider database without ever confusing them with the
graph.

It is a plan and a contract. Each section says what must be true when it is
built; the sections marked *built* say what is. Slices are listed at the end.

## The line between the graph and what is derived from it

Nodes, edges, labels, edge types and properties are the graph. They are the
only authority on what exists, what it is called and how it is connected.
Everything below is *derived*: it can be thrown away and computed again, and
when it disagrees with the graph the graph is right.

Two kinds of derived data exist, and the difference matters when rebuilding:

- **Computed** data comes from the graph alone: colours, classes, templates,
  communities, a structural embedding. The engine can rebuild it by itself.
- **Supplied** data comes from outside, about something in the graph: a
  vector an application made by running a text model over a node's
  description. The engine cannot recompute it. It can say exactly which
  entries no longer match their source, and the application supplies them
  again.

## Rules

These hold for every procedure in this note. They are numbered because the
tests cite them.

- **D1. The graph is never changed on its own account.** Nothing here adds,
  merges, deletes or relabels a node or an edge. A procedure that finds two
  nodes that look the same reports them. Two things being structurally alike,
  or having vectors that lie close together, is not evidence that they are
  one thing. A procedure writes a node property only when the caller names
  it with `write:`, as the built-in algorithms already do.
- **D2. A database has a revision.** `revision` is a 64-bit number that grows
  with every committed transaction that changed something: it never stays
  still across a change. It does not grow with an empty commit, a write that
  changes nothing, a checkpoint, a reopen, a restore or loading an image; it
  never goes back across saving and loading one; it may also grow when
  a transaction's operations cancel each other out. It is durable. A replica
  that has replayed the same transactions reports the same revision. With
  `generation` (the lineage) it names one state along one line of history:
  the engine has one writer per lineage, but a copy that is restored and then
  written to is a second line, and can share a pair with its source or with
  another copy. Derived data kept inside the database is restored with its
  copy and carries on with it, so it stays right; a consumer outside the
  database that keys what it keeps by the pair must treat a restore as a new
  source. A build that predates revisions must not be able to leave it
  behind: either that build advances it too, or it refuses the file.
- **D3. Derived data says what it was derived from.** Every derived record
  carries the revision it was computed at, and every named set of them (an
  index, a vector space, a partition) carries its algorithm, its
  configuration and a version of the code that wrote it.
- **D4. Staleness is reported, never hidden.** A read of derived data states
  the revision it reflects and whether its sources have changed since. With
  `fresh: "require"` a stale read is an error instead. The engine never
  answers from derived data it knows to be stale while saying nothing.
- **D5. No write goes unnoticed.** Every committed change to a node or an
  edge, by any path (a query, the graph API, a bulk load, an import, a
  replayed operation, `CLEAR`), either reaches the installed extensions
  inside the writing transaction or marks their derived state as needing a
  rebuild. No path does neither.
- **D6. Everything is bounded and can be cut into pieces.** Every procedure
  obeys the statement's time and step budget, takes its memory from
  `algorithm_memory()` and spills or refuses past it, and returns within the
  result caps. Work over a whole graph can be asked for in slices (`after:`
  and `limit:`, or an explicit list of nodes), so a caller can let other
  statements through between slices and stop when it likes. A stopped
  procedure leaves nothing half-written.
- **D7. The same question has the same answer.** The same database state and
  the same arguments give the same result, byte for byte, on the in-memory
  and paged tiers. Results that are partitions, hashes or orderings
  (colours, classes, templates, duplicates, path patterns) are also the same
  for two databases that hold the same data under different node ids, when
  the caller names the property that identifies a node with `identity:`.
  Floating-point results agree across such databases to a stated tolerance.
  Anything random takes a `seed:` and uses the engine's own generator.
- **D8. The engine's standing rules apply.** No dependencies. No recursion
  over data. No threads. No clock in a result: a time, when one is recorded,
  is supplied by the caller. Everything builds for wasm.
- **D9. A database that uses none of this pays for none of it** and behaves
  as before, with two exceptions that are improvements: `STATS` reports the
  revision, and `CALL` honours the statement budget.
- **D10. An identity is never built only from something a rollback, a
  recovery or a copy can hand out again.** Log positions are handed out
  again: a rolled-back transaction's to the next one, a crashed one's to
  the writes after recovery, a copy's to whatever it is written with. So
  whatever says "the same state" or "the same keeping" (a cursor's seal, a
  `kept`) is built from content (records written, what was kept) together
  with a committed revision and the lineage, never from positions alone.
  Two states or keepings that can differ never share an identity; where
  the engine cannot tell, it says so (`stale`, `replaced`, `keep_again`),
  never "fresh" or "the same". The limit is D2's: a committed revision of
  one lineage is taken to name one state, which a restored copy written
  to breaks, and so does a power loss under the default `sync: normal`,
  which can lose acknowledged commits while keeping the lineage, so a
  cursor taken before it may continue as fresh over another committed
  state at the same revision.

## Revision (*built*)

`STATS` reports `revision` (an integer) and `generation` (32 hex digits, all
zeros for a memory graph that has no log). `Graph::revision()` is the same
number for a library caller; it reads a field and costs nothing.

**The revision is the committed position of the write-ahead log**: the byte
offset just past the last committed transaction's marker. No new field is
stored and the file format is unchanged.

- *Grows with every change.* Every change goes through one logged operation,
  and a transaction that logged anything writes a commit marker, so the
  position moves forward. Positions are bytes, so the number is not dense.
  The test is per operation, not per transaction: a statement that sets a
  value and sets it back, or `CALL context.index()` over an index that is
  already current, moves the revision although nothing ends up different.
  The guarantee runs one way: if the state changed, the revision moved.
- *Holds for everything else.* An operation that would change nothing (a
  property set to the value it has, compared exactly, so `1` and `1.0`
  differ; an absent property or label removed; a label or an index that is
  already there; an extension writing what it holds) is no longer written to
  the log, and a node write that changed nothing calls no extension hooks.
  (A property set to its own value still rewrites the record, so the page
  cache sees the same accesses it always did; only the log is spared.)
  A commit that logged nothing writes no marker. A rollback or a failed
  statement cuts the log back to the last commit. Checkpoints, `COMPACT`,
  closing and reopening and reads do not write to the log. `CLEAR` always
  counts as a change.
- *Durable.* A checkpoint records the position in the superblock and reopen
  resumes there, whether or not any log segment is left; recovery after a
  crash ends at the last commit marker.
- *The same on a replica.* Replicas, file or memory, are made of a base taken
  at a log position and the log shipped after it, at the same positions, so
  a restore reports the position it replayed to: the source's revision at
  that point, and an earlier one for an earlier point.
- *Memory graphs.* With a log (`enable_log`), the revision is that log's
  position. Without one, the graph counts the bytes a log would have written
  for the same transactions, so it reports the same revision a logged graph
  or a file reports for the same history, and a log enabled later starts
  there instead of at 0, so enabling a log does not move the revision back. That number lives and dies with the graph object: it is as durable
  as the graph is, which is not at all.
- *Loading an image* (`Graph::from_bytes`, how a host without a
  filesystem reopens a database) gives a graph with no lineage at the
  image's revision: a file's image is its state at its last checkpoint and
  carries that checkpoint's revision; a memory graph's snapshot image
  carries the revision it was taken at; a memory graph without a log
  cannot write an image, and once given one its positions carry on from
  what it counted, so its image carries that. Writes on the copy carry on
  above it. (The revision slice decided that such a graph starts at 0; the
  change journal's review showed why that is wrong: a journal or a kept
  colouring inside the image holds the source's positions, and a copy that
  started again below them answered "nothing changed" for a change.
  `a_database_loaded_from_an_image_carries_on_from_the_images_revision`
  in `tests/revision.rs` failed before and passes now.) A legacy image
  is migrated into a new database by `import_legacy`, which counts from 0
  as any new database does.
- *Bulk load* builds a new file without the log. It checkpoints the loaded
  pages, then logs one record (the id counters it set) and checkpoints
  again, so a loaded database is past 0. A crash between the two reopens the
  loaded data at revision 0, as a load did before revisions (and an
  interrupted load is to be deleted and run again); a crash never leaves the
  empty file past 0.
- *Older builds cannot leave it behind.* They log every operation they
  apply, including the ones that change nothing, commit with a marker, keep
  the position in the superblock across checkpoints, and carry it through
  segment deletion and `CLEAR` exactly as this build does. Their revision
  may grow where this build's would not, which D2 allows. Their migration
  and bulk load create new files with new generations. So no format bump
  was needed.

With `generation`, `(generation, revision)` names one committed state along
one line of history. A restore keeps the source's generation and its log
positions, so a copy restored to a point and then written to carries on at
the source's positions: once it is written to, it is a second line, and it
can reach a pair the source (or another copy) also reaches with different
data. What is guaranteed around a restore:

- the restored copy reports the revision of the point restored to, and its
  first change takes it past that point;
- derived data kept inside the database (an extension's keyspace, anything a
  later slice stores beside the graph) is restored with the copy and follows
  the copy's own writes, so inside one database it agrees with that
  database's graph whatever happens to the source;
- a consumer outside the database that keys what it keeps by the pair must
  treat a restored database as a new source, and must not assume a pair it
  has seen on one copy means the same state on another.

Decided: a restored database keeps its generation. Taking a new one at its
first change would make the pair unique across copies, but replication lays
out what it ships by generation, so a copy that was restored and then
written would have to ship a whole base before it could ship anything else.
The pair therefore stays what the list above says it is, and a cursor
continued on a copy of the same lineage that has been written differently
from its source is not caught ("What a cursor is good for" in
`docs/EXTENSIONS.md`). If something outside a database ever needs to tell
such copies apart, the way to do it without touching replication is a
second id, minted when a restored copy is first written, beside the
generation.

## Positions handed out, and the shape of answers in slices (*built*)

*Built (G18). Shown by `tests/watermarks.rs`; the contract is in
`docs/EXTENSIONS.md`, "Answers in slices".*

Two faults found when the first language binding was built on `changes`,
`check` and `structure`: `changes.since` handed out a watermark taken from
the end of the log, which inside an open transaction is ahead of the
committed revision, so after a rollback and later commits a caller asking
from it was given an answer that left out committed changes, with no
error (`a_watermark_taken_inside_a_rolled_back_transaction_misses_no_committed_change`
failed before, 22 of 41 committed changes missed, and passes now); and
where the next slice starts, whether an answer is complete, the journal's
floor and its watermark were only in the prose of a message, while "cannot
answer" was an error that aborted a binding's transaction.

What is true now:

- **A position handed to a caller is never past the committed revision.**
  `changes.since` (and `changes::answer`, `since`, `status`, `oldest`,
  `answers`) read the committed state of the journal
  (`Graph::ext_get_committed`, `ext_scan_after_committed`: the extension
  tree at the root the last commit left, whose pages an open transaction
  never writes in place and frees only when it commits; no extra cost, and
  the same read outside a transaction). Inside an open transaction with
  pending writes they answer about committed changes only, as if it were
  not open: a pending change is not listed, the watermark is the committed
  revision, and a revision past it is answered `ahead` whatever the end of
  the log. Reading the committed state is what makes this exact: a pending
  write replaces an id's committed entry in the open view, and a list that
  merely left out pending entries would leave out that id's committed
  change too.
- **A watermark is its answer's first slice's.** The end row's `next`
  carries it (`kind:id:watermark`) and the last slice reports the least of
  it and the committed revision: a change committed between two slices to
  an id the cursor has passed is then listed by the next question from the
  watermark, where before a caller taking the last slice's revision lost
  it (`the_watermark_of_an_answer_in_slices_is_its_first_slices`). The
  message gives the same cursor (since the review's second pass; a bare
  `kind:id` is refused).
- **Every other place, with a transaction open and pending, then rolled
  back, then overtaken by later commits**
  (`no_position_handed_out_is_past_the_committed_revision_through_a_rollback`):

  | place | what it hands out or compares | now |
  |---|---|---|
  | `changes.since`, `changes::since`, `changes::answer` | a watermark; rows' positions | committed state, bounded by the revision (changed) |
  | `changes.status`, `changes::status`, `changes::oldest` | the floor (`oldest`), `revision` | committed state (changed); `revision` was already the committed one. The floor is a bound, not a watermark: set inside a transaction, it lies below the revision that transaction committed at, so every committed revision at or above it can be asked about |
  | `changes::answers` | yes or no for a revision | committed state, as `since` (changed) |
  | `changes::changed`, `changed_any`, `entry` | yes or no, no position | the open view, bounded by the log's end, unchanged: they compare positions recorded inside the database (a kept colouring's), which roll back with the transaction that wrote them, and must see that transaction's own writes |
  | `changes.release`, `changes.cap` | the floor in their message | unchanged: writes, which roll back with the floor they set; a floor too high only makes a caller ask later |
  | kept colourings: `structure.stored`, `read`, `classes(colors:)`; kept dictionaries: `structure.dictionaries`, `plan(dictionary:)` | the revision a record was computed at | the record's position, or the committed revision when it was kept by the open transaction (changed, `shown_at`); a record kept and committed by one transaction says the position inside it where it was made, below the revision it committed at, from which `since` lists exactly what it does not reflect |
  | their freshness (`is_fresh`) | yes or no | unchanged: by `changed_any` or the extension's own stretch of log, in the open view; stale while the open transaction has changed a node, fresh again after its rollback, stale once later commits change one |
  | `check.run` (`derived`, the journal's check) | nothing positional; compares entries and the floor with the log's end | unchanged: the open transaction's entries are not faults, and a rollback takes them away |
  | `changes::open_floor`, `newest_open` (added for `vector`) | a floor and a newest position, for judging only | the open view, like `changed_any`; never handed to a caller as a number |
  | `vector`: a vector's staleness (`Judge`: `get`, `search`, `similar`, `stale`, the counts, `complete`) | fresh, stale or unknown | the open view (changed: its floor came from `oldest`, now `open_floor`; a key space's newest change from `since`, now `newest_open`), so a vector whose node the open transaction rewrote is stale to it |
  | `vector`: the reasons in `stale` and the like | positions in words | a position past the committed revision is said to be "a position of the open transaction", with no number (changed) |
  | `vector.get`, `vector.stale` `revision`; `vector.spaces` `created`, `revision`, `current_since` | the position a vector was written at, a space made or changed at, recorded complete as of | the position, or the committed revision when it is the open transaction's (changed) |
  | `vector`: whether a space is current (`search`, `similar`, `spaces`, `fresh: "require"`) | `yes`, `undetermined`, `unknown` and the revision recorded | the completeness record as the last commit left it (`ext_get_committed`); with writes pending never `yes`: `undetermined` from a committed record, `unknown` without one (changed: a record written in the open transaction said `yes`, a claim a rollback took back) |
  | `vector.complete` | records the space complete; reports it | records as before (the record goes with a rollback); reports a revision only when its count saw no pending write, otherwise says the claim is the open transaction's (changed) |
  | `vector.put` | "written ... at position P" in its message | unchanged: describes the write itself, which rolls back with it; not a revision to continue from |
  | `changes::answers_open`, `since_open` (added for `embed`) | yes or no, and the ids changed after a position | the open view, like `changed_any`: they judge positions recorded inside the database (`embed`'s last finished run, a run's last call), list the open transaction's own pending changes, and hand out ids, never a position |
  | `embed`: the base of an update (`d<space>`), a run's last call (in its scratch) | nothing handed out; compared with the journal | the open view: a run finished inside a block that rolls back leaves no base (its record goes with the block); an update inside an open transaction with pending writes recomputes what they reach (`positions_a_run_reads_follow_the_open_transaction_and_roll_back_with_it`) |
  | `embed`: the end row's `next` | a cursor naming the run, sealed to its question | no position in it: the run's token and the question's digest |

- **One shape for answers in slices, as data.** `changes.since`,
  `check.run` and every slice-taking procedure of `structure` (`colors`,
  `classes`, `read`, `templates`, `paths`, `plan`) end their table with a
  `slice` column and one end row holding a JSON object: `answered`,
  `complete`, `next`, `reason`, `oldest`, `watermark`
  (`src/ext/slices.rs`; `every_procedure_answering_in_slices_ends_with_the_end_row_and_its_slices_make_the_whole`
  follows `next` from the data alone and gets one whole call's rows).
  Decided here: one column holding a JSON object rather than a column per
  field, because a data row pays for every column it carries (a null
  counts 64 bytes against the statement's byte cap, and a slice of 10,000
  rows of `since` is half the cap already); the end row counts against the
  10,000 rows a call returns, so the procedures give 9,999 of their own
  (`check.run` 9,990 findings, room for a summary per check).
- **"Cannot answer" is data, and cannot be read as an empty answer.**
  `changes.since` returns a table whose only column is `slice` and whose
  only row is the end row, with `answered: false`, the reason (`not_installed`, `installed`,
  `released`, `cap`, `cleared`, `reset`, `ahead`, `restarting`) and the
  floor where there is one; it does not fail the statement, so a block
  survives it (`cannot_answer_is_data_with_a_reason_and_never_an_empty_answer`).
  A journal that does not decode is still an error (a fault, which
  `check.run` names), as is a bad argument. `fresh: "require"` on a stale
  kept record stayed an error here; G19 made it data (reason `stale`,
  "What a caller acts on is data", below).
- **Staleness inside an open transaction sees its pending changes.**
  Decided (with the coordinator): a vector whose node the transaction just
  rewrote is stale to that transaction, so `vector`'s judgement reads the
  journal's open view (`changed`, `entry`, `open_floor`, `newest_open`).
  What leaves the database from it is a state (fresh, stale, unknown), a
  count, or a position no later than the committed revision; a position
  of the open transaction is named as such, never as a number. Whether a
  space is current is the opposite kind of answer, a claim about the
  database that a caller may keep, so it is read from the committed record
  and is never `yes` while writes are pending
  (`vector_claims_are_committed_ones_through_a_rollback`;
  `the_record_that_a_space_is_current_is_not_trusted_where_it_must_not_be`
  in `tests/vector.rs` now expects `unknown` where it expected `yes` for a
  space recorded complete inside a block with a pending put, the claim its
  rollback then took back). `vector.stale` and `vector.spaces` answer in
  slices with the end row; `get`, `hashes`, `confirm`, `search` and
  `similar` end with a complete one and take at most 9,999 ids or `top`
  (`vector_answers_end_with_the_end_row`).
- **What the committed readers guarantee, and cost.**
  `Graph::ext_get_committed` and `ext_scan_after_committed` return exactly
  what `ext_get` and `ext_scan_after` would return had the open
  transaction not been opened: the extension tree read from the root the
  last commit left (`Pager::committed_root`). That is sound because an
  open transaction never writes a page of an earlier epoch in place (it
  copies it first) and frees the pages it replaced only when it commits,
  so every page the committed root reaches is intact until then, on both
  tiers, whether the transaction's own pages stay in the cache or are
  evicted; reads go through the same cache and cost what an ordinary read
  costs, a descent and a walk. Outside a transaction, after a rollback and
  after a commit the two views are the same tree. They see the
  extension keyspace only (nodes, edges and other trees have no committed
  reader). Shown by `tests/committed_reads.rs`: three rounds of a
  transaction that rewrites a third of the keys read (some past a page,
  into overflow), deletes a sixth, inserts thousands between them and
  deletes a run of 3,000 (splits and merges), compared by whole scans,
  scans after present and absent keys that stop early, a prefix and a
  lookup of every key, while pending, after a rollback and after a
  commit; in memory with 512-byte pages and in a file with 1 KiB pages
  and a 64 KiB cache that spills, reopened at the end. Reading the open
  root instead fails both.
- **A cursor is honoured only where it can be (review, findings 1 and
  2).** `changes.since`'s `next` is `kind:id:watermark:lineage` (the
  lineage, `Graph::generation`, as 32 hex digits, left out where the
  database has none). Before, a cursor whose watermark was past the
  committed revision of the database answering it (an earlier copy, a
  replica behind) had its watermark lowered to that revision and the
  answer said complete, while the slices before could hold changes that
  database never had; now that is `ahead`, as data. A cursor from another
  lineage was answered from that database's entries after `kind:id`, as
  complete, leaving out the rest; now it is misuse, an error, since no
  revision of that database can continue the answer (decided: an error,
  not cannot-answer). A watermark below the revision asked about, which no
  slice gives, is misuse too. Shown by the reviewer's
  `a_cursor_watermark_past_the_committed_revision_is_answered_as_complete`
  and `a_cursor_from_another_database_is_answered_as_complete`
  (`tests/review_g18.rs`, both failed before) and
  `a_cursor_is_honoured_only_by_its_own_lineage_at_or_past_its_watermark`.
  Second pass (findings A, C, E). The message's cursor was still
  `kind:id`, and a slice continued from it took the revision of the slice
  reading it as its watermark: a change committed between slices to an id
  already passed was left out of an answer called complete, in the
  message and the end row. The message now gives the whole cursor (the
  value changed, not the sentence), and a bare `kind:id` is misuse, an
  error saying to pass back the cursor as given; no answer continued from
  a cursor claims to be complete past its first slice's revision. A
  cursor naming a lineage, given to a database without one, is misuse
  too. `changes.release(below:)` is clamped to the committed revision
  (it was the log's end), so its message never names a position of the
  open transaction, and `changes.cap` says so in words when its floor is
  one; `vector.put` no longer prints its own position. Shown by the
  reviewer's `the_message_cursor_ends_with_a_complete_up_to_that_omits_a_committed_change`,
  `a_cursor_with_a_lineage_on_a_database_without_one_is_answered_as_complete`
  and `release_inside_an_open_transaction_names_a_position_that_is_no_revision`
  (`tests/review_g18.rs`, which failed before and pass now). The other
  sliced procedures' message cursors are their end rows' `next` and read
  no "now".

  Third pass (M1, L1, L2). The Rust `changes::answer` took an `After`
  without a watermark (`After::parse("node:3")`) and answered complete up
  to the continuing slice's revision: finding A through the API. `After`
  now always carries its first slice's watermark: its fields are private,
  only `answer` makes one, and `parse` refuses a text without one; the
  Rust `since`, which hands out no watermark, keeps its own (kind, id)
  start. Every public item of `changes.rs` and `slices.rs` was asked the
  same question: `since` hands out no watermark, `End` and `split` read
  and write end rows and continue nothing. A cursor now carries the
  question it continues: the journal's a digest of its revision and kinds
  (`kind:id:watermark:question:lineage`), the cursors of `check.run`,
  `structure` and `vector` (`stale`, `spaces`) a digest of every argument
  but `after:` and `limit:` (`<position>@<digest>`, sealed in the end row
  and the message by `slices::seal_result`, checked by `slices::unseal`);
  continued with other arguments, either is misuse, an error (L1). A
  hand-built position for those procedures (a bare id or number; since the
  fourth pass no row of `check.run` gives one) is taken unchecked, as
  before: it is a position the caller chose, not a cursor. `release` says
  a floor of the open transaction (left there by a `cap` in it) in words
  (L2); no message of these extensions prints a number read from the open
  view. Shown by the reviewer's
  `the_rust_answer_with_a_cursor_without_watermark_claims_the_slices_revision`
  (adapted: the bare cursor is checked to be unrepresentable),
  `a_cursor_continued_with_a_lower_revision_is_answered_as_complete` and
  `release_after_a_cap_in_the_same_transaction_names_a_position_of_it`
  (adapted to a floor said in words), all three failing before, and
  `a_cursor_is_honoured_only_for_the_question_it_was_issued_for`.

  Fourth pass. `check.run`'s partial summary row now carries the same
  sealed cursor as the end row's `next` (it handed out the bare position,
  which skipped the question check; the reviewer's
  `the_partial_summary_row_hands_out_a_cursor_that_bypasses_the_digest`
  failed before), so an answer offers one place to continue from. The
  Rust `changes::since` is documented as a walk, not an answer: a caller
  who must take its own watermark reads the revision before the first
  slice, never after the last. The documents describe a cursor only as
  opaque text, passed back as given.

  **What a cursor is good for** (also in `docs/EXTENSIONS.md`, where a
  caller reads it). Only the database that issued it, at or past the
  revision it carries; `changes.since` checks both. The limits, by
  design: two databases without a lineage (memory graphs without a log,
  `from_bytes` images) cannot be told apart, so a cursor from one
  continued on another past its watermark is not caught (B); a copy of
  the same lineage written differently from its source and moved past the
  watermark passes both checks (D), the limit D2 states for a restored
  copy, which `since(W)` has without any cursor; the cursors of
  `check.run`, `structure` and `vector` are positions in one database's
  records and carry no lineage, so continuing one on another database
  gives a mixed set that the end row calls complete (F): misuse,
  documented as such. Because a file and a memory graph have different
  lineages, the end row's `next` is the one value of an answer that
  differs between the tiers (as `STATS`'s `generation` does).

  Every other place a caller's position is adjusted rather than refused,
  and why it stays: `changes.release(below:)` past the committed revision
  is lowered to it, which forgets no more than was asked and only leaves
  the journal answering for positions it holds; `limit:` everywhere is
  lowered to the most a call returns, which is not a position, and the
  end row says more follows. No other procedure takes a position from a
  caller.
- **States the review did not reach.** A block the engine rolls back
  itself when a memory graph outgrows its limit, with questions while it
  grows to the limit (the committed readers in use there), once it is
  spent and after it ends
  (`questions_through_a_block_the_engine_rolls_back_at_the_memory_limit`);
  a block a failing hook rolls back, and a transaction opened by assigning
  the `autocommit` field, with the review's case replayed in it
  (`questions_through_a_failing_hook_and_a_field_opened_transaction`).
- **The message's wording is unchanged, and no longer the contract.** The
  binding in use reads it; it can move to the data. One difference it will
  see: a refusal that was an error is now a result whose message is the
  error's text.
- **Cost.** The committed read is the same tree walk at another root; the
  end row is one row and one null a data row (rows are built with room for
  it). `since` and `check.run` look at the same records as before.
  Measured again after merging the vector slice, on a busy machine.
  `mfg-bench --only check,changes`, 100k-node manufacturing graph in
  memory, base and branch alternated four times (min, median, max):
  `since` for the last commit 7.5/8.0/9.0 ms before and 7.7/8.1/12.5 ms
  after; a whole pass of 300,667 entries 35/39/47 ms before and
  50/50/70 ms after; `check.run()` 1.16/1.31/1.46 s before and
  1.22/1.28/1.29 s after. The whole pass spread widely, so it was
  measured once more in one process, 300,000 entries, three runs each:
  the journal walk itself (`changes::since`, now reading the committed
  tree) 8.7-9.0 ms on both; by statement, 47-50 ms in 30 calls before and
  51-53 ms in 31 calls after. That is about 5%: one more call (a slice
  is 9,999 rows, not 10,000) and the end row. The committed read costs
  nothing.

## What a caller acts on is data (*built*)

*Built (G19). Shown by `tests/kept_records.rs` and, after the review,
`tests/kept_identity.rs`; the contract is in `docs/EXTENSIONS.md`,
"Answers in slices".*

The first binding rebuilt on G18's end row showed three places where the
engine still left a caller to guess. A kept record's freshness was only
in a message, so the binding asked a second statement for it inside a
transaction of its own, and under thirty concurrent readers of one handle
that transaction cost two minutes and twenty failures where the reads
alone took milliseconds. A cursor into a kept colouring was sealed to the
question but not to the keeping, so a colouring kept again between two
slices gave a reader rows of both and an end row saying complete. And
`structure.expand` answered in one piece.

What is true now:

- **The end row says what an answer is true of (D4).** Three fields
  follow `watermark`, for every procedure, null where they do not apply:
  `kept` (which keeping of a kept record was read: a 64-bit digest of the
  record's kind, name and metadata record exactly as stored, as 16 hex
  digits; the record holds a digest of the content, so two keepings that
  can differ have two identities, see the review below), `revision` and `fresh`
  (`fresh`, `stale`, `unknown`). Every read of a kept record fills them
  from the same statement as its rows: `structure.read`, `classes` over a
  kept colouring, `templates`, `plan` and `expand` given a dictionary, and
  `vector.search` and `similar` for the space searched. The listings
  (`structure.stored`, `structure.dictionaries`, `vector.spaces`) gained a
  `kept` column, so a caller can match a read against a listing; their
  per-record `fresh` was already data (decided: no end row added to
  `stored` and `dictionaries`, whose rows are the records and whose shape
  callers read today). For a colouring or dictionary, `fresh` is
  `is_fresh` as before (two-valued: without the journal any write but the
  extension's own makes it stale, the documented rule, so it is never
  `unknown`). For a space it is `fresh` when the record says current
  (`yes`) or a count in the call found every vector fresh, `stale` when a
  count found a stale or missing vector, `unknown` otherwise; its
  `revision` is the revision the space was recorded complete at.
- **`fresh: "require"` refuses as data (changed from G18).** The refusal
  is the cannot-answer shape with a new reason, `stale`, and `kept`,
  `revision` and `fresh` filled; its message is the error's text, word for
  word. It no longer aborts a binding's transaction. The check is made by
  the extension's dispatcher before the procedure runs (`structure`) or
  in `search_result` (`vector`); the old error paths stay as a guard.
- **A cursor into a kept record is sealed to its keeping.** A cursor is
  now `<position>@<question>-<k|f><state>-<revision>`. For a kept record
  `k` and the keeping's digest: a continuation finding the record kept
  again or dropped is refused as data with the reason `replaced`, before
  any row is read. A write to the graph is not another keeping: the
  answer goes on and says `fresh: "stale"`. Once an end row of an answer
  has said `stale`, every later one does (the cursor's mode turns to a
  capital), also for a kept record whose rows a slice computed from the
  graph while it was stale.
- **Answers in slices that are not about a kept record go on, and say
  that the database moved (decided).** `check.run`, the `structure`
  procedures computing in the call (`colors`, `classes`, `templates`,
  `paths`, `plan`, `expand`) and `vector.stale` and `vector.spaces` seal
  their cursor (`f`) to a digest of the state their first slice read: the
  lineage and committed revision, which name one committed state of one
  database (D2), and `Graph::pending_digest`, a digest of the open
  transaction's records (see the review below). Every slice's end row
  gives the committed revision at the first slice as `revision`, and
  `fresh` is `stale` from the first slice that sees another state to the
  last, whatever the state is later: an answer ends `fresh` only if every
  slice of it read one and the same state. Refusing instead would make
  a long answer on a database that is always written never end; a caller
  that needs one state asks again from the start. A cursor continued on
  another database now says `stale` as well (the lineage is in the
  digest), though its rows are still a mix (limit F above): two databases
  without a lineage in the same state still cannot be told apart.
  `changes.since` keeps its own rule (its watermark), and its new fields
  are null.
- **The review (two high findings, one cause, and a cost).** Both seals
  were built from log positions, which a rollback hands out again (D10).
  An answer whose second slice was read inside a transaction that then
  rolled back said `stale` there and `fresh` and `complete` at its end,
  over rows of a graph never committed; and a colouring kept inside a
  rolled-back transaction, then kept again at the same position with the
  same metadata over other data, had the same `kept`, so a cursor carried
  rows of both keepings into one complete answer. Now:
  - *The state an answer read* is the lineage, the committed revision
    and `Graph::pending_digest`. Since the second review that digest is
    built from what the database has anyway, a few operations a record
    (it first hashed every byte of every record, which made a transaction
    writing 200 values of 256 KiB 1.7 to 2.3 times slower for every
    writer, used or not): the number of transactions the handle has
    ended (committed or rolled back), so no two transactions of one
    handle share it, whatever they wrote or reached; the number of
    records this one logged; and each record's length and the CRC-32
    its log frame already carries, folded in as it is logged (`Db::log`,
    the one place records are appended). Across handles (a reopen, a
    recovery) that leaves the records' lengths and checksums: two
    different transactions reaching the same positions share a digest
    only if every record that differs has the same length and CRC-32
    (2^-32 a differing record). A memory graph without a log has no
    checksums and needs none: it lives only as long as its handle, and
    another memory graph is another database (limit B). A committed revision of one lineage names one state
    across a reopen and a recovery (D2), so slices on the committed state
    stay fresh across them. Deterministic: no clock, no randomness, the
    same bytes on both tiers, every toolchain and wasm (shown by
    `tests/slices_script.rs` and `bench/wasm/slices-check.mjs`: both run
    `bench/wasm/slices-script.json`, slices across a rolled-back
    transaction included, natively and in the wasm32 build, and check one
    pinned digest of every result). And stale is sticky. Shown by `a_slice_read_inside_a_rolled_back_transaction_leaves_the_answer_stale`
    (the review's finding, for `colors`, `check.run` and `classes`),
    `another_transaction_reaching_the_same_positions_is_another_state`,
    `a_transaction_after_a_reopen_or_a_crash_at_the_same_positions_is_another_state`,
    `slices_of_one_state_stay_fresh` and `the_tiers_agree_on_the_end_rows`.
    Limit, unchanged and documented: two databases without a lineage in
    the same committed state cannot be told apart, and a restored copy
    written to shares (lineage, revision) pairs with its source (D2).
  - *A keeping's identity* covers its content. A colouring's record
    (version 2) holds a 128-bit digest of every (id, colour) it keeps, in
    id order (SipHash chained, folded in as it is written); a
    dictionary's already held the 128-bit hash of its text, which is the
    whole of it. Decided: two keepings byte for byte the same (same
    content, same position, same metadata) share `kept`, since a reader
    cannot be harmed by continuing across them; any difference in content
    gives another, on one database or on two copies that diverged. A
    colouring record of version 1 (kept before this; no released build
    wrote one) has no content digest, so it is answered only whole: an
    answer that fits in one slice is given as before, one that does not is
    refused at its first slice with a reason of its own, `keep_again`, and
    no cursor (second review: refusing only continuations as `replaced`
    sent a caller following the documents round for ever). No answer hands
    out a `next` it is certain to refuse.
  - *A cursor is sealed whole* (second review). The mode letter (and so
    "already stale"), the state digest and the revision were outside the
    cursor's check: turning `F` into `f` by hand made the next slice say
    fresh. A cursor now ends with a digest of everything before it, and
    one changed in any character, cut short or spliced from two is
    refused as an error (`a_cursor_changed_in_any_character_is_refused`
    tries every character, every cut and a splice). Recomputing the
    digest on purpose is outside this. Decided (third review): a cursor cut
    back to exactly its position stays accepted, as a position a caller
    builds, because those are documented and taken as they are; it starts
    a new answer there, tied to no earlier slice, and the documents say so.
    The digests are lowercase hex only, so a cursor retyped in capitals is
    refused. A
    vector space's `kept` identifies its definition record (name,
    definition, the position it was made at), not its vectors: putting or
    deleting vectors leaves it unchanged, and a space dropped and made
    again with the same definition at the same position shares it.
    `search` and `similar` answer whole, so no cursor rests on it. Shown
    by `a_keeping_rolled_back_and_kept_again_at_the_same_position_is_another_keeping`
    (the review's finding), its dictionary twin and
    `two_copies_that_diverged_give_their_keepings_two_identities`.
  - *Freshness at a constant cost, once a call.* `is_fresh` walked the
    journal's node and edge entries until it found one after the keeping:
    all of them on an unchanged graph, twice a call (`structure.read`
    in slices cost 1.9 times what it did). The journal now keeps the
    position of its newest entry (`!new`, written in the same record as
    the entries, set to 0 where the journal starts or starts again), and
    `changes::changed_since(g, P)` answers "has a node or an edge changed
    after P" with that one lookup and the refusal check, in the open view
    (a rollback takes the record back with the entries). A journal
    written before this has no such record and is walked as before. The
    dispatcher's answer for the record a call reads is kept for the
    length of the call (a thread-local, cleared however the call ends), so
    the procedure's own check costs nothing. Shown by
    `a_kept_colouring_said_fresh_equals_a_recomputation` (the review's
    model, extended with rolled-back writes and keepings and `CLEAR`) and
    measured below. The newest position adds 22 bytes to each record the
    journal logs (a journaled property set logs 78 bytes instead of 56);
    no record or frame is added, and the stored journal holds one record
    of it in all, so its size per entry is unchanged. The cost on writes
    is in `bench/KNOWLEDGE.md`. One consequence: a
    journal reaches its first sweep after fewer entries than before
    (`look_at` is a bound in log bytes), so the fixture of
    `review_g5_cap.rs` that filled to the edge of a sweep now waits for
    the journal to be idle.
  - *Measured* (`bench` `kept-cost`, the 1,023,660-node manufacturing
    graph in memory; a long journal is 300,000 nodes changed and changed
    back, so the graph and what is kept are the same in both phases; best
    of fifteen calls in ms; base the merge base, runs alternated, on a
    loaded machine; the second pair below is the quieter):

    | build | journal | station, kept dictionary | `structure.read`, one slice of 1,000 | `vector.search`, 20k x 32 |
    |---|---|---|---|---|
    | base | 0 | 4.07 / 4.04 | 0.48 / 0.47 | 1.95 / 1.93 |
    | base | 300,000 | 12.44 / 10.18 | 8.76 / 8.29 | 1.34 / 1.17 |
    | head | 0 | 3.28 / 2.47 | 0.32 / 0.20 | 1.90 / 1.31 |
    | head | 300,000 | 3.88 / 2.11 | 0.33 / 0.20 | 1.91 / 1.24 |

    Before, a long journal cost a slice of `read` 8 ms (two walks of
    300,000 entries) and the station 6-8 ms; now a long journal costs what
    an empty one does, and head is at or below base with an empty one.
- **Under the budgets slice (G2, merged after the second review).** The
  loops this slice added count through the extension's `step`: the
  content digest is folded in the loop that already counts each node it
  keeps, `expand` counts every node and edge of every root it walks
  (its first slice walks all of them), the whole read of a version-1
  colouring counts its rows, and the journal's newest position is one
  more key in a record that is written anyway. Stopped by a step or a
  time budget, each is the budget's error, never an end row, and leaves
  the graph and every keyspace as they were; inside a block a stopped
  read leaves it open and a stop after writing spends it
  (`tests/kept_budget.rs`). The freshness the dispatcher works out for a
  call is now keyed by the database's address, its end of log and its
  pending digest as well as the record's position, and the guard puts
  back what was there before (not nothing), so a nested call, a statement
  on a second database on the same thread, or a call after a write cannot
  read it, and a budget stop, an error or a panic cannot leave it set
  (`the_known_freshness_is_for_one_database_one_state_and_one_call`).
  Under the block rule a statement that fails after writing spends the
  block and takes all of it: an answer with a slice read in that block
  stays stale, one whose slices all read the committed state stays fresh,
  and a failure that wrote nothing leaves the block's state, and so its
  slices, as they were (`a_statement_failing_inside_a_block_leaves_the_answer_true`,
  which before the merge failed a statement that wrote nothing and rolled
  back by hand).
- **`structure.expand` answers in slices (D6).** Positions are
  `<root index>:<row>` (a chain: a row offset). A slice holds whole
  instances unless one alone has more rows than the slice takes; every
  row names its root, so a slice split inside an instance is still right
  on its own. The first slice checks every root, as one call for all of
  them does, so an answer that would be refused is refused at its first
  slice; later slices walk only the roots they give. Its message counts
  the instances, nodes, edges and slot values of the slice (the same
  words; for one slice, the same numbers as before).
- **`changes.release` answers a row**: `released`, `more` (entries left
  at or below the floor, because `limit:` stopped it) and `oldest` (null
  when the floor is a position of the open transaction). Its message is
  unchanged.
- **Facts stated only in a message, procedure by procedure** (each now
  data, or why no caller needs it):
  - `changes.since`: everything was data since G18. `changes.status`: data.
    `changes.release`: how much, whether more, the floor: now data.
    `changes.cap`: entries forgotten (no caller acts on it) and the floor
    (`changes.status` gives it as data).
  - `check.run`: counts and partial positions were data (summary rows,
    end row); whether the database moved during it: now data.
  - `structure.colors`: whether `depth: "stable"` stopped at the cap is in
    the message; `summary: true` gives the counts per depth, from which it
    follows (stable when the last two counts are equal), and a kept
    colouring lists `stable`. Whether the database moved: now data.
    `classes`: counts of nodes and classes in the message are summaries
    of the rows. `read`, `classes` over a kept colouring: revision and
    freshness now data. `stored`, `dictionaries`: data; `kept` added.
    `drop`: how many records went (no caller acts on it).
  - `templates`, `paths`, `plan`: counts and savings are in the rows; a
    kept dictionary's revision and freshness, said in `plan`'s message:
    now data in every call that reads one. `expand`: slices now data.
  - `vector.search`, `similar`: whether the space is current, and the
    counts with `counts: true`, were only in the message: the standing is
    now `fresh` and `revision` in the end row; the counts are data in
    `vector.spaces(counts: true)` and `vector.complete`. `vector.complete`
    already answered a row (`complete` and the counts); the revision it
    recorded at is `current_since` in `vector.spaces`. `put`, `delete`,
    `drop`: how many (the caller gave them). `get`, `hashes`, `confirm`,
    `stale`, `spaces`: data.
- **One shape.** The fields are added for every procedure in the same
  order with nulls; `End::parse` requires all nine. Messages keep their
  wording, except that `expand`'s and a chain's may now end with the
  `; more:` clause every sliced message has.

## Continuations over a changed graph (*built*, G20)

*Built (G20). Shown by `tests/continuations.rs`; the contract is in
`docs/EXTENSIONS.md`, "What a cursor is good for".*

The review of the first language binding found `structure.templates`
with `dictionary:` and `instances:` continuing, after the root its cursor
stopped at stopped being an instance, with an empty slice and `complete:
true` (24 of 29 instances lost; the end row said `fresh: "stale"`, and
nothing said rows were missing). The cause was older than G19: a cursor
that names a row by its place in a list worked out at each call, or by the
node it was about, cannot be continued once that list is another.

What is true now:

- **A key carries on; a place in a computed list is refused.** Every
  procedure that answers in slices from the graph as it is now was put in
  one of two kinds. Those whose cursor names a key of the documented
  order (`colors`, chains, `check.run`, `vector.stale`, `vector.spaces`,
  `expand` of a template's roots, `changes.since`) continue with the rows
  whose key comes after it, as they did. Those whose cursor is a place in
  a list made at each call (`templates` in all its forms, `classes`,
  `paths` of patterns, `plan`'s candidates, `expand` of a chain) are
  refused, as data, with a new reason `moved`, once the graph is not the
  one the slices before read: for an answer not about a kept record, the
  state its first slice read (G19's digest of lineage, committed revision
  and the open transaction's records) or a slice already stale; for one
  about a kept dictionary or colouring, a record that was fresh and is not
  now, or, once it was stale, a graph that is not the state the cursor
  then carries (a `K` cursor of such an answer ends with `.` and that
  digest). Decided: refusing rather than carrying the row's sort key in the
  cursor, because a sort key changes the cursor's text, and so every
  answer on an unchanged graph, which must stay byte for byte as it was;
  and because an order worked out at each call (savings, sizes, member
  order by identity values) can move every row, so a key of the old order
  would still mix two lists. Within one transaction that writes nothing
  between slices, or in one slice, these answers are whole.
- **Every sliced procedure is of one kind** (after the merge with
  `embed`): a key (`colors`, chains, `check.run`, `vector.stale`,
  `vector.spaces`, `expand` of a template's roots, `changes.since`), a
  place in a list made at each call (`templates`, `classes`, `paths` of
  patterns, `plan`, `expand` of a chain: `moved`), or a run (`embed.fastrp`,
  `propagate`, `pool`, `edges`: their answer is their own progress, and a
  continuation after a change is refused as `replaced`, as `embed`
  decided). `structure.read`, `classes` over a kept colouring and the
  answers given a kept dictionary are sealed to their keeping as before,
  and of the first or second kind by their order. `moved` and `replaced`
  differ in what is gone: for `replaced`, the record or run the cursor
  continues; for `moved`, nothing but the graph's order.
- **A position that is gone.** `templates(instances: "<id>")` found its
  place by looking for the root id among the instances, and an id that was
  no longer one matched nothing: it now takes the root's place in member
  order, whether or not it is an instance (a position a caller writes that
  is not a node at all is refused as an error when instances are named by
  identity, since where it falls cannot be told).
- **The harness.** For every sliced procedure (20 forms, the four `embed`
  runs included, which it expects refused as `replaced`), three slice
  sizes and six changes after the first slice (delete the row it stopped
  at, make it stop qualifying, make the row before it stop qualifying,
  add one that sorts before it, add one that sorts after it, delete the
  last), it continues to the end and compares with the whole answer asked
  afresh on the changed graph: every row of it that sorts after the
  anchor, by the documented order and the reference's own columns, is in
  the slices that followed, none twice, and the last end row does not say
  fresh; for the second kind it expects exactly the `moved` refusal, and
  every change is checked to have written. Run against the code before
  this slice, it found the defect in seven forms of five procedures:
  `templates` (its list, `instances: "<id>"` with and without
  `dictionary:`, and `instances: "*"`), `classes`, `paths` of patterns and
  `plan`. Chain expansion is refused by design here; its rows have no key
  the harness can place, so its earlier behaviour was not measured; and
  `instances: "*", grouped: true` takes a second slice only past 100,000
  roots, which this graph does not reach (it is of the refused kind by the
  same check in the dispatcher).
- **Messages and counts.** A count a message states ("30 instances of
  template ...") is of the graph as that slice read it, and since a
  continuation of these answers now reads the same graph or is refused,
  it is the count of the answer's rows. Messages are otherwise unchanged.
- **Nothing else changes.** On an unchanged graph every answer is byte
  for byte what it was (`tests/slices_script.rs` and
  `bench/wasm/slices-check.mjs` keep their pinned digest); the checks are
  a few comparisons a call, no loop. G19's tests that wrote between slices
  of `classes` and `templates` now expect `moved` there.

## Budgets for procedures (*built*, G2)

The statement budget (`QueryLimits::max_millis`, `max_steps`) holds for every
`CALL` as it does for a query, and an extension procedure gets the spilling
memory budget a built-in algorithm gets.

**What a step is.** One node or one edge looked at, whether it turns out to
matter or not. In a query: a candidate checked, an edge scanned, a neighbour
looked at, a combination of pattern parts tried (as before). In a `CALL`: a
node an algorithm or walk takes up, each edge it follows, each node a scan
reads, each per-node array entry a pass goes over, each node a result is
written back to, each result row; in the text index a posting read or
written; in `check.run` a record; in label propagation each label compared.
An extension function evaluated for a row is one step. The same call takes
the same steps on the in-memory and the paged tier (tested for every
algorithm): the algorithms count, the views do not, and building a
projection counts its nodes, a page of 4,096 at a time, on both tiers. The
edges the in-memory build reads are not steps, since the paged view reads
none; the build looks at the meter every 4,096 of them, so a time budget
still bounds it, but a step budget bounds it only by its nodes.

**The meter** is `src/meter.rs` (public as `glider::meter`, re-exported as
`glider::ext::{step, steps, spent, check, stopped}`). It is per thread, set
around a statement by `execute_capped` and `Cursor::open`. `steps(n)` is one
thread-local decrement of a credit of at most 256 steps; when the credit is
used up the meter is looked at, the clock read, and more credit handed out.
Tight loops count into a local `meter::Tally`, which passes steps on 256 at
a time and the rest when the loop is done (`flush`), so no step is dropped
however the work is cut up: 50,000 walks of a few steps each count as one
long walk would. Once the budget is spent the statement is *stopped*, and
stays stopped:
every later count fails, so code that could not return the error where it
noticed (a callback, an extension function, an algorithm with no `Result`)
stops at its next count. The statement checks at its end and fails with the
budget's error whatever the procedure returned. The error is the one a query
gets, word for word (`statement stopped: it took more than its budget of N
matching steps`, `... ran past its time budget of N ms`), so callers that
match on it need no change.

**The bound.** The work between two looks at the meter (and the clock) is a
fixed number of steps whatever a node's degree: at most 256 counted steps,
or 4,096 entries of a scan that is not counted step by step. Concretely:
counting goes through a `Tally` (256 at a time); the paged view (which
reads a hub's list from the tree 4,096 entries at a time), `Csr::targets`,
the in-memory projection build,
the reverse projection, the paged degree, a sort of a neighbour list
(`meter::sort`: runs of 4,096 sorted, then merged, looking between), the
intersection of two hubs' lists in `triangles` and k-core's pass over one
node's neighbours all look at the meter every 4,096 entries; passes over
every node (pagerank's sums, the components scan, the topological sorts',
k-core's, label propagation's and MST's setup, closeness's distances, the
normalisation in betweenness) count 4,096 nodes at a time; the walks, the
context walk, `structure`'s scans and `neighbors` count each edge as they
read it and stop the scan. `Csr::each` is the exception that keeps its
loop as it was (a look at the meter in it cost pagerank a tenth, by keeping
the callback from being inlined): the algorithms' callbacks count each edge,
and once the statement is stopped they pass over the rest of a hub's list
doing nothing, a few nanoseconds an entry. A stop noticed inside a callback
sticks to its tally, so the loop around the callback stops at its next
count. Three things
are not cut: allocating or resetting a per-node array (`StateVec::new` and
`fill`, at memory speed, per source in betweenness and closeness), the
external sort's work inside one push when a 64 MB run fills (MST), and the
merge set up by its `finish`. Measured with 50 ms budgets
(`tests/statement_budget.rs`): on a 200,000-node, 1,000,000-edge graph,
50.0 to 51.8 ms for pagerank and betweenness (hours unbounded), a whole-graph
BFS by the local walk and by the paged projection (0.35 s), `context.retrieve`
(2.5 s) and `context.index` (1.5 s); on one hub with 1.5 million edges, every
procedure that reaches it (BFS on both tiers, `neighbors`, `subgraph`, MST on
both tiers, k-core, triangles, clustering, communities, paged pagerank,
degree on both tiers, betweenness, `context.retrieve`, `structure.colors`
and `structure.classes`) within 300 ms, almost all at 50 to 52 ms (MST on
the paged tier took 1.3 s before the hub was cut up).

**Leaving nothing behind.** A stopped statement rolls back like any failed
one: a stopped `CALL pagerank(write: "rank")` has written no `rank` (tested at
every point it can stop, computing or writing), a stopped `context.index()`
leaves no index, and nothing a write hook wrote for the stopped statement
is left (`tests/budget_blocks.rs`). Inside the caller's transaction, a
stopped statement that had written anything is one more failure the engine
rolls back (`Graph::abandon`, the rule G4 set for failed writes and hooks):
a block opened with `BEGIN` or `Graph::begin()` is spent, so the error says
the transaction was rolled back, later statements and writes are refused,
`COMMIT` says nothing was committed, and the next block starts clean; a
transaction opened by assigning `autocommit` goes on in a new one. Only the
outermost statement does this, and it does it for the statements it runs
too (below). A stopped statement that had written nothing leaves the
transaction open. A
stopped algorithm returns early with partial state that nothing uses; a
stopped projection build returns an empty projection; a stopped local walk
ends as if finished, so no whole-graph fallback starts. The memory and spill
files it held are freed when it returns (`tests/procedure_memory.rs`).

**Memory for extensions.** `ext::call` runs the procedure inside
`ooc::with_budget(g.algorithm_memory(), g.temp_dir(), ...)`, so `StateVec`,
`SpillQueue` and `SpillStack` spill to `<db>-tmp/` past `work_mem` exactly as
they do for `CALL pagerank()`. `with_budget` puts the thread's budget and
spill directory back however the procedure ends, a panic included, as the
meter's guard does for the meter: on a pool of threads shared by many
databases, one database's failure changes nothing for the next call.

**Statements inside statements.** A statement a procedure runs (through
`execute_capped` or `execute`) is bounded by the outer statement's budget as
well as by any of its own: the tighter step count and the earlier deadline
hold. When it returns, the outer meter carries on with the inner steps
counted; an inner statement stopped by the outer budget stops the outer one
too. The transaction belongs to the outermost statement: an inner one never
commits or rolls back on its own, and so a statement is all or nothing
however deep it runs. An inner statement that fails after it has written
anything (an error, its own budget, the outer budget, a panic) records what
failed in a thread-local slot as it returns or unwinds; the outermost
statement reads the slot when the procedure returns and, whatever the
procedure did with the error, fails as a whole ("statement failed as a
whole: a statement it ran, `<its text>` failed after writing: <why>") and is
rolled back under the rule of its kind of transaction: in autocommit nothing
remains, a block is spent, a transaction opened by assigning `autocommit`
goes on in a new one. An inner statement that fails before writing anything
leaves nothing to undo, and the procedure may handle its error. A panic is a
failure of the statement it unwinds through, in every kind of transaction:
if the statement had written, it is rolled back (and a block spent) before
the panic goes on, so a caller that catches it cannot commit part of it
(`tests/statement_atomic.rs`). Before this, on the base too, a procedure
that swallowed an inner failure, or a caller that caught a panic inside a
transaction, could commit half a statement.

**Two databases.** Nesting belongs to the database a statement runs on (the
depth and the failure record are fields of the `Graph`, not of the
thread). A statement a procedure on database A runs on database B is B's
outermost statement: it commits or rolls back on B under B's rules for its
kind of transaction, and its failure is B's alone, reported to the
procedure that ran it. A's statement fails as a whole only when a statement
on A itself, run inside it, failed after writing (a procedure on A running
one on B running one on A again counts: that last one is inside A's
statement). The time and step budget is the caller's patience, not a
property of a database, so A's budget bounds the work A's statement starts
on B too: spent on B, it stops B's statement (rolled back on B) and A's
(rolled back on A). Of what is kept per thread, the meter (one budget for
the whole call chain), the memory budget and spill directory (scoped to the
procedure or algorithm running, put back on return and unwind) and the
statement's text (for naming a failed inner statement) are rightly per
thread; the statement nesting and the inner-failure record had to become
per database, and the hook state, autocommit and blocks already were
(`tests/two_databases.rs`, `tests/cross_database.rs`).

**Three more things inside a statement** (`tests/inside_statement.rs`). A
replication poll does nothing while the statement holds writes, and a
snapshot taken inside one is the committed state without them: neither
makes any of the statement durable or visible to a replica. A legacy import
is refused, as everything that commits on its own is. A block that a
statement wrote in and that fails at its COMMIT (the log cannot open the
segment its commit marker needs) ends rolled back: COMMIT is the error, the
block is over, nothing of it is visible or durable after a reopen, and the
handle works on.

**Transaction control inside a statement.** `BEGIN`, `COMMIT` and `ROLLBACK`
run as a statement by a procedure on the database its statement runs on,
and `Graph::begin`, `commit` and `rollback` called on it, are refused with
an error that says so: they would split the statement, which commits or
rolls back as a whole when it ends. On another database they run as usual.
The same holds for everything else that commits on its own (found by
reading every path to `commit_txn`): `COMPACT` as a statement and
`Graph::compact()`, the JSON Lines importers in memory and from a file,
the legacy import and batches are refused while a statement runs on the
graph, in every kind of transaction, saying that they would make part of
the statement durable before it ends; and a procedure that turns
`autocommit` back on commits nothing before its statement ends.
`CLEAR` is a write inside the statement and goes with it; `checkpoint()`
only flushes while a transaction is open. Inside the caller's
transaction, any failure of a statement after it had written (not only a
budget stop or a failed inner statement) is rolled back by the engine
under the rule of the transaction's kind, so that the caller's COMMIT can
never commit half of it (`tests/no_split.rs`; the base kept such halves).

**Answers in slices, and committed views.** The sliced procedures count
their steps like any other and end with the end row; a budget stop is an
error, never an answer, so it cannot be confused with "cannot answer"
(`answered: false`), which is data and costs an open block nothing. The
journal's readers that read the committed view count and stop the same way,
and a stop inside one leaves the block, its pending writes and the journal
as they were. `vector`'s `step` counts through the meter (now also per
vector a put or a delete looks at), and the templates code's scans of the
whole graph and of one node's edges look at the meter every 4,096 entries
(`tests/sliced_budget.rs`). These procedures take no `tier:`: they build no
projection, so the same call takes the same steps whatever the tier.

**What `max_steps` does not bound.** Building the in-memory projection
counts only its nodes, so that both tiers count the same steps: a
`max_steps` budget does not limit how many edges that build reads (a test
read all of 3,000,000 edges under `max_steps: 200`). Where `max_steps` is
the only budget, as on wasm32, the build is bounded only by the graph; a
time budget stops it within 4,096 edges.

**Without a budget** nothing changes: no result differs (every existing test
passes untouched, and every algorithm on every tier answers byte for byte the
same under a budget it does not reach), and counting costs nothing that can
be measured. Each algorithm is written once against `meter::Count` and
compiled twice: with `Tally` when a metered statement is running on the
thread (`meter::active()`, asked once per call), and with `Free`, whose
counts are constant `false` and compile away, when not. The in-memory arms of
the projection's `each` and `degree` are inlined into the algorithm's loop
and the paged arms kept out of line, so the callback is devirtualised as it
was before counting; that, not the counting, was most of what the fifth
review measured.

Measured with `bench/src/bin/algobench.rs` (`CORE=1 AA=1`, 200,000 nodes and
1,200,000 edges, pinned with `taskset -c 3`, fastest of 40 runs, the old code
copied into the same build and raced run by run against the engine's, with
two controls that race the old code against itself), five runs in a row in
which both controls stayed within 1.2%:

| path | slower than before counting, five runs | median |
|---|---|---|
| pagerank on a raw `Csr` | +0.8 to +1.8 | +1.0% |
| pagerank through the projection a `CALL` uses | −2.6 to −0.9 | −1.5% |
| BFS, raw / through the projection | −0.3 to +2.6 / −2.0 to +3.1 | −0.1% / +0.2% |
| components, raw / through the projection | −1.7 to +3.3 / +0.6 to +5.7 | −0.3% / +1.3% |
| k-core through the projection | −3.2 to −1.3 | −2.6% |
| control: the old code against itself (raw / projection) | −0.1 to +0.3 / −0.1 to +1.2 | |

Under a budget the `Tally` version runs exactly as before: a step is one
node or one edge, the same on both tiers, and every bound and test above
holds. Things learnt on the way, for whoever counts in a hot loop next: a
`Drop` on `Tally` made pagerank 2.3 times slower; counting each node of a
pass that does a constant amount per node cost 4 to 7%; and an out-of-line
call in a view's `each` (a hub check, the paged arm) cost about a tenth by
keeping the callback from being devirtualised.

**wasm.** There is no clock on wasm32, so `max_millis` is not kept there, for
procedures as for queries; `max_steps` is kept everywhere.

**Not covered.** `CREATE EXTENSION`'s install hook and `on_node_write` are
part of a write and bounded by it, not by the meter. `utils::Digraph` is Rust
API only, not reachable from a statement. Cancelling from another thread,
progress reports and slicing a procedure with `after:`/`limit:` are later
slices.

## Write hooks for edges and bulk paths

*Built (G4). Shown by `tests/write_hooks.rs` and the adopted review tests
in `tests/review_g4.rs`.*

`on_node_write` keeps its meaning. Beside it:

- `wants_edge_writes` / `on_edge_write(g, id, before, after)`, with
  `EdgeImage { from, to, etype, props }`: after every edge add, delete,
  property set and unset, inside the writing transaction. An extension that
  does not ask is not called, and a database where none asks pays one
  check of a cached list per edge write (measured below). One that asks
  pays for two edge images per write and the transaction wrapper: the
  review measured a hook that does nothing at about 17% slower edge adds
  and deletes (200,000 edges, memory graph).
- Deleting a node, when an extension follows edge writes, deletes its edges
  first one by one through the hooked path (logged as `EdgeDel` records),
  a batch at a time, then the node. Without such an extension the node's
  delete detaches its edges inside one `NodeDel` record, as before. The
  whole delete is one transaction, so it grows linearly with the node's
  degree: about 13 log bytes per edge (2.6 MB for a 200,000-edge node,
  where one `NodeDel` is 20 bytes) plus whatever the hooks write per edge,
  and the copy-on-write pages it touches. What bounds it is the database's
  ordinary limits: a memory graph's `max_memory` and a file's disk.
  Deleting frees about as many pages as it copies, so what grows is the
  log (in memory only for a memory graph with a log) and what the hooks
  write: a follower that writes a few bytes per edge deletes a
  225,000-edge hub inside 24 MiB, one that writes a kilobyte per edge runs
  out, and the test asserts that this ends in `Error::Full`, rolled back,
  with the graph, the revision and the hook's keyspace as they were. A file database cannot checkpoint inside the transaction, so its
  log holds the whole delete until it commits. Detach memory itself stays
  at one batch of 4,096 edge ids.
- `on_bulk_write(g, BulkWrite::Clear)`, for an extension that follows node
  or edge writes, after `CLEAR`. `BulkWrite` is `#[non_exhaustive]`: an
  extension treats a kind it does not know as "everything may have
  changed".
- A hook may write only extension keyspaces. A node, edge, label or
  property write, or a `CLEAR`, from inside any hook (node, edge or bulk)
  is refused with an error that says so, before anything is written; a
  hook that passes it on fails the statement, one that swallows it has
  written nothing to the graph. Hooks therefore never nest, and there is
  nothing to bound (before, a hook that wrote the graph ran the hooks again
  on the stack until the process aborted).
- A failing hook fails the write. With autocommit on, the statement rolls
  back. With autocommit off (the API, or a statement inside `BEGIN`) the
  whole open transaction rolls back and the error says so, whatever its
  kind (an I/O error keeps its kind, with the note added): the engine has
  no savepoints, so undoing only the failed write is not possible. A block
  the engine can see start — the `BEGIN` statement, or `Graph::begin()`,
  added beside `commit()` and `rollback()` as the way to open a
  transaction — is then *spent* (`Graph::spent()`): every further write
  and statement in it is refused with the explanation, and `COMMIT` is an
  error ("nothing was committed: ...") that ends the block, so the writes
  made after the failure can never commit as if they were the whole
  transaction. The same rule covers the engine's own rollback inside such
  a block (`Error::Full` past `max_memory`, a storage error), which before
  let the statements after it commit as a partial unit; no existing test
  or document relied on that. A block opened with `begin()` ends only with
  `commit()` or `rollback()` (or `COMMIT`/`ROLLBACK`), and a spent state
  belongs to that block alone: what happens depends only on what the
  caller did, never on whether some other call ran in between. Inside such
  a block nothing commits before its COMMIT, so "nothing was committed"
  is true whenever it is said: every operation that has to commit on its
  own is refused there with an error saying to end the block first, and
  the block's pending writes stay pending. Found by reading every commit
  path: `import_jsonl`, `import_jsonl_from`, `import_legacy` (and so
  `glider <db> migrate` and `Graph::from_bytes` of a legacy image, which
  use a fresh graph and never meet a block), `COMPACT` / `Graph::compact`,
  and `execute_batch` (already refused). `Graph::checkpoint` inside a
  transaction only flushes the log, which recovery ignores without a
  commit marker, so it commits nothing and is allowed. In a transaction
  opened by assigning `autocommit = false` these operations commit what is
  pending, as they always did. Assigning `autocommit = true` in the middle
  of a `begin()` block does not end the block, but makes the next write
  autocommit, and that commit takes the block's earlier writes with it: a
  caller who opens blocks with `begin()` should not assign the field. A
  transaction opened by assigning the public `autocommit` field cannot be
  seen to start or end, so it keeps the behaviour it had before this
  slice: the failing call's error says the transaction was rolled back,
  and the caller carries on in a new one. The embedding binding opens its
  transactions that way and tracks failure itself; it can move to
  `begin()` later.
- A hook that panics: the hook state, autocommit and the statement's
  transaction are restored on the way out (the C interface catches panics
  and keeps the handle, which then stays writable). The transaction is
  rolled back, the caller's earlier pending writes included. Inside a
  `begin()` block the block is then spent with the reason ("a write hook
  panicked"); in a transaction opened by assigning `autocommit = false`
  the caller learns of the rollback only through the panic itself, and
  its next writes start a new transaction.
- With the revision (D2): a write that changes nothing (the same value set
  again, an unset of an absent property, a delete of what is not there) is
  not logged, does not move the revision and is reported to no hook; every
  write a hook is told about was logged, so it has moved the revision by
  the time its transaction commits. `CLEAR` always counts as a change, on
  an empty graph too (it resets the id counters and wipes derived data, as
  the revision slice decided): it moves the revision and the bulk
  notification is sent. The test checks, for every write path, that the
  hooks heard something exactly when the revision moved. The writes that
  move the revision with nothing to report are an index definition (not a
  node or an edge) and a replayed operation on a record that does not
  exist that logs a newly seen key or label (`apply_op` of `NodeSet`,
  `EdgeSet` or `LabelAdd` on a missing id). No hook is ever called with
  nothing before and nothing after. **The revision moving does not imply
  that any hook was called**: a journal must not count on one entry per
  revision step.
- Recovery and replicas replay what the hooks wrote and never run them
  (shown by counting hook calls during `from_replica` and crash recovery,
  and by comparing the replayed keyspace with one made by running the
  hooks again).

Every path that changes a node or an edge, found by reading every caller of
the private `Graph::exec` and every direct write to the pager's trees:

| path | what it does now |
|---|---|
| statements: `CREATE`, `SET`, `REMOVE`, `DELETE`, `DETACH DELETE`, `CALL ... write:` | the graph API, so per-record hooks |
| the graph API: `add_node`, `add_edge`, `delete_node`, `delete_edge`, `set_/unset_node_prop`, `set_/unset_edge_prop`, `add_label`, `remove_label` | per-record hooks |
| `execute_batch`, `BEGIN ... COMMIT` | statements, so per-record hooks |
| `import_jsonl`, `import_jsonl_from` | `add_node` / `add_edge`, so per-record hooks |
| `Graph::apply_op` (replayed operations with explicit ids) | each op goes through the hooked path for its kind: node ops as the node API, edge ops as the edge API, `NodeDel` as `delete_node`, `Clear` as `clear`; `ExtensionAdd`/`Del` as their API calls; any `ExtWrite` forgets the cached hook list |
| `Graph::import_legacy`, `glider <db> migrate`, `Graph::from_bytes` of a legacy image | `apply_op` per record, so per-record hooks (before, they told nobody) |
| `CLEAR`, `Graph::clear` | one `on_bulk_write(Clear)` |
| `Graph::bulk_load` | builds a database that must not exist, so nothing is installed in it and nothing derived can be left behind; an extension installed after it builds from a scan. The test checks that a bulk-loaded database has no extension installed |
| crash recovery, `from_replica`, replica tailing | replay logged records, hook writes included; no hooks (D5 holds because the hooks ran when the records were first written) |
| `Graph::from_bytes` of a paged image, opening a file | a copy of a state, not a change |
| `rebuild_adjacency` (format upgrade at open) | rebuilds the adjacency tree from the edges; no node or edge changes |

The `context` text index keeps its behaviour on every path it handled. On
`apply_op` and `import_legacy`, where it used to drift silently from the
graph, it now stays right (a test that failed before the change). On
`CLEAR` it was already right: its configuration survives and its postings
are wiped with the data.

The proof: a recording extension keeps, for every reported id, the first
image before and the last image after. A file database is bulk-loaded, then
written to by statements of every kind, the API, a batch, JSON Lines from a
string and from a file, `apply_op` of every op kind (new ids and
overwrites), a legacy import over existing ids, `CLEAR` both ways, and
rolled-back writes (`ROLLBACK`, API rollback, failing statements, failing
hooks with autocommit on and off). After each path, every node and edge that
differs between the graph before and after has been reported, every report
agrees with both states, and nothing is recorded for the rolled-back
writes. The change journal (G5) can rely on exactly this.

Cost on edge writes in a database where no extension asks for them
(`tests/write_hooks_cost.rs`, 400,000 edges added then deleted in a memory
graph, commits every 10,000; medians of seven runs each, alternated seven
times between the code before and after on a busy machine):

| | add, before | add, after | delete, before | delete, after |
|---|---|---|---|---|
| no extension | 199k/s | 198k/s | 277k/s | 265k/s |
| `context` with a text index (node hooks only) | 187k/s | 201k/s | 258k/s | 280k/s |

The run-to-run spread on this machine was about 25% and the differences
point both ways: no cost shows above the noise. In the quietest pair the
difference was under 1%.

## `changes`: which nodes and edges changed (*built*)

*Built (G5). Shown by `tests/changes.rs` and `bench/tests/mfg_changes.rs`;
the user-facing description is in `docs/EXTENSIONS.md`.*

`CREATE EXTENSION changes` starts a journal of *which* nodes and edges
changed and at what revision. It does not keep old values: the graph has the
current ones, and that is what a rebuild needs.

```
CALL changes.since(revision: 1042, limit: 1000)   ids changed after a revision, by kind then id
CALL changes.since(revision: 1042, kinds: ["node"], after: "node:7")
CALL changes.status()                             oldest revision still answerable, entries, bytes, cap
CALL changes.release(below: 1500)                 forget changes at or below a revision
CALL changes.cap(entries: 100000)                 bound the journal
```

What is true now, and what this slice decided where the plan was open:

- **Entries.** For every committed change to a node or an edge, by every
  path G4 lists, the journal holds one entry per (kind, id): `node`,
  `edge` or `adjacency`, its latest change (`put`: it exists with what the
  graph holds; `drop`: it is gone) and the revision of that change. An
  edge write gives the edge's entry and an `adjacency` entry for each
  endpoint before and after (four for a replayed `EdgeAdd` that moves an
  edge). A node property or label change is not an adjacency change. An
  adjacency entry is `put` while its node exists and `drop` once it is
  gone: when a node is deleted or appears, its adjacency entry, if it has
  one, is rewritten with it, so a `put` never names a node that is gone.
- **The revision an entry carries.** A transaction's final revision is not
  known while its hooks run, so an entry carries `Graph::log_end()` as the
  hook saw it: the log position just past the record of the write. Every
  record of a transaction lies after the revision committed before it and
  before its commit marker, so a change committed by the transaction that
  took the database from R1 to R2 carries r with R1 < r < R2. Hence, for a
  caller reading `revision` at commit boundaries, `since(R1)` taken at R2
  lists every id written by a transaction committed after R1, at its latest
  change, and none written at or before R1. Rows come in (kind, id)
  order, kinds node < edge < adjacency, the same on both tiers. (The first
  version listed them oldest change first, through an index by revision;
  that index was dropped for write cost, below.)
- **The format: one record per change.** A write adds one extension record
  with one blind put per (kind, id) it changed, and nothing else: no
  revision index, no count, no state rewritten, no read of the entry it
  replaces. Key `<kind><length><id, big-endian without leading zeros>`
  (so keys sort by kind, then id), value `<change><revision, big-endian
  without leading zeros>`: 16-21 bytes an entry stored with its namespace,
  21 in the log for ids below 2^24 and revisions below 2^40.
  Positions within an open transaction are positions, not revisions any
  caller can have read; a caller that reads `log_end()` mid-transaction
  (as `structure` does) gets the same property for that position.
- **The proof** (`since_lists_exactly_what_changed_between_any_two_commit_boundaries`):
  a seeded random workload of 220 steps through statements of every kind,
  the graph API, `begin()` blocks, `BEGIN ... COMMIT`, `execute_batch`,
  JSON Lines, `apply_op` (new ids, an edge moved to other endpoints, node
  deletes, `Clear`), `import_legacy`, `CLEAR`, index definitions, writes
  that change nothing, rolled-back blocks, failing hooks and releases. At
  every boundary, for every earlier boundary, `since` either answers or
  refuses; an answer contains every node, edge and adjacency (a node's
  incident edges, rendered whole) whose exported state differs, nothing
  that a witness extension did not hear of in between, each id once, in
  order, with `put` exactly for what exists, and the Rust questions and
  the statement in slices of 7 and by kind say the same. The same with a
  cap of 40 entries, and on the file tier with the same revisions and a
  byte-identical journal. Mutating the journal (its revision, an endpoint,
  the adjacency rewrite) fails it.
- **Rolled back.** Entries are extension records in the writing
  transaction, so a rollback, a failing statement, a failing hook and a
  block the engine rolled back itself (`Error::Full` past `max_memory`)
  leave none: the journal's keyspace is byte-identical afterwards.
- **The floor.** `since(R)` answers when R is at or above the journal's
  floor and otherwise answers "cannot answer" as data (G18: the reason and
  the floor in the end row; before, an error), with the message naming why
  and the floor ("...; it
  answers for revision F and later. Rebuild what was derived from a scan of
  the graph, then ask CALL changes.since(revision: F) or later"). The
  floor is raised by: installation (to `log_end()` at install, so a
  `CREATE EXTENSION` in a statement of its own answers for the revision
  before it, and one after other writes in a block does not); `release`
  (to `below:`, clamped to the log's end, before anything is forgotten,
  so forgetting can go in slices with `limit:`); the cap (to the newest
  revision it forgets); and `CLEAR` or any other bulk notification (to `log_end()`
  in its hook: everything before must be rebuilt, and the journal answers
  exactly from there on). `CLEAR` keeps the cap.
- **Positions past the database's.** The journal never answers while
  anything it holds lies past `log_end()`: its state records the position
  it was written at, and `since`, `changed` and `changed_any` refuse
  ("cannot answer: it holds positions past this database's ...") when that
  position, the floor or any entry they read is past it, or when the
  revision asked about is (it belongs to another line of history). The
  next write then starts it again: it records nothing and forgets 64
  entries a write (`SWEEP`), answering nothing meanwhile, and once empty
  takes the floor where it is (`why: reset`). Only that end makes it
  answer again: every writer of the state (a write, `release`, `cap`)
  starts from the same check and keeps a restart under way, so `cap` sets
  the cap and `release` the floor without ending it, and every question is
  refused meanwhile (`no_procedure_ends_a_restart_before_it_is_over`; the
  review's `a_cap_call_does_not_end_a_restart_whose_floor_is_not_past_the_database`
  failed before). `CLEAR`, and `DROP` with `CREATE EXTENSION`, make an
  empty journal at the current position, which is what the end of a
  restart is. An entry past the position, with a state that is not, begins
  a restart when a write or call meets it: a sweep, the adjacency entry a
  node delete or creation reads, `release` and `cap` (which walk the
  journal); every question that reads one is refused. Until one of those
  meets it, `changed` answers for ids whose own entries are not past. That
  is safe as far as positions can tell: positions alone cannot tell two
  histories apart (an entry from another database at or below this one's
  position looks like one of its own), and the guarantee against that
  rests on the engine, where a journal is written only by its own
  database's hooks and an image keeps its positions; such a state arises
  only by copying a journal between databases by hand. A kept colouring whose
  position is past the database's is stale. With images keeping their
  revision (D2) this needs a path that moves positions back, which the
  engine no longer has; it is shown by copying a journal and a colouring
  from a graph further along into one that is behind
  (`a_journal_holding_positions_past_the_databases_refuses_and_starts_again`)
  and by the review's image tests (`tests/review_g5_image.rs`).
- **The cap.** In entries, default 1,000,000, at least 64. `CREATE
  EXTENSION` takes no arguments, so "set when it is installed" means
  `CALL changes.cap(entries:)` in the same block as the install; lowering
  it forgets the oldest entries at once (that call does the whole
  journal, as asked). Otherwise no single write pays more than one slice:
  with no count kept, the state holds a log position, `look_at`. Every
  entry costs at least 15 bytes of its own record (`MIN_ENTRY_LOG`) and
  one write makes at most 5 (`MAX_PER_WRITE`), so after counting at most
  n entries at position p the journal cannot pass three quarters of the
  cap before p + 15 (3/4 cap - n - 5). From the first write at or past it,
  each write takes one step of a *sweep*: it looks at the next 64 entries
  (`SWEEP`) in key order, forgets those at or below the floor, counts the
  rest into the state (with a 16-bucket histogram of their revisions),
  and rewrites the state. A sweep over N entries takes about N/64 writes,
  during which at most 5 entries a write are added, so it ends below the
  cap from three quarters of it (64 is the smallest cap for which this
  holds). At its end, if more than half the cap may be held (the count
  plus 5 a write of the sweep), the floor rises to the histogram bucket
  that leaves half or fewer, and a sweep starts again at once to forget
  what is now below it; otherwise `look_at` is set again. Entries at or
  below the floor linger until a sweep reaches them; nothing answers from
  them. So a write pays at most: 64 entries looked at and deleted, one
  state record (about 230 bytes of log) beside its own, and 64 + its own entries in
  steps; the review's write that used to take 133 ms and 1.7 MB of log at
  the default cap now takes under a millisecond and 276 bytes
  (`tests/review_g5_cap.rs`). A write that fails or is stopped during a
  sweep takes its step back with it; the next write takes the same
  bounded step. `a_small_cap_...` checks the cap after every write.
- **Status.** `oldest, why, entries, bytes, cap, revision`, counted by a
  scan. `bytes` is what the keyspace holds: keys with the namespace, and
  values (17.6 bytes an entry on the manufacturing graph).
- **Recovery and replicas** replay the journal's records and never run
  its hooks: after crash recovery and `from_replica` the keyspace is
  byte-identical to the source's and a witness extension's list of hook
  calls is unchanged.
- **For other extensions** (`glider::ext::changes`): `answer(g, R, kinds,
  after, limit) -> Answer` (G18: the answer, its next slice, watermark and
  floor, or why it cannot answer, as a value), `answers(g, R)`,
  `oldest(g)`, `changed(g, R, kind, ids) -> Option<Vec<bool>>`,
  `changed_any(g, R, kind) -> Option<bool>` (a scan of the kind's
  entries until one is newer than R), `entry(g, kind, id)`, `since(g, R,
  kinds, after, limit)` and `status(g)`. `None` means "cannot answer:
  assume everything changed". `structure` uses `changed_any`: a kept
  colouring is stale exactly when a node or an edge changed since its
  position, when the journal answers for it; otherwise the conservative
  answer of before (any write but its own).
- **Check.** The journal implements `Extension::check`: records that do not
  decode, a `put` for an id that does not exist, an entry or a floor past
  the log's end (`log_end()`, so the open transaction's entries are not
  faults), and, over a walk from the start in one slice, more entries
  than the cap. A `put` at or below the floor is not consulted and not
  checked.
- **Bounds (D6).** `since` returns at most 9,999 rows and the end row a
  call, continued with `after:` (the end row's `next`, which the message
  gives too); `release` and `cap` forget 4,096
  entries a write. Every loop passes through `step(n)` in
  `src/ext/changes.rs`, which counts it against the statement budget (G2,
  built); the walks and the status count also look at the meter every
  4,096 entries. A stopped `cap` or `release` forgets nothing, a write
  stopped while its hook is making room leaves the journal as it was and
  the next write makes room as before (`tests/journal_budget.rs`), and the
  hooks inside a statement a procedure runs, on either database, follow the
  same rules as in an outermost one (`tests/two_databases.rs`). A write reads the
  state (one lookup) and writes one record; deleting or recreating a node
  also looks up its adjacency entry; upkeep is as above. `since` scans
  the entries of the kinds asked for in key order, so a full pass in
  slices reads every entry once.
- **Cost** (`bench/KNOWLEDGE.md`, "Change tracking", the first version and
  this one side by side, 10k to 1M nodes, both tiers). In 1,000-write
  transactions, node writes run at 0.38-0.46 of their speed without the
  journal (first version 0.22-0.32), edge adds at 0.48-0.69 (0.23-0.50),
  edge deletes at 0.25-0.56 (0.15-0.33); the log grows 2.5x a node
  write's bytes (7.5x before), 3.5x an edge add's (11x), 6x an edge
  delete's (26x). One write a transaction is in the same range. Node
  writes and edge delete bytes miss the targets of 0.6 and 3x. A hook that
  does nothing already leaves node writes at about 0.70 (G4's images and
  unit), one entry is one extension-tree insert about as dear as the node
  write, and an edge delete logs 13 bytes against an entry's minimum of 15.
  Writing once per transaction would not remove either of the first two, so
  the commit path is unchanged. Reads: `since` for a recent revision now
  scans the journal (8-11 ms at 300,000-400,000 entries, was 0.01 ms), a
  full pass costs what it did, `changed` for 1,000 ids 0.3 ms.
  A database without the journal pays nothing.
- Left out, as planned: old values, named consumers with cursors (a
  consumer keeps its own revision), and vectors (G10).

## `check`: is the graph whole (*built*)

`glider <db> verify` checks pages and trees. Nothing checked the graph those
trees hold. `CALL check.run()` (`CREATE EXTENSION check`) does, and repairs
nothing (D1): it writes no node, edge or extension record, and the revision
is the same afterwards, whatever it finds. Its user-facing description is
in `docs/EXTENSIONS.md`.

| check | what it finds |
|---|---|
| `endpoints` | an edge whose source or target node does not exist |
| `adjacency` | an edge missing from either endpoint's adjacency or listed there with the wrong far end; an adjacency entry with no edge, or one that is not its edge's (another node, type or direction) |
| `membership` | a label or type membership entry without its record, or a record missing from its membership |
| `counters` | label, type, node, edge and index counts (entries and distinct values) that differ from what a scan counts; node, edge and index id counters behind an existing id |
| `indexes` | a property index entry that does not match the node (gone, without the label or key, under another value), or a node missing from an index it belongs in |
| `derived` | each installed extension's own check of its derived state: anything that differs from what a rebuild would make, including ids that are gone |
| `duplicates` | parallel edges with the same endpoints, type and properties; nodes of `label:` that agree on every property in `keys:` |
| `orphans` | nodes with no edges, optionally of given `labels:` |
| `required` | nodes of `label:` lacking an edge of `type:` in `dir:` |

What is true now, and what this slice decided where the plan was open:

- **Which run.** With no `checks:`, the first six run: `derived` counts as a
  check of the database, since derived data that disagrees with its graph
  is a fault of the database, not a fact about the data. The last three run
  only when named. Checks always run in the order of the table.
- **Rows.** `check, severity, kind, id, detail`. Severity is `fault` for the
  database's checks, `candidate` for the data's, `info` for an installed
  extension that cannot be checked (not available in this build, or no
  `check` method), and `summary` for the row that ends each check (`kind`
  `done` or `partial`, `detail` `{"records":N,"problems":M}`). `id` is a
  handle (`n12`, `e12`) or the name of the label, type, index, counter or
  term at fault. Within a check, rows come in the order its walks meet
  them: trees in key order, so nodes and edges ascending by id (D7).
- **The extension's half.** `Extension::check(g, probe) -> Result<bool>` is
  the new optional trait method (default: `false`, "cannot check"). The
  `context` text index implements it as a comparison with a rebuild that
  does not rebuild: covered nodes in id order (every posting and length a
  rebuild writes is there and equal), lengths (each a covered node's),
  postings term by term (each term's count is its document frequency, each
  posting's node is covered), document frequencies (each has postings), the
  totals, and only when the counts show extra postings on covered nodes, a
  second walk of the postings to name them. A node is named once where it
  can be: a node deleted below the hooks is named by its length entry, not
  by each of its postings.
- **Staleness by comparison, not by revision.** "Derived state older than
  the changes to its sources" is found by comparing it with the graph,
  which finds staleness of any age. Comparing revisions needs derived
  records that carry one (D3), which the text index does not yet; a later
  slice that adds them can make `derived` cheaper, not more right.
- **Duplicates.** Naming `duplicates` always runs its parallel-edge half;
  the node half runs with `label:` and `keys:`. Edge properties are
  compared exactly, by key; node values as an index compares them (`1`
  equals `1.0`). Nodes lacking any of the keys are not compared. A group of
  more than two is reported as each later member against the first.
- **Slices (D6).** `limit:` caps the records a call looks at and 10,000 the
  rows it returns; past either the call ends with a `partial` summary whose
  `id` is the same cursor as the end row's `next` (G18: sealed with the
  question; opaque to a caller), which `after:` takes back.
  Running counts (members of the label being counted, entries of the index
  being counted, the text index's totals) travel in the cursor, so a call
  holds nothing between slices, and the slices' rows together are exactly
  one whole run's (`slices_together_report_exactly_what_one_whole_run_reports`,
  with limits of 1, 2, 7, 50 and 1000 records). Memory per call is a few
  batches of records; the parallel edges of one node and the members of a
  label for node duplicates go through an external sort in half of `algorithm_memory()`
  (64 KiB at least), spilling past it. The node half of `duplicates` sorts
  again at every slice, so a slice bounds what it reports, not what it
  reads.
- **Budgets (G2, built).** Every record a check looks at passes through one
  function, `Run::look` in `src/ext/check.rs` (and `Probe::look` for an
  extension's records), and each counts one statement step: `check.run`
  stops on the statement's time and step budget like any procedure
  (`every_algorithm_stops_on_a_step_budget` runs it too).
- **How faults were planted in tests** (`tests/check.rs`), since the graph
  API cannot write one: a bulk load from a source that breaks its contract
  (an edge to a node it never lists) for `endpoints`; for `adjacency`,
  `membership`, `counters` and `indexes`, the database file opened with the
  storage layer below the graph (`storage::db::Db`) and one tree entry or
  counter deleted, added or changed there, then reopened (the same file
  loaded into memory gives the same rows); for `derived`,
  `Graph::ext_write` into the `context` keyspace, and writes made as a
  path below the hooks would make them: since G4 every path runs the hooks
  (D5), so the test makes a write through `Graph::apply_op` and then puts
  the `context` keyspace back as it was before it.
- **On the manufacturing graph** (`bench/tests/mfg_check.rs`, and
  `mfg-bench`'s `check` measurement in `bench/KNOWLEDGE.md`): the database
  checks find nothing; `orphans` and parallel edges are exactly the planted
  faults; `duplicates` of `Tool` and `Part` on the properties the truth
  says their duplicates agree on are exactly the planted pairs and no
  look-alike. For `WorkInstruction` on `text, revision, scope` the planted
  pairs are found among thousands of other candidates: the same design
  element's local instruction at every station of the design is the same
  text, which the truth lists as look-alikes. No choice of keys separates
  them; that is why these are candidates and nothing is merged.

## `structure`: sameness and repetition (colours, classes, templates, path patterns, plan, expand and the quotient *built*)

Graphs made by people repeat themselves. A plant has forty stations built
the same way; each has two sides, each side its work locations, each
location its work elements and their instructions. Described node by node,
the description says the same thing forty times. `structure` finds the
repetition so that it can be said once, and it does so without losing which
station is which.

```
CALL structure.colors(depth: 3, types: [...], dir: "out", props: [...])
CALL structure.classes(by: "neighbours" | "colors", ...)
CALL structure.templates(types: [...], dir: "out", min_nodes: 3, min_count: 2)
CALL structure.paths(types: [...], dir: "out", min_count: 2)
CALL structure.quotient(by: <property or stored partition>)
CALL structure.plan(lambda: 1.0, ...)
CALL structure.expand(of: <class, template or pattern>)
```

- **Colours.** Weisfeiler-Lehman refinement over labels, the chosen
  properties and typed, directed edges. Two nodes have the same colour at
  depth *d* exactly when their surroundings to depth *d* cannot be told
  apart by those things. Colours depend on content only (D7).
- **Classes.** Nodes that are interchangeable in the structure: the same
  labels and the same typed neighbours (`by: "neighbours"`), or the same
  colour at a fixed point (`by: "colors"`).
- **Templates.** A shape that occurs many times along a hierarchy, with the
  list of places it occurs. A template has *slots*: the positions where
  instances differ (their own names, numbers, dates). An instance is a root
  node and its values for the slots. Every instance keeps every one of its
  nodes and properties; the template is a way of writing them down, not a
  replacement for them. `expand` gives back exactly the nodes and edges of
  an instance, and a test proves it for every instance (D1).
- **Path patterns.** Sequences of labels and edge types that many paths
  follow (`Plant -HAS-> Shop -HAS-> Line -HAS-> Station ...`), with counts,
  and runs of nodes with one way in and one way out that can be written as
  one hop with its interior listed.
- **Quotient.** The graph of classes: one node per class with its size, one
  edge per pair of classes and edge type with a count of the edges it stands
  for. `expand` lists a class's members. A quotient is a summary, and says
  so; it is never returned in place of the members without the caller asking.
- **Plan.** Whether writing a graph with a given template, pattern or
  quotient is actually shorter. For each candidate it reports the cost of
  describing it once, the cost of each use, and the cost of the plain form it
  replaces, in the units the `context` extension budgets in. A candidate is
  chosen only when the total goes down. For a lossy candidate (a quotient
  used without its members) the properties and edges it leaves out are
  counted and weighed by `lambda`. This is the minimum description length
  principle applied with the real serializer as the code, so the saving it
  reports is the saving a caller sees.

What is true now for colours and classes (G7; templates, path patterns,
plan and expand are G8, below; the quotient is G9, below that). The user-facing
description is in `docs/EXTENSIONS.md`.

- **Procedures.** `structure.colors`, `structure.classes`,
  `structure.read`, `structure.stored`, `structure.drop`
  (`CREATE EXTENSION structure`).
- **What a colour is.** Depth 0 hashes a node's label names (sorted) and,
  for each key of `props:` (sorted by name), the key and its value in a
  canonical encoding that equates what the engine equates (`1` and `1.0`)
  or a mark for absent. Depth k+1 hashes the node's depth-k colour, its
  number of followed edges, and the sum modulo 2^128 of one hash per edge
  of (direction, the type's name, the depth-k colour at the other end). A
  sum is a multiset hash: no sort and no memory per node, whatever its
  degree. `dir:` is `out` by default; `both` tags the two directions
  apart. Names and values, never ids, enter, so colours are the same for
  the same data under other ids (D7) and are comparable across databases,
  which G12 (`embed.wl`) can build on.
- **The hash and its odds.** SipHash-2-4 with 128-bit output under a fixed
  key (checked against the reference vectors). Equal surroundings always
  have equal colours. For a billion nodes, the chance that two different
  surroundings share a colour at one depth is under n^2/2^129, 1.5e-21;
  the sum weakens this only for a neighbour repeated about 2^40 times and
  more, where it is still under 1e-9. Classes by neighbours do not rely on
  the odds: hash-equal candidates are compared in full.
- **Depth.** A number (default 3), or `"stable"`: refine until a round
  leaves the number of colours over the whole graph unchanged (refinement
  only splits, so that is the fixed point), at most `max_depth:` rounds,
  32 by default; the message says at which depth it stopped or that the cap
  was reached, and the colours returned are those of the stopping depth,
  the same as asking for that depth.
- **Which nodes.** Colours are computed for every node; `labels:` chooses
  the nodes reported, counted as "selected" and kept. A node's
  surroundings include nodes of every label.
- **Classes.** `by: "neighbours"`: labels, `keys:` values (absent is a
  value) and the multiset of (direction, type, neighbour id), exact. `by:
  "colors"`: a kept colouring or one computed in the call. Largest first;
  ties to the smallest first member (by `identity:` value, then id) for
  neighbours and to the smaller colour for colours, both content-only when
  `identity:` is given, so the rows are the same in two databases holding
  the same data, ids aside. Singletons are not listed (`min_size:` 2)
  but are counted; `summary: true` gives the size distribution.
- **Kept colourings (D3, D4).** Keyspace `structure`: `n<name>\0<id>` ->
  16-byte colour, `m<name>` -> the log position it was computed at, depth,
  depth where it was stable, nodes, colours, the code version
  (`structure-colors/1`) and the arguments as JSON; `w` -> the stretch of
  log that holds only this extension's writes, from its start to the end
  of its last record. Fresh means: that stretch starts at or before the
  colouring's position, and the log ends where the stretch does (inside the
  open transaction) or one commit marker later. Each call that writes ends
  with one write holding the metadata and the stretch; its record's size
  does not depend on the stretch's value, so it can say where it itself
  ends (`Graph::log_end`, a read accessor added here: the log position
  counting the open transaction's records). So keeping or dropping one
  colouring leaves the others fresh, and any other change makes all of them
  stale. A rolled-back keep leaves nothing. A colouring kept inside an open
  transaction is fresh until something else is written in it.
- **Decided here.** Staleness is by position, not by comparison: a
  change that a colouring does not depend on still makes it stale. Since
  G5, when the change journal is installed and answers for the
  colouring's position, only a change to a node or an edge makes it stale
  (an index, another extension's writes, a write that changes nothing do
  not); otherwise the rule above applies. Being
  stale is not a fault for `check.run`'s `derived` check (kept colourings
  are not maintained, and say when they are stale); only records that do not
  decode are. `write:` sets the colour as a text property and refuses a key
  of `props:`. `check`'s `duplicates` is unchanged; classes by neighbours
  are where neighbours tell duplicates apart.
- **Bounds (D6).** Node ids, two colour arrays and the selection (41 bytes
  a node) are `StateVec`s within half of `algorithm_memory()`, spilling
  past it; colours are counted and classes formed by external sorts in a
  quarter of it, runs of a class in spilling queues. At most 10,000 rows a
  call, continued with `after:`. A colouring computed in the call is a
  whole-graph computation, so its slices bound what is returned; a kept
  colouring is read in true slices.
- **Budgets (G2, built).** Every loop over nodes or edges calls one
  function, `step(n)` in `src/ext/structure.rs` (per node and per node's
  edges in a round, per node counted, kept, written or classed), which
  counts it against the statement budget; the scans of one node's edges
  count each edge as they go, so a hub's stops with the statement.
- **On the manufacturing graph** (`bench/KNOWLEDGE.md`, "Structure";
  `bench/tests/mfg_structure.rs`): with the hierarchy and catalogue edge
  types outwards and no properties, depth 4 recovers every design and sets
  apart every recorded deviation at 10k, 100k and 1M nodes on both tiers,
  and depths 1 to 3 do not; classes by neighbours of `Tool`, `Part` and
  `WorkInstruction` are exactly the planted duplicates, none of the
  look-alikes, at every size. A colouring of the 1M-node graph at depth 4
  takes 3.5-4 s and adds about 50 MB.

What is true now for templates, path patterns, plan and expand (G8). The
code is `src/ext/structure/` (`templates.rs`, `paths.rs`, `plan.rs`,
`notation.rs`), its surface the procedure list in `src/ext/structure.rs`;
the user-facing description is in `docs/EXTENSIONS.md`, "Templates".

- **Procedures.** `structure.templates`, `structure.expand`,
  `structure.paths`, `structure.plan`, `structure.dictionaries`, and
  `structure.drop(dictionary:)` beside `drop(name:)`.
- **The hierarchy.** The edges of `types:` in `dir:` (`out` or `in`;
  `both` is refused, a hierarchy has a direction). A node is *owned* by
  the node a followed edge reaches it from when exactly one does and it is
  not itself; owners that go round in a circle are cut, so ownership is a
  forest. Decided here: a node reached by two followed edges belongs to
  neither and is shared, so it is written as a reference.
- **A shape** is a root, everything it owns down the forest, and every edge
  going out of those nodes: internal by position, or a reference to the
  node outside. Under `dir: "in"` the root's edge to its owner belongs to
  the owner and is written beside a use. Positions are preorder; siblings
  are ordered by edge type, then a hash of their shape, then their own
  values, then a hash of everything below them, then id (only fully alike
  siblings reach the id), so the same data under other ids is numbered the
  same and siblings line up alike in every instance.
- **Instances are exact.** Roots are grouped by a 128-bit hash of the shape
  (labels, keys, positions, edges, referred node ids) and every member is
  compared with the first in full, so no instance rests on hash odds.
  Values are compared type-exactly (`1` is not `1.0`): a template gives
  back what was stored, where colours equate what the engine equates.
  Constants are the same in every instance; a text value is *derived*
  (`~"x"`, `~N"x"`) when in every instance it is the root's value of the
  same key, whole or its first N bytes, then the same text; everything
  else is a slot.
- **Template ids** hash the definition with referred nodes by identity
  value, or by labels and values without one: content only (D7). Two
  templates that refer to different nodes alike in content would share an
  id; the later ones (by first instance) get `.2`, `.3`.
- **Nesting.** A definition may use another template for one of its parts
  (`.k=Tm`); the nested root keeps the values the outer definition derives
  for it (`.3=T5 code=~16"WE01"`), so nesting rarely adds a slot.
- **Deviations (point 3 of the brief): written plainly.** A station that
  differs from its design has another shape, so it is not an instance of
  the design's template; it is written plainly, with the smaller templates
  of the parts it shares with its design used where they shorten it.
  Template plus a list of differences was not built. Stations that deviate
  the same way are instances of their own template, which says exactly
  what they have.
- **Expand** rebuilds each instance from the definition and its slot values
  alone, after checking the root's shape, constants and derivations in
  full, from the forest under the root alone (it does not read the rest of
  the graph). Instances plus everything they do not cover are the graph,
  node for node, edge for edge, value for value: shown on random forests
  with internal edges, references, parallel edges, edge properties, mutated
  copies and noise, both directions, for any set of templates
  (`on_random_graphs_instances_and_what_they_do_not_cover_are_the_graph`),
  and for every instance of a kept dictionary on the manufacturing graph.
- **Paths.** Patterns are counted level by level from the start nodes
  (`labels:`, or nodes no followed edge reaches), merging the paths that
  reach one node along one sequence into a count, so the cost is nodes
  times sequences per level; at most 100,000 sequences a call. Chains are
  runs of nodes with exactly one followed edge in and one out, no
  self-loop, named by their first interior node; a circle of such nodes has
  no ends and is not a chain.
- **The notation `glider-compact/1`** (`notation.rs`): `context`'s cards and
  edge lines, in full and in a fixed order, one block per node (its card and
  its outgoing edges). The token estimate counts nothing across a newline,
  so a text's bytes and tokens are exactly the sum of its blocks, and a
  choice is priced on the blocks it changes. Definitions, uses, nested uses
  and chain uses are written as `docs/EXTENSIONS.md` shows. A text says its
  version on its first line, and the hash of its dictionary when it has one.
  A decoder in `tests/structure_templates.rs` reads plain and compact text,
  with or without the dictionary inline, back into exactly the graph
  (`the_compact_text_reads_back_as_the_graph_node_for_node_and_edge_for_edge`).
- **The plan** decides by tokens (or bytes): templates largest first, each
  chosen when its uses that are shorter than their plain blocks save more
  than its definition (a chosen instance never has a chosen instance
  inside); nesting smallest first, where the outer definition and its uses
  get shorter by more than a not yet chosen inner definition costs; further
  uses of chosen templates; then chain patterns. Both texts are then
  written and measured; the reported saving is plain minus compact, and the
  rows add up to it exactly
  (`the_plans_saving_is_exactly_plain_minus_compact_as_written`); when the
  compact text is not shorter nothing is chosen and it is the plain text
  (`a_candidate_that_does_not_pay_for_itself_is_not_used`). The choice is
  greedy, not optimal. `lambda:` is accepted and recorded; no template or
  pattern leaves anything out (G9 added the one candidate that does, a
  kept quotient given as `quotient:`, below).
- **Kept dictionaries (D3, D4).** Keyspace `structure`, beside the
  colourings: `d<name>` (revision, code `structure-templates/1`, arguments,
  the hash of the dictionary's text, counts, the hierarchy), `s<name>`
  (each template's root shape and id), `t<name>\0<i>`
  (each definition), `p<name>\0<i>` (each chain pattern), `x<name>\0<i>`
  (the text, in chunks). Freshness is the colourings': with the change
  journal installed and able to answer, stale exactly when a node or an
  edge changed since; otherwise the conservative stretch of the
  extension's own writes, so keeping or dropping a dictionary or a
  colouring leaves the others fresh
  (`a_kept_dictionary_is_stale_only_when_a_node_or_an_edge_changed_given_the_journal`). A text written with a kept dictionary
  names it by hash and does not repeat it; every use is matched against
  the graph in full, the handles of the nodes a definition refers to as
  well, so a stale dictionary costs uses, never truth.
  `check.run` reports kept records that do not decode.
- **A selection with a kept dictionary is local.** `plan(dictionary:,
  nodes:)` builds the forest over the selection alone (`Forest::part`:
  each node's owner from its own edges, followed upwards once to cut
  circles, hashes bottom-up over the nodes whose whole shape is selected),
  reads the dictionary's shape index (`s<name>`: root shape and id per
  template, ~50 bytes each, 23 KB at 1M), decodes only the definitions
  whose shapes occur, matches each candidate root in full, and writes. Its
  cost is the selection, its edges and the owners above it; the text and
  rows are byte for byte those of the whole-graph path (`find: "graph"`;
  `a_selection_written_with_a_kept_dictionary_is_the_text_the_whole_graph_path_writes`).
  Membership is derived, never kept: a node changed since is written from
  the graph as it is now (plainly, unless it still matches exactly), the
  call says the dictionary is stale, and `fresh: "require"` refuses it.
  Whole-graph calls: `templates`, `paths`, `plan` without a kept
  dictionary or without `nodes:`, `expand` without `dictionary:`,
  `templates(dictionary:)`. Local: `plan(dictionary:, nodes:)`,
  `expand(dictionary:)` (the shapes under its roots), `dictionaries()`,
  `drop(dictionary:)`. A dictionary kept inside a `begin()` block goes
  with its rollback and stays with its commit
  (`a_dictionary_kept_inside_a_transaction_block_goes_with_a_rollback_and_stays_with_a_commit`).
- **Handles name one node (review, finding 4).** With `identity:`, a node
  is written `@key="value"`, its first identity key and that key's value,
  and the header says ` identity k1, k2`; a node without one, or whose
  (key, value) another node of the text's scope has, is written `n<id>`
  with the property kept on its card. The scope is the nodes the text
  writes and the nodes their edges reach (the whole graph for a
  whole-graph text); its shared pairs are found by an external sort. A use
  lists by position (`.5=n246`) the nodes it writes by id.
- **A use states only what is true (findings 3, 1, 2).** A kept definition
  records how it names each node it refers to; an occurrence is a use only
  when that handle is the node's handle in this text now, besides its shape
  and values matching in full, so a stale dictionary costs uses, never
  truth. A nested template's edges are matched to the outer one's (not
  counted), and the outer definition writes every edge the nested one does
  not have (under `dir: "in"` the nested root's edge to its owner). A chain
  is written only when every node whose block it changes (where its use
  goes and the source of each of its edges) is written plainly, so no edge
  is written twice. The compact text reads back as the graph for every
  direction (`fuzz_compact_text_reads_back_as_the_graph`, in
  `tests/structure_notation.rs`: 300 random graphs per direction, by
  tokens and bytes, by id and by identity, in memory and from a file).
- **Priced as written (finding 6).** A candidate is priced with the longest
  name it can get (`T99` among up to 99 templates; a kept template's own
  name), so once named it costs at most its price, and every chosen row's
  saving is at least 1 in the measure asked for. Chain patterns likewise.
- **The same answer (D7).** Template ids are content-only always. With
  `identity:` naming a property every node has (or a list: the first a node
  has wins, `["code", "number"]` on the manufacturing graph), the
  dictionary, the plan's rows and the compact text are byte for byte the
  same for the same data under other ids
  (`the_same_data_under_other_ids_has_the_same_templates_dictionary_and_plan`);
  without it, uses carry ids and their lengths can differ. Chains are tried
  and their uses written in the order of their handles, so chain patterns
  are the same too (finding 5). Both tiers give the same bytes.
- **Bounds (D6).** Ids, owners, sizes and the two hashes are 56 bytes a
  node (and 16 more while they are built) in `StateVec`s within half of
  `algorithm_memory()`, spilling past it
  (`forest_state_spills_past_its_budget_with_the_same_hashes`); candidate
  roots are grouped by external sorts in a quarter of it; only roots whose
  forest shape repeats are walked, each at most `max_nodes:` (4,096)
  nodes; instance roots and their costs are `StateVec`s; the plan's marks
  per node are `StateVec`s. In memory and not spilling: the definitions
  (at most 100,000 templates a call, refused past it), the plan's chain
  state, a `nodes:` part (given by the caller), the text when `text:` asks
  for it. Rows at most 10,000 a call, continued with `after:`. Finding
  templates is a whole-graph computation, so a slice bounds what is
  returned, not the work.
- **Budgets (G2).** Every loop over nodes, edges, candidates and instances
  calls `step(n)` in `src/ext/structure.rs`.
- **Left for later.** `context.retrieve(format: "compact")` (G16) writing
  with these; template plus differences for deviations; numbering siblings
  so that id lists fold into longer runs.
- **On the manufacturing graph** (`bench/KNOWLEDGE.md`, "Templates";
  `bench/tests/mfg_templates.rs`): at 10k, 100k and 1M nodes, on both
  tiers, every design is a template whose instances are exactly its
  stations without a deviation (6, 17 and 24 of them) and no deviating
  station is an instance of its design's; side, location and element
  templates are found and nested (151 of 467 chosen at 1M); the 8-hop
  hierarchy path is the first pattern; the whole graph planned takes 18-23%
  of its plain tokens (103M to 18.3M at 1M, dictionary 0.6M), a station
  written with the kept dictionary 12-16%; every instance of the kept
  dictionary (192,865 at 1M) expands exactly. A plan of the 1M graph takes
  78-131 s and 115 MB; a station written with the kept dictionary takes
  2-3 ms at every size, 300 scattered nodes 15-17 ms at 1M, the same text
  as the whole-graph path.

What is true now for the quotient (G9). The code is
`src/ext/structure/quotient.rs`; the user-facing description is in
`docs/EXTENSIONS.md`, "The graph of classes".

- **Procedures.** `structure.quotient`, `structure.quotients`,
  `structure.drop(quotient:)`, `structure.expand(of: <a row's handle>)`,
  and `structure.plan(quotient: <a kept one>)` for the lossy candidate.
- **The partition.** Every node is in exactly one class. A class key is
  the node's labels (by name, sorted) and what the partition says of it:
  `by: "labels"` nothing more; `by: "property", key:` the key's value
  (absent is a value), compared as the engine compares values (`1` equals
  `1.0`), for the nodes of `labels:` (every node when not given); `by:
  "colors"` its colour, from a kept colouring (`colors: "<name>"`, which
  splits the nodes it holds) or one computed in the call from the colour
  arguments (`labels:` choosing the nodes it splits). A node the partition
  does not split is classed by its labels alone, so the quotient of the
  manufacturing graph by station design is the designs' stations apart
  and everything else by kind. Decided here: the labels are part of every
  class key, because a class must say what its members are, and a class of
  every unsplit node of every label would say nothing.
- **Rows.** One per class (`kind, name, id, labels, split, value, members,
  edges, ..., shared, differ, handle`) and one per (class, edge type,
  class) that edges join (`from, to, type, edges, shared, differ,
  handle`). A class row counts its members and the edges leaving them;
  `shared` is every property all members have with one value, `differ`
  every other as `[key, distinct values, members having it]`; an edge row
  says the same of its edges' properties. `id` is a 128-bit hash of the
  class key (an edge row's, of its two class ids and its type): content
  only, never ids, so the same data under other ids has the same quotient
  row for row; distinct classes share an id only by a hash collision
  (under 1.5e-21 for any two of a billion classes, as for colours), and nothing is merged by one: rows
  are formed from keys compared in full. `name` is `Qk` (a class's place
  in the order) and `Ek` (an edge row's).
- **Exact.** Classes are formed by an external sort of (class key, id),
  edge rows by one of (class, type, class); members sum to the nodes and
  edges to the edges. Shown on random graphs with self-loops, parallel
  edges, nodes without labels or properties, for every kind of partition,
  against what the engine's own queries give (`MATCH (n) RETURN
  count(n)`, the nodes' labels and properties, `MATCH (a)-[r]->(b)
  RETURN id(r), id(a), id(b), type(r)` grouped by the classes of a and b):
  `on_random_graphs_and_partitions_the_quotient_is_exact_and_expand_gives_back_what_each_row_stands_for`.
  A node count behind the nodes is an error (a quotient of it could not
  add up), and edges to a node that does not exist (a fault `check.run`
  names) are in no row and counted in the message.
- **Never in place of the members.** Every row's handle is taken by
  `expand`, which gives back, from the graph as it is now, exactly the
  members of a class (`kind: "node"`, every label and property) or the
  edges of an edge row, in slices; the same test expands every class and
  every edge row of every quotient, at slices of 3 and whole. No other
  procedure returns a quotient: `classes`, `templates`, `plan` and
  `retrieve` answer as before; `plan` proposes a kept quotient only when
  given one, as a lossy candidate (below). Membership is never kept: a
  handle is answered by classing nodes now.
- **Order and cursors.** Classes largest first, then by id; then edge
  rows, most edges first, then by id. A cursor names the last row's place
  in that order (a key of it, not a place in a list), so a continuation
  carries on after it whatever changed, and its end row says `fresh:
  "stale"` when the database moved (sealed to the state, as every answer
  computed in the call is). An `expand` names members by id and edges by
  (from, edge id): keys too.
- **Handles.** In the call, `q-<16 hex>-c<32 hex>` (or `-e`): the digest of
  the partition and the row's id; `expand` must be given the same
  partition arguments and refuses another partition's handle. Kept,
  `q.<name>~<keeping>.Qk` (or `.Ek`): the keeping's identity (`kept`) and
  the row's name, resolved through an index the keeping holds (each row's
  class key, or two keys and a type); a handle of a keeping no longer kept
  is refused as data (`replaced`), never answered from another keeping's
  rows. Decided here: kept handles are by name so that a text can give
  them in a few tokens (below).
- **Kept (D3, D4, D10).** `store: "<name>"` keeps, in the `structure`
  keyspace, `q<name>` (version 1: the log position it was computed at,
  `CODE` `structure-quotient/1`, the partition as arguments, the keeping of
  the colouring it was classed by, the counts, and a 128-bit digest of
  every row and index record kept, in order), `r<name>\0<order key>` (the
  rows, handles relative) and `u<name>\0<Q|E><k>` (the index). `name:`
  reads it back in true slices, the end row giving `kept` (a digest of the
  record, so of the content), `revision` and `fresh`; a continuation
  across another keeping is refused (`replaced`); `fresh: "require"`
  refuses a stale one as data. Fresh is as for a colouring (with the
  journal answering, no node or edge changed since; otherwise only this
  extension's own writes since), and, for a quotient by a kept colouring,
  that colouring is still the keeping it was classed by. Keeping answers
  with one row (`name, classes, edge_rows, nodes, edges, revision, kept`)
  and is refused with `after:`; `structure.quotients()` lists the kept
  ones (`..., code, args, kept`); `check.run` reports kept records that do
  not decode. A keep rolled back leaves nothing; one rolled back and made
  again at the same position over other data is another keeping, and over
  the same data the same one
  (`a_quotient_kept_and_rolled_back_then_kept_again_at_the_same_position_over_other_data_is_another_keeping`,
  `a_kept_quotient_says_what_it_was_derived_from_whether_it_is_fresh_and_which_keeping_it_is`,
  `a_kept_quotient_by_a_kept_colouring_is_stale_once_the_colouring_is_kept_again`,
  `a_kept_quotient_is_stale_only_when_a_node_or_an_edge_changed_given_the_journal`).
- **The notation, `glider-compact/2`.** Version 1 and lines of two more
  kinds, which only a quotient's text has: a class line `Qk *n :L ...`
  (n members; their labels, `%` when classed apart by colour, `!k` when
  none has the key that classed them, `k=v` shared values, `~k:d/h`
  differing keys, `->e` the edges leaving them) and an edge line `Ek Qa
  -T{k=v}-> Qb *n` (n edges). A line computed in the call ends `expand
  "<handle>"`; a kept quotient's header names it (`# glider-compact/2
  quotient q.<name>~<keeping>`) and its lines carry no handle, the
  handle being that, a dot and the line's name. A text says version 2
  only when it has quotient lines; every plain and compact text is version
  1 byte for byte as before, so a reader of version 1 still reads them all
  and refuses a quotient's text by its header rather than misread a class
  as a node. A decoder written from `docs/EXTENSIONS.md` alone reads both
  versions and finds no node in a quotient's text, its classes, counts and
  edges equal to the rows, and its handles expanding to that many members
  (`a_quotient_written_in_the_notation_never_reads_as_nodes_and_says_what_to_ask`).
  The text answers in slices like the rows (`text: true`, one `line`
  column; its first row is the header and the legend, counted in the
  slice: `a_quotient_in_text_keeps_to_its_limit_its_header_counted`).
- **Lossy in `plan`.** `plan(quotient: "<kept name>")` adds the quotient
  as a candidate: its text (`use_*`), the plain text of the whole graph it
  stands for (`plain_*`), and what it leaves out in a `left_out` column
  (`[nodes, property values, edges]`, stated only as counts), the plain
  text weighed by `lambda` as the price of that loss. It is chosen when
  its text plus `lambda` times the plain text is less than the compact
  text the lossless candidates make. Decided here: what it leaves out is
  priced at the whole plain text, since it states no node, value or edge
  but as a count, so with `lambda` at 1 (the default) or more a quotient
  can never be chosen, and below 1 it is chosen when `lambda` is below
  `(compact - quotient) / plain`, in the measure asked for
  (`plan_weighs_a_kept_quotient_as_lossy_and_chooses_it_only_when_lambda_allows_loss`).
  Without `quotient:` a plan's rows, columns and message are as before.
- **Bounds (D6).** Per node: an id and a class (16 bytes); per class: size,
  first member, hash, edges, rank (48 bytes): `StateVec`s within half of
  `algorithm_memory()`, spilling past it; classes, values, edges and rows
  go through external sorts in a quarter of it. A quotient computed in the
  call reads the whole graph (and a computed colouring) each slice; a kept
  one is read in true slices. Expanding a handle in the call reads every
  node (and computes the colouring again for a partition by computed
  colours); a kept one's class handle reads the nodes of its first label.
  At most 9,999 rows and the end row a call.
- **Budgets (G2).** Every node, property, edge and sorted entry counts
  through `step`; a stop is the budget's error and a stopped keep leaves
  the keyspace as it was
  (`a_quotient_stops_on_a_budget_and_a_stopped_keep_leaves_nothing`).
- **The same answer (D7).** The rows, the text and the end rows' content
  are the same for the same data under other ids, in memory and from a
  file, in slices or whole
  (`the_same_data_under_other_ids_has_the_same_quotient_row_for_row_on_both_tiers`),
  and pinned on a fixed graph under Rust 1.74 and current stable
  (`tests/g9_pinned.rs`).
- **On the manufacturing graph** (`bench/KNOWLEDGE.md`): by station design
  it recovers every design and its count exactly at 10k, 100k and 1M
  nodes (6, 17 and 24 designs), members and edges add up, and its text is
  3,495 / 11,921 / 26,540 tokens against 950,841 / 10,395,457 / 103,283,695
  plain and 218,539 / 2,042,312 / 18,305,853 compact; computed in the call
  0.08 / 0.83 / 9.7 s, a kept one read in 0 to 3 ms.

## Three algorithms by name: `louvain`, `ppr`, `steiner` (*built*)

*Built (G9). Shown by `tests/algo_louvain.rs`, `tests/algo_ppr.rs`,
`tests/algo_steiner.rs` and `tests/g9_pinned.rs`; the user-facing
description is in the README, "Algorithms", and `docs/EXTENSIONS.md`.*

Built-in algorithms gained three names, each answering in slices with the
shared end row (unlike the older ones, which return every row): a cursor
names a key of its documented order, so a continuation carries on from it,
and its end row says `fresh: "stale"` when the database moved between
slices. Each computes its whole answer at every call; a slice bounds what
is returned, not the work. None writes (`write:` is refused).

- **`CALL louvain()`**: communities by modularity with levels (Blondel,
  Guillaume, Lambiotte and Lefebvre), over the projection as an undirected
  multigraph (`dir: "both"` by default, `type:` and `tier:` as for every
  algorithm): an edge is an entry in each endpoint's list, a self-loop two
  in its own, each weighing one (edge weights are not read). Every sum and
  every gain (`k_in(C) * 2m - k_v * tot(C)`) is in integers and compared
  exactly, so no rounding can turn a tie. Nodes move one at a time, in
  rank order, to the neighbouring community with the largest gain, staying
  unless a move gains strictly, ties to the community of the
  lowest-ranked node; sweeps repeat until none moves (at most
  `iterations:`, 50), then communities become the nodes of the next level,
  numbered by their first member in rank order, until a level merges
  nothing (at most `levels:`, 32). The rank is the node id, or with
  `identity:` the identity value (first key a node has), so with every
  node identified the communities and their numbers are the same for the
  same data loaded in any order. Rows `id, community, levels` (and
  `identity`), by id; `level:` picks the level `community` gives;
  `summary: true` gives `level, communities, modularity`. The modularity is
  computed exactly at each level and equals the definition's computed
  from the edges a query returns, to 1e-12, on random graphs with
  self-loops and isolated nodes; every move raises it, so it is never
  below the singletons', and on the test graphs never below one community
  (0). It does not promise the best partition (Louvain is a greedy local
  search; finding the best is NP-hard), nor stability under small changes
  (measured below).
- **`CALL ppr(seeds: [...])`**: personalised PageRank from weighted seeds,
  by the local push `context.retrieve` runs: one implementation
  (`context::ppr`), and one reading of the settings (`Push::from`:
  `alpha`, `epsilon` from `budget`, `depth`, `max_fanout`) and of the edges
  followed (`Walk::from`: `dir`, `types`/`type`, `labels`) for both
  callers. Seeds are ids, `[id, weight]` pairs, or ids with `weights:`;
  each must exist and weigh above 0. Rows `id, node, mass, score, hops`:
  `mass` is the estimate (`p + r`), `score` what `retrieve` ranks by (mass
  over degree to the power `normalize`, 1 by default as in `retrieve`), by
  mass then id. Shown equal to the scores `retrieve(format: "rows")`
  returns for the same seeds and settings, under eight settings
  (`ppr_gives_exactly_the_scores_context_retrieve_ranks_by`), and within
  1e-6 of a power iteration of personalised PageRank written in the test,
  linear in its seeds' weights, with a fine epsilon
  (`ppr_with_a_fine_epsilon_is_personalised_pagerank`). What `context.rs`
  gained for it: `Walk`, `Push`, `Mass` and `ppr` made visible to the
  crate, `Push::from` (the settings, moved out of `retrieve`) and
  `rank_score` (the degree-normalised score, moved out of `retrieve`'s
  closure); `retrieve`'s behaviour is unchanged.
- **`CALL steiner(nodes: [...])`**: a tree connecting the given nodes, by
  Mehlhorn's construction of the Kou, Markowsky and Berman approximation,
  every edge counting one: shortest-path regions grown round every given
  node at once (a node reached at the same distance from several keeps the
  least (region, parent's rank, edge)), the cheapest join between each two
  regions that touch, a minimum spanning tree of the given nodes over the
  joins (Kruskal, ties by region and rank), each join written out as its
  two paths. Its edges are at most `2 (1 - 1/l)` times the fewest any
  connecting tree has, `l` that tree's leaves: checked against the optimum
  found by brute force on 300 small random graphs, and exact (a shortest
  path) for two nodes
  (`steiner_is_within_its_bound_of_the_optimum_found_by_brute_force`).
  Given nodes not connected to one another: the tree is the group holding
  most of them (ties to the group of the lowest-ranked), the others are
  rows of kind `unreached`, and ids that are no node `missing`. Rows `kind,
  id, from, to, type, given` (and `identity`): the tree's nodes, its edges,
  then the unreached and the missing, each by id. Among parallel edges the
  choice goes by a hash of type and properties, then id, so with
  `identity:` the tree's nodes and its edges' ends and types are the same
  for the same data loaded in any order. The bound is for the undirected
  view (the default); with `dir: "out"` or `"in"` it is a tree of
  followed edges, without the bound.
- **Common rules.** Per-node state is `StateVec`s within the algorithm's
  memory, spilling past it (louvain's levels above the first hold one entry
  per pair of neighbouring communities; steiner's joins go through external
  sorts); no recursion; both tiers give the same bytes, in memory and from
  a file; louvain and steiner are pinned on a fixed graph under Rust 1.74
  and current stable. Every loop counts through `meter::Count`, compiled
  with `Free` (counting nothing) when no budget is set; a stop is the
  budget's error and there is nothing to leave behind (they write
  nothing).
- **Measured** (`bench/KNOWLEDGE.md`, "Quotient, communities, PPR and
  Steiner trees"): on the manufacturing graph louvain's first level lies
  inside lines (purity 0.999) and its top level does not recover lines or
  shops (NMI 0.30 and 0.24 at 1M nodes), because the shared catalogue ties
  stations of one design across lines; moving 1% of the edges moves 27 to
  38% of the top level's nodes; label propagation finds 1 or 2
  communities there. `ppr` takes 0 to 2 ms at every size; `steiner` is a
  whole-graph computation (4.5 to 6.4 s at 1M). Counting with no budget
  set costs nothing measurable (louvain against a copy without counts,
  pinned, interleaved, with a control).

## `vector`: vectors beside the graph (*built*)

*Built (G10). Shown by `tests/vector.rs`; measured by `mfg-bench --only
vector` (`bench/KNOWLEDGE.md`, "Vectors"); the user-facing description is
in `docs/EXTENSIONS.md`.*

A vector is not a good property. As a list of floats it costs nine bytes an
element on disk and thirty-two in memory, cannot be searched, and says
nothing about where it came from. `vector` stores vectors in the extension
keyspace as packed 32-bit floats, in named *spaces*.

```
CALL vector.create(space: "text", dims: 384, metric: "cosine", of: "node",
                   labels: ["WorkInstruction"], model: "...", model_version: "...", at: "...")
CALL vector.put(space: "text", ids: [...], vectors: [[...], ...], hashes: [...])
CALL vector.get(space: "text", ids: [...])       CALL vector.hashes(space: "text", ids: [...])
CALL vector.delete(space: "text", ids: [...])
CALL vector.search(space: "text", vector: [...], top: 10, labels: [...], min_score: 0.3, fresh: "require")
CALL vector.similar(space: "text", id: 42, top: 10, in: "other")
CALL vector.stale(space: "text", limit: 1000, after: "...")
CALL vector.spaces()        CALL vector.drop(space: "text")
```

A space records, once, everything needed to know whether two vectors may be
compared and where they came from:

| field | meaning |
|---|---|
| `dims`, `metric`, `normalized` | the shape; `metric` is `cosine`, `dot` or `l2` |
| `of` | what its vectors are about: `node`, `edge` or `key` (a group of nodes or a whole graph, named by the caller with a string) |
| `follows` | what makes them stale: `self` (the node or edge itself, the default) or, for node spaces, `edges` (the node and the edges at it) |
| `labels` | for a node space, the labels whose nodes are expected to have a vector (optional) |
| `algorithm`, `config` | what computed them and with which settings |
| `model`, `model_version` | for supplied vectors, the model the application used |
| `code` | the version of the application that wrote them (`vector/1`, this extension's format, when not given) |
| `at` | a time the caller supplies; the engine records no clock |
| `created` | the log position the space was made at |

What is true now, and what this slice decided where the plan was open:

- **A definition is never altered.** `create` with a name that exists and
  the same definition does nothing; with any other definition it is
  refused ("... would make its vectors incomparable; CALL vector.drop(...)
  and create it again"). Decided: no field may change, not even `labels`
  or `at`, so that a space's record is the record of every vector in it.
  `vector.spaces()` lists every field with `vectors`, `bytes` and
  `revision`, the position of the space's last change (a put, a delete,
  `CLEAR`), by name, in slices (G18: `limit:`, `after:`, the end row).
- **Storage.** Keyspace `vector`: `!n` the next space number, `!d<name>`
  the definition, `c<space>` count, bytes and last change, `v<space><id>`
  the vector as `dims` little-endian 32-bit floats and nothing else,
  `m<space><id>` the revision it was written at and the source hash. Ids
  are 8 bytes big-endian, so vectors sort by id; a key space files its
  vectors under the key's bytes. Vector and metadata are apart so that a
  search reads nothing but floats and `confirm` of an unchanged source
  rewrites only 8 bytes and the hash. A vector costs **4 bytes a dimension
  and 48 bytes beside**, plus its hash: 4.75 bytes a dimension at 64
  dimensions, 4.13 at 384, 4.06 at 768, counted as keys with the namespace
  and values (what `spaces()` reports); the database's growth is measured
  in `bench/KNOWLEDGE.md`.
- **Put.** In batches of up to 10,000, all or none: every item is checked
  before anything is written. Refused: a vector of the wrong length, an
  element that is not a finite 32-bit float (`1e39` is refused, not
  stored as infinity), an id that does not exist (for node and edge
  spaces), the same id twice, ids for a key space or keys for another,
  and an all-zero vector in a cosine or a normalised space. *Decided: a
  normalised space normalises* (in 64-bit floats, then stored as 32-bit),
  it does not refuse. All vectors of one call carry the same revision,
  `log_end()` before the call's single record (the journal's convention).
  **A put always stores what it is given** (after the space's
  normalisation), whatever hash it carries: `get` afterwards returns it.
  The cheap path for unchanged sources is its own call,
  `vector.confirm(space:, ids:, hashes:)`, which takes no vectors: it
  marks as current (rewrites the revision of) the vectors whose stored
  hash equals the one given, and returns the ids that did not match
  (`hash differs`, `no vector`, `no hash stored`), which is the list a
  maintainer then makes vectors for. Under 200 log bytes for one vector,
  against 1,650 for putting a 384-dimension one. (The first version took
  a put with an unchanged hash as "current" and dropped the vector given;
  the review's
  `a_put_with_an_unchanged_hash_does_not_silently_keep_another_vector`
  failed before.)
- **Search is exact.** Every candidate is scored, the best `top` (at most
  9,999 since G18, room for the end row) kept in a bounded heap, ties to the lower id (key spaces: the
  lower key, bytewise). Scores in 64-bit floats, element by element in
  index order, written as a loop from `+0.0` (a library `sum` starts at
  `-0.0` on current Rust and at `+0.0` on 1.74, which changed the sign of
  an exact zero between toolchains), and with a negative zero made
  positive, so scores equal as numbers are equal as bits and tie to the
  lower id on every toolchain and target; the query is normalised when
  the metric is `cosine` or the space is normalised: `cosine` is q·s/|s|
  (q·s in a normalised space), `dot` q·s, `l2` −|q−s|, negated so that for
  every metric higher is closer and `min_score:` means the same thing. A
  query is held to the stored vectors' rule: every element a finite
  32-bit float. Then no score can overflow: each term is below 1.2e77 and
  65,536 of them below 7.6e81, far inside f64; a score that is not finite
  all the same (a record corrupted below the engine) refuses the search
  rather than ranks on it. The tests compare every metric, normalised or
  not, with ties, `top` from 1 to more than the space, with `labels:` and
  `min_score:`, against a brute-force computation written in the test
  with its own loops and ranking by numeric equality (`partial_cmp`, not
  `total_cmp`), on both tiers, on stable and on 1.74. `labels:` makes the
  label members the candidates (read from the label index a batch at a
  time) instead of every vector; it applies to node spaces only. A query
  of the wrong length, outside the 32-bit range, or all zeros where it
  must be normalised is refused.
- **Similar.** `similar` reads the stored vector of `id:` (or `key:`) and
  searches its own space, or `in:` another one only when every field that
  bears on what a vector means agrees: dimensions, metric, normalised or
  not, algorithm, configuration, model, model version and code version;
  otherwise it is refused naming every field that differs. Decided: `of`
  and `follows` need not agree (a node's vector may be compared with an
  edge's made the same way); `labels`, `at` and the name do not bear on
  meaning. `normalized` must agree whatever the metric, cosine included,
  so the rule has no exceptions. The vector searched from is not listed
  when the two spaces are about the same kind of thing.
- **Deletes.** A deleted node's vectors go with it in the same transaction,
  in every node space, by every path G4 lists (`DELETE`, the API,
  `apply_op`); a deleted edge's in every edge space, including the edges a
  node delete takes with it. Rolled back, nothing moves. The hooks are
  wanted only while a space exists (edge writes only while an edge space
  does), so a database with the extension installed and no space pays
  nothing on writes.
- **`CLEAR`** wipes every vector, metadata and count record (they are not
  configuration) and keeps the definitions; the bulk hook writes each
  space's count as zero at the clear's position.
- **Staleness (D4).** Each vector is `fresh`, `stale` or `unknown`:
  - *stale*: the journal holds a change to what the space follows after
    the position the vector was written at: for `follows: "self"` its node
    (kind `node`: labels, properties, existence) or its edge (kind `edge`);
    for `follows: "edges"` its node or an edge added, removed or changed at
    it (kinds `node` and `adjacency`). A vector computed from farther
    away (two hops, a community) can change when nothing at its own node
    did: **this is where the engine's knowledge stops**. The journal says
    which nodes' own edges changed and nothing about reach; a procedure
    that computes such vectors works out its own reach from the changed
    ids and puts what it recomputes. Also stale: a vector whose position,
    or its space's creation or last change, lies past the database's
    `log_end()` (never trusted, whatever the journal says);
  - *unknown*: `changes` is not installed or cannot answer (purging,
    holding positions past the database's), the vector was written before
    the journal's floor (before it was installed, released past, pushed
    out by the cap, or before a `CLEAR`), or the journal holds an entry
    past the database's position. For a key space, any node or edge change
    after the vector makes it unknown: the engine cannot tell what a key's
    vector was made from. Never fresh;
  - *missing* is the fourth state, for nodes of the space's `labels` that
    have no vector (a node with two of them is counted once).

  **Whether a space is current, at a constant cost.** Counting the states
  reads every vector, and a search is asked on behalf of a waiting user,
  so a search does not count by default. It reports `space current: yes`
  (recorded complete at revision P and nothing at all written to the
  database since), `undetermined` (recorded complete at P, and the
  database has been written to since: whether that touches this space has
  not been established; worded so it reads as neither fresh nor stale, and
  naming `vector.stale`, `counts: true` and `vector.complete`, which
  establish it), or `unknown` (never recorded since the space last lost a
  vector, or the record cannot be trusted). `yes` is never said without a
  count that found the space entirely fresh and nothing written since.
  *Who records it and when*: only `CALL vector.complete(space:)`, an
  explicit act a maintainer runs after bringing a space up to date. It
  counts the space and, only when no vector is stale or unknown and no
  node of its labels lacks one, writes one record, `k<space>`, holding
  the position the count started at (P) and the end of that record itself
  (its size is known before it is written, as `structure`'s chain is);
  otherwise it reports the counts and writes nothing. **No question
  writes**: `search` and `similar` (whatever `fresh:` and `counts:`),
  `spaces()` (with or without counts), `stale`, `get` and `hashes` leave
  the keyspace and the revision as they found them, in every state of the
  space (`no_question_writes_whatever_state_the_space_is_in`). A question
  that writes would move the revision (D2), make other derived data judged
  by position look stale, join and fail with a caller's transaction, and
  be impossible with read-only access. `put`, `confirm` and `delete` never
  record completeness either, even when a batch would leave a space
  complete. *How it is read*: `yes` when the log ends where that record
  ends, or one commit marker later and committed; otherwise
  `undetermined`. Since G18 the record is read as the last commit left it,
  and with writes pending in the open transaction the answer is never
  `yes` (`undetermined` from a committed record, `unknown` without one).
  The journal is never read for it: the first version
  walked the journal's entries since P on every search, which the review
  measured at 57 ms for a 10-vector space beside 200,000 entries
  (`a_default_search_on_a_small_space_does_not_walk_the_whole_journal`
  failed before). A delete of a vector (`vector.delete`, or a node's or
  edge's delete) removes the record; `CLEAR`, `vector.drop` and `DROP
  EXTENSION vector` remove it with everything else. *Where it is not
  trusted*: P, the record's end, the space's creation or last change past
  `log_end()` (an image or a copy of a later state): `unknown`. Anything
  written since, a floor raised in the journal or the journal dropped and
  installed again included, is `undetermined`, and a count then judges
  each vector against the journal as above. A put that fails takes its
  statement back, and a failed block rolls back the record with it. Shown
  by
  `a_search_says_cheaply_whether_its_space_is_current_and_never_claims_what_it_has_not_established`,
  `the_record_that_a_space_is_current_is_not_trusted_where_it_must_not_be`,
  and the review's
  `no_mutation_leaves_a_space_said_current_when_a_count_says_otherwise`
  (18 kinds of change, four kinds of space).
  The exact counts stay available: `counts: true` on `search`/`similar`
  (in the message), `vector.spaces(counts: true)` (columns `stale`,
  `missing`, `unknown`; `current` and `current_since` are always there),
  and `vector.stale`. `fresh: "require"` uses the record when it says
  `yes` ("established from the record, without a count" in the message)
  and otherwise counts without recording, and says so, naming
  `vector.complete`, so a caller who keeps taking the slow path knows to
  record the space once it is up to date. It refuses unless the space is
  fresh.

  The journal is read through its Rust API: `oldest` and `answers` once a
  call, then one `entry` lookup a vector; a key space reads the journal's
  node and edge entries once a call (`since` in slices) for the newest
  change. `vector.stale` lists the non-fresh vectors in id order with
  `revision` and `why`, then the missing nodes label by label, in slices
  (`limit:` at most 9,999 rows and the end row, at most 100,000 records
  looked at a call, continued with `after:` set to the end row's `next`);
  the slices together are the whole list. `search` and `similar` report each returned row's
  state and, in the message, whether the space is current, the revision,
  and the counts (`stale S, missing M, unknown U`) when asked; with
  `fresh: "require"` they are an error unless the space is current, or,
  for `similar`, when the vector searched from is not fresh. Counting
  reads every vector's metadata and journal entry and every member of the
  space's labels, about as much again as a scan; reporting currency reads
  one record, or the journal's entries since P (measured).
- **Positions past the database's (the journal's review).** A vector or a
  space whose position is past `log_end()` is stale; shown by copying a
  space from a graph further along into one behind
  (`a_vector_or_space_past_the_databases_position_is_stale`). An image
  (a file's, a memory snapshot's), a replica (base and log) and crash
  recovery hold the same keyspace, byte for byte, and give the same
  search and `stale` answers as their source
  (`an_image_a_replica_and_recovery_hold_the_same_vectors_and_answers`).
- **Check.** `Extension::check` reports, under `check.run`'s `derived`:
  records that do not decode or belong to no space (`bad_record`), a
  vector for an id that does not exist (`orphan`), a vector of the wrong
  length (`length`), an element that is not finite (`not_finite`), a
  revision, creation or change past the log's end (`future`), a vector
  without metadata or the reverse (`unpaired`), and, over a walk from the
  start in one slice, a count or bytes that disagree with the space's
  record (`count`). A search over a record of the wrong length is an
  error that names `check.run`.
- **Bounds (D6).** Search holds `top` candidates and a batch; `stale` and
  the counts read 512 records or 4,096 label members at a time; a put,
  delete call takes at most 10,000 ids, a get, hashes or confirm call 9,999 (G18: room for the end row); `drop` deletes
  4,096 records a write (all in the statement's transaction). Every loop
  over vectors or members passes through `step(n)` in `src/ext/vector.rs`,
  one line per vector, the one place G2 is to count.
- **For other extensions** (`glider::ext::vector`): `spaces`, `space`,
  `stats`, `get`, `put` (with `Item`), `confirm`, `delete`, `current`, `prepare`, `score`,
  `search` (with `Search`, returning ids and scores), `Judge` (a vector's
  state and why) and `tally`.
- Left out, as planned: an approximate index (G17, only if exact search
  proves too slow), computing any vector (`embed`), seeding
  `context.retrieve` from a search (G15). Also left out: `labels:` for
  edge spaces (edge types expected to have a vector), and staleness
  beyond a node's own edges (above).
- A vector never stands in for a node. A search returns ids and scores;
  what the node is comes from the graph.

## `embed`: vectors from structure (fastrp, propagate, pool, edges, wl *built*)

Procedures that compute a space from the graph, with no model and no
dependency, deterministic for a seed (D7):

| procedure | what it computes | recomputes after a change |
|---|---|---|
| `embed.fastrp` (*built*, G11) | random projections averaged over neighbours, optionally starting from another space's vectors | the nodes within reach of the change, exactly |
| `embed.propagate` (*built*, G11) | each node's vector blended with its neighbours' from an existing space, by edge type and distance: structure added to a text space, staying in that space | the nodes within reach, exactly |
| `embed.walks` | random walks and skip-gram training (DeepWalk; node2vec with `p` and `q`; edge types as tokens for typed graphs) | walks from the changed nodes with the rest held still; a full run when drift passes a threshold |
| `embed.ppr` | a sketch of each node's personalised PageRank | the nodes within reach |
| `embed.wl` (*built*, G12) | a hashed count of Weisfeiler-Lehman subtrees: for a node's surroundings, a set of nodes, or the whole graph | the nodes within reach, exactly; the sets they are in; the graph's whole |
| `embed.graph2vec` | a trained vector per set of nodes over those subtree counts | as `embed.walks` |
| `embed.pool` (*built*, G11) | a vector for a set (surroundings, community, graph) from its members' vectors | the sets touched |
| `embed.edges` (*built*, G11) | a vector per edge from its endpoints and its type | the edges touched |

Networks that are trained by gradient descent over the graph (GraphSAGE,
graph attention) need automatic differentiation and are not built into an
engine with no dependencies. They are compared against the procedures above
on the same retrieval task from outside the engine, and their vectors can be
stored in a space like any other supplied vector. `embed.propagate` is the
untrained core of the mean-aggregating form.

Which of these is worth using is a question for measurement, not for this
note. The benchmark below decides, and its results are recorded in
`bench/KNOWLEDGE.md` ("Embeddings").

What is true now for `fastrp`, `propagate`, `pool` and `edges` (G11). The
code is `src/ext/embed.rs` (the run, its state, the shared phases) and
`src/ext/embed/` (`layered.rs` for `fastrp` and `propagate`, `pool.rs`,
`edges.rs`); shown by `tests/embed.rs` and `bench/tests/mfg_embed.rs`;
measured by `mfg-bench --only embed`; the user-facing description is in
`docs/EXTENSIONS.md`.

- **What each computes.** `fastrp` is FastRP (Chen et al. 2019): a very
  sparse random start per node (+1 or -1 with probability 1/(2s) each),
  drawn from the seed and the node's id, its `identity:` value or (an
  addition, `start: "labels"`) its label names; mixed with another
  space's vector with `from:` and `mix:`; scaled by degree^`normalization`;
  `iterations` layers, each the sum over the followed edges of the layer
  below at unit length; the vector the weighted sum of the layers (and
  `self_weight` of the start) at unit length. `propagate` takes the
  weighted mean (by `type_weights:`) over neighbours that have a vector,
  hop by hop, and sums the hops with `weights:`, each hop at unit length
  in a cosine or normalised source; it keeps the source's dimensions,
  metric, model and model version. `pool` takes the mean of its members'
  source vectors, for a node and its `radius:` neighbourhood
  (`around:<id>`, or `around:<identity value>`), for a property value
  (`<key>=<value>`) or for the graph (`graph`). `edges` combines the
  endpoints' vectors (`mean`, `hadamard`, `difference`) and adds a random
  unit vector per type. The space each writes records the algorithm, every
  setting as canonical JSON (with the source space's name, definition and
  creation), the code (`embed-fastrp/1`, ...), `follows: "edges"` for the
  layered ones, and is never altered: other arguments under the same name
  are refused, as `vector.create` refuses them.
- **Decided here.** A node with no followed edges gets its start; a
  propagated or pooled vector with nothing in reach, or an edge an
  endpoint of which has none, has no vector (a cosine space cannot hold a
  zero). Means forget multiplicity: a hub with two leaves and one with one
  look alike two hops out under `start: "labels"`; that is the method,
  and the test says so. The degree exponent is one of -1, -0.5, 0, 0.5, 1,
  computed with a square root and a division, because a general power is
  not correctly rounded on every target. With `from:`, `fastrp` keeps the
  source's dimensions (no projection).
- **The same bits (D7, point 2).** Every sum is a loop in a fixed order (a
  node's adjacency: outgoing then incoming, by type then edge id), in
  64-bit floats from +0.0; every iterate and partial sum is stored as
  32-bit floats between layers in every kind of run, so a run in one
  call, in pieces and an update compute the same function of the same
  stored values. The vectors of every procedure on a fixed graph are
  pinned by a checksum that passes on stable and on Rust 1.74
  (`the_bytes_are_pinned_across_toolchains`), and both tiers give the
  same bytes (`the_same_database_arguments_and_seed_give_the_same_bytes_on_both_tiers`).
  With `identity:` (and with `start: "labels"`) the same data under other
  ids, built in another order, gives vectors within 1e-6 an element and
  the same five nearest neighbours of each node by code
  (`with_identity_the_same_data_under_other_ids_gives_the_same_vectors_within_tolerance`):
  the starts are the same and the sums differ only in order. On
  WebAssembly: `bench/wasm/embed-check.mjs` runs the statements of
  `tests/embed_fixture.cypher` (every procedure, a source space) in the
  `wasm32-unknown-unknown` build under Node and prints a checksum of the
  vectors read back as JSON; `the_fixture_statements_give_the_pinned_vectors_through_json`
  pins the same checksum for native builds, and the two agreed. Nothing
  here uses a function a target may round differently (only `+ - * /`,
  `sqrt` and conversions).
- **A run, in pieces (D6, point 4), and its cursor (G18's shape).** Every
  procedure is a sequence of phases, each a walk in ascending order over
  node ids, edge ids or records. A call's table is one row with the run's
  totals (`space`, `procedure`, `mode`, `affected`, `recomputed`,
  `written`, `removed`, `calls`, `why`), then the end row of
  `src/ext/slices.rs`: `complete` says whether the run is done, `next` is
  the cursor to carry it on. Where it stopped (phase, level, last id) and
  how many records the call handled are in the message, which is not
  contract. `limit:` caps the records one call handles; the same call with
  `after:` set to `next` carries the run on. The cursor (`run:<token>`
  sealed with `slices::seal`) names the run and the digest of every
  argument but `after:` and `limit:`: continued with other arguments it is
  refused as an error (misuse); passed to another database (a reopened
  file, a replica, an image, a restore), after a node, edge or adjacency
  changed or the source or target space was written by someone else, or
  after another run replaced it, the call answers `answered: false` with
  reason `replaced` and no other column: an
  answer, which costs a block nothing, writes nothing, and says to call
  again without `after:`. A call without `after:` starts the run again
  (the previous run's scratch is removed); `restart:` is gone. One call
  without a limit is the same walk without the stops, so the slices'
  result is the whole run's, byte for byte
  (`a_run_in_pieces_gives_exactly_what_one_call_gives`, every procedure in
  slices of 1, 2, 7 and 50, following `next` from the data;
  `between_pieces_other_statements_run_and_a_change_makes_the_run_start_again`).
  Between two calls the run sees at once whether anything at all was
  written since its last call ended (the log ends where it did, or one
  commit marker later); if something was, the change journal (open view)
  must say that no node, edge or adjacency changed. A run inside a block
  rolls back with it. While a run is under way the target space's
  completeness record is removed, so searches say `unknown`; a run never
  records a space complete; `vector.complete` does, after.
- **A run's working state is scratch, beside the database (review of
  G11).** Everything a run needs between two records (the layered
  procedures' iterates and weighted sums, one 32-bit row per node in four
  slots, two by parity each so a redone call reads what the layer before
  wrote; the sets an update works over, a byte per id; the keys a pool
  wrote and touched; the run's own record with its phase, cursor and a
  pool's partial sum) is kept in files of its own (`src/ext/embed/scratch.rs`):
  `<db>-tmp/embed/run-<token>/` beside a database file, where the
  engine's spill files go, or `glider-embed-<pid>/run-<token>/` in the
  system temp directory for a graph in memory; where there is no
  filesystem (WebAssembly) in memory, refused past `algorithm_memory()`.
  Rows and sets are read and written through a page cache within half of
  `algorithm_memory()`; a call's changes stay in the cache and are written
  back when it ends (under a budget a call ends its piece before they
  fill three quarters of it; one that must write back in the middle
  marks its run busy first). None of it is logged, replicated,
  checkpointed into the database file or moves the revision: a call that
  writes no vector moves nothing (`a_runs_working_state_is_not_logged_and_lives_beside_the_database`),
  and a full run grows the database and the log as putting the same
  number of vectors with `vector::put` in one transaction does, within 5%
  (`a_full_run_costs_the_database_what_putting_its_vectors_costs`; the log
  carries the vectors once, about 1.02 times their bytes). A call marks
  its run record busy before its scratch files change and clears it as
  its last act, so a call that fails after they changed leaves its run
  busy and the next call answers `replaced`; one that fails or is stopped
  before (the usual case, below "Budgets") costs only itself (below, "After the independent
  review"); a call rolled back after it ended leaves the log behind the
  run's record, and the next call answers the same. The scratch is
  removed when a run finishes, is refused, started again or cancelled,
  and when its graph object is dropped; a new run removes leftovers
  (under a database file every directory not live for this graph object
  or not named by the database; in the system temp directory this
  process's directories that are not live, and the runs of processes
  Linux proves gone).
- **Losing scratch loses only work.** The token of a run in progress is
  live, in the process, for the graph object that started it
  (`Graph::telemetry_id`). The database names the run (`r<space>`), so a
  reopened file, a crash and recovery, a restore, an image or a replica
  finds a run whose scratch is not its own, and the call says it must
  start again (`after_a_crash_mid_run_the_run_says_it_must_start_again`:
  a file database forgotten mid-run, the log replayed at open;
  `a_replica_taken_mid_run_says_the_run_must_start_again`: a replica of
  base and log and an image, both mid-run; the source carries on, and its
  scratch is not touched by the copy's restart). A space is never left
  part old and part new while saying it is done: its completeness record
  is gone until `vector.complete` runs after a finished run.
- **What stays in the keyspace, and why.** `r<space>`: the token of the
  run in progress, written when a run starts and removed when it ends
  (two small records a run, so that a copy of the database knows a run
  was cut short); `p<space>`: what an unfinished run has written (whether
  it is an update, from which base, a digest of its arguments, where the
  target stood after its last write), rewritten by each call that wrote
  and removed when a run finishes; `T<space><key>`: the groups and keys an
  unfinished pool run touched, removed likewise; `d<space>`: the last finished run (the space's number
  and creation and the position its result reflects), where updates
  start from; `m`/`M`: for `pool` by property (and by radius with
  `identity:`), which group each node was counted in and each group's
  members, so that an update can take a moved node out of its old group
  (about 40 bytes a member; nothing for the other procedures); and the
  vectors themselves, in the `vector` keyspace. Nothing is written to the
  graph (D1, point 6:
  `nothing_is_written_but_vector_spaces_and_deleted_nodes_take_their_vectors`
  compares the exported graph before and after every procedure, full and
  update).
- **After the independent review (G11-fix-2).**
  - *A space derived from a space sees every change to it.* An update
    reads the source's vectors put after its base (their metadata) and,
    new, the vectors removed after it: `vector::delete` (by an
    application, another extension or an embed run) leaves a tombstone
    `x<space><target>` with the position, removed when the target gets a
    vector again or its node or edge is deleted (whose removal the
    journal records, so a hook's removal leaves none); `vector::removed_after`
    lists them. An embed run's own removals go through `delete`
    (`delete_seen` is gone), so a chain of spaces updated on a schedule is
    exact at every link: `chains_of_spaces_updated_in_pieces_are_full_runs_after_every_round`
    (twelve spaces, every procedure from a supplied space and from embed
    spaces of every kind, three links deep, sixteen seeds, ten rounds of
    edge, label, property, delete, source put and source removal changes,
    updates in pieces of 1, 3, 11, 29 and whole, each compared with a full
    run) and the reviewer's case,
    `a_vector_an_upstream_update_removed_is_gone_downstream`. Without the
    tombstones the harness fails.
  - *No update from what a cut-short run left.* A full run removes
    `d<space>` in its first call, so until a run finishes an update
    refuses ("a full run that did not finish"), or runs whole under
    `otherwise: 'full'`. An update's own writes are redone by the next
    update from the same base, and what a pool update touched is kept as
    `T<space><key>` until a run finishes, so an update cut short and
    started again recomputes the groups and keys it had moved:
    `an_update_never_works_from_what_a_cut_short_run_left` cuts every
    procedure, full and update, after every piece, cancelled or
    abandoned, and requires a full run's bytes or (after a full run only)
    a refusal. Without the `T` records it fails.
  - *A failed call is a cut-short run.* The suspicion was right: a call
    that fails after crossing a layer has overwritten, in its page
    cache's write-backs, the slot the layer it resumes from reads.
    Now a call marks its run record busy in scratch before it writes
    anything and clears it as its last act; a run found busy answers
    `replaced`. `a_failed_write_anywhere_in_a_run_costs_only_work` fails
    every single write of runs in pieces in turn (through
    `embed::fail_write_after`, hidden, for tests; every write to scratch
    and to the database passes through one `fail_point`), with one page
    of cache a file so write-backs happen mid-call, and requires each
    space to end as a full run's; with the busy check removed it fails.
  - *Groups go by exact value* (decided at the second review: the
    engine's integer-against-float equality past 2^53 rounds the integer
    and is not transitive, so it cannot be the reference for a kept
    artifact). A property value's group key is its JSON with a float that
    holds a whole number an integer can hold written as that integer, any
    other float as its shortest decimal, NaN as `NaN`: `1` and `1.0` share
    a group, `1` and `'1'` do not, 9007199254740992 and
    9007199254740992.0 share one and 9007199254740993 is apart from both
    (`pool_groups_go_by_exact_value_at_the_edges`: both sides of 2^53, the
    ends of the integer range, 2^60 against the integer its shortest
    decimal prints, -0, NaN, infinity, nested lists; and
    `pool_groups_are_the_engines_own_groups` against the engine's own
    grouping wherever its equality is exact).
  - *An interrupted update starts again as an update.* `p<space>` records
    what an unfinished run wrote (update or not, its base, a digest of its
    arguments, and the target's put and removal positions after its last
    write); a new update accepts writes to the target past the base when
    they are exactly that unfinished update's
    (`an_interrupted_update_starts_again_as_an_update`, after a
    `replaced` answer and after a cancel), and still refuses anything
    else (`a_target_written_by_something_else_still_refuses_an_update`).
  - *Scratch goes with its graph object* (`Graph`'s drop calls
    `scratch::graph_dropped`), the process's directory with it when
    empty. No process removes another's scratch (decided at the second
    review: a sweep that took absence from `/proc` as proof removed a
    live run's scratch from another pid namespace): what a killed process
    left stays, and `docs/EXTENSIONS.md` says how large it gets and how an
    application points scratch elsewhere and clears it
    (`scratch_does_not_outlive_its_graph_or_its_process`: a child process
    that aborts mid-run leaves its scratch, a later run does not touch
    it, and a run in another pid namespace under `unshare -Urpf
    --mount-proc` leaves this process's live run able to carry on; the
    namespace part is skipped, saying so, where `unshare` is missing).
  - *Tombstones only where they can be read, and counted.* Only spaces
    of nodes keep tombstones, since only they can be a source; a node's
    tombstone goes when it gets a vector again or is deleted, so a space
    holds at most one a node of the graph. The space's `Stats` count them
    (`tombstones` in `vector.spaces()`, their bytes in `bytes`), `check.run`
    compares the count, and a put into a space without tombstones looks
    nothing up for them
    (`tombstones_exist_only_where_they_can_be_read_and_are_counted`, the
    reviewer's churn over a radius and a property pool and a propagated
    space; `tombstones_survive_an_image_a_replica_and_recovery`).
    `vector.put` of 100,000 vectors of 64 dimensions, one call per 1,000,
    pinned to one core, nine alternating runs, median ns a vector, against
    the code before tombstones and a control of the head against itself:
    a space of keys 2,786 before, 2,852 now, control 2,882; a space of
    nodes 2,870 before, 2,870 now, control 2,733. The control moves up to
    5%, so no difference shows above it.
  - *A dropped space leaves nothing.* Every `embed` call first removes
    what is kept for spaces that are gone (`d`, `p`, `r` by name, checked
    against the space's number and creation; `m`, `M`, `T` by number,
    found by skipping from one number to the next), and the extension's
    `check` names them as `orphan` until then
    (`a_dropped_space_leaves_nothing`, dropped, and dropped and made
    again).
  - *A call that fails before it writes costs nothing.* The busy mark is
    written just before the call's first write to its scratch, so a bad
    argument, a refusal or a failure at the call's first write leaves the
    run as it was (`a_call_that_fails_before_writing_costs_nothing`). A
    call can end its piece early, at the last record handled, the way
    `limit:` does: `Cx::take` returns false, the phase saves its cursor,
    the call flushes and returns `next`. A budget uses the same exit.
  - *The reason.* `restart` is gone; a cursor that cannot be carried on is
    `replaced`, the reason the slice beside this one adds for a cursor
    whose keeping is gone: the caller does the same thing (ask again
    without `after:`), so the two are one reason, whichever merges second
    joins the descriptions.
- **The first version** kept the working state in the keyspace. It was
  transactional for no reason: a run logged about seven times its
  vectors (2.09 GB for 311 MB of vectors at 1M), shipped them to
  replicas, and the 1M database file grew from 0.66 GB to 8.3 GB over the
  measurement. The review asked for the change above; its numbers are in
  `bench/KNOWLEDGE.md`.
- **Bringing a space up to date (point 3).** `update: true` starts from
  the position the space's last finished run reflects (`d<space>`, kept
  by the run's last call). For `fastrp` and `propagate` the reach set is
  the nodes the journal names since then (kinds `node` and `adjacency`)
  and the nodes whose source vector was put since (read from the source's
  metadata, only when the source was put to since), widened `iterations`
  (`hops`) times against the followed direction: a shortest path from a
  node to a changed one runs over unchanged edges until it meets one, so
  the old and the new graph agree on what is within reach. The layers are
  then computed over that set widened `iterations - 1` times along the
  followed direction, from the same per-node function, and the vectors
  of the reach set written (those of changed nodes always, the others only
  when their bits differ). `pool` recomputes the centres within `radius`
  of a change, or the property groups a changed node left or joined (the
  group each node was counted in is kept: `m<space><id>`, and each
  group's members), or the whole graph's mean when any node changed.
  `edges` recomputes the edges the journal names and the edges at nodes
  whose source vector was put. Shown on random graphs with random changes
  through every kind of write (statements, the API, `begin()` blocks,
  batches, JSON Lines, `apply_op` with moved edges and deletes, source
  vector puts, rolled-back blocks, index definitions, writes that change
  nothing), for ten configurations of the four procedures, in slices of
  1, 5, 37 and whole, against a full run into another space after every
  round
  (`an_update_gives_byte_for_byte_what_a_full_run_gives_after_random_changes`);
  reaching one hop short, skipping source changes or forgetting a node's
  old group each make it fail. On the manufacturing graph every update is
  byte for byte the full run's at 10k and 100k nodes on both tiers.
- **When the journal cannot answer**, the call says why and refuses, or
  with `otherwise: "full"` makes a full run and says why in `why`
  (`when_the_journal_cannot_answer_an_update_says_so_and_refuses_or_runs_whole`):
  no finished run, the space made again, the journal not installed or its
  floor past the last run (installed later, released, capped, `CLEAR`),
  the target space written by something else, or a source vector removed
  by `vector.delete`. For the last two the vector slice records, per
  space, where it was last put to and where a vector was last removed
  other than by a node's or edge's delete (`w<space>`,
  `vector::touched`); a hook's removal is in the journal already
  (`vector::delete_seen`). A run never leaves a space part old and part
  new while saying it is done.
- **Decided here: the base is the last finished run, not the completeness
  record.** A key space (`pool`) is never fresh by `vector.complete`'s
  count after anything changed, since the engine cannot tell what a key's
  vector was made from; an update from the completeness record would then
  never be possible for pools. The run's own record is exact for every
  procedure.
- **Every node change counts, and an edge counts at both ends.** The
  journal does not say which property changed, so a node whose unrelated
  property changed is recomputed (and, being named by the journal,
  rewritten so that it is fresh again); nor does it keep a removed edge's
  ends, so the adjacency entries of both ends are taken, whichever
  direction is followed. Under `dir: "out"` an edge added into a catalogue
  tool changes only its source's vector, but every user of the tool is
  within reach and recomputed (measured below: 425,000 nodes for 100
  such edges at 1M, of which 881 vectors changed). A downstream space
  then sees the rewritten nodes as changed source vectors.
- **Known limit: an update after a change at a hub costs a full run.**
  After 100 edges to shared tools the nodes within reach are most of the
  graph (425,029 of 1,023,660 at 1M) and an update costs a full run,
  although only 881 vectors changed. Two remedies are follow-ups, not
  built: the journal keeping a removed edge's ends (so that reach can
  follow the direction a procedure follows), and recomputing a hop only
  where the hop before actually changed (so that reach stops where the
  bits stop changing).
- **Known limit: `embed.propagate` is unproven.** Blending text vectors
  with their neighbours' did not help the benchmark's questions with the
  stand-in text vector and hurt from 100k nodes on, and the stand-in is
  itself weaker than text search. Whether propagation helps is to be
  settled with real text embeddings by the application's benchmark; until
  then it is a procedure that works as specified and has not been shown
  to be worth using.
- **The vector slice's review (point 7).** `vector.confirm` refuses an id
  given twice, before anything is written
  (`confirm_refuses_an_id_given_twice`). Also added to `vector` for this
  slice: `vector::create` (a definition made from Rust), `unmark`, `has`,
  `metas_after` (a space's targets and revisions in slices), `touched`,
  `delete_seen`, `hold`/`release`/`held` (a space a writer has not
  finished, never fresh), `def_key_of`, and `Target::bytes`/`from_bytes`
  made public.
- **Budgets (G2).** Under a budget, a run in pieces completes, and a call
  that runs out of budget costs at most its own work
  (`tests/embed_budget.rs`).
  - *Counting.* Every loop goes through `step(n)` (`meter::steps`): one
    step a record (`Cx::take`), one a followed edge, counted as the
    adjacency is walked (`Follow::each` over `for_each_adj_while` with a
    `Tally`, so a hub stops where the budget does), one a vector put or
    removed (`vector`). Keyspace scans and the scratch's set scans look at
    the meter every 4,096 records or every page. With no budget `step`
    is the meter's one thread-local decrement and `take` looks at nothing
    more: the cost table's fastrp row is unchanged (bench/KNOWLEDGE.md).
  - *Ending in time.* `meter::remaining()` (added to the budgets slice:
    steps and milliseconds left, counting nothing) is read at each
    record. A call ends its piece at the last record handled, as at
    `limit:`, when the steps left are no more than the most one record of
    this run has taken (its own steps, not the vectors it wrote) plus the
    writes still pending; under a time budget, once half of the call's
    time is gone or less than twice the longest record of this call is
    left. Steps are exact and kept: the most a record takes is in the run
    record, and, for a run whose stop came before its record could say so,
    in the process (by graph object, space and arguments, forgotten when
    the run finishes or the graph object goes: at most one entry for each
    space of each live graph object). Time is never kept beyond the call
    that measured it: it measures the machine as much as the record.
  - *Too little for one record, by steps,* is refused before the record
    starts: `the statement's step budget leaves N steps, and a record of
    this run takes up to M ...: too little for one record; give max_steps
    of more than ...` (and the same for a call that takes more before its
    first record than the budget leaves). The first call of a run knows
    nothing of a record's size: under too little it is stopped (the
    budget's own error, as for any procedure), the stop teaches it, and
    every later call under no more is refused. Under a step budget a run
    is never stopped twice at the same place.
  - *Too little, by time.* The first record of a call always starts; a
    pause (a descheduled process, swapping) stops a call or ends its piece
    early, and costs only that call. A call stopped by time before a
    record finished, three times in a row at the same place (the same
    cursor, or a run's first call), is followed by one refusal there under
    no more time: `the statement's time budget was spent before a record
    of this run finished, 3 times in a row at this place, with up to B ms
    each: too little for one record; give max_millis of more than 2B`.
    The count is forgotten at that refusal, at any answer for that space
    and arguments, and with the graph object, so a fresh run, or the same
    place later, is never refused for what an earlier run, call or space
    measured. A run under a budget comfortably enough for its records
    completes whatever pauses happen, unless three calls in a row at one
    place are each paused past the budget
    (`pauses_of_any_length_anywhere_never_stop_a_run_with_time_enough`,
    `a_time_budget_too_small_is_said_within_a_few_calls_with_a_number`:
    on `meter::test_clock`, a clock only tests move, with each record's
    time set by `embed::on_record`, so neither depends on the machine).
  - *A stop costs only its call.* A stop is an error, never an early end:
    the statement rolls back what the call wrote to the database, and the
    call's scratch changes were never written back (they stay in the page
    cache, or a memory run's overlay, until the call's last act), so the
    run carries on from the cursor the last call answered. The budget is
    looked at once more after the last vector is written; nothing after
    that look counts a step. A stop inside a larger statement after the
    call has returned would roll back writes its scratch records; the
    next call then answers `replaced` (as for any statement rolled back
    after the call), costing the run, not the database.
  - *Statements.* embed commits nothing on its own: its writes are
    `ext_write` and `vector` writes inside the statement, its scratch is
    not the database, and it runs no `BEGIN`, `COMMIT`, `COMPACT` or
    importer, so nothing in it meets `refuse_in_block`.
- **The end row (merged with the freshness slice).** An embed call is an
  answer in slices about a kept record: the space it writes.
  - `kept`: the keeping of the space's definition record, as
    `vector.spaces` and `vector.search` name the space; the same in every
    slice of a run, another once the space is dropped and made again.
  - `revision`: the committed revision the call read.
  - `fresh`: `stale` while the run is in progress (the space holds, where
    the run has not reached, vectors from before it or none); `unknown`
    when the run has finished, as `vector.search` says until
    `vector.complete` records the space. Never `fresh`.
  - `next`: `run:<token>.<call>`, sealed by `slices::seal` to the question
    and the space's keeping, with the check digest: a cursor changed in
    any character, cut short, spliced from two, or typed without its seal
    is refused as malformed, never continued. One a later call of the
    run has superseded answers `replaced`.
  - A space a run is writing is *held* (`vector::hold`, a record `h` of
    the space, written with the run's first call and removed with its
    last): until the run finishes, no search, count or `vector.complete`
    takes the space for fresh, however the run is cut short, cancelled or
    left (`fresh: "require"` is refused as `stale`). Dropping the space
    removes it.
  - Tests: `tests/embed_end_row.rs`.
- **Identities (D10).** What the extension makes or compares, and why no
  rollback, crash and recovery, image, replica or second database at the
  same address makes two different things look the same:

  | identity | made of | why not |
  |---|---|---|
  | run token | process id, graph object number, a count in the process, 8 random bytes | live only in the process's map against the graph object that made it: a reopened, recovered, copied or replicated database, or another at the same address, is another object, and its call answers `replaced`; a rolled-back run's marker is gone with it, and a new run never gets the same token |
  | the run's nonce | 8 random bytes and a count, written into the database's run marker by every call that writes, in its statement, and into the run record beside the database | a call rolled back after it returned leaves the marker with the previous nonce, so its record no longer matches and the next call answers `replaced`, whatever log positions the database reaches. **Fixed here:** before, "nothing written since" was the log position alone, which a rollback hands out again (`a_call_rolled_back_after_it_returned_is_never_carried_on`) |
  | cursor | token, the call that gave it, the question's digest, the space's keeping, the revision, a check digest | the call number refuses a cursor a later call superseded (`an_older_cursor_of_a_run_is_refused_once_a_later_call_gave_another`); the keeping is the definition record's content (number, creation, arguments), and a definition made again identically after a rollback is still reached only through a token |
  | last finished run (`d`) | space number, creation, the log position the run ended at | written in the statement of the run's last writes, so it exists only where they do; an update reads the change journal since its position, which answers only for its own lineage (otherwise a full run, or the refusal) |
  | busy mark | the run record beside one graph object | never shared and never copied: a call of another object cannot open it |
  | unfinished update (`p`), touched groups (`T`), pool membership (`m`, `M`) | space number, creation, arguments' digest, positions of `vector`'s last put and removal | written in the same statements as the vectors they describe, and compared with `vector`'s record of its last put and removal, written in the same statements: a rollback takes both |
  | remembered stops and record sizes (the process memo) | graph object number (never reused in a process), space name, arguments' digest | decide only a budget (a refusal or an earlier end of a piece), never what a run writes; forgotten with the graph object, when the run finishes (steps), at any answer and at the refusal (time) |
  | space number and creation | `vector`'s committed count, and the log position the space was made at | both handed out again by a rollback of the transaction that made the space, but everything naming them is written in that transaction and goes with it, except the scratch, which is reached only through a token; a committed count is never handed out again in its lineage |

  Where the build has no source of randomness (the wasm build has
  none) the eight bytes are a fixed sequence for each instance, so a
  token and a nonce are unique there only through the count kept in
  the process: two instances given the same statements hand out the
  same cursors. Nothing reaches such an instance from another one (it
  cannot export or take an image), so no two runs can be confused by
  it; a token or a nonce is an identity, never a result.

- **`embed.wl` (G12).** What a neighbourhood, a set or the graph is built
  like, comparable across databases (the code is
  `src/ext/embed/wl.rs`; the user-facing description in
  docs/EXTENSIONS.md).
  - *Colours* are `structure.colors`' for the same `types:`, `dir:` and
    `props:`: the depth-0 hash, the refinement and the edge term are
    one code (`structure::colour0`, `refine`, `edge_term`), called by
    both. A run computes them depth by depth into its scratch (16 bytes a
    node a depth), not logged, gone when the run ends.
  - *Targets and features.* A node's vector counts the nodes within
    `depth` followed hops, each with its colours at the depths `k` with
    `k + hops <= depth`, so it depends on the node's surroundings to
    `depth` hops and nothing else; a set's (`by: "property"`, grouped as
    `embed.pool` groups, through `embed.pool`'s own grouping code) and the
    graph's (`by: "graph"`) count every member's colours at every depth.
    A feature (depth `k`, colour `c`) adds the sign of the top bit of
    `h = SipHash(W, k, c)` to element `lo(h) mod dims`; counts are summed
    as integers, stored as 32-bit floats (exact below 2^24 an element), in
    a cosine space that is not normalised.
  - *What it means.* The inner product of two vectors is the subtree
    kernel (the pairs of equal colours at equal depths, one from each)
    plus a collision term: for each element, the products of different
    features' signs and counts that land on it. It is zero when no
    element holds two features present in the two targets, and otherwise
    has mean zero and variance at most (|a|^2 |b|^2 + k^2) / dims
    (Weinberger et al., 2009). Colours collide with probability under
    n^2 / 2^129 at a depth (structure's bound); a node pair the colours
    tell apart at `depth` has different vectors unless the hash of its
    depth-`depth` features collides as well.
  - *Content only.* Names and values, never ids, enter the colours and
    the features, and integer sums do not depend on order: the same
    content under other ids, in another load order, on the file tier or
    in another database gives the same bits
    (`vectors_depend_on_content_only_across_ids_orders_tiers_and_databases`).
  - *Updates.* The journal's node and adjacency changes, widened `depth`
    times against the followed direction, are every node whose colours or
    vector can have changed; node targets among them are recomputed, and
    no others (`an_update_recomputes_the_targets_a_change_can_reach_and_no_others`
    counts them). Colours are recomputed over that set widened `depth`
    times along the followed direction, depth `k` within `depth - k` of
    it. A set is recomputed when a reached node is or was in it, with all
    its members' colours (so a large set costs its size on every change
    that reaches it); the graph's vector whenever anything changed.
  - *Runs.* Everything the other procedures' runs guarantee holds, shown
    by the same harnesses with `wl` added: chains of spaces updated in
    pieces (`W`, `WB`, `WP`, `WG`, and `PW`, `OW` derived from `W`), a
    run cut short after every piece, every single write failed, budgets
    and stops, the end row, cursor, hold and identities
    (`tests/embed_chains.rs`, `tests/embed_budget.rs`,
    `tests/embed_end_row.rs`). Shared with `embed.pool`: a node that
    stays in its group on an update now leaves its membership records as
    they were (before, they were deleted and written again).
  - *The kernel, checked* (`inner_products_are_the_subtree_kernel_computed_directly`):
    colours from `structure.colors`, surroundings from a breadth-first
    walk, features hashed as written above; at 8,192 dimensions every
    product equals the kernel plus exactly the collision terms, and the
    kernel itself where nothing collides; at 64 dimensions the same, and
    at least 8/9 of the pairs within three standard deviations.
- **Left out, as planned:** trained embeddings (`walks`, `graph2vec`),
  subtree counts (`wl`), networks trained by gradient descent, an
  approximate index, text models (the benchmark's stand-in text vector is
  in `bench/src/embed.rs`, not in the engine).
- **On the manufacturing graph**: see `bench/KNOWLEDGE.md`, "Embeddings".

## `context`: what changes (scope, weighted and vector seeds, identity *built*, G15)

`context.retrieve` is where the rest is put to use for a language model.

*Scope, weighted and vector seeds, identity and the answer as data are
built (G15). Shown by `tests/context_scope.rs`, `tests/context_seeds.rs`,
`tests/context_identity.rs`, `tests/context_budget.rs` and
`tests/context_pinned.rs` (with `bench/wasm/context-check.mjs`); measured by
`mfg-bench --only context` (`bench/KNOWLEDGE.md`, "Context"); the
user-facing description is in `docs/EXTENSIONS.md`. The compact form,
expansion of templates and the version are G16.*

What is true now:

- **Nothing changes for a caller who asks for nothing new.** A call that
  passes none of the options below answers byte for byte as before, in every
  column and the message, on both tiers, on Rust 1.74 and in the wasm32
  build: about a thousand statements over a generated graph (every option
  `retrieve` had, `search`, `paths`, `schema`, the functions, errors
  included, without the text index, with it and after dropping it) are
  digested in `tests/context_pinned.rs` and `bench/wasm/context-check.mjs`,
  and the digest was taken on the code before this slice. Decided: one
  exception, an option whose name begins with `scope`. Before, any unknown
  option was ignored; a misspelt scope (`scope_lables:`) ignored would show
  the caller what it meant to hide, so such a call is now checked and
  refused like any call of the new shape.
- **The new shape.** A call that passes any option G15 added (`scope_*`,
  `weights`, `vector_*`, `identity`, `database_facts`, or `data: true`
  alone) has every option checked against the list `retrieve` knows (a
  misspelt one is an error that names it) and answers with what a caller
  acts on as data, in the same statement as the text (D4, "What a caller
  acts on is data"). Text and JSON forms: their columns, then `budget`,
  `revision` (the committed revision read; under a scope, see below),
  `reached` (nodes the walk reached), `seeds` (each seed's handle, where it
  came from, `given`, `query` or `vector`, the weight it started with and
  whether it is shown), `left_out` (nodes reached and not shown, edges at
  shown nodes not shown, whether that count is a lower bound, and why:
  `budget`, `fanout`, `depth`, `memory`, `omission_line`), `expand` (every
  shown node with edges left out, by type with counts: everything the
  omission line says and what it had no room for; each handle is accepted
  back as a seed), `space` (the vector space searched, or null),
  `statistics` (under a scope, with words searched through the text index:
  `kept` or `counted`, below; null otherwise) and the end row
  (`src/ext/slices.rs`). Of the kinds of sliced answer, `retrieve` is none:
  it answers whole, in one slice, its end row `complete` and no cursor.
  The end row's `kept`, `revision` and `fresh` are the space's as
  `vector.search` gives them when one was searched, otherwise `revision`
  the committed revision read. Rows: per node `seed` and `left`, and
  `revision`, `reached`, `left_out`, `space`, `statistics` on each row. A
  read never writes: no revision moves, no keyspace changes.
- **Nothing a scoped answer returns moves when only hidden things change
  (first review, finding 1).** The revision is a position in the log: it
  moved by exactly the bytes written anywhere, so a scoped caller could
  watch how much the others wrote, and when (two writes to a hidden node
  moved it 619, 2,647, 22,676). Every column, every field of the end row
  and the message were asked the question. What moves with writes the
  scope hides is the database's, not the scope's: the committed revision
  (the column and the end row's), and what a space's record says (when it
  was recorded complete, whether anything at all was written since).
  Under a scope these are withheld: `revision` is null, the end row's
  `revision` is null and a space's `fresh` is `unknown`, unless freshness is
  established for what may be seen (`fresh: "require"`, which counts only
  visible vectors and either answers `fresh` or refuses). Decided: a caller
  that needs the database's facts (an application keying a cache by graph
  version) asks for them by name, `database_facts: true`, and gets the
  revision and the space's record as an unscoped call does; what comes
  back then describes the whole database, is for the application, and must
  not be shown to the reader the scope protects. Everything else (counts,
  omissions, `expand`, seeds and their weights, `statistics`, the space's
  `kept`, the message) depends only on what may be seen. The proof is in
  the differential harness, for every option: after each call it makes a
  write to what is hidden (a hidden node's property, a hidden node added
  or deleted, an edge from a visible node to a hidden one, a hidden node's
  vector) and asks again: every byte the same
  (`a_scoped_call_answers_as_the_call_on_a_copy_without_what_is_hidden`;
  the reviewer's case, 2,000 and 20,000 bytes, with the text index,
  `fresh: "require"` and rows, in
  `writes_to_what_is_hidden_change_nothing_a_scoped_call_returns`, which
  failed before). The harness also asks the same scoped call of the copy
  without the hidden nodes, which answers by the scope's rules: every
  byte the same, with nothing left out of the comparison. Not covered:
  timing, and whether a space is held by a run that writes it (a held
  space is refused under `fresh: "require"` for every reader: it is a
  state of the space, not of a hidden node).
- **A scope** is an allow-list: `scope_labels:` (a node needs one of them)
  and `scope_key:` with `scope_values:` (its value of that key must be one
  of them), both when both are given. Matching is exact: the same type and
  the same value bit for bit (`1` is not `1.0`, a list value matches
  nothing); the engine's own comparison equates an integer with a float,
  which past 2^53 is not exact, and is not used. Everything else is not
  there for the call: the walk does not push to it, a node's degree and its
  omissions do not count it, an edge to it is not followed (two visible
  nodes joined only through a hidden one are not joined), a seed or a
  `seen:` entry naming it is an id that does not exist, the text search does
  not scan, count or rank it, and its statistics (the number of documents,
  their lengths, each word's document frequency, the index's cap on
  postings read) are those of what may be seen, so a hidden node moves no
  score; a vector search does not score it, so it never takes a place among
  the nearest. The proof is a comparison with an independent reference
  (`a_scoped_call_answers_as_the_call_on_a_copy_without_what_is_hidden`, and
  its file-tier twin): for random graphs, scopes (labels, values of three
  types, both), seeds (some outside the scope, some missing), queries with
  and without the text index, vector seeds, weights, identity, every form
  and budgets from 32 to 1,200 tokens, the scoped call gives exactly what
  the same call without a scope gives on a copy of the graph from which the
  test deleted every node it worked out to be hidden (same ids), every
  column but the database's facts (below), the end row, the message and
  the errors. What the scope costs: one read of a neighbour's node (labels
  and one property) for each adjacency entry the walk looks at, and, with
  the text index, the scope's kept statistics (one lookup) or a pass over
  the scope's nodes (its labels' members, or every node when it has none),
  plus every posting of the query's words. Timing is out of scope: how
  long a call takes can depend on what is hidden.
- **Weighted seeds.** `weights:`, one positive finite number a seed, in
  order. Decided: zero (a seed that starts with nothing), negative,
  infinite and not-a-number weights are refused, with an error that names
  the seed and says to leave out a seed that should not count; so are a
  list of another length and a seed given twice with two weights (given
  twice with one weight it is that seed once, as an unweighted repeat always
  was). Weights are relative: each is divided by the largest, so equal
  weights are each exactly 1, what an unweighted seed weighs, and the
  answer is byte for byte the unweighted one
  (`equal_weights_give_exactly_what_unweighted_seeds_give`, every column);
  with no walk, a seed's score is its share
  (`importance_starts_in_proportion_to_the_weights`). Seeds are admitted
  in the order given, as before: the weight sets where importance starts,
  not which seed a tight budget shows first.
- **Seeds from a vector search** in the same call: `vector_space:`, and the
  query as `vector:` (numbers) or `vector_of:` (a node; its vector in
  `vector_from:` or the same space is the query), the `vector_top:` (5)
  nearest, beside or instead of `seeds:` and `query:`. Only node spaces.
  The default search is `vector.search`'s, exact, ties to the lower id, the node
  searched from left out (as `vector.similar` leaves it out), with what may
  not be seen left out before ranking. `vector_probes:` opts into the native
  angular index for cosine spaces, after `CALL vector.index`; it searches
  approximately and reranks its eligible shortlist by exact scores. The
  exact path remains the default. Weights from scores: for `cosine`
  and `dot` the score (a hit scoring 0 or less is not near and is not a
  seed), for `l2` 1 / (1 + distance); with other seeds, the vector seeds
  are scaled to weigh together `vector_weight:` (1) times what the others
  weigh together. Two spaces are compared only when `vector.similar` would
  compare them (`incomparable`), so vectors of different models or shapes
  are never mixed. The space stands as for `vector.search` (the code is
  shared: `vector::standing`): its `kept`, `revision` and `fresh` are in
  the end row, and with `fresh: "require"` a space (or the vector searched
  from) not fresh is refused as data, reason `stale`, the cannot-answer
  shape. Under a scope, a count (asked for by `require` on a space not
  recorded current) counts only the vectors and label members that may be
  seen, so a hidden node's stale vector neither refuses the call nor shows
  in it (`a_hidden_nodes_stale_vector_does_not_refuse_a_scoped_call`, which
  failed when the count was the whole space's); the record that a space is
  current is the whole space's, true of every part. Decided: that record,
  like `revision`, describes the database, not the scope (`undetermined`
  says something was written since it, as the revision moving does), and
  a copy with nodes deleted has lost it, so the comparison with such a copy
  holds for spaces not recorded current. Shown by `vector_seeds_are_the_nearest_with_their_scores_as_weights`
  (against `vector.search` and `vector.similar`, every metric, with ties),
  `vector_seeds_weigh_together_what_they_are_told_against_the_others` and
  `fresh_require_refuses_as_data_and_spaces_that_differ_are_never_mixed`.
- **Identity.** With `identity:` (a key, or a list: the first a node has
  wins), every node the answer writes is written `@key=value` and nothing
  is written by id (first review, finding 2: a handle written `@code="x"`
  because no other node the walk reached had `x` was refused when passed
  back if a visible node elsewhere had it, and the refusal pointed to an
  `nN` the answer never gave). Now every handle written names its node
  alone among everything the scope may see, so it is accepted back as a
  seed, in `seen:` and in `vector_of:` and means the node it was written
  for, and two replicas write the same bytes. Where the values cannot give
  that, the call is refused before writing anything, with an error that
  names the value: `identity: @code="x" is the value of 2 nodes that may
  be seen, ...`, or that a node it would show has no value. The check is
  for the nodes the answer writes, in the answer's order (so the first
  that fails is the same on every replica), and is a lookup a node through
  the indexes on the identity key of every label a visible node can carry
  (the scope's labels, or every label of the database); an application
  that wants it cheap creates them (`CREATE INDEX ON :L(code)`). Without
  them the same check is one pass over what may be seen for all the nodes
  of the answer, with the same answer: which path is taken can depend on
  labels the scope hides, so neither may change the answer, only its
  time. A handle passed back is found the same way (index lookups, a pass
  otherwise). The rule of the compact notation (an id where a value is
  shared within a text's scope) is replaced here by the refusal: G16 will
  write the compact form with the same handles. Order follows content:
  cards list labels by name and properties by key rank and name (the
  store keeps them in the order names were first seen); each node's
  neighbours are pushed to, scanned and admitted in the order of their
  identity, and ties in every ranking go to the lower identity (then the
  edge's content: its other end, type, direction and properties), so the
  walk's sums round the same way; JSON names nodes by handle and edges by
  their ends; a rows answer's `id` is null. Three things change with it so
  that nothing depends on ids: a node with more than `max_fanout`
  neighbours has all of them read when it is shown (its counts are then
  exact, never "at least"); the text index reads every posting of the
  query's words, not the first 50,000 by id; and `scan:` (the first nodes
  by id) is refused. Shown by
  `the_same_data_under_other_ids_gives_the_same_bytes_for_the_same_call`
  (random data loaded twice in different orders, memory and file, with
  and without the text index and vector seeds, 750 calls naming nodes by
  handle: byte-identical but for `revision` and the end row's `kept`, a
  space's definition named by the position it was made at) and
  `every_handle_written_names_its_node_among_what_may_be_seen` (the
  reviewer's case refused naming the value, then once the value is unique
  every handle accepted back for its node; a hidden twin ignored under the
  scope and refused without it; a node with no value; with and without the
  index).
- **A scope's text statistics are a kept record (first review, finding
  3).** A scoped call with words had to count the visible documents and
  their lengths on every call, a pass over the scope (0.45 s scoped by
  value and 0.9-1.0 s by label at 1M, against 35 ms unscoped).
  `CALL context.keep_scope(scope_labels:, scope_key:, scope_values:)`
  counts them once (a pass over the scope, a step a node, bounded by the
  statement's budget; one row, so no slices) and keeps them in the
  `context` keyspace under the scope's canonical form (labels sorted and
  once each, the key, the values exactly encoded, sorted and once each):
  identified by what the scope is, so a record is used for that scope
  named in any order and for no other. `drop_scope` drops it, `scopes()`
  lists them. Decided: the record is kept current by every node write in
  the writing transaction (the hook that keeps the index's own statistics
  takes off what a node counted if it could be seen before and adds what
  it counts if it can be seen after), not judged fresh by the journal:
  freshness judged by position would turn stale at a write to a hidden
  node, and a call telling the caller it had no fresh statistics would say
  that something hidden changed. A record present is therefore current; a
  rollback takes it back with the writes; building or dropping the index
  and `CLEAR` remove it; a database with the index and no kept scope pays
  one seek a node write. A scoped call with words reads the record (one
  lookup) and otherwise counts as before; either way the answer is byte
  for byte the same, and `statistics` says `kept` or `counted`, so an
  application can count the slow calls and keep the scopes it serves. The
  differential harness asks every call with the text index both ways
  (keeping the scope, then dropping it): the same bytes but for that
  column; `kept_scope_statistics_stay_what_counting_gives_and_serve_only_their_scope`
  compares the kept record with a fresh count after 200 random writes
  (text, the scope's key set, unset and changed in type, labels added and
  removed, nodes added and deleted, rolled-back transactions), and shows a
  record used for its scope named in another order and for no other.
  What is still read per call: every posting of the query's words, with a
  visibility check of each posting's node (the document frequencies are of
  what may be seen). Measured in `bench/KNOWLEDGE.md`, "Context": FACTOR_TEXT
- **Budgets.** Every loop the slice added counts through the meter (`step`,
  or the adjacency walk's tally): the scope's scans, the handles' scan,
  the postings a scoped search reads, the vector scan (`vector`'s own
  count), the identity's handles (a step a node reached); the identity's
  ordering reads one node for each adjacency entry the walk has counted. A stop
  is the budget's error and, the call being a read, leaves nothing; inside
  a block it leaves the block open and unspent
  (`a_stopped_call_is_an_error_and_leaves_nothing_behind`). In the new
  shape the text (and the JSON) never counts more than `budget:` by
  `context.tokens`: when the answer as chosen is over (the first seed is
  always admitted, the header's reserve is an estimate), the omission
  line's last parts are taken off, then the nodes admitted last with their
  edges, so it stays connected. An answer that kept its budget is not
  touched: its text is the old shape's, byte for byte
  (`the_text_never_counts_more_than_its_budget_and_kept_budgets_change_nothing`,
  1,600 random calls; the old shape overran in some of them, which the old
  shape still does, since property 7 keeps its bytes).
- **What it costs a caller who asks for nothing new**: nothing measured.
  The unscoped walk (`Walk::adj`) and the unscoped text search
  (`text::search`) are the branch point's code; the scoped forms are beside
  them. A first version checked "may this neighbour be seen" on every
  adjacency entry without a scope, and the cost measurement caught it: a
  sweep of today's seeds-only calls at 100k nodes about a third slower
  (medians 490 and 690 ms, adjacent runs of one build within 17%); since,
  585 and 595 ms (`bench/KNOWLEDGE.md`, "Context", where the runs, the
  control and the load are). Every run of both builds gave the same digest
  of every answer.
- **What the features cost, and what they buy** (`bench/KNOWLEDGE.md`,
  "Context", the manufacturing graph at 10k, 100k and 1M nodes): vector
  seeds from a supplied text space lift "which instructions are about the
  same thing" from the anchor from 0.04 / 0.05 / 0.00 to 0.90 / 0.76 / 0.23
  at 1,000 tokens, and with a scope to 0.65 at 1M; they do nothing for
  lookups, multi-hop questions, aggregates or effective dates. A scope
  helps where other plants filled the budget (all kinds from the words at
  1M and 4,000 tokens: 0.19 to 0.29) and can hurt where its statistics
  rank the search otherwise (similarity from the words at 100k: 0.39 to
  0.33). The similarity figures rest on eight questions whose answers are
  paraphrases sharing the anchor's words, found through a space built from
  those words: they show that vector seeds reach what word search misses
  when the space is good, not how good a real text model's space will be.
  The cost of a scope with words: above, "A scope's text statistics are a
  kept record".

Left for G16, as planned:

- **A compact form.** `format: "compact"` writes the selected subgraph with a
  dictionary of templates and path patterns from `structure`, each defined
  once and used by reference, when and only when `structure.plan` says it is
  shorter. A dictionary can be given by the caller so that many answers
  share one that was written out earlier. Whatever is not covered by the
  dictionary is written plainly. Nothing is left out because of the form.
- **Expansion.** Every omission line and every reference to a class or a
  template can be passed back to get the detail.
- **A version.** The output names the serialization version that wrote it.

## Benchmark

*Built (G3): the generator, its truth and questions, and the harness's
skeleton with today's baseline. Described in `bench/KNOWLEDGE.md`.*

`bench/` gains a generator for a manufacturing graph and a harness over it.

The graph: plants, shops, lines, stations, sides, work locations, work
elements and work instructions in a hierarchy; many stations built from a
handful of designs; tools and instructions shared between work elements;
parts and work orders; effectivity (which instruction applies to which model
and from which date); dependencies between work elements. It is generated
from a seed, and the generator knows the truth the algorithms are asked to
find: which stations share a design, which nodes are planted duplicates,
which instructions are about the same thing.

Measured, at several sizes, against that truth:

- structure: bytes and estimated tokens for the plain, templated and
  quotient forms; that `expand` gives back the original exactly; time and
  memory to find templates, classes and communities;
- vectors and embeddings: time to compute, bytes stored, search latency,
  recall and precision at *k* for each `embed` procedure and for supplied
  vectors, and the cost of an update after a small change against a full run;
- change tracking: write throughput with and without `changes`;
- integrity: time for `check.run` and that planted faults are all found.

What is true now:

- `mfg-gen --nodes N --seed S [--faults]` writes `graph.jsonl`,
  `truth.jsonl` and `questions.jsonl`, streaming: the generator holds the
  catalogue, the designs and one record per line, under 10 MB at ten million
  nodes. The output is byte-identical for the same arguments (a checksum is
  pinned in a test, and is the same on Rust 1.74 and current stable).
- Node and edge ids are written in order from 1, so the truth and questions
  name ids that an import into an empty database reproduces; `code` and
  `number` properties identify nodes across databases, for `identity:` (D7).
- Decided here: one station in eight deviates from its design, by one extra
  work element or one missing tool; designs are 3 for a few hundred nodes,
  growing with the square root of the station count to 24; planted
  duplicates are not used by work elements (they hang off the catalogue
  exactly as their originals do), so only their properties and their
  neighbours, not their degree, give them away; look-alikes include the
  same design element's instruction at two stations, which is identical text
  under a different number and must never be merged (D1).
- `mfg-bench` records load, `STATS`, `context.retrieve` from anchors and from
  words at three budgets, `pagerank` and `communities`, on both tiers;
  a measurement is added by adding a function to its `MEASURES` list.

## Slices

Each is one pull request against the branch that carries this note, with its
tests, and adds its section to `docs/EXTENSIONS.md` and its numbers to
`docs/BENCHMARKS.md`.

| slice | builds | needs |
|---|---|---|
| G1 | revision (D2), in `STATS` and the library | |
| G2 | budgets for procedures (D6) | |
| G3 | the manufacturing generator and the harness's skeleton | |
| G4 | edge and bulk write hooks (D5) | |
| G5 | `changes` (*built*) | G1, G4 |
| G6 | `check` (*built*) | G1 |
| G7 | `structure`: colours, classes (*built*) | G2 |
| G8 | `structure`: templates, path patterns, plan, expand (*built*) | G7 |
| G9 | `structure`: quotient; `louvain`, `ppr`, `steiner` (*built*) | G2 |
| G10 | `vector`: spaces, storage, exact search, staleness (*built*) | G1, G5 |
| G11 | `embed`: fastrp, propagate, pool, edges (*built*) | G10 |
| G12 | `embed`: wl, for nodes, sets and graphs | G7, G10 |
| G13 | `embed`: walks, ppr, graph2vec | G10 |
| G14 | the embedding comparison, written up | G11, G12, G13 |
| G15 | `context`: scope, weighted and vector seeds, identity (*built*) | G2, G10 |
| G16 | `context`: compact form, dictionaries, expansion, version | G8, G15 |
| G17 | an approximate vector index, if G14 calls for one | G14 |
| G18 | committed watermarks; one shape, as data, for answers in slices (*built*) | G5, G6, G8 |
| G19 | what a caller acts on is data; cursors sealed to a keeping; `expand` in slices (*built*) | G18 |
| G20 | a continuation never ends as complete when rows that should follow it exist (*built*) | G19 |
