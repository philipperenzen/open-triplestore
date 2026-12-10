# API Reference

The full machine-readable API specification is available as an OpenAPI 3 JSON document. You can import it into **Postman**, **Insomnia**, or any OpenAPI-compatible tooling to explore and test all available endpoints.

- **OpenAPI specification** — <a href="/api-docs/openapi.json" target="_blank" rel="noopener noreferrer">/api-docs/openapi.json</a> — machine-readable JSON. A unit test (`spec_documents_every_mounted_route` in `src/server/openapi.rs`) fails the build when a route the server mounts is missing from it, or when it documents one the server does not mount. The only routes it leaves out on purpose are the Raft transport between cluster members, the consent step behind the `/oauth/authorize` page, the banner-preset pickers of the web UI and the `/api/ogc/` alias of `/api/ogc`; plugin routes under `/ext/{name}` are the plugin's own. Each copy is tailored to the caller: operations it may not reach are left out. (An interactive viewer is available at [API Reference](/api-docs).)
- **Field names** — every JSON field the API reads or writes is snake_case (`statement_timeout_ms`, `has_more`, `focus_node`). Enum *values* keep their own casing (`needsHuman`, `dateTime`, `sameas-narrow`). Formats another specification defines keep that specification's names: the OGC API Features and 3D Tiles/glTF documents, ShExJ, CityJSON, WebAuthn credentials, SAML form fields and the LOV API v2 search envelope (`queryString`). A unit test (`spec_has_no_camel_case_properties` in `src/server/openapi.rs`) fails the build when a schema in the OpenAPI document has a property with an upper-case letter.
- **Authentication** — every endpoint needs one of three levels, **none**, **token** or **admin**; [the table below](#authentication--the-level-every-endpoint-needs) states the level per endpoint. A **token** or **admin** endpoint wants an `Authorization: Bearer <token>` header, generated in **Settings → API Tokens**.

## Authentication — the level every endpoint needs

Authentication is a property of the route, not of the caller: the level below is
what the router demands before a handler runs. Three levels cover the whole API.

- **none** — answered without an `Authorization` header. What comes back is
  **public data only**: datasets marked *public*, the graphs and files they
  hold, and the metadata that names them. A **none** endpoint is not a hole in
  access control — the handler scopes its answer to what is public, so an
  anonymous caller reaches nothing private through one.
  A token that is sent along and that the store does not honour (expired,
  revoked) gets `401` with `WWW-Authenticate: Bearer error="invalid_token"`,
  not the public answer: see
  [When a credential is rejected](auth.md#when-a-credential-is-rejected).
- **token** — any valid session or API token, sent as
  `Authorization: Bearer <token>` (mint one in **Settings → API Tokens**).
  Without one the answer is `401`. A token buys the caller *its own* access, not
  everyone's: a dataset it has no grant on still answers `403` (or `404`) with a
  perfectly valid token.
- **admin** — an admin or super-admin account. Anonymously `401`, with an
  ordinary token `403`.

Three facts worth knowing before an instance is exposed:

- **A public dataset is readable without a token, by design.** That is what
  *public* means here: its triples answer over `/sparql`, `/store`, the browse
  API and `/resource/…`, its files download, and it appears in
  `GET /api/datasets` — to anybody who can reach the host. Do not mark a dataset
  public unless the world may read it.
- **A private dataset discloses nothing to a caller without a grant.** Its
  triples and its uploaded files answer `401` anonymously and `403` to a
  signed-in user who holds no grant on it, on the read endpoints as well as the
  write ones, and it stays out of every listing. Only the owner — plus whoever
  has been granted access, and an admin — sees it.
- **Listing every account is admin-only.** `GET /api/users` and the
  `/api/admin/users` directory are **admin**. `GET /api/users/public` is
  deliberately *not* a roster: it answers with the accounts the caller could
  already infer — the owners of the datasets it may read, the members of its own
  organisations, and itself — so the UI can label an owner chip without
  enumerating the instance.

| Method | Path | Auth | Notes |
|---|---|---|---|
| `GET` | `/` | **none** | SPARQL 1.1 Service Description of this node. |
| `GET` | `/health` | **none** | Liveness plus store counters and the build's `capabilities` (standards it serves). |
| `GET` | `/livez` | **none** | Liveness only; never touches the store. |
| `GET` | `/sparql` | **none** | Query over the graphs the caller may read — anonymously, the public ones: the graphs of public datasets and of every published version of a public model-registry entry (the bundled vocabularies included). A private entry's version graphs are read by its owner, the owner organisation's members and admins, exactly as `/api/models/{id}/versions/{ver}/data` serves them. |
| `POST` | `/sparql` | **none** | The same query endpoint in the protocol's POST form. A body sent as `application/sparql-update` is a write and needs a **token**; writing a model-registry graph is refused unless the caller may write the entry, whether or not they may read it. |
| `GET` | `/store?graph={graph_iri}` | **none** | Graph Store read of one named graph, scoped exactly like the query endpoint: a public graph (a public dataset's, or a published version's of a public model) answers anonymously, a private one `401`/`403`. Turtle and TriG carry an `@prefix` header: a dataset graph's own prefix table first, then the prefix registry for the namespaces the graph actually uses; the line-based formats write every IRI in full. |
| `GET` | `/store` | **admin** | A read that names no graph dumps the **default graph**, which no per-graph ACL covers, so it is admin-only — a non-admin token is refused here too, with `401` rather than `403`. |
| `PUT` | `/store` | **token** | Graph Store Protocol: replace a graph. |
| `POST` | `/store` | **token** | Graph Store Protocol: merge into a graph. |
| `DELETE` | `/store` | **token** | Graph Store Protocol: drop a graph. |
| `POST` | `/sparql/batch` | **token** | Several updates as one transaction (see below). |
| `GET` | `/api/browse/graphs` | **none** | The graphs in scope for the caller. |
| `GET` | `/api/browse/triples` | **none** | Browse rows, filtered by the caller's visibility and graph permissions. |
| `GET` | `/api/browse/facets` | **none** | Facet counts over the same scope. |
| `GET` | `/api/browse/resource` | **none** | One resource's triples, in scope. |
| `GET` | `/api/browse/resource/context` | **none** | Where a resource belongs: the models that define it, the classes it is an instance of with their models, the datasets holding it and the model each conforms to, and where a class's instances are. Only from graphs the caller may read. |
| `GET` | `/api/browse/stats` | **none** | Counts over the scope. |
| `GET` | `/api/browse/suggest` | **none** | Type-ahead over the terms in scope. |
| `GET` | `/api/datasets` | **none** | The datasets the caller may read; anonymously, the public ones. |
| `POST` | `/api/datasets` | **token** | Create a dataset. |
| `GET` | `/api/datasets/{dataset_id}` | **none** | A public dataset's metadata; a private one is `401` anonymously, `403` without a grant. |
| `GET` | `/api/datasets/{dataset_id}/assets` | **none** | A public dataset's file list; per-file visibility still applies. |
| `POST` | `/api/datasets/{dataset_id}/assets` | **token** | Upload a file. |
| `POST` | `/api/datasets/{dataset_id}/validate` | **token** | Run SHACL validation over the dataset graphs the caller may read; a run that could not read them all is a test run. A requirement profile is validated together with its base; `report.units` says per shapes graph (or profile with its base) how it came out, `nothing_checked` when its shapes selected no node, and every result names its `shapes_graph`. An explicit `shapes_graph` in the body that is a profile gets its base too. See [SHACL](shacl.md#requirement-profiles). |
| `GET` | `/api/datasets/{dataset_id}/validation/latest` | **token** | The dataset's last validation run; its full report only for those who may read every graph it validated. |
| `GET` | `/api/datasets/{dataset_id}/graphs` | **none** | A public dataset's graphs with their role, size and privacy (a dataset the caller may not see is `403`); a private graph is listed only to the dataset's writers. A shapes graph that is a [requirement profile](shacl.md#requirement-profiles) names the graphs of its base in `profile_of`. |
| `GET` | `/api/datasets/{dataset_id}/profiles/completeness` | **none** | How complete a dataset is for one requirement profile (`?profile=<graph iri>`): instances per class, filled paths, and a page of the instances that miss a required value. A count over the graphs the caller may read; it records nothing. A private dataset is `404`. See [Completeness](shacl.md#completeness-for-a-profile). |
| `GET` | `/api/datasets/{dataset_id}/profiles/instance` | **none** | One node of the dataset (`?instance=<iri>`) against every requirement profile of the dataset: per profile whether it is complete, and per shape it belongs to which paths are filled. Reads the node's own statements in the graphs the caller may read; it records nothing. A private dataset is `404`. See [One instance](shacl.md#one-instance-against-the-profiles). |
| `POST` | `/api/datasets/{dataset_id}/repair` | **token** | Propose a repair (see `docs/repair.md`): an explained RDF Patch computed in a throwaway copy of the dataset. Write access to the dataset; nothing is written. |
| `GET` | `/api/datasets/{dataset_id}/repair/proposals` | **token** | The dataset's kept repair proposals, to its writers. |
| `GET` | `/api/datasets/{dataset_id}/repair/proposals/{proposal_id}` | **token** | One kept proposal: its report, patch and a page of its actions, to the dataset's writers. |
| `POST` | `/api/datasets/{dataset_id}/repair/proposals/{proposal_id}/apply` | **token** | Apply a kept proposal: its base is checked (`409`), the write gates run (`422`), and the commit names it. Write access. |
| `POST` | `/api/datasets/{dataset_id}/repair/proposals/{proposal_id}/reject` | **token** | Reject a kept proposal. Write access. |
| `GET` | `/api/datasets/{dataset_id}/shapes` | **token** | The dataset's shapes graph; a private one only for those who may read it. |
| `PUT` | `/api/datasets/{dataset_id}/shapes` | **token** | Replace the shapes graph (`text/shaclc` or RDF). |
| `POST` | `/api/datasets/{dataset_id}/patch` | **token** | Apply an RDF Patch (writers only); `PA` / `PD` change the dataset's prefix table. See [versioning.md](versioning.md#rdf-patch). |
| `GET` | `/api/datasets/{dataset_id}/prefixes` | **none** | A public dataset's prefix table; a private one only to those who may read it. |
| `PUT` | `/api/datasets/{dataset_id}/prefixes` | **token** | Replace the prefix table (writers only); `PUT` / `DELETE …/prefixes/{label}` change one entry. |
| `GET` | `/api/datasets/{dataset_id}/log` | **none** | A public dataset's RDF Patch log; `…/log/init`, `…/log/current` and `…/log/patch/{version-or-id}` serve its version 0 and patches. Entries that change a graph the caller may not read are withheld; an entry's `author` is `null` outside `OTS_ACTOR_VISIBILITY`'s audience. |
| `POST` | `/api/datasets/{dataset_id}/log` | **token** | Append a patch to the log (writers only): `H prev` must name the latest entry (`409` otherwise). |
| `GET` | `/api/models` | **none** | The model-registry entries the caller may see; anonymously, the public ones. An entry's `created_by`, like the authors on its `…/versions`, `…/branches`, `…/commits` and `…/collaborators`, is `null` or absent outside `OTS_ACTOR_VISIBILITY`'s audience (default: accounts that may write the entry); see [models.md](models.md#who-sees-the-authors). Each entry carries `facets`, the counts of what its latest version holds ([models.md](models.md#what-an-entry-holds)). |
| `GET` | `/api/models/{id}/versions` | **none** | The versions of an entry the caller may see (`404` otherwise), each with its sub-graphs; the graphs that are requirement profiles are listed with their base in `sub_graph_profiles`. `…/versions/{ver}` gives one. |
| `GET` | `/api/models/{id}/versions/{ver}/data` | **none** | A published version's graphs as RDF, to whoever may see the entry: a public model anonymously, a private one to its owner, the owner organisation's members and admins (`404` to everyone else, so the entry cannot be discovered). The sub-graphs come merged into one graph; `?graphs=named` with `format=trig` or `nquads` writes each as its own named graph (see [Profiles in listings and downloads](shacl.md#profiles-in-listings-and-downloads)). |
| `DELETE` | `/api/models/{id}/versions/{ver}` | **token** | Delete one version, its graphs and its registry record: admins, and publishers who may write the entry (`403` otherwise). `409` for a published version without `?force=true`, and while datasets depend on it whatever `force` says; see [models.md](models.md#deleting-a-version). |
| `PATCH` | `/api/models/{id}/versions/{ver}/data` | **token** | Add and remove statements in a draft version, blank nodes included; whoever may write the entry (its owner, an admin of the owning organisation, an admin), `403` otherwise. See [Editing a model draft](#editing-a-model-draft). |
| `GET` | `/api/models/{id}/versions/{ver}/profile` | **none** | The version flattened for a mapping proposer (classes, properties, shapes, enumerations). Read by exactly who may read `/data`; it used to sit behind the admin-gated sources router and answer `401` for a public model. |
| `GET` | `/api/organisations` | **none** | Anonymously, only organisations that own something public. |
| `POST` | `/api/organisations` | **admin** | Provisioning an organisation is an operator action. |
| `GET` | `/api/organisations/{org_id}` | **none** | As the listing: an organisation that owns something public is visible. |
| `GET` | `/api/organisations/{org_id}/members` | **token** | Membership, to members and admins. |
| `GET` | `/api/users/public` | **none** | Scoped label lookup, not a roster — see above. |
| `GET` | `/api/users` | **admin** | Every account. |
| `GET` | `/api/auth/me` | **token** | The caller's own account. |
| `POST` | `/api/auth/login` | **none** | Rate-limited against brute force. |
| `POST` | `/api/import/bulk` | **token** | Bulk import; rate-limited. |
| `GET` | `/api/shacl/shape-graphs` | **token** | SHACL studio: the caller's shape-graph library. An entry's `created_by`, like the authors on its `…/revisions` and `…/commits`, is `null` or absent outside `OTS_ACTOR_VISIBILITY`'s audience (default: accounts that manage the entry). |
| `POST` | `/api/shacl/shape-graphs` | **token** | SHACL studio: create a shape graph. |
| `GET` | `/api/shacl/detect-shapes` | **token** | SHACL studio: infer shapes from data. |
| `GET` | `/api/shacl/dataset-shape-graphs` | **token** | The shapes graphs of the datasets the caller may read; a private one only if they may read it. |
| `GET` | `/api/shacl/profiles` | **none** | The requirement profiles of a dataset (`?dataset=`) or a model version (`?model=&version=`), each read against its base, with findings (`unasked=true` adds the paths of the base shape a profile does not ask for). Only what the caller may read: a private dataset or model is `404`, a profile whose base is not theirs is listed as `withheld`. See [Listing profiles](shacl.md#listing-profiles). |
| `POST` | `/api/shacl/validation/latest` | **token** | The last validation run of several datasets at once. |
| `POST` | `/api/shacl/pipelines/{id}/run` | **token** | Run a Studio pipeline (`?test=true`: validate without storing the run). The run comes with its report, so the caller must be able to read the pipeline's whole scope. A run in which no shape selected a node has `nothing_checked: true` next to its `conforms: true`, and `report.units` says so per shape graph; the key is absent otherwise. See [SHACL](shacl.md#pipelines--targets). |
| `GET` | `/api/shacl/pipelines/{id}/runs` | **token** | A pipeline's run summaries, newest first (counts only, to everyone who can see the pipeline). A run that checked nothing carries `nothing_checked: true`. |
| `GET` | `/api/shacl/pipelines/{id}/runs/{run_id}` | **token** | One run with its full report, for a caller who may read the pipeline's scope; `nothing_checked` as above. |
| `POST` | `/api/shacl/pipelines/latest` | **token** | The newest run summary of each of several pipelines (`{pipeline_ids}`); `nothing_checked` as above. |
| `POST` | `/api/sources/{id}/dry-run` | **admin** | Dry-run a mapping on a sample of a datasource: the sample is validated and each violation classified (also for a token with the `mappings:propose` scope). A requirement profile is validated together with its base; `report.units` says per shapes graph, or profile with its base, how many nodes its shapes selected and its `outcome`. Shapes that select no node of the sample report nothing: when no unit checked a node the response has `nothing_checked: true` next to `report.conforms: true`; the key is absent otherwise. See [Dry-run](sources.md#dry-run). |
| `POST` | `/api/sources/{id}/runs` | **admin** | Run a mapping against a datasource: materialise, gate, promote. A run whose gates selected no node of its graph is promoted with `shacl.nothing_checked: true` next to `shacl.conforms: true`: it was not checked, which is not a pass. The key is absent from a run that checked something; a run without a gate has no `shacl`. See [Runs](sources.md#runs). |
| `GET` | `/api/sources/{id}/runs` | **admin** | A datasource's runs, newest first (also for a token with the `sources:read` scope); `shacl.nothing_checked` as above. |
| `GET` | `/api/runs/{id}` | **admin** | One datasource run (also for a token with the `sources:read` scope); `shacl.nothing_checked` as above. |
| `POST` | `/api/shaclc/parse` | **token** | W3C SHACL-C → SHACL (see below). Needs a token since 0.6.x: it spends the instance's CPU on caller-supplied text. |
| `POST` | `/api/reasoning/materialize` | **token** | Materialise an entailment regime into a graph the caller may write, over graphs the caller may read; `?async=true` queues it as a job (202). `owl2-dl` needs a configured DL backend (503 without one). |
| `POST` | `/api/reasoning/check` | **token** | OWL 2 DL consistency, entailment, satisfiability or profile check over graphs the caller may read, or over Turtle in the body; `?async=true` queues it as a job. |
| `GET` | `/api/reasoning/jobs` | **token** | The caller's background reasoning jobs, newest first (an admin sees everyone's); `?dataset=` narrows them to one dataset. |
| `GET` | `/api/reasoning/jobs/{job_id}` | **token** | A background reasoning job, to the user who started it and admins (`404` to anyone else). |
| `GET` | `/api/datasets/{dataset_id}/rules` | **none** | A dataset's stored SWRL rules, to whoever may read the dataset; a private rule graph only to its writers. |
| `POST` | `/api/datasets/{dataset_id}/rules` | **token** | Store a rule set with the dataset (its writers); the rules run at once. `PUT` / `DELETE …/rules/{set_id}` replace or remove one, `POST …/rules/run` runs them again. |
| `POST` | `/api/shaclc/serialize` | **token** | SHACL → SHACL-C of a graph named by the caller, lossless or `422` (see below). Needs a token since 0.6.x, and the caller must be allowed to read that graph: it reads whatever IRI it is given out of the store, so it was previously a way for anyone to read any graph. A graph you may not read answers `403`, whether or not it exists. |
| `POST` | `/api/rml/preview` | **token** | Runs a mapping into a throwaway store. Needs a token since 0.6.x, for the same reason as `/api/shaclc/parse`. |
| `GET` | `/api/prefixes` | **none** | Bundled prefix registry; rate-limited. |
| `GET` | `/api/admin/prefixes` | **admin** | What this deployment has decided its prefixes mean. |
| `POST` | `/api/admin/prefixes` | **admin** | Claim a shorthand for a namespace. Refuses a label that already has an override, with `409` and what it currently resolves to — two prefixes with the same shorthand cannot both be right, and repointing one silently would change what every stored CURIE expands to. |
| `PUT` | `/api/admin/prefixes/{label}` | **admin** | Set or repoint a shorthand. `201` when it is new, `200` when it repointed one. |
| `DELETE` | `/api/admin/prefixes/{label}` | **admin** | Drop this deployment's opinion of a shorthand, so it falls back to the platform overlay, an installed bundle's seeds or the community snapshot. The prefix itself does not go away. |
| `GET` | `/api/vocab/search` | **none** | Bundled vocabulary search; rate-limited. |
| `POST` | `/api/vocab/install` | **admin** | Installs a vocabulary into the instance. |
| `GET` | `/api/vocab/notice` | **none** | Plain-text licence page of one LOV vocabulary (catalogue data). |
| `GET` | `/api/admin/telemetry` | **admin** | Store counters across every tenant. |
| `GET` | `/api/admin/changes` | **admin** | Change-log rows carry quads from every tenant. |
| `GET` | `/api/admin/changes/status` | **admin** | Capture state, epoch, cursors, caps. |
| `PUT` | `/api/admin/changes/cursors/{name}` | **admin** | Move a consumer's bookmark. |
| `DELETE` | `/api/admin/changes/cursors/{name}` | **admin** | Drop a bookmark. |
| `GET` | `/api/admin/changes/stats` | **admin** | Change-log size per dataset, pins, cursors, delta-version builds. |
| `POST` | `/api/admin/versions/sweep` | **admin** | Purges versions of deleted datasets, unreferenced version graphs, stale pins, expired builds, and the SHACL bindings deleted datasets left. |
| `GET` | `/api/datasets/{id}/changes` | **none** | The dataset's change feed: rows of the graphs the caller may read, without quads. Rows of its statement-provenance graphs: dataset writers only. A row names its author (`actor_iri`) only to `OTS_ACTOR_VISIBILITY`'s audience. |
| `GET` | `/api/datasets/{id}/changes/{seq}` | **token** | One change as an RDF Patch (`…/inverse` undoes it), if its graph is readable: for accounts that may write the dataset (`403` otherwise), unless `OTS_CHANGE_PATCH_ACCESS` is `signed-in` (any account that may read it) or `readers` (anonymous readers of a public dataset too). |
| `PUT` | `/api/datasets/{id}/changes/cursors/{name}` | **token** | A consumer's position in the feed; pins retention; its owner or an admin moves or drops it. Set by the accounts `OTS_CHANGE_PATCH_ACCESS` serves patches to (`403` otherwise). |
| `DELETE` | `/api/datasets/{id}/changes/cursors/{name}` | **token** | Drop a cursor (its owner or an admin). |
| `GET` | `/api/datasets/{id}/settings` | **none** | The dataset's Skolem and statement-provenance opt-ins and the names of its two statement-provenance graphs, to its readers. |
| `PUT` | `/api/datasets/{id}/settings` | **token** | Change them; dataset writers only (`403` otherwise). |
| `POST` | `/api/datasets/{id}/patch` | **token** | Apply an RDF Patch; dataset writers only. |
| `GET` | `/api/admin/users` | **admin** | The account directory. |
| `GET` | `/api/admin/audit` | **admin** | The audit trail. |
| `GET` | `/api/admin/ldes/syncs` | **admin** | Every LDES sync job with its last outcome and its schedule. |
| `PUT` | `/api/admin/ldes/syncs/schedule` | **admin** | When a sync job runs on its own (see below). |
| `GET` | `/api/admin/config` | **admin** | Every setting with its effective value, default and source; secrets redacted. |
| `GET` | `/api/admin/settings` | **admin** | The runtime settings an admin can change without a restart. |
| `PUT` | `/api/admin/settings/{name}` | **admin** | Override a runtime setting, or reset it with `{"value": null}`; audit-logged. |
| `GET` | `/api/replication/status` | **none** | This node's role and lag; a health signal, beside `/livez`. |
| `GET` | `/api/replication/manifest` | **admin** | What a follower needs to bootstrap. |
| `GET` | `/api/replication/identity` | **admin** | The identity database, whole. |
| `GET` | `/resource/{path}` | **none** | Content-negotiated dereference of a public IRI. |
| `GET` | `/.well-known/void` | **none** | Catalog of the public datasets. |
| `GET` | `/api-docs/openapi.json` | **none** | The spec is tailored to the caller: operations it may not reach are left out. |
| `GET` | `/api/docs` | **none** | Documentation pages; admin-only pages are filtered out. |
| `POST` | `/api/feedback` | **token** | Send a bug report, feature request or question to this instance's admins. Needs a write-capable token; rate-limited and capped at 20 a day per user. |
| `GET` | `/api/feedback/mine` | **token** | Your own reports, with their status and the admins' reply. |
| `GET` | `/api/admin/feedback` | **admin** | The feedback inbox; `?status=` and `?kind=` narrow it. |
| `PATCH` | `/api/admin/feedback/{id}` | **admin** | Set a report's status, reply to the reporter, or keep an internal note. |
| `DELETE` | `/api/admin/feedback/{id}` | **admin** | Delete a report. |

`tests/api_reference_auth.rs` reads this table out of the shipped Markdown and
fires an anonymous request at every row it can address, so a level stated here
and the level the router enforces cannot drift apart.

## Common API paths

- `/sparql` — global SPARQL 1.1 endpoint (GET or POST)
- `/sparql/batch` — several SPARQL updates as one transaction (POST, authenticated; see below)
- `/store` — Graph Store HTTP Protocol (GET/PUT/POST/DELETE, with `?graph=<iri>`)
- `/api/{datasets|organisations|groups}/{id}/api-services/{slug}/run` — run a saved API service
- `/resource/<path>` — content-negotiated IRI dereference
- `/.well-known/void` — DCAT 3 / VoID dataset catalog (content-negotiated RDF)
- `/api/models/{id}/versions` — list model versions
- `/api/models/{id}/latest/data` — latest published model (content-negotiated RDF)

Use the **Copy URL** buttons on dataset, organisation, and model detail pages to quickly grab the correct endpoint URL for each resource.

## Editing a model draft

`PATCH /api/models/{id}/versions/{ver}/data` adds and removes statements in a
version that is still a **draft**. It needs write access to the entry: its
owner, an admin of the owning organisation, or an admin (`403` for anyone
else). A version that is staged, published or deprecated answers `400`.

```json
{
  "remove": [{ "s": "http://example.org/Book", "p": "http://www.w3.org/2000/01/rdf-schema#label",
               "o": { "value": "Book", "lang": "en" } }],
  "add":    [{ "s": "http://example.org/Book", "p": "http://www.w3.org/2000/01/rdf-schema#label",
               "o": { "value": "Publication", "lang": "en" } }],
  "message": "Rename Book"
}
```

| Field | Meaning |
|---|---|
| `add`, `remove` | Statements `{ "s", "p", "o", "graph"? }`; either list may be left out. `s` and `p` are IRIs, bare or in `<…>`. `o` as a JSON string is an IRI or a blank node (`_:label`); as a JSON object `{ "value", "lang"?, "datatype"? }` it is a literal. |
| `graph` | The graph the statements are in, for the request or per statement: the absolute IRI of one of the version's graphs, or the name of a sub-graph in the version (`shapes` for `{version graph}/shapes`). Without it, the version's base graph. A graph of another version is a `400`, and so is a name that several nested sub-graphs end in and none bears. |
| `nodes`, `remove_nodes` | The draft's blank nodes the request refers to, and those to remove; see below. |
| `message`, `metadata` | Recorded with the edit in the commit trail (`GET /api/models/{id}/commits`). |

The answer is `{"current_revision": "…"}`, with the same value as `ETag`. Send
the `ETag` of `GET …/data`, or of the previous edit's answer, as `If-Match`:
when the draft has changed since, nothing is written and the answer is `409`
with `{"error": "stale_revision", "current_revision": "…"}`.

### Blank nodes in a draft

A blank node label is local to the request. `_:x` in `add` is a new node (one
node, wherever the request writes `_:x`), never a node the draft already has;
a new RDF list or anonymous shape is added that way. To change or remove a
blank node that is in the draft, declare it under `nodes`: each entry gives a
node a label and says how to find it.

```json
{
  "nodes": {
    "binding": { "s": "http://example.org/BookShape", "p": "http://www.w3.org/ns/shacl#property",
                 "where": [{ "p": "http://www.w3.org/ns/shacl#path", "o": "http://example.org/binding" }] },
    "values":  { "s": "_:binding", "p": "http://www.w3.org/ns/shacl#in" }
  },
  "remove_nodes": ["values"],
  "remove": [{ "s": "_:binding", "p": "http://www.w3.org/ns/shacl#minCount",
               "o": { "value": "1", "datatype": "http://www.w3.org/2001/XMLSchema#integer" } }],
  "add": [
    { "s": "_:binding", "p": "http://www.w3.org/ns/shacl#minCount",
      "o": { "value": "0", "datatype": "http://www.w3.org/2001/XMLSchema#integer" } },
    { "s": "_:binding", "p": "http://www.w3.org/ns/shacl#in", "o": "_:c1" },
    { "s": "_:c1", "p": "http://www.w3.org/1999/02/22-rdf-syntax-ns#first", "o": { "value": "hardcover" } },
    { "s": "_:c1", "p": "http://www.w3.org/1999/02/22-rdf-syntax-ns#rest", "o": "_:c2" },
    { "s": "_:c2", "p": "http://www.w3.org/1999/02/22-rdf-syntax-ns#first", "o": { "value": "e-book" } },
    { "s": "_:c2", "p": "http://www.w3.org/1999/02/22-rdf-syntax-ns#rest",
      "o": "http://www.w3.org/1999/02/22-rdf-syntax-ns#nil" }
  ]
}
```

This request finds the property shape `ex:BookShape sh:property [ sh:path
ex:binding ; … ]` and the `sh:in` list on it, removes the list, changes the
shape's `sh:minCount` and gives it a new list.

An entry of `nodes` describes its node with:

| Field | The node is … |
|---|---|
| `s`, `p` | the object of this statement. `s` is an IRI, or the `_:label` of another entry (in any order), which reaches a node several steps away from a named one. |
| `where` | the subject of each of these statements `{ "p", "o" }`, `o` written as in `add`. |
| `id` | the blank node with this identifier in the store: its label in `GET …/data` or in a SPARQL result, with or without `_:`. Used on its own. |
| `graph` | in this graph; as for a statement. |

`s` with `p`, `where`, or both must fit **exactly one** blank node of the
graph. When none fits, the answer is `409` with `{"error":
"blank_node_not_found", "node": "<label>"}`; when several do, `409` with
`{"error": "blank_node_ambiguous", "node": "<label>", "matches": <n>}` — add a
statement to `where` that only one of them has.

- In `add` and `remove`, `_:label` of a declared label is that node. Any other
  label in `add` is a new node. In `remove` every blank node must be declared;
  one that is not is a `400`.
- `remove_nodes` lists declared labels. For each it removes the statements
  that point at the node, the node's own statements, and those of the blank
  nodes below it: a whole property shape with its lists, a whole RDF list with
  its cells. A blank node below it that another statement of the graph still
  points at is kept, with what is below that one. Named nodes are not removed,
  only the statements that link the removed nodes to them.
- A request that declares nodes is applied whole or not at all, in one
  transaction: node removals first, then `remove`, then `add`. A node that
  cannot be found refuses the entire request. The commit trail records the
  number of statements actually added and removed.
- A blank node keeps its identifier for as long as it is stored, and a draft
  or branch made from a version has the same identifiers as that version; an
  edit only touches the statements in the draft's own graphs. Identifiers are
  not part of the model: uploading a file again gives its anonymous nodes new
  ones.

Nothing about this changes what is stored or exported. Blank nodes stay blank
nodes, and a request without `nodes` and `remove_nodes` is written as before:
its removals and then its additions, one SPARQL update per graph.

## Spark chat answers — `/api/llm/chat` and `/api/llm/chat/stream`

The `answer` of a chat turn is markdown with fenced widget blocks
(` ```sparql `, ` ```api `, ` ```chart `, ` ```map `, ` ```view `, ` ```card `,
` ```csv `, ` ```file `, ` ```model3d `, ` ```ask `; see [Spark](/docs/spark)).
A client that renders answers itself needs one more field for the row-bound
widgets: `queries`, the turn's retrieval trail, one entry per round in order —
`{sparql, ok, error?, columns?, rows?, truncated}` (rows are capped at 50; a
`CONSTRUCT`/`DESCRIBE` round comes back as `subject`/`predicate`/`object`
columns). A ` ```chart ` or ` ```map ` with `"source": "query"` reads the last
round that returned rows; a ` ```view ` reads that round too, or round `N`
(1-based, failed rounds included) when it says `"query": N`. When an answer
opens a ` ```chart `, ` ```map `, ` ```view `, ` ```card `, ` ```csv `,
` ```model3d ` or ` ```file ` block and no query succeeded that turn, the
server appends a note that the values were not retrieved from the knowledge
graph.

## The dataset of a `/sparql` query

A query's RDF dataset is the one SPARQL 1.1 defines, confined to the graphs the
caller may read:

- **The request names a dataset** with `FROM` / `FROM NAMED` in the query, or with
  the protocol parameters `default-graph-uri` / `named-graph-uri` (each repeatable;
  they take precedence over the query's own clauses, SPARQL 1.1 Protocol §2.1.4).
  The clauses keep their meaning: `FROM <a>` alone makes `<a>` the default graph
  and leaves no named graphs, `FROM NAMED <b>` alone gives an empty default graph
  and the one named graph `<b>`, and several `FROM` graphs merge into one default
  graph (a triple held in two of them counts once). A graph the caller may not read
  is dropped, as if it were empty, so the answer does not reveal whether it exists.
  An admin's dataset is used as written (admins may name any graph).
- **The request names no dataset:** the default graph is the merge of every graph
  the caller may read (every registered graph, for an admin), and those graphs are
  also the named graphs, so a plain `SELECT * { ?s ?p ?o }` sees the data, which
  this store keeps in named graphs. The service description advertises this as
  `sd:UnionDefaultGraph`.
- `?entailment=<regime>` adds the regime's entailment graph to the default graph
  (and to the named graphs when no dataset is named).

GET carries the parameters in the URL; a form-encoded POST in its body (or the URL);
a POST with an `application/sparql-query` body in the URL. A parameter that is not
an absolute IRI is a `400`.

## Batched SPARQL updates — `/sparql/batch`

`POST /sparql/batch` with a JSON body `{"updates": ["<update 1>", "<update 2>", …]}`
(at most 1000 statements) runs the statements **as one transaction**: they
execute in order, each sees the effect of the previous ones, and either every
statement is applied or none is. The graph count index is maintained once for
the whole batch, which is why a batch is several times faster than the same
statements sent one by one.

| Outcome | HTTP | Body |
|---|---|---|
| Every statement applied | 200 | `{"status": "ok", "count": N}` |
| A statement failed at execution (for example `DROP GRAPH` of a graph that does not exist, without `SILENT`) | **422** | `{"status": "rolled_back", "count": N, "error": "statement k failed: …; nothing was applied", "results": [{"index": i, "status": "rolled_back"}, …, {"index": k, "status": "error", "error": "…"}, …]}` — nothing was applied; `error` says which statement failed and why, `results` marks every other one `rolled_back`, never `ok` |
| A statement does not parse, or the caller may not write one of its graphs | 400 / 403 | error body; nothing was applied |

A rolled-back batch answers **422 Unprocessable Entity** since 0.6.0 (the
maintainer's decision of 2026-09-16); earlier builds answered 200 with the
same body minus `error`. The HTTP code now says whether the batch landed;
the body still says what went wrong.

## LDES retention — `410 Gone` on a fragment

`PUT /api/datasets/{dataset_id}/ldes` accepts an optional `retention` object
(see [ldes.md](ldes.md#retention)); the response gains `members_pruned` and
`retention`. Once a policy is declared, `GET
/api/datasets/{dataset_id}/ldes/nodes/{n}` can answer **`410 Gone`** for a
frozen fragment whose members were all removed by it — the body names the
node the stream continues at. `404` keeps its meaning (no such node, no
stream). Streams without a policy never answer 410. Full fragments also carry
`<node> ldes:immutable true`. `POST /api/ldes/sync` reports gain
`nodes_gone`, `retention_policy` and `warnings`; existing fields are unchanged.

## LDES sync — an LDES 1.0 consumer

`POST /api/ldes/sync` initialises as LDES 1.0 §3.1 says: `url` must be the
event stream, its root node, a redirect to either, or a page with exactly one
`tree:view`. Anything else (several views, none at all) is a **`502`** whose
body names §3.1; it used to crawl whatever links it found. Redirects are
followed within `OTS_LDES_ALLOWLIST`, `408`/`425`/`429`/`5xx` are retried
with back-off, and any other error status is a `502`. The report gains
`stream`, `root_node`, `polling_interval`, `shapes`, `nodes_not_modified`,
`nodes_skipped_immutable`, `nodes_pruned`, `retries` and
`versions_superseded`; existing fields keep their meaning, except that
`members_skipped_older` no longer counts members on immutable pages the
client did not fetch again (those are in `nodes_skipped_immutable`). See
[ldes.md](ldes.md#syncing-a-stream-into-a-dataset).

## LDES sync schedules — `/api/admin/ldes/syncs/schedule`

`PUT /api/admin/ldes/syncs/schedule?dataset_id=…&url=…` (admin) sets when a
sync job runs on its own, with `{"schedule": "off" | "auto" | "interval",
"interval_secs": n}`: `auto` waits the stream's `ldes:pollingInterval`
between runs, `interval` waits `interval_secs` (60 to 31 622 400), and no job
runs more often than every 60 seconds. It answers the job as the list shows
it; `400` for any other schedule or an interval out of range, `404` when
there is no such job, `409` for a job recorded before jobs kept their target
graph and owner (run it once first). Setting a schedule, to anything, resumes
a paused job and forgets its failures.

`GET /api/admin/ldes/syncs` gains `schedule`, `interval_secs`, `next_run_at`,
`consecutive_failures` and `paused_at`; the existing fields are unchanged,
and every existing job's schedule is `off`. A scheduled run is recorded like
a manual one (`last_run_at`, `last_status`, `last_error`, `last_report`); a
job whose owner may no longer write its dataset is paused, with the reason in
`last_error`. `POST /api/ldes/sync` answers as before; a run of a job that
the scheduler is running waits for that run to end first. See
[ldes.md](ldes.md#scheduled-sync).

## SHACL Compact Syntax — `?dialect`, `?lenient`, `?base`, `?lossy`

`PUT /api/datasets/{dataset_id}/shapes`, `PUT /api/shacl/shape-graphs/{id}/turtle`
(both with `Content-Type: text/shaclc`) and `POST /api/shaclc/parse` parse the
**W3C SHACL Compact Syntax** (the SHACL Community Group report's grammar)
**strictly**: input the grammar does not allow is a `400` whose body names the
line, column and offending token, and nothing is stored. **Changed after 0.7:** a
bare non-XSD IRI after a path is `sh:class` (it was `sh:node`), and the old
dialect's keywords are refused. `dialect=legacy` (deprecated, accepted for one
more release, logged on every use) parses the 0.7 dialect instead, and only
with it does `lenient=true` (or `1`) keep its old meaning of ignoring
unrecognised input; `lenient` without it is a `400`. `POST /api/shaclc/parse`
also takes `base=<iri>`, the initial base IRI.

Every SHACL-C read — `GET /api/datasets/{dataset_id}/shapes?format=shaclc`,
`GET /api/shacl/shape-graphs/{id}/turtle?format=shaclc` (or
`Accept: text/shaclc`) and `POST /api/shaclc/serialize` — is lossless or a
**`422`** `{"error": …, "losses": [{"subject", "predicate", "object",
"reason"}, …]}` listing every triple the compact syntax cannot express (it used
to answer `200` with those constraints silently missing). `lossy=true` returns
the partial document with `200`, an `X-SHACLC-Losses` count header and the
losses named in a leading comment block.

## Browse scope — `dataset_id`, `dataset_ids`, `org_id`, `org_ids`

`GET /api/browse/triples`, `/api/browse/facets` and `/api/browse/resource` take
the same scope parameters:

| Parameter | Scope it contributes |
|---|---|
| `dataset_id` | one dataset's named graphs |
| `dataset_ids` | a comma-separated list of dataset ids |
| `org_id` | every dataset owned by that organisation |
| `org_ids` | a comma-separated list of organisation ids (**new**) |

The four **union**: the request is scoped to the datasets named directly *plus*
every dataset of every organisation named, deduplicated. Earlier builds resolved
them in precedence order instead, so a request carrying both `dataset_ids` and
`org_id` — what the triple browser sends whenever a user picks datasets and an
organisation — silently dropped the organisation, from the rows and from the
"terms in scope" facets alike. Each parameter used on its own behaves exactly as
before.

A scope that resolves to no dataset (an organisation with no datasets, an
unknown id, an empty list) still means "nothing in scope", never "everything";
a request with none of the four parameters is unscoped as before. Access control
is unchanged: every dataset in the union is filtered by the caller's
visibility and graph permissions, whether it was named directly or reached
through an organisation, so widening the scope never widens what a caller can
read. `versions` pins still apply per dataset, however that dataset entered the
scope.

### `graph` and a model version kept in several graphs

`graph` scopes all three endpoints to one named graph and takes precedence over
the dataset and organisation parameters. One graph stands for more than itself:
the **base graph of a model version that lists sub-graphs**. Such a version
keeps its triples in its sub-graphs, and its base graph, the one the registry
names the version by, may hold none. Scoped to that base graph, the three
endpoints read the version's graphs (those the caller may read), so a link to a
model version shows the model. Rows carry the sub-graph they come from in
`graph`. Any other graph, a sub-graph or the base graph of a single-graph
version included, is read as itself.

## Change log — `/api/admin/changes`

Every write records one row per graph it touched — the net delta as
N-Quads when it fits, exact counts otherwise, or an honest `unknown` — with
a dense sequence number in commit order. Capture is **off by default**
(`OTS_CHANGE_CAPTURE_ENABLED=on` turns it on, and a replication leader keeps it on
regardless); with it off, `status` says so and the rows are empty. Admin-only, since rows carry quads from every tenant. See `docs/versioning.md` "Change log" for the row format,
retention and the caps.

| Method | Path | Returns |
|---|---|---|
| `GET` | `/api/admin/changes?after=<seq>&limit=<n>&graph=<iri>` | `{ "epoch", "rows", "next_after", "max_deleted_seq", "max_deleted_ephemeral_seq" }` — rows above `after` in commit order (`limit` 1–5000, default 500); `graph` narrows to one graph plus the store-scoped rows |
| `GET` | `/api/admin/changes/status` | capture on/off, `epoch`, `next_seq`, row counts by state, `oldest_seq` / `newest_seq`, live `cursors`, the caps and retention |
| `PUT` | `/api/admin/changes/cursors/<name>` with `{ "seq": <n> }` | `200` the cursor; `400` for a bad name (1–64 of `[A-Za-z0-9._-]`) or a `seq` beyond the log |
| `DELETE` | `/api/admin/changes/cursors/<name>` | `204`, or `404` |

A cursor is a consumer's bookmark: retention never deletes rows above the
lowest live one, and a cursor idle for `OTS_CURSOR_TTL_DAYS` (30) is dropped.
Every page of rows says how far retention has deleted, for the whole log
whatever `graph` is: `max_deleted_seq` is the highest sequence number it
deleted (`0`: none), and `max_deleted_ephemeral_seq` the highest one among
the rows of version snapshot graphs and restore staging graphs, which go
after a day whatever cursors exist and are not counted in the first. A
reader whose `after` is below either number was not given every write and
has to read the graphs again; a replication follower does.
`GET /api/admin/changes/stats` returns `{ "enabled", "readable", "epoch",
"size_bytes", "rows", "max_deleted_seq", "first_seq_commit", "datasets":
{ <id>: { "rows", "payload_bytes", "materialised_quads", "materialisations",
"checkpoints", "deltas" } }, "unregistered_graphs", "store_scoped_rows",
"pins", "cursors" }`.

A dataset's readers have their own view of the log:

| Method | Path | Returns |
|---|---|---|
| `GET` | `/api/datasets/<id>/changes?since=<seq>&limit=<n>&wait_ms=<ms>` | `{ "dataset_id", "enabled", "epoch", "rows", "next" }` — rows of the dataset's graphs the caller may read (plus store-scoped rows) above `since`, in commit order, without `added`/`removed` (`limit` 1–5000, default 500; `wait_ms` long-polls up to 30 000). `actor_iri` is `null` for a caller outside `OTS_ACTOR_VISIBILITY`'s audience |
| `GET` | `/api/datasets/<id>/changes/<seq>` | the change as `application/rdf-patch` (`H id <urn:ots:change:<epoch>:<seq>>`, `H seq`, `H epoch`, `H dataset`, `H commit`); `401` / `403` for a caller outside `OTS_CHANGE_PATCH_ACCESS`'s audience, `404` when the change is not the dataset's or not readable, `410` when retention removed it, `409` (with `extent`, `added_n`, `removed_n`) when the row carries no quads |
| `GET` | `/api/datasets/<id>/changes/<seq>/inverse` | the patch that undoes it (`H prev` names the forward patch); the same audience |
| `PUT` | `/api/datasets/<id>/changes/cursors/<name>` with `{ "seq": <n> }` | `200` the cursor (`name`, `seq`, `owner`, `expires_at`); `403` for a caller outside `OTS_CHANGE_PATCH_ACCESS`'s audience and for someone else's cursor, `400` for a bad name or `seq`, `409` while capture is off |
| `DELETE` | `/api/datasets/<id>/changes/cursors/<name>` | `204`; `403` unless the owner or an admin; `404` |

Both settings default to `writers` — the accounts that may write the dataset;
see [versioning.md](versioning.md#who-sees-what-of-the-history).

A commit on `GET /api/datasets/<id>/commits` gains `seq_from`, `seq_to`,
`net_added` and `net_removed` when the change log recorded its write. Its
`actor_iri`, `actor_username` and `actor_display_name` are present only for
`OTS_ACTOR_VISIBILITY`'s audience, as are `created_by` on `…/versions`,
`owner` on `…/branches`, `author` on `…/log` entries and the agents in
`…/provenance`.

## Dataset versions — checkpoints and deltas

With change capture on, a version may be a *delta* rather than a copy (see
`docs/versioning.md`, "Delta versions"). The routes are unchanged; additions:

- `POST /api/datasets/<id>/versions` takes an optional `"checkpoint": true`,
  and its `201` body adds `checkpoint_reason` when the version is a
  checkpoint.
- A version record adds `kind` (`checkpoint` | `delta`), `base_version`,
  `patch_range` (`epoch`, `from_seq`, `to_seq`), `anchor` (`epoch`, `seq`),
  `content_hash`, `quad_count`, `change_count`, `chain_broken` and
  `materialised`; each `source_map` entry adds its graph's `content_hash`
  and `quad_count`. A delta's `snapshot_graphs` name the graphs it builds
  into.
- `GET …/versions` and `GET …/versions/<ver>` return that record whole only
  to a caller who may write the dataset. Any other caller gets it without the
  dataset's private graphs: they are left out of `source_map` and
  `snapshot_graphs`, `content_hash` and `quad_count` are the totals of the
  graphs that remain, and `change_count` is absent (see `docs/versioning.md`,
  "What a reader gets of a version record").
- A read of a delta's data (`…/versions/<ver>/data`, a `versions=` pin, a
  dataset service's `?version=`, a saved query) builds it first: `503` with
  `Retry-After` for an anonymous caller until it is built, `503` when the
  build outlasts the write timeout, `507` over
  `OTS_MATERIALISATION_MAX_QUADS`, `410` when its chain is broken.
- `…/diff/<other>` adds `"source": "chain" | "materialised"`.
- `…/restore` adds `"tier": 1 | 2`.
- `DELETE …/versions/<ver>` answers `409` with `dependants` for a checkpoint
  a delta chains from; `…/versions/gc` adds `kept_as_base`.
- `POST …/publish` of a delta answers `409` when the build does not match
  its content hash (the chain is then marked broken).

`POST /api/datasets/<id>/patch` answers with `seq` (the write's last
change-log sequence number) beside its net `added` / `removed`; `H
base-digest` makes it conditional (`412` when the graphs no longer hash to
it); RDF 1.2 triple terms are accepted as objects; anonymous is `401`.
Graph Store `GET` of a graph holding RDF 1.2 triple terms as JSON-LD answers
`406` before any byte is sent.

## Replication — `/api/replication/*` and a follower's `503`

See `docs/operations.md, "Replication"`. Two new routes, no change to existing ones:

| Method | Path | Returns |
|---|---|---|
| `GET` | `/api/replication/status` | This node's `role`, `mode`, `scope`, `leader_url`, `node_id`, `read_only`; on a follower also `epoch`, `applied_seq`, `leader_newest_seq`, `lag_rows`, `last_sync_at`, `last_error`, `applied_rows`, `refetched_graphs`, `resyncs`, `interval_secs`, `healthy`. Public, beside `/livez`. |
| `GET` | `/api/replication/manifest` | The leader's change-log `epoch`, `newest_seq`, `capture_enabled`, every graph (`graphs`, `null` for the default graph), `datasets` (`id`, `graphs`) and `identity_version` (SQLite's change counter of the identity database; `null` for an in-memory one). Admin only (`401` / `403`). |
| `POST` | `/api/replication/raft/vote`, `/append`, `/snapshot` | The Raft transport between cluster members (JSON, `X-Cluster-Secret`). Not user routes, and not in the OpenAPI document: `404` off a cluster, `401` without the secret, `503` while the member starts. |
| `GET` | `/api/replication/identity` | The identity database, whole, as a consistent SQLite snapshot (`application/vnd.sqlite3`). Admin only (`401` / `403`). |

`GET /api/admin/changes` takes `wait_ms` (at most 30000): when no row is
above `after`, the request is held until one lands or the wait runs out,
then answered — the long-poll a hot follower uses. On a leader with
synchronous followers (`OTS_REPLICATION_SYNC_FOLLOWERS`), the write routes —
SPARQL Update, `/sparql/batch`, Graph Store `PUT`/`POST`/`DELETE` — add
the response header `X-Replication-Ack: sync` while the required followers
keep up and `X-Replication-Ack: degraded` while a success means "durable on
the leader only"; status codes are unchanged.

On a node started with `OTS_REPLICATION_ROLE=follower`, every write —
SPARQL Update, Graph Store `PUT`/`POST`/`DELETE`, imports, data writes made
by the registry — answers `503 Service Unavailable` with the body
`read-only replica: writes go to the leader at <url>`. Reads are unchanged.
A node without the role behaves exactly as before.
