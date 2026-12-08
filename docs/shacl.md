# SHACL Guide

This document covers SHACL validation, SHACL-AF inference, automatic validation on write, and SHACL Compact Syntax (SHACLC) in the Open Triplestore.

---

## Overview

The triplestore has built-in support for:

- **On-demand validation** — validate a dataset's named graphs against a shapes graph via `POST /api/datasets/:id/validate`
- **Validation on write** — when `shacl_on_write` is enabled, every Graph Store `PUT` or `POST` is validated before the data is committed
- **SHACL Studio** — reusable shape graphs, an RDF **validation layer** (graph-attached shapes that inherit into datasets), pipelines, write-gating, and **meta-validation** (SHACL-SHACL). See [SHACL Studio](#shacl-studio--shape-graphs-the-validation-layer--meta-validation) below
- **SHACL-AF inference** — materialize inferred triples by executing `sh:SPARQLRule` and `sh:TripleRule` rules
- **SHACLC** — upload and download shapes in the [W3C SHACL Compact Syntax](https://w3c.github.io/shacl/shacl-compact-syntax/) as well as Turtle; downloads are lossless or a `422` naming what the syntax cannot carry
- **Repair proposals** — turn what the shapes determine into an explained RDF Patch, computed in a throwaway copy and applied only after review (`POST /api/datasets/:id/repair`). See [Repair proposals](repair.md)

---

## Shapes Graph Storage

Each dataset can have one shapes graph. Its IRI is stored in the dataset record (`shapes_graph_iri`) and defaults to `urn:dataset:<id>:shapes` when first uploaded.

The shapes graph is a regular named graph in the triplestore and can be queried via SPARQL:

```sparql
SELECT * WHERE {
  GRAPH <urn:dataset:my-dataset:shapes> { ?s ?p ?o }
}
```

---

## Uploading Shapes

### Turtle

```bash
curl -X PUT http://localhost:7878/api/datasets/<dataset_id>/shapes \
     -H 'Authorization: Bearer <token>' \
     -H 'Content-Type: text/turtle' \
     --data-binary @shapes.ttl
```

The boolean flags `sh:uniqueLang`, `sh:closed`, `sh:deactivated`,
`sh:qualifiedValueShapesDisjoint` and `sh:optional` take effect only when
written as the literal `true`, as SHACL specifies: `"1"^^xsd:boolean` is stored
as written and activates nothing; see [Literal forms](#literal-forms).

### SHACL Compact Syntax (SHACLC)

Shapes can be uploaded in the [W3C SHACL Compact Syntax](#shacl-compact-syntax-shaclc) — they are parsed to Turtle before storage. The stored form is always Turtle.

```bash
curl -X PUT http://localhost:7878/api/datasets/<dataset_id>/shapes \
     -H 'Authorization: Bearer <token>' \
     -H 'Content-Type: text/shaclc' \
     --data-binary @shapes.shaclc
```

The parser is **strict**: input the grammar does not allow is a `400` naming the
line and column, and the dataset's shapes graph is left as it was. The 0.7
dialect of this server is still accepted for one release with
`?dialect=legacy` (deprecated; see
[Migrating from the legacy dialect](#migrating-from-the-legacy-dialect)), and
only there does `?lenient=true` keep its old meaning — whatever parses is kept,
the rest is ignored:

```bash
curl -X PUT 'http://localhost:7878/api/datasets/<dataset_id>/shapes?dialect=legacy' \
     -H 'Authorization: Bearer <token>' \
     -H 'Content-Type: text/shaclc' \
     --data-binary @old-shapes.shaclc
```

---

## Retrieving Shapes

```bash
# Turtle (default)
curl http://localhost:7878/api/datasets/<dataset_id>/shapes \
     -H 'Authorization: Bearer <token>'

# SHACLC via Accept header
curl http://localhost:7878/api/datasets/<dataset_id>/shapes \
     -H 'Authorization: Bearer <token>' \
     -H 'Accept: text/shaclc'

# SHACLC via query param
curl 'http://localhost:7878/api/datasets/<dataset_id>/shapes?format=shaclc' \
     -H 'Authorization: Bearer <token>'
```

SHACL-C is answered only when it carries the whole shapes graph: a graph with
anything the compact syntax cannot express is a `422` listing those triples,
and `?lossy=true` asks for the partial document instead (see
[Lossless or loud](#lossless-or-loud)). A dataset that resolves to several
shapes graphs is a `400` for SHACL-C; request Turtle.

---

## What a validation run reads

A dataset validation run is given **every registered graph of the dataset**
except its persisted-report graph — instances, shapes, linkset, provenance,
catalogue, domain values — plus **the graphs of the data model the dataset
declares `dct:conformsTo`**. Derived graphs are not included: entailment
output, version snapshots and report graphs are never registered as dataset
graphs.

A run reads **one instant**: the query accelerator's in-memory copy when one
is published, otherwise a single RocksDB snapshot taken when the run starts.
`sh:sparql` constraints, custom-component validators and SHACL-AF SPARQL
targets read that same source, so a write landing mid-run cannot be visible to
one half of a shapes graph and invisible to the other. Those queries therefore
do not use the result cache or the accelerator's shard routing — the same trade
every other probe in the run makes.

The model graphs are in scope because SHACL reads the class hierarchy out of
the data graph it is handed: *"all the `rdfs:subClassOf` declarations needed to
walk the class hierarchy need to exist in the data graph"* (SHACL §2.1.3.2).
Without them, `sh:targetClass` on a superclass would target nothing and
`sh:class` against a model term would fail, silently. Only model graphs the
caller may read are added.

### Several data graphs: one merged graph

SHACL validates against **one** data graph (§3.4). A run over several data
graphs validates their **merge**: every construct reads all of them at once.

| Construct | Reads |
|---|---|
| `sh:path` (property paths), for any focus node | all data graphs merged: each hop of a sequence, alternative or closure may continue in any of them |
| `sh:sparql`, custom-component validators, SPARQL targets | all data graphs merged (the default graph of the query; no named graphs) |
| `sh:class`, `sh:targetClass` | all data graphs merged, the `rdfs:subClassOf*` chain included |
| `sh:closed`, `sh:targetSubjectsOf`, `sh:targetObjectsOf` | all data graphs merged |

So `sh:path ( ex:hasDeck ex:width )` finds a deck's width when `ex:hasDeck`
lives in the instances graph and `ex:width` in a details graph, and it answers
exactly as the same rule written as a `sh:sparql` constraint does. SHACL-AF
inference reads its rules' conditions the same way.

**Changed 2026-10-02.** Until then a path from an **IRI** focus node was
evaluated inside each data graph in turn, results unioned, so a path whose hops
lived in different graphs found nothing, while the same path from a blank-node
focus node, or the same rule as a `sh:sparql` constraint, found the value.
Paths with an intermediate node (a sequence, `sh:zeroOrMorePath`,
`sh:oneOrMorePath`) can therefore now find values they used to miss, on
datasets with more than one graph: a `sh:minCount` that used to fail can pass,
and a `sh:maxCount`, `sh:uniqueLang` or `sh:qualifiedMaxCount` that used to pass
can fail. SHACL-AF rules whose `sh:condition` reads such a path can fire where
they did not, and scheduled inference materialises what they derive. A
single-hop path reads the same either way, and so does every single-graph run,
which includes every write gate. The `OTS_SHACL_REACH_PROBE` setting that
measured the difference is gone.

A write gate checks the one graph being written, so for a path that crosses
graphs it no longer predicts the dataset run: a write can pass its gate and the
dataset still report the path, or the other way round. Run the dataset's
validation after writes that a cross-graph path depends on.

### How a shapes graph is read

- **Every value of a parameter is a constraint.** A shape with two values of
  `sh:not`, `sh:hasValue`, `sh:pattern` (sharing the one `sh:flags`) or
  `sh:qualifiedValueShape`, or two lists for `sh:and`, `sh:or` or `sh:xone`,
  must satisfy each of them (SHACL §4). Until 2026-10 only the first value was
  read, so a gate let through data that a later value forbids.
- **`sh:deactivated true` works on every shape**: top-level node and property
  shapes, values of `sh:property` (named or blank), and inline shapes under
  `sh:node`, `sh:not`, `sh:and`/`sh:or`/`sh:xone`, `sh:qualifiedValueShape` and
  a rule's `sh:condition`. Every term conforms to a deactivated shape
  (SHACL §2.1.6), so it reports nothing — and `sh:not` of a deactivated shape
  fails for every value.
- **An ill-formed shapes graph fails the run** (a write gate turns that into
  422) rather than skipping what it cannot use. Besides an unparseable
  `sh:sparql` or validator, that covers a value of `sh:property`, or a shape
  typed `sh:PropertyShape`, without a `sh:path`; a shape with more than one
  `sh:path`; a path that is not a well-formed SHACL property path (a literal, a
  blank node that is no path, a sequence or alternative with a member that is
  no path); a SPARQL target (`sh:target [ sh:select … ]`) that does not
  parse, does not project `?this`, or errors when it runs; and, since
  2026-10-06, a `sh:pattern` that is not a regular expression the engine
  evaluates, or `sh:flags` that SPARQL `REGEX` does not have (it used to pass
  every value).
- **`sh:pattern` is an XPath regular expression**, as SPARQL `REGEX` reads it:
  XML Schema 1.0 syntax, where `{` and `}` outside a quantifier are ordinary
  characters (`^({)(.*)(})$` matches a braced string), plus XPath's anchors,
  reluctant quantifiers and flags.

### Literal forms

The store keeps every literal as written, its lexical form and its datatype
([datatypes.md](datatypes.md)), so validation sees exactly the data and the
shapes you stored:

- **`sh:datatype` checks the datatype as written.** A
  `"5"^^xsd:nonNegativeInteger` conforms to `sh:datatype
  xsd:nonNegativeInteger` and violates `sh:datatype xsd:integer`; the range of
  the 12 types derived from `xsd:integer` is checked (`"300"^^xsd:byte` is
  ill-formed), and `xsd:dateTimeStamp` needs a time zone.
- **Flags take the literal `true` only.** `sh:uniqueLang "1"^^xsd:boolean`
  does not activate the constraint (W3C test `core/property/uniqueLang-002`),
  and the same holds for `sh:closed`, `sh:deactivated`,
  `sh:qualifiedValueShapesDisjoint` and `sh:optional`.
- **`sh:hasValue`, `sh:in`, `sh:equals` and `sh:disjoint` compare terms.**
  `sh:hasValue 5` does not match `"05"^^xsd:integer` or `"5"^^xsd:int`;
  `sh:minInclusive` and the other range constraints compare values.

Until the store kept lexical forms (see the changelog), it read the derived
integer types back as `xsd:integer`, `xsd:dateTimeStamp` as `xsd:dateTime` and
`"1"^^xsd:boolean` as `true`, so `sh:datatype` with a derived type rejected
valid data and a `"1"` flag acted as `true`. Data stored then still reads that
way; reload it (`PUT`) to have it checked as written.

### What a run holds in memory

Besides the data it reads, a whole-dataset run holds four things that grow
with the data, and all four count against one memory budget,
`OTS_SHACL_RUN_MEMORY_BYTES`: by default a quarter of the memory limit (the
container's cgroup limit), 1 GiB where none can be detected, never below
64 MiB or above 8 GiB. Runs that overlap share it rather than each taking a
full share.

| What | Without room in the budget |
|---|---|
| **The class sets and focus lists.** The `rdfs:subClassOf*` closure of every class a shape names, the instances of every target class, the focus nodes of every shape. | Never dropped (the targets are read from them). They are counted first, so the index gets what they leave. |
| **The run index.** On the RocksDB snapshot (the accelerator off), a run large enough to pay for it scans each (data graph, predicate) its shapes traverse once into an in-memory adjacency, so a value lookup is a hash probe instead of an index seek. It may fill the budget to three quarters, leaving the rest to the results. | A pair that does not fit is dropped as soon as its scan crosses the budget, what it held is given back, and its lookups go to the store: the same answer, slower. |
| **The closure memo.** The reach sets of `sh:zeroOrMorePath` and `sh:oneOrMorePath` the run computed, so focus nodes on one chain share one walk. | Closures are still computed, not kept. |
| **The results.** | Never dropped. They are counted against the budget, so the closure memo of the same run and the index of an overlapping one make room for them. |

The sizes are estimates from the strings each structure keeps (a long literal
counts in full), checked against the process's anonymous memory on BSBM 10k
([performance.md](performance.md#shacl-run-memory-budget-bsbm-10k-in-4-gib-2026-10-15-x86)).
`OTS_SHACL_RUN_INDEX_MAX_QUADS`, when set, sizes the index in quads instead, as
before 0.8.1; its bytes still count against the budget. A run that held more
than 64 MiB hands the memory it freed back to the system when it ends (glibc
keeps freed memory in its arenas otherwise, and each whole-dataset run started
from the high-water mark of the one before).

A run that did without something logs one line at `info` (at `debug`
otherwise):

```text
SHACL run memory: budget … MiB; class sets and targets … MiB, index … MiB (… quads, … pairs from the store), closure memo … MiB, results … MiB (…); process anon MiB after start …, class sets …, targets …, index …, results …
```

The JSON answer of `POST /api/datasets/{id}/validate` is written result by
result as it goes out, the same bytes as before; it is no longer built as a
value tree and a buffer beside the report, which at 50 000 results held the
report three times over.

## On-Demand Validation

```bash
curl -X POST http://localhost:7878/api/datasets/<dataset_id>/validate \
     -H 'Authorization: Bearer <token>'
```

Response (the keys are snake_case):

```json
{
  "report": {
    "conforms": false,
    "results": [
      {
        "severity": "violation",
        "focus_node": "http://example.org/alice",
        "path": "<http://schema.org/name>",
        "value": null,
        "source_shape": "urn:dataset:my-dataset:shapes#PersonShape",
        "source_constraint": "sh:minCount 1",
        "source_constraint_component": "http://www.w3.org/ns/shacl#MinCountConstraintComponent",
        "message": "Expected at least 1 values, found 0"
      }
    ],
    "results_count": 1,
    "metrics": { "path": "dataset", "duration_ms": 4, "quads": 120, "graphs": 1,
                 "source": "snapshot", "run_index": false }
  },
  "run_id": "<run id>",
  "ran_at": "<timestamp>"
}
```

The JSON fields are display strings: `focus_node` and `value` show an IRI or
a literal's lexical form (no datatype or language tag), `path` is a SPARQL
property path, and `source_constraint` is a short label such as
`sh:minCount 1` (the UI groups results by it).
`source_constraint_component` is the SHACL constraint component IRI.
`message` is the shape's `sh:message` when it has one, else a default text.
A test or partial run answers `"run_id": null, "ran_at": null` and adds
`"test": true` and `"partial"`. The 422 body of a write gate uses the same
snake_case keys (`focus_node`, `source_shape`, `source_constraint`,
`source_constraint_component`). A result of a SPARQL constraint or validator
that declares [result annotations](#result-annotations-shresultannotation-shacl-af-4)
also has an `annotations` list; no other result has the key.

A run validates the dataset's shapes graphs a **unit** at a time: each by
itself, a [requirement profile](#requirement-profiles) together with its base.
Every result names the shapes graph that states its constraint
(`shapes_graph`), the report lists its units (`units`) and `metrics` counts
the focus nodes the run selected (`focus_nodes`):

```json
"units": [
  { "shapes_graph": "urn:dataset:my-dataset:shapes",
    "shapes_graphs": ["urn:dataset:my-dataset:shapes"],
    "role": "base", "focus_nodes": 12, "results_count": 1,
    "conforms": false, "outcome": "does_not_conform" }
]
```

`outcome` is `conforms`, `does_not_conform`, `nothing_checked` or `withheld`.
A unit whose shapes selected no focus node has no result, so its `conforms`
is `true` as it always was, but its `outcome` is `nothing_checked` with a
`note` ("no target matched"): nothing was validated, which is not the same as
data that conforms. A stored run in which no unit checked a node carries
`nothing_checked: true` in the run history
(`GET /api/datasets/{id}/validation/history`,
`POST /api/shacl/validation/latest`), and so does a pipeline run, stored or
test (`POST /api/shacl/pipelines/{id}/run`, `GET …/runs`,
`GET …/runs/{run_id}`, `POST /api/shacl/pipelines/latest`). A
[datasource run](sources.md#runs) whose gates selected no node says it in its
`shacl` summary (`shacl.nothing_checked`), and a
[mapping dry run](sources.md#dry-run) at the top of its answer. The key is
left out of a run that checked something. Every page that shows a run's
verdict (the dataset page, the Validation page, the Studio's overview,
pipelines and results pages, the import pre-validation, a report in the chat
and the datasource page) words such a run as "Nothing was checked", not as a
pass. These fields are additions: `conforms`, `results` and `results_count`
are what they were.

The report RDF the run writes (below) is the W3C form: typed `sh:focusNode`
and `sh:value` terms (datatype and language kept), `sh:resultPath` as a SHACL
path structure (`[ sh:inversePath ex:p ]`, RDF lists for sequences),
`sh:sourceConstraintComponent` as the component IRI, `sh:sourceConstraint` for
`sh:sparql` constraints (the `sh:sparql` node) and expression constraints (the
node expression), the declared `sh:severity` IRI, custom ones included, and
any result annotations.

### What a run reads, and who sees its report

A report carries the focus nodes and values of the graphs it validated, so a
run reads only the dataset graphs the caller may read, by the rule `/sparql`
applies: a private graph only for the dataset's writers, plus graph-ACL read
grants. Admins read every graph. A run that could not read every graph of the
dataset is not official: it is answered as a test run (`"test": true,
"partial": true`), is not recorded, and leaves the dataset's validation status
as it was. An explicit `shapes_graph` in the body must be readable by the same
rule.

An official run is recorded with the graphs it validated, and its report is
written as RDF to `urn:system:reports:dataset:<id>`. That graph is private in
the dataset whenever the run validated a private graph (or a model graph not
everyone may read), and it stays private. `GET …/validation/latest` and
`GET …/validation/runs/<run_id>` return the full report to the dataset's
writers and to callers who may read every graph the run validated; anyone else
gets the run's summary (counts, `conforms`) with `"report": null` and
`"report_withheld": true`.

A report also carries its shapes' messages, paths and shape IRIs, so shapes
follow the same rule. A graph some dataset holds as private shapes only the
runs of who may read it: the dataset's private shapes-role graph, or another
dataset's private graph linked or bound as shapes here. A run that leaves one
out is a test run too. `GET /api/datasets/<id>/shapes` and the form manifest
serve such a graph only to who may read it (`GET …/shapes` answers 404 when
that leaves none). Linking one as a dataset's shapes graph
(`PUT /api/datasets/<id>/shacl`) needs that right too. Its readers may link
it into another dataset all the same: that dataset's runs then use it, and its
own writers need not be allowed to read it. A graph that was private when it
was detached from its dataset, or when its dataset was deleted, counts as one
some dataset holds as private for all of this, whether it is still this
dataset's shapes graph setting or linked from another dataset (see
[Who reads a graph that stays in the store](/docs/datasets#who-reads-a-graph-that-stays-in-the-store)).

The dataset record follows the same rule, for the IRI alone. `shapes_graph_iri`
in `GET /api/datasets`, `GET /api/datasets/<id>` and the answer to
`PUT /api/datasets/<id>` is `null` for a caller who may not read the graph it
names: a viewer or an anonymous caller of a public dataset whose shapes graph
is one of its private graphs, and a writer of a dataset that links another
dataset's private graph they may not read. `shapes_graph_withheld` is `true`
then, and `false` whenever the caller is given the IRI or there is none, so a
client can tell a shapes graph it may not read from no shapes graph at all:
the Validation page shows *Shapes you may not read* and offers no picker that
would link another graph over it. The rest of the record is unchanged
(`shacl_on_write` still says whether writes are validated). The same callers do not find the graph in
`GET /api/shacl/dataset-shape-graphs`, in `GET /api/datasets/<id>/conformance`
(which also leaves a dataset's own private graphs out of `graphs` and
`reasoning_sources`), or as the dataset's `dct:conformsTo` in the DCAT
catalogue. When the private flags cannot be read, nobody but an admin is shown
to be a reader.

A client that saves the on-write setting sends back the `shapes_graph_iri` it
read. So that a writer who was served `null` does not unlink a graph they were
never shown (and leave the gate on with nothing to check against),
`PUT /api/datasets/<id>/shacl` from such a writer leaves the link as it is when
the request names no graph. An empty string unlinks it; from a caller who
reads the graph, `null` does too, as before.

So a stored run also records the shapes graphs it used, and its full report
is withheld from anyone but an admin who may not read one of them that some
dataset holds as private when they ask, the dataset's writers included. An
official run shaped by another dataset's private graph writes no report
graph, and clears the last one. Making a graph private
(`PATCH /api/datasets/<id>/graphs` with `"private": true`) takes the report
graphs on it along: a dataset whose latest official run validated the graph,
or was shaped by it, has its report graph made private when it holds the
graph and cleared when it does not.

---

## Requirement profiles

A **requirement profile** is a small shapes graph on top of a base shapes
graph. It says, for one purpose (a report, a process, a data delivery), which
properties of which classes are required. It restates node shapes of the base
by the same IRI and gives them property shapes with a path and a cardinality:

```turtle
# Base shapes graph <http://example.org/shapes/base>
shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;
    sh:property [ sh:path ex:name ; sh:datatype xsd:string ; sh:maxCount 1 ] .

# Profile graph <http://example.org/shapes/profile/asset-list>
<http://example.org/shapes/profile/asset-list> a owl:Ontology ;
    owl:imports <http://example.org/shapes/base> ;
    dct:title "Asset list"@en .
shape:Bridge a sh:NodeShape ;                             # the same shape IRI
    sh:property [ sh:path ex:name   ; sh:minCount 1 ] ,   # required here
                [ sh:path ex:length ; sh:minCount 0 ] .   # relevant here, not required
```

`sh:minCount 1` or more makes a property required; `sh:minCount 0` says the
property is relevant for this purpose without requiring it, and is never a
violation. One base can carry any number of profiles.

A profile usually names no target: the target is on the base shape. Validated
by itself it selects no focus node, reports nothing and would read as
conforming. So a profile is validated **together with its base, as one shapes
graph**: the restated shape is then one shape with the base's targets, the
base's property shapes and the profile's. That is how SHACL reads a shapes
graph with what it imports (SHACL §3.1). A profile may also be self-contained
(it repeats the target and restates the base's named property shapes): it
gives the same results, by itself or with its base.

### What counts as a profile

A shapes graph is a profile of base `B` by what it says and holds, never by
its name:

1. it says so in the W3C Profiles Vocabulary: `?p prof:isProfileOf <B>`, where
   `?p` is the graph itself, or a `prof:Profile` or `owl:Ontology` it declares;
2. it declares `owl:imports <B>`, and `B` holds shapes;
3. it says neither, but every node shape in it is also a node shape, by the
   same IRI, of another shapes graph at hand, that graph gives at least one of
   them a target, and the graph itself adds only property shapes with a path
   and a cardinality (`sh:minCount`, `sh:maxCount`, with `sh:message`,
   `sh:severity`, `sh:name`, `sh:description`, `sh:order`, `sh:group`,
   `sh:deactivated` at most): no target, no value rule.

`<B>` in 1 and 2 is a graph by that name, or a graph at hand whose ontology
has that IRI (`<B> a owl:Ontology`, or `owl:versionIRI <B>`). A name that
resolves to no shapes graph is ignored: an import of a vocabulary is not a
base. The base of a base is followed the same way, and graphs that import
each other end the walk.

Not read as base and profile: two versions of one base loaded side by side
(each names its own targets), two profiles of one base (neither gives the
shapes a target), and a graph of shapes that another graph only refers to
through `sh:node`.

### How a profile is reported

```json
"results": [
  { "focus_node": "http://example.org/id/south",
    "path": "<http://example.org/def/name>",
    "source_constraint_component": "http://www.w3.org/ns/shacl#MinCountConstraintComponent",
    "shapes_graph": "http://example.org/shapes/profile/asset-list", "…": "…" }
],
"units": [
  { "shapes_graph": "http://example.org/shapes/base",
    "shapes_graphs": ["http://example.org/shapes/base"],
    "role": "base", "focus_nodes": 3, "results_count": 1,
    "conforms": false, "outcome": "does_not_conform" },
  { "shapes_graph": "http://example.org/shapes/profile/asset-list",
    "shapes_graphs": ["http://example.org/shapes/profile/asset-list",
                      "http://example.org/shapes/base"],
    "role": "profile", "title": "Asset list", "focus_nodes": 3,
    "results_count": 1, "conforms": false, "outcome": "does_not_conform" }
]
```

- A unit is a shapes graph by itself (`role: base`) or a profile with its
  base (`role: profile`; `shapes_graphs` lists what was read as one, the
  profile first; `title` is its `dct:title` or `rdfs:label`).
- Every result names the graph that states its constraint in `shapes_graph`:
  the profile, or its base.
- A constraint of the base is reported **once**, in the base's own unit, not
  again under every profile. A profile's `results_count` and `conforms` are
  about what the profile adds. When the base is no shapes graph of the run
  itself (an explicit `shapes_graph` that is a profile), its results come
  with the profile's unit, still named as the base's.
- `focus_nodes` counts the nodes selected by the shapes the unit's own graph
  states. A unit that selected none is `nothing_checked`.
- A shape that carries several `sh:minCount` or `sh:maxCount` values (a
  profile restating a named property shape of its base with its own
  cardinality) is held to all of them: the highest `sh:minCount`, the lowest
  `sh:maxCount`.

The merged report is otherwise what it was: results in the order of the
units, `conforms` when there is none.

### Where the base is looked for

- **`POST /api/datasets/<id>/validate`**: among the dataset's shapes graphs
  and the graphs of the model version it conforms to. A base a profile names
  outside those is used when the caller may read it. An explicit
  `shapes_graph` in the body that is a profile gets its base the same way.
- **Pipelines**: among the shape graphs the pipeline composes. A pipeline
  reads no shapes graph it does not name: a profile composed without its base
  is validated alone, and its unit says that nothing was checked.
- **Write gates of a dataset** (the validation-layer bindings on a graph and
  its dataset, which is how a graph with role `shapes` gates writes, and the
  dataset's `shacl_on_write` shapes graph): within the gate's reach, which is
  the shape graphs bound to the written graph and its dataset, the dataset's
  own graphs, the model version it conforms to when anyone may read that
  model, and graphs anyone may read. So a bound profile is read with its
  base whether or not the base is bound too. When a bound profile, or the
  `shacl_on_write` shapes graph, is a profile of a shapes graph outside that
  reach, the gate cannot be evaluated and refuses the write (422), like any
  gate that cannot: bind the base, add it to the dataset, or remove the
  profile's binding. A write gate reads on the dataset's behalf, not on the
  writer's: that a writer may read the base does not put it within reach.
- **A datasource dry-run** (`POST /api/sources/<id>/dry-run`,
  [sources](sources.md#dry-run)): among the shapes graphs that apply to the
  sample (the request's, the mapping's or the model version's). A base a
  profile names outside those is used when the caller may read it, by the
  rule that decides which shapes graphs a dry run may be shaped by.
- **A datasource run and the promotion of a kept candidate**, for the
  mapping's own shapes graph: among the graphs and shapes graphs of the
  dataset the run feeds and the graphs of the model version that dataset
  conforms to, as far as whoever started the run may read them, and a base
  the profile names outside those when they may read it. The dataset's own
  write gates, which the candidate meets too, keep their reach (above).
- **Repair** (`POST /api/datasets/<id>/repair`, [repair](repair.md)): as
  `validate` does, for the dataset's shapes graphs and for an explicit
  `shapes_graph`. The sandbox is validated a unit at a time and the shapes
  are compiled a unit at a time, so what a profile requires is repaired
  where a rule can supply it.

A caller never learns of a base they may not read. On `validate`, a profile
whose base is not theirs to read is **not validated at all**, never without
its base: its unit is `"outcome": "withheld"`, the run is partial (a test
run, not recorded) and nothing of the base is in the answer. A stored run
that used a base from outside the dataset's own shapes graphs goes in full
only to those who may read that base too. When not everyone may read such a
base, the run writes no report graph and clears the last one; a base in the
model version the dataset conforms to makes the report graph private
instead, as that model's graphs do for any run.

The other paths keep the same rule. A dry-run leaves such a profile out
with a warning. A repair neither validates nor compiles it, and its
proposal is `partial`. A datasource run cannot evaluate its gate and fails,
as a run does for any gate that cannot be evaluated, rather than promote a
candidate checked against a profile without its base.

### Listing profiles

`GET /api/shacl/profiles` gives the profiles in one scope, each read against
its base, so a client can show what a profile asks for without reading the
shapes itself:

```bash
# The profiles of a dataset: among its shapes graphs, and the graphs of the
# model version it conforms to
curl "http://localhost:7878/api/shacl/profiles?dataset=bridges"

# The profiles of a model version (no version: the latest published one)
curl "http://localhost:7878/api/shacl/profiles?model=m1&version=1.0"
```

```json
{ "dataset": "bridges",
  "profiles": [
    { "graph_iri": "http://example.org/shapes/profile/asset-list",
      "title": "Asset list", "description": null, "version": "1.2",
      "source": "dataset",
      "profile_of": ["http://example.org/shapes/base"],
      "withheld": false,
      "classes": [
        { "class": "http://example.org/def/Bridge",
          "shape": "http://example.org/shapes/base#Bridge",
          "label": "Bridge",
          "properties": [
            { "path": "http://example.org/def/length", "label": null,
              "min": 0, "max": null, "required": false, "in_base": false,
              "base": null },
            { "path": "http://example.org/def/name", "label": "name",
              "min": 1, "max": null, "required": true, "in_base": true,
              "base": { "min": null, "max": 1,
                        "datatype": "http://www.w3.org/2001/XMLSchema#string",
                        "node_kind": null } } ] } ],
      "findings": [
        { "code": "path_not_in_base",
          "shape": "http://example.org/shapes/base#Bridge",
          "path": "http://example.org/def/length",
          "message": "The base shape does not list this path." } ] } ] }
```

- `title`, `description` and `version` are what the profile graph says of
  itself (`dct:title` or `rdfs:label`, `dct:description` or `rdfs:comment`,
  `owl:versionInfo`), `null` when it does not. `lang=` picks the language of
  titles and labels (default `en`).
- `source` is `dataset` for a shapes graph of the dataset and `model` for a
  graph of a model version. `profile_of` is the base the profile names or
  restates.
- `classes` has one entry per shape and class. The **class** is the one the
  shape's target names, in the profile or in its base: `sh:targetClass`, an
  implicit class shape, or a SPARQL target whose query is the one pattern
  `?this <predicate> <Class>` (then with `class_predicate`, the predicate
  that is not `rdf:type` with its subclasses) or the path
  `?this rdf:type/rdfs:subClassOf* <Class>`. For any other target `class` is
  `null` and the shape is given by its IRI: a class is never guessed.
- Per path: `min` and `max` are the profile's own `sh:minCount` and
  `sh:maxCount`; `required` is `min` ≥ 1, so a path with `sh:minCount 0` is
  listed as relevant and not required. `in_base` says whether the base shape
  lists the path, and `base` gives the base's own `min`, `max`, `datatype`
  and `node_kind` for it. `path` is the predicate IRI, or the path in SPARQL
  syntax when it is not a single predicate. `label` is the `sh:name` of the
  shape or property shape, else the `rdfs:label` or `skos:prefLabel` of the
  class or property in the profile, its base or the model graphs in scope.
- With `unasked=true` each class also has `unasked`: the paths the base
  shape lists that the profile does not ask for, each as
  `{ "path": …, "label": …, "base": { … } }`. Together with `properties`
  that is every property of the class the base knows, which is what a table
  of properties against profiles needs. Without the parameter the key is
  left out.
- `findings` says what does not line up with the base:

  | `code` | Meaning |
  |---|---|
  | `shape_not_in_base` | The profile states a node shape the base does not, and gives it no target: it selects no node. |
  | `path_not_in_base` | The base shape does not list this path. |
  | `min_count_below_base` | The profile's `sh:minCount` is lower than the base's, which still holds (`profile`, `base`: the two values). |
  | `max_count_above_base` | The profile's `sh:maxCount` is higher than the base's, which still holds. |
  | `no_resolvable_target` | The shape has no target, or none that names a class. |

The route is a read like any other. It answers without a token for what
anyone may read; a dataset or model the caller may not see is `404`; a graph
they may not read is not listed; and a profile whose base they may not read
is listed with `"withheld": true` and empty `profile_of`, `classes` and
`findings`, so nothing of the base reaches them.

### Completeness for a profile

`GET /api/datasets/<id>/profiles/completeness?profile=<graph iri>` counts how
complete the data is for one profile of the dataset:

```bash
curl "http://localhost:7878/api/datasets/bridges/profiles/completeness?profile=http%3A%2F%2Fexample.org%2Fshapes%2Fprofile%2Fasset-list"
```

```json
{ "dataset": "bridges",
  "profile": "http://example.org/shapes/profile/asset-list",
  "title": "Asset list",
  "profile_of": ["http://example.org/shapes/base"],
  "partial": false,
  "classes": [
    { "class": "http://example.org/def/Bridge",
      "shape": "http://example.org/shapes/base#Bridge", "label": "Bridge",
      "instances": 4, "complete": 2,
      "properties": [
        { "path": "http://example.org/def/length", "label": null,
          "min": 0, "required": false, "filled": 2 },
        { "path": "http://example.org/def/name", "label": "name",
          "min": 1, "required": true, "filled": 2 } ] } ],
  "missing": {
    "total": 2, "limit": 50, "offset": 0,
    "items": [
      { "instance": "http://example.org/id/south",
        "class": "http://example.org/def/Bridge",
        "shape": "http://example.org/shapes/base#Bridge",
        "paths": ["http://example.org/def/name"] } ] } }
```

- `instances` counts the nodes of the class, subclasses included
  (`rdfs:subClassOf` in the dataset's graphs and in the model version it
  conforms to). `complete` counts those that miss no required value.
- `filled` counts the instances with at least `min` values for the path, or
  at least one for a path with `sh:minCount 0`.
- `missing` is a page of the instances that have fewer values than a required
  path asks for, each with the `paths` it misses, in the order of the
  classes and then by IRI. `limit` (default 50, at most 500) and `offset`
  page it; `class=` and `path=` narrow it to one class or to the instances
  that miss one path. `total` is the number under those filters; the counts
  per class do not change with them.
- A shape whose target names no class is listed with `"class": null` and
  `"instances": null`: nothing is counted for it.

This is a count, not a validation run. It records no run, writes no report
graph and changes no status, and it reads the values of the paths the
profile lists and nothing else, so it stays fast on a large dataset: it says
whether a value is there, not whether the value is valid. `POST …/validate`
does that.

The count covers the dataset graphs the caller may read; `"partial": true`
says the dataset holds graphs they may not. `profile` must be a profile that
`GET /api/shacl/profiles?dataset=<id>` lists for the caller; any other graph
is `404`, and a profile whose base is not theirs to read is `403`.

### One instance against the profiles

`GET /api/datasets/<id>/profiles/instance?instance=<iri>` reads one node of
the dataset against every profile of the dataset, for a page about that node:

```bash
curl "http://localhost:7878/api/datasets/bridges/profiles/instance?instance=http%3A%2F%2Fexample.org%2Fid%2Fsouth"
```

```json
{ "dataset": "bridges",
  "instance": "http://example.org/id/south",
  "partial": false,
  "profiles": [
    { "profile": "http://example.org/shapes/profile/asset-list",
      "title": "Asset list",
      "profile_of": ["http://example.org/shapes/base"],
      "withheld": false,
      "complete": false,
      "classes": [
        { "class": "http://example.org/def/Bridge",
          "shape": "http://example.org/shapes/base#Bridge", "label": "Bridge",
          "complete": false,
          "properties": [
            { "path": "http://example.org/def/length", "label": null,
              "min": 0, "required": false, "filled": true },
            { "path": "http://example.org/def/name", "label": "name",
              "min": 1, "required": true, "filled": false } ] } ] } ] }
```

- `classes` lists the shapes of the profile the node belongs to: it is typed
  with the class or with a subclass of it, as the completeness count reads
  membership. A profile that is not about the node has `"classes": []` and
  `"complete": null`.
- `filled` is `true` when the node has at least `min` values for the path (at
  least one for a path with `sh:minCount 0`). `complete` is `true` when no
  required path is short, per shape and for the profile as a whole.
- A blank node is named as `_:label`, the way the store lists it.
- A profile whose base the caller may not read is listed with
  `"withheld": true`, no classes and `"complete": null`.

Like the completeness count it reads values and records nothing: it reads
the statements of this one node, so it does not grow with the dataset.
`partial` and the access rules are those of the completeness route.

### Term alignment

A profile can be written in other terms than the data: a profile on a
reference model, data in a local model. With `align=skos`, the routes above
let a class or a path of the profile match a class or property of the data
that a model graph in scope links to it, in either direction, with one of:

- `skos:exactMatch`, `skos:closeMatch`, `owl:sameAs`;
- `owl:equivalentProperty` (properties) or `owl:equivalentClass` (classes).

The model graphs in scope are the graphs of the model version (the one asked
for, or the one the dataset conforms to) and the dataset's graphs with role
`model`, `vocabulary` or `linkset`. Every aligned match is reported as one:

```json
{ "path": "http://example.org/def/name", "min": 1, "required": true,
  "filled": 3,
  "aligned": [ { "term": "http://example.org/local/naam",
                 "via": "skos:closeMatch", "filled": 1 } ] }
```

`skos:relatedMatch`, `skos:broadMatch`, `skos:narrowMatch` and the
`skos:broader` / `skos:narrower` hierarchy are never followed: a related,
broader or narrower term is another term. Links are followed one step.
Without `align=skos` nothing is aligned and no `aligned` key appears.

Alignment is for display and for the completeness count. **Validation does
not use it**: a validation run checks the data against the paths the shapes
state.

### Profiles in listings and downloads

- `GET /api/datasets/<id>/graphs` gives a profile graph an additional
  `profile_of`, the graphs of its base (an empty list when the caller may not
  read them). Its `graph_role` stays `shapes`, and every other entry is
  unchanged.
- `GET /api/models/<id>/versions` and `…/versions/<ver>` list the graphs of a
  version that are profiles in `sub_graph_profiles`, each as
  `{ "graph_iri": …, "profile_of": [ … ] }`. The key is left out for a
  version without a profile; `sub_graphs` is unchanged.
- `GET /api/models/<id>/versions/<ver>/data` merges the sub-graphs of a
  version into one graph. A base and a profile state the same shape IRIs, so
  merged they cannot be told apart. `graphs=named` keeps them apart: with
  `format=trig` (the default) or `format=nquads`, each sub-graph is written
  as its own named graph, under the IRI the version lists it by. With another
  format it answers `400`. Without the parameter the answer is the merged one
  it always was.

  ```bash
  curl "http://localhost:7878/api/models/m1/versions/1.0/data?graphs=named&format=trig"
  ```

### Profiles in the interface

The web interface shows profiles on top of the routes above. A dataset or a
model without a profile looks as it did.

- **Model viewer, classes.** For a version that carries profiles, the class
  panel has one column per profile next to the attributes and relations of a
  class, with a mark per property: required, optional (relevant, not
  required) or not asked. What a profile asks of a class it asks of its
  subclasses too. The picker above the class tree narrows the tree and the
  panel to what one profile asks. A property a profile asks for that the
  panel does not list for the class is shown under it; when the base shape
  does not list it either, it carries a warning. The viewer reads such a
  version with `graphs=named` and leaves the profile graphs out of the model
  it draws, so the shapes a profile restates do not show as shapes of the
  model. The raw views (triples, graph) still show everything.
- **Dataset page.** "Effective shapes" lists each profile under its base
  instead of beside it, with the result of its unit in the report on screen:
  conforms, does not conform, nothing was checked, or not validated.
  "Completeness" has, per profile, a bar per class for the share of required
  values that are filled. A class opens to its properties, and a required
  property to the instances that miss it, each a link to the triple browser
  on that instance. These are the counts of the completeness route, not a
  validation run.
- **Properties by profile** (`/datasets/<id>/profiles` and
  `/models/<id>/profiles?version=<ver>`, linked from the dataset page and
  the model pages). For one class: a row per property of the base shape and
  a column per profile, each cell required, optional or not asked. The rows
  can be narrowed to the properties at least one profile asks for, or to the
  ones every profile shown asks for, and the cells on screen download as CSV.
- **Shape graph editor.** A shape graph that is a profile in a dataset
  (opened from the dataset page, or bound to a dataset) opens as an overlay
  on its base instead of as shapes without a target: each entry next to the
  base property it restricts, the cardinality and type of the base read-only,
  the minimum and maximum of the profile editable, and the findings of the
  listing on the row they concern. The Turtle source stays one tab away.
- **Resource page.** For an instance, the "Model and data" card has, for
  each dataset that holds it, one line per profile that is about it:
  complete, or the required properties that are missing.

---

## Validation on Write

When `shacl_on_write` is `true` on a dataset and a `shapes_graph_iri` is configured, every `PUT` or `POST` to `/store?graph=<graph-iri>` that targets a graph belonging to the dataset is validated before the write is committed.

If validation fails, the write is rejected with **422 Unprocessable Entity** and the JSON report is returned. The store is not modified. A report names the gate's shapes, their paths and messages: when the shapes that refused the write include a graph some dataset holds as private that the writer may not read, the 422 says only that the write does not conform, and by how many results. The same holds for every write gate below, and for bulk import.

The gate fails **closed**: a gate that cannot be evaluated refuses the write with the same 422 and a report naming the cause, never a 204. That covers a shapes graph that cannot be read or copied, a validation-engine error, and an ill-formed shapes graph — in particular a `sh:sparql` constraint whose `sh:select` does not parse (or errors at evaluation) is a violation of the focus node, not a constraint that silently never fires, and a property shape without a usable `sh:path` or a SPARQL target that fails refuses the write rather than being skipped (see [How a shapes graph is read](#how-a-shapes-graph-is-read)). Loading such a shapes graph for on-demand validation fails with an error for the same reason.

### Enable via API

```bash
curl -X PUT http://localhost:7878/api/datasets/<dataset_id> \
     -H 'Authorization: Bearer <token>' \
     -H 'Content-Type: application/json' \
     -d '{"shacl_on_write": true}'
```

### Example: valid write succeeds

```bash
curl -X PUT 'http://localhost:7878/store?graph=http://example.org/people' \
     -H 'Authorization: Bearer <token>' \
     -H 'Content-Type: text/turtle' \
     -d '@prefix schema: <http://schema.org/> .
         <http://example.org/alice> a schema:Person ;
             schema:name "Alice" .'
# → 204 No Content
```

### Example: invalid write is rejected

```bash
curl -X PUT 'http://localhost:7878/store?graph=http://example.org/people' \
     -H 'Authorization: Bearer <token>' \
     -H 'Content-Type: text/turtle' \
     -d '@prefix schema: <http://schema.org/> .
         <http://example.org/alice> a schema:Person .'
         # missing required schema:name

# → 422 Unprocessable Entity
# {"error":"SHACL validation failed","conforms":false,"results":[...]}
```

### How the write gates combine

Three things can gate a write to a graph: SHACL Studio pipelines with `gate_writes` whose scope covers it, validation-layer bindings on the graph or its dataset (both [below](#the-validation-layer-bindings)), and this per-dataset `shacl_on_write` flag. They are not alternatives and none overrides another: every write path (Graph Store `PUT`/`POST`, validate-and-commit, bulk import, RDF Patch, repair proposals) runs all of them in **one pass** over the graph as it will be after the write, staged once, in this order:

1. `gate_writes` pipelines, each at its own severity threshold;
2. validation-layer bindings, at the `Violation` threshold;
3. the dataset's `shacl_on_write` shapes graph, which refuses on **any** result, whatever its severity (the report must conform).

Each gate reads a [requirement profile](#requirement-profiles) together with its base, as one shapes graph, so a write is checked against what the profile requires: a pipeline when it composes both, the bindings and the dataset gate when the base is within their [reach](#where-the-base-is-looked-for). A profile validated by itself selects no node, so before this a bound profile let every write through; now it can refuse one.

The write lands only when every gate passes. When several would refuse it, the 422 carries the report of the first in this order, so fixing that one may reveal the next. Each gate is evaluated once per write; a shapes graph named by more than one gate is still checked by each, at that gate's own threshold. Every run of the dataset gate, passing or not, is kept in the dataset's report history as an `on-write` report.

A datasource run into a dataset, and the promotion of a kept candidate after review, meet the same gates in the same order, over the candidate graph before it joins the dataset ([sources](sources.md)). There every gate is evaluated rather than only up to the first refusal: the results of each gate that refuses go into the run's report and open review items, so one refusal shows them all. The run keeps its own record of the outcome, not an `on-write` report. The mapping's own shapes graph is validated first, as a unit: a requirement profile together with its [base](#where-the-base-is-looked-for). A run that passed because every gate checked nothing (its shapes, for a profile the shapes it restates, selected no node of the candidate) says so: `"nothing_checked": true` in its `shacl` summary.

### The report history

`GET /api/datasets/<id>/validation-reports` lists the dataset's report history, newest first: one record per run of the dataset gate (`"source": "on-write"`, with the graph written as `data_ref` and the gate's shapes graph as `shapes_ref`) and one per validate-and-commit (`"source": "platform"`, `"data_ref": "inline"`, with the `version` the commit cut). `GET …/validation-reports/<report_id>` returns one record with its body, `report_ttl`: for the gate its verdict and number of results (the results themselves go to the writer, in the 422), for a commit the validator's report.

A record names the graphs it is about, and a commit's report is about the data committed. So who gets a record follows the rule for a stored run's report ([above](#what-a-run-reads-and-who-sees-its-report)), asked when the record is read:

- an admin gets every record;
- nobody else gets a record whose shapes graph some dataset holds as private and they may not read, the dataset's writers included (a shapes graph linked from another dataset need not be theirs to read);
- the dataset's writers get every other record;
- anyone else gets a record only when they may read every graph it validated, by the rule `/sparql` applies. For a gate's record that is the graph written; for a commit's, every graph its version was cut from. A commit's record whose version is gone goes to writers only.

A record the caller does not get is left out of the listing and answers 404 by id, as one that does not exist: it is not served with the two names blanked, because what would be left (that a write to some graph was checked, when, and with what outcome) is about that graph too. So a caller who cannot write the dataset, an anonymous caller of a public dataset included, sees no record about one of its private graphs, and making a graph private takes the records about it out of what they are listed.

### What a gate validates

A `PUT` and a validate-and-commit replace the graph, so the gates validate the payload, which is the graph's whole future; a bulk import's gates validate the imported quads. A `POST`, an RDF Patch and a repair apply change part of a graph. For these the gates do not copy the graph: they work out from the shapes which nodes the write can affect, and validate those nodes against the graph as it will be, staging only the write's triples and what those nodes read. A 1 000-quad `POST` into a large graph costs about what validating its own nodes costs, not a copy of the graph ([#534](https://github.com/philipperenzen/open-triplestore/issues/534); figures in [performance](performance.md)).

A node can be affected when the write adds or removes a triple about it, makes it a target or stops it being one (`sh:targetClass` through its `rdf:type`, `sh:targetSubjectsOf`, `sh:targetObjectsOf`), or reaches a changed triple through what its shapes read: a property path (inverse and sequence paths, alternatives and `sh:zeroOrMorePath`/`sh:oneOrMorePath` included), `sh:class` on its value nodes, nested `sh:node`, `sh:property` and `sh:qualifiedValueShape` shapes, the logical constraints, `sh:closed`, and `sh:equals`, `sh:disjoint`, `sh:lessThan` and `sh:lessThanOrEquals`. Removing `ex:x a ex:Person` affects every node whose `sh:class ex:Person` reaches `ex:x`; adding a third `ex:memberOf ex:t1` affects `ex:t1` under a shape that counts `[ sh:inversePath ex:memberOf ]`.

The gates copy the whole graph instead, as they used to, when that cannot be bounded:

- a shape uses a SPARQL constraint (`sh:sparql`) or a SPARQL target, a SHACL-AF constraint component or a node expression (`sh:expression`), or refers back to itself through `sh:node` or a logical constraint;
- a shapes graph declares `sh:entailment`;
- the write adds or removes an `rdfs:subClassOf` triple while a shape uses `sh:targetClass` or `sh:class`;
- the graph written holds one of the gates' shapes graphs;
- finding the affected nodes and what they read takes more reads of the graph than it holds quads (and at least 100 000).

What the gates report is what validating the whole graph says about the affected nodes. A graph that conformed before the write, as one written only through its gates does, is therefore judged exactly as before. A graph that already holds violations (written through SPARQL Update, or before the gate or its shapes existed) used to have every `POST` and patch refused until all of them were repaired; now a write is refused only when a node it can affect does not conform, and the 422 and the dataset gate's `on-write` report list those nodes only. Run the pipeline, or `POST /api/datasets/{id}/validate`, to see the whole graph.

### Limitations

These apply to every write gate: this per-dataset `shacl_on_write` gate, and the SHACL Studio gates below (validation-layer bindings and pipelines with `gate_writes`).

- Writes are validated on Graph Store `PUT` and `POST` (`/store`), bulk import (`/api/import/bulk`) and `POST /api/datasets/validate-and-commit`.
- SPARQL Update (`/sparql`, `/sparql/batch`) is still not validated, Studio gates included: an update can write data that a gate would refuse on `/store`. To keep a gated graph valid, write it through one of the paths above, or run the pipeline (or `POST /api/datasets/{id}/validate`) after the update.
- Only graphs a gate covers are validated: graphs registered to the dataset, graphs that carry a binding, and graphs in a gating pipeline's scope. Writes to other graphs pass through unchecked.

---

## SHACL Studio — shape graphs, the validation layer & meta-validation

The Studio (under `/shacl` in the UI) generalises the per-dataset gate above into reusable **shape graphs**, an RDF **validation layer**, **pipelines**, and **meta-validation**. The concepts live in styleguide §5.4–5.6; this section is the API surface.

### The validation layer (bindings)

A *binding* links a target to a shape graph, stored as RDF in the system graph `urn:system:validation-layer` (`<target> ots:validatedBy <shape-graph graph>`, mirrored as `dct:conformsTo`). A target is a **dataset** (`{base}/dataset/{id}`), a **named graph** (its own IRI), or a **shape graph** (its `graph_iri`, for meta-validation). `kind` is one of `dataset` | `graph` | `shapegraph`.

```bash
# List bindings for a target (or reverse — for a shape graph — with ?shape_graph_id=…)
curl 'http://localhost:7878/api/shacl/bindings?target_kind=graph&target_id=http://example.org/graph/cities' \
     -H 'Authorization: Bearer <token>'

# Create a binding — attach a shape graph to a graph (idempotent)
curl -X POST http://localhost:7878/api/shacl/bindings \
     -H 'Authorization: Bearer <token>' -H 'Content-Type: application/json' \
     -d '{"target":{"kind":"graph","id":"http://example.org/graph/cities"},"shape_graph_id":"<shape_graph_id>"}'

# Remove a binding (same body)
curl -X DELETE http://localhost:7878/api/shacl/bindings \
     -H 'Authorization: Bearer <token>' -H 'Content-Type: application/json' \
     -d '{"target":{"kind":"graph","id":"http://example.org/graph/cities"},"shape_graph_id":"<shape_graph_id>"}'
```

Writing a binding requires write access to the target (a graph binding uses the same ACL as a Graph Store write); the change is recorded in the shape graph's commit history.

Bindings are keyed by IRI, and a dataset id is a slug of its name that is free again once the dataset is deleted. So deleting a dataset, or the organisation that owns it, removes the dataset's bindings and those of every graph the delete removes from the store: a dataset created later under the same name, or a graph written again under a removed graph's name, starts with none. A graph the delete keeps in the store keeps its bindings, which travel with it. Bindings left by a dataset deleted on release 0.8.1 or earlier still apply to the next dataset of that name; `POST /api/admin/versions/sweep` removes them (see [Versioning](/docs/versioning)).

### Shapes inherited from graphs

Shapes attached to a **named graph travel with it**: any dataset that mounts the graph is validated against them, with no per-dataset wiring. A dataset's *effective* shapes are its own bindings ∪ the bindings of every graph it contains — and that effective set is what gates writes, runs in pipelines, and appears in the form-manifest. Inspect it:

```bash
curl http://localhost:7878/api/datasets/<dataset_id>/effective-shapes \
     -H 'Authorization: Bearer <token>'
```

A binding **gates on its own**: a write to a graph (or to any graph of a dataset) that carries a binding is validated and rejected with **422** exactly like the legacy `shacl_on_write` gate, even when no pipeline references it.

### Discovering & composing shapes

A shape graph *is* a named graph of SHACL, so the **Shapes catalog** sweeps every non-system graph the caller may read — including shapes embedded in data graphs ("joined with instance data") — for `sh:NodeShape` / `sh:PropertyShape` subjects. It is graph-first: without `?graph=` it lists the graphs holding shapes, with counts; `?graph=<iri>` returns one graph's shapes:

```bash
curl http://localhost:7878/api/shacl/shapes -H 'Authorization: Bearer <token>'
# → { graphs: [{ graph, node_count, property_count, total,
#                registered, shape_graph_id?, shape_graph_name? }, …] }
curl "http://localhost:7878/api/shacl/shapes?graph=<url-encoded iri>" -H 'Authorization: Bearer <token>'
# → { graph, shapes: [{ graph, shape, kind:"node"|"property", label?, target_classes, path?,
#                       registered, shape_graph_id?, shape_graph_name? }, …] }
```

A graph registered in the Library is listed to whoever the Library shows its entry to. Any other graph is listed only to a caller who may read it by the rule `/sparql` applies — dataset visibility (a private graph only for its dataset's writers) plus graph-ACL read grants; admins read every graph — and `?graph=` on any other graph answers 403.

**Compose** — copy picked shapes (each with its full blank-node closure) into a shape graph (create an empty one first, or pick an existing one):

```bash
curl -X POST http://localhost:7878/api/shacl/shape-graphs/<shape_graph_id>/import-shapes \
     -H 'Authorization: Bearer <token>' -H 'Content-Type: application/json' \
     -d '{"shapes":[{"source_graph":"urn:shapes:other","shape":"http://ex/PersonShape"}]}'
```

**Register in place** — adopt a pre-existing shapes-bearing graph as a Library shape graph without copying (idempotent; returns the existing record, to a caller who may see it, if already known). The caller becomes the entry's owner, and owners edit the graph in place. So registering needs the right to change the graph, not only to read it: an admin, a graph-ACL write grant, write access to a dataset that holds the graph (in its namespace or registered to it), or write access to the registry entry holding it. Graphs named `urn:shapes:…` are registered only by admins:

```bash
curl -X POST http://localhost:7878/api/shacl/register-shape-graph \
     -H 'Authorization: Bearer <token>' -H 'Content-Type: application/json' \
     -d '{"graph_iri":"http://example.org/graph/my-shapes","name":"My shapes"}'
```

Every Studio write checks that right again: save, restore, import shapes, and a visibility change of an adopted graph. Managing a Library entry is enough on its own only for a graph the Studio minted for it (`urn:shapes:…`). So a dataset's shapes graph is edited in the Studio by the members who may write the dataset, not by an org viewer, as with `PUT /api/datasets/{id}/shapes`.

A dataset's shapes graph is adopted into the Library in place when the dataset is validated or imported into, or when its shapes graph or graph roles change. The entry takes the dataset's visibility, except for a graph the dataset holds as private, whose entry is `private`. An entry's visibility does not decide who reads a private graph, however: an entry of a graph some dataset holds as private is shown to, and worked on by, only those who may read that graph by the `/sparql` rule (its dataset's writers, graph-ACL read grants, admins). That covers the entry, its Turtle, revisions and clone, the Library list, bindings, effective shapes, the catalogue and pipelines. It holds for an entry made before the graph was marked private, too, and marking the graph public again gives the entry back. A graph that was private when it was detached from its dataset, or when its dataset (or the dataset's organisation) was deleted, stays one: its entry is still shown only to those who may read the graph, which no longer includes the dataset's writers, until a dataset holds the graph again (see [Who reads a graph that stays in the store](/docs/datasets#who-reads-a-graph-that-stays-in-the-store)).

Impact — *what data a shape graph is applied to* — is the reverse binding lookup: `GET /api/shacl/bindings?shape_graph_id=<shape_graph_id>` → `{ shape_graph_id, targets: [ …IRIs ] }`.

### Pipelines & targets

A pipeline is a saved, runnable validation. Its scope is a set of **targets** — any mix of datasets, graphs, and shape graphs — plus composed shape graphs, a severity threshold, and triggers (manual, on-write, cron). When `gate_writes` is set, writes covered by the pipeline are gated. See `POST /api/shacl/pipelines`; the request body's `targets` is an array of `{ "kind": "dataset"|"graph"|"shapegraph", "id": "…" }`.

**Run on write** (`trigger_on_write`) needs the [change log](/docs/versioning) (`OTS_CHANGE_CAPTURE_ENABLED=on`): a few seconds after a write to one of the pipeline's data graphs the pipeline runs, recorded as `triggered_by: "write"`. When it can, the run covers only the nodes the write touched — the subjects of the changed statements, the nodes they point at, and the nodes pointing at them — and merges the result into the pipeline's last report, which then says what a full run would. It runs in full instead when there is no earlier report, the earlier report checked nothing (no shape selected a node: a merged report has no units and would read as a pass), the pipeline's shapes changed, the shapes use SPARQL constraints or targets, the pipeline infers, the change log could not carry the write's quads, or more than `OTS_STUDIO_INCREMENTAL_MAX` (10 000) nodes were touched. Like a scheduled run it reads with its creator's authority. With capture off the trigger does nothing.

A run's report carries the data it validated (focus nodes and values), so a pipeline's whole scope — every dataset, every data graph it resolves to and every shape graph it composes — must be readable by whoever creates or updates it, runs or test-runs it, or opens a stored run's report (`GET /api/shacl/pipelines/{id}/runs/{run_id}`); anything else answers 403. Reading follows the `/sparql` rule above, and a Library shape graph is readable by whoever the Library shows it to. The shapes bound to a dataset or graph in scope come with it, except a graph some dataset holds as private that the caller may not read: a pipeline with one in scope answers 403. The check is made each time, so a revoked grant takes effect at the next run. A scheduled run is checked against the pipeline's creator and skipped when they may no longer read its scope. Run summaries (`…/runs`, counts only) are listed to everyone who can see the pipeline. A report persisted as RDF (`results_target`) or inferred triples written to a new graph are attached to a dataset only when that dataset holds every graph the run validated, and are private there when any of them is private. A graph on record as private when it is attached (it left a dataset while private, or the dataset that held it as private was deleted) is private there too: the attach does not make it public. The pipeline's own report graph collects every run, so a run over other data first detaches it, and it is attached again only while empty.

A pipeline with `gate_writes` refuses (422) every write its shapes reject to the graphs it covers, whoever makes it, the graphs' owners and editors included. So setting a gate (creating or updating a pipeline with `gate_writes`) needs what a validation-layer binding needs: write access to every dataset it covers (dataset targets, and `dataset_ids` while no `graph_iris` narrow the scope) and a graph-ACL write grant on every graph it names (graph targets, `graph_iris`). Admins pass. Anything else answers 403, and a dataset that does not exist 404. Read access is enough only for a pipeline that validates without gating. The gate acts with its creator's authority, checked at every write: once the creator may no longer write what it covers (a revoked grant, a deactivated account), the pipeline stops gating, and the server logs a warning at each write it would have gated. The gate covers the write paths listed under [Limitations](#limitations); SPARQL Update is not gated.

### Meta-validation (SHACL-SHACL)

Validate a shape graph *as data* against the built-in SHACL-SHACL shape graph (seeded at `urn:system:shapes:shacl-shacl`):

```bash
curl -X POST http://localhost:7878/api/shacl/shape-graphs/<shape_graph_id>/validate \
     -H 'Authorization: Bearer <token>'
# → a ValidationReport, identical in shape to on-demand validation
```

To enforce meta-validity continuously, give a pipeline a `shapegraph` target (it loads the shape graph as data and SHACL-SHACL as the shapes), or persist an `ots:validatedBy` binding whose subject is the shape graph.

### Shape-graph lifecycle & history

Shape graphs move through `draft → staged → published → deprecated` and keep a commit history:

```bash
curl -X POST http://localhost:7878/api/shacl/shape-graphs/<shape_graph_id>/publish -H 'Authorization: Bearer <token>'
# also: /stage and /deprecate
curl http://localhost:7878/api/shacl/shape-graphs/<shape_graph_id>/commits -H 'Authorization: Bearer <token>'
```

When a dataset version is snapshotted, the dataset's effective bindings are captured into a version-scoped `{base}/dataset/{id}/version/{ver}/validation` graph and re-applied on restore — so the validation layer versions and branches together with the data it governs.

### Reading and writing a shape graph's content

The content of a shape graph is served and replaced as one document:

```bash
# Turtle, with an @prefix header built from the prefix registry for the
# namespaces the graph actually uses — sh:, xsd:, the deployment's own.
curl http://localhost:7878/api/shacl/shape-graphs/<shape_graph_id>/turtle -H 'Authorization: Bearer <token>'

# SHACL Compact Syntax instead: ?format=shaclc, or Accept: text/shaclc
# (422 with a losses list when the syntax cannot carry the graph; ?lossy=true)
curl 'http://localhost:7878/api/shacl/shape-graphs/<shape_graph_id>/turtle?format=shaclc' -H 'Authorization: Bearer <token>'

# Replace the content. The revision note is what the history shows for it.
curl -X PUT 'http://localhost:7878/api/shacl/shape-graphs/<shape_graph_id>/turtle?message=Require%20a%20name' \
     -H 'Authorization: Bearer <token>' -H 'Content-Type: text/turtle' --data-binary @shapes.ttl
# → {"version": 4}
```

`message` is optional (the default note is `Edited`), trimmed, bounded to 200 characters and stripped of control characters before it reaches the commit log. A body sent as `Content-Type: text/shaclc` is parsed as W3C SHACL-C first (`?dialect=legacy` for the deprecated 0.7 dialect) and stored as Turtle. Reading needs read access to the shape graph; writing needs manage access.

---

## SHACL-AF Inference

Run SHACL Advanced Features rules to materialize inferred triples:

```bash
curl -X POST http://localhost:7878/api/datasets/<dataset_id>/infer \
     -H 'Authorization: Bearer <token>'
# → {"inferred_triples": 42, "partial": false}
```

It needs write access to the dataset and runs the rules of the same shapes
graphs validation uses (the configured shapes graph, SHACL Studio bindings and
`shapes`-role graphs), less those the caller may not read: a graph some dataset
holds as private (another dataset's, linked or bound here) runs only for that
dataset's writers, graph-ACL readers and admins. `partial: true` says a shapes
graph was left out; with none left the call answers 400.

Supports `sh:SPARQLRule` (`sh:construct`) and `sh:TripleRule` (`sh:subject` /
`sh:predicate` / `sh:object`). Inferred triples are written back into the data
graph, and the rules run to a fixed point. A triple rule's three terms are
[node expressions](#node-expressions-shacl-af-6): `sh:this` stands for the
focus node, an IRI or a literal for itself (a literal keeps its datatype), and
a blank node is evaluated per focus node — `sh:object [ sh:path ex:p ]` copies
the focus node's `ex:p` values. The rule derives one triple per combination of
the three result sets, skipping combinations that are no RDF triple (a literal
subject, a predicate that is not an IRI):

```turtle
ex:RectangleShape a sh:NodeShape ; sh:targetClass ex:Rectangle ;
  sh:rule [ a sh:TripleRule ;
    sh:subject sh:this ; sh:predicate ex:area ;
    sh:object [ ex:multiply ( [ sh:path ex:width ] [ sh:path ex:height ] ) ] ] .
```

A blank node that is none of the node-expression kinds, or an expression that
contains itself, fails the run at load, naming the shape. (Before 2026-10 such
a blank node was written into the data as a term, pointing at the shapes
graph's own node.) A rule shape whose target cannot be loaded fails the run
too. The SHACL-AF rule modifiers are honoured:

| Modifier | Effect |
|---|---|
| `sh:order` | Rules run in ascending order (default `0`), so a later rule sees what an earlier one produced within the same pass. |
| `sh:condition` | A shape the focus node must conform to for the rule to fire — below, only adults get `ex:mayVote`. |
| `sh:deactivated true` | On the rule or on its shape: the rule does not run. On a `sh:condition` shape: every node conforms to it, so it does not hold the rule back. |

```turtle
ex:VoterShape a sh:NodeShape ;
  sh:targetClass ex:Person ;
  sh:rule [ a sh:TripleRule ; sh:order 1 ; sh:condition ex:Adult ;
            sh:subject sh:this ; sh:predicate ex:mayVote ; sh:object true ] .
ex:Adult a sh:NodeShape ;
  sh:property [ sh:path ex:age ; sh:minInclusive 18 ] .
```

### What a rule may read and write

A shapes graph is data: anyone who may write a dataset may upload one and run
it. A rule therefore runs with the authority of the dataset it runs for, not
that of the store.

* **`sh:construct` must be a CONSTRUCT query** — `CONSTRUCT { … } WHERE { … }`,
  or the equivalent `INSERT { … } WHERE { … }` form this store also accepts.
  Anything else (a `DELETE`/`INSERT` update, `DROP`, `LOAD`, several
  operations) is refused when the shapes graph loads, naming the shape.
* **It reads the run's data graphs and nothing else.** Whatever `FROM` /
  `FROM NAMED` the query declares is replaced by them, and no named graph is
  available — so a `GRAPH <g>` block inside a rule matches nothing. The same
  holds for a `sh:sparql` constraint and a `sh:SPARQLTarget`.
* **The engine writes, not the rule.** A CONSTRUCT template cannot name a
  graph, and derived triples go to exactly one: the dataset's single data
  graph when it has one, otherwise its own `urn:dataset:{id}:inferred`
  (registered with the `entailment` role, so it is ACL'd, listed and deleted
  with the dataset).
* **`$this` is bound as a term**, never pasted into the query text, so a focus
  node with a hostile lexical form (`sh:targetNode "…"`) is just a term. In an
  expression it is the focus node, as SHACL pre-binding defines it:
  `BIND ($this AS ?x)` copies it, `BOUND ($this)` is true, and `?v = $this`
  compares values (a literal focus node `1` equals `1.0`).

### Validating with the rules' inferences: `sh:entailment`

A shapes graph can ask for its rules to run before every validation of it
(SHACL-AF §8.3) by declaring the `sh:Rules` entailment regime, on any node:

```turtle
<urn:example:shapes> sh:entailment sh:Rules .

ex:AgeRule a sh:NodeShape ; sh:targetSubjectsOf ex:age ;
  sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate rdf:type ; sh:object ex:Person ] .
ex:PersonShape a sh:NodeShape ; sh:targetClass ex:Person ;
  sh:property [ sh:path ex:name ; sh:minCount 1 ] .
```

Validated with this shapes graph, `ex:a ex:age 5 .` violates `ex:PersonShape`:
the rule makes it an `ex:Person`, and it has no name. Without the declaration
the rule does not run during validation and the data conforms.

* **Every validation run** of the shapes graph does this: on-demand dataset
  validation, SHACL Studio pipelines, write gates (Studio gates and the
  dataset's validate-on-write) and the engine's `shacl::validate`. The rules run
  with the engine `/infer` uses — `sh:order`, `sh:condition`, `sh:deactivated`,
  to a fixed point — and the validation sees the data graphs plus everything
  they inferred.
* **Nothing is written.** The run copies its data graphs and the shapes graph
  into a run-local in-memory store, materialises the inferences into a graph of
  its own there, validates the data plus that graph, and drops the store
  (SHACL-AF §8.4 allows exactly this split: the original data plus a dedicated
  inferences graph). The stored data graphs are unchanged after the run, a gate
  stores only what was written, and the regime needs no write access. `/infer`
  is not affected by the declaration: it still materialises, as above.
* **The rules read what they read under `/infer`:** the run's data graphs (and,
  here, the inferences graph), nothing else — see the previous section.
* **Cost:** the copy. A run under a regime holds its data graphs in memory a
  second time, so it suits shapes graphs that validate datasets of moderate
  size. Shapes graphs without the declaration are unaffected.

**Other regimes.** SHACL §1.5 makes every `sh:entailment` value either a regime
the processor validates under or a failure:

| `sh:entailment` value | Behaviour |
|---|---|
| `sh:Rules` | The shapes graph's SHACL rules, as above. |
| `<http://www.w3.org/ns/entailment/RDFS>` | The data's RDFS entailments (rdfs1–rdfs13, the [`rdfs-entailment`](rdfs-entailment.md) materialiser; in `full` through the OWL features) are computed into the same run-local graph. With `sh:Rules` declared too, RDFS and the rules run in turn until neither adds a triple (at most 16 rounds). A build without the feature fails the run, as below. |
| anything else (OWL, D, a literal, …) | The run fails with an error naming the value — the dataset validation route answers with that error, a write gate refuses the write (`422`) — never a report computed as if the declaration were not there. |

---

## SPARQL-based constraints and constraint components

### `sh:sparql` and pre-binding

A `sh:SPARQLConstraint` (`sh:select`) is evaluated once per focus node with
`$this` **pre-bound** as SHACL §5.3 defines it: the focus node reaches every
scope of the query — a `FILTER` in a nested group or a `UNION` branch, a
sub-select that projects `$this`, the projection and `GROUP BY` of an aggregate
— and `bound($this)` is true. The focus node is bound as an RDF term, never
pasted into the query text, so blank-node focus nodes are checked like any
other (they used to be skipped, so their constraints never ran) and a literal
cannot change the query. On a property shape, `$PATH` is replaced by the
shape's path. A constraint with `sh:deactivated true` produces no results.

Every solution is a violation (§5.3.2):

* `?value` becomes `sh:value`, and `?path` becomes `sh:resultPath` when it is
  an IRI (otherwise the shape's path is used).
* The message is the solution's `?message` binding if there is one, else the
  constraint's `sh:message` with every `{?var}` / `{$var}` replaced by that
  variable's binding in the solution. A block naming an unbound variable is
  left as written.
* A solution that binds `?failure` to `true` is a **failure**, not a result.
  The run reports it as a violation that the constraint could not be
  evaluated, so the focus node does not conform and a write gate refuses the
  write.

The features the specification forbids under pre-binding (Appendix A) —
`MINUS`, `VALUES`, `SERVICE`, a nested `SELECT` that does not project every
pre-bound variable explicitly (`SELECT *` included), and assigning to a
pre-bound variable (`… AS $this`) — make the shapes graph **fail to load**, so
a constraint that uses them fails loudly instead of silently never firing. `$shapesGraph` and
`$currentShape` are not supported and fail the shapes graph the same way. The
`sh:prefixes` prologue includes the `sh:declare` declarations of the named
ontology and of everything it `owl:imports` within the shapes graph.

### Custom constraint components (SHACL-AF §6)

A shapes graph can declare its own reusable constraint components. A shape that
carries a component's parameter predicates instantiates it:

```turtle
ex:MaxWordsComponent a sh:ConstraintComponent ;
  sh:parameter [ sh:path ex:maxWords ] ;
  sh:propertyValidator [ a sh:SPARQLAskValidator ;
    sh:message "Too many words (max {$maxWords})" ;
    sh:ask """ASK { FILTER (STRLEN(REPLACE(STR($value), "[^ ]", "")) < $maxWords) }""" ] .

ex:TitleShape a sh:NodeShape ; sh:targetClass ex:Doc ;
  sh:property [ sh:path ex:title ; ex:maxWords 3 ] .
```

* **`sh:parameter`** — one per parameter. Its `sh:path` is the predicate the
  shape uses, and the path's local name is the SPARQL variable the validator
  sees (`ex:maxWords` → `$maxWords`). `sh:optional true` makes a parameter
  optional; a component only applies when every mandatory parameter is present.
  When the component has a **single** parameter, each value the shape gives it
  is a constraint of its own (`ex:forbidden "red", "blue"` checks both). When
  it has several, a shape that gives any of them more than one value is
  ill-formed and fails the shapes graph (SHACL §4).
* **Validators** — `sh:nodeValidator` (node shapes), `sh:propertyValidator`
  (property shapes) or `sh:validator` (either). An `sh:ask` validator runs once
  per value node with `$this`, `$value` and the parameters pre-bound; `false`
  is a violation. An `sh:select` validator runs once per focus node; every row
  is a violation, with `?value`, `?path`, `?message` and `?failure` read as
  for `sh:sparql`. `$PATH` is available in property validators. Blank-node
  focus and value nodes are pre-bound like any other term. A sub-select inside
  a validator must project every pre-bound variable, the parameters included.
* **`sh:message`** on the validator is the result message, falling back to the
  component's own `sh:message`, with `{$param}`, `{?param}`, `{$this}` and
  `{$value}` — and, for a SELECT validator, any variable of the solution —
  rendered; `source_constraint` and `source_constraint_component` name the
  component.
* **`sh:deactivated true`** on a validator takes it out: the shape falls back
  to `sh:validator`, and if no validator is left the component checks nothing.

A component a shape uses without a validator for the shape's kind, or a
validator that does not parse, fails the shapes graph.

### SPARQL functions (`sh:SPARQLFunction`, SHACL-AF §5)

A shapes graph can declare functions its own `sh:sparql` constraints,
validators, SPARQL targets and rules call:

```turtle
ex:double a sh:SPARQLFunction ;
  sh:parameter [ sh:path ex:x ; sh:order 0 ] ;
  sh:returnType xsd:integer ;
  sh:select "SELECT ($x * 2 AS ?result) WHERE {}" .
```

* **Scope.** A function belongs to the runs of the shapes graph that declares
  it: validation, inference, Studio pipelines and write gates that use that
  graph. No other shapes graph's run sees it, and `/sparql`, SPARQL Update and
  the reasoners do not see it at all.
* **Reserved IRIs.** A function may not take an IRI in the `xsd:`, `rdf:`,
  `rdfs:`, `owl:`, `sh:`, `sparql:`, XPath `fn:`/`math:` or GeoSPARQL `geof:`
  namespaces, in the server's own function namespace
  (`https://open-triplestore.org/def/function/`), or any IRI the server
  registers itself (GeoSPARQL functions and aggregates, the 3D functions,
  RDF 1.2, `ADJUST`). The SPARQL engine consults custom functions before its
  `xsd:` casts, so a definition at such an IRI would change what every caller
  computes. A shapes graph that declares one fails its run, naming the
  function.
* **Functions for every query.** An admin can make functions callable from
  `/sparql` by storing them in a graph named in `OTS_SPARQL_FUNCTION_GRAPHS`
  (see [administration](administration.md)). Only `urn:system:functions` and
  graphs under `urn:system:functions:` can be named: no dataset can hold such
  a graph, so only an admin can write one. Shapes runs see these functions too,
  and a shapes graph may not redefine one.
* **Bodies.** `sh:select` (a `SELECT` with exactly one result variable; the
  function returns its binding in the first solution) or `sh:ask` (the
  function returns the ASK result as `xsd:boolean`). The `sh:prefixes`
  prologue follows `owl:imports`, as for constraints. A body that does not
  parse, or a `SELECT` with more or fewer than one result variable, fails the
  run of the shapes graph that declares it.
* **Arguments are bound as terms.** Each argument is bound to its parameter's
  variable (the local name of its `sh:path`) as an RDF term, never pasted into
  the query text. Parameters are ordered by `sh:order` (0 when unset) when any
  has one, otherwise by the local names of their paths. A call without a
  mandatory argument, or with too many, is an error — unbound in a `BIND`;
  `sh:optional true` parameters may be left out.
* **Bodies read the run's data.** A body called from a shapes run reads that
  run's data graphs, from the same snapshot the rest of the run reads —
  `SELECT ?l WHERE { $node rdfs:label ?l }` returns the node's label. Like the
  constraint calling it, a body cannot widen its dataset: whatever `FROM`,
  `FROM NAMED` or `GRAPH` it names, it reads the run's data graphs (the default
  graph when the run names none) and no named graph. A function called from
  `/sparql` (from a designated graph) has no run to read and sees an empty
  dataset, so it can compute from its arguments only.
* **Recursion is bounded.** Calls may nest 16 deep (a function whose body calls
  a function …); a call beyond that is unbound and logged, so a function that
  calls itself ends instead of exhausting the stack.

### Custom targets (SHACL-AF §3)

`sh:target` gives a shape focus nodes computed by SPARQL, and makes its subject
a shape even with no `rdf:type sh:NodeShape`:

* **A SPARQL-based target** has a `sh:select` that projects `?this`.
* **A SPARQL-based target type** is a class declared `a sh:SPARQLTargetType`
  with a `sh:select` and `sh:parameter`s; a target that is an instance of it
  supplies the parameter values, which are bound into the query as terms:

```turtle
ex:BornIn a sh:SPARQLTargetType ; rdfs:subClassOf sh:Target ;
  sh:parameter [ sh:path ex:country ] ;
  sh:select "SELECT ?this WHERE { ?this ex:bornIn $country }" .
ex:DutchCitizenShape a sh:NodeShape ;
  sh:target [ a ex:BornIn ; ex:country ex:NL ] ;
  sh:property [ sh:path ex:name ; sh:minCount 1 ] .
```

  A target that lacks a value for a non-optional parameter selects nothing
  (§3.2). A parameter value that is a blank node, or two values for one
  parameter, fail the shapes graph.

Both read the run's data graphs only. A `sh:target` with neither a `sh:select`
nor a `sh:SPARQLTargetType` type fails the shapes graph: the engine cannot
compute its focus nodes, and a shape that validated nothing would pass every
write.

### Result annotations (`sh:resultAnnotation`, SHACL-AF §4)

The node that carries a `sh:sparql` constraint's query, or a component
validator's `sh:select` / `sh:ask`, can declare extra properties for the
results that query produces:

```turtle
ex:AnnotationExample a sh:NodeShape ;
  sh:targetNode ex:ExampleResource ;
  sh:sparql [
    sh:resultAnnotation [ sh:annotationProperty ex:time ; sh:annotationVarName "time" ] ;
    sh:select """
      SELECT $this ?message ?time WHERE {
        BIND (CONCAT("The ", "message.") AS ?message) .
        BIND (NOW() AS ?time) .
      }""" ] .
```

* Each result of a solution gets `sh:annotationProperty` set to the solution's
  binding of `sh:annotationVarName` — or, without one, of the property's local
  name (`ex:time` → `?time`).
* When that variable is unbound, the annotation's `sh:annotationValue`s are
  used instead, if it has any. An `sh:ask` validator has no solution to read,
  so its results get the `sh:annotationValue`s only.
* The RDF report writes each annotation as a property of the
  `sh:ValidationResult` node, typed (`ex:time "…"^^xsd:dateTime`). The JSON
  result lists them under `annotations`, as `{"property": IRI, "value":
  display string}`, and so does the 422 body of a write gate; results without
  annotations have no `annotations` key.
* An annotation that is a literal, has no or several `sh:annotationProperty`
  values (or one that is not an IRI), or more than one `sh:annotationVarName`
  (or one that is not a string) fails the shapes graph.

### Node expressions (SHACL-AF §6)

A node expression computes a set of nodes for a focus node. Triple rules use
them for their three terms, and expression constraints for their condition.
All seven kinds of the 2017 Note are evaluated:

| Kind | Syntax | Produces |
|---|---|---|
| Focus node | `sh:this` | the focus node |
| Constant | any other IRI, or a literal | that term |
| Path | `[ sh:path P ; sh:nodes N ]` | the values of `P` from each node of `N` (the focus node when `sh:nodes` is absent) |
| Filter shape | `[ sh:filterShape S ; sh:nodes N ]` | the nodes of `N` that conform to `S` |
| Intersection | `[ sh:intersection ( E1 E2 … ) ]` | the nodes every `Ei` produces |
| Union | `[ sh:union ( E1 E2 … ) ]` | the nodes any `Ei` produces |
| Function | `[ f ( E1 E2 … ) ]` | `f` called with every combination of the `Ei`'s nodes |

A function can be a `sh:SPARQLFunction` of the shapes graph, a designated
function, or a built-in one (`geof:distance`, an `xsd:` cast). A mandatory
argument whose expression produces nothing means no call; a call whose result
is unbound produces no node; more than 10 000 calls for one focus node fail the
evaluation. Paths read the run's data graphs, like every other path.

### Expression constraints (`sh:expression`, SHACL-AF §7)

`sh:expression` holds a node expression that must produce exactly `{ true }`
for each value node (the focus node on a node shape), evaluated with that node
as its focus node. Anything else — `false`, another value, several values, or
nothing — is a result whose `sh:value` is the value node and whose
`sh:sourceConstraint` is the node expression; the expression node's
`sh:message` is the result message:

```turtle
ex:atLeast a sh:SPARQLFunction ;
  sh:parameter [ sh:path ex:value ; sh:order 1 ] ;
  sh:parameter [ sh:path ex:minimum ; sh:order 2 ] ;
  sh:ask "ASK { FILTER ($value >= $minimum) }" .

ex:ClearanceShape a sh:NodeShape ; sh:targetClass ex:NavigableBridge ;
  sh:expression [ sh:message "Clearance must be at least 9.10 m" ;
    ex:atLeast ( [ sh:path ( ex:clearanceHeight qudt:numericValue ) ] 9.10 ) ] .
```

Before 2026-10 this engine read a form of its own here: a path plus comparison
constraints on the expression node, `sh:expression [ sh:path P ;
sh:minExclusive 9.09 ]`. That node is a plain path expression under the Note,
so a shapes graph written that way now reports every focus node whose values
are not `true`. Rewrite it as a function expression, as above, or as a property
shape (`sh:property [ sh:path P ; sh:minExclusive 9.09 ]`).

---

## SHACL Compact Syntax (SHACLC)

SHACLC is the compact, human-oriented notation for a subset of SHACL Core
defined by the SHACL Community Group report
[SHACL Compact Syntax](https://w3c.github.io/shacl/shacl-compact-syntax/)
(continued as the SHACL 1.2 Compact Syntax draft; this server implements the
CG report). The parser implements the report's whole grammar (`SHACLC.g4`) and
its production rules, building the RDF graph directly; the report's 32 test
cases run in `tests/w3c_shaclc_conformance.rs`, each parsed and also written
back by the serializer (see [standards.md](standards.md), footnote 8).

### SHACLC Syntax Overview

```shaclc
BASE <http://example.com/ns>
IMPORTS <http://example.com/person-ontology>
PREFIX ex: <http://example.com/ns#>

shape ex:PersonShape -> ex:Person {
    closed=true ignoredProperties=[rdf:type] .
    ex:ssn       xsd:string [0..1] pattern="^\\d{3}-\\d{2}-\\d{4}$" .
    ex:worksFor  IRI ex:Company [0..*] .
    ex:address   BlankNode [0..1] {
        ex:city xsd:string [1..1] message="A city is required"@en .
        ex:postalCode xsd:integer|xsd:string [1..1] maxLength=5 .
    } .
}

shapeClass ex:Company {
    ex:name xsd:string [1..*] .
    ex:parent @ex:CompanyShape .
}
```

| Construct | SHACL-C | Turtle |
|---|---|---|
| Directives (before any shape) | `BASE <iri>`, `IMPORTS <iri>`, `PREFIX ex: <iri>` | `<base> a owl:Ontology ; owl:imports <iri>` |
| Node shape | `shape ex:S -> ex:A ex:B { … }` | `ex:S a sh:NodeShape ; sh:targetClass ex:A, ex:B` |
| Shape that is a class | `shapeClass ex:C { … }` | `ex:C a sh:NodeShape, rdfs:Class` |
| Node parameter | `closed=true .`, `targetNode=ex:n .`, `in=[ex:a ex:b] .` | `sh:closed true`, `sh:targetNode ex:n`, `sh:in ( ex:a ex:b )` |
| Property shape | `path … .` (every constraint ends with `.`) | `sh:property [ sh:path … ]` |
| Count | `[1..*]`, `[0..1]` | `sh:minCount 1` / `sh:maxCount 1` (a `0` minimum and a `*` maximum write nothing) |
| Datatype | an XSD or RDF datatype after the path: `xsd:string` | `sh:datatype xsd:string` |
| Class | any other IRI after the path: `ex:Company` | `sh:class ex:Company` |
| Other datatype / class | `datatype=geo:wktLiteral`, `class=xsd:string` | `sh:datatype …` / `sh:class …` |
| Node kind | `IRI`, `BlankNode`, `Literal`, `BlankNodeOrIRI`, … | `sh:nodeKind sh:IRI` |
| Shape reference | `@ex:AddressShape` or `@<iri>` | `sh:node ex:AddressShape` |
| Nested shape | `ex:address { ex:city [1..1] . }` | `sh:node [ sh:property [ … ] ]` |
| Property parameter | `pattern="^a" flags="i" message="…"@en minInclusive=0 hasValue=true …` | `sh:pattern`, `sh:flags`, `sh:message`, … |
| Or / not | `xsd:integer\|xsd:string`, `!ex:Person`, `datatype=xsd:string\|class=ex:C .` | `sh:or ( [ sh:datatype xsd:integer ] [ sh:datatype xsd:string ] )`, `sh:not [ sh:class ex:Person ] ` |
| Paths | `^ex:p`, `ex:a/ex:b`, `ex:a\|ex:b`, `ex:p*`, `ex:p+`, `ex:p?`, `( … )` | `sh:inversePath`, lists, `sh:alternativePath`, `sh:zeroOrMorePath`, … |
| Literals | `"…"`, `'…'`, `"""…"""`, `"…"@en`, `"…"^^ex:dt`, `42`, `1.5`, `1e3`, `true` | as in Turtle |

The parameter names are the report's: node shapes take `targetNode`,
`targetObjectsOf`, `targetSubjectsOf`, `deactivated`, `severity`, `message`,
`class`, `datatype`, `nodeKind`, the four range bounds, `minLength`,
`maxLength`, `pattern`, `flags`, `languageIn`, `equals`, `disjoint`, `closed`,
`ignoredProperties`, `hasValue` and `in`; property shapes also take
`uniqueLang`, `lessThan`, `lessThanOrEquals` and the four `qualified…`
parameters. "XSD or RDF datatype" means every IRI in the XSD namespace plus
`rdf:langString`, `rdf:HTML`, `rdf:XMLLiteral` and `rdf:JSON` — the report's
"RDF datatypes supported by SPARQL 1.1".

A document without `BASE` produces no `owl:Ontology` triple and may not use
`IMPORTS` or relative IRIs; `POST /api/shaclc/parse?base=<iri>` supplies an
initial base. `rdf:`, `rdfs:`, `sh:` and `xsd:` are predeclared. Two
supersets of the grammar, neither changing what a valid document means: an
`<IRI>` may contain `=` (the grammar's lexer excludes it; the serializer
writes it as `\u003D`), and names may use the supplementary Unicode planes
Turtle allows.

### Standalone conversion

```bash
# SHACL-C text → Turtle (strict: a 400 names the line and column)
curl -X POST http://localhost:7878/api/shaclc/parse \
     -H 'Authorization: Bearer <token>' \
     -H 'Content-Type: text/shaclc' \
     --data-binary @shapes.shaclc

# Shapes graph from store → SHACL-C (422 with the losses when it cannot carry the graph)
curl -X POST http://localhost:7878/api/shaclc/serialize \
     -H 'Authorization: Bearer <token>' \
     -H 'Content-Type: application/json' \
     -d '{"shapes_graph_iri": "urn:dataset:my-dataset:shapes"}'

# Plain IRI body also accepted
curl -X POST http://localhost:7878/api/shaclc/serialize \
     -H 'Authorization: Bearer <token>' \
     -d 'urn:dataset:my-dataset:shapes'
```

<a id="what-the-serializer-leaves-out"></a>

### Lossless or loud

The compact syntax covers part of SHACL Core, so not every shapes graph has a
SHACL-C form. The serializer writes everything the syntax can express and
keeps track of each triple it wrote; it then parses its own output back and
checks the result is isomorphic to those triples. If any triple of the graph
was not written — other than the [implied triples](#implied-triples) below —
every SHACL-C response — `GET …/shapes?format=shaclc`, the
Studio's `GET …/turtle?format=shaclc` and `POST /api/shaclc/serialize` — is a
`422` instead of a thinner document:

```json
{
  "error": "this shapes graph cannot be written in SHACL Compact Syntax without losing 2 triples; request Turtle, or pass lossy=true for the partial document",
  "losses": [
    { "subject": "_:b0", "predicate": "<http://www.w3.org/ns/shacl#name>",
      "object": "\"Name\"",
      "reason": "sh:name is not a property parameter of the compact syntax" },
    { "subject": "<http://example.org/S>", "predicate": "<http://www.w3.org/ns/shacl#sparql>",
      "object": "<http://example.org/NoMinors>",
      "reason": "sh:sparql is not a node parameter of the compact syntax" }
  ]
}
```

`?lossy=true` returns the partial document with `200`, an `X-SHACLC-Losses`
header giving the count, and a `# INCOMPLETE:` comment block at the top naming
each missing triple, so the file never reads as the whole graph.

What has no SHACL-C form (each such triple is a loss): SPARQL-based
constraints and targets, rules and functions; `sh:and`, `sh:xone`,
`sh:property` at property level, `sh:qualifiedValueShape` with a blank-node
shape, and `sh:not` with a named shape; named (IRI) property shapes and
blank-node property shapes shared between shapes; non-SHACL triples such
as `rdfs:label`, and `sh:name`, `sh:description`, `sh:order`, `sh:group`,
`sh:defaultValue`; top-level blank-node shapes; a second `owl:Ontology`.
Literals with a base direction (RDF 1.2) are losses too.

### Implied triples

A few triples have no SHACL-C form but say nothing validation depends on. The
serializer leaves them out without counting them as losses, so an ordinary
hand-written shapes graph does not get a `422` for them. The set is small and
fixed; anything else the syntax cannot carry is a loss:

| Triple | When it is implied | Why omitting it changes nothing |
|---|---|---|
| `_:p rdf:type sh:PropertyShape` | `_:p` is a property shape the document writes (its `sh:path` is written) | a property shape is whatever has an `sh:path` (SHACL §2.2); the type is a declaration only |
| `_:n rdf:type sh:NodeShape` | `_:n` is a blank-node shape the document writes — a nested `{ … }` body, or a member of `\|` or `!` — and has no `sh:path` | a shape without `sh:path` is a node shape; the type adds nothing |
| `_:p sh:minCount 0` | on a property shape the document writes | every focus node satisfies it; `[0..n]` writes no `sh:minCount` triple |

A top-level node shape's own `rdf:type sh:NodeShape` is not in this table
because `shape ex:S { … }` writes it. Parsing the document back gives the graph
without the implied triples; re-serializing that graph gives the same document.

### Migrating from the legacy dialect

Up to 0.7 this server parsed its own SHACL-C dialect, which is not a subset
of the W3C syntax: the same document can mean something different. It is
still accepted, for one release only, when a request passes `?dialect=legacy`
(on `PUT /api/datasets/{id}/shapes`, `PUT /api/shacl/shape-graphs/{id}/turtle`
and `POST /api/shaclc/parse`); each such parse logs a deprecation warning. A
W3C parse error on a legacy keyword says so. To migrate, rewrite:

| Legacy dialect | W3C SHACL-C |
|---|---|
| `ex:p ex:OtherShape` (a bare non-XSD IRI meant `sh:node`) | `ex:p @ex:OtherShape` — a bare IRI is now `sh:class` |
| `shape ex:S -> ex:T closed { … }` | `shape ex:S -> ex:T { closed=true . … }` |
| `class ex:C` / `nodeKind IRI` in a shape body | `class=ex:C .` / `nodeKind=sh:IRI .` |
| `pattern "x"` | `pattern="x"` |
| `// "msg"` | `message="msg"` |
| `or( ex:A ex:B )`, `and( … )`, `xone( … )`, `not ex:A` | `@ex:A\|@ex:B`, `!@ex:A`; `sh:and` / `sh:xone` have no compact form — keep those shapes in Turtle |
| `;` or nothing after a constraint | `.` after every constraint |
| `imports <iri>` | `BASE <ontology-iri>` then `IMPORTS <iri>` |
| directives anywhere, keywords in any case | `BASE`, `IMPORTS`, `PREFIX` first, upper case; `shape`, `shapeClass` lower case |

The quickest route for a stored shapes graph is the server itself: it is
stored as Turtle, so `GET …/shapes?format=shaclc` returns it in the W3C syntax
(or a `422` naming what needs Turtle).

---

## Example Shapes (Turtle)

```turtle
@prefix sh:     <http://www.w3.org/ns/shacl#> .
@prefix schema: <http://schema.org/> .
@prefix xsd:    <http://www.w3.org/2001/XMLSchema#> .

schema:PersonShape
    a sh:NodeShape ;
    sh:targetClass schema:Person ;
    sh:property [
        sh:path schema:name ;
        sh:datatype xsd:string ;
        sh:minCount 1 ;
        sh:maxCount 1 ;
        sh:message "Every Person must have exactly one schema:name"
    ] ;
    sh:property [
        sh:path schema:email ;
        sh:datatype xsd:string ;
        sh:pattern "^[^@]+@[^@]+$" ;
        sh:message "schema:email must be a valid email address"
    ] .
```

## Exporting to IDS

The inverse of the importer, at `POST /api/shacl/export/ids` with a shapes
graph in Turtle as the body. `GET /api/shacl/exporters` lists the formats.

```bash
curl -X POST http://localhost:7878/api/shacl/export/ids \
     -H 'Authorization: Bearer <token>' \
     -H 'Content-Type: text/turtle' \
     --data-binary @shapes.ttl
# → {"format":"ids","document":"<?xml …","specification_count":2,
#    "verbatim_specifications":2,"losses":[…]}

# the bare document instead of the report
curl -X POST 'http://localhost:7878/api/shacl/export/ids?raw=true' …
```

**An imported IDS exports as it was imported.** The importer records each
specification on its shape (`ots:idsSpecification`, re-serialised from the
parsed document) with a fingerprint of the targets and SPARQL constraints it
generated from it; the exporter writes the recorded specification back, with
the document's `info`, while the shape graph still carries exactly those
constraints. Import → export → import is a fixpoint: the second import
produces the same Turtle as the first (`tests/spec_export_http.rs`), and the
exported document passes the importer's XSD and audit checks. A specification
whose shapes were edited after import is not exported from its stale source;
it is listed in `losses` instead. `verbatim_specifications` counts the
specifications written back from their recorded source; when it equals
`specification_count` and `losses` is empty, the export is a lossless
re-export of the imported document.

In the web UI, the shape library's **Export to IDS** action on a shape graph
runs this export and says which case it is — a lossless re-export, partly
written back, or translated from the shapes — lists every loss, and offers the
`.ids` file for download.

**Other shapes go through the older translator, and `losses` is the reason
the report is the default representation.** IDS's whole expressive surface for
a requirement is a facet kind, a cardinality of `required` / `prohibited` /
`optional`, and one value restriction. Most of SHACL has no IDS form at all,
so an exporter that silently wrote a thinner document than the shapes it was
given would be actively misleading for a delivery contract. Every constraint
that cannot be carried is listed, and a shape graph from which nothing at all
can be expressed is a `422`, not an empty document.

### What survives (shapes not from an IDS import)

| SHACL | IDS |
|---|---|
| `sh:targetClass` | `<ids:applicability><ids:entity>` (several classes become an `xs:enumeration`) |
| `sh:hasValue` | `<ids:value><ids:simpleValue>` |
| `sh:in` | `<xs:restriction>` with `<xs:enumeration>` |
| `sh:minInclusive` / `sh:maxInclusive` / `sh:minExclusive` / `sh:maxExclusive` | the matching `xs:` facet |
| `sh:minLength` / `sh:maxLength` | `<xs:minLength>` / `<xs:maxLength>` |
| `sh:pattern` without `sh:flags` | `<xs:pattern>` — see the caveat below |
| `sh:minCount 1` | `cardinality="required"` |
| `sh:maxCount 0` | `cardinality="prohibited"` |
| `sh:class` on an inverse `bot:` path | `<ids:partOf>` with its nested entity |
| the `sh:or ( [ sh:not …-applies ] …-requires )` idiom | the applicability / requirements split |

### What does not

`sh:nodeKind`, `sh:languageIn`, `sh:uniqueLang`, `sh:equals`, `sh:disjoint`,
`sh:lessThan`, `sh:lessThanOrEquals`, `sh:xone`, `sh:node`, nested
`sh:property`, `sh:qualifiedValueShape`, `sh:closed`, `sh:sparql`, custom
constraint components and `sh:expression` have no IDS counterpart. Neither does
`sh:minCount n` for n > 1 or `sh:maxCount n` for n > 0 — IDS carries no
multiplicity. A shape targeted by `sh:targetNode`, `sh:targetSubjectsOf`,
`sh:targetObjectsOf` or a SPARQL target cannot become a specification at all,
because IDS applicability is class-based.

Two further caveats, each reported in `losses` when it applies:

- **A classification facet is dropped.** `ids:classificationType/system` is
  mandatory and older imports kept it only as free text, so it cannot be
  recovered; synthesising one would emit a document that lies.
- **`xs:pattern` is implicitly anchored and has no flags**, while `sh:pattern`
  is an XPath/SPARQL regex. A flagless pattern is exported with a warning that
  the match semantics differ; a flagged one is dropped.

---

## Importing constraint specifications (IDS)

Domain exchange requirements often arrive in their own format. The
specification importers turn such a document into a SHACL shape graph that
lives in SHACL Studio like any other. The interface is generic (a format id,
bytes in, Turtle and a report out); buildingSMART **IDS 1.0** is the first
implementation.

```bash
curl http://localhost:7878/api/shacl/importers                       # registered formats
curl -X POST 'http://localhost:7878/api/shacl/import/ids?create=true' \
  -H "Authorization: Bearer <token>" -H 'Content-Type: application/xml' \
  --data-binary @requirements.ids
```

Without `create=true` the response carries the Turtle and the report only.

In the web UI, **Import IDS** in the shape library checks a document first
(converting without storing), shows its specifications and what could not be
carried, and creates the shape graph on request. A refused document shows the
audit report item by item: the import answers a refusal as
`{error, stage, problems}`, with `stage` `xml`, `schema` (the IDS 1.0 XSD) or
`audit`, and `problems` listing every problem found.

**Validation first.** The document is checked against the IDS 1.0 XSD
(elements, their order and attributes, `ifcVersion` tokens, cardinality values)
and the IDS audit rules after the buildingSMART IDS Audit Tool: entity names
must exist (in upper case) in every schema the specification names; a
predefined type must be one the entity can carry; an attribute must be an
explicit attribute (not derived or inverse) of an entity the applicability
admits, and a value can only be checked on a value attribute (not a
reference, list or select); a property `dataType` must exist in the schema, a
value needs one, and every value and bound must be lexically valid for its
XSD base (`42.0` is not an integer, `FALSE` not a boolean, `42,3` not a
double); a restriction's `base` must match the type it constrains; a
prohibited specification may not carry requirements; and the applicability and
requirements must be satisfiable together. A document that fails any of this
is refused with every problem listed (422): an IDS that no model could satisfy
does not become shapes that quietly pass. The standard property-set templates
(`Pset_…` names) are not checked.

**What the shapes check.** The shapes are SHACL-SPARQL over the **IDS
projection** of the IFC lift — the graph an IFC import writes to
`…/building/ids` (see [geo-3d-platform.md §9](geo-3d-platform.md)). Run a
pipeline or a dataset validation over that graph. In the web UI, the dataset
page's **Exchange** section has an **IDS check**: pick an IDS-imported shape
graph and a building's projection graph, and it runs a SHACL Studio pipeline
scoped to exactly that pair (made on first use, reused after, so its runs are
kept), showing the result per specification — passed, the entities that fail
a requirement, or no applicable entity where the specification requires one. Each specification becomes a
node shape:

- **targets**: the exact classes its entity facet admits; a pattern or
  enumeration is expanded against the tables of the schemas its `ifcVersion`
  lists, an IFC2X3 name from the occurrence/type mapping table resolves
  through the type object, and a specification without an entity targets
  every concrete class. The `ifcVersion` list decides which names the audit
  accepts; like the reference implementations, and as the buildingSMART corpus
  requires, the checks then apply to a model of any schema.
  Subclasses never match;
- **one `sh:sparql` constraint per requirement facet**, which fails a node that
  meets the applicability when the facet's cardinality is broken: `required` —
  the facet does not hold; `prohibited` — it holds (the opposite of required);
  `optional` — it is present but does not hold. The message names the facet;
- **existence**: a required specification (the XSD default) also gets a shape
  on the model node that fails when the model has no applicable entity; it
  checks the whole model, so it is not meant for write gates. A prohibited
  specification fails on every applicable entity.

Facets follow the IDS documentation and the buildingSMART test corpus:

| Facet | Holds when |
|---|---|
| entity | the node's exact class matches, and its predefined type (the type object's unless NOTDEFINED, else its own; the user-defined label counts beside `USERDEFINED`) |
| attribute | any attribute the name admits has a value that matches; an empty string, a logical UNKNOWN or an empty list is never a value |
| property | at least one property set matches the name, and every matching set has a matching property, and every matching property has a value of the data type that matches. Sets come from the type object, overridden property by property by the occurrence; quantities are properties; measures are compared in SI units |
| classification | a classification of the node is in a matching system, and (with a value) its reference or one of its parent references matches; the type's classifications are inherited, overridden per system |
| material | the node (or, without its own, its type) has a material whose name or category — or any layer, profile, constituent or set name — matches |
| partOf | a matching whole (exact class, predefined type) is reached through the relation: aggregation and nesting transitively, containment through the node's aggregation ancestors, group assignment and voids/fills directly; without a relation, any of them |

Values are compared by the XSD base of the facet's data type: a double within
the IDS tolerance `v ± (|v|·1e-6 + 1e-6)` (the bound itself included, as the
corpus requires), ranges without
tolerance, integers by value, booleans as `true`/`false`, everything else as a
case-sensitive string (dates and durations included); an `xs:pattern` is an
XSD pattern, anchored and translated (`^`/`$` are literal, `\i`/`\c` and class
subtraction are rewritten), and several are alternatives.

Each specification shape keeps the specification it came from
(`ots:idsSpecification`) with a fingerprint of the constraints generated from
it, which is what makes export lossless (below). The buildingSMART IDS test
corpus runs against this path in CI ([conformance/ids.md](conformance/ids.md));
the results are development results, not a buildingSMART certification.

