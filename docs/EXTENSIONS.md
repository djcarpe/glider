# Extensions

glider databases opt into extra capability per database, the way a
PostgreSQL database opts into `timescaledb` or `vector`:

```
SHOW EXTENSIONS                          what this build has, what this database installed
CREATE EXTENSION context                 install (CREATE EXTENSION IF NOT EXISTS context)
CALL context.help()                      the extension's procedures and functions
ALTER EXTENSION context UPDATE           record the running code's version, running its upgrade
DROP EXTENSION context                   uninstall, deleting everything it stored (IF EXISTS too)
```

Procedures are called as `CALL <extension>.<procedure>(name: value, ...)`;
functions work in any expression as `<extension>.<function>(...)`.

## The model

- **Code is compiled in; installation is per database.** glider has no
  dependencies and no unsafe code, so there is no `dlopen`. Every extension
  in the binary is *available*; a database that never runs `CREATE EXTENSION`
  never exposes or pays for it. Calling a procedure of an extension that is
  not installed is an error that says how to install it, and a statement
  using an unknown extension function fails before it runs rather than
  returning a column of nulls.
- **Installation is data.** `CREATE EXTENSION` writes a catalog entry through
  the write-ahead log, in the statement's transaction: it rolls back with
  `ROLLBACK`, is replayed by crash recovery and ships to replicas. `CLEAR`
  keeps it, as it keeps index definitions.
- **Extensions get a keyspace of their own.** A B+tree beside the graph's
  (`ext` in `src/graph.rs`), written with `Graph::ext_write`, read with
  `ext_get` and `ext_scan`. Writes are logged records like any other, so
  whatever an extension stores is transactional, recovered and replicated.
  Keys starting with `!` are configuration and survive `CLEAR`; everything
  else counts as derived from the data and is wiped with it. `DROP EXTENSION`
  deletes the whole keyspace.
- **Extensions can follow writes.** No change to a node or an edge goes
  unnoticed by an extension that asks:
  - `wants_writes` → `on_node_write(id, before, after)` after every node
    write (labels and properties before and after; `None` for absent);
  - `wants_edge_writes` → `on_edge_write(id, before, after)` after every
    edge add, delete, property set and unset (endpoints, type and
    properties before and after). Deleting a node reports each of its edges
    first, then the node;
  - either → `on_bulk_write(BulkWrite::Clear)` after every `CLEAR`, an
    empty graph's too (it resets the id counters, so it always counts as a
    change). Keys not starting with `!` are already wiped.

  Every path calls them: statements (including `CALL` procedures that
  write, `BEGIN` blocks and `execute_batch`), the graph API, JSON Lines
  imports, `Graph::apply_op` (replayed operations with explicit ids),
  `Graph::import_legacy` and `migrate`. They run inside the writing
  transaction. What a hook writes is logged, so crash recovery and replicas
  replay the result without running the hook again.

  A hook may write only extension keyspaces (`Graph::ext_write`). A node,
  edge, label or property write, or a `CLEAR`, attempted from inside any
  hook is refused with an error saying so, which fails the statement like
  any hook failure; so a hook never sets off hooks again.

  A hook that returns an error fails the write: with autocommit on the
  statement rolls back; with autocommit off the whole open transaction
  rolls back, and the error ends with "(the transaction was rolled back)"
  whatever its kind. Open a transaction with `BEGIN` or `Graph::begin()`
  and end it with `COMMIT`/`ROLLBACK` or `commit()`/`rollback()`: such a
  block is then spent (`Graph::spent()`): every further write and
  statement in it is refused with that explanation, and `COMMIT` answers
  "nothing was committed: ..." and ends the block, so nothing run after the
  failure can commit as if it were the whole transaction. The same holds
  when the engine itself rolls back an open block (a memory graph past
  `max_memory`, a storage error). A spent state never reaches the next
  block. A transaction opened by assigning `autocommit = false` keeps the
  older behaviour: the failing call's error says the transaction was
  rolled back, and the caller carries on in a new one. Inside a `begin()`
  block, operations that commit on their own (`import_jsonl`,
  `import_jsonl_from`, `import_legacy`, `COMPACT`, `execute_batch`) are
  refused until the block ends; in a field-opened transaction they commit
  what is pending, as before. Do not assign `autocommit` inside a
  `begin()` block: it does not end the block, but the next write then
  autocommits, taking the block's earlier writes with it.

  A hook that panics leaves the handle usable: the open transaction is
  rolled back (the caller's earlier pending writes too) and autocommit and
  the hook state restored before the panic goes on, so an embedder that
  catches panics can keep the handle. Inside a `begin()` block the block
  is spent with the reason; in a field-opened transaction the panic is the
  only report.

  An extension that does not ask is never called, and costs nothing. A
  write that changes nothing (a property set to the value it has, an unset
  of an absent property, a label it already has, a delete of what is not
  there) is not logged, does not move the revision and calls no hook. A
  hook is never called with nothing before and nothing after. The revision
  moving does not mean a hook was called: a replayed operation on a record
  that does not exist may still log a newly seen name.

  `Graph::bulk_load` only builds a new database, so no extension is
  installed in what it writes; one installed afterwards builds from a scan
  (`CALL context.index()`).
- **Extensions can tell whether the graph has moved.** `Graph::revision()`
  (and `revision` in `STATS`) grows with every committed change, including
  an extension's own writes, and with nothing else. Record it beside derived
  state; if it is the same later, nothing has changed since
  ([`DERIVED.md`](DERIVED.md), "Revision").

### Answers in slices

> **Read the end row.** Before this, `changes.since` failed the statement
> when it could not answer for a revision. It now succeeds and says so in
> its end row (`answered: false`). A caller that reads only rows and
> columns and never the end row must change: such a result has **no
> column but `slice`** and no row but the end row, so a caller that looks
> up `revision`, `kind`, `id` or `change` by name finds no such column
> rather than an empty list; and every answer, empty or not, ends with the
> end row, a row of nulls in the procedure's own columns. The end row is
> the contract; the message is not.

A procedure that answers a piece at a time (`changes.since`, `check.run`,
`structure.colors`, `classes`, `read`, `templates`, `paths`, `plan`,
`expand` and `quotient`, `vector.stale` and `vector.spaces`, `embed.fastrp`,
`propagate`, `pool`, `edges` and `wl`, and the algorithms `louvain`, `ppr` and
`steiner`) gives the facts a caller needs to go on as data, in one shape for all of them. Procedures that answer one
row an id or a bounded `top` (`vector.get`, `hashes`, `confirm`,
`search`, `similar`) end with the same end row, always complete. This is part of the contract; the message beside the table says the
same in words, but its wording is not, and may change.

- The table has the procedure's own columns and then one more, `slice`.
- The last row is the **end row**: its `slice` is the only one that is not
  null, and all its other columns are null. Every other row has `slice`
  null.
- The end row's `slice` is a JSON object with these fields, always all of
  them, in this order:

  | field | value |
  |---|---|
  | `answered` | `false` when the procedure cannot answer the question (there are then no other rows); `true` otherwise |
  | `complete` | `true` when this slice ends the answer: with the slices before it, it is the whole answer |
  | `next` | what to pass as `after:`, with the same other arguments, for the next slice; `null` when there is none |
  | `reason` | `null` when answered; otherwise why not, one of the reasons below |
  | `oldest` | `changes.since` only: the oldest revision the journal answers for, where there is one; `null` otherwise |
  | `watermark` | `changes.since` only: the committed revision the answer is complete up to; `null` otherwise |
  | `kept` | an answer that read a kept record (a colouring, a dictionary, or the space a `vector.search` or `similar` searched): which keeping of it, 16 hex digits that differ whenever two keepings can differ in what they hold, wherever and however they were kept (the `kept` column of `structure.stored`, `structure.dictionaries` and `vector.spaces`). For a vector space it names the space's definition (as made, dropped and made again included), not its vectors, which puts change without changing it; `null` otherwise |
  | `revision` | with `kept`: the revision the record reflects (a colouring or dictionary: computed at; a space: recorded complete at, `null` when it is not); for any other answer of `check`, `structure` and `vector` in slices: the committed revision at its first slice; `null` otherwise |
  | `fresh` | `"fresh"`, `"stale"` or `"unknown"`: with `kept`, whether the database has moved since in a way that matters to the record; for any other answer in slices, `"stale"` once the database has moved since its first slice; `null` where it does not apply (`changes.since`, which has its watermark) |

  ```
  {"answered":true,"complete":false,"next":"node:7:1042","reason":null,"oldest":900,"watermark":1042,"kept":null,"revision":null,"fresh":null}
  {"answered":true,"complete":true,"next":null,"reason":null,"oldest":null,"watermark":null,"kept":"9c0e4b1d22a7f310","revision":1310,"fresh":"stale"}
  ```

  The rows and the end row come from one statement and are true of the
  same moment: a caller never needs a second statement (or a transaction
  of its own) to learn whether what it was just given is fresh. Saying it
  costs the same however long the change journal is (one lookup of the
  position of its newest entry).

- A call returns at most 10,000 rows, the end row included.
- An empty answer (`answered: true, complete: true`, the procedure's
  columns and no other rows) and a question that cannot be answered
  (`answered: false` with a reason, and `slice` the only column) differ
  in the data. "Cannot answer" is an answer, not an error: it does not fail
  the statement, so inside `BEGIN ... COMMIT` or a `begin()` block it costs
  nothing. A bad argument is still an error.
- The reasons are a fixed set. Most are the journal's:

  | reason | the journal cannot answer for the revision because |
  |---|---|
  | `not_installed` | there is no journal in the committed state: it is not installed, or is installed only by the open transaction |
  | `installed` | the revision is before the journal was installed |
  | `released` | `release` forgot the changes at or below `oldest` |
  | `cap` | the cap pushed out the changes at or below `oldest` |
  | `cleared` | the graph was cleared (or written in bulk) at `oldest`: everything before it must be rebuilt |
  | `reset` | the journal's state was lost and started again at `oldest` |
  | `ahead` | the revision is past the committed revision (inside an open transaction too, whatever the end of its log) |
  | `restarting` | positions went back (a copy of a later state, another line of history): the journal is forgetting what it holds and answers nothing until it starts again |

  and three are a kept record's (`replaced` an `embed` run's too):

  | reason | the question is not answered because |
  |---|---|
  | `stale` | `fresh: "require"` was asked and the kept record (or the space searched) is not known to be fresh; `kept`, `revision` and `fresh` say which keeping and how it stands, and the message is the one the error used to carry. Recompute it, or ask with `fresh: "report"` |
  | `replaced` | what the cursor continues is gone: a keeping of the record kept again or dropped since the answer's first slice (or, for `expand`, the kept quotient a handle names), or an `embed` run that can no longer be carried on (another call started it again or it finished, a later call of it gave another cursor, a node, an edge or a source or target space changed since its last call, its last call failed after writing beside the database or was rolled back after it returned, or its working state is not this database object's: reopened, recovered, restored or replicated). Either way ask again from the start, without `after:`; an `embed` update asked again starts from the last finished run |
  | `keep_again` | the record was kept by an earlier version that does not record what it holds, so it is answered only whole, and this answer does not fit in one slice; no cursor is handed out. Keep it again (`structure.colors(store:)` or `structure.plan(store:)`), then read it in slices |
  | `moved` | the answer's rows are in an order worked out from the graph at each call (see below), its cursor names a place in that list, and the graph is not the one its slices read: the place cannot be found again. Nothing the cursor continues is gone (unlike `replaced`: the kept record, if there is one, is the same keeping); only the graph its order is worked out from changed. Ask again from the start: in one slice (a larger `limit:`), or with every slice inside one transaction that writes nothing between them |

  For every journal reason but `ahead`, rebuild what was derived from a scan of the
  graph, then ask from a revision at or above `oldest` (or, without one,
  from the revision `STATS` reports once the journal answers again).
- **What a cursor is good for.** Pass `next` back as it was given, with
  the same other arguments, to the database that gave it. A cursor is
  opaque text: pass it back as given and do not read it or build one; what
  is inside it may change.
  - A cursor is good only for the question it was issued for: it carries
    the journal's revision and kinds, or for the other procedures a
    digest of every argument but `after:` and `limit:`. Continued with
    other arguments, either is refused as an error. An `after:` you build
    yourself for `check.run`, `structure` or `vector` (a bare id or
    number) is a position you chose and is taken as it is, unchecked; the
    journal takes no position it did not give. A cursor of `check.run`,
    `structure` or `vector` changed in any character (cut short, retyped,
    in capitals, its parts mixed with another's) is refused as an error:
    everything in it that decides what the next slice says is under one
    check digest, written in lowercase hex. One exception, by design: cut
    back to exactly the position before its `@`, it is no longer a cursor
    but a position, and is taken as one. A position starts a new answer
    there, tied to no earlier slice: its end rows speak only for the
    slices taken from it (their `revision` is the one at that first
    slice, and nothing stale carries over), and for a kept record it is
    not sealed to any keeping.
  - A cursor is good only on the database that issued it, at or past the
    revision it carries. `changes.since` checks both: a database behind
    the cursor's watermark answers `ahead`; a database of another
    lineage, or one without a lineage given a cursor that names one,
    refuses it as an error. In Rust, `changes::After` can only come from
    `changes::answer` or `After::parse` of such a text: every one carries
    its first slice's watermark.
  - Two databases without a lineage (memory graphs without a log, images
    loaded with `from_bytes`) cannot be told apart: a cursor from one,
    continued on another that is past its watermark, is not caught.
  - A copy of the same lineage written differently from its source and
    moved past the cursor's watermark passes both checks. This is the
    limit of rule D2 for a restored copy (`docs/DERIVED.md`), and
    `since(W)` with W from the source has it too: treat a restored copy as
    a new source.
  - A cursor into a kept record (`structure.read`, `classes` over a kept
    colouring, `templates`, `plan` and `expand` given a dictionary,
    `quotient(name:)` and `expand` of a kept quotient's handle) is
    sealed to the keeping its first slice read. If the record is kept
    again or dropped before the next slice, the continuation is refused
    as data (`replaced`), so a reader never gets rows of two keepings as
    one answer. A write to the graph is not another keeping: the answer
    goes on and its end row says `fresh: "stale"`, and every later end row
    of the answer then says so too.
  - A continuation never ends as complete while rows that should follow
    it exist. A cursor names where its slice stopped in the answer's
    documented order, and what happens when the graph changes under it
    depends on what that place is:
    - *A key* (`colors`: a node id; `paths(kind: "chains")`: the chain's
      first interior id; `check.run`: a record's key; `vector.stale`: a
      vector's target, then a missing node's id; `vector.spaces`: a name;
      `expand` of a template: a place in the caller's list of roots;
      `changes.since`: a kind and an id). A continuation gives the rows
      whose key comes after it in the graph as it is now: a row that went
      away, stopped qualifying or came before does not take the rows after
      it with it, and a row that came after is given.
    - *A place in a list worked out from the graph at each call*
      (`templates`, in all its forms: its templates, a template's
      instances, `instances: "*"` and `grouped: true`, with or without
      `dictionary:`; `classes`; `paths` of patterns; `plan`'s candidates;
      `expand` of a chain). Such a place cannot be found again in another
      list, so once the graph is not the one the slices before read (for
      an answer about a kept dictionary or colouring: the record was fresh
      and is not, or the graph is not the state the cursor carries), the
      continuation is refused as data, reason `moved`, never answered with
      what is left of the list.
    - *A run* (`embed.fastrp`, `propagate`, `pool`, `edges`, `wl`). Its answer
      is not a list read from the graph but the run's own progress (what it
      wrote, and where its next call goes on), and a continuation after a
      node, an edge or a source or target space changed is refused as
      `replaced` (see the `embed` section). Asked on an unchanged graph, nothing about
      these answers is different. A root id given as `after:` to
      `templates(instances: "<id>")` is that root's place in member order,
      whether or not it is an instance now.
  - Every other answer of `check.run`, `structure`, `vector` and the algorithms in slices
    (`check.run`; `colors`, `paths` of chains and `expand` of a template
    computed in the call; a computed `quotient`; `vector.stale` and `vector.spaces`;
    `louvain`, `ppr` and `steiner`)
    goes on when the database moves between its slices, and says so: its
    end rows give the committed revision at its first slice as `revision`,
    and `fresh` turns `"stale"` from the first slice that reads another
    state (a commit, a write of the open transaction, or a transaction
    rolled back since) and stays so to the end, whatever happens after: a
    last end row says `"fresh"` only if every slice read one and the same
    state. "The same state" is judged by content, never by positions
    alone, so other writes reaching the same positions after a rollback,
    a close or a crash are another state. Its slices may then describe two states; ask again from the start
    for one. Decided this way rather than refusing, so that a long answer
    on a database that is always being written still ends.
  - The cursors of `check.run`, `structure` and `vector` are positions in
    one database's records and carry no lineage. Continuing one on
    another database is misuse: its end row then says `fresh: "stale"`
    (the state it was sealed to includes the lineage), but its rows are a
    mix of the two. Two databases without a lineage in the same state
    cannot be told apart here either.
- `glider::ext::slices::split(&result)` gives a Rust caller the own rows
  and the end row read back (`End`, with `Freshness`); `glider::ext::changes::answer` gives
  the journal's answer as a value (`Answer::Changes` or `Answer::Cannot`).

**Positions handed out are committed ones.** A watermark, a cursor's
watermark and a kept colouring's or dictionary's `revision` are never past
the committed revision (and nor are a vector's `revision` and a space's
`created`, `revision` and `current_since`), so a rollback cannot take one
back and leave a caller ahead of the database. Inside an open transaction, `changes.since`
and `changes.status` answer about the committed journal: pending changes
are not listed, and the watermark is the committed revision. A colouring
or dictionary kept by the open transaction says the committed revision.

### Writing one

Implement `glider::ext::Extension` and register it once per process:

```rust
use std::sync::Arc;
use glider::ext::{self, Arg, Args, Extension, Spec};
use glider::{Graph, QueryResult, Result, Value};

struct Geo;

impl Extension for Geo {
    fn name(&self) -> &str { "geo" }
    fn version(&self) -> &str { "1.0" }
    fn summary(&self) -> &str { "distances between nodes with lat/lon" }
    fn procedures(&self) -> &[Spec] {
        &[Spec { name: "near", args: "(from, km)", doc: "nodes within km of a node" }]
    }
    fn functions(&self) -> &[Spec] {
        &[Spec { name: "km", args: "(a, b)", doc: "great-circle distance" }]
    }
    fn call(&self, g: &mut Graph, procedure: &str, args: &Args) -> Result<QueryResult> {
        // runs inside the statement's transaction
        todo!()
    }
    fn eval(&self, g: &Graph, function: &str, args: &[Arg]) -> Value {
        // Arg::Node(id) / Arg::Edge(id) for bound variables, Arg::Value otherwise
        todo!()
    }
}

ext::register(Arc::new(Geo));
```

Optional hooks: `install` / `uninstall` / `upgrade(from)` run in the
transaction of `CREATE` / `DROP` / `ALTER EXTENSION`; `wants_writes` and
`on_node_write`, `wants_edge_writes` and `on_edge_write`, and
`on_bulk_write` maintain derived state; `check(g, probe)` compares that
state with the graph for `CALL check.run()` (below). The built-in `context`
extension (`src/ext/context.rs`, `src/ext/text.rs`) uses all of them and is
the worked example.

### Budgets

A procedure runs under the same two budgets as a built-in algorithm, and has
nothing to set up for either.

- **Memory.** `call` runs inside the graph's algorithm memory
  (`Graph::algorithm_memory()`, `work_mem` for a file). The spilling types in
  `glider::ooc` (`StateVec`, `SpillQueue`, `SpillStack`) stay in memory while
  they fit and spill to the database's own temporary directory
  (`Graph::temp_dir()`, `<db>-tmp/` for a file) past it, exactly as they do
  for `CALL pagerank()`. Use them for anything sized by the graph.
- **Time and steps.** The statement's `max_millis` and `max_steps` hold for a
  procedure as for a query. A *step* is one node or one edge looked at,
  whether it turns out to matter or not. Count them and return the error you
  get back:

  ```rust
  for id in page {
      ext::step()?;          // one node
      // ... look at it, and at its edges:
      ext::steps(edges)?;    // one per edge
  }
  ```

  `ext::steps` is one thread-local decrement, and never fails outside a
  metered statement. In a loop too tight even for that, count into a local
  `glider::meter::Tally` (`tally.spent(n)` is true once the statement must
  stop), which passes the steps on 256 at a time; call `tally.flush()` when
  the loop is done, or the last few are not counted. In a callback that
  cannot return an error, `ext::spent(n)` counts and says whether to stop;
  the stop sticks, so the next `steps` returns the error. A scan that is
  long but not counted step by step calls `glider::meter::poll()` every few
  thousand entries, and `glider::meter::sort` sorts a long list the same way.
  To pay nothing at all when no budget is set, write the loop against
  `glider::meter::Count` and pick the counter once:
  `if meter::active() { run(g, Tally::new()) } else { run(g, Free) }`; with
  `Free` every count compiles away, as the built-in algorithms do.
- **Ending a piece in time.** A procedure that answers in slices can end
  its piece before the budget runs out, as it does at `limit:`, rather
  than be stopped: `glider::meter::remaining()` gives the steps and
  milliseconds the statement has left (`None` for one that has no such
  budget, and `None` outside a metered statement), counting nothing.
  `embed` reads it at each record (docs/DERIVED.md, "embed", Budgets).
- **Functions** cannot return an error. Each evaluation counts one step by
  itself; one that does more counts it with `ext::spent(n)`, and the
  statement stops at its next step.

Built-in algorithms and walks called from a procedure (`glider::algo::pagerank`
over `g.projection(...)`, `glider::traverse::bfs`) count their own steps, every
one of them, however many calls the work is cut into. A statement a procedure
runs with `query::execute_capped` is bounded by the outer statement's budget
too, and its steps count against it. A statement is all or nothing however
deep it runs: if one a procedure runs fails after it has written anything,
the outermost statement fails as a whole and is rolled back, whatever the
procedure does with the error; one that fails before writing may be
handled. This is per database: a statement a procedure runs on another
database is that database's own, committed or rolled back there, and its
failure is reported to the procedure only (the caller's budget still bounds
it). A procedure may not run `BEGIN`, `COMMIT` or `ROLLBACK`, or call
`begin`, `commit` or `rollback`, on the database it was called on, nor
anything else that commits on its own there (`COMPACT`, `compact()`, the
JSON Lines and legacy importers, batches): each is refused with an error
that says why. A procedure that panics leaves the
thread's budgets as they were. A procedure that carries on after
a stop, or returns normally from one, still fails: the statement ends with
the budget's error whatever the procedure returned, and rolls back, so a
procedure stopped part-way has written nothing, and nothing its write hooks
wrote for it is left either. Inside the caller's transaction, a stopped
statement that had written anything is a failure the engine rolls back,
under the same rule as a failed hook: a block opened with `BEGIN` or
`Graph::begin()` is spent (the error says the transaction was rolled back,
later statements are refused, `COMMIT` says nothing was committed), and a
transaction opened by assigning `autocommit` goes on in a new one. A
stopped statement that had written nothing leaves the transaction open. A
panic through a procedure and a hook together leaves the thread's budgets,
the meter, autocommit and the hook state as they were.

`max_millis` needs a clock, so it is not kept on wasm32, for procedures as for
queries; `max_steps` is kept everywhere, except that building an algorithm's
in-memory projection counts its nodes only, so under `max_steps` alone that
build reads every edge of the graph.

## `context`: graph retrieval for language models

A model asked about a knowledge graph needs a small, relevant, faithful slice
of it in as few tokens as possible. Query results as JSON spend most of a
budget on punctuation and repeated keys, and "the neighbours, then their
neighbours" fills it with whatever hangs off a hub. `context` does that work
in the database.

```
CREATE EXTENSION context;
CALL context.index();                                    -- optional: full-text index for search
CALL context.schema();                                   -- a schema card for the system prompt
CALL context.retrieve(query: "Ada Lovelace", budget: 1500);
```

```
# context: 4 nodes, 4 edges; seeds n1
n1:Person name="Ada Lovelace" born=1815 bio="English mathematician and writer, chiefly known for…"
n2:Person name="Charles Babbage" born=1791
n3:Machine name="Analytical Engine" status="design" embedding=<vector 768>
n5:Country name="United Kingdom"
n1 -KNEW{since=1833}-> n2
n1 -WROTE_ABOUT{year=1843}-> n3
n2 -DESIGNED-> n3
n1 -CITIZEN_OF-> n5
# more: n2 +1 DESIGNED +1 CITIZEN_OF
```

`nN` is the node id. It is stable, and every procedure accepts it back
(`seeds: ["n2"]`), so a model can cite what it was shown and ask to expand it.

### Procedures

| | |
|---|---|
| `retrieve(query \| seeds, budget, …)` | A connected, relevance-ranked subgraph that fits `budget` tokens (default 1000). |
| `search(query, label, keys, top, scan)` | BM25 over node text, for finding seeds. Uses the text index when there is one, a streaming scan otherwise (`scan:` bounds it). |
| `index(labels, keys)` / `unindex()` | Build or drop the full-text index (all labels and text keys by default). Writes keep it current. |
| `paths(from, to, k, depth, types, dir, budget)` | Up to `k` shortest paths, specific ones first, with the nodes on them. |
| `schema(sample)` | Labels with property types, enum-like values (`status:text in {"open","closed"}`), optional keys (`?`), vectors, relationship patterns with counts, indexes. |
| `help()` | Every procedure and function with its arguments. |

Functions: `context.card(n [, max_chars])` (one node, or edge, as a line)
and `context.tokens(x)` (the token estimate).

### How `retrieve` chooses

1. **Seeds**: `seeds:` (ids or `"nN"`), and/or the `top:` (default 3) best
   `search` hits for `query:`, weighted by score.
2. **Relevance**: personalised PageRank from the seeds, computed by local
   push. Mass moves from a node to its neighbours only while it exceeds a
   tolerance tied to the budget, so the work is bounded by what the budget
   can show, not by the graph's size. State is kept only for nodes that
   receive mass, and the walk stops at a memory cap derived from the
   database's algorithm memory.
3. **Hubs**: a node with more than `max_fanout` (500) neighbours, or `depth`
   (3) hops out, absorbs the mass that reaches it instead of passing it on.
   Scores are divided by degree (`normalize: 1.0`; 0 turns it off), so a
   node reached because it is adjacent to everything ranks below one the
   seeds reach by several routes.
4. **Selection**: a connected subgraph grows from the seeds, highest-scoring
   frontier node first, each node joining with the edge that reached it plus
   every edge to nodes already chosen, until the budget is spent. Every
   shown node is therefore explained by shown edges back to a seed.
5. **What was left out** goes last (`# more: n2 +12 KNEW`), with room kept
   for it, so the model knows the picture is partial and can ask for more
   instead of concluding something is absent.

Options: `types:` and `dir:` restrict the walk, `labels:` the nodes; `props:`
/ `exclude:` choose properties (keys starting with `_` are never shown);
`max_chars:` (160) cuts long text at a word with `…`; lists of eight or
more numbers are shown as `<vector N>`; `seen: [...]` lists nodes already
in the model's context, which are linked to but not described again;
`format: "json"` (budgeted as JSON) or `"rows"` (one row per node with its
score and hop count).

### A scope, weighted and vector seeds, identity, and the answer as data

```
CALL context.retrieve(query: "torque the hub nuts", budget: 1500,
     scope_key: "_plant", scope_values: ["P01", "all"],       -- what may be seen
     seeds: [412, 9], weights: [3, 1],                          -- where to start, and how much
     vector_space: "text", vector_of: 412, vector_top: 5,       -- and from the nearest vectors
     identity: "code")                                          -- names that hold across databases
```

| option | what it does |
|---|---|
| `scope_labels: [...]` | Only nodes with one of these labels may be seen. |
| `scope_key: k, scope_values: [...]` | Only nodes whose value of `k` is exactly one of these (same type, same value: `1` is not `1.0`; a list value matches nothing). With `scope_labels:`, both must hold. |
| `weights: [...]` | One positive number per seed, in order; only ratios count (each is divided by the largest). Zero, negative, infinite and NaN are refused, and so is a seed given twice with two weights. |
| `vector_space: s` | Seeds also from an exact search of node space `s`, with the query `vector: [...]`, or `vector_of: n` (n's vector, in `vector_from:` or the same space; n itself is not a result), the `vector_top:` (5) nearest. Their weights are their scores (cosine, dot; 0 or less is not a seed) or 1 / (1 + distance) (l2), scaled to weigh together `vector_weight:` (1) times the other seeds. `fresh: "require"` refuses, as data, a space not known to be fresh. |
| `vector_probes: n` | Optionally search a built cosine angular index approximately, probing 1–65,536 buckets. Requires `CALL vector.index(space: s)` first; an unindexed or non-cosine space is refused. Candidates outside the scope and `vector_of:` itself never enter the ranked shortlist. At most `min(2 × vector_top + 16, 10000)` shortlisted candidates are reranked with exact stored-vector scores; ties use the lower id or, with `identity:`, the lower identity. The index may omit nearer vectors outside its probed buckets or shortlist, so `vector_top:` (1–9,999) is a result bound, not a recall guarantee. Without this option, vector seeds use the exact scan. |
| `identity: k` or `[k1, k2]` | Nodes are written `@k="value"`, never by id, and every order follows content, so two databases holding the same data under other ids give the same bytes. Each handle written names its node alone among what may be seen and is accepted back in `seeds:`, `seen:` and `vector_of:`; when a value is shared (or missing) the call is refused naming it. Checked by index lookups when every label a visible node can carry has an index on the key, by a pass over what may be seen otherwise. `scan:` is refused with it. |
| `database_facts: true` | Under a scope, also the database's facts: the committed revision and what a vector space's record says. They move with writes the scope hides, so they are withheld otherwise; what this returns is for the application, never for the reader the scope protects. |
| `data: true` | The new shape below without any other new option. |

Everything outside a scope is not there for the call: not walked, counted,
scored, searched, ranked or mentioned, an edge to it is not followed, the
text search's statistics are those of what may be seen, and a seed naming
it is an id that does not exist. The answer is the one the same call gives
on a copy of the graph without the hidden nodes (tested), but for
`revision`. How long a call takes is not covered: timing can depend on
what is hidden. A misspelt option is refused in a call that uses any of
these, and one whose name begins with `scope` always is.

A call that uses any of these answers with what a caller acts on as data,
in the same statement (a call that uses none answers exactly as before):

| column | |
|---|---|
| `context`, `nodes`, `edges`, `tokens` | as before (`context`, `tokens` for JSON); the text never counts more than `budget` tokens |
| `budget` | the budget asked for |
| `revision` | the committed revision the answer read; null under a scope unless `database_facts: true` |
| `reached` | nodes the walk reached |
| `seeds` | JSON: each seed's `ref`, `from` (`given`, `query`, `vector`), `weight` and whether it is `shown` |
| `left_out` | JSON: `nodes` reached and not shown, `edges` at shown nodes not shown, `at_least` (a lower bound), `why` (`budget`, `fanout`, `depth`, `memory`, `omission_line`) |
| `expand` | JSON: every shown node with edges left out (`ref`, and per type its count), including what the `# more:` line had no room for; pass a `ref` back as a seed to expand it |
| `space` | the vector space searched, or null |
| `statistics` | under a scope with words through the text index: `kept` (the scope's kept statistics were read) or `counted` (a pass over the scope); null otherwise |
| `slice` | the end row (see "Answers in slices"); `retrieve` answers whole, in one slice: `complete`; `kept`, `revision`, `fresh` of the space when one was searched, otherwise `revision` the committed revision. Under a scope `revision` is null and `fresh` is `unknown` unless established for what may be seen (`fresh: "require"`) or asked for (`database_facts: true`) |

A scope's text statistics can be kept: `CALL context.keep_scope(scope_key:
"_plant", scope_values: ["P01", "all"])` counts them once and every write
keeps them current; `context.scopes()` lists them, `context.drop_scope(...)`
drops one, and building or dropping the index removes them. A scoped call
with words then reads one record instead of the scope, and says
`statistics: "kept"`; without one it counts, says `counted`, and answers
the same. A maintenance job keeps the scopes the application serves.

With `format: "rows"`, each node row adds `seed`, `left`, and `revision`,
`reached`, `left_out`, `space`. A refusal under `fresh: "require"` is the
cannot-answer shape: only the `slice` column, reason `stale`.

### Using it from an agent

Give the model the schema card once and three tools:

| tool | statement |
|---|---|
| `graph_context(question, budget)` | `CALL context.retrieve(query: $question, budget: $budget, seen: $seen)` |
| `expand(node, budget)` | `CALL context.retrieve(seeds: [$node], budget: $budget, seen: $seen)` |
| `how_related(a, b)` | `CALL context.paths(from: $a, to: $b)` |

Keep `seen` as the list of `nN` the conversation has already shown, so
follow-ups spend their budget on new facts. Everything goes through the
ordinary query path: `POST /api/query` over HTTP, the C ABI, wasm and the
Elixir binding all work unchanged.

### Measured

`bench/CONTEXT.md`. On a graph with planted communities and only one edge
type, at equal token budgets, retrieve's precision is 0.77 / 0.87 at 500 /
1,500 tokens against 0.63 / 0.62 for breadth-first expansion, and at 4,000
tokens it finds 99.9% of the seed's community against 69%; a Cypher 1-hop
answer as JSON costs ~10× the tokens for the same relevant nodes. On a
1.2M-node, 8M-edge database with a 256 MiB cache, `retrieve` takes 11–16 ms
warm and 41–73 ms cold, an indexed search 18 ms, and the process stays
under 300 MB.

### Limits

- The token estimate is a heuristic (one token per four characters of a
  word, one per symbol), not a tokenizer. It errs high on symbols.
- The text index is lexical (lowercased words, plural `s` dropped, no other
  stemming, a short English stopword list). Semantic search over embeddings
  is not part of it; store the embeddings in a `vector` space and pass
  `vector_space:` (exact by default, or approximate with `vector_probes:`).
- A scope costs a read of each neighbour the walk looks at and, with the
  text index, a pass over the scope's nodes for the statistics unless they
  are kept (`CALL context.keep_scope(...)`, then one lookup); with
  `identity:` a shown hub has all its neighbours read, the index reads every
  posting of the query's words, and each handle is checked by index lookups
  (`CREATE INDEX ON :L(key)` for every label a visible node can carry), or
  a pass over what may be seen without them.
- The text index follows node writes only; edge properties are not indexed.
- A database made by `Graph::bulk_load` has nothing installed: install the
  extension and run `CALL context.index()` after it. `migrate`, imports
  and replayed operations keep the index current like any other write.
- `CALL context.index()` builds in one transaction, and its log holds every
  posting until the next checkpoint (about 0.5 GiB for the 8.6M postings in
  the benchmark).
- Every `context` procedure keeps the statement budget: a step is a node
  scanned, pushed or admitted, an edge looked at, or a posting read or
  written by the text index. `context.index()` stopped by its budget leaves
  no index (it builds in one transaction).

## `changes`: which nodes and edges changed

Things derived from a graph and kept (a text index, a colouring, vectors an
application paid a model to make) need to know what to recompute after the
graph changes. The revision only says that *something* did. `changes`
says exactly which nodes and edges did, since a revision.

```
CREATE EXTENSION changes
CALL changes.since(revision: 1042)                         ids changed after it, by kind then id
CALL changes.since(revision: 1042, kinds: ["node"], limit: 1000, after: "node:7")
CALL changes.status()                                      oldest, why, entries, bytes, cap, revision
CALL changes.release(below: 1500)                          forget changes at or below a revision: released, more, oldest
CALL changes.cap(entries: 100000)                          the most entries it holds (default 1,000,000)
```

Rows of `since` are `revision, kind, id, change`, then `slice` and the end
row ("Answers in slices", above): `kind` is `node`, `edge`
or `adjacency` (the edges at a node: one added, removed or altered at either
end), `change` is what happened to it last, `put` (it exists, with what the
graph holds now) or `drop` (it is gone). An id appears once per kind, with
its latest change; old values are not kept. Rows come by kind (node,
edge, adjacency), then id; at most 9,999 and the end row a call (`limit:`
lowers it). The end row's `next` is the `after:` to continue with
(an opaque cursor, the same one the message gives; pass it back
unchanged, to the same database: see "What a cursor is good for"; a
bare `kind:id` is refused as an error), and
its `watermark` is the committed revision the whole answer is complete up
to: that of the answer's first slice, so a change committed between two
slices to an id already passed is listed by the next question from it.

**How to use it.** Read `revision` (from `STATS` or `Graph::revision()`)
when you derive something, and keep it beside what you derived. Later, ask
`since` for that revision: what it lists is exactly what was written by the
transactions committed since, by any path (statements, the API, imports,
replayed operations), and nothing else. Recompute those ids, and keep the
end row's `watermark` as the revision to ask from next time. Rolled-back
work never appears, and neither does the open transaction's: inside one,
`since` answers about what is committed.

**When it cannot answer.** The journal is bounded: the cap forgets the
oldest entries, `release` forgets entries at or below a revision, and it
knows nothing from before it was installed or before a `CLEAR`. Asking for
an older revision is answered "cannot answer" (`answered: false`, with the
reason and `oldest`, the oldest revision it answers for; not an error):
rebuild from a scan of the graph, then carry on from that revision. It
never returns a partial list as if it were whole. To set the
cap from the start, run `CALL changes.cap(entries: N)` in the same
`BEGIN ... COMMIT` as `CREATE EXTENSION changes`. `release` answers one
row: `released` (entries forgotten by this call), `more` (true when
`limit:` stopped it with entries left: call it again with the same
arguments) and `oldest` (the oldest revision the journal answers for now,
null when that is a position of the open transaction).

**From another extension** (`glider::ext::changes`): `changed(g, since,
Kind::Node, &ids)` says which of the ids changed, `changed_any(g, since,
kind)` whether anything of that kind did, `answers(g, since)` whether the
journal can say, `changed_since(g, since)` whether any node or edge did,
at a constant cost; each returns `None` when it cannot, which means "assume
everything changed". `changed` and `changed_any` see the open
transaction's own writes (they answer about positions recorded inside the
database, which go with a rollback); `answer`, `since`, `status`,
`oldest` and `answers` read the committed journal. `structure` uses it: with the journal installed, a
kept colouring is stale only when a node or an edge changed since it was
computed.

**What it costs**: one extension record a write (an edge write updates the
edge and its two endpoints), 16-21 bytes an entry in the keyspace, and the
write throughput measured in `bench/KNOWLEDGE.md`, "Change tracking".
`check.run` checks it (records that do not decode, a `put` for an id that
does not exist, an entry past the log's end). Recovery and replicas hold
the same journal as the source.

### Limits

- A revision is a position in the log, not a counter: entries of one
  transaction carry different positions between the revision before it and
  the one it commits at. Ask with revisions read at commit boundaries.
- A replayed `CLEAR` or any bulk write ends what it can answer for: ids
  are not listed for it.
- `since` reads every entry of the kinds asked for, whatever the
  revision: about 50 ms for 300,000 entries. `changed` for given ids is
  one lookup an id. `changed_any` reads every entry of the kind when
  nothing changed: a few milliseconds for a few hundred thousand entries.
  `changed_since` (whether a node or an edge changed after a revision, and
  so a kept colouring's or dictionary's freshness) is one lookup of the
  position of the newest entry, which the journal keeps beside them.
- Past three quarters of the cap, each write also looks at 64 entries of
  the journal and rewrites its state, until the sweep ends; that is the
  cap's whole cost, spread over writes.
- The journal refuses to answer while it holds a position past the
  database's (a revision from another line of history, or a copy of a
  later state), and starts again with the next writes.

## `check`: is the graph whole

`glider <db> verify` proves that pages and trees are sound. `check` proves
that the graph those trees hold agrees with itself, and that what
extensions derived from it still matches it. It reports and never repairs:
no node, edge or extension record is written, and the revision is the same
afterwards.

```
CREATE EXTENSION check
CALL check.run()                                            the database's own checks
CALL check.run(checks: ["orphans"], labels: ["Tool", "Part"])
CALL check.run(checks: ["duplicates"], label: "Tool", keys: ["kind", "maker", "model", "spec"])
CALL check.run(checks: ["required"], label: "Station", type: "HAS_SIDE", dir: "out")
CALL check.run(limit: 100000)                               a slice; continue with after:
```

| check | finds | severity |
|---|---|---|
| `endpoints` | an edge whose source or target node does not exist | fault |
| `adjacency` | an edge missing from an endpoint's adjacency, an entry naming the wrong far end, an entry with no edge or another edge's | fault |
| `membership` | a node or edge not listed under its label or type, a label or type entry without its record | fault |
| `counters` | a label, type, node, edge or index count that differs from a scan; a node, edge or index id counter that would hand out an id in use | fault |
| `indexes` | an index entry that does not match its node (gone, relabelled, another value), a covered node missing from an index | fault |
| `derived` | each installed extension's own check of its derived data (`context`: its text index against a rebuild) | fault |
| `duplicates` | parallel edges with the same endpoints, type and properties; with `label:` and `keys:`, nodes of the label equal on every key | candidate |
| `orphans` | nodes with no edges, of `labels:` when given | candidate |
| `required` | nodes of `label:` with no edge of `type:` in `dir:` (`out`, `in`, `both`; default `out`) | candidate |

With no `checks:` the first six run; the last three run only when named,
because what they find are facts about the data that an application may or
may not call faults. Candidates are for a person or a rule to decide on:
two tools that agree on kind, maker, model and specification may be one
tool entered twice or two of the same tool.

Rows are `check, severity, kind, id, detail`. `id` is `n12` for a node,
`e12` for an edge (the handles `context` uses and accepts back), or names
the label (`:Tool`), type, index (`:Tool(code)`), counter or term at fault;
`detail` says what is wrong in a sentence. An extension's findings have its
name in `kind` (`context.stale_node`). An extension that does not implement
`check` gets one `info` row saying so. Each check ends with a summary row:
`severity: "summary"`, `kind: "done"` (or `"partial"`), `detail`
`{"records":N,"problems":M}`. Checks run in the order of the table, each
walking its trees in key order, so the same database gives the same rows
every time and on both tiers. The table ends with the `slice` column and
the end row ("Answers in slices", above).

**Slices.** `limit:` caps the records one call looks at; a call also stops
once it holds 9,990 rows of findings (so that with a summary for each check
and the end row it stays within 10,000). A call that stops ends with a
`partial` summary whose `id` is the same cursor as the end row's `next`
(opaque: pass it back as given): call again with `after:` set to it and
the same other arguments,
and the next call carries on from the next record. Slices
together report exactly the rows of one whole run, and their counts add up
to it. A call holds a few batches of records, plus an external sort within
`algorithm_memory()` for the parallel edges of a hub and for node
duplicates. A cursor is a position, not a snapshot: a caller who writes
between slices gets an answer about a mix of states.

**For extensions.** `Extension::check(&self, g, probe) -> Result<bool>`
compares what the extension keeps with what a rebuild would make: call
`probe.look()?` before each record (false: the slice is full; call
`probe.stop_at(cursor)` and return), `probe.found(kind, id, detail)` for
each difference, and resume from `probe.after()`. Return `false` when there
is nothing the extension knows how to check. The `context` text index
checks, without rebuilding: every covered node's postings and length are
there, every length belongs to a covered node, each term's postings match
its document frequency and belong to covered nodes, the totals match, and
only when the counts show postings a rebuild would not make for nodes it
does cover, walks the postings again to name those nodes.

### Limits

- The node half of `duplicates` sorts the label's members by their key
  values again at every slice: a slice bounds the rows and records it
  reports, not the reading. Nodes missing any key are not compared; values
  compare as the index compares them (`1` equals `1.0`).
- It checks what the caller names. Constraints declared in a schema
  (uniqueness, required properties) are not part of it.
- Staleness of derived data is found by comparison with the graph, not by
  revisions: the text index records none yet (D3 is a later slice).
- Measured on the manufacturing graph: `bench/KNOWLEDGE.md`, "Integrity".

## `structure`: which nodes are the same shape

Graphs made by people repeat themselves: forty stations built to one
design, each with the same sides, locations, work elements and tools.
`structure` says which nodes have the same surroundings. It reports and
never merges: two stations of one design are two stations, and nothing
here adds, deletes, connects or relabels a node.

```
CREATE EXTENSION structure
CALL structure.colors(depth: 4, types: ["HAS_SIDE", "HAS_LOCATION", "HAS_ELEMENT", "USES_TOOL"], dir: "out")
CALL structure.colors(depth: "stable", labels: ["Station"], summary: true)
CALL structure.colors(depth: 4, labels: ["Station"], store: "designs")
CALL structure.read(name: "designs", fresh: "require", after: 0, limit: 1000)
CALL structure.classes(by: "neighbours", labels: ["Tool"], keys: ["kind", "maker", "model", "spec"], types: ["SUPPLIED_BY"])
CALL structure.classes(by: "colors", colors: "designs")
CALL structure.stored()
CALL structure.drop(name: "designs")
```

**Colours.** `structure.colors` gives every node (of `labels:`, when given)
a colour, Weisfeiler-Lehman style: two nodes have the same colour at
`depth: d` exactly when their surroundings out to `d` hops cannot be told
apart by their labels, the values of the properties named in `props:`
(none by default, so names and codes do not make every node unique), and
the types, directions and number of their edges of `types:` (every type
by default) in `dir:` (`out` by default, `in`, or `both`, which counts the
two directions apart). `depth: 0` is labels and properties alone; the
default is 3. `depth: "stable"` refines until the partition stops
changing, at most `max_depth:` rounds (32 by default), and says where it
stopped or that it hit the cap. Rows are `id, color` (and `identity` with
`identity: "<key>"`), in id order; `summary: true` gives instead one row
per depth: `depth, colors` (over every node) `, selected` (over the nodes
asked about).

A colour depends on content only: labels, types and property keys count by
name and values by content (`1` equals `1.0`), never by id, so the same data
loaded under other ids gets the same colours, matched through `identity:`.
Colours are 128-bit hashes (SipHash-2-4 under a fixed key) written as 32 hex
digits. Equal surroundings always have equal colours. Different ones share
a colour only by a hash collision: under 1.5e-21 for any two of a billion
nodes at one depth (below 1e-9 if some node has a single neighbour repeated
about 2^40 times).

**Classes.** `structure.classes` groups interchangeable nodes, largest
class first. `by: "neighbours"` (the default) groups nodes with the same
labels, the same values on `keys:` (an absent key counts as a value) and
exactly the same neighbours: the same multiset of (direction, edge type,
node) over `types:` in `dir:`. It is exact: candidates found by hashing are
compared in full. `by: "colors"` groups by colour, from a kept colouring
(`colors: "<name>"`) or one computed in the call from the colour arguments.
Rows are `class, size, first, members` (and `identities` with
`identity:`), members by id or by identity value, at most `members:` (1,000)
listed per class; ties between classes of one size go to the smallest first
member (`neighbours`) or the smaller colour (`colors`). Only classes of
`min_size:` (2) or more are listed; `summary: true` gives the size
distribution instead (`size, classes`). The message says it plainly: the
members are distinct nodes that the structure cannot tell apart, not one
thing.

What `keys:` and `types:` to give decides what "the same" means. On the
manufacturing benchmark a planted duplicate tool hangs off the same supplier
as its original but no work element uses it, so the edges that come in from
users are left out (`types: ["SUPPLIED_BY"], dir: "out"`); a work
element's own instruction is told apart from the same text at another
station of the design by the element it belongs to
(`types: ["APPLIES_TO", "ISSUED_BY", "HAS_INSTRUCTION"], dir: "both"`).

**Kept colourings.** `store: "<name>"` keeps a colouring in the extension's
keyspace with the revision it was computed at, its arguments and the
version of the code that computed it (`CODE`, `structure-colors/1`).
`structure.read(name:)` reads it back in slices and says, in its end row,
which keeping it read (`kept`), the revision it was computed at and
whether the database has moved since (`fresh`); with `fresh: "require"` a
moved database refuses the read as data (reason `stale`), and a cursor
continues only the keeping it was issued for (`classes(by: "colors",
colors:)` does the same). `structure.stored()` lists them (`name,
revision, fresh, depth, stable, nodes, colors, code, args, kept`),
`structure.drop(name:)` forgets one. Only the
extension's own writes do not count as a move, so keeping or dropping one
colouring leaves the others fresh; a write to any node, edge, index or other
extension makes them all stale, whether or not it touched what they
describe; with `changes` installed (and able to answer for the
colouring's revision), only a change to a node or an edge does. `write: "<key>"` also sets the colour as a text property on each
node (refused for a key in `props:`, which would change what it records).
Without `store:` or `write:` nothing is written and the revision does not
move. A kept colouring is derived data: `CLEAR` and `DROP EXTENSION` remove
it, and `check.run` reports only records of it that do not decode (going
stale is expected, and reported by `read`).

**Slices and memory.** At most 9,999 rows and the end row a call
(`limit:` lowers it; "Answers in slices", above); continue with `after:`
set to the end row's `next`, an opaque cursor passed back as given. Colours are a whole-graph computation, so a
slice of a colouring computed in the call bounds what it returns, not the
work; read a kept colouring to slice the work too. Per-node state (41 bytes
a node) is held within half of `algorithm_memory()` and spills to temporary
files past it; distinct colours are counted and classes formed by external
sorts in a quarter of it. The same database and arguments give the same
rows, byte for byte, in memory and from a file.

### Limits

- Colours are computed for every node, also when `labels:` asks about a
  few; `labels:` chooses what is reported and kept.
- Staleness is by revision, not by comparison: any change makes a kept
  colouring stale, including one it does not depend on, unless `changes`
  is installed, when only node and edge changes do (one to a node or an
  edge the colouring does not reach still does).
- The edges of one node are read once per round; a colouring at depth `d`
  reads the adjacency `d` times.
- Measured on the manufacturing graph: `bench/KNOWLEDGE.md`, "Structure".

### Templates: a repeated shape said once

A model given a plant as text spends its budget on the same station written
out forty times. Templates write each repeated shape once and each
occurrence as a short reference with only what is its own. A template is a
way of writing nodes down, never a replacement for them: every instance
keeps every node, edge and value it has, and `expand` gives them back.

```
CALL structure.templates(types: ["HAS_LINE", "HAS_STATION", "HAS_SIDE", "HAS_LOCATION", "HAS_ELEMENT", "HAS_INSTRUCTION"], labels: ["Station"])
CALL structure.templates(types: [...], instances: "<template id>", after: 0, limit: 100)
CALL structure.templates(types: [...], instances: "*")             every instance of every template
CALL structure.expand(of: "<template id>", root: [242, 282], types: [...])
CALL structure.paths(types: [...])                                 label and type sequences, with counts
CALL structure.paths(types: [...], kind: "chains")                 runs with one way in and one way out
CALL structure.expand(of: "chain:1705", types: [...])
CALL structure.plan(types: [...], text: "compact", store: "plant")
CALL structure.plan(dictionary: "plant", nodes: [242, 243, ...], text: "compact")
CALL structure.dictionaries()
CALL structure.drop(dictionary: "plant")
```

**What a template is.** The edges of `types:`, followed in `dir:` (`out`,
from parent to child, by default; or `in`), make a hierarchy: a node
belongs to the node that one such edge comes from, when exactly one does.
The *shape* under a node is the node and everything that belongs to it,
down the hierarchy, with every edge going out of those nodes. An edge to a
node of the shape is internal and is written by position (`.4`); any other
is a reference to a shared node and is written by its handle (`n83`), so a
tool used by forty stations is referred to, not copied. Roots are nodes of
`labels:` (every node when not given) whose shape has `min_nodes:` (2) to
`max_nodes:` (4096) nodes; a template is a shape that `min_count:` (2) or
more roots have exactly: the same labels, property keys, positions, edges
and referred nodes, compared in full. Across its instances, a property that
always has the same value is a constant; a text value that is always the
root's value of the same key (or its first N bytes) followed by the same
text is derived (`code=~"-WE01"`); anything else is a slot (`$`), which each
use fills, in the order the definition is read. Values are compared exactly
(`1` and `1.0` differ, unlike colours): a template gives back what was
stored.

`structure.templates` rows: `rank, template, root` (its root's label),
`nodes, edges, slots, instances, plain_tokens` (of its instances written
plainly), `saving_bytes, saving_tokens` (estimated, as if it were used for
all its instances alone) and `definition`, largest estimated saving first.
`instances:` lists a template's instances (`template, root, handle,
slots`), or with `"*"` every template's (with `grouped: true`, one row
per template, `template, instances, roots`, up to 100,000 roots a call);
`dictionary:` lists a kept
dictionary's templates as the graph has them now. A template id is a hash
of its definition, with referred nodes by identity value or content, so the
same data under other ids has the same templates.

**Expansion.** `structure.expand(of: <template>, root: <id or list>)`
rebuilds each instance from the definition and its slot values alone,
after checking in full that the root has exactly the template's shape,
constants and derivations; a root that does not is refused ("is not an
instance of template ..."). Rows are `kind` (`node` or `edge`), `id`,
`labels`, `type`, `from`, `to`, `props` (a list of `[key, value]`) and
`root`. Without `dictionary:` the templates are found again with the same
arguments as `templates`; with it, they are the kept dictionary's. At most
1,000 roots a call. It answers in slices (`limit:`, then `after:` set to
the end row's `next`): the rows of each instance in the order of `root:`,
a slice holding whole instances unless one instance alone has more rows
than the slice takes, and every row names its root. The slices together
are exactly one call's rows for all the roots; the first slice checks
every root, so an answer that would be refused is refused there. A
chain's expansion is sliced the same way.

**Deviations.** A station that differs from its design (a tool missing,
an element more) has another shape, so it is never an instance of the
design's template. It is written plainly, with the smaller templates of
the parts it shares with its design (a side, a location, an element) used
where they make it shorter. Stations that deviate in the same way are
instances of a template of their own.

**Paths.** `structure.paths` counts the label and type sequences that
paths follow from the nodes of `labels:` (or from the nodes no followed
edge reaches), up to `max_hops:` (12): rows `rank, pattern, path, hops,
paths, ends, maximal`, longest maximal patterns first. Counting merges the
paths that reach one node along one sequence, so it costs nodes times
sequences, not paths. `kind: "chains"` lists runs of nodes that each have
one followed edge in and one out, between two that do not: `chain` (named
`chain:<first interior id>`), `pattern, path, hops, from, to, interior,
nodes`; `expand(of: "chain:<id>")` gives the interior nodes and the run's
edges.

**The notation, `glider-compact/1`.** This is the whole of it: a reader
with a text and, when the text names one, its dictionary needs nothing
else (`tests/structure_notation.rs` decodes from this description alone).

*Lines.* A text is lines. The first is the header:
`# glider-compact/1`, then ` dictionary <hash>` when the text is written
with a dictionary, then ` identity <k1>, <k2>` when nodes are named by
identity. Other lines starting with `#` are comments (the legend, `# body`).
A dictionary is a legend line, definitions and patterns; a text that
carries its dictionary has it after the header and before `# body`, and a
text written with a kept dictionary has only the header and the body.

*Names and values.* A label, key or type is bare when it is `[A-Za-z_]`
then `[A-Za-z0-9_]*`, otherwise in backticks with a backtick doubled. A
value is `null`, `true`, `false`, an integer in digits, a float with a point
or an exponent (`1.0`, `-0.5`, `1e300`, `NaN`, `inf`, `-inf`), a JSON string,
or a list `[a, b]` (comma and one space).

*Handles.* `n12` is the node with id 12. With `identity` in the header,
`@code="P01-S1"` is the one node whose identity key `code` has that value:
its identity key is the first of the header's keys it has, the handle names
it with its value, and its card leaves that property off (the handle
carries it). A node that has none of the keys, or whose value another node
of the text has under the same key, is written `n<id>` and keeps every
property on its card, so a handle names exactly one node.

*Plain blocks.* One per node: a card `handle:Label:Other k=v ...` (labels
sorted, properties by key rank then name), then its outgoing edges, by
type: `handle -TYPE-> h1, h2` for the edges without properties (targets
sorted by handle), then `handle -TYPE{k=v, ...}-> h` one line per edge with
properties. Parallel edges are listed as often as they exist.

*Definitions.* `Tn #<16 hex>` and then lines that start with a space. A
node line is ` .k:Label k=spec ...` (positions in preorder, `.1` the root,
numbered consecutively). A spec is a value (a constant), `$` (a slot), or a
derivation `~"x"` (the value of the same key at the root of the definition
the line belongs to, then `x`) or `~N"x"` (its first N bytes, then `x`). A
nested line ` .k=Tm` says that positions `.k` to `.k+size(Tm)-1` are `Tm`'s
nodes in `Tm`'s order, with `Tm`'s edges between them and from them (its
targets shifted by `k-1`); `k=spec` pairs after it give values of `Tm`'s
root where `Tm` has a slot, and a `~` there refers to the root of the
definition the line is in, while every derivation inside `Tm` refers to
`Tm`'s root (here, `.k`). Edge lines ` .k -TYPE-> t1, t2` and
` .k -TYPE{k=spec, ...}-> t` follow the node lines; a target is a position
`.m` or a handle. A definition writes every edge of its nodes that no nested
template it uses has: under `dir: "in"` that includes a nested root's edge
to its owner.

*Slots.* A definition's slots, in order: its node lines top to bottom, each
line's `$` left to right, where a nested line contributes the nested
template's slots in that template's own order, less those the line gives;
then its edge lines top to bottom, each line's `$` left to right.

*Uses.* `Tn ids v1 v2 ...`: the template's name, then which nodes these
are, then one value per slot, separated by single spaces. Without
`identity`, ids are every position's node id in position order, as `n`
followed by comma-separated ids and runs (`n242..244,247` is 242, 243, 244,
247). With `identity`, only the positions whose node is written by id are
listed, as `.k=n<id>` separated by commas (`.5=n246,.7=n248`), or nothing
when there are none; every other node's handle is `@key=value` from its
values as the use gives them. Edges of the use's nodes that are not the
template's (under `dir: "in"`, the root's edge to its owner) are written
after the use line as plain edge lines.

*Chains and patterns.* `Pn #<16 hex> -T1-> (:L1) -T2-> ... -Tk->` (or
`<-T-` steps under `dir: "in"`) is a pattern: edge types with the labels
of the nodes between them. `a -Pn-> b [x y]` in a node's block is the run
`a -T1-> x -T2-> y -T3-> b` (for a `<-T-` step the edge goes the other
way), every edge without properties; those edges are not written again.

```
# glider-compact/1 dictionary 0f472ec37f752451c3de9ff727ef1bcb
# .k: a template's k-th node in preorder, ...
T1 #1a78f86e1f72f9c0
 .1:WorkElement name="Check tailgate fit" code=$ seq=12 std_time_seconds=$
 .2:WorkInstruction title="Examine tailgate fit" number=$ revision="A" scope="local" text="Examine the tailgate fit to 9 mm. ..."
 .1 -FOLLOWS-> n179
 .1 -HAS_INSTRUCTION{from=$}-> .2
 .1 -USES_TOOL-> n24, n59
T36 #ea11ab640dbe7e2c
 .1:Side name="Left" code=$
 .2=T31 code=~"1"
 .11:WorkLocation name="Tailgate post" code=~"3"
 .12=T11 code=~16"WE08"
 ...
P1 #3b1c... -HAS_ELEMENT-> (:WorkElement) -HAS_INSTRUCTION->
# body
n241:Line name="Line 1 Battery tray" code="P01-S1-L1" rate_per_hour=26
n241 -HAS_STATION-> n242, n282, n322
T39 n242..244,247..248,... "Station 010 Battery tray torque cell" "P01-S1-L1-ST010" "2024-01-30" 1 50 22 "WI-000001-02A" ...
n1459 -P1-> n1707 [n1705 n1706]
```

Here `.2=T31 code=~"1"` says positions `.2` on are `T31`'s and gives
`T31`'s root `code` as `T36`'s root code followed by `1`. With every node
identified, a text is the same for the same data under other ids.

**The plan.** `structure.plan` writes the part of the graph asked for (the
whole graph, or `nodes:`) plainly and with templates and chain patterns, and
keeps what makes it shorter in tokens (`by: "bytes"` to count bytes).
Larger templates are chosen first, each when its uses save more than its
definition costs; then templates are nested in chosen definitions where
that is shorter; then further uses are added where a use is shorter than
what it replaces; then chains. Both texts are then written and measured,
and when the compact one is not shorter nothing is chosen. Rows: first the
`total` (`id` the dictionary's hash; `define_*` the dictionary,
`use_*` the compact text, `plain_*` the plain text, `saving_*` their
difference, exactly; `text` the text asked for with `text: "compact"`,
`"plain"` or `"dictionary"`), then each candidate (`kind` `template` or
`pattern`, `chosen`, `uses`, `nested_in`, the cost of defining it once,
of its uses, of the plain text they replace, and its saving). `lambda:`
weighs what a candidate leaves out; no template or pattern leaves anything
out, and the one candidate that does, a kept quotient, is weighed only when
given (`quotient:`, in "The graph of classes", below).

**Kept dictionaries.** `store: "<name>"` keeps the chosen dictionary in the
extension's keyspace: its definitions, its text, the revision it was made
at, the arguments, the code version (`structure-templates/1`) and the hash
that names its text. `plan(dictionary: "<name>")` writes with it without
repeating it (the text's first line names it by hash), so many answers can
share one dictionary given to a model once. An occurrence is written as a
use only when it agrees with the definition in everything the definition
says, including the handles of the nodes it refers to, so a stale
dictionary costs uses, never truth. `structure.dictionaries()` lists them (`name,
revision, fresh, hash, templates, patterns, bytes, tokens, code, args,
stored_bytes, kept`); every call that reads one (`templates`, `plan` and
`expand` with `dictionary:`) says which keeping and whether it is fresh in
its end row, as a colouring's read does; `fresh: "require"` refuses a
stale one, as data; `structure.drop(dictionary:)`
forgets one; `stored_bytes` counts every record kept for one. Freshness
works as for colourings: with the `changes` journal installed, a
dictionary is stale only when a node or an edge changed since; without it,
any write but the extension's own makes it stale. Keeping or dropping
either leaves the other fresh. With nothing chosen, `store:` keeps a
dictionary of the legend alone, and `text: "dictionary"` returns it.

Which nodes are instances is never kept: a selection works it out from the
graph as it is now (ownership from each node's own edges, each candidate
root's shape hashed and matched in full against the kept definition), so a
node changed since the dictionary was made is written plainly unless it
still matches exactly, and nothing is written from a membership that may
no longer hold. A definition also says how it names the nodes it refers
to; an occurrence whose referred node is named otherwise now (a tool whose
code changed) is written plainly. Beside the definitions a dictionary keeps an index of each
template's root shape and id (about 50 bytes a template), so a selection
reads only the definitions its shapes can use.

**Bounds.** The hierarchy's state is 56 bytes a node, within half of
`algorithm_memory()` and spilling past it; candidates are grouped by
external sorts; only roots whose shape repeats are walked, each at most
`max_nodes:` nodes. At most 100,000 templates a call (narrow with
`labels:`, `types:` or larger `min_count:`/`min_nodes:`), and 9,999 rows
and the end row a call, continued with `after:` set to the end row's `next`
(`templates`, `paths` and `plan` all end with it).

### Limits of templates

- Finding templates reads the whole graph (a template's constants are what
  is the same across all its instances), so `templates`, `plan` without a
  kept dictionary, `plan(dictionary:)` without `nodes:`, `expand` without
  `dictionary:` and `templates(dictionary:)` are whole-graph calls. A
  selection written with a kept dictionary, `plan(dictionary:, nodes:)`,
  reads only the selection, the owners above it and the definitions it can
  use: milliseconds at a million nodes. `expand(dictionary:)` reads only the
  shapes under its roots. `find: "graph"` makes a selection's plan find its
  instances over the whole graph instead (the same text, for checking).
- A deviating station is written plainly with its parts' templates; a
  template plus a list of differences is not built.
- Sibling nodes are numbered by content, not by id, so a use's id list
  folds into runs only where the two orders agree.
- Measured on the manufacturing graph: `bench/KNOWLEDGE.md`, "Templates".

### The graph of classes: a summary that says it is one

A model asked what is in a plant does not need forty thousand nodes; it
needs "33 lines, 328 stations of 6 designs, each using these kinds of
tool". `structure.quotient` is that picture: one row per class of nodes and
one per pair of classes and edge type, with counts. It is the one form here
that leaves things out, so it says so in every row, counts what it leaves
out, and gives a handle to get it back. It is never returned in place of
members: only `quotient` returns one.

```
CALL structure.quotient()                                              classes by labels
CALL structure.quotient(by: "property", key: "kind", labels: ["Tool"])  tools split by kind
CALL structure.quotient(by: "colors", colors: "designs")               by a kept colouring
CALL structure.quotient(by: "colors", depth: 4, types: [...], labels: ["Station"])
CALL structure.quotient(by: "colors", colors: "designs", store: "plant")
CALL structure.quotient(name: "plant", fresh: "require", after: ..., limit: 100)
CALL structure.quotient(name: "plant", text: true)                     the text, a line a row
CALL structure.expand(of: "q.plant~8714e9ad56e01fc8.Q6")                Q6's members, from the graph
CALL structure.quotients()
CALL structure.drop(quotient: "plant")
CALL structure.plan(types: [...], quotient: "plant", lambda: 0.5)
```

**Classes.** Every node is in one class: its labels and what the
partition says of it. `by: "labels"` (the default) says nothing more;
`by: "property", key:` adds the key's value (absent is a value; `1` equals
`1.0`) for the nodes of `labels:` (every node when not given); `by:
"colors"` adds the colour, from a kept colouring (`colors:`, splitting the
nodes it holds) or one computed in the call with the colour arguments
(`depth:`, `types:`, `dir:`, `props:`, `labels:`). Nodes the partition
does not split are classed by their labels alone.

**Rows**, classes first, largest first, then by `id`; then edge rows, most
edges first, then by `id`:

| column | a class row | an edge row |
|---|---|---|
| `kind` | `class` | `edge` |
| `name` | `Qk`, its place | `Ek`, its place |
| `id` | 32 hex digits, a hash of its labels and partition value | of its two classes and type |
| `labels` | every member's labels | |
| `split`, `value` | whether the partition split it, and by what (a value, a colour) | |
| `members` | how many | |
| `edges` | how many leave its members | how many it stands for |
| `from`, `to`, `type` | | the two classes' `id`s and the type |
| `shared` | `[key, value]` for each property every member has with one value | the same of its edges |
| `differ` | `[key, distinct values, members having it]` for every other | the same of its edges |
| `handle` | what `expand(of:)` takes | |

Summed over the rows, `members` is the number of nodes and an edge row's
`edges` the number of edges, exactly; an edge to a node that does not
exist (a fault `check.run` names) is in no row and the message counts it.
The same data under other ids has the same rows. A slice bounds what is
returned; computed in the call, every slice reads the whole graph, so keep
a quotient (`store:`) to read it in true slices.

**Handles and `expand`.** `expand(of: <handle>)` gives back exactly what a
row stands for, from the graph as it is now: a class's members (`kind:
"node"`, `labels`, `props`), by id, or an edge row's edges (`kind: "edge"`,
`type`, `from`, `to`, `props`), by source then edge id, in slices. A handle
of a quotient computed in the call is `q-<partition>-c<id>` and needs the
same partition arguments again (another partition's is refused). A kept
quotient's is `q.<name>~<kept>.Qk` (or `.Ek`): only for that keeping; once
it is kept again or dropped, its handles are refused as data (reason
`replaced`). Membership is never kept: a stale quotient's handle gives the
members the class has now, and the end row says the quotient is stale.

**Kept.** `store: "<name>"` keeps the rows, an index of what each handle
stands for, and a record of the partition, the revision it was computed at,
the code that wrote it (`structure-quotient/1`), the keeping of the
colouring it was classed by and a digest of all it holds, and answers one
row: `name, classes, edge_rows, nodes, edges, revision, kept`. `name:`
reads it in slices, its end row saying which keeping (`kept`), the
revision, and whether it is fresh: stale once a node or an edge changed
(with `changes` installed; without it, once anything but this extension
wrote), or once the colouring it was classed by is kept again;
`fresh: "require"` refuses a stale one as data. `structure.quotients()`
lists them (`name, revision, fresh, classes, edge_rows, nodes, edges, code,
args, kept`).

**The text, `glider-compact/2`.** (Below, the manufacturing graph at 10,000
nodes by station design: Q6 is the 120 stations of one design without a
deviation; its handle is `q.plant~8714e9ad56e01fc8.Q6`.) `text: true` gives the quotient as
lines, one `line` a row, in slices like the rows; the first row is the
header and the legend. Version 2 is version 1 and two more kinds of line,
which only a quotient's text has, so a text says version 2 only when it
has them, and every plain or compact text is version 1 as before.

- *Header*: `# glider-compact/2 quotient`, then, for a kept quotient, a
  space and its handle `q.<name>~<kept>`. A reader of version 1 refuses the
  text by its header; nothing in it is a node.
- *Class line*: `Qk *n`, then ` :L1:L2` (every member's labels, names as
  in version 1), ` %` (classed apart by colour), ` !key` (none has the key
  that classed them), ` key=value` for each shared value, ` ~key:d/h` for
  each differing key (d distinct values among the h members that have it),
  and ` ->e` (the edges leaving them). It stands for n distinct nodes,
  never for one: `Qk` is never a node's handle.
- *Edge line*: `Ek Qa -TYPE-> Qb *n`, with `{key=value, ...}` after the
  type for the values every one of its edges has, then ` ~key:d/h`: n
  edges of TYPE from members of Qa to members of Qb.
- *Handles*: a line of a quotient computed in the call ends with
  ` expand "<handle>"`; a kept quotient's lines end without one, and the
  handle is the header's, a dot and the line's name. Either way
  `CALL structure.expand(of: "<handle>")` lists what the line stands for.

```
# glider-compact/2 quotient q.plant~8714e9ad56e01fc8
# Qk *n: a class of n distinct nodes, never one node and never one thing; ...
Q1 *4142 :WorkInstruction ~number:4142/4142 ~revision:2/4142 ~scope:2/4142 ~text:142/4142 ~title:125/4142 ->203
Q2 *3159 :WorkElement ~code:3159/3159 ~name:65/3159 ~seq:15/3159 ~std_time_seconds:84/3159 ->14397
Q6 *120 :Station % ~code:120/120 ~commissioned:111/120 ~name:16/120 ~number:120/120 ~takt_seconds:65/120 ->240
Q12 *33 :Line ~code:33/33 ~name:26/33 ~rate_per_hour:25/33 ->395
E1 Q2 -HAS_INSTRUCTION-> Q1 *4075 ~from:1158/4075 ~to:627/916
E2 Q2 -USES_TOOL-> Q8 *3836
E13 Q12 -HAS_STATION-> Q6 *120
```

**Lossy, in `plan`.** `plan(quotient: "<kept name>")` weighs a kept
quotient against the plain and compact texts of the whole graph as a lossy
candidate: a row of `kind: "quotient"` with its text as `use_*`, the
plain text as `plain_*`, and, in a column `left_out` that every row then
has, what it leaves out (`[nodes, property values, edges]`, stated only as
counts). It is chosen when its text plus `lambda` times the plain text is
shorter than the compact text: what a quotient leaves out is everything it
states only as a count, priced at the whole plain text. So at the default
`lambda: 1`, and above, it is never chosen; below, when `lambda` is under
(compact - quotient) / plain. `text: "quotient"` puts its text in its row.
Choosing it changes nothing else: the compact text is the lossless one.

### Limits of the quotient

- Finding a quotient reads the whole graph; computed in the call, so does
  every slice, and expanding its handles reads every node (with a computed
  colouring, computing it again). Keep it, and class it by a kept
  colouring, to read and expand it locally.
- A class of one member is still a class; nothing is written out in full.
- `differ` counts distinct values and who has them, not which: ask
  `expand` for those.
- Measured on the manufacturing graph: `bench/KNOWLEDGE.md`, "Quotient".

## `vector`: vectors beside the graph

To find things by meaning rather than by words, an application gives nodes
a vector (from a text model over a node's description, or computed from
the graph) and looks for the nearest ones to a question's vector. `vector`
keeps those vectors beside the graph, in named spaces, as packed 32-bit
floats, and says which of them no longer match what they were made from.

```
CREATE EXTENSION changes        so that staleness can be known (recommended)
CREATE EXTENSION vector
CALL vector.create(space: "text", dims: 384, metric: "cosine", labels: ["WorkInstruction"],
                   model: "my-model", model_version: "3", at: "2026-11-28")
CALL vector.put(space: "text", ids: [12, 13], vectors: [[...], [...]], hashes: ["9f2c", "41aa"])
CALL vector.search(space: "text", vector: [...], top: 10)                     id, score, state
CALL vector.search(space: "text", vector: [...], top: 10, labels: ["WorkInstruction"], min_score: 0.4)
CALL vector.similar(space: "text", id: 12, top: 10)                          from a stored vector
CALL vector.stale(space: "text")                                             what to put again
CALL vector.complete(space: "text")                                          record it complete, if it is
CALL vector.hashes(space: "text", ids: [12, 13])                             the stored source hashes
CALL vector.get(space: "text", ids: [12])     CALL vector.delete(space: "text", ids: [12])
CALL vector.spaces()                          CALL vector.drop(space: "text")
```

Every answer but those of `create`, `index`, `put`, `delete`, `drop` and
`complete` ends with the end row ("Answers in slices", above): `stale`
and `spaces` (`limit:`, `after:` set to the end row's `next`) in slices;
`get`, `hashes` and `confirm` (at most 9,999 ids a call) and `search` and
`similar` (`top:` at most 9,999) whole. The end row of `search` and
`similar` says which keeping of the space was searched (`kept`, also a
column of `vector.spaces`), the revision it is recorded complete at, and
`fresh`: `"fresh"` when it is current (`yes`) or a count found every
vector fresh, `"stale"` when a count found a stale or missing vector,
`"unknown"` otherwise (`undetermined` or `unknown` without a count, or a
count that found only unknown vectors). `fresh: "require"` refuses as data
(reason `stale`).

**A space** is made once with everything that decides whether two vectors
may be compared and where they came from: `dims`, `metric` (`cosine`,
`dot` or `l2`; default `cosine`), `normalized` (store unit vectors; a put
normalises them), `of` (`node`, `edge`, or `key` for vectors about a group
or a whole graph that you name with a string; default `node`), `follows`
(`self`, the default: a vector goes stale when its node or edge changes;
`edges`, for node vectors computed from their surroundings: also when an
edge at the node is added, removed or changed), `labels`
(the nodes expected to have a vector), `algorithm`, `config`, `model`,
`model_version`, `code` (your application's version) and `at` (a time you
supply; the engine records none). It cannot be changed: a different
definition under the same name is refused, so drop the space and make it
again. `vector.spaces()` lists every space with its definition, how many
vectors it holds, their bytes (tombstones included) and the revision it
last changed at, and the number of tombstones it keeps (`tombstones`: in a
space of nodes, one for each node whose vector was removed with
`vector.delete` and that has none since, for what is derived from it to
find).

**Putting vectors.** `ids:` (node or edge ids, or `n12` / `e12` handles)
or, in a key space, `keys:`, with one vector each and optionally one source
hash each, up to 10,000 a call. A put is all or nothing: a vector of the
wrong length, a value that is not a finite 32-bit float, an id that does
not exist, an id given twice, or an all-zero vector in a cosine or
normalised space is refused and nothing is written. A put always stores
the vectors it is given. Pass a hash of the text (or whatever) you made
each vector from: later, `CALL vector.confirm(space:, ids:, hashes:)`
with the current hashes and no vectors marks as current the vectors
whose stored hash matches, and lists the ids that did not match or have
no vector: those are the ones to make vectors for again and put.
`vector.hashes` gives the stored hashes, so you can tell which sources
changed without the engine seeing your text.

**Indexed cosine search.** Build an index once per space, before or after loading vectors.
Both `vector.search` and `vector.similar` accept an optional integer `probes` from 1 to 65536.
It sets how many nearby angular hash buckets to visit. More probes usually improve recall and
increase latency. The index shortlists candidates by quantized direction, then rescores
the shortlist against the original vectors. Returned scores use the same metric as exact
search. Approximation can omit a true neighbor. Each posting adds one byte per dimension
plus four bytes and its key, in addition to the canonical bytes in `vector.spaces()`.
The index uses Glider's own storage and is maintained with vector updates and deletes.

Node spaces can restrict live candidates before either exact top-k or the
approximate shortlist. `scope_labels` requires any label from a second list
in addition to the existing `labels` filter, and `required_label` requires one
specific label. `scope_workspaces` restricts the node's `ws` property to a list,
with missing or null workspace included unless `scope_no_workspace: false`.
`scope_owners` restricts nodes whose `visibility` is `person` to owners in
the given list. Omitted or null lists disable their respective filter. Use
`include_hash: true` to return each result's stored source hash as `hash`.


```cypher
CALL vector.index(space: "text")
CALL vector.search(space: "text", vector: [...], top: 10, probes: 384)
```

**Searching without probes** is exact: every candidate is scored and the best returned,
ties to the lower id. Higher scores are closer for every metric: cosine
similarity, the dot product, or the negated Euclidean distance for `l2`
(so `min_score: -0.5` keeps vectors within 0.5). A query of the wrong
length, or with a value outside the 32-bit float range, is refused, so
no score is ever infinite or not a number. `labels:` restricts a node space's candidates to nodes
with one of the labels. `similar` searches from a stored vector, in its
own space or, with `in:`, in another space whose dimensions, metric,
normalisation, algorithm, configuration, model, model version and code
version all agree; otherwise it is refused, naming each field that
differs. Vectors made differently are never compared. A search returns ids and scores, never a node: ask the
graph what a node is.

**Staleness.** Each result row says whether its vector is `fresh`,
`stale` (what the space follows changed after it was put) or `unknown`
(the engine cannot tell: `changes` is not installed, or cannot answer for
when the vector was put, or, for a key, anything changed since). The
message says whether the space as a whole is current, at a constant
cost: `yes` (recorded complete at revision P by `vector.complete`, and
nothing at all written to the database since), `undetermined` (recorded
at P, and the database has been written to since; whether that touches
this space is not established until you ask `vector.stale`, a search
with `counts: true`, or `vector.complete`), or `unknown` (not recorded
complete since it last lost a vector). It never reads the journal. `counts: true` counts the
stale, missing (a node of the space's labels without one) and unknown
vectors and puts them in the message; `fresh: "require"` refuses the search
unless the space is fresh, using the record when it can and counting
when it has to (the message says which): refused as data, not an error. Only `CALL
vector.complete(space: "text")` records a space complete: it counts and,
if everything is fresh, writes that down, so later searches can say `yes`
without counting; otherwise it reports what stands in the way and writes
nothing. Run it after bringing a space up to date. Questions (`search`,
`similar`, `spaces`, `stale`, `get`, `hashes`) never write. `vector.spaces()` shows
`current` and `current_since` for every space, and the counts with
`counts: true`. `vector.stale` lists them, in slices (`limit:`, then
`after:` set to the end row's `next`), with why.

**Inside a transaction.** A vector whose node or edge the open
transaction has changed is `stale` to that transaction: staleness sees its
own pending writes. Whether the space is current is the committed claim,
and never `yes` while the transaction has pending writes: `undetermined`
if it was recorded complete before, `unknown` if not. `vector.complete`
inside a transaction with pending writes records the space complete as
that transaction sees it, gives no revision for it, and the record goes
with a rollback; once committed, searches can say `yes` again. Install `changes` before putting
vectors: a vector put before the journal existed stays unknown until it is
put again. The usual round: `vector.stale`, recompute those ids'
sources' hashes, `vector.hashes` to see which differ, put those again with
their vectors and the rest with `null` and their unchanged hash.

**What happens to vectors when the graph changes.** A deleted node's
vectors go with it, and a deleted edge's, in the same transaction. `CLEAR`
removes every vector and keeps the spaces, empty. `DROP EXTENSION vector`
removes everything. Images, replicas and crash recovery hold the same
vectors and give the same answers as their source. `check.run` checks the
vectors (an id that does not exist, a wrong length, a value that is not
finite, a revision past the database's, a count that disagrees).

**What it costs.** 4 bytes a dimension and 48 bytes a vector beside (plus
its hash), against 9 a dimension as a list property; an exact search reads every
candidate's floats, and counting how fresh the space is reads every
vector's metadata and journal entry as well. Measured in
`bench/KNOWLEDGE.md`, "Vectors". A database with the extension and no
space pays nothing on writes; with a space, node deletes (and edge
deletes, with an edge space) look up and remove their vectors.

### Limits

- Approximate search supports cosine spaces. Exact search supports all three metrics and scans the eligible candidates.
- `labels:` applies to node spaces; an edge space cannot say which edges
  should have a vector.
- With `follows: "self"` a node's vector is stale when the node's labels
  or properties change, not its edges; with `follows: "edges"` also when
  an edge at it changes. A change two hops away is never seen: what
  computes such vectors must work out its own reach.
- A space cannot be altered, only dropped and made again.
- Staleness needs `changes`, and is as good as what it can answer for
  (its cap and `release` push old changes out: such vectors turn unknown).

## `embed`: vectors from the graph itself

`embed` computes vectors from the graph, with no model and nothing
outside the engine, and writes them into `vector` spaces. Use them to find
things that are built alike (a station like this station) or to let a
text vector reach what surrounds a node (a question worded like a work
instruction finding the station that carries it). Two nodes whose vectors
lie close together are candidates to look at, never the same thing: the
procedures write vector spaces and nothing else.

```
CREATE EXTENSION changes        so that spaces can be brought up to date from what changed
CREATE EXTENSION vector
CREATE EXTENSION embed
CALL embed.fastrp(space: "shape", dims: 64, iterations: 4, types: ["HAS_SIDE", ...], dir: "out", seed: 1)
CALL embed.fastrp(space: "shape", ..., start: "labels")        structure alone, not which node
CALL embed.fastrp(space: "mixed", from: "text", mix: 0.5)      start from another space's vectors
CALL embed.propagate(space: "near", from: "text", hops: 2, weights: [1, 0.5, 0.25],
                     type_weights: [["HAS_INSTRUCTION", 2]])
CALL embed.pool(space: "stations", from: "text", by: "radius", radius: 4, labels: ["Station"], dir: "out")
CALL embed.pool(space: "groups", from: "text", by: "property", key: "community")
CALL embed.pool(space: "whole", from: "text", by: "graph")
CALL embed.edges(space: "links", from: "shape", op: "mean", types: ["USES_TOOL"])
CALL embed.wl(space: "built", depth: 4, dims: 1024, types: [...], labels: ["Station"])   what its surroundings are built like
CALL embed.wl(space: "kinds", by: "property", key: "kind")       one vector a set; by: "graph" for the whole graph
CALL embed.fastrp(space: "shape", ..., update: true)           only what can have changed
CALL embed.fastrp(space: "shape", ..., limit: 100000)          in pieces: then again with after: set to the end row's next
CALL embed.runs()                CALL embed.cancel(space: "shape")
CALL vector.complete(space: "shape")                           then record the space complete
```

**The procedures.**

- `embed.fastrp`: FastRP (Chen et al., 2019). Every node starts from a
  very sparse random vector (elements +1, -1 or 0, `sparsity:` 3 meaning
  one in three is not zero), drawn from `seed:` and the node's id, or
  its `identity:` property's value, or with `start: "labels"` its label
  names, so nodes are told apart only by what surrounds them. With
  `from:` the start is mixed with the node's vector in that space
  (`mix:`, 0.5; the space keeps that space's dimensions). Each of
  `iterations:` (3) layers averages the layer before over the followed
  edges (`types:`, all by default; `dir:` `both` by default) and brings it
  to unit length; the vector is the sum of the layers weighted by
  `weights:` (one a layer, 1 each) plus `self_weight:` (0) of the start,
  at unit length. `normalization:` (-1, -0.5, 0, 0.5 or 1) scales each
  start by its degree to that power, as in the paper. A node with no
  followed edges gets its start. `labels:` chooses the nodes that get a
  vector; all nodes are computed. The space is cosine, normalised,
  `follows: "edges"`.
- `embed.propagate`: each node's vector in `from:` blended with its
  neighbours': hop k is the mean of hop k-1 over the followed edges whose
  far end has a vector (weighted by `type_weights:`, pairs of a type and a
  weight above 0), and the vector is the sum over hops 0 to `hops:` (2)
  of `weights:` (1, 0.5, 0.25, ...) times each hop (at unit length, in a
  cosine or normalised source). It stays in the source's dimensions and
  metric, and the space names the source's model and version, so a query
  vector from that model can search it. A node with nothing within reach
  has no vector.
- `embed.pool`: one vector for each group, the mean of its members'
  vectors in `from:`, in a space of keys: `by: "radius"`, a node of
  `labels:` and the nodes within `radius:` (1) followed hops of it, key
  `around:<id>` (or `around:<identity value>` with `identity:`; `prefix:`
  changes `around`); `by: "property"`, the nodes sharing a value of
  `key:`, key `<property>=<value>` with the value written as JSON, a
  float holding a whole number an integer can hold written as that
  integer, any other float as its shortest decimal and NaN as `NaN`
  (`k=1`, `k="1"`, `k=[1,2]`, `k=true`; nodes without the property are in
  none). Groups go by exact value: two numbers share a group exactly when
  they are the same number, whichever type carries it, which is the
  engine's own grouping wherever its equality is exact; past 2^53 the
  engine compares an integer with a float after rounding the integer (so
  9007199254740993 equals 9007199254740992.0 to it), and there a pool
  keeps them apart;
  `by: "graph"`, every node (of
  `labels:`), key `graph`. A radius group above `max_members:` (100,000)
  is refused.
- `embed.edges`: a vector for each followed edge from its endpoints'
  vectors in `from:`: `op:` `mean` ((a+b)/2), `hadamard` (a*b) or
  `difference` (b-a), plus `type_weight:` (0.5) times a random unit
  vector of its type. An edge an endpoint of which has no vector has none.
- `embed.wl`: what a node's surroundings, a set of nodes or the graph is
  built like, with no seed and no model: the hashed, signed count of the
  Weisfeiler-Lehman colours in it, the colours `structure.colors` gives
  for the same `types:`, `dir:` (`out` by default, as there) and `props:`.
  A node of `labels:` (all without) counts the nodes within `depth:` (3)
  followed hops, each with its colours at the depths that, added to its
  distance, come to at most `depth:`; `by: "property"` (`key:`, grouped
  and keyed as `embed.pool` groups) and `by: "graph"` (key `graph`) count
  every member's colours at depths 0 to `depth:`. The feature of colour
  `c` at depth `k` is the SipHash `h` of the byte `W`, `k` and `c`; it
  adds +1 (the top bit of `h` clear) or -1 to element `lo(h) mod dims`
  (`dims:` 512). Vectors are raw counts (cosine spaces, not normalised),
  so the inner product of two is the Weisfeiler-Lehman subtree kernel
  (pairs of equal colours at equal depths), plus a collision term that is
  zero on average and zero when no element holds two of their features.
  The same content, under any ids, load order, tier or database, gives
  the same bits. A node's surroundings above `max_members:` (100,000)
  are refused.

Each space records the procedure (`algorithm`), every setting
(`config`, including the source space's name, model and when it was
made), the code version (`embed-fastrp/1`, ...) and what its vectors
follow, so it says what made it. The same database, arguments and seed
give the same bits on both tiers and every toolchain; with `identity:`
(and `start: "labels"`), the same data under other ids gives vectors
within 1e-6 an element and the same nearest neighbours.

**Runs, in pieces.** A call returns one row with the run's totals
(`space`, `procedure`, `mode`: `full` or `update`, `affected`: nodes or
edges within reach of a change, `recomputed`, `written`, `removed`,
`calls`, `why`: why a full run was made when an update was asked for),
then the end row of "Answers in slices": `complete` is true when the run
is done, and `next` is the cursor to carry it on. Where the run stopped
and how many records the call handled are in the message. With `limit:`
a call handles at most that many records (nodes, edges, journal entries,
set members) and returns; repeat the same call with `after:` set to
`next`, letting other statements through between calls. A call without
`after:` starts the run again. The cursor names the run and the
arguments: with other arguments it is refused as an error; when the run
cannot be carried on (a node or an edge changed since its last call, the
source or target space was written by something else, another run
replaced it, or the database was reopened, recovered after a crash,
restored or replicated so that the run's working state is not its own)
the call answers `answered: false` with reason `replaced` and writes
nothing. What a run needs between two records is scratch, kept in files
beside the database (`<db>-tmp/embed/`, or the system temp directory for
a graph in memory; in memory where there is no filesystem): it is not
logged, not replicated, not checkpointed into the database and does not
move the revision, and pieces give exactly the bytes of one call. A full
run costs the database and the log what putting its vectors costs. While
a run is under way the space says it is not known to be current; a run
never records the space complete. When it is done, run `CALL
vector.complete(space:)`.

**Bringing a space up to date.** `update: true` recomputes only what can
have changed since the last finished run of that space: the nodes the
change journal names (and nodes whose source vector was put again or
removed), then everything within `iterations:` (or `hops:`, or `radius:`)
hops against the followed direction; for `pool`, the groups those touch;
for `edges`, the edges the journal names and the edges at nodes whose
source vector was put or removed. This holds for a space derived from a
space derived from another, to any depth: every put and every removal in
a source space, by an application, by another extension or by an embed
run, is seen (a removal leaves a tombstone in the source, 28 bytes with
its key, until the node gets a vector again or is deleted; only spaces of
nodes keep them, since only those can be a source, so a space holds at
most one tombstone a node of the graph, counted in `vector.spaces()`'s
`bytes` and `tombstones`). The result
is byte for byte what a full run on the current graph gives. An update
that was interrupted (cut short, cancelled, refused with `replaced`, or a
call that failed) can be started again as an update: what it had written
is redone. A full run that did not finish leaves no base: until a run of
the space finishes, an update refuses and says so. When the journal
cannot answer (it is not installed, or its floor is past the last run,
after a `CLEAR`, the space written by something else), the call says why
and refuses, or with `otherwise: "full"` makes a full run and says why in
`why`.

**Where a call can stop.** Every record a call handles, and every node's
edges, pass through one function (`step` in `src/ext/embed.rs`), the
place the statement budget (G2) is counted. A call stopped there fails
like any failed call: what it wrote to the database rolls back with the
statement, its scratch is marked as from a call that did not end, and
the next call with its cursor answers `replaced`.

**Scratch, and what can be left.** A run's scratch lives in
`<db>-tmp/embed/run-<token>/` beside a database file, and in
`glider-embed-<pid>/run-<token>/` under the system temp directory
(`TMPDIR` on Unix) for a graph in memory: about four rows of `dims` 32-bit
floats a node for `fastrp` and `propagate` (1 GB for 64 dimensions at a
million nodes), a byte a node for each set an update uses, and less for
`pool` and `edges`. It is removed when its run finishes, is started
again, refused or cancelled, and when the graph object that started it is
dropped, in the middle of a run too; a process that drops its graphs and
exits leaves nothing, not even an empty directory. A process that is
killed leaves its runs' scratch, up to the sizes above for each run in
progress, and nothing ever removes it: no process can prove another gone
in every case (another pid namespace or machine sharing the directory
sees every process as gone), so none removes another's scratch, ever. A
database file's own `<db>-tmp/embed/` is cleared by its next run, since
one process holds the file. An application that wants scratch elsewhere
sets `TMPDIR` (memory graphs) or opens its database where `<db>-tmp` may
grow; it may delete `<db>-tmp/embed/` while the database is not open, and
a `glider-embed-<pid>` in the temp directory when it knows that process
(in its own pid namespace) is not running.

**A dropped space leaves nothing.** What `embed` keeps for a space (its
last finished run, an unfinished run's record, a pool's groups and what
an update touched) is removed by the next `embed` call on the database
once the space is gone, whether it was dropped or made again under the
same name; until then `check.run` names it (`embed.orphan`).

**A call that fails before it writes costs nothing.** A bad argument, a
refusal, or a failure before the call's first write to its run's scratch
leaves the run as it was: the same cursor carries it on.

### Limits

- What is within reach of a change can be most of the graph: a node
  joined to a hub (a catalogue tool used by thousands of work elements)
  reaches everything the hub reaches. An update is then about as dear as
  a full run (`bench/KNOWLEDGE.md`, "Embeddings").
- A run's scratch is about four rows a node beside the database while it
  runs (for `fastrp` and `propagate`: two iterates and two sums), removed
  when it ends; it needs disk where the database's spill files go.
- `embed.propagate` is unproven: on the benchmark, with a stand-in text
  vector, blending with neighbours did not help and hurt at larger sizes;
  measure it with real text embeddings before relying on it.
- Every node change is taken as a change, even a property the vectors do
  not depend on (the journal does not say which property changed), and
  an edge change as a change at both its ends, whichever direction is
  followed (the journal does not keep a removed edge's ends): a new
  `USES_TOOL` edge puts every user of the tool within reach.
- An update rewrites every node the journal names, even when its bits
  are the same, so that the space can be recorded complete; a space made
  from it (`edges` from a `fastrp` space, say) then takes those as
  changed source vectors.
- Means forget how many: a hub with two leaves and one with one look
  alike two hops out.
- Trained embeddings (random walks, graph2vec), subtree counts and text
  models are not here; the stand-in text vectors of the benchmark are a
  hashed bag of words.
