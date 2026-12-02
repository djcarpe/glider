# A manufacturing graph that knows its own truth

`mfg-gen` writes a manufacturing graph from a seed and a size, together with
the truth about it and a fixed set of questions whose answers follow from
that truth. `mfg-bench` loads it into glider and records the baseline that
the derived-data work (`docs/DERIVED.md`) is measured against. Nothing here
may be believed because it sounds useful: each later piece has to show, on
this data, that it finds what is really there.

```sh
cargo build --release -p glider-bench
target/release/mfg-gen --nodes 100k --seed 1            # + --faults to plant faults
target/release/mfg-bench --data ../glider-bench-data/mfg/n100000-s1
glider some.gldb import ../glider-bench-data/mfg/n100000-s1/graph.jsonl
```

Data goes to `$GLIDER_BENCH_DATA/mfg/n<nodes>-s<seed>[-faults]`
(`../glider-bench-data` beside the repository by default), never into the
crate tree; `docs/BENCHMARKS.md` explains why. `--out DIR` puts it elsewhere.

## The graph

One enterprise; its catalogue; its plants down to the work instructions.

| label | what it is | key properties |
|---|---|---|
| `Enterprise` | the company | `name`, `code` |
| `Supplier` | who supplies tools and parts | `name`, `code`, `country` |
| `ProductModel` | what is built | `name`, `code`, `body`, `launched` |
| `Tool` | a catalogue tool | `name`, `code`, `kind`, `maker`, `model`, `spec` |
| `Part` | a catalogue part | `name`, `code`, `part_number`, `material`, `size` |
| `WorkInstruction` | `scope: "standard"`: a shared instruction in the catalogue; `scope: "local"`: one work element's own | `number`, `title`, `text`, `revision`, `scope` |
| `Plant`, `Shop`, `Line` | the hierarchy | `name`, `code` (`P01`, `P01-S2`, `P01-S2-L3`) |
| `Station` | a station on a line | `name`, `code` (`P01-S2-L3-ST040`), `number`, `takt_seconds`, `commissioned` |
| `Side` | `Left`/`Right`, or `Centre` | `name`, `code` |
| `WorkLocation` | a place on a side | `name`, `code` |
| `WorkElement` | a step of work | `name`, `code`, `seq`, `std_time_seconds` |
| `WorkOrder` | an order for a model on a line | `number`, `quantity`, `due`, `status` |

| edge | from → to | properties |
|---|---|---|
| `HAS_PLANT`, `HAS_SHOP`, `HAS_LINE`, `HAS_STATION`, `HAS_SIDE`, `HAS_LOCATION`, `HAS_ELEMENT` | down the hierarchy | |
| `HAS_INSTRUCTION` | WorkElement → its local WorkInstruction, one per revision | `from`, `to` (revision A ends where B starts; the current one has no `to`) |
| `USES_TOOL` | WorkElement → Tool | |
| `CONSUMES` | WorkElement → Part | `quantity` |
| `FOLLOWS` | WorkElement → standard WorkInstruction | |
| `DEPENDS_ON` | WorkElement → an earlier WorkElement of the same station | |
| `APPLIES_TO` | Part or standard WorkInstruction → ProductModel | `from`, optional `to` (effectivity) |
| `BUILDS` | Line → ProductModel | `from` |
| `FOR_MODEL`, `ON_LINE` | WorkOrder → ProductModel, Line | |
| `SUPPLIED_BY` | Tool, Part → Supplier | |
| `ISSUED_BY` | standard WorkInstruction → Enterprise | |
| `OFFERED_BY` | ProductModel → Enterprise | |

Dates are `YYYY-MM-DD` text; a date range is `from` inclusive, `to`
exclusive.

**Designs.** A handful of station designs (3 for a few hundred nodes, 24
from about a million) each fix the sides, locations, elements, their tools,
parts, standards, dependencies and instruction texts. A station draws its
design (the first design is the most common, then 1/2, 1/3, ... as often), so
most stations are a copy of another. Each keeps its own codes, numbers,
dates and times. One station in eight deviates: an extra work element (with
its own instruction, a tool, a dependency) or a work element missing one of
its design's tools. Names of sides, locations and elements are the design's;
codes and numbers are the station's.

**Sharing.** Tools, parts and standard instructions come from one catalogue,
so a tool is used by every station of every design that uses it, across
lines and plants.

**Text.** Instructions are written from sixteen topic vocabularies (torque,
sealing, inspection, welding, wiring, ...): each topic has its own verbs,
objects, terms, tools and a specification range, and every instruction
shares only a few frames and openers with other topics. Standard
instructions come in groups about one thing (one topic, one component, one
specification), worded differently. The local instructions of one design
element are the same text at every station of that design.

**Faults.** With `--faults`, one station in about twelve has a `USES_TOOL`
edge written twice, and `1 + stations/40` orphan nodes (tools, parts,
instructions with no edges) are written at the end. Without it the graph has
no node without an edge and no two edges with the same endpoints, type and
properties. Planting faults leaves every node as it was.

**Ids.** Nodes and edges carry `id` in the order written, from 1. Importing
into an empty database gives each the id written, which is the id the truth
and the questions use. Codes (`code`, `number`) identify nodes across
databases.

**Size.** `--nodes N` (`300`, `10k`, `2m`) sets everything: the number of
designs, the catalogue, the stations. The result is within a few percent of
N above a few thousand nodes (300 asked gives 286).

**Determinism.** The output is a function of `(seed, nodes, faults)`: one
splitmix64 stream per purpose, no hash map iteration, no floating point
written. A station's design and deviation are drawn from its own stream (by
its global index), so the generator holds the catalogue, the designs and one
small record per line, never the graph: memory does not grow with the
stations. `the_same_seed_and_size_give_the_same_bytes` pins a checksum of the
seed-1, 2000-node output; a deliberate change to the generator changes the
checksum and says so in its commit.

## The truth: `truth.jsonl`

One JSON object per line; `kind` says what it is. Ids are node ids, edge ids
where it says so.

| kind | fields | meaning |
|---|---|---|
| `meta` | `format`, `seed`, `nodes_target`, `faults`, `stations`, `lines`, `designs` | first line |
| `duplicate` | `label`, `a`, `b`, `agree_on`, `differ_on` | the same real thing entered twice: equal on `agree_on`, different on `differ_on` (a name written another way, a new code), connected to the same nodes |
| `lookalike` | `label`, `a`, `b`, `differ_on`, `why` | two different things that look alike: names sharing at least half their words, different on `differ_on` (tools of one kind and maker in another specification; parts of one kind in another size; one design's instruction at two stations) |
| `topic_group` | `group`, `topic`, `component`, `members` | standard instructions about the same thing (including duplicates) |
| `topic` | `id`, `topic`, `group` (standard only) | every instruction's topic |
| `design` | `design`, `name`, `stations`, `sides`, `locations`, `elements`, `nodes`, `tools`, `parts`, `standards` | a design, how many stations use it, and the catalogue ids it uses |
| `station` | `id`, `code`, `design`, `line`, `deviations`, `order`, `tools` | a station's design; its deviations (`{"type":"extra_element","element","location","instruction","tool","depends_on"}` or `{"type":"missing_tool","element","tool"}`); its work elements in an order that respects `DEPENDS_ON`; the tools it uses |
| `tool` | `id`, `name`, `designs`, `elements`, `stations`, `lines` | who shares a tool: the designs that use it and how many elements, stations and lines do |
| `fault` | `fault: "orphan"`, `id`, `label` / `fault: "parallel_edge"`, `type`, `from`, `to`, `edges` (edge ids) | planted faults, all of them |
| `summary` | `nodes`, `edges`, `questions`, `labels`, `types` | last line, with counts per label and edge type |

## The questions: `questions.jsonl`

Up to eight of each kind (fewer when the graph is too small to have them),
chosen from the seed.

| kind | example | answer |
|---|---|---|
| `lookup` | Which tools does station P01-S1-L1-ST010 use? | its tools |
| `multihop` | Which standard work instructions apply to model Elan pickup on line P01-S1-L1? | standards followed on the line with `APPLIES_TO` that model |
| `aggregate` | How many stations, P01-S1-L1-ST020 included, are built to the same design as station P01-S1-L1-ST020? | `count`; `ids` lists the first 200 such stations, `complete` says whether that is all |
| `temporal` | Which work instruction was in effect for work element ...-WE03 on 2023-05-14? | the revision whose `from`/`to` contain `at` |
| `similarity` | Which standard work instructions are about the same thing as SWI-00012 (...)? | the other members of its topic group |

Fields: `id`, `kind`, `text`, `query` (the words a search would use),
`anchors` (ids of the things named), `at` (temporal only), `ids` and `names`
(the expected answer, ascending by id), `count`, `complete`. A retrieval is
scored by recall and precision of `ids`; a model's answer by comparing with
`names` or `count`.

## Tests

`bench/tests/mfg.rs`, all on graphs of 300 to 30,000 nodes, in about a
second:

| property | test |
|---|---|
| same seed and size, same bytes (and a pinned checksum) | `the_same_seed_and_size_give_the_same_bytes` |
| another seed, another graph of the same shape | `another_seed_gives_another_graph_of_the_same_shape` |
| one parameter sets the size | `one_parameter_sets_the_size_from_hundreds_of_nodes_up` |
| imports cleanly, counts match, ids are the ids written | `the_graph_imports_cleanly_and_the_counts_match` |
| every id in the truth and questions exists | `every_id_in_the_truth_and_the_questions_exists_in_the_graph` |
| duplicates agree, look-alikes differ | `planted_duplicates_agree_and_lookalikes_really_differ` |
| stations of a design are identical but for their deviations | `stations_of_one_design_are_identical_except_for_their_recorded_deviations` |
| the dependency order is topological | `the_dependency_order_is_a_topological_order_of_each_station` |
| every answer follows from the graph | `every_kind_of_question_is_asked_and_its_answer_follows_from_the_graph` |
| topics read alike, groups more so | `instructions_of_one_topic_read_alike_and_of_two_topics_do_not` |
| tool sharing is what the graph shows | `tool_sharing_in_the_truth_is_what_the_graph_shows` |
| faults only when asked, all listed | `faults_are_planted_only_when_asked_for_and_all_of_them_are_listed` |

## The harness: `mfg-bench`

```
mfg-bench --data DIR [--tiers memory,file] [--budgets 250,1000,4000]
          [--only stats,retrieve,pagerank,communities,check,structure,templates,changes,vector,embed] [--dims 64,384,768]
          [--out FILE] [--label NAME] [--detail]
```

For each tier it imports `graph.jsonl` with the streaming importer, then runs
every measurement in `MEASURES`, appending JSON lines to
`bench/results/mfg.jsonl`. Each line has `bench`, `label`, `dataset`,
`seed`, `nodes_target`, `tier`, `measure`, then:

| measure | fields |
|---|---|
| `load` | `nodes`, `edges`, `jsonl_bytes`, `import_ms`, `checkpoint_ms`, `bytes` (`file_len`), `bytes_on_disk` (file tier), `rss_peak_mb` |
| `stats` | `stats`: the `STATS` rows as an object |
| `context.index` | `ms` to build the text index, its message |
| `retrieve` | per `mode` (`seeds`: the anchors; `query`: the words), `budget` and `kind` (and `all`): `questions`, mean `recall`, mean `precision` (expected ids among the cards that are not anchors; 0 when there are none), mean `tokens`, mean `shown` cards, `ms_p50`, `ms_max`. `--detail` adds a `retrieve.question` line per question |
| `pagerank`, `communities` | `ms`, the message |
| `check.indexes` | `ms` to create `INDEX ON :WorkElement(code)` and `:WorkInstruction(text)`, so the index checks have something to read |
| `check` | per `check` (each database check alone, `all` of them, `orphans`, `duplicates` (parallel edges), `duplicates:<label>` on the properties the truth says that label's duplicates agree on, `required` for `Station -HAS_SIDE->`): `ms`, `records`, `problems`, `faults`, `rss_before_mb`, `rss_added_mb` (peak resident during the call less resident before, the peak reset first); for data checks `planted`, `found`, `hit`, `exact`, and `lookalikes_reported`. Then `all, slices of 100000`: `ms`, `calls`, `rows` |

| `structure.colors` | `what: "colours per depth"`: `depths` as `[depth, colours over every node, colours among stations]` to depth 5; `what: "design recovery"` at depths 1 to 4: the colouring kept (`kept`), read back in slices (`read_ms`, `read_slices`) and scored (`stations`, `station_colours`, `designs`, `designs_whole`, `designs_alone`, `deviated`, `deviated_apart`, `exact`); `what: "stable"`: `depth: "stable"`, its depths and message. Each with `ms`, `rss_before_mb`, `rss_added_mb` |
| `structure.classes` | `by: "neighbours"` per catalogue label, on the properties its duplicates agree on: `classes`, `planted` / `found` / `hit` / `exact` (pairs, the truth's pairs closed under "duplicate of the same original"), `lookalikes`, `lookalikes_reported`, `sizes` (`[size, classes]`, singletons included); `by: "colors"` over the kept depth-4 colouring of stations: `sizes`. Each with `ms` and memory |
| `changes.write` | per `write` (`node set`: a property set on node `1 + i mod nodes`; `edge add` between pseudo-random nodes; `edge delete` of those edges), `journal` (installed or not), `round`: `writes`, `per_commit`, `per_s`, `log_bytes_per_write` (revision moved / writes): 100,000 writes (or the node count when smaller) committed every 1,000, then 10,000 committed one by one. Rounds alternate without and with the journal, twice |
| `changes.read` | after each round with the journal: `entries`, `bytes`, `bytes_per_entry` (from `changes.status`), `since_rows`, `since_calls`, `since_all_ms` (every entry since the install, by statement, 10,000 a call), `since_tail_rows` / `since_tail_ms` (the last commit), `changed_us` (`changes::changed` for 1,000 node ids), `changed_any_us` |
| `changes.cap` | at a cap of a fifth of the writes (at least 1,000), so the journal sweeps throughout: `writes`, `per_s`, `log_bytes_per_write` for node sets in 1,000-write transactions; then 10,000 single writes: `single_per_s`, `single_slowest_us`, `single_biggest_log_bytes`; `entries` held after, `floor_rose` |
| `vector.bytes` | per `dims`: the same vectors as a list property on 10,000 nodes (`list_log_per_vector`, `list_db_growth_per_vector`, `list_per_s`), and as a space over every node (`space_bytes_per_vector`, `space_bytes_per_dim` from `vector.spaces()`, `put_log_per_vector`, `put_db_growth_per_vector`) |
| `vector.put` | `vectors`, `per_call` (1,000, with a source hash each), `ms`, `per_s`, through statements |
| `vector.search` | per `candidates` (`all`, or `WorkInstruction`), after `vector.complete` has recorded the space complete (`establish_ms`): `scored`, `queries`, `ms_p50`, `ms_max`, `scored_per_s` (the statement as a caller asks it, `fresh: "report"`), `counts_ms_p50` (with `counts: true`), `require_ms_p50` (with `fresh: "require"`), `scan_ms_p50` / `scan_scored_per_s` (the Rust `vector::search` scan alone), `rss_before_mb`, `rss_added_mb`. (Lines labelled `g10-vector` predate currency: their `ms_p50` counted on every search.) |
| `vector.stale` | after a property set on 100 nodes: `search_after_change_ms` (one search, which must report the space undetermined), then `rows`, `calls` (slices of 1,000), `ms` for the whole list |
| `vector.drop` | `ms` |
| `embed.text` | the stand-in text vectors (`bench/src/embed.rs`) put as space `text`: `dims`, `vectors`, `ms`, `bytes` |
| `embed.run` | per `procedure` and `space`, a full run in one call (`mode`; `fastrp` also in slices of 100,000 records, with `same_as_one_call` and `scratch_peak_bytes`, the most its working directory held between two calls): `ms`, `calls`, `rss_before_mb`, `rss_added_mb`, `log_bytes` (revision moved: the log, and what a replica is sent), `db_bytes_before` / `db_bytes_after` (`Graph::file_len`, the file tier checkpointed before and after), `vectors`, `bytes` (from `vector.spaces()`). Lines labelled `g11-embed` are the first version, whose working state was in the keyspace |
| `embed.alike` | per `space` (`shape`: `fastrp` from node starts; `shape_l`: from label starts), stations' nearest stations (`sampled` of `stations`, at most 1,000): `p_at_k` and `r_at_k` for k of 1, 5, 10, 50 (same design), `r_precision`; beside it, depth-4 colours: `colour_precision`, `colour_recall`, `colour_alone` (stations alone in their colour) |
| `embed.found` | per `space` (`text`, `near`), `k` (10, 50) and question `kind` (and `all`): `questions`, mean `recall` and `precision` of the expected ids among the first k results that are not anchors |
| `embed.pool` | per `of` (`station`, `line`): `probes` (a local instruction's text under it), `pooled_hit_at_10` (its pooled vector among the first 10), `text_hit_at_10` (the node itself among the first 10 of its label in `text`), `pooled_same_design_at_1` (stations: the first is of its design) |
| `embed.update` | per `round` (`catalogue`, `local`), `procedure` and `space`: `mode`, `ms` against `full_ms`, `calls`, memory, `log_bytes`, `db_bytes_before` / `db_bytes_after`, `affected` (within reach), `recomputed`, `written`, `removed`, and to 150,000 nodes `exact` (byte for byte a full run's) |

| `structure.templates` | over `HAS_PLANT` ... `HAS_INSTRUCTION` outwards: `what: "design recovery"` (roots of `Station`): `templates`, `designs`, `designs_eligible` (two or more stations without a deviation), `designs_recovered` (exactly one template's instances), `deviated`, `deviated_in_design` (deviated stations among a design's template's instances: must be 0), `deviation_templates`, `exact`, `instances_ms`/`instances_calls` to list every instance; `what: "all shapes"` (every root): `templates`, `by_root` as `[label, templates, instances, largest]` |
| `structure.paths` | `what: "patterns"`: the first pattern (`top`, `top_hops`, `top_paths`, `top_maximal`); `what: "chains"`: chains in the first slice |
| `structure.plan` | `what: "whole graph"`, kept as `mfg`: `plain_*`, `compact_*`, `dictionary_*` (bytes and tokens), `saving_tokens`, `uses`, `templates_chosen`, `templates_nested`, `nested_standalone_uses`, `patterns_chosen`, `candidates`, `kept_stored_bytes`; `what: "one station"` / `"one line"` / `"300 scattered nodes"` (the first station without a deviation and its line, with everything below; ids from a fixed stream): `plain_*`, `alone_*` (planned with its dictionary inline), `kept_*` and `kept_uses` (written with the kept dictionary, not repeated), `ms_alone`, `ms_kept_min`, `ms_kept_median` (of five), `kept_rss_added_mb`, `ms_whole_graph_path` and `same_text_as_whole_graph_path` (`find: "graph"`) |
| `structure.expand` | every instance of the kept dictionary, expanded 1,000 roots a call and compared with the graph: `templates`, `instances`, `exact`, `all_exact`, `ms`, `calls`, memory, `list_ms`/`list_calls` |

A later slice adds a measurement by writing `fn(&mut Run) -> Result<(),
String>` and adding it to `MEASURES`: `Run` gives the loaded graph, the
tier, the questions, the budgets, `run(statement, params)` (timed) and
`emit(measure, fields)`.

## Baseline

Measured on the branch point of the derived-data work, release build, one
run each, on a shared machine (times are indicative; counts and recall are
exact and the same on both tiers).

| dataset | nodes | edges | JSONL | tier | import | `file_len` | on disk | peak RSS | `context.index` | `pagerank` | `communities` |
|---|---|---|---|---|---|---|---|---|---|---|---|
| n10000-s1 | 10,055 | 21,246 | 4.4 MB | memory | 0.3 s | 5.7 MB | – | 12 MB | 0.3 s | 11 ms | 16 ms, 1 found |
| n10000-s1 | 10,055 | 21,246 | 4.4 MB | file | 0.3 s | 6.4 MB | 9.2 MB | 25 MB | 0.4 s | 9 ms | 11 ms, 1 found |
| n100000-s1 | 103,004 | 246,260 | 49 MB | memory | 3.8 s | 65 MB | – | 76 MB | 4.2 s | 115 ms | 217 ms, 2 found |
| n100000-s1 | 103,004 | 246,260 | 49 MB | file | 3.5 s | 67 MB | 99 MB | 212 MB | 3.9 s | 123 ms | 203 ms, 2 found |
| n1000000-s1 | 1,023,660 | 2,435,930 | 494 MB | memory | 40.1 s | 647 MB | – | 658 MB | 39.2 s | 1146 ms | 9069 ms, 2 found |
| n1000000-s1 | 1,023,660 | 2,435,930 | 494 MB | file | 91.6 s | 659 MB | 701 MB | 2030 MB | 44.9 s | 4298 ms | 13490 ms, 2 found |

`context.retrieve`, recall / precision by question kind (identical on both tiers), mean tokens used and median time in memory:

| dataset | mode | budget | lookup | multihop | aggregate | temporal | similarity | all | tokens | p50 |
|---|---|---|---|---|---|---|---|---|---|---|
| n10000-s1 | seeds | 250 | 0.00 / 0.00 | 0.00 / 0.00 | 0.02 / 0.00 | 0.50 / 0.50 | 0.00 / 0.00 | 0.10 / 0.10 | 226 | 0.7 ms |
| n10000-s1 | seeds | 1000 | 0.00 / 0.00 | 0.00 / 0.00 | 0.02 / 0.00 | 1.00 / 0.09 | 0.04 / 0.01 | 0.21 / 0.02 | 962 | 1.2 ms |
| n10000-s1 | seeds | 4000 | 0.00 / 0.00 | 0.00 / 0.00 | 0.04 / 0.03 | 1.00 / 0.02 | 0.17 / 0.01 | 0.24 / 0.01 | 3927 | 2.3 ms |
| n10000-s1 | query | 250 | 0.00 / 0.00 | 0.00 / 0.00 | 0.02 / 0.00 | 0.00 / 0.00 | 0.20 / 0.62 | 0.04 / 0.12 | 230 | 2.3 ms |
| n10000-s1 | query | 1000 | 0.00 / 0.00 | 0.00 / 0.00 | 0.02 / 0.00 | 1.00 / 0.10 | 0.38 / 0.14 | 0.28 / 0.05 | 958 | 4.1 ms |
| n10000-s1 | query | 4000 | 0.27 / 0.02 | 0.00 / 0.00 | 0.03 / 0.00 | 1.00 / 0.02 | 0.56 / 0.05 | 0.37 / 0.02 | 3916 | 5.3 ms |
| n100000-s1 | seeds | 250 | 0.00 / 0.00 | 0.00 / 0.00 | 0.01 / 0.00 | 0.75 / 0.69 | 0.00 / 0.00 | 0.15 / 0.14 | 225 | 0.8 ms |
| n100000-s1 | seeds | 1000 | 0.00 / 0.00 | 0.00 / 0.00 | 0.01 / 0.00 | 1.00 / 0.10 | 0.05 / 0.03 | 0.21 / 0.03 | 961 | 1.8 ms |
| n100000-s1 | seeds | 4000 | 0.00 / 0.00 | 0.00 / 0.00 | 0.01 / 0.01 | 1.00 / 0.02 | 0.10 / 0.01 | 0.22 / 0.01 | 3922 | 5.1 ms |
| n100000-s1 | query | 250 | 0.00 / 0.00 | 0.00 / 0.00 | 0.01 / 0.00 | 0.00 / 0.00 | 0.21 / 0.75 | 0.04 / 0.15 | 229 | 12.1 ms |
| n100000-s1 | query | 1000 | 0.00 / 0.00 | 0.00 / 0.00 | 0.01 / 0.00 | 1.00 / 0.10 | 0.39 / 0.16 | 0.28 / 0.05 | 967 | 13.4 ms |
| n100000-s1 | query | 4000 | 0.11 / 0.02 | 0.00 / 0.00 | 0.01 / 0.00 | 1.00 / 0.02 | 0.44 / 0.03 | 0.31 / 0.01 | 3896 | 14.5 ms |
| n1000000-s1 | seeds | 250 | 0.00 / 0.00 | 0.00 / 0.00 | 0.00 / 0.00 | 0.62 / 0.62 | 0.00 / 0.00 | 0.12 / 0.12 | 216 | 0.4 ms |
| n1000000-s1 | seeds | 1000 | 0.00 / 0.00 | 0.00 / 0.00 | 0.00 / 0.00 | 1.00 / 0.10 | 0.00 / 0.00 | 0.20 / 0.02 | 817 | 0.5 ms |
| n1000000-s1 | seeds | 4000 | 0.00 / 0.00 | 0.00 / 0.00 | 0.00 / 0.00 | 1.00 / 0.03 | 0.00 / 0.00 | 0.20 / 0.01 | 2861 | 1.0 ms |
| n1000000-s1 | query | 250 | 0.00 / 0.00 | 0.00 / 0.00 | 0.00 / 0.00 | 0.00 / 0.00 | 0.04 / 0.12 | 0.01 / 0.03 | 222 | 41.7 ms |
| n1000000-s1 | query | 1000 | 0.00 / 0.00 | 0.00 / 0.00 | 0.00 / 0.00 | 0.88 / 0.09 | 0.07 / 0.02 | 0.19 / 0.02 | 810 | 34.3 ms |
| n1000000-s1 | query | 4000 | 0.00 / 0.00 | 0.00 / 0.00 | 0.00 / 0.00 | 0.88 / 0.02 | 0.07 / 0.01 | 0.19 / 0.01 | 2928 | 34.7 ms |

The generator itself: 0.03 s for 10k nodes, 0.4 s for 100k, 2.6 s for 1M
(about 400,000 nodes a second with their edges and truth), with a peak
resident size of 3 MB, 5 MB and 6 MB; a 10M-node run held under 10 MB
while it wrote (that run was stopped by the disk quota of the machine it ran
on after 1.9 GB of its ~5 GB, not by the generator).

What the baseline says, to be beaten:

- From the anchors, retrieval finds a temporal answer (one hop away) and
  almost nothing else. A station's tools are four hops down, beyond the
  default depth of 3, so `lookup` recall is 0 at every budget; a line's
  standard instructions are five hops away (`multihop` 0); the stations of
  the same design are not connected to each other at all (`aggregate`
  near 0). This is the gap `structure` (templates, classes) is meant to
  close.
- From the words, text search finds look-alike instructions
  (`similarity` 0.2-0.56 at 10k-100k) but drowns at 1M (0.04-0.07), where
  every topic has tens of thousands of instructions sharing its vocabulary.
  This is the gap vectors and their comparison are meant to measure.
- Label propagation (`communities`) finds 1-2 communities: the shared
  catalogue joins everything, so it says nothing about lines or designs.
- Precision is low everywhere because the budget fills with cards near the
  anchor that are not the answer; the question set is what a compact form
  (G16) has to do better on.

## Integrity: `check.run`

Measured on the `--faults` graphs (`n<size>-s1-faults`), after
`context.index`, release build, one run each on a shared machine
(`mfg-bench --only retrieve,check --budgets 1000`; lines labelled
`g6-check` in `bench/results/mfg.jsonl`). Times in ms, memory tier / file
tier; records and findings are the same on both.

| dataset | `endpoints` | `adjacency` | `membership` | `counters` | `indexes` | `derived` | all six | records | in slices of 100k |
|---|---|---|---|---|---|---|---|---|---|
| n10000-s1-faults | 12 / 21 | 34 / 54 | 28 / 44 | 7 / 9 | 16 / 26 | 286 / 463 | 467 / 567 | 450,618 | 409 / 572, 5 calls |
| n100000-s1-faults | 168 / 176 | 461 / 495 | 447 / 349 | 93 / 64 | 263 / 207 | 3,467 / 3,649 | 5,315 / 4,876 | 4,963,690 | 4,758 / 5,015, 50 calls |
| n1000000-s1-faults | 1,958 / 3,016 | 5,721 / 9,346 | 4,150 / 6,007 | 931 / 812 | 3,039 / 2,949 | 41,461 / 43,219 | 55,827 / 61,463 | 49,330,886 | 50,671 / 69,720, 494 calls |

The database checks find no fault at any size, as they should: the planted
faults are facts about the data. They add no measurable resident memory
(`rss_added_mb` 0 at every size: a few batches of records). `derived`, the
text index compared with what a rebuild would write (21.3M postings at 1M
nodes), is three quarters of the time and costs about what
`CALL context.index()` costs (36-42 s at 1M).

The data checks, against the truth:

| dataset | `orphans` ms | planted / found | `duplicates` ms | parallel edges planted / found | `Tool` pairs | `Part` pairs | `WorkInstruction` pairs | `required` ms |
|---|---|---|---|---|---|---|---|---|
| n10000-s1-faults | 6 / 5 | 9 / 9 | 29 / 33 | 30 / 30 | 3 / 3, 0 look-alikes | 3 / 3, 0 look-alikes | 5 of 5 among 4,000 | 0 |
| n100000-s1-faults | 56 / 58 | 74 / 74 | 248 / 226 | 249 / 249 | 8 / 8, 0 look-alikes | 9 / 9, 0 look-alikes | 3 of 14 in the first 9,751 (row cap) | 2 |
| n1000000-s1-faults | 835 / 787 | 720 / 720 | 2,611 / 2,345 | 2,277 / 2,277 | 11 / 11, 0 look-alikes | 13 / 13, 0 look-alikes | 0 of 18 in the first 7,723 (row cap) | 27 |

What it says:

- `orphans` and the parallel-edge half of `duplicates` find exactly the
  planted faults at every size, nothing more.
- Node duplicates of `Tool` (on `kind, maker, model, spec`) and `Part` (on
  `part_number, material, size`) are exactly the planted pairs, and no
  look-alike (another specification, another size) is among them. The
  duplicates timings include the parallel-edge half, which always runs.
- `WorkInstruction` on `text, revision, scope` cannot be told apart this
  way: every station of a design carries the same local instruction text,
  so thousands of pairs agree, the planted standard duplicates among them,
  and a single call stops at the 10,000-row cap (continue with `after:`).
  The truth calls those pairs look-alikes; deciding between them takes more
  than equal properties, which is why `check` reports candidates and merges
  nothing (D1). This sort is also the only check that holds memory worth
  measuring: 12-13 MB at 100k and 114-123 MB at 1M, inside its external
  sort's budget of half of `algorithm_memory()` (128 MB at the default
  `work_mem`).
- Slicing costs little: 494 calls of 100,000 records at 1M nodes take
  about what one call takes in memory, and 13% more on the file tier.

## Structure: which nodes are the same shape

Measured on the graphs without faults (`n<size>-s1`), release build, one
run each on a shared machine (`mfg-bench --only structure`; lines
labelled `g7-structure`). Times in ms, memory tier / file tier; every count
is the same on both tiers.

Colours follow the hierarchy and the catalogue outwards
(`HAS_PLANT` ... `HAS_ELEMENT`, `HAS_INSTRUCTION`, `USES_TOOL`, `CONSUMES`,
`FOLLOWS`, `DEPENDS_ON`, `dir: "out"`), with no properties: a station is
seen only through what is under it and what that uses. Distinct colours by
depth, over every node / among the stations:

| dataset | nodes | stations | designs | 0 | 1 | 2 | 3 | 4 | 5 | stable |
|---|---|---|---|---|---|---|---|---|---|---|
| n10000-s1 | 10,055 | 328 | 6 | 14 / 1 | 82 / 2 | 196 / 5 | 259 / 14 | 289 / 34 | 293 / 38 | at depth 5 |
| n100000-s1 | 103,004 | 2,949 | 17 | 14 / 1 | 129 / 2 | 726 / 8 | 1,301 / 47 | 1,532 / 149 | 1,617 / 203 | at depth 9 |
| n1000000-s1 | 1,023,660 | 28,795 | 24 | 14 / 1 | 144 / 2 | 1,844 / 8 | 6,057 / 77 | 7,498 / 364 | 7,989 / 698 | at depth 9 |

**Design recovery.** A design is recovered when its stations without a
recorded deviation share one colour (*whole*) that no station of another
design has (*alone*); a deviation is set apart when the station's colour is
not its design's. Designs whole / alone, deviations apart:

| dataset | depth 1 | depth 2 | depth 3 | depth 4 |
|---|---|---|---|---|
| n10000-s1 | 6 / 0, 0 of 39 | 6 / 4, 0 of 39 | 6 / 6, 17 of 39 | **6 / 6, 39 of 39** |
| n100000-s1 | 17 / 0, 0 of 350 | 17 / 3, 0 of 350 | 17 / 12, 183 of 350 | **17 / 17, 350 of 350** |
| n1000000-s1 | 24 / 0, 0 of 3,600 | 24 / 1, 0 of 3,600 | 24 / 18, 1,782 of 3,600 | **24 / 24, 3,600 of 3,600** |

Depth 4 is the depth this needs and the one to use: station, side,
location, work element, and then what the element uses. Depth 3 sees an
extra work element (the 1,782 at 1M) but not a missing tool, which is four
hops down; below 3 the designs are not yet told apart. Depth 4 recovers
every design and sets apart every deviation at all three sizes, on both
tiers (`station_colours_recover_the_designs_and_set_apart_every_deviation`
in `bench/tests/mfg_structure.rs` asserts it, and that depths 1 to 3 do
not). Deviating stations often share a colour among themselves (the same
tool missing from the same element), which is right: they are built alike.
On the `--faults` graphs a station whose `USES_TOOL` edge was written twice
also leaves its design's colour, since edges are counted with their
multiplicity; it is structurally different, and the truth lists it as a
fault, not as a deviation.

Classes of stations by the kept depth-4 colouring, largest first (1M):
6,720, 3,297, 2,285, 1,618, 1,355, ... down to deviating stations alone:
the designs, each with its deviations split off.

**Time and memory** of a colouring (the call, not the load), memory /
file, and the resident memory it added:

| dataset | depth 4, kept | to depth 5 | stable | added (depth 4) | read back in slices of 10,000 |
|---|---|---|---|---|---|
| n10000-s1 | 22 / 32 | 28 / 27 | 33 / 37 | 0 / 0 MB | 1 slice, under 1 ms |
| n100000-s1 | 290 / 291 | 353 / 413 | 712 / 692 | 4 / 5 MB | 1 slice, under 1 ms |
| n1000000-s1 | 3,977 / 3,518 | 5,398 / 4,228 | 9,452 / 7,769 | 48 / 58 MB | 3 slices, 7 / 8 ms |

About a microsecond per node per round. The memory is the per-node state
(41 bytes a node: 42 MB at 1M) and the sort that counts colours, inside
half and a quarter of `algorithm_memory()` (128 and 64 MB at the default
`work_mem`); past them they spill (tested in `tests/structure.rs`).

**Duplicates by neighbours.** `structure.classes(by: "neighbours")` over
each catalogue label, on the properties its planted duplicates agree on
(`Tool`: `kind, maker, model, spec`; `Part`: `part_number, material,
size`; `WorkInstruction`: `text, revision, scope`), with the edges that say
what an entry hangs off: `SUPPLIED_BY` out for tools; `SUPPLIED_BY`,
`APPLIES_TO` out for parts; `APPLIES_TO`, `ISSUED_BY`, `HAS_INSTRUCTION`
both ways for instructions. Pairs planted / found, look-alikes reported:

| dataset | `Tool` | `Part` | `WorkInstruction` | `WorkInstruction` ms | added |
|---|---|---|---|---|---|
| n10000-s1 | 3 / 3, 0 of 5 | 3 / 3, 0 of 3 | 5 / 5, 0 of 63 | 10 / 10 | 0 MB |
| n100000-s1 | 8 / 8, 0 of 12 | 12 / 12, 0 of 9 | 14 / 14, 0 of 248 | 121 / 120 | 0 MB |
| n1000000-s1 | 11 / 11, 0 of 17 | 13 / 13, 0 of 8 | 18 / 18, 0 of 389 | 1,712 / 1,603 | 24 / 48 MB |

Precision and recall are 1 at every size for all three labels (the 12 at
100k include a part entered four times: one class of 4, six pairs).
`Tool` and `Part` take under a millisecond. Where `check`'s `duplicates`
finds the planted instruction pairs among thousands of look-alikes (the
same design element's instruction at every station of the design, equal on
every property), the neighbours tell them apart: a local instruction
belongs to its own work element through `HAS_INSTRUCTION`, and a planted
duplicate of a standard instruction hangs off the same models and the same
enterprise as its original. At 1M the 454,546 instructions fall into 18
classes of two and 454,510 alone. A class is a candidate, as `check`'s are:
two stations of one design are two stations, and a duplicate pair is for a
person or a rule to decide on; nothing is merged.

## Templates: a repeated shape said once

Measured on the graphs without faults (`n<size>-s1`), release build, one
run each on a shared machine (`mfg-bench --only templates`; lines labelled
`g8-templates`). The hierarchy is `HAS_PLANT` ... `HAS_INSTRUCTION`,
outwards; tools, parts, standards and dependencies are references and
internal edges of the shapes. Every count, byte and token below is the same
on both tiers; times are memory / file, in ms unless marked.

**Designs.** Templates of stations, against the truth:

| dataset | stations | designs | recovered | deviated | deviated in a design's template | other station templates |
|---|---|---|---|---|---|---|
| n10000-s1 | 328 | 6 | **6 of 6** | 39 | 0 | 2 |
| n100000-s1 | 2,949 | 17 | **17 of 17** | 350 | 0 | 37 |
| n1000000-s1 | 28,795 | 24 | **24 of 24** | 3,600 | 0 | 292 |

Every design is a template whose instances are exactly its stations
without a recorded deviation, and no deviating station is an instance of
its design's template. The other station templates are stations that
deviate the same way (the same tool missing from the same element), which
are alike and say so exactly.

**Smaller shapes.** With every node a possible root: 51 templates at 10k
(9 of sides, 9 of locations, 25 of work elements with their instructions,
8 of stations), 219 at 100k, 878 at 1M. The plan nests them in station
definitions (`.k=Tm`) and uses them on their own for the parts of
deviating stations they fit: 31 of the 41 chosen templates at 10k are
nested in others (107 uses on their own), 94 of 149 at 100k (764), 151 of
467 at 1M (15,800).

**The long path.** The first pattern at every size is the whole hierarchy,
`(:Enterprise) -HAS_PLANT-> (:Plant) -HAS_SHOP-> (:Shop) -HAS_LINE-> (:Line)
-HAS_STATION-> (:Station) -HAS_SIDE-> (:Side) -HAS_LOCATION->
(:WorkLocation) -HAS_ELEMENT-> (:WorkElement) -HAS_INSTRUCTION->
(:WorkInstruction)`, 8 hops, followed by 4,075 / 45,272 / 454,308 paths:
one per local instruction. Chains (`-HAS_ELEMENT-> (:WorkElement)
-HAS_INSTRUCTION->` from a location through an element with one
instruction, or a station with one side) are chosen only where writing them
as one hop pays: 1, 4 and 6 patterns.

**Bytes and tokens**, plain against planned:

| dataset | part | plain | planned, dictionary inline | with the kept dictionary | dictionary |
|---|---|---|---|---|---|
| n10000-s1 | whole graph (10,055 nodes) | 2.59 MB, 950,841 tokens | 514 KB, 218,539 (23%) | | 50.2 KB, 18,296 |
| n10000-s1 | one station (40 nodes) | 10,514 B, 3,734 | not shorter: plain | 905 B, 441 (12%) | |
| n10000-s1 | one line (345 nodes) | 90,056 B, 31,947 | 21,113 tokens (66%) | 13,896 B, 5,919 (19%) | |
| n100000-s1 | whole graph (103,004) | 28.8 MB, 10,395,457 | 4.70 MB, 2,042,312 (20%) | | 311 KB, 113,304 |
| n100000-s1 | one station (18) | 4,893 B, 1,770 | plain | 480 B, 223 (13%) | |
| n100000-s1 | one line (361) | 100,826 B, 35,821 | 20,999 tokens (59%) | 13,318 B, 5,827 (16%) | |
| n1000000-s1 | whole graph (1,023,660) | 291 MB, 103,283,695 | 42.0 MB, 18,305,853 (18%) | | 1.67 MB, 610,908 |
| n1000000-s1 | one station (8) | 1,889 B, 683 | plain | 263 B, 109 (16%) | |
| n1000000-s1 | one line (447) | 126,292 B, 45,525 | 31,439 tokens (69%) | 10,310 B, 5,034 (11%) | |

(After the review fixes the legend is longer, so dictionaries grew by
0.4 KB; "planned, dictionary inline" for a line is in tokens. Percentages
are of the plain tokens; "one station" is the first station
without a deviation, a different design at each size.) The whole graph
written with templates takes a fifth of the tokens, measured by writing
both. A single station planned alone is not shorter: a dictionary for one
instance costs more than it saves, so nothing is chosen. With the kept
dictionary given to the model once, a station is one use line and a line a
tenth to a fifth of its plain text: that is the case `context`'s compact
form (G16) is for.

**Expansion.** Every instance of the kept dictionary (2,149 / 18,903 /
192,865 instances of 41 / 149 / 467 templates, nested ones included)
expanded and compared with the graph, node, edge and value: **all exact**,
at every size, on both tiers.

**Time and memory** of the calls (the graph already loaded), memory /
file, and the resident memory added in memory:

| dataset | station templates | all shapes | patterns | plan, whole graph | one station planned alone (ms) / with the kept dictionary (ms) | expand, every instance | list every instance (calls) |
|---|---|---|---|---|---|---|---|
| n10000-s1 | 196 / 204 | 408 / 519 | 30 / 19 | 544 / 546, +1 MB | 364 / 2.6 | 286 / 361, 41 calls | 581 / 570 (2) |
| n100000-s1 | 2,632 / 2,096 | 5,175 / 5,508 | 232 / 237 | 6,489 / 6,652, +12 MB | 5,042 / 2.2 | 4,337 / 3,899, 149 calls | 7,788 / 7,277 (2) |
| n1000000-s1 | 23.6 / 24.2 s | 50.4 / 48.5 s | 2.5 / 2.6 s | 80 / 79 s, +115 MB | 48 s / 2.0 ms | 49 / 45 s, 570 calls | 121 / 114 s (3) |

At the default cap of 1,000,000 (`tests/review_g5_cap.rs`), the write
that raises the floor now takes under a millisecond and logs 276 bytes
(it was 133 ms and 1.7 MB); no write logs more than one state record and
64 deletes beside its own. Reading is unchanged: `since` over the whole
journal 37-98 ms at 300,000-400,000 entries, for the last commit 9-19 ms,
`changed` for 1,000 ids 0.2-0.7 ms, `changed_any` with nothing changed
3-5 ms (it reads every entry of the kind; knowing the newest position
held would answer it at once, but keeping that exact means a write per
change, which is what this slice took out).

Since G19 the journal keeps that newest position after all, not as a
write of its own but as one more key in the record each change already
writes (`!new`, the position of the newest entry), so `changed_since`,
and with it whether a kept colouring or dictionary is fresh, is one
lookup however long the journal is (a slice of `structure.read` at 1M
nodes: 0.2 ms with 300,000 entries as with none, where it was 8 ms;
`docs/DERIVED.md`, "What a caller acts on is data"). Its price: each
record the journal logs is 22 bytes larger (a journaled property set
logs 78 bytes instead of 56); the stored journal is one 21-byte record
larger in all and unchanged per entry. The review measured journaled
property sets about 3.5 % slower (20,000 autocommit sets in memory,
pinned, 955-973 ms against 927-933, the control flat), with a
byte-by-byte digest of every logged record then included; that digest is
gone (the open transaction's state is now named from the checksums the
log computes anyway), and what is left is the 22 bytes. Measured again
after that, interleaved with base and a control on a loaded machine
(`tests/review_g19_bench.rs`, `journal`), head was within the noise of
base (median of four rounds 1,215 ms against 1,325, the control 1,382).

## Vectors: `vector`

`mfg-bench --only vector`, release build, one run each on a shared, busy
machine (load 5-7 on 8 cores); lines labelled `g10-vector` in
`bench/results/mfg.jsonl`. Seeded synthetic vectors (uniform in [-1, 1)),
one per node, cosine, with the change journal installed; the 1M memory
tier was run at 64 and 384 dimensions only (768 would hold 3.2 GB of
vectors in memory beside the graph on a machine with about 11 GB free).

**Bytes.** A vector costs 4 bytes a dimension and 48 beside (two records,
keys with their namespace), plus its hash (16 bytes in the run): 5.00
bytes a dimension at 64, 4.17 at 384, 4.08 at 768. The same vectors as a
list property log 9.2-9.9 bytes a dimension (631, 3,524 and 6,987 bytes a
vector against the space's 325, 1,605 and 3,141), the same at every size.
The memory tier's pages grow 386, 1,739 and 3,381 bytes a vector for the
space against 1,140, 4,370 and 16,384 for the list property. (Growth of a
file is not a per-vector figure: freed pages are reused, so it reads 0 at
some sizes.)

**Put**, through statements, 1,000 vectors a call: 28-40k vectors a second
at 64 dimensions, 5-8k at 384, 2.5-3.6k at 768, at every size and on both
tiers. The time goes into passing 1,000 lists of floats through a
statement; the store itself is one extension record a call.

**Search**, top 10, every vector scored, as first built (label
`g10-vector`): every search counted the space's stale, missing and
unknown vectors (one metadata read and one journal lookup a vector, plus
the label's members). `ms` is the statement, `scan` the Rust
`vector::search` alone. Superseded by "Search after currency" below.

| dataset | tier | dims | ms p50 | scan ms p50 | scored/s (statement) | scored/s (scan) | `WorkInstruction` only, ms p50 |
|---|---|---|---|---|---|---|---|
| n10000-s1 | memory | 64 | 10 | 1.8 | 1.0M | 5.6M | 11 |
| n10000-s1 | memory | 384 | 12 | 5.6 | 0.8M | 1.8M | 15 |
| n10000-s1 | memory | 768 | 16 | 9.5 | 0.6M | 1.1M | 19 |
| n100000-s1 | memory | 64 | 136 | 20 | 0.8M | 5.3M | 102 |
| n100000-s1 | memory | 384 | 179 | 83 | 0.6M | 1.2M | 139 |
| n100000-s1 | memory | 768 | 187 | 97 | 0.6M | 1.1M | 202 |
| n100000-s1 | file | 64 | 112 | 18 | 0.9M | 5.7M | 82 |
| n100000-s1 | file | 384 | 178 | 82 | 0.6M | 1.3M | 127 |
| n100000-s1 | file | 768 | 166 | 100 | 0.6M | 1.0M | 207 |
| n1000000-s1 | memory | 64 | 744 | 111 | 1.4M | 9.2M | 828 |
| n1000000-s1 | memory | 384 | 1,457 | 552 | 0.7M | 1.9M | 1,078 |
| n1000000-s1 | file | 64 | 693 | 114 | 1.5M | 9.0M | 807 |
| n1000000-s1 | file | 384 | 2,452 | 1,803 | 0.4M | 0.6M | 2,983 |
| n1000000-s1 | file | 768 | 4,216 | 3,300 | 0.2M | 0.3M | 3,614 |

(The 10k file tier is in the results file and agrees with the memory tier.)
Resident memory did not grow during any search (`rss_added_mb` 0 at every
size): the heap holds ten candidates and the scan a page at a time. At 1M
vectors of 768 dimensions on the file tier the process stayed at 1.2 GB
resident while the space held 3.2 GB.

What this says: the scan runs at about 1-2 million 384-dimension vectors a
second from memory and 0.6 million from a file larger than its cache, so
exact search answers in about 0.1 s at 100k vectors and 0.5-3.3 s at a
million. Counting staleness is the larger cost at low dimensions (0.6 s of
0.74 s at 1M x 64): it reads every vector's metadata and journal entry. A
label restriction reads candidates one by one through the label index,
which is slower per vector than the scan, so it pays only when the label
is a small part of the space. Whether an approximate index is needed
(G17) depends on the sizes that matter; at a million vectors, exact search
is seconds, not milliseconds.

**Staleness after a small change** (100 nodes' properties set): `stale`
lists exactly those 100, in 1 call at 10k, 2 at 100k and 15 at 1M (it
looks at at most 100,000 records a call): 15-20 ms at 10k, 120-210 ms at
100k, 1.2-1.7 s for the whole list at 1M. Dropping a space of 1M vectors
takes 1-2 s in memory and 34 s on the file tier at 384-768 dimensions.

**Search after currency** (label `g10-vector-current`). A search no longer
counts: it reports whether the space is current from the record a count
left (`yes` here, after one `counts: true` search) and, when something was
written since, from the journal's entries since then. Run back to back in
one process, so the columns compare under the same load: the search as a
caller asks it (`report`), the scan alone, the search with `counts: true`
(what every search paid before), and `fresh: "require"` on a current
space. `before` is the first version's statement, from its own run (above).
All in ms, p50 of 20 queries (5 at 1M), every vector a candidate.

| dataset | tier | dims | before | report | scan | report / scan | `counts: true` | `require` | after a change |
|---|---|---|---|---|---|---|---|---|---|
| n10000-s1 | memory | 64 | 10.3 | 1.0 | 0.9 | 1.11 | 5.9 | 1.0 | 1.3 |
| n10000-s1 | memory | 384 | 11.9 | 5.1 | 5.0 | 1.02 | 10.6 | 5.1 | 5.3 |
| n10000-s1 | memory | 768 | 16.0 | 9.2 | 8.9 | 1.03 | 14.8 | 9.2 | 10.2 |
| n10000-s1 | file | 64 | 10.2 | 0.9 | 0.9 | 1.00 | 5.8 | 1.0 | 1.6 |
| n10000-s1 | file | 384 | 18.7 | 5.1 | 5.0 | 1.02 | 10.6 | 5.2 | 5.6 |
| n10000-s1 | file | 768 | 25.6 | 9.4 | 9.2 | 1.02 | 15.0 | 9.5 | 9.9 |
| n100000-s1 | memory | 64 | 136.0 | 11.1 | 10.9 | 1.02 | 65.2 | 11.1 | 11.5 |
| n100000-s1 | memory | 384 | 178.5 | 50.9 | 50.6 | 1.01 | 105.6 | 50.7 | 50.9 |
| n100000-s1 | memory | 768 | 187.1 | 95.0 | 97.2 | 0.98 | 154.1 | 95.5 | 98.8 |
| n100000-s1 | file | 64 | 111.7 | 14.0 | 14.0 | 1.00 | 95.3 | 14.2 | 11.9 |
| n100000-s1 | file | 384 | 178.1 | 54.2 | 54.7 | 0.99 | 117.5 | 54.5 | 54.8 |
| n100000-s1 | file | 768 | 166.3 | 95.1 | 95.1 | 1.00 | 154.3 | 95.3 | 101.2 |
| n1000000-s1 | memory | 64 | 743.9 | 108.6 | 108.5 | 1.00 | 671.9 | 107.6 | 110.5 |
| n1000000-s1 | memory | 384 | 1456.5 | 533.9 | 529.4 | 1.01 | 1229.4 | 543.7 | 506.0 |
| n1000000-s1 | file | 64 | 692.9 | 111.5 | 111.6 | 1.00 | 684.2 | 111.3 | 112.8 |
| n1000000-s1 | file | 384 | 2452.0 | 1584.0 | 1574.7 | 1.01 | 2262.3 | 1567.0 | 1570.9 |
| n1000000-s1 | file | 768 | 4215.7 | 3159.0 | 3156.6 | 1.00 | 3850.1 | 3155.1 | 3151.7 |

Restricted to `WorkInstruction` (454,546 of 1,023,660 at 1M), report
against scan: 1.6 / 1.5 ms at 10k x 64, 41 / 41 ms at 100k x 384, 424 /
424 ms at 1M x 384 in memory, 2,822 / 2,770 at 1M x 768 from a file; the
widest gap measured was 34 / 31 ms (100k, file, 64 dims), within a tenth.
"After a change" is one search after properties were set on 100 nodes
with vectors. In this run it walked the journal's entries since the
record until the first changed vector, which cost nothing visible here
but grows with the journal (the review measured 57 ms for a 10-vector
space beside 200,000 entries). Since the review a search never reads the
journal: once anything is written after the record it reports
`undetermined` at a constant cost, and the scan and every other column
are unchanged (re-measured at 100k in memory: 10.5, 50.3 and 90.5 ms
scans at 64, 384 and 768 dimensions, with the search within 1% of them). Counting once (`establish_ms`, the
same as `counts: true`) costs what one search used to cost, and is paid
again only after the space changes. Resident memory did not grow during
any search at any size. (The `before` column comes from a run some hours
earlier under a different load; the scan itself was 0.55 s then and 0.53 s
now at 1M x 384 in memory, 1.80 s and 1.57 s from a file.)
Finding templates is a whole-graph computation, about 50 µs a node at 1M
with every node a root: the forest (56 bytes a node), then a walk of every
root whose forest shape repeats, twice more for each group's members, with
their plain and compact text priced. A plan adds nesting, the chains and
writing both texts in full (291 MB and 42 MB at 1M, counted, not kept). A
plan of a few nodes without a kept dictionary costs what finding templates
costs; with one, it reads only the selection (below). Expansion reads only
the shape under each root (about 0.25 ms an instance). The whole-graph
plan times are from three runs on a shared machine (78-87 s, 109-131 s and
79-80 s at 1M; the last after the review fixes).
The memory is the per-node state and the sorts, inside half and a quarter
of `algorithm_memory()`, spilling past them
(`forest_state_spills_past_its_budget_with_the_same_hashes`,
`state_spills_past_the_memory_budget_and_nothing_changes`).

**A selection written with the kept dictionary** (`plan(dictionary:
"mfg", nodes: [...], text: "compact")`), the call an agent waits on: it
reads the selection, the owners above it, the dictionary's shape index and
the definitions the selection can use, never the rest of the graph. Best
and median of five calls in ms, memory / file; "same" is whether the text
equals, byte for byte, what the whole-graph path (`find: "graph"`, its time
in the last column, memory tier) writes for the same selection:

| dataset | selection | nodes | plain tokens | kept tokens | uses | ms | same | whole-graph path |
|---|---|---|---|---|---|---|---|---|
| n10000-s1 | one station | 40 | 3,734 | 441 | 1 | 2.6 / 2.6 | yes | 282 ms |
| n10000-s1 | one line | 345 | 31,947 | 5,919 | 17 | 17 / 17 | yes | 278 ms |
| n10000-s1 | 300 scattered nodes | 300 | 27,975 | 27,809 | 1 | 6.9 / 7.5 | yes | 289 ms |
| n100000-s1 | one station | 18 | 1,770 | 223 | 1 | 2.2 / 2.3 | yes | 3.4 s |
| n100000-s1 | one line | 361 | 35,821 | 5,827 | 17 | 23 / 26 | yes | 3.4 s |
| n100000-s1 | 300 scattered nodes | 300 | 30,636 | 30,636 | 0 | 13 / 12 | yes | 3.5 s |
| n1000000-s1 | one station | 8 | 683 | 109 | 1 | 2.0 / 2.1 | yes | 35.8 s |
| n1000000-s1 | one line | 447 | 45,525 | 5,034 | 13 | 47 / 42 | yes | 35.8 s |
| n1000000-s1 | 300 scattered nodes | 300 | 29,946 | 29,946 | 0 | 15 / 19 | yes | 36.4 s |

The time follows the selection (about 0.05 ms a selected node in memory,
up to 0.2 ms on the file tier for the pages of a line not yet read), not
the graph: a station takes 2-3 ms at 10k and at 1M. No memory is added
that the resident size shows. Scattered nodes are mostly not whole
instances (a node without the rest of its shape is written plainly), so
their text is the plain text. Nothing about which node is in which
instance is kept: it is worked out from the selection each call and every
use is matched in full, so a node changed since the dictionary was made is
written as it is now. What the dictionary keeps for this is an index of
root shapes and ids, about 50 bytes a template (24 KB of the 7.0 MB that
the kept dictionary `mfg` takes at 1M, all its records counted:
`stored_bytes`; 214 KB at 10k, 1.37 MB at 100k, 7.1 MB at 1M).

**Read back from the text alone.** The compact text of the whole graph,
by id and by identity (`["code", "number"]`, which names every node there
uniquely), decoded with the decoder written from the documented notation
(`tests/structure_notation.rs`), is exactly the graph at 10k, 100k and 1M
(1,023,660 nodes and 2,435,930 edges; the 1M check is run on demand with
`GLIDER_NOTATION_SIZES=n1000000-s1`, 267 s).

## Context: scope, weighted and vector seeds, identity (G15)

`mfg-bench --only context` (label `g15-context`), memory and file tier at
10k and 100k, memory at 1M; every recall below is identical on both tiers.
The measure tags every node with `_plant` (its plant's code down the
hierarchy and, for a work order, through its line; `all` for the shared
catalogue), a key that is never shown or indexed, so today's call reads the
graph it read in the baseline (and its numbers are the baseline's). A
**supplied text space** `text` holds one vector per `WorkInstruction`:
TF-IDF over the words of its title and text, hashed into 128 dimensions
with a sign, cosine; a lexical stand-in, computed by the harness, for the
vectors a text model would supply (no model runs here, and a real one may
do better or worse). Modes: `seeds` (the question's anchors) and `query`
(its words), as today; `+ scope` (`scope_key: "_plant", scope_values:
[the anchors' plant, "all"]`, plant P01 for an anchor in the catalogue);
`+ vector` (`vector_space: "text"`, `vector_of:` an instruction anchor,
otherwise `vector:` the words' vector, 5 nearest); `+ both`. Recall is
expected ids among the cards; in brackets, under a scope, recall of the
expected ids the scope lets be seen (an aggregate's stations of one design
lie in every plant). 40 questions, 8 of each kind.

All kinds:

| dataset | budget | seeds | + scope | + vector | + both | query | + scope | + vector | + both |
|---|---|---|---|---|---|---|---|---|---|
| n10000-s1 | 250 | 0.10 | 0.10 (0.12) | 0.17 | 0.17 (0.19) | 0.04 | 0.05 (0.07) | 0.04 | 0.05 (0.07) |
| n10000-s1 | 1000 | 0.21 | 0.21 (0.23) | 0.38 | 0.38 (0.41) | 0.28 | 0.31 (0.33) | 0.32 | 0.35 (0.37) |
| n10000-s1 | 4000 | 0.24 | 0.35 (0.39) | 0.40 | 0.47 (0.52) | 0.37 | 0.43 (0.46) | 0.39 | 0.44 (0.47) |
| n100000-s1 | 250 | 0.15 | 0.15 (0.19) | 0.21 | 0.21 (0.26) | 0.04 | 0.04 (0.07) | 0.03 | 0.04 (0.07) |
| n100000-s1 | 1000 | 0.21 | 0.21 (0.26) | 0.35 | 0.36 (0.42) | 0.28 | 0.27 (0.32) | 0.29 | 0.29 (0.34) |
| n100000-s1 | 4000 | 0.22 | 0.22 (0.30) | 0.35 | 0.36 (0.45) | 0.31 | 0.31 (0.36) | 0.33 | 0.34 (0.39) |
| n1000000-s1 | 250 | 0.12 | 0.12 (0.17) | 0.14 | 0.15 (0.20) | 0.01 | 0.02 (0.04) | 0.01 | 0.02 (0.04) |
| n1000000-s1 | 1000 | 0.20 | 0.20 (0.26) | 0.25 | 0.33 (0.42) | 0.19 | 0.24 (0.30) | 0.20 | 0.27 (0.34) |
| n1000000-s1 | 4000 | 0.20 | 0.21 (0.29) | 0.25 | 0.33 (0.43) | 0.19 | 0.29 (0.37) | 0.20 | 0.32 (0.40) |

Similarity ("which instructions are about the same thing as this one"):
**eight questions** (29 expected instructions in all at 10k), so each
moves a figure by about an eighth. Their answers are the members of a
topic group: paraphrases sharing the anchor's object words ("Seal spare
wheel well joints", "Caulk spare wheel well seams"), and the space was
built from the same words. The figures therefore show that vector seeds
reach what word search misses when the space is good for the question,
not how good a real text model's space will be; the reviewer, with a
space and a scoring of their own, found 0.03 to 0.86 at 1,000 tokens.

| dataset | budget | seeds | + scope | + vector | + both | query | + scope | + vector | + both |
|---|---|---|---|---|---|---|---|---|---|
| n10000-s1 | 250 | 0.00 | 0.00 (0.00) | 0.31 | 0.31 (0.31) | 0.20 | 0.22 (0.22) | 0.20 | 0.22 (0.22) |
| n10000-s1 | 1000 | 0.04 | 0.04 (0.04) | 0.90 | 0.90 (0.90) | 0.38 | 0.40 (0.40) | 0.60 | 0.60 (0.60) |
| n10000-s1 | 4000 | 0.17 | 0.33 (0.33) | 0.94 | 0.94 (0.94) | 0.56 | 0.62 (0.62) | 0.64 | 0.68 (0.68) |
| n100000-s1 | 250 | 0.00 | 0.00 (0.00) | 0.31 | 0.31 (0.31) | 0.21 | 0.21 (0.21) | 0.15 | 0.21 (0.21) |
| n100000-s1 | 1000 | 0.05 | 0.05 (0.05) | 0.76 | 0.79 (0.79) | 0.39 | 0.33 (0.33) | 0.47 | 0.45 (0.45) |
| n100000-s1 | 4000 | 0.10 | 0.10 (0.10) | 0.76 | 0.79 (0.79) | 0.44 | 0.33 (0.33) | 0.52 | 0.45 (0.45) |
| n1000000-s1 | 250 | 0.00 | 0.00 (0.00) | 0.08 | 0.12 (0.12) | 0.04 | 0.10 (0.10) | 0.04 | 0.10 (0.10) |
| n1000000-s1 | 1000 | 0.00 | 0.00 (0.00) | 0.23 | 0.65 (0.65) | 0.07 | 0.18 (0.18) | 0.15 | 0.32 (0.32) |
| n1000000-s1 | 4000 | 0.00 | 0.07 (0.07) | 0.23 | 0.65 (0.65) | 0.07 | 0.18 (0.18) | 0.15 | 0.32 (0.32) |

Lookup (a station's tools, four hops down):

| dataset | budget | seeds | + scope | + vector | + both | query | + scope | + vector | + both |
|---|---|---|---|---|---|---|---|---|---|
| n10000-s1 | 250 | 0.00 | 0.00 (0.00) | 0.00 | 0.00 (0.00) | 0.00 | 0.00 (0.00) | 0.00 | 0.00 (0.00) |
| n10000-s1 | 1000 | 0.00 | 0.00 (0.00) | 0.00 | 0.00 (0.00) | 0.00 | 0.12 (0.12) | 0.00 | 0.12 (0.12) |
| n10000-s1 | 4000 | 0.00 | 0.00 (0.00) | 0.00 | 0.00 (0.00) | 0.27 | 0.38 (0.38) | 0.27 | 0.38 (0.38) |
| n100000-s1 | 250 | 0.00 | 0.00 (0.00) | 0.00 | 0.00 (0.00) | 0.00 | 0.00 (0.00) | 0.00 | 0.00 (0.00) |
| n100000-s1 | 1000 | 0.00 | 0.00 (0.00) | 0.00 | 0.00 (0.00) | 0.00 | 0.00 (0.00) | 0.00 | 0.00 (0.00) |
| n100000-s1 | 4000 | 0.00 | 0.00 (0.00) | 0.00 | 0.00 (0.00) | 0.11 | 0.21 (0.21) | 0.11 | 0.21 (0.21) |
| n1000000-s1 | 250 | 0.00 | 0.00 (0.00) | 0.00 | 0.00 (0.00) | 0.00 | 0.00 (0.00) | 0.00 | 0.00 (0.00) |
| n1000000-s1 | 1000 | 0.00 | 0.00 (0.00) | 0.00 | 0.00 (0.00) | 0.00 | 0.01 (0.01) | 0.00 | 0.01 (0.01) |
| n1000000-s1 | 4000 | 0.00 | 0.00 (0.00) | 0.00 | 0.00 (0.00) | 0.00 | 0.28 (0.28) | 0.00 | 0.28 (0.28) |

Temporal as today in every mode (the scope lifts the words' 0.88 to 1.00 at
1M); multihop 0 everywhere except
0.38 / 0.12 with a scope at 10k and 4,000 tokens; aggregate as today
(0.00-0.04), the scope's bracket showing that most of the answer is in
other plants.

What the numbers say:

- **Vector seeds help where the question is about likeness, on eight
  questions and a lexical space** (above): similarity
  from the anchor goes from 0.04 / 0.05 / 0.00 (10k / 100k / 1M at 1,000
  tokens) to 0.90 / 0.76 / 0.23, and from the words 0.38 / 0.39 / 0.07 to
  0.60 / 0.47 / 0.15. They do nothing for lookup, multihop, aggregate and
  temporal questions, whose answers are reached by structure, not by
  likeness of text (and whose words rarely carry an instruction's
  vocabulary).
- **A scope helps where other plants fill the budget**: at 1M,
  similarity from the anchor with vector seeds goes from 0.23 to 0.65 with
  the scope (the nearest local instructions of other plants no longer take
  the places among the nearest), lookup from the words at 4,000 tokens from
  0.00 to 0.28, all kinds from the words 0.19 to 0.29. Where today's answer
  already sat inside one plant it changes nothing (seeds at 250-1,000
  tokens). It is not always better: from the words at 100k, similarity
  falls from 0.39 to 0.33, since the search's statistics are now those of
  one plant and the catalogue, and it ranks other instructions first.
- **Both** give the best "all kinds" numbers at 1M (0.33 from the anchors,
  0.32 from the words at 4,000 tokens, against 0.20 and 0.19 today), and
  the multihop and aggregate gaps stay where they were: they are the
  compact form's and structure's to close (G16).

Cost of a call, ms p50 over the 40 questions (one run, pinned to one core
of a machine loaded at 15-30; indicative):

| dataset | budget | seeds | + scope | + vector | + both | query | + scope | + vector | + both |
|---|---|---|---|---|---|---|---|---|---|
| n10000-s1 | 250 | 0.8 | 3.9 | 1.5 | 3.4 | 3.1 | 13.7 | 3.2 | 15.5 |
| n10000-s1 | 1000 | 1.7 | 4.1 | 2.2 | 4.2 | 5.2 | 17.5 | 5.5 | 18.6 |
| n10000-s1 | 4000 | 3.3 | 6.4 | 3.7 | 10.8 | 8.1 | 17.6 | 9.9 | 18.2 |
| n100000-s1 | 250 | 1.1 | 41.2 | 3.9 | 16.4 | 27.1 | 374.6 | 29.4 | 345.9 |
| n100000-s1 | 1000 | 2.7 | 17.2 | 4.6 | 43.6 | 49.7 | 166.6 | 33.3 | 276.9 |
| n100000-s1 | 4000 | 5.7 | 32.9 | 45.4 | 85.2 | 50.4 | 300.4 | 52.0 | 460.2 |
| n1000000-s1 | 250 | 0.6 | 47.6 | 0.7 | 110.0 | 50.1 | 777.1 | 77.8 | 892.3 |
| n1000000-s1 | 1000 | 0.9 | 50.3 | 1.2 | 89.6 | 48.2 | 930.7 | 155.5 | 1266.2 |
| n1000000-s1 | 4000 | 2.0 | 180.6 | 2.2 | 252.7 | 49.8 | 1137.8 | 83.5 | 1224.5 |

A scope costs a node read per adjacency entry the walk looks at, and a hub
whose neighbours are mostly hidden is read until `max_fanout` visible ones
are found or its list ends (a catalogue tool at 1M). With the text index it
costs a pass over the scope's nodes for the statistics (every node, since
this scope is by value only: 0.8-1.1 s at 1M, 0.2-0.4 s at 100k, against
50 ms). A scope that names labels reads only their members; keeping the
statistics of a scope between calls is not built. Vector seeds cost the
exact scan of the space (454,546 vectors of 128 dimensions at 1M: 0.1-0.3 s
for a question that searches).

**Today's call, base against head** (`ctx-cost`: the same binary built
from the branch point and from this slice; every question, both forms,
three budgets, a sweep of 240 calls, five or seven sweeps a process, the
builds alternated base, head, head, base; pinned with `taskset -c 6`;
minimum sweep in ms). Every run of both builds gave the same digest of all
answers. The machine was loaded at 12-30, and the control (base against
itself in adjacent runs) moved up to 40%, so no difference below that is
claimed:

| dataset | form | base, min of each run | head, min of each run |
|---|---|---|---|
| 10k | both | 1219, 871, 1110, 1021, 1856, 1108 | 897, 1150, 991, 2325, 1051, 880 |
| 100k | both (first head build) | 2520, 2442, 2372, 2022, 1842, 1824 | 3317, 2494, 2106, 2238, 2038, 2116 |
| 100k | query only | 2224, 2198, 2097, 1990, 1724, 1661 | 1748, 2039, 2724, 1695, 1785, 1612 |
| 100k | seeds only (first head build) | 430, 564, 480, 500, 461, 516 | 746, 506, 700, 679, 595, 819 |
| 100k | seeds only (head) | 686, 834, 497, 530, 541, 630, 740, 506 | 598, 811, 485, 491, 609, 579, 739, 594 |
| 1M | both (first head build) | 7302, 6768 | 3966, 5628 |

The first head build checked "may this neighbour be seen" on every
adjacency entry even without a scope, and the seeds-only sweep, which is
almost all walk, came out about a third slower (medians 490 against 690)
while adjacent runs of one build differed by up to 17%; the unscoped walk is now the branch
point's code again (`Walk::adj`), and the same comparison gives medians of
585 and 595. The text search without a scope is the branch point's code
too.
## Embeddings: `embed`

`mfg-bench --only embed`, release build, one run each on a shared, busy
machine (other builds and benchmarks ran beside it; times are
indicative, every count and score is the same on both tiers); lines
labelled `g11-scratch` in `bench/results/mfg.jsonl` (`g11-embed`: the
first version, below under "What a run costs the database"). The change
journal is installed first.

**With no budget, the budgets cost nothing.** The same full `fastrp`
(64 dimensions, three iterations, a 100k-node, 500k-edge graph in
memory) with the budget wiring and without it (the slice just before
it), one CPU pinned, alternating without / with / without again as a
control, six rounds, ms: without 12003 11990 13495 13076 13274 14495
(median 13175), with 11798 12314 13005 13136 13586 14821 (13070), control
11783 12912 13297 13784 13180 13148 (13164). The difference (-0.8%) is
inside the control's (-0.1%) spread.

**The stand-in text vectors.** No text model is used anywhere: the
harness gives every node a hashed bag of words over its text properties
(`bench/src/embed.rs`: lowercased words, codes as each of their prefixes
at a `-`, (1 + ln tf) idf weights over 2^20 hashed buckets, 128
dimensions, unit length), and every question the same of its `query`.
It is a stand-in, measured as such, and weaker than the engine's own
text search (below). Making them for every node and putting them takes
0.2 s at 10k, 1.3-2.2 s at 100k, 13-26 s at 1M.

**Full runs**, one call each, in ms, memory / file. `fastrp`: 64
dimensions, four iterations over the design edge types (the hierarchy and
what work elements use) outwards, from node starts (`shape`) and from
label starts (`shape_l`); `propagate` (`near`): the text vectors over
every edge type both ways, two hops, weights 1, 0.5, 0.25; `pool`: the
text vectors of a station's subtree (`HAS_SIDE` ... `HAS_INSTRUCTION`,
radius 4) and of a line's (radius 5); `edges` (`uses`): from `shape`,
over `USES_TOOL` and `CONSUMES`.

| dataset | `fastrp` node | `fastrp` labels | `propagate` | `pool` stations | `pool` lines | `edges` |
|---|---|---|---|---|---|---|
| n10000-s1 | 92 / 112 | 90 / 94 | 111 / 115 | 16 / 17 | 16 / 16 | 38 / 41 |
| n100000-s1 | 1,325 / 1,298 | 1,201 / 1,429 | 2,313 / 3,295 | 191 / 208 | 182 / 219 | 552 / 780 |
| n1000000-s1 | 15,919 / 57,199 | 15,427 / 30,095 | 32,967 / 65,358 | 2,796 / 5,073 | 2,446 / 2,963 | 7,669 / 15,838 |

About 15 µs a node for `fastrp` at four layers in memory (the first
version, with its state in the keyspace: 22 µs), 32 µs for `propagate`
at two layers of 128 dimensions; the file tier at 1M is two to four
times slower, its page cache contending with the run's scratch files.
`fastrp` in slices of 100,000 records gave the same bytes as one call at
every size (`same_as_one_call`), in 1, 5 and 41 calls, at about the time
of one call (17.5 s against 15.9 s at 1M in memory, 41 s against 57 s on
the file tier).

**What a run costs the database.** A run's working state is scratch
beside the database (`<db>-tmp/embed/`, or the system temp directory for
a graph in memory): not logged, not replicated, not checkpointed and not
moving the revision. So a full run costs the database what putting its
vectors costs, and the log and the replication stream carry the vectors
once. Before and after a full `fastrp` run (`shape`, 64 dimensions; the
file tier checkpointed before and after, so its log is folded in; the
memory and file tiers agree to within a page), and the first version for
comparison:

| dataset | vectors (`bytes`) | log = replication stream | database grew | scratch at its largest | first version: log |
|---|---|---|---|---|---|
| n10000-s1 | 3.06 MB | 3.11 MB | 6.19 MB | (one call) | 20.6 MB |
| n100000-s1 | 31.3 MB | 31.8 MB | 63.2 MB | 105.6 MB | 210.8 MB |
| n1000000-s1 | 311.2 MB | 316.4 MB | 628.0 MB | 1,048 MB | 2,094.7 MB |

The log is 1.02 times the vectors' bytes as the vector extension counts
them (`bytes` of `vector.spaces()`: the floats, both records' keys with
their namespace, and the metadata) at every size and for every procedure,
and 1.21 times the raw floats alone (64 dimensions: 256 bytes a vector,
for 304 counted and 309 logged); the counted bytes are the honest
comparison, since they are what the space holds (`propagate` 578 MB for 573 MB of vectors at 1M, `edges` 268
MB for 263 MB, the pools 1.01). The database grows about twice the
vectors' bytes, which is what putting the same vectors with `vector.put`
in one transaction costs as well
(`a_full_run_costs_the_database_what_putting_its_vectors_costs` in
`tests/embed.rs` holds a run to within 5% of that; the vector slice's
386 bytes a 64-dimension vector were measured with a commit every 1,000
vectors). The scratch, about four rows a node (two iterates and two
weighted sums of 64 floats: 1 GB at 1M), lives beside the database
while the run lasts and is removed when it ends; in memory a run adds
what its page cache holds (at most half of `algorithm_memory()`) and the
batch of vectors it puts (0.6-1.1 GB resident added at 1M, against 2.0
GB for the first version). The first version kept the scratch in the
keyspace: a run logged about 6.7 times its vectors, sent them to replicas,
and over the whole measurement at 1M the database file grew from 0.66
GB to 8.3 GB; the same measurement now ends at 5.3 GB, all of it the
vectors the spaces hold (2.4 GB of them, at twice their bytes in pages).

**Rerun after the independent review** (label `g11-fix2`, every size and
tier, the code with tombstones, the busy mark and the unfinished-run
record, and the harness following the cursor through the end row). Every
count and score above reproduced exactly (stations alike, questions,
pools, nodes within reach, and every update compared at 10k and 100k on
both tiers was a full run's bytes); a full run's log grew by the
`p<space>` and `r<space>` records, about 70 bytes a run (316,394,587
bytes at 1M for `fastrp`); times moved within the machine's noise (a
full `fastrp` at 1M: 18.4 s in memory, 36.1 s from a file). **Memory at
1M nodes against `algorithm_memory()` (256 MiB):** a full `fastrp` run in
memory added 694 MB of resident memory at its peak, of which 628 MB is
the memory database's own pages for the 1,023,660 vectors it now holds
(the same growth as putting them, above); what the run itself holds is
its scratch page cache, at most half of `algorithm_memory()` (128 MiB),
and a batch of 1,000 vectors being put. `propagate` (128 dimensions)
added 1,072 MB while the database grew 1,118 MB for its vectors. On the file tier
the process's resident size did not grow measurably during any run.

**Built alike: stations' nearest stations.** For every station (at most
1,000 sampled), its nearest stations under `fastrp`, scored by whether
they share its design; beside it, depth-4 colours (`structure`), the
exact class.

| dataset | space | p@1 | p@10 | p@50 | R-precision | colours: precision / recall |
|---|---|---|---|---|---|---|
| n10000-s1 | node starts | 0.756 | 0.652 | 0.527 | 0.491 | 1.000 / 0.777 |
| n10000-s1 | label starts | 1.000 | 0.982 | 0.853 | 0.961 | |
| n100000-s1 | node starts | 0.592 | 0.539 | 0.478 | 0.343 | 1.000 / 0.782 |
| n100000-s1 | label starts | 0.997 | 0.990 | 0.979 | 0.959 | |
| n1000000-s1 | node starts | 0.600 | 0.555 | 0.508 | 0.304 | 1.000 / 0.765 |
| n1000000-s1 | label starts | 1.000 | 0.999 | 0.991 | 0.946 | |

(R-precision: the share of a station's design among its first as many
neighbours as the design has other stations, at most 10,000.)

What this says. FastRP as published, from a random start per node, is a
proximity embedding: a station lies near the stations it shares tools
and parts with, which is only partly its design (p@1 0.6 at 100k and
1M); it does not find stations built alike. Its p@1 also depends on how
ties are broken: at 10k, 80 of the 328 stations have their first place
tied exactly with a station of another design (vectors equal to the bit),
and `vector.search` breaks ties to the lower id, so another order would
give another figure; label starts have no such ties. From label starts the
vectors depend on structure alone and rank a station's design first at
every size (p@10 0.98-1.00, R-precision 0.95-0.96). Colours are exact,
never wrong (precision 1), but a deviation (one station in eight) puts a
station in a colour of its own or its deviation's, so a colour holds 77%
of a design; the vectors keep deviating stations near their design and
can be ranked, and in exchange 4-5% of the first neighbours are of
another design. So: colours to say "these are the same", label-start
vectors to say "these are nearly the same", node-start vectors not for
this.

**Found by its surroundings: the questions.** Recall / precision of the
expected ids among the first 10 results that are not anchors, every
question kind together, and `similarity` alone (the other kinds score 0
or nearly 0 for both spaces at every size; `near` at k = 50 found one
temporal answer at 10k), beside text search (`context.retrieve` from the
words, budget 1,000, from the baseline above):

| dataset | `text` all | `near` all | `text` similarity | `near` similarity | text search all |
|---|---|---|---|---|---|
| n10000-s1 | 0.099 / 0.037 | 0.094 / 0.033 | 0.496 / 0.188 | 0.471 / 0.163 | 0.28 / 0.05 |
| n100000-s1 | 0.037 / 0.015 | 0.006 / 0.003 | 0.185 / 0.075 | 0.031 / 0.013 | 0.28 / 0.05 |
| n1000000-s1 | 0.000 / 0.000 | 0.000 / 0.000 | 0.000 / 0.000 | 0.000 / 0.000 | 0.19 / 0.02 |

Propagation does not help these questions, and hurts from 100k on: over
every edge type, two hops from an instruction reach the catalogue's
shared tools and standards, whose vectors average thousands of
instructions, so every vector drifts towards the same few directions.
The questions' answers are tools of a station (four hops below the code
asked about), standards on a line, stations of a design, an instruction
in effect on a date: none of them is near the words asked in any space
built here. The stand-in itself is weaker than text search and falls to
nothing at 1M, where 454,546 instructions share sixteen vocabularies in
128 hashed dimensions. A real text model would change the first and
third columns, not the reach problem.

**Pooled vectors found by what is under them.** For a hundred stations
(and lines), the text of one local instruction under it is the question:
is the station's pooled vector (its subtree's mean) among the first 10
pooled vectors, and is the station itself among the first 10 stations of
`text`?

| dataset | stations: pooled hit@10 | stations: text hit@10 | pooled first is of the design | lines: pooled hit@10 | lines: text hit@10 |
|---|---|---|---|---|---|
| n10000-s1 | 44 of 110 | 3 | 66 | 24 of 33 | 6 |
| n100000-s1 | 21 of 102 | 0 | 50 | 36 of 144 | 2 |
| n1000000-s1 | 6 of 101 | 0 | 43 | 5 of 103 | 1 |

This asks with the very text of an instruction that is itself in the
pool, so it is an upper bound: it shows that a pooled vector carries what
is under it, not that a question worded differently would find it.
Pooling is what lets such a question reach the station at all: its own text (a name and a code) is never found. The
station itself is found less often as the graph grows because the
instruction's text is the same at every station of its design (6 of 101
at 1M), but the first pooled vector is of a station of the right design
43-66% of the time.

**Bringing spaces up to date.** Two rounds after the full runs:
`catalogue`, 100 instruction texts (standard ones among them) and 100
`USES_TOOL` edges; `local`, 100 local instruction texts and 100
`DEPENDS_ON` edges between work elements. The changed instructions' text
vectors are put again, then each space is brought up to date. Nodes
within reach, ms, against the full run's ms (memory tier; the file tier
is in the results file and in proportion):

| dataset | round | `fastrp` | `propagate` | `pool` stations | `pool` lines | `edges` |
|---|---|---|---|---|---|---|
| n10000-s1 | catalogue | 5,381: 82 / 92 | 8,901: 115 / 111 | 931: 12 / 16 | 932: 15 / 16 | 4,159: 20 / 38 |
| n10000-s1 | local | 1,134: 42 / 92 | 4,241: 85 / 111 | 843: 8 / 16 | 843: 14 / 16 | 760: 5 / 38 |
| n100000-s1 | catalogue | 48,803: 1,019 / 1,325 | 76,347: 2,301 / 2,313 | 1,092: 23 / 191 | 1,149: 89 / 182 | 29,269: 157 / 552 |
| n100000-s1 | local | 1,815: 142 / 1,325 | 34,365: 1,766 / 2,313 | 1,143: 23 / 191 | 1,162: 70 / 182 | 1,073: 13 / 552 |
| n1000000-s1 | catalogue | 425,029: 14,316 / 15,919 | 680,945: 34,798 / 32,967 | 1,096: 125 / 2,796 | 1,191: 190 / 2,446 | 222,391: 2,295 / 7,669 |
| n1000000-s1 | local | 1,736: 273 / 15,919 | 311,075: 27,674 / 32,967 | 1,140: 127 / 2,796 | 1,187: 222 / 2,446 | 1,124: 116 / 7,669 |

At 10k and 100k on both tiers every update was compared with a full run
into another space: byte for byte the same, every time (`exact`).

What this says. An update costs what lies within reach of the change,
and on this graph that is either very little or most of it. Changes
away from the catalogue cost in proportion: `fastrp` after 200 local
changes recomputes 1,736 nodes in 273 ms at 1M against 15.9 s for a
full run (1.7%), `edges` 116 ms against 7.7 s, pools a twentieth of a
full run. An update logs the vectors it rewrites and nothing else (270 KB
for `fastrp` after the local round at 1M).
A change at the catalogue reaches everything that uses it: 100 new
`USES_TOOL` edges put 425,029 nodes within four hops at 1M, and the
update costs a full run. Most of that is caution: under `dir: "out"` an
edge into a tool changes only its source's vector (881 vectors changed
of the 425,029 recomputed), but the journal keeps no removed edge's ends,
so both ends of every changed edge count. `propagate` over every edge
type both ways reaches the catalogue in two hops even from a local
instruction (311,075 nodes at 1M), so for it the update is never much
cheaper than a full run here. `edges` after the catalogue round
recomputes 222,391 edge vectors because the update of `shape` rewrote
every tool the journal named (so that `shape` can be recorded complete),
which `edges` must take as changed source vectors.

Where a procedure does not help, plainly: node-start `fastrp` for
finding stations built alike; `propagate` over every edge type for any
question here; any of these spaces for the lookup, multihop, aggregate
and temporal questions; and an update after a change at a hub.

**Known limits, recorded, not fixed here.**

- After changes at a hub (100 edges to shared tools) the nodes within
  reach are most of the graph and an update costs a full run, although
  only 881 vectors actually changed. Two remedies are follow-ups: the
  journal keeping a removed edge's ends (so reach can follow the
  direction a procedure follows), and recomputing a hop only where the
  hop before actually changed.
- `embed.propagate` is unproven. Blending text vectors with their
  neighbours' did not help with the stand-in text vector and hurt at
  larger sizes, and the stand-in is itself weaker than text search. That
  question is to be settled with real text embeddings by the
  application's benchmark.

## Quotient, communities, PPR and Steiner trees (G9)

`mfg-bench --only quotient,louvain,relate`, memory tier, seed 1, one run
each on a shared and loaded machine (timings are indications, not
comparisons). At 1M nodes the run needs `TMPDIR` on a disk with room: a
memory graph's sorts spill to the system temporary directory.

**The quotient by station design** (`by: "colors"`, the design colouring:
`types:` the hierarchy and catalogue, `dir: "out"`, `labels: ["Station"]`,
depth 4; kept as `designs`, then `quotient(colors: "designs", store:)`):

| nodes | classes | edge rows | station classes | designs recovered exactly | members / edges add up | in the call | keep | read kept | text tokens | plain tokens | compact tokens |
|---|---|---|---|---|---|---|---|---|---|---|---|
| 10,055 | 47 | 87 | 34 | 6 of 6 | yes / yes | 82 ms | 48 ms | 0 ms | 3,495 | 950,841 | 218,539 |
| 103,004 | 162 | 317 | 149 | 17 of 17 | yes / yes | 0.83 s | 0.61 s | 0 ms | 11,921 | 10,395,457 | 2,042,312 |
| 1,023,660 | 377 | 747 | 364 | 24 of 24 | yes / yes | 9.7 s | 6.4 s | 3 ms | 26,540 | 103,283,695 | 18,305,853 |

"Recovered exactly": for every design, its stations without a deviation
all have one colour, the class of that colour has exactly that many
members (the truth's count), and no deviating station is in it; the
deviating stations (3,600 of 28,795 at 1M) are in classes of their own,
which is why there are more station classes than designs. The quotient's
text is 0.03% of the plain text at 1M and 0.15% of the compact one: the
picture "24 designs and these deviations, and how many of everything
hangs off each", never the graph. `plan(quotient: "plant")` (80 s at 1M,
most of it the plan itself) does not choose it at the default lambda, and
does at `lambda: 0`; it leaves out 1,023,660 nodes, 5,203,619 property
values and 2,435,930 edges, stated only as counts. Expanding the largest
station class (6,720 members) takes 89 ms and its `HAS_SIDE` edge row
(13,440 edges, two slices) 136 ms at 1M, reading the Station nodes only.

**`louvain` against the hierarchy** (the whole graph, undirected):

| nodes | levels (communities, modularity) | top: groups, NMI with lines / shops, purity lines / shops | level 1: groups, NMI, purity | `CALL louvain` | `CALL communities` |
|---|---|---|---|---|---|
| 10,055 | 2,994 0.380; 745 0.628; 144 0.721; 124 0.723 | 124, 0.48 / 0.38, 0.50 / 0.57 | 2,994, 0.60 / 0.46, 0.991 / 0.993 | 14 ms | 9 ms |
| 103,004 | 37,110 0.277; 5,433 0.597; 891 0.720; 402 0.739 | 402, 0.31 / 0.25, 0.16 / 0.18 | 37,110, 0.70 / 0.61, 1.000 / 1.000 | 0.49 s | 0.12 s |
| 1,023,660 | 363,507 0.283; 70,163 0.563; 20,519 0.679; 3,792 0.715; 3,386 0.715 | 3,386, 0.30 / 0.24, 0.14 / 0.14 | 363,507, 0.76 / 0.70, 0.999 / 0.999 | 27.6 s (5.5 s outside a statement) | 9.4 s (2.1 s) |

Scored over the nodes under a line (stations and below, 977,432 at 1M):
NMI is the normalised mutual information of the communities and the
lines (1 the same partition, 0 independent); purity the share of nodes
whose community's most common line is theirs. What the numbers say: the
first level's communities lie inside lines almost without exception
(purity 0.999) but are far smaller (a station's work elements and their
instructions); the top level joins pieces of different lines and shops,
because the catalogue edges (tools, parts and instructions shared by
every station of a design) tie stations of one design together across
lines more strongly than the hierarchy ties a line, so its communities
are closer to "designs" than to lines (purity 0.14). Modularity rises
from 0.28 to 0.72. Label propagation finds 1 or 2 communities on this
graph: everything collapses through the shared catalogue, so it recovers
nothing (NMI 0.00). `CALL louvain` costs 4 to 5 times the algorithm alone
at 1M because the call holds its state inside the memory budget and
spills; `communities` pays the same.

**Stability.** The same graph twice: nothing moves, for either. After 1%
of the edges are moved to random ends (24,359 at 1M, in a transaction
rolled back after): louvain's top level has NMI 0.79 / 0.63 / 0.55 with
the partition before (10k / 100k / 1M), and 27% / 33% / 38% of the nodes
are outside the community their new community mostly came from. So a
small change moves a third of the partition: louvain is deterministic, not
stable, as `docs/DERIVED.md` says. (Label propagation's 1-2 communities
barely move, NMI 0.00.)

**`ppr` and `steiner`.** `ppr` from 3 stations (585 nodes reached at
10k), weighted, or 1 station at depth 6 (3,248 reached): 0 to 2 ms at
every size, the local push touching only what it reaches. `steiner`
between 2 stations: 16 ms / 0.20 s / 4.5 s (a tree of 4 to 6 edges); 7
stations of different lines and 2 tools: 12 ms / 0.25 s / 6.4 s (29 to
32 edges, none unreached). Mehlhorn's construction grows its regions over
the whole component and reads every edge once for the joins, so it is a
whole-graph computation: linear in the graph, not in the tree.

**No cost without a budget** (`LOUVAIN=1 AA=1 taskset -c 5 algobench 50000
300000 15`: `algo::louvain` with no budget set, so its counting compiles
away, against `bare_louvain`, the same algorithm with no count at all,
interleaved run by run, fastest of 15, five rounds in a row; control: the
bare copy against itself):

| round | engine against bare | control |
|---|---|---|
| 1 | -3.7% | -1.5% |
| 2 | -4.1% | -22.7% |
| 3 | +3.3% | -6.5% |
| 4 | -10.2% | +1.4% |
| 5 | -3.4% | +0.8% |

The control was flat (within 1.5%) in rounds 1, 4 and 5, and there the
engine was 3.4 to 10.2% faster than the copy: no cost of counting shows.
(Before, without `identity:`, level 0 still read rank arrays the copy did
not; it now takes positions as ranks.)
