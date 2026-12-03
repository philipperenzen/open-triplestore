# Model & Vocabulary Versioning

The **Model Registry** (also called the **Model & Vocabulary Registry**) provides version-controlled storage for the schema layer in one place: **models** (the T-Box — classes and class axioms), **vocabularies** (the R-Box — properties, relations and SKOS concept schemes), and the **shapes** and **entailment** roles that cut across them. Each entry carries a **kind** (`data-model` or `vocabulary`), auto-detected from the uploaded RDF — an upload that declares classes is a data model, however many properties sit next to them, unless it is a SKOS concept scheme whose concepts are dual-typed as classes; one without classes is a vocabulary when it declares properties or SKOS concepts (see [role detection](/docs/import)) — and shown as a badge (with a model/vocabulary filter) in the web UI. The registry page's search box matches every word you type, in any order and ignoring case and accents, against each entry's id, title, namespace and description. Versions follow a **draft → staged → published → deprecated** lifecycle. Users with the **publish permission** (or admins / super-admins) can upload and publish versions; anyone with read access can browse and download.

## Bundled standard vocabularies

A fresh instance seeds the registry with the common W3C/OGC standards, each stamped with its **real, multiple versions** out of the box rather than a single placeholder — for example OWL `1.0.0` / `2.0.0` / `2.1.0`, RDF `1.0` / `1.1` / `1.2` (draft), DCAT `1` / `2` / `3`, GeoSPARQL `1.0` / `1.1`, and DCMI Terms dated `2008` / `2012` / `2020`. Some historical version records reuse another version's file — DCMI 2008 the 2012 file, DCAT 1 the DCAT 3 file, RDF 1.0/1.2, RDFS 1.0 and OWL 1 the current namespace documents — and their titles say so. Draft releases (e.g. RDF 1.2, SHACL 1.2, OWL-Time 1.1) are seeded with status **Draft** and are never returned as the "latest" published version.

Every bundled standard is listed as a **vocabulary**. The seeder sets that kind on each entry instead of detecting one, so OWL, RDFS, DCAT and the other ontologies among the standards sit under the vocabulary filter, although an upload of the same file declares classes and is detected as a data model. An install that already holds a bundled entry keeps its kind until the seeder loads a newly bundled latest version of it. A vocabulary an admin installs from the LOV corpus ([vocabulary search](/docs/vocabulary-search)) is listed as a vocabulary the same way.

### Licences of the bundled vocabularies

The bundled vocabularies are third-party works. Each keeps its publisher's licence (W3C Document License, CC BY, CC BY-SA, Apache-2.0, BSD-3-Clause, the ISA Open Metadata Licence and others). The Open Triplestore licence does not apply to them. Every file is listed, with its holder, licence, source and changes, in [`/vocab/NOTICE.md`](/vocab/NOTICE.md), which the server serves itself, so the link works on an API-only instance too.

A file's comment header carries its notices, but the store keeps triples only, so the seeder records the licence next to the copy as registry metadata:

- **`attribution` on every seeded entry and version.** `GET /api/models`, `/api/models/{id}`, `/api/models/{id}/versions` and `/api/models/{id}/versions/{ver}` return it. It holds the licence names and URIs, the copyright line, the notice the licence requires (for example the W3C derivative notice or DCMI's schema notice), the source document's status, the source URL, the changes, the bundled file's own header and a link to the full notice. It is `null` for your own models. An entry's record describes the content it serves as its latest: the latest published version's own record. The model page shows it as a *Licence and attribution* card, with a one-line credit under each version and in the viewer. The source pill on a term card links to the same notice.
- **"Unchanged" is checked, not assumed.** A record's `unchanged` is `true` only when the seeder loaded the version verbatim or found its triples to be the bundled file's. The registry keeps, next to each seeded version's record, the SHA-256 of the file it was checked against and a digest of the stored triples, so the check is repeated whenever a build ships a different file. The store keeps typed literals as written, so the check compares with the file exactly. Before it did, the store wrote them in a canonical form (`"1"^^xsd:nonNegativeInteger` as `"1"^^xsd:integer`, a `+00:00` time zone as `Z`), and records said so for the files it affected; on its first start a version that keeps lexical forms checks those copies again and, when they are the file's triples in that older form (nobody's edit), loads the file's triples in their place in one transaction. Drafts, branches, merges and rebases keep the licence records of the versions they draw on, with `unchanged: false`. Editing a version in place, or publishing it (which stamps version metadata into its graph), sets `unchanged: false` too, and so does a direct write into a version's graph through SPARQL Update (`/sparql`, `/sparql/batch`) or the Graph Store Protocol (`/store`): the record is marked before the write runs. An admin's update that writes graphs it does not name (a variable graph in a DELETE/INSERT template, `CLEAR`/`DROP ALL` or `NAMED`) is followed by a re-check of every copy the seeder vouched for, and a copy that changed is marked. The re-check runs after the write itself, so it also runs when the request times out, and the leader's boot repeats it, so a crash cannot skip it. A `GRAPH ?g` read only in the WHERE clause needs none, because every graph such an update writes is named and guarded. The UI marks such copies *May have been modified*.
- **Downloads.** `/api/models/{id}/versions/{ver}/data` and `/latest/data` name the licence(s), the source and the full notice in `Link` headers (`rel="license"`, `rel="via"`, `rel="describedby"`). The body starts with the bundled file's header as `#` comments, then one line: either that the content is the triples of the bundled file, unchanged, or that it is derived from the file and may have been modified in this registry. Term look-ups (`/term`) carry the same `Link` headers.
- **The graphs stay the files' triples.** The seeder loads each file verbatim and never writes the licence record into the vocabulary's graph.
- **IMBOR (Stichting CROW)** allows no altered copies. Its downloads carry the `Link` headers but no added comment. In the `imbor` entry, the API refuses every way of making or publishing other content with `403`: uploading a version, editing one, creating a draft or branch, merging, rebasing and publishing. A direct write into the graph of a version whose licence record allows no altered copies (SPARQL Update, `/sparql/batch`, Graph Store `PUT`/`POST`/`DELETE`, reasoning and SWRL targets) is refused with `403` too, for admins as well. Only the checked, unchanged copy is served to everyone. Any other version there (one an earlier release let an admin make, or a copy the seeder kept aside, see below) is kept, but downloads, term look-ups, diffs and merge previews of it answer `403` to anyone who may not write the entry. The same rules hold for any entry whose licence record says it allows no altered copies. SHACL Studio applies them to a model graph that a seed bundle binds as a shape graph (nen2660-imbor binds the IMBOR Kern): saving, restoring or importing into it, cloning it or importing its shapes into another shape graph, and a pipeline's in-place inference or report into it answer `403`, for admins too. The Studio serves its Turtle to everyone only while it is the checked, unchanged copy, and its stored revisions only to users who may write the entry; deleting the Library entry leaves the graph's data in place. Model-registry graphs cannot be registered to a dataset, bulk-imported into or synced into over LDES.
- **Seed bundles** can declare the licence of a model they ship (`[data_models.license]` in `manifest.toml`: `licenses`, `copyright`, `source`, `remarks`, `no_derivatives`). The bundle writes it as the model's licence record, calls the content unchanged only while every graph holds exactly its file's triples (checked on every start), and never changes a graph that differs. A graph that holds its file's triples in the canonical literal forms an earlier version of the store wrote is loaded from its file again, once. The `nen2660-imbor` example declares CROW's licence with `no_derivatives = true` for its `imbor-otl` model (IMBOR Kern and addenda), so the same rules apply there. A bundle model may not use the id of a vocabulary the server seeds, whatever the boot order.

Queries over the vocabulary graphs (`/sparql`, the ontology browser) return triples only. Their licences are the ones listed in `/vocab/NOTICE.md`.

**Existing installs.** On every start the seeder checks the entries and versions it created itself, and nothing else:

- **Only its own records.** Every entry and version the seeder creates carries a registry marker (`seededBy`). A record from an earlier release, which has none, counts as the seeder's only when everything about it reads as that release wrote it: no creator on the version or its entry, a registry id and version label from the seeder's own tables, the graph the seeder loads into and no other, and exactly the notes and creation date the seeder gave that version. It then gets the marker. Anything else (a model created through the API or promoted from a dataset, one a seed bundle or a LOV install registered, a record whose notes an admin reworded) is left alone and only logged: the seeder adds no version to such an entry, moves no latest pointer there and writes no licence record there, so a model you created under an id like `imbor` stays yours to edit. A graph named like a missing seeded version that already holds other triples is never loaded over.
- **Copies that allow other copies are never modified, with one exception.** Releases before this one added an `owl:versionInfo "<version>"` triple to seeded files that state none. A copy that differs from its bundled file by exactly that triple, and nothing else, has it removed at the next start: the copy is the file again, and its record says unchanged. Any other difference (an admin's edit through SPARQL or the Graph Store Protocol, a file an earlier release shipped) is kept exactly as stored, on this and every later start, and the record says the copy differs from the file or may have been modified. To take the current file instead, a super-admin deletes the entry (`DELETE /api/models/{id}`); the next start seeds it anew.
- **IMBOR is checked on every start and repaired without losing anything.** If the stored copy differs from CROW's file (installs seeded by 0.5.0, 0.6.0 or a later development build hold one altered source note, "CB-NL/asset-management 2016" for CROW's "CB-NL/RWS-OTL 2016"), the seeder first stops calling it unchanged, then copies it, verified triple for triple, into a new version `2025-kept-<n>`: no creator, deprecated, with notes saying what it is and why it is kept, and a licence record that allows no altered copies, so it is served to no one who may not write the entry and cannot be edited or published. Only then is version `2025` restored to the file's triples: the file is loaded into a staging graph, checked, and moved into place in one transaction. A failure at any step leaves the data where it was (the old copy in `2025` or in the kept version) and a record that does not say unchanged; the next start picks up from there without a second copy.
- **Nothing is deleted.** The hand-authored IMBOR "excerpt" that 0.4.0 to 0.6.0 seeded, with terms modelled in CROW's namespace that CROW never published, is kept, deprecated, and served to no one who may not write the entry. If the `imbor` entry's latest published version is not the checked copy, the pointer moves back to `2025`, but only when `2025` is published and checked; the other version is kept. A vocabulary an install from before 0.4.0 holds at the placeholder version `1.0.0` keeps that version (deprecated, with a licence record that says what it is) next to its real versions.
- The seeder adds any missing licence record to its own versions, and rewords version notes that still read exactly as an earlier seeder wrote them, for example "Schema.org 29.0", which now reads "Schema.org subset, adapted from release 30.0". Notes you edited keep your wording. A licence record is only replaced if it still reads as it did when the check began, so a label a concurrent edit set is never overwritten.

A start with nothing to repair costs one hash of each bundled file and three registry reads per vocabulary, plus one read of the IMBOR graph. With `OTS_SEED_STANDARD_VOCABS_ENABLED=false` nothing new is seeded and the other bundled vocabularies are left as they are, but a copy the seeder already made of a vocabulary whose licence allows no altered copies (IMBOR) is still checked and repaired on every start. A node whose store is read-only (a replica, or a cluster member that does not lead) runs none of this; the leader does, and its writes replicate.

The Schema.org entry keeps the version label `29.0` it first shipped with, because the label is part of the version's graph IRI. Its content is a 27-term subset of release 30.0 (2026-03-19), and the notes and licence record say so.

> **OWL profiles are not versions.** EL, QL, RL, DL and Full are **profiles** of the single OWL 2 language, not separate versions of OWL — they describe the reasoning fragment, not a release line. See the per-profile docs ([OWL 2 DL](/docs/owl2-dl), [EL](/docs/owl2-el), [QL](/docs/owl2-ql), [RL](/docs/owl2-rl)).

## Lifecycle

1. **Register** — Create a model or vocabulary entry with a title and optional namespace URI. This records it in the registry but uploads no triples.
2. **Upload a version** — Upload an RDF file in any supported format. The system assigns a version identifier and stores the triples in a named graph. The version starts as *draft*. A `kind` form field (`data-model` or `vocabulary`) on `POST /api/models/{id}/versions` sets the entry's kind instead of the detected one. Each upload records its kind on the entry (the field's, else the detected one when detection reaches a verdict), so a later version can correct it.
3. **Inspect & compare** — Use the Diff Viewer to compare any two versions. Added triples are highlighted green, removed triples red, modified triples amber.
4. **Stage** — Promote a draft to *staged* for review before it goes live. Staging is optional but lets reviewers see a candidate without it becoming the canonical latest.
5. **Publish** — Mark a version *published*. The published version becomes the canonical latest version and is served at `/api/models/{id}/latest/data`. On publish, version metadata is stamped into the graph by content: OWL `owl:versionIRI`/`owl:priorVersion` for class/property models and DCAT/PAV/SKOS metadata for vocabularies (both for mixed packages). A version still in **Draft** status is never served as "latest". Published versions are immutable.
6. **Deprecate** — Older published versions can be deprecated to signal that consumers should upgrade.
7. **Delete** — Remove a version that should not exist, see below.

## Editing a draft

`PATCH /api/models/{id}/versions/{ver}/data` adds and removes statements in a draft without uploading the file again, with an `If-Match` revision check so two editors do not overwrite each other. It reaches blank nodes too: a request declares the anonymous property shape, restriction or RDF list it means (by the statement that points at it and the statements it has) and can then change its statements or remove it with everything below it. See [Editing a model draft](/docs/api-reference#editing-a-model-draft).

## Deleting a version

`DELETE /api/models/{id}/versions/{ver}` removes one version: the named graphs that hold
it (its base graph and sub-graphs) and its registry record (status, notes, licence record,
seed checks, per-subgraph states, and the entry's `hasVersion`, `latestPublished` and
`latestDraft` links to it), all in one transaction. A graph that another version record also
names is left in place and reported under `graphs_kept`. Other versions that were derived
from it, and the entry's commit log, keep naming it: they are history.

- **Who.** Admins, and users with the publish permission who may write the entry (its owner,
  or an admin of the owning organisation). Others get `403`; an entry the caller may not see
  answers `404`.
- **Published versions.** A version that is published (or has a published subgraph) answers
  `409` unless the request says `?force=true`. Deleting the latest published version
  leaves the entry with no latest published version until another one is published.
- **Dependent datasets.** While datasets depend on the version, the answer is `409`, with or
  without `force`. A dataset depends on it when its `conforms_to_version` names it, when it
  has no pin and the version is the latest published one, or when one of its dataset versions
  that is not deprecated records it as the model version it conformed to. The body lists the
  datasets the caller may read and only counts the others (`hidden_datasets`), as
  `GET /api/models/{id}/dependents` does. Re-pin them first.

A refusal changes nothing. Its body says why, and whether `force` would help:

```json
{ "error": "Version '1.0.0' is published; …", "version": "1.0.0", "published": true,
  "force_allowed": false,
  "reasons": [ { "code": "published", "message": "…" },
               { "code": "dependents", "message": "…", "hidden_datasets": 0,
                 "datasets": [ { "dataset_id": "…", "name": "bridges-2026",
                                 "reason": "pinned", "dataset_version": null } ] } ] }
```

`reason` is `pinned`, `floating` or `dataset_version` (with that dataset version's label). A
successful delete answers `200` with `graphs_dropped`, `graphs_kept`, `triples_removed` and
`forced`, and lands on the entry's commit log ("Deleted version 2.0.0", or "Deleted
published version 1.0.0 (forced)") and in the audit log (`graph_deleted`, action
`delete_model_version`). The model page's delete button shows the same reasons, and offers
*Delete anyway* only when `force` would succeed.

A version of a bundled vocabulary that the seeder owns is seeded again at the next start
while `OTS_SEED_STANDARD_VOCABS_ENABLED` is on.

## What an entry holds

An entry's `kind` is a label guessed from its content, and most real content is several things at once: an ontology declares classes and properties, a thesaurus a concept scheme and its concepts, a quality profile individuals of a vocabulary class. So every version also carries **facets**, counts of what its graphs hold: `classes`, `properties`, `concepts` (and `concept_schemes`), `individuals`, `shapes`, `rules`, the `triples` they were counted over, and `capped` (true when the content was too large to scan, with no counts). They are the same tallies the kind detector makes. `GET /api/models` serves an entry's latest published version's facets (its latest draft's when none is published), and `GET /api/models/{id}/versions` and `…/versions/{ver}` each version's; they are `null` until counted. The registry page shows the non-zero ones as chips, so an entry of 140 concepts says so instead of "0 classes".

A version is counted when it is uploaded (from the scan the upload already makes) or seeded, by a pass at start for the versions that have none, and when it is opened after its content changed: the stored counts record how many triples they were made over and are served only while the content still holds that many, so a change that keeps the triple count the same is not noticed until the next start. The list serves what is stored. Content above two million triples is not scanned (`capped`); opening a version counts it inline only up to 250,000 triples and leaves a larger one to the start-up pass.

## Storage

- **Version graph IRI** — `{base-url}/data-model/{id}/version/{version}`. Models and vocabularies share this scheme; the entry's `kind` distinguishes them.
- **Latest published endpoint** — `/api/models/{id}/latest/data` — content-negotiated RDF.
- **Sub-graphs kept apart** — a download merges a version's sub-graphs into one graph. `?graphs=named` with `format=trig` (the default) or `format=nquads` writes each sub-graph as its own named graph, under the IRI the version lists it by; that keeps a base shapes graph and a [requirement profile](shacl.md#profiles-in-listings-and-downloads) on it, which state the same shape IRIs, apart. A version's record lists its profile graphs in `sub_graph_profiles`.
- **Dereferenceable terms** — Individual terms resolve to a description via `/api/models/{id}/term` (for a SKOS concept this also pulls in the enclosing `skos:ConceptScheme`), and any stored IRI is content-negotiable at `/resource/<path>` (scoped to graphs the caller can read).

## Branches, merging & subgraphs

- **Branches** — Fork a version line to develop changes in parallel. List or create branches at `/api/models/{id}/branches`, naming the branch and the version it forks from.
- **Merge preview** — Before merging two version lines, preview the triple-level diff at `/api/models/{id}/merge/preview?from=<v>&into=<v>` to see exactly what a merge would add or remove.
- **Subgraphs** — A single version can be split into named subgraphs that are staged, published, or deprecated independently — useful when one model bundles several modules with different release cadences.

See also: [Linked Data Modelling](/docs/modelling), [Data Modeling Architecture](/docs/data-modeling), and [Named Graphs](/docs/named-graphs).

## Datasets that depend on a model

`GET /api/models/:id/dependents` lists the datasets whose `conforms_to_model` names
this model — only those the caller may read — with the version each is pinned to
(`pinned_version`, or `effective_version` when it floats with the latest published
one), `update_available` when the pin is behind `latest_published`, and the dataset's
latest published version together with the model version *that* version conformed to.
Publishing a model version is recorded on the model's commit log
(`GET /api/models/:id/commits`), so dependants can be found and notified from either
side. See "Following a model update" in [datasets.md](datasets.md).

## Who sees the authors

A registry entry records who registered it, who made each version, and who
made each commit. Those names are personal data, so by default they go to the
entry's writers only: its owning user, an administrator of the owning
organisation, and administrators. Any other reader, an anonymous reader of a
public entry included, gets the same answers without them:

| Route | Without the author |
|---|---|
| `GET /api/models`, `GET /api/models/{id}` | `created_by` is `null` |
| `GET /api/models/{id}/versions`, `…/versions/{ver}` | `created_by` is `null` |
| `GET /api/models/{id}/branches` | a branch's `owner` is `null` |
| `GET /api/models/{id}/commits` | `actor_iri`, `actor_username` and `actor_display_name` are absent; messages, times and counts stay |
| `GET /api/models/{id}/collaborators` | the accounts that made a version are not listed |
| `GET /api/public/catalog` | `published_by` is `null` and `publishers` is empty |

The setting is `OTS_ACTOR_VISIBILITY`, the one that decides who sees the
authors of a dataset's history: `writers` (the default), `signed-in` (any
account that may read the entry) or `readers` (everyone who may read it). An
administrator changes it under **Admin → Workspace settings**; see
[versioning.md](versioning.md#who-sees-what-of-the-history). The public
catalogue has no caller to ask, so it names the accounts only under
`readers`.

The owner of an entry is not an author: `owner_type` and `owner_id`, and the
catalogue's `owner`, are always given. To publish a vocabulary under a
person's name, state it in the content (`dct:creator`), which every reader of
the version gets.

`GET /api/models/{id}/collaborators` lists accounts, and two of its rules hold
at every setting:

- The members of the owning organisation are listed to its members and to
  administrators only, as `GET /api/organisations/{id}/members` lists them.
  Other readers of a public entry get no member list.
- `email` is `null` unless the caller is the owning user, a member of the
  owning organisation or an administrator. The owning user is still named to
  every reader, as the entry's record names them.

The shape graphs of the SHACL Library follow the same setting: `created_by`
on an entry and on its revisions, and the actor on its commit trail, go to
the accounts that manage the entry (its owning user, a member of the owning
organisation, an administrator).
