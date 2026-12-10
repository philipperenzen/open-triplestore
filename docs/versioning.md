# Dataset Versioning & Sharing

> **Scope.** This page covers **dataset/artifact versioning** — the lifecycle of the RDF *data* you store (draft → staged → published → deprecated). For **code-release** versioning — how the Open Triplestore software itself is versioned, branched, and released — see [Release Process](release-process.md). The two are deliberately separate and should not be conflated.

Datasets can be snapshotted into immutable versions, organised on branches, and shared with people who do not have an account. Versions follow the same **draft → staged → published** lifecycle as the registries, plus **deprecate** and **restore**.

## Version lifecycle

1. **Snapshot** — Create a version from the dataset's current graphs. The version is frozen and independently queryable: a *checkpoint* copies the live data into dedicated snapshot graphs; with the [change log](#change-log) on, later versions are *deltas* that record the change since a checkpoint instead of copying (see [Delta versions](#delta-versions)).
2. **Stage** — Mark a draft as *staged* for review before it goes live.
3. **Publish** — Mark a version *published*. The published version is what saved-query APIs serve by default.
4. **Deprecate / Restore** — Retire an old version, or restore a deprecated one if you need to roll back.

Each version records who created it, an optional note, and its source-graph mapping. Download any version's data (content-negotiated, defaulting to TriG) at `/api/datasets/{id}/versions/{version}/data`.

### What a reader gets of a version record

Reading a dataset does not include its private graphs, and that covers their
names. `GET /api/datasets/{id}/versions` and `…/versions/{version}` return the
whole record only to a caller who may write the dataset (its writers and
administrators). Any other caller — a viewer, a signed-in account or an
anonymous caller on a public dataset — gets the record of the graphs they may
read:

| Field | For a caller who may not write the dataset |
|---|---|
| `source_map`, `snapshot_graphs` | Without the graphs whose source graph is withheld (flagged private now, or detached from the dataset while private; see [Private graphs in versions](#private-graphs-in-versions)), and without a snapshot the map does not tie to a source graph. |
| `quad_count`, `content_hash` | The totals of the graphs that remain: what `…/versions/{version}/data` returns to that caller. Left out when one of those graphs has no figure of its own. |
| `change_count` | Left out. It counts a delta's changes across all its graphs. |

Nothing else changes, and a version that covers no private graph is returned
as it is. Private is the graph's flag now, not when the version was cut:
flagging a graph private hides it in every version that already holds it, and
a graph detached while private stays hidden. The version's data, its diffs and
the [patch log](#patch-logs) follow the same rule, and a branch's `ahead` /
`behind` count only the graphs the caller may read.

## Delta versions

Without the change log every version is a full physical copy of the graphs
it covers, so a dataset re-imported N times kept N copies. With the
[change log](#change-log) on (`OTS_CHANGE_CAPTURE_ENABLED=on`), the first version of
a dataset is a **checkpoint** — a copy, as before — and the versions after it
are **deltas**: a base checkpoint, a range of the change log and a content
hash. A delta copies nothing when it is cut; it reads exactly like the
checkpoint it replaces.

| | Checkpoint | Delta |
|---|---|---|
| Cut | copies the covered graphs into the version's snapshot graphs | records `base_version` and `patch_range` (`epoch`, `from_seq`, `to_seq`) |
| Read | as it is | built on first read into the same snapshot-graph IRIs a checkpoint has, then served like one |
| `kind` in the API | `checkpoint` | `delta` |

**When a cut is a delta.** The change log is recording, the version is not
Published (a published version is always physical, so it is in every
backup), you did not ask for `"checkpoint": true`, none of the graphs is
registered to another dataset too, and an *anchored* checkpoint of the
dataset covers the graphs with an intact chain of change rows from it to now.
A checkpoint is *anchored* when no write touched its graphs while it was being
copied, which pins its content to one sequence number of the log. Otherwise
the cut is a checkpoint, and the response says why in `checkpoint_reason` —
for example `change capture is off`, or `sequence 412 changed <…> by more
quads than a row carries`. To keep chains short, a cut is also a checkpoint
once `OTS_CHECKPOINT_EVERY` (100) deltas chain from the same base, or when
the changes since the base exceed `OTS_CHECKPOINT_FRACTION` (0.25) of its
size (and more than 1 000 quads).

**Backups.** A backup holds the change log beside the store and the identity
database, so an unpublished delta survives one: after a restore it reads as
it did, built forward from its base. The restored log goes on in a new
epoch, so nothing from before the restore is built backward from the live
graphs, restored by inverse, or used as the base of a new delta — a
dataset's first version cut after a restore is a checkpoint. A backup made
before 0.8.1 holds no change log; its unpublished deltas answer `410` once
restored, unless the data directory's own log still holds their rows (see
[Backups](administration.md#backups)).

**Building a delta.** The first read of a delta's data — `…/versions/:ver/data`,
a `versions=` pin in browse, a dataset service's `?version=`, a saved query
pinned to it, its tests — builds its graphs, forward from the base checkpoint
or backward from the live graphs, whichever is cheaper. A build is a store
write, so it takes a slot of the expensive-operation pool, answers 503 when
it outlasts the write timeout (it carries on in the background), and is
refused with **507** when it would hold more than `OTS_MATERIALISATION_MAX_QUADS`
(2 000 000) quads. **An anonymous caller never triggers a build**: it gets
503 with `Retry-After` until someone signed in has read the version (the
versions anonymous readers are usually entitled to — Published ones — are
always physical). A build unused for `OTS_MATERIALISATION_TTL_SECS` (3600)
is dropped again; `materialised` on the version record says whether it is
built now. Each build checks itself against the content hash, and a build
that fails from one end is tried from the other. A delta that neither end
can rebuild (rows lost to retention, the base gone or no longer matching its
hash, live graphs changed by writes the log did not record) is marked
`chain_broken` and its data answers **410**.

**Content hash.** Every version records `content_hash`, a 256-bit set hash of
its quads (per graph, and in total), computed while a checkpoint is copied
and, for a delta, from its base's hash and its chain — without building it.
Publishing a delta builds it and checks what was built against the hash
before it becomes physical; a mismatch marks the chain broken and refuses
with 409.

**Publishing** a delta makes it a checkpoint: it is built, verified, and its
built graphs become its own snapshot graphs.

## Retention: diff, delete, garbage-collect

A checkpoint keeps a full copy of the graphs it covers; a delta keeps only its
rows of the change log, which its range pins against retention. Three
endpoints keep that under control:

| Call | Effect |
|---|---|
| `GET /api/datasets/:id/versions/:a/diff/:b` | Per-graph triple delta from `a` to `b` (`added`/`removed`, plus totals). `b` may be `live` to compare a version with the dataset's current graphs. When both sides sit on one chain the diff is folded from the change log — `"source": "chain"`, O(change), nothing built — else the two sides are compared, building any delta first (`"source": "materialised"`). |
| `DELETE /api/datasets/:id/versions/:ver` | Removes the version, its snapshot graphs and its version-scoped validation graph (a delta: its build, if any, and its pin). A **published** version answers 409 — deprecate it first — unless `?force=true`; so does a checkpoint a delta chains from (`dependants` lists them). |
| `POST /api/datasets/:id/versions/gc` with `{"keep": N}` | Deletes all but the newest `N` non-published versions: deltas first, then the checkpoints nothing chains from any more (`kept_as_base` lists the rest). Published versions are never collected. |

Deleting a dataset deletes its versions too (they used to stay behind, and a
new dataset reusing the id saw them). `POST /api/admin/versions/sweep`
(admin) cleans up what a deletion before this left: versions of datasets that
no longer exist, version graphs no record names, pins of versions that are
gone, expired builds, and the SHACL Studio bindings of a dataset that no
longer exists (`bindings_removed`): its own, and those of graphs in its
namespace that hold no data and no dataset holds. A graph in that namespace
that another dataset still holds keeps its bindings.

In the web UI, the dataset page's version list has **Compare** and a **Diff** per
version (from that version to the live graphs, or between two versions): the
per-graph counts, the changes row by row from the RDF Patch, and the patch to
download. **Clean up** asks how many unpublished versions to keep, shows which
versions would go, and deletes them after the app's confirmation dialog.

## Private graphs in versions

A version copies every graph it covers, private ones included. A caller who
may read the dataset but not write it — a viewer, or anyone at all on a public
dataset — is served a version without those copies: in the version's data, in
its diffs, on a `?version=` read of the dataset's SPARQL service, in browse,
in an API-service run and in the [patch log](#patch-logs). The version record
leaves those graphs' names out too
([What a reader gets of a version record](#what-a-reader-gets-of-a-version-record)).
Writers and administrators are served all of it.

Whether a copy is withheld follows the graph it was cut from:

| The source graph | Its copies in the dataset's versions |
|---|---|
| is flagged private | Withheld. The flag counts as it is now, not as it was at the cut: flagging a graph private hides it in every version that already holds it, and making it public shows it there again. |
| was detached from the dataset while private | Still withheld. The dataset keeps on record that the graph was private when it left — by `DELETE /api/datasets/{id}/graphs` or any other way a graph leaves a dataset, and whether or not its stored data was deleted with it. |
| was detached while public | Served, as before the detach. The version's stored validation report is not: it goes to a reader only while they may read every graph it validated, and a graph no dataset holds is not one `/sparql` serves them ([the report history](/docs/shacl#the-report-history)). |
| is attached to the dataset again after it left private | Private again, as a live graph and in the versions. That holds for the registration route, for a [restore](#restore), and for a graph created later under the same name. Only a writer's `PATCH /api/datasets/{id}/graphs` with `"private": false` makes it public. |

The record is the dataset's own: another dataset that holds the same graph is
not affected. It ends when the graph is attached to the dataset again (its
registration carries the flag from then on) or when the dataset is deleted.

Deleting the dataset deletes its versions, and its records go with it. A
private graph the delete leaves in the store (one the dataset did not create,
one another dataset uses) does not become public: the delete records it under
the graph's own name, and it stays private for whatever else names it until a
dataset holds it under its own flag again. A dataset that reuses the id
inherits nothing. See
[Who reads a graph that stays in the store](/docs/datasets#who-reads-a-graph-that-stays-in-the-store).

The same record keeps the graph's live data private when the detach leaves it
in the store: see
[Who reads a graph that stays in the store](/docs/datasets#who-reads-a-graph-that-stays-in-the-store).

A graph that was detached while private on release 0.8.1 or earlier left no
record, and its copies in the versions cut before the detach are served to
readers. To hide them, attach the graph to the dataset again, flag it
private and detach it; or delete those versions.

## Restore

`POST /api/datasets/:id/versions/:ver/restore` puts the dataset's live graphs
back to the version, in one of two ways — `tier` in the response says which:

- **Tier 1** — when the version is anchored in the change log's current
  epoch, the chain from it to now is intact, its inverse fits
  `OTS_APPLY_DELTA_TX_MAX_QUADS` (200 000) quads and each graph's part of it
  fits one row's payload (`OTS_CHANGE_CAPTURE_MAX_PAYLOAD`): the inverse of everything
  since the version is applied in **one transaction across all its graphs**,
  then each graph is checked against the version's content hash. Nothing is
  copied, and no reader ever sees the version half-restored.
- **Tier 2** — otherwise (and when a tier-1 check fails because a write
  landed in between): the version is built if it is a delta, each snapshot is
  copied into a staging graph and swapped into place with one `MOVE`, so a
  reader never sees a live graph empty or half-written.

Either way the restore is one commit in the dataset's history, captured by
its LDES stream, entailment and full-text index. Snapshot, branch and
restore stream their copies in batches rather than holding every quad in
memory.

A restore registers the graphs it writes to the dataset again. One that left
the dataset while private comes back private
(see [Private graphs in versions](#private-graphs-in-versions)).

## Branches

Branches let you fork a version line to develop changes in parallel — for example a `staging` branch alongside `main`. List and create branches at `/api/datasets/{id}/branches`, specifying the branch name and the version it forks from. A branch of an anchored version copies nothing: it is a delta on the same base (on the version itself, for a checkpoint). Its `ahead`/`behind` counts against the latest published version come from the change log when both sit on one chain.

Version operations on one dataset — create, branch, publish, restore, delete,
gc, a pipeline's auto-version, validate-and-commit — are serialised by a
per-dataset lock: two concurrent creates of one label make one version and a
400, where they used to make two half-copies under one record.

## Share links

Mint a tokenised share link to grant read access to a dataset (or a specific version) without requiring the recipient to sign in. Links can be revoked at any time. This is the simplest way to hand a colleague or external reviewer a private dataset without changing its visibility or creating an account.

See also: [Datasets](/docs/datasets) and [Model & Vocabulary Versioning](/docs/models).

## RDF Patch

Any version diff is available as an [RDF Patch](https://afs.github.io/rdf-delta/rdf-patch.html)
document — one transaction that transforms the version into the other side:
`PD` / `PA` rows for the changes to the [prefix table](#the-prefix-table),
then `D` / `A` quads against the dataset's live graph IRIs. Blank nodes are
written with the store's own ids:

```bash
curl -H 'Accept: application/rdf-patch' \
  http://localhost:7878/api/datasets/<id>/versions/1.0.0/diff/2.0.0
```

```
H id <urn:uuid:…> .
H prev <urn:uuid:…> .
H dataset <http://localhost:7878/dataset/assets> .
H from "1.0.0" .
H to "2.0.0" .
TX .
PA "status" <https://example.org/status/> .
D <https://example.org/asset/b2> <https://example.org/status> "planned" <https://example.org/assets/instances> .
A <https://example.org/asset/b2> <https://example.org/status> "in-service" <https://example.org/assets/instances> .
TC .
```

Diffs between versions chain. A diff to a version always has the same
`H id` (a name-based UUID of the dataset, both versions and the graphs the
caller sees), and its `H prev` names the diff from the version cut just
before `from` (on the same branch) to `from`. A diff to `live` gets a fresh
id. Prefix rows appear only when both sides recorded a prefix table:
versions cut before prefix tables existed have none.

A patch applies to a dataset atomically, as one commit in its history:

```bash
curl -X POST http://localhost:7878/api/datasets/<id>/patch \
  -H "Authorization: Bearer <token>" -H 'Content-Type: application/rdf-patch' \
  --data-binary @changes.rdfp
```

The format follows the [RDF Patch](https://afs.github.io/rdf-delta/rdf-patch.html)
page: rows of N-Triples terms, each ending with `.` (a row may span lines,
and `#` starts a comment that runs to the end of the line).

- **Headers** — `H name value .`, the name a keyword or a quoted string.
- **Transactions** — any number of `TX` … `TC` blocks, applied in order. A
  `TA` discards its own block only. Blocks do not nest. The whole patch is
  applied in one store transaction and recorded as one commit, so a patch
  that fails anywhere changes nothing.
- **Prefixes** — `PA rdf <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .` or
  `PA "rdf" "http://www.w3.org/1999/02/22-rdf-syntax-ns#" .`, and `PD rdf .`
  (the older `PA rdf: <…>` form is still read). As the page says, prefixes
  "are changes to the data the patch is applied to": they change the
  dataset's [prefix table](#the-prefix-table), in order, and not its triples.
  As an extension, `A`/`D` rows may use the prefixed names the patch itself
  declares; the dataset's table plays no part in reading a patch.
- **Changes** — `A`/`D` with a triple or a quad. A dataset patch only touches
  the dataset's registered graphs. A triple goes to the registered graph
  named by `?graph=`, and without that parameter it is refused:

  ```bash
  curl -X POST "http://localhost:7878/api/datasets/<id>/patch?graph=https://example.org/assets/instances" \
    -H "Authorization: Bearer <token>" -H 'Content-Type: application/rdf-patch' \
    --data-binary @triples.rdfp
  ```

- **Blank nodes** — `_:label` and `<_:label>` name the store's own blank node
  with that id. A patch can delete a blank-node triple or link to an existing
  node, and a version diff, which writes the store's ids, applies faithfully
  to a copy that holds the same nodes. A label must be a valid N-Triples
  blank-node label. A label the data does not hold creates a node with that
  id.
- **Triple terms** — as an extension, an RDF 1.2 triple term
  `<<( s p o )>>` (nested ones too) may be the object of an `A`/`D` row, its
  inner terms checked as in a row. RDF Patch has no syntax for triple terms
  yet; the store needs one because a change or a version diff over RDF 1.2
  data, such as a [statement-provenance](datasets.md#statement-provenance-opt-in)
  graph, holds them. A build without RDF 1.2 support refuses them.

Adding a quad that is present or deleting one that is absent changes
nothing; the rows apply in order, so the last row on a quad decides whether
it ends up present. The response reports the net `added` / `removed` counts,
the `transactions` committed and aborted with their `prefix_rows`, and, when
the [change log](#change-log) recorded the write, its `seq`. Every patch, and
every version restore or build, goes through one engine primitive
(`apply_quad_ops`, origin `patch` in the change log), and the route needs an
account (401 anonymous).

`H base-digest "<64 hex digits>"` makes the apply conditional: the set hash
of the graphs the patch's rows name must be that value before it applies,
else **412** and nothing is applied. It is the same hash versions record as
`content_hash` (`store::set_hash`: the sum of the SHA-256 of each quad
printed as `<graph> s p o`, modulo 2^256). The repair layer's
`?if-base-commit=` / `?if-base-sequence=` preconditions (see
[repair.md](repair.md)) work on the same route.

Each change of the change log is a patch too — see
[The dataset's change feed](#the-datasets-change-feed): `H seq` and `H epoch`
give its place in the log, `H commit` the commit it belongs to, and its
inverse carries `H prev` naming it.

Patches pass the same SHACL write gates as a Graph Store write to the same
graphs: Studio pipelines with `gate_writes`, shapes bound to the graph or its
dataset, and the dataset's `shacl_on_write` shapes. The gates run over what
each graph would hold after the patch. A refusal is a `422` with the report,
and nothing is applied. The write is captured by the dataset's LDES stream,
the change log and the text index like any other.

### The prefix table

Each dataset has its own prefix table, part of its data in the RDF Patch
sense. An applied patch's `PA` / `PD` rows change it; each version records
the table it was cut with, and restoring the version brings that table back
(the response says `prefixes_restored`). The dataset's Turtle and TriG
exports — the Graph Store read of one of its graphs and a version's
`/data` — declare every prefix in it, used or not, before the instance's
[prefix registry](vocabulary-search.md#prefix-service) fills in the rest. A version's TriG writes
each snapshot under the live graph it was cut from.

```bash
curl http://localhost:7878/api/datasets/<id>/prefixes            # [{label, namespace, …}]
curl -X PUT http://localhost:7878/api/datasets/<id>/prefixes/ex \
  -H "Authorization: Bearer <token>" -H 'Content-Type: application/json' \
  -d '{"namespace":"https://example.org/"}'
curl -X PUT http://localhost:7878/api/datasets/<id>/prefixes \
  -H "Authorization: Bearer <token>" -H 'Content-Type: application/json' \
  -d '{"":"https://example.org/default/","ex":"https://example.org/"}'
curl -X DELETE http://localhost:7878/api/datasets/<id>/prefixes/ex -H "Authorization: Bearer <token>"
```

A label is a Turtle prefix name (a letter first, then letters, digits, `_`,
`-` and inner `.`) or empty for the default prefix `:`, which only the
whole-table `PUT` and patches can set. A namespace is any absolute IRI.
Reading needs read access to the dataset, writing needs write access.

### Patch logs

Each dataset has an [RDF Patch log](https://afs.github.io/rdf-delta/rdf-patch-logs.html),
named by the dataset id: a linear sequence of patches, each appended after
the one its `H prev` names.

| Request | Effect |
|---|---|
| `POST /api/datasets/{id}/log` | Append a patch (optionally `?graph=` for its triples) |
| `GET /api/datasets/{id}/log` | The log: version 0, the latest entry and the entries (`?after=`, `?limit=`) |
| `GET /api/datasets/{id}/log/init` | Version 0, the dataset the log starts from (TriG, or N-Quads with `?format=nquads`) |
| `GET /api/datasets/{id}/log/current` | The latest patch |
| `GET /api/datasets/{id}/log/patch/{version}` | A patch by log version (all digits) |
| `GET /api/datasets/{id}/log/patch/{id}` | A patch by id: the full IRI, or the UUID of a `uuid:` / `urn:uuid:` id |

The dataset's **RDF Patch** page (`/datasets/{id}/patch`) applies a patch, pasted or
from a file, either straight to the dataset (`POST …/patch`) or recorded in the log
(`POST …/log`, adding the `H id` and the `H prev` naming the log's latest entry when
the patch has none), with a graph for its triples; a SHACL write gate's refusal shows
its report. Below it the log lists every entry, shows any patch, and downloads it,
version 0 and the latest patch.

```bash
curl -X POST http://localhost:7878/api/datasets/<id>/log \
  -H "Authorization: Bearer <token>" -H 'Content-Type: application/rdf-patch' \
  --data-binary @next.rdfp
```

An appended patch has exactly one `H id`, an IRI the log does not hold yet,
and at most one `H prev`, which must name the log's latest entry. Without
`H prev` the log must be empty. Otherwise the append is a `409` that names
the latest entry, and nothing changes; this is the page's optimistic
concurrency control, so a client that lost the race rebases and retries. A
second append to the same log while one is being applied is a `409` too.
The patch is then applied exactly as `POST …/patch` applies one, with the
same gates and refusals, and appended only when that succeeds. The response
is the apply result plus the entry's log `version` and `prev`. Log versions
run 1, 2, 3, … and an entry never changes once appended.

The log holds two kinds of entry:

- **`patch`** — a patch appended here, stored as sent. Its triples went to
  the `?graph=` it was sent with, which the listing shows and
  `X-Patch-Default-Graph` repeats.
- **`version`** — every version cut from the live graphs (`POST …/versions`,
  validate-and-commit, a replace import's archive, a validation pipeline's
  auto-version) appends the diff, as a patch, from the state the log's
  previous version entry reached to the new version, prefix-table changes
  included. It is chained after the latest entry like any other. Branching
  from a version is not a cut and is not journaled.

Other writes — SPARQL Update, the Graph Store, imports, `POST …/patch`, a
version restore — are **not journaled**. Replaying the log from version 0
redoes what went through it, and each version entry brings the graphs that
version holds to its contents for every triple that changed between the two
cuts. A write made elsewhere that undoes a patch's rows between two cuts is
the one case replay does not reproduce.

Version 0 is fixed when the log gets its first entry. A log a version cut
starts begins at the empty dataset (its first entry adds the whole version).
A log an append starts begins at the dataset as it stood: empty when its
graphs held nothing, else a draft version named `log-init-…` that is cut for
the purpose; if that first patch is refused, the version is dropped again.
`/init` answers `410` once that version is deleted.

A version entry is rendered from the versions it compares, which do not
change: per graph from the [change log](#change-log) when both versions are
anchored on one chain, otherwise from their snapshot graphs. A
[delta version](#delta-versions) is built first when its snapshots are
needed — never for an anonymous reader, who gets `503` with `Retry-After` —
and an entry over a version that can no longer be rebuilt answers `410`.
Before a version is deleted, the text of every entry that reads it is
written out, so the entry is served unchanged afterwards. If the
version a log's last version entry reached is deleted, the next cut's entry
is a diff from the empty graph for those graphs: it adds what the version
holds but cannot delete what replay may still carry.

Reading the log needs read access to the dataset. An entry that changes a
graph the caller may not read (a private graph, or one that was private when
it was detached from the dataset, for a caller who cannot write the dataset)
is listed as `withheld` and refused with `403`, and version 0 leaves those
graphs out.

## Change log

Every write records what it did, per graph, in a small SQLite log beside
the store (`{data_dir}/changes/changes.db`; in memory for an in-memory
store). Capture is **off by default** — `OTS_CHANGE_CAPTURE_ENABLED=on` turns it on,
and a replication leader keeps it on regardless. It is off because a
`WHERE` update pays ×2.5–4 for it (see [What it costs](#what-it-costs)),
which is not a price a store with no consumer for the log should pay.
The log is the source for the replication work and for the dataset history,
and it is designed so that a consumer can *tail* it: rows carry a dense
sequence number in commit order, a consumer bookmarks the last one it
applied, and retention keeps every row above the lowest live bookmark.

### What a row says

One row per graph per write. `seq` is the position in commit order — the
order the repo's own commit calls ran in, taken inside a critical section
around the commit (bulk loads, which only add quads, share it with one
another; every other write holds it alone) — so a consumer applying rows in
`seq` order reproduces
the store. `epoch` names the store's lineage: a store rebuilt after a
quarantine (`OTS_STORE_AUTO_RECOVER_ENABLED`, see `docs/administration.md`) mints a new
one, and a consumer holding rows of another epoch must resynchronise rather
than apply them.

| Field | Meaning |
|---|---|
| `scope` | `graph` — the row is about `graph_iri` (`null` is the default graph); `store` — the write's targets could not be bounded (a `GRAPH ?g` update, a streamed load into the default graph), so every graph may have changed |
| `extent` | `full` — `added` and `removed` carry the net delta as N-Quads (gzipped above 64 KiB; `added_n` / `removed_n` are the counts); `counts` — the counts are exact but no payload is stored: it was above the cap, or the graph is a user profile graph (see below); `unknown` — the graph changed, nothing more is known |
| `post_count` | the graph's quad count after the write, when known |
| `state` | `committed`, `unknown`, `pending` (a write in flight — or one a crash interrupted, settled at the next start), `aborted` |
| `origin` | the engine primitive: `update`, `update_targeted`, `update_scoped`, `batch_update`, `graph_store_put`, `graph_store_delete`, `load`, `load_reader`, `bulk_insert_quads`, `bulk_delete_graphs`, `store_quad`, `patch` (an RDF Patch), `late` (a graph the write discovered while running) |
| `kind`, `actor_iri`, `commit_iri` | the commit-trail kind (`sparql`, `graph-store`, …) and the actor IRI as the trail mints it, when the write came through a handler; `null` for system writes |
| `has_bnode` | the payload names a blank node; a consumer that re-labels blank nodes cannot apply it verbatim |

How a primitive arrives at its row:

- A ground update (`INSERT DATA` / `DELETE DATA`) is simulated against the
  store before it runs, so the row is the exact net delta — quads already
  present are not "added", quads absent are not "removed".
- Any other update with statically known targets (`GRAPH <g> { … }`,
  `WITH`, `INSERT { GRAPH <g> … }`) takes a before-image of those graphs
  when their summed counts are within `OTS_CHANGE_CAPTURE_MAX_SCAN` (default
  250 000 quads), runs inside one transaction, reads the after-image through
  the same transaction and records the diff. Above the cap the row is
  `unknown` for each target.
- A `/sparql/batch` batch is one transaction and one `txn` with consecutive
  sequence numbers; a batch that rolls back records nothing.
- Graph Store `PUT` records the net difference between the old and the new
  graph, `POST` only the quads that were new, `DELETE` every removed quad
  (`counts` above 100 000, the chunked path).
- A bulk load into a named graph records the quads that were new; a
  streamed load into the default graph is a store-scoped `unknown` — it
  never materialises what it wrote. Version-snapshot graphs
  (`…/version/…`) are recorded `unknown` rather than have their copy stored
  a second time.
- A user profile graph (`urn:system:user:{id}`) is recorded `counts`
  whatever the primitive and however small the change: the row says how many
  statements changed and never which. The graph holds personal data (a name,
  and the contact details of a public profile), and a payload would keep the
  old values of every edit, and the whole profile after the purge that erases
  the account, for as long as the row lives, on every follower and in every
  backup of the log. A follower fetches the graph for such a row; after a
  purge that fetch comes back empty. If an administrator registers a profile
  graph to a dataset, its changes cannot be replayed, so the dataset's next
  version is a checkpoint.

  At start the server takes out the statements an earlier version recorded
  for these graphs, or that the log of a restored backup brought back. The
  rows become `counts`, and a log of up to 512 MiB is then compacted
  (`VACUUM`), because SQLite keeps copies of a rewritten row in the unused
  space of its file until the file is written anew. A larger log is not
  compacted at start, which would hold the start up for minutes: the server
  logs a warning, and running `VACUUM` on `changes.db` with the server
  stopped does it. A profile graph registered to a dataset keeps its rows as
  they are, because that dataset's delta versions are replayed from them.

### Reading and bookmarking

```
GET    /api/admin/changes?after=<seq>&limit=<n>&graph=<iri>
GET    /api/admin/changes/status
PUT    /api/admin/changes/cursors/<name>      {"seq": <n>}
DELETE /api/admin/changes/cursors/<name>
```

`GET /api/admin/changes` returns `{ "epoch", "rows", "next_after",
"max_deleted_seq", "max_deleted_ephemeral_seq" }`; pass `next_after` back as
`after` to continue. `graph=` narrows to one graph's rows *plus* the
store-scoped rows, which a reader of any graph must see. The last two say
how far retention has deleted rows (see [Retention](#retention-crashes-caps)):
a reader whose `after` is below either was not given every write.
`PUT …/cursors/<name>` bookmarks a consumer at the last `seq` it applied
(`0` … the newest `seq`; names are 1–64 characters of `[A-Za-z0-9._-]`),
`DELETE` drops it (`204`, or `404`). All four are admin-only: rows carry
quads from every tenant. `GET /api/admin/changes/stats` (admin) accounts for
the log: rows and payload bytes per dataset, live builds of delta versions
and the quads they hold, checkpoints and deltas per dataset, the pins and
cursors holding retention back and their owners.

### The dataset's change feed

A dataset's readers can tail its part of the log:

```
GET    /api/datasets/<id>/changes?since=<seq>&limit=<n>&wait_ms=<ms>
GET    /api/datasets/<id>/changes/<seq>
GET    /api/datasets/<id>/changes/<seq>/inverse
PUT    /api/datasets/<id>/changes/cursors/<name>      {"seq": <n>}
DELETE /api/datasets/<id>/changes/cursors/<name>
```

The feed lists the rows of the dataset's graphs above `since`, without their
quads, plus `next` to resume from; `wait_ms` long-polls (up to 30 s) when
nothing is new. Only rows of graphs the caller may read are listed — dataset
access does not imply access to its private graphs, and an unreadable row is
omitted, never counted. The rows of the dataset's
[statement-provenance](datasets.md#statement-provenance-opt-in) graphs are
listed, and served as patches, to callers who can write the dataset only: a
row holds annotations as patch text, also after the annotations themselves
moved to the private provenance graph with a graph that was made private.
Store-scoped rows (writes whose graphs were not known) are listed for every
dataset: they bound every chain.

`…/changes/<seq>` is that change as an RDF Patch (`application/rdf-patch`),
`…/inverse` the patch that undoes it; **410** when retention has removed the
change, **409** when the row carries no quads (it was larger than a row
holds, or the log could not bound it). A cursor pins retention like an admin
cursor; it belongs to whoever set it — someone else gets 403 — and an admin
can delete it. Every route answers from an empty log while capture is off.

#### Who sees what of the history

A dataset's history holds two things its current data does not: who made each
change, and quads its graphs no longer hold. Two settings decide how far down
the dataset's roles each goes. Both take `writers` (accounts that may write
the dataset, administrators included), `signed-in` (any account that may read
it) or `readers` (everyone who may read it — anonymous callers on a public
dataset too), and both default to `writers`:

| Setting | Decides who gets | Below it |
|---|---|---|
| `OTS_ACTOR_VISIBILITY` | the author of a change: `actor_iri` on feed rows; `actor_iri`, `actor_username` and `actor_display_name` on `…/commits`; the agents of commits and versions in `…/provenance`; `created_by` on `…/versions` and on `…/validation-reports`; `owner` on `…/branches`; `author` on `…/log` entries | the field is `null` or absent; times, messages, counts and commit IRIs stay |
| `OTS_CHANGE_PATCH_ACCESS` | `…/changes/<seq>`, `…/changes/<seq>/inverse` and `PUT …/changes/cursors/<name>` | **401** without an account, **403** with one; the listing still says which graph changed at which sequence number, so a consumer can refetch the graph |

Both are [runtime settings](administration.md#runtime-settings): an
administrator changes them under **Admin → Workspace settings** without a
restart. The account's role on the dataset decides, not the credential's
scope: a read-only API token of an account that may write the dataset is in
the `writers` audience, so a mirror can read authors and fetch patches with a
credential that cannot write. Setting a cursor is a `PUT`, which needs a
token with write scope, as every write does.

`OTS_ACTOR_VISIBILITY` covers the model registry and the SHACL Library by the
same rule. A writer there is an account that may write the entry:

| Where | The author is | A writer is |
|---|---|---|
| A registry entry (`/api/models/<id>`) | `created_by` on the entry and on `…/versions`; `owner` on `…/branches`; `actor_iri`, `actor_username` and `actor_display_name` on `…/commits`; the accounts that made a version on `…/collaborators`; `published_by` and `publishers` in `GET /api/public/catalog` | its owning user, an administrator of the owning organisation, an administrator |
| A shape graph (`/api/shacl/shape-graphs/<id>`) | `created_by` on the entry, also where it is listed under `/api/shacl/bindings` and `…/effective-shapes`, and on `…/revisions`; the three actor fields on `…/commits` | an account that manages the entry: its owning user, a member of the owning organisation, an administrator |

The public catalogue answers anonymous callers and has nobody to ask, so it
names the accounts behind a published version only under `readers`. The owner
of an entry (`owner_type` and `owner_id`, the catalogue's `owner`) is not an
author and is always named, as a dataset's owner is. To publish a vocabulary
under a person's name, say so in its content (`dct:creator`) or set
`OTS_ACTOR_VISIBILITY` to `readers`; the setting is one for datasets, models
and shape graphs alike. A model's `…/collaborators` route follows two more
rules that no setting widens: the members of the owning organisation are
listed to its members and to administrators only, and an e-mail address is
given only to them and to the owning user ([models.md](models.md#who-sees-the-authors)).

Why `writers`: who edited what and when is personal data, and a patch holds
deleted data on both sides — the quads a change removed, and the quads it
added that a later change removed. A reader who may see the data as it is now
has no claim on either. Why a cursor follows the patches: it keeps every row
above it from being swept, for the whole store, so only a caller who may
fetch the patches can hold one. A cursor set under a wider setting stays
until it expires (`OTS_CURSOR_TTL_DAYS`); its owner can no longer refresh it
and can still delete it, as can an administrator (`GET
/api/admin/changes/stats` lists the cursors and their owners).

What the settings do not cover, because a writer turns each on per dataset in
order to publish history:

- **Versions.** A version's data and the diff between two versions are served
  to every reader of the graphs they cover, with what was later deleted,
  until the version is deleted.
- **The patch log.** `…/log/patch/<ref>` serves an entry's text, `D` lines
  included, to every reader of the graphs it changes. No request removes an
  entry.
- **LDES.** Earlier versions of an entity stay members of the stream until
  its retention policy drops them; a stream has none unless one is set.
- **Statement provenance.** The statement-provenance graph holds every
  removed statement of the dataset's graphs that are not private as a triple
  term, and under the `full` profile the actor of each change, readable over
  `/sparql` by every reader of the dataset. A private graph's annotations are
  in the private provenance graph, which the dataset's writers read
  ([statement provenance](/docs/datasets#statement-provenance-opt-in)).

`OTS_ACTOR_VISIBILITY` does not reach every field that names an account. A
reader of a dataset still gets the account id on a stored validation run
(`triggered_by` on `…/validation/latest`, `…/validation/history` and
`…/validation/runs/<id>`), on a prefix (`updated_by` on `…/prefixes`), on an
asset (`uploaded_by`) and on a saved query (`created_by`), the username on a
rule set (`updated_by` on `…/rules`), and the account IRI on a property state
(`attributed_to` on `…/properties`, also a `prov:wasAttributedTo` triple in
the dataset's property-states graph). A reader of a validation pipeline gets
`created_by` on it and `actor` on its runs.

Neither setting erases anything: writers and administrators read the rows
until retention sweeps them, and a patch a consumer fetched earlier is the
consumer's.

The commit trail points into the log: a commit whose write the log recorded
carries `seq_from` / `seq_to` (its rows) and `net_added` / `net_removed`
(what it actually changed — unlike `added` / `removed`, whose meaning differs
per write path) on `GET /api/datasets/<id>/commits`, and `ver:seqFrom` /
`ver:seqTo` in `urn:system:commit-log`. Commits made before the log existed
have neither; order those by `created`.

### What it costs

Criterion medians on the in-memory store, the same machine, baseline and
change taken back to back (two pairs, agreeing within the baseline's own
±7 % run-to-run spread):

| benchmark (in-memory store) | before | capture off (default) | capture on |
|---|---|---|---|
| `insert/sparql_update/single_triple` | 74.8 µs | 77.1 µs (+3 %) | 84.2 µs (+13 %) |
| `insert/sparql_update_batch/10_triples` | 155.3 µs | 155.8 µs (+0 %) | 175.1 µs (+13 %) |
| `update/ground_delta/insert_data/1` | 14.6 µs | 14.8 µs (+1 %) | 15.7 µs (+7 %) |
| `update/ground_delta/insert_data/100` | 256.3 µs | 255.7 µs (−0 %) | 266.1 µs (+4 %) |
| `update/insert_where/100` | 325.8 µs | 334.9 µs (+3 %) | 823.9 µs (+153 %) |
| `update/insert_where/1000` | 2.79 ms | 2.81 ms (+1 %) | 7.18 ms (+157 %) |
| `update/insert_where/10000` | 40.15 ms | 39.76 ms (−1 %) | 106.38 ms (+165 %) |
| `update/delete_where/100` | 219.1 µs | 227.6 µs (+4 %) | 638.9 µs (+192 %) |
| `update/delete_where/1000` | 1.64 ms | 1.62 ms (−1 %) | 5.66 ms (+246 %) |
| `update/delete_where/10000` | 19.45 ms | 20.17 ms (+4 %) | 77.77 ms (+300 %) |

Off, the write path is the one it was. On, a ground update pays a few
microseconds for its row; a `WHERE` update pays the before-image scan of its
target graph, the after-image read through the transaction, the diff, and
the N-Quads payload (gzipped above 64 KiB) — proportional to the target
graph and the delta, and the reason capture is opt-in. On a persistent
(RocksDB) store the fixed cost sits beside a `fsync` per commit and weighs
less; the scan cost does not shrink.

### Retention, crashes, caps

- **Retention.** Rows older than `OTS_CHANGE_RETENTION_DAYS` (default 90)
  are swept, but never at or above the lowest live cursor or pin. The sweep
  runs on a timer: a minute after the server starts and every hour from then
  on, whether or not anything is written, so a row that nothing holds is gone
  within an hour of leaving the window. It runs on every node, a replication
  follower included, and over any log there is: one that records, one an
  earlier run left behind while capture is off, one a restore put in place.
  The write path sweeps too, once every 1,000 rows it records. A sweep goes
  through the log a few hundred rows at a time and lets go of it in between,
  so a write waits for one such step, not for the sweep. A cursor that has
  not been updated for `OTS_CURSOR_TTL_DAYS` (default 30) stops pinning
  retention and is dropped at the next sweep: a consumer that went away must
  resynchronise, not hold the log forever. A delta version pins its range for
  as long as it lives (deleting or publishing it releases the pin). Rows of a
  version's own snapshot graphs and of restore staging graphs, which no chain
  needs, go after a day. The highest sequence number retention deleted is
  remembered, so a chain that would need a row below it counts as broken —
  the next cut is a checkpoint — rather than silently missing a change.
  `GET /api/admin/changes` reports it with every page (`max_deleted_seq`),
  and beside it the highest one deleted from snapshot and staging graphs
  (`max_deleted_ephemeral_seq`), which no cursor holds back. A replication
  follower whose position is below the first fetches every graph in scope
  again; below the second only, the snapshot and staging graphs.
- **Capture switched off and on again.** A log kept from an earlier run
  stays readable while capture is off (delta versions resolve through it),
  but records nothing; the next run that records starts a new epoch, so no
  chain is ever extended across writes the log did not see. Retention keeps
  running over it: its rows leave as they age out, as above.
- **Bounded whole-graph operations.** `CLEAR`, `DROP`, `CREATE` and `LOAD`
  of a named graph (and `MOVE`/`COPY`/`ADD`, which are made of them) are
  bounded to that graph and recorded like any other write; only `CLEAR`/`DROP
  ALL` and `NAMED` are store-scoped. A streamed load of a multi-graph file
  probes its quads on the way past (up to the scan cap) and records exact
  rows per graph.
- **Crashes.** A row is written *before* its write runs and finalised with
  the sequence number right after the commit. A crash between the two
  leaves it `pending`, and the next start settles it as `unknown`: the
  payload is recorded only with the commit, so there is nothing to probe the
  store against, and the row closes the chains through it rather than guess
  whether the write landed (60 `kill -9`s during writes found no other
  outcome, see [performance.md](performance.md#delta-versions-at-scale--change-capture-on-09m-to-9m-quads-2026-10-15)). At the same start every
  graph's count is compared with the last count the log recorded for it; a
  graph that changed outside the log gets an `unknown` row (`origin` =
  `reconcile`), so a consumer sees that its chain broke.
- **Caps.** `OTS_CHANGE_CAPTURE_MAX_SCAN` (250 000) bounds the before-image
  scan; `OTS_CHANGE_CAPTURE_MAX_PAYLOAD` (250 000) bounds the quads a
  `full` row may carry — above it the row is `counts`. Measured at 0.9M and
  9M quads in [performance.md](performance.md#delta-versions-at-scale--change-capture-on-09m-to-9m-quads-2026-10-15):
  a before-image costs about 5 µs and 0.8 KiB per quad of the target graph,
  a payload about 370 bytes of memory per quad and little time. A restore
  whose inverse for one graph is over the payload cap takes tier 2: as a
  tier-1 apply its row would be `counts`, which would close the
  chains it crosses.
- **Off by default.** A node records only when asked
  (`OTS_CHANGE_CAPTURE_ENABLED=on`); a replication leader or cluster member records
  regardless, because its followers read this log and the role means nothing
  without it; a replication follower does not unless asked, because its own
  log would hold only the graphs it fetched whole — a partial log, worse than
  none. What turning it on buys: a follower, the dataset history and an audit
  can start from the log as it stands, with no reload. What it costs is the
  table above, and the shape of that cost is the reason for the default — a
  ground update pays 4–13 % because the statement already is the delta, while
  a `WHERE` update pays ×2.5–4 because it names its target by pattern, so the
  graph has to be read before the update and again through the transaction and
  the two subtracted. That is proportional to the target graph rather than to
  the size of the change, which makes a small `DELETE WHERE` against a large
  graph the worst case. `OTS_CHANGE_CAPTURE_MAX_SCAN` bounds it, at the price
  of rows that say `unknown`.
- **What is not recorded.** The commit-trail insert itself (its own
  `urn:system:commit-log` graph would otherwise produce a row per row);
  registry writes to the identity database (not RDF); the text, spatial and
  parallel-mirror indexes (each node rebuilds its own).

## Which model version a dataset version conformed to

Cutting a dataset version stamps the dataset's current model pin onto it
(`conforms_to_model` / `conforms_to_version` in the version record, `dct:conformsTo`
on the model-version IRI in the registry graph). The pin is captured, not resolved:
a dataset that floats with the latest published model version records no version.
