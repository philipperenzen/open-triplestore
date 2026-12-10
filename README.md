<p align="center">
  <img src="docs/assets/logo.svg" alt="Open Triplestore" width="120" height="120">
</p>

<h1 align="center">Open Triplestore</h1>

<p align="center">
  A fast, <strong>source-available</strong> RDF triplestore — SPARQL&nbsp;1.1&nbsp;&amp;&nbsp;1.2 (RDF&nbsp;1.2), GeoSPARQL, OWL&nbsp;2, SHACL, LDP, DCAT&nbsp;&amp;&nbsp;full-text search, with a polished web UI.<br>
  Built in Rust on <a href="https://github.com/oxigraph/oxigraph">Oxigraph</a> with an <a href="https://github.com/tokio-rs/axum">Axum</a> HTTP layer.
</p>

<p align="center">
  <a href="https://github.com/philipperenzen/open-triplestore/actions/workflows/ci.yml"><img src="https://github.com/philipperenzen/open-triplestore/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0%20%2B%20Commons%20Clause-blue" alt="License"></a>
  <img src="https://img.shields.io/badge/rust-1.94.1%2B-orange" alt="Rust 1.94.1+">
  <img src="https://img.shields.io/badge/SPARQL-1.1%20%2F%201.2-8A2BE2" alt="SPARQL 1.1 / 1.2">
  <img src="https://img.shields.io/badge/GeoSPARQL-1.1-2F7A8C" alt="GeoSPARQL 1.1">
  <a href="CONTRIBUTING.md"><img src="https://img.shields.io/badge/PRs-welcome-brightgreen" alt="PRs welcome"></a>
  <a href="https://github.com/philipperenzen/open-triplestore/stargazers"><img src="https://img.shields.io/github/stars/philipperenzen/open-triplestore?style=social" alt="Stars"></a>
</p>

<p align="center">
  <a href="#quick-start"><b>Quick Start</b></a> ·
  <a href="#highlights">Features</a> ·
  <a href="#demo">Demo</a> ·
  <a href="#web-ui">Web UI</a> ·
  <a href="docs/">Docs</a> ·
  <a href="CONTRIBUTING.md">Contributing</a> ·
  <a href="#license">License</a>
</p>

---

> **Status:** current release **`0.8.1`** — source-available: free to use, self-host, and modify; **not for sale or paid hosting** (see [License](#license)).

**Open Triplestore** is a modern, high-performance RDF triple store with **SPARQL 1.1** and **LDP 1.0** support, **SPARQL 1.2 / RDF 1.2**, **GeoSPARQL 1.0 and 1.1** (1.1 without the optional DGGS class; the project's own grades, not OGC-certified), **SHACL Core**, **ShEx 2.1** and **OWL 2** reasoning (RL, EL and QL natively; DL with the bundled OWL API + HermiT reasoner sidecar) — grades and known gaps per standard in [docs/standards.md](docs/standards.md) — built in Rust on top of [Oxigraph](https://github.com/oxigraph/oxigraph) with an [Axum](https://github.com/tokio-rs/axum) HTTP layer, JWT/API-key auth, and a full-featured Svelte web UI.

How it performs against Oxigraph, Apache Jena Fuseki, QLever, Virtuoso and RDF4J — same machine, same container limits, same data and queries, including where it is slower — is measured in [docs/performance-comparison.md](docs/performance-comparison.md).

## Demo

The web UI is **served by the binary itself** at `http://localhost:7878/` — there's no separate frontend to deploy. At a glance:

<!-- 🎬 To embed a screencast: record a short walkthrough of the running app and save it to
     docs/assets/demo.gif, then replace this comment with:
       ![Open Triplestore web UI](docs/assets/demo.gif)
     Run locally with only the bundled (neutral) sample data:
       # macOS / Linux / WSL:
       OTS_JWT_SECRET=$(openssl rand -hex 32) \
         cargo run --release -- --port 7878 --data-dir ./demo-data --load examples/standards-demo.ttl
       # Windows PowerShell:
       $env:OTS_JWT_SECRET = -join ((1..32) | ForEach-Object { '{0:x2}' -f (Get-Random -Maximum 256) })
       cargo run --release -- --port 7878 --data-dir .\demo-data --load examples\standards-demo.ttl
     then open http://localhost:7878/ and register the first user (it becomes super_admin). -->

| Surface | What it does |
|---|---|
| 🏠 **Overview** | Live triple & named-graph counts, suggested next steps, and quick links into every workflow |
| ⌨️ **SPARQL workspace** | CodeMirror editor (`Ctrl+Enter` to run), Table / JSON / Graph result views, query history, CSV & JSON export, optional NL→SPARQL |
| 🕸️ **Explore & visualize** | Facet triples by subject / predicate / object / graph, then expand resources visually to walk a graph's neighbourhood |
| 📚 **Datasets · Models** | DCAT metadata, per-dataset SHACL, a unified registry for models & vocabularies (classes, properties, SKOS concept schemes), and version diffs |
| ✅ **Validate** | SHACL (Core + Advanced) and ShEx, with per-dataset reports and severity filters |
| 🔐 **Admin** | Users, roles, and graph-level ACLs |

> The bundled sample catalogue (`examples/standards-demo.ttl`) is generic, neutral data — load it to explore the UI exactly as described.

## Highlights

| Feature | Detail |
|---|---|
| **SPARQL 1.1** | SELECT, CONSTRUCT, ASK, DESCRIBE, UPDATE (INSERT/DELETE) |
| **SPARQL 1.2** | Triple terms `<<( )>>`, reifiers and `{\| \|}` annotations (RDF 1.2 model), the triple-term and base-direction functions, `VERSION`; plus Oxigraph's `LATERAL` and `ADJUST` extensions, which are not part of SPARQL 1.2 ([docs](docs/sparql-12.md)) |
| **SPARQL federation** | `SERVICE` is off by default (SSRF mitigation) and enabled per endpoint with `OTS_SERVICE_ALLOWLIST`; calls are timed out, size- and row-capped (a result over a cap fails the call rather than being truncated), a query's calls share endpoint, request and deadline limits, `SERVICE ?var` takes its endpoint from the data, and the service description advertises federation only when an allowlist exists |
| **GeoSPARQL 1.1** | Simple Features, Egenhofer and RCC8 relations, DE-9IM `relate`, distance/area/buffer and the constructive functions, the geodesic metric family (metres on the WGS84 ellipsoid), the `aggUnion` aggregate, WKT, GML (documented profile), GeoJSON and KML literals (`asWKT`, `asGML`, `asGeoJSON`, `asKML`), CRS transform for the built-in CRS set, the RDFS Entailment and Query Rewrite extensions. every GeoSPARQL 1.1 query function and all six spatial aggregates. GeoSPARQL 1.0 graded Full; 1.1 Full for every conformance class but the optional DGGS class ([grades & gaps](docs/standards.md#known-limitations--conformance-findings)) |
| **OWL 2 EL** | Native EL++ saturation engine for the whole profile: classification, realization and the property closure, with nominals, `hasSelf`, keys, equality and the EL datatypes; axioms outside the profile are reported ([docs](docs/owl2-el.md)) |
| **OWL 2 DL** | Backend chosen with `OTS_DL_BACKEND`: `sidecar` (the bundled OWL API + HermiT reasoner, `docker compose --profile reasoner`, checked in CI against the W3C OWL 2 DL test cases), `konclude`, or `native` RL + DL-syntax rules, sound but incomplete; OWL 2 DL profile check; `POST /api/reasoning/check` for consistency, entailment, satisfiability; background runs ([docs](docs/owl2-dl.md)) |
| **Federated access control** | Signed identity assertions between instances (`SERVICE`, LDES sync); verified against the peer's JWKS, authorised locally ([docs](docs/federation.md)) |
| **Linked-document containers** | Import and export packaged containers of documents, RDF payloads and link graphs — ISO 21597-1 ICDD as the first profile ([docs](docs/containers.md)) |
| **Time-evolving properties** | OPM property states with validity, reliability (incl. required), documentation, attribution and `opm:Deleted` deletion with restore; `opm:Calculation` with derived states on POST/PUT; current value stays a plain triple; history, as-of, per-item/per-property listings and snapshots; canonical OPM export/import and the OPM profile shapes ([docs](docs/datasets.md#time-evolving-properties-opm-profile)) |
| **Spec → SHACL importers** | Generic constraint-specification importer interface; buildingSMART IDS 1.0 → SHACL shapes in SHACL Studio over the IFC lift's IDS projection, with IDS XSD and audit checks and lossless export back to IDS ([docs](docs/shacl.md#importing-constraint-specifications-ids)) |
| **LDES** | Publish any dataset as a Linked Data Event Stream (TREE-fragmented version objects, tombstones) and sync a remote stream into a dataset incrementally ([docs](docs/ldes.md)) |
| **LDP 1.0** | Basic, Direct, Indirect Containers; NonRDFSource; PATCH with SPARQL Update; Prefer header; per-resource access control with Web Access Control (`.acl`) ([docs](docs/ldp.md)) |
| **RBAC auth** | `super_admin` › `admin` › `user` role hierarchy; JWT access + refresh tokens; long-lived API keys |
| **Dataset privacy** | Datasets default to `private`; public datasets are queryable without auth |
| **SHACL validation** | Validate data on read or write; SHACL-AF rule inference; shapes stored per dataset |
| **SHACL on write** | Automatic SHACL validation on every Graph Store PUT/POST — returns 422 with full report on violation |
| **SHACL Compact Syntax** | Parse and serialize shapes in the W3C [SHACL Compact Syntax](https://w3c.github.io/shacl/shacl-compact-syntax/) (CG report grammar, its test cases vendored and passing) via `Content-Type`/`Accept: text/shaclc`; serialization is lossless or a `422` listing what the syntax cannot carry |
| **DCAT catalog** | W3C DCAT 3 catalog at `/.well-known/void` — per-dataset distributions, versions, data services, VoID statistics, PROV-O provenance; optional DCAT-AP 3 / DCAT-AP-NL 3 profiles ([grades & gaps](docs/standards.md)) |
| **RML mapping** | [RML-Core / RML-IO](https://w3id.org/rml/core/spec), legacy RML and R2RML — CSV (with CSVW dialects), JSON and JSON Lines (RFC 9535 JSONPath), XML (XPath), compressed or not, and SQL datasources → RDF, with joins across sources |
| **OpenAPI docs** | Interactive Swagger UI at `/api-docs/` with JWT Bearer auth; machine-readable spec at `/api-docs/openapi.json` |
| **AI assistant** *(optional)* | Natural-language → SPARQL, a grounded knowledge-graph chat, and a SHACL drafting assistant — run the **bundled local model** (`docker compose --profile llm up`, GPU-accelerated on NVIDIA) or **bring your own** OpenAI-compatible API (OpenAI, vLLM, Azure, …) via `OTS_LLM_GATEWAY_URL`; off by default, hidden until reachable ([docs](docs/api-services.md), [chat](docs/spark.md)) |
| **Vocabulary search** | Internal [LOV](https://lov.linkeddata.es/) mirror: a catalogue of ~900 vocabularies, each with its licence status (the licence the vocabulary declares or, where it names none, its publisher's published terms); term search and one-click offline install into the registry for those whose licence lets the image ship them (install also works for the others from a dump you supply, privately); CLARIAH-style vocabulary recommender ([docs](docs/vocabulary-search.md)) |
| **Prefix service** | Internal prefix.cc replacement: ~3,700 bundled prefix↔namespace mappings + platform vocabularies, powering SPARQL auto-prefixing and a public lookup API — no third-party calls |
| **Multiple RDF formats** | Turtle, N-Triples, N-Quads, TriG, RDF/XML |
| **Storage backends** | In-memory (fast) and persistent RocksDB |
| **In-memory query accelerator** | Over a persistent store, an in-RAM mirror answers most reads: subject shards for aggregates, an O(1) count index, and a columnar copy with its own evaluator for joins and lookups. Every query is routed to the cheapest exit that gives the engine's exact answer, and anything else goes to the engine ([docs](docs/performance.md#4-the-columnar-copy-opengraphcolumnar)) |
| **Change log** | Every write recorded per graph in commit order, with sequence numbers a consumer can tail and bookmark. Off by default — a `WHERE` update pays ×2.5–4 for its before/after diff — and on whenever there is a consumer ([docs](docs/versioning.md#change-log)) |
| **Replication & failover** | A leader ships its change log to cold, warm or hot followers: read-only replicas that catch up hourly, every minute, or within a round trip. Synchronous acknowledgement and Raft consensus are opt-in; failover is by epoch. Two-container example in [`docker-compose.replication.yml`](docker-compose.replication.yml) ([docs](docs/operations.md#replication)) |
| **Workload telemetry** | Which exit answered each query (exact counts), sampled latencies for analytical and other queries, validation and write-gap histograms — `GET /api/admin/telemetry`, and the **Node status** page in the web UI ([docs](docs/performance.md#telemetry)) |
| **HTTP protocols** | SPARQL Protocol + Graph Store HTTP Protocol (RFC 7230) + LDP 1.0 |
| **Docker-ready** | Multi-stage image; non-root runtime; health-check built-in |

---

## Quick Start

> [!NOTE]
> **Runs on Windows, macOS, and Linux.** Docker is the easiest path on every OS and
> the commands are identical. The shell snippets below use bash/`curl` syntax; on
> **Windows PowerShell** call **`curl.exe`** (plain `curl` is an alias for
> `Invoke-WebRequest`, which takes different flags) and either keep each command on
> one line or use a backtick `` ` `` for line continuation instead of `\`. The
> examples run verbatim in **WSL**, **Git Bash**, and `cmd.exe`. Native (non-Docker)
> builds on Windows need extra setup — see the **[Windows guide](docs/windows.md)**;
> WSL2 is the smoothest route.

### Docker (recommended)

Docker Desktop runs the same Linux image on every OS, so this is the simplest way to
get a fully-featured instance on Windows, macOS, or Linux.

**1. Create `.env` with secrets.** Compose ships no insecure defaults and refuses to
start until these are set (Option A only — the standalone container auto-generates a
secret):

```bash
# macOS · Linux · WSL · Git Bash
cp .env.example .env
printf 'OTS_JWT_SECRET=%s\n'        "$(openssl rand -hex 32)" >> .env
printf 'S3_GATEWAY_ACCESS_KEY=%s\n' "$(openssl rand -hex 8)"  >> .env
printf 'S3_GATEWAY_SECRET_KEY=%s\n' "$(openssl rand -hex 24)" >> .env
```

```powershell
# Windows PowerShell — no OpenSSL required
Copy-Item .env.example .env
function New-Secret([int]$n) { -join ((1..$n) | ForEach-Object { '{0:x2}' -f (Get-Random -Maximum 256) }) }
Add-Content .env "OTS_JWT_SECRET=$(New-Secret 32)"
Add-Content .env "S3_GATEWAY_ACCESS_KEY=$(New-Secret 8)"
Add-Content .env "S3_GATEWAY_SECRET_KEY=$(New-Secret 24)"
```

**2. Start the stack:**

```bash
# Option A: docker compose — full stack incl. the S3 asset store (Versity S3 Gateway); reads .env
docker compose up -d

# Option B: standalone container — no S3 store (assets on /data); JWT secret auto-generates in /data
docker build -t open-triplestore .
docker run -p 7878:7878 -v triplestore_data:/data open-triplestore
```

**Optional — AI features (local LLM).** The AI assistant (natural-language → SPARQL, grounded knowledge-graph chat, SHACL drafting) needs an OpenAI-compatible model endpoint. Run the bundled [Ollama](https://ollama.com) service — it auto-pulls `qwen2.5:7b` on first start:

```bash
docker compose --profile llm up -d                                                   # CPU
docker compose -f docker-compose.yml -f docker-compose.gpu.yml --profile llm up -d   # NVIDIA GPU
```

The first start downloads the model (~5 GB); AI features turn on once it is ready (check `GET /api/llm/health`). Prefer a hosted model? Skip the `llm` profile and point `OTS_LLM_GATEWAY_URL` (+ `OTS_LLM_API_KEY`) at your endpoint, with `OTS_LLM_MODEL` for the model name. The NVIDIA GPU path needs the [NVIDIA Container Toolkit](https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/latest/install-guide.html).

On an NVIDIA GPU the bundled [vLLM](https://docs.vllm.ai) profile serves faster under load — its automatic prefix caching reuses the chat's shared system prompt across turns and users for near-instant first tokens:

```bash
docker compose --profile llm-vllm up -d   # then set in .env:
# OTS_LLM_GATEWAY_URL=http://vllm:8000
# OTS_LLM_MODEL=Qwen/Qwen2.5-7B-Instruct-AWQ
```

**Optional — outbound email.** Account mail (verification links, password resets) is written to the server log until SMTP is configured. The stack bundles a send-only Postfix relay; enable it and point the store at it in `.env`:

```bash
docker compose --profile mail up -d   # or COMPOSE_PROFILES=mail in .env, plus:
# OTS_SMTP_HOST=mail
# OTS_SMTP_TLS=none
# OTS_SMTP_FROM=Open Triplestore <no-reply@example.org>
# MAIL_SENDER_DOMAINS=example.org
# OTS_BASE_URL=https://your-public-origin
```

Delivering straight to recipient MXes needs a host with outbound port 25 and proper DNS (rDNS + SPF); from anywhere else set `MAIL_RELAYHOST` to a smarthost you already have (workspace or transactional provider). Any external SMTP service also works directly, without the profile — see [.env.example](.env.example) and [docs/auth.md](docs/auth.md).

**Optional — a read replica.** [`docker-compose.replication.yml`](docker-compose.replication.yml) is a separate two-container stack: a leader and a hot follower that tails the leader's change log and answers reads a round trip behind. It comes up in two steps because the follower authenticates with an API token minted on the leader:

```bash
docker compose -f docker-compose.replication.yml up -d leader     # then mint a token, add it to .env, and
docker compose -f docker-compose.replication.yml up -d follower   # → curl localhost:7879/api/replication/status
```

The walkthrough — including a write on the leader showing up on the follower — is in [docs/operations.md](docs/operations.md#try-it-a-leader-and-a-hot-follower-with-docker-compose).

### Native (requires Rust 1.94.1+)

System libraries are needed on every OS: **GEOS** 3.11 or later (GeoSPARQL) always, plus
**libxml2**, **libxmlsec1**, pkg-config and libclang only for the `saml` feature (SAML 2.0 sign-in; in the
Docker image, not in `full`; see docs/build-features.md). On Debian/Ubuntu:
`apt-get install libgeos-dev` (for `saml` also `libxml2-dev libxmlsec1-dev pkg-config libclang-dev`); on macOS:
`brew install geos` (for `saml` also `libxml2 libxmlsec1`; see the libxml2 note in docs/development.md).

```bash
# macOS · Linux · WSL
# The default feature set is `full` — every capability in the Highlights table
# above. `cargo build --release --no-default-features` gives the minimal core
# (SPARQL 1.1 + GeoSPARQL 2D) if you want a smaller binary.
cargo build --release
./target/release/open-triplestore --port 7878 --data-dir ./data
```

```powershell
# Windows PowerShell — note the .exe suffix and back-slashes
.\target\release\open-triplestore.exe --port 7878 --data-dir .\data
```

> [!IMPORTANT]
> A **native Windows** build has to provide GEOS (and, for `--features saml`,
> libxmlsec1) to the MSVC toolchain, which is fiddly. Prefer **Docker** (above) or
> build inside **WSL2** using the Linux instructions. Full step-by-step setup —
> including an experimental native MSVC build via vcpkg — is in the
> **[Windows guide](docs/windows.md)**.

```
Options (each setting flag also reads its environment variable):
  -d, --data-dir  <PATH>      Storage directory         [default: ./data]   [env: OTS_DATA_DIR]
  -p, --port      <PORT>      HTTP port                 [default: 7878]     [env: OTS_PORT]
  -b, --bind      <ADDR>      Bind address              [default: 0.0.0.0]  [env: OTS_BIND]
      --load      <FILE>      Load RDF file on startup
      --log-level <LEVEL>     Log level                 [default: info]
      --serve-frontend <BOOL> Serve the bundled web UI  [default: true]     [env: OTS_FRONTEND_ENABLED]
      --access-token-expiry-secs  <N>  JWT access token TTL  [default: 1800]  [env: OTS_ACCESS_TOKEN_EXPIRY_SECS]
      --refresh-token-expiry-days <N>  Refresh token TTL     [default: 30]    [env: OTS_REFRESH_TOKEN_EXPIRY_DAYS]
      --promote-super-admin <USERNAME>   Promote user and exit
```

Every setting is an `OTS_…` environment variable, validated at startup; see
[docs/administration.md](docs/administration.md#environment-variables).

### Verify

```bash
curl http://localhost:7878/health
# {"status":"ok","version":"0.8.1","capabilities":[...],"services":{"triplestore":{...},"database":{...},"object_storage":{...},"backup":{...}}}
```

> On **Windows PowerShell**, run `curl.exe http://localhost:7878/health` — the bare
> `curl` alias resolves to `Invoke-WebRequest` and won't behave like the examples.
> (`cmd.exe`, Git Bash, and WSL all accept plain `curl`.)

---

## Authentication & First Login

Open Triplestore has no pre-seeded credentials. **The first account registered automatically becomes `super_admin`.**

### Creating the initial super admin

1. Navigate to `http://localhost:7878/` and click **Register**
2. Fill in username, email, and password (min 8 characters)
3. Submit — this account is instantly granted `super_admin` role
4. All subsequent registrations default to `user` role — unless public registration is closed (`OTS_REGISTRATION_ENABLED=false`, the default under `OTS_ENV=production`), in which case only the first account can register (plus guests, while guest self-registration is switched on)

Alternatively, if you need to promote an existing user (e.g. after a restore):

```bash
# macOS / Linux / WSL
./target/release/open-triplestore --promote-super-admin <username>
# Windows PowerShell: .\target\release\open-triplestore.exe --promote-super-admin <username>
# Prints "Promoted user '<username>' to super_admin" and exits
```

### Role hierarchy

| Role | Capabilities |
|---|---|
| `super_admin` | Full access — can manage all users including other admins, set any role |
| `admin` | Can manage users with `user` role; cannot touch `super_admin` accounts |
| `user` | Can access their own datasets and public resources |
| `guest` | Self-registered while guest registration is on; read-only unless `OTS_GUEST_CAPABILITIES` grants more (see [docs/auth.md](docs/auth.md)) |

### Tokens

| Token type | Format | TTL | Use |
|---|---|---|---|
| Access token | JWT | 30 min (configurable) | `Authorization: Bearer <jwt>` |
| Refresh token | JWT (DB-tracked) | 30 days (configurable) | `POST /api/auth/refresh` |
| API key | `ots_<random>` | Configurable or permanent | `Authorization: Bearer ots_…` |

API keys are generated in **Settings → API Tokens** in the web UI, or via `POST /api/auth/tokens`. The full key is shown **only once** on creation; only its SHA-256 hash is stored.

---

## Web UI

A full-featured browser interface is bundled with the server at `http://localhost:7878/`.

### Pages

| Route | Description |
|---|---|
| `/` | Dashboard — triple/graph/dataset counts, recent triples, quick-action grid |
| `/sparql` | SPARQL editor — CodeMirror 6, Ctrl+Enter to execute, result tabs (Table / Raw JSON / Graph), query history, CSV/JSON export; optional natural-language → SPARQL when an LLM is configured |
| `/chat` | **Ask AI** *(optional)* — grounded natural-language chat over your knowledge graph that generates and runs read-scoped SPARQL; available when an LLM is configured |
| `/browse` | Triple browser with subject/predicate/object/graph filters and pagination |
| `/graphs` | Named graph dashboard — per-graph triple counts, browse/visualize/export/delete actions |
| `/graph-viz` | Interactive graph visualizer — enter a URI, double-click nodes to expand, multiple layout algorithms |
| `/resource` | Resource detail — outgoing properties, incoming references, type badges, mini neighbourhood graph |
| `/import` | 4-step data import wizard — drag-and-drop RDF files, paste SPARQL Update, optional SHACL pre-validation, RML mapping upload |
| `/shacl/shapes` | SHACL shapes editor — Turtle/SHACLC syntax, per-dataset shape browser, save and SHACL-AF inference |
| `/validation` | Validation dashboard — per-dataset validate buttons, severity filter chips, CSV/JSON export |
| `/datasets` | Dataset management — SHACL-on-write toggle, DCAT metadata, RML mappings (requires auth) |
| `/organisations` | Organisation management (requires auth) |
| `/settings` | Profile, password change, API token management (requires auth) |
| `/admin/users` | User management — create, edit role/status, reset password, deactivate (requires admin+) |
| `/admin/operations` | Node status — replication role, lag and last catch-up; which exit answered each query and how fast; SHACL validations; write gaps; the change log with its cursors (requires admin+) |

### Development

```bash
cd frontend
npm install
npm run dev       # starts on http://localhost:5173 (proxied to :7878)
npm run build     # production build → frontend/dist/
```

Pair this with `make watch` for a hot-reloading backend (see the
[fast dev loop](#fast-dev-loop) and [docs/development.md](docs/development.md)).

#### Service discovery (optional)

Cross-app discovery is **off by default** — the web UI talks to its own backend directly, so you
need nothing else to run it. Turn it on to resolve sibling apps (and self-register the backend)
through a service registry. It is an explicit opt-in via `OTS_DISCOVERY_ENABLED`:

```bash
OTS_DISCOVERY_ENABLED=1 npm run dev               # frontend: mount the /registry proxy (dev server)
OTS_DISCOVERY_ENABLED=true docker compose up -d   # backend: self-register (or set OTS_DISCOVERY_ENABLED in .env)
```

When enabled, point `OTS_REGISTRY_URL` at your registry (default `http://localhost:8500`). When off,
the dev server makes no registry calls — so a registry that isn't running can't print
`[vite] http proxy error: /resolve` / `/events`.

---

## SPARQL Endpoint

### Query — `GET /sparql`

```bash
curl 'http://localhost:7878/sparql?query=SELECT+*+WHERE+{+?s+?p+?o+}+LIMIT+10'
curl -H 'Accept: application/sparql-results+json' \
     'http://localhost:7878/sparql?query=SELECT+*+WHERE+{+?s+?p+?o+}'
```

### Query / Update — `POST /sparql`

```bash
# Query
curl -X POST http://localhost:7878/sparql \
     -H 'Content-Type: application/sparql-query' \
     -d 'SELECT ?name WHERE { ?s <http://xmlns.com/foaf/0.1/name> ?name }'

# Update (requires write scope)
curl -X POST http://localhost:7878/sparql \
     -H 'Content-Type: application/sparql-update' \
     -H 'Authorization: Bearer ots_your_api_key' \
     -d 'INSERT DATA { <http://example.org/alice> <http://xmlns.com/foaf/0.1/name> "Alice" . }'
```

### Result formats

| Query type | `Accept` header | Format |
|---|---|---|
| SELECT / ASK | `application/sparql-results+json` *(default)* | SPARQL JSON |
| SELECT / ASK | `application/sparql-results+xml` | SPARQL XML |
| SELECT / ASK | `text/csv` | CSV |
| SELECT / ASK | `text/tab-separated-values` | TSV |
| CONSTRUCT / DESCRIBE | `text/turtle` *(default)* | Turtle |
| CONSTRUCT / DESCRIBE | `application/n-triples` | N-Triples |
| CONSTRUCT / DESCRIBE | `application/rdf+xml` | RDF/XML |

---

## Graph Store HTTP Protocol

```bash
# Load Turtle into a named graph
curl -X PUT 'http://localhost:7878/store?graph=http://example.org/g1' \
     -H 'Content-Type: text/turtle' \
     -H 'Authorization: Bearer ots_your_api_key' \
     -d '@prefix ex: <http://example.org/> . ex:a ex:b ex:c .'

# Read a named graph
curl 'http://localhost:7878/store?graph=http://example.org/g1'

# Merge into the default graph
curl -X POST 'http://localhost:7878/store?default' \
     -H 'Content-Type: text/turtle' \
     -d '<http://example.org/s> <http://example.org/p> "o" .'

# Delete a named graph
curl -X DELETE 'http://localhost:7878/store?graph=http://example.org/g1' \
     -H 'Authorization: Bearer ots_your_api_key'
```

---

## Auth API

### Login / Register

```bash
# Register (first user → super_admin, all others → user)
curl -X POST http://localhost:7878/api/auth/register \
     -H 'Content-Type: application/json' \
     -d '{"username":"alice","email":"alice@example.com","password":"s3cr3tpass"}'
# → {"access_token":"<jwt>","refresh_token":"<jwt>","expires_in":1800,"user":{...}}

# Login
curl -X POST http://localhost:7878/api/auth/login \
     -H 'Content-Type: application/json' \
     -d '{"username":"alice","password":"s3cr3tpass"}'
```

### Token refresh

```bash
curl -X POST http://localhost:7878/api/auth/refresh \
     -H 'Content-Type: application/json' \
     -d '{"refresh_token":"<jwt>"}'
# → new access_token + refresh_token (old refresh token is revoked)
```

### API keys

```bash
# Create (requires auth)
curl -X POST http://localhost:7878/api/auth/tokens \
     -H 'Authorization: Bearer <access_token>' \
     -H 'Content-Type: application/json' \
     -d '{"name":"my-script","scopes":["read","write"]}'
# → {"id":"...","token":"ots_abc123...","prefix":"ots_abc1","..."}
# Full token shown ONCE — store it securely

# List tokens
curl http://localhost:7878/api/auth/tokens \
     -H 'Authorization: Bearer <access_token>'

# Revoke
curl -X DELETE http://localhost:7878/api/auth/tokens/<token_id> \
     -H 'Authorization: Bearer <access_token>'
```

### Admin user management

```bash
# List users (admin+)
curl 'http://localhost:7878/api/admin/users?page=1&limit=20&search=alice' \
     -H 'Authorization: Bearer <admin_access_token>'

# Create user (admin+)
curl -X POST http://localhost:7878/api/admin/users \
     -H 'Authorization: Bearer <admin_access_token>' \
     -H 'Content-Type: application/json' \
     -d '{"username":"bob","email":"bob@example.com","password":"s3cr3tpass","role":"user"}'

# Update user (admin+)
curl -X PUT http://localhost:7878/api/admin/users/<user_id> \
     -H 'Authorization: Bearer <admin_access_token>' \
     -H 'Content-Type: application/json' \
     -d '{"email":"new@example.com","role":"admin","is_active":true}'

# Reset password (admin+)
curl -X POST http://localhost:7878/api/admin/users/<user_id>/reset-password \
     -H 'Authorization: Bearer <admin_access_token>' \
     -H 'Content-Type: application/json' \
     -d '{"new_password":"newpass123"}'

# Deactivate user (admin+) — revokes all tokens
curl -X DELETE http://localhost:7878/api/admin/users/<user_id> \
     -H 'Authorization: Bearer <admin_access_token>'
```

---

## Automatic Prefix Resolution

Write SPARQL without declaring prefixes — they resolve against the built-in
prefix service (a bundled snapshot of the prefix.cc registry + the LOV
catalog, ~3,700 mappings, plus every vocabulary registered on the instance):

```sparql
SELECT ?name ?knows WHERE {
  ?person foaf:name ?name ;
          foaf:knows ?knows .
}
```

No network is involved; set `OTS_PREFIX_CC_FALLBACK_ENABLED=true` to additionally consult
the live prefix.cc for labels the local tiers don't know (cached in
`{data-dir}/prefix_cache.json`). Lookup API: `GET /api/prefixes?q=…`,
`/api/prefixes/{label}`, `/api/prefixes/reverse?uri=…` — see
[docs/vocabulary-search.md](docs/vocabulary-search.md).

Provenance of the bundled mappings: prefix.cc publishes no licence for its
data. The pairs are facts, and its operator has said the data is considered
public domain (CC0) in [cygri/prefix.cc#13](https://github.com/cygri/prefix.cc/issues/13),
without publishing a licence or dedication; the snapshot records exactly that
and credits prefix.cc. The LOV mappings are CC BY 4.0 and credited as such.
Both statements are in the snapshot's `sources` block
(`src/prefixes/data/prefixes-snapshot.json`) and in [`NOTICE`](NOTICE); the
Turtle and SPARQL bulk exports open with its credit lines, and the CSV export
names each row's source.

---

## GeoSPARQL 1.1

Topological relations (Simple Features, Egenhofer, RCC8) and `geof:relate` with
DE-9IM patterns; distance, area, buffer and the other constructive functions;
WKT, GML (a [documented profile](docs/geosparql.md#supported-gml-profile)), GeoJSON
and KML geometry literals, with `geof:asWKT`, `asGML`, `asGeoJSON` and `asKML` —
all via GEOS. A geometry result is in its first operand's serialisation and CRS.
The metric family (`geof:metricDistance`, `metricLength`, `metricPerimeter`,
`metricArea`, `metricBuffer`) measures in metres on the WGS84 ellipsoid whatever
the CRS, and `geof:distance`/`geof:buffer` with a metre unit on a geographic CRS
are geodesic too. `geof:transform` converts between the built-in CRSs (RD New,
CRS84, EPSG:4326 in authority axis order, Web Mercator), and binary predicates
harmonise their operands' CRSs — a GML literal's `srsName` counts like a WKT
prefix. `geof:aggUnion` is a real SPARQL aggregate —
the union of a group's geometries, with or without `GROUP BY`. A triple pattern
such as `?park geo:sfWithin ex:city` also matches where the geometries imply the
relation (the Query Rewrite Extension, on by default), and RDFS entailment over a
dataset with GeoSPARQL data reasons over the GeoSPARQL ontology and the Simple
Features and GML geometry hierarchies.

Every GeoSPARQL 1.1 query function (geometry properties, `centroid`,
`boundingCircle`, `concaveHull`, `length`, `perimeter`, `geometryN`, `minX` … `maxZ`)
and all six spatial aggregates are implemented. GeoSPARQL 1.0 is graded Full, and 1.1
Full for every conformance class but the optional DGGS class — DGGS literals are not
implemented. These are the project's own grades against a
[requirement matrix](docs/conformance/geosparql.md#3-requirement-matrix), not an OGC
certification; see [docs/standards.md](docs/standards.md).

```sparql
PREFIX geo:  <http://www.opengis.net/ont/geosparql#>
PREFIX geof: <http://www.opengis.net/def/function/geosparql/>

SELECT ?feature WHERE {
  ?feature geo:hasGeometry/geo:asWKT ?wkt .
  FILTER(geof:sfWithin(?wkt, "POLYGON((0 0,10 0,10 10,0 10,0 0))"^^geo:wktLiteral))
}
```

| Family | Functions |
|---|---|
| Simple Features | `sfContains` `sfCrosses` `sfDisjoint` `sfEquals` `sfIntersects` `sfOverlaps` `sfTouches` `sfWithin` |
| Egenhofer | `ehContains` `ehCoveredBy` `ehCovers` `ehDisjoint` `ehEquals` `ehInside` `ehMeet` `ehOverlap` |
| RCC8 | `rcc8dc` `rcc8ec` `rcc8po` `rcc8tppi` `rcc8tpp` `rcc8ntpp` `rcc8ntppi` `rcc8eq` |
| Constructive | `boundary` `buffer` `convexHull` `difference` `envelope` `intersection` `symDifference` `union` `transform` |
| Measures | `distance` `area` `getSRID` `metricDistance` `metricLength` `metricPerimeter` `metricArea` `metricBuffer` |
| Serialisation | `asWKT` `asGML` `asGeoJSON` `asKML` |
| Geometry properties | `dimension` `coordinateDimension` `spatialDimension` `is3D` `isMeasured` `isEmpty` `isSimple` `geometryType` `numGeometries` `geometryN` |
| Other non-topological | `centroid` `boundingCircle` `concaveHull` `length` `perimeter` `minX` `maxX` `minY` `maxY` `minZ` `maxZ` |
| Aggregates | `aggUnion` `aggBoundingBox` `aggBoundingCircle` `aggCentroid` `aggConvexHull` `aggConcaveHull` |

---

## HTTP API Reference

### Auth

| Method | Path | Auth | Description |
|---|---|---|---|
| `POST` | `/api/auth/register` | — | Register (first → super_admin) |
| `POST` | `/api/auth/login` | — | Login → access + refresh tokens |
| `POST` | `/api/auth/refresh` | — | Rotate refresh token |
| `POST` | `/api/auth/logout` | Bearer | Revoke refresh token |
| `GET` | `/api/auth/me` | Bearer | Current user info |
| `GET` | `/api/auth/tokens` | Bearer | List API keys |
| `POST` | `/api/auth/tokens` | Bearer | Create API key |
| `DELETE` | `/api/auth/tokens/:id` | Bearer | Revoke API key |

### Admin (admin+ only)

| Method | Path | Description |
|---|---|---|
| `GET` | `/api/admin/users` | List users (paginated + search) |
| `POST` | `/api/admin/users` | Create user |
| `GET` | `/api/admin/users/:id` | Get user |
| `PUT` | `/api/admin/users/:id` | Update role/email/active |
| `DELETE` | `/api/admin/users/:id` | Deactivate user |
| `POST` | `/api/admin/users/:id/reset-password` | Reset password |

### SPARQL & Graph Store

| Method | Path | Auth | Description |
|---|---|---|---|
| `GET/POST` | `/sparql` | Optional | SPARQL query/update |
| `GET` | `/store?graph=…` | Optional | Read named graph |
| `PUT/POST` | `/store?graph=…` | Bearer (write) | Write named graph |
| `DELETE` | `/store?graph=…` | Bearer (write) | Delete named graph |

### Browse & Data

| Method | Path | Description |
|---|---|---|
| `GET` | `/api/browse/stats` | Triple and graph counts |
| `GET` | `/api/browse/graphs` | List named graphs |
| `GET` | `/api/browse/triples` | Paginated triple browser |
| `GET` | `/api/browse/resource?iri=…` | Resource neighbourhood |
| `GET` | `/api/datasets` | List datasets |
| `GET` | `/health` | Health check |

### SHACL

| Method | Path | Description |
|---|---|---|
| `POST` | `/api/datasets/:id/validate` | Validate dataset against shapes graph |
| `GET` | `/api/datasets/:id/shapes` | Get shapes graph (Turtle or `?format=shaclc`; 422 with `losses` when SHACL-C cannot carry it) |
| `PUT` | `/api/datasets/:id/shapes` | Upload shapes graph (Turtle or `Content-Type: text/shaclc`) |
| `POST` | `/api/datasets/:id/infer` | Run SHACL-AF inference, materialize triples |
| `POST` | `/api/shaclc/parse` | Convert W3C SHACL-C → Turtle (stateless; `?dialect=legacy` deprecated) |
| `POST` | `/api/shaclc/serialize` | Convert shapes graph → SHACL-C (body: IRI or JSON; lossless or 422) |

### RML Mapping

| Method | Path | Auth | Description |
|---|---|---|---|
| `PUT` | `/api/datasets/:id/mappings` | Bearer | Store an RML mapping document (Turtle) |
| `GET` | `/api/datasets/:id/mappings` | Bearer | Retrieve stored RML mapping |
| `POST` | `/api/datasets/:id/mappings/execute` | Bearer | Execute mapping with source files (multipart); `?preview=true` for dry-run |
| `POST` | `/api/rml/preview` | — | Dry-run preview (multipart: `mapping` + source parts) |

### Linked Data & Catalog

| Method | Path | Description |
|---|---|---|
| `GET` | `/.well-known/void` | DCAT 3 catalog + VoID statistics (content-negotiated) |
| `GET` | `/resource/*path` | IRI dereference — RDF or 303 redirect to SPA |
| `GET` | `/api-docs/` | Swagger UI (OpenAPI 3.0) |
| `GET` | `/api-docs/openapi.json` | Raw OpenAPI spec |

---

## OpenAPI Documentation

Interactive API documentation is served at **`/api-docs/`** once the server is running. The raw OpenAPI 3.0 spec is available at `/api-docs/openapi.json`.

All endpoints are documented with parameters, response codes, and JWT Bearer security. You can try requests directly from the browser UI.

---

## SHACL Validation

### Validate a dataset on demand

```bash
# Validate dataset against its configured shapes graph
curl -X POST http://localhost:7878/api/datasets/<dataset_id>/validate \
     -H 'Authorization: Bearer <token>'
# → {"conforms": true/false, "results": [...], "results_count": N}
```

### Upload a shapes graph

```bash
# Upload Turtle shapes
curl -X PUT http://localhost:7878/api/datasets/<dataset_id>/shapes \
     -H 'Authorization: Bearer <token>' \
     -H 'Content-Type: text/turtle' \
     --data-binary @shapes.ttl

# Upload SHACL Compact Syntax (parsed to Turtle before storing)
curl -X PUT http://localhost:7878/api/datasets/<dataset_id>/shapes \
     -H 'Authorization: Bearer <token>' \
     -H 'Content-Type: text/shaclc' \
     --data-binary @shapes.shaclc
```

### SHACL validation on write

When `shacl_on_write` is enabled for a dataset, every `PUT` or `POST` to the Graph Store Protocol is automatically validated before the data is committed. Invalid data returns **422 Unprocessable Entity** with a JSON validation report.

Enable via the dataset settings UI or API:

```bash
curl -X PUT http://localhost:7878/api/datasets/<dataset_id> \
     -H 'Authorization: Bearer <token>' \
     -H 'Content-Type: application/json' \
     -d '{"shacl_on_write": true}'
```

### SHACL Compact Syntax (SHACLC)

The W3C SHACL Compact Syntax of the SHACL Community Group report. Retrieve
shapes in compact syntax — a `422` with a `losses` list when the shapes use
something the syntax cannot express (`?lossy=true` for the partial document):

```bash
curl 'http://localhost:7878/api/datasets/<dataset_id>/shapes?format=shaclc' \
     -H 'Authorization: Bearer <token>'
# or: Accept: text/shaclc
```

The 0.7 dialect is still parsed for one release with `?dialect=legacy`
(deprecated); [docs/shacl.md](docs/shacl.md#migrating-from-the-legacy-dialect)
shows how to migrate.

Standalone conversion endpoints:

```bash
# SHACLC → Turtle
curl -X POST http://localhost:7878/api/shaclc/parse \
     -H 'Authorization: Bearer <token>' \
     -H 'Content-Type: text/shaclc' \
     --data-binary @shapes.shaclc

# Shapes graph IRI → SHACLC
curl -X POST http://localhost:7878/api/shaclc/serialize \
     -H 'Authorization: Bearer <token>' \
     -H 'Content-Type: application/json' \
     -d '{"shapesGraphIri": "urn:dataset:my-dataset:shapes"}'
```

See [docs/shacl.md](docs/shacl.md) for the full SHACL guide.

---

## DCAT 3 Catalog

The `/.well-known/void` endpoint returns a **W3C DCAT 3** catalog (optionally under the DCAT-AP 3 or DCAT-AP-NL 3 profile, `OTS_DCAT_PROFILE`) including:

- `dcat:Catalog` with all registered datasets the caller may see
- Per-dataset `dcat:Dataset` with distributions (SPARQL endpoint, Graph Store, per-graph downloads, LDES, OGC API), temporal coverage and update frequency
- Released versions as DCAT 3 versions (`dcat:hasVersion`, `dcat:hasCurrentVersion`, `dcat:previousVersion`)
- The SPARQL endpoint as a `dcat:DataService` with `dcat:servesDataset`
- VoID statistics (`void:triples`, `void:distinctSubjects`, `void:properties`) per dataset
- Organization metadata from dataset owners
- `dct:conformsTo` linking to SHACL shapes graphs where configured
- `sd:Service` SPARQL service description

```bash
# Turtle (default)
curl http://localhost:7878/.well-known/void

# JSON-LD
curl -H 'Accept: application/ld+json' http://localhost:7878/.well-known/void

# ?format= override
curl 'http://localhost:7878/.well-known/void?format=jsonld'
```

See [docs/dcat.md](docs/dcat.md) for the full DCAT 3 guide, and [docs/linked-data-modelling-styleguide.md](docs/linked-data-modelling-styleguide.md) for the canonical linked-data modelling standard (the "holy" styleguide covering SKOS/OWL/SHACL/DCAT/VoID/ADMS conventions, graph roles, IRIs and versioning).

---

## RML Mapping

Map tabular and semi-structured data (CSV, JSON, XML) to RDF using the [RDF Mapping Language](https://rml.io/specs/rml/).

### Store and execute a mapping

```bash
# 1. Upload a mapping document
curl -X PUT http://localhost:7878/api/datasets/<dataset_id>/mappings \
     -H 'Authorization: Bearer <token>' \
     -H 'Content-Type: text/turtle' \
     --data-binary @mapping.ttl

# 2. Execute with source files (multipart)
curl -X POST http://localhost:7878/api/datasets/<dataset_id>/mappings/execute \
     -H 'Authorization: Bearer <token>' \
     -F 'people=@people.csv' \
     -F 'orders=@orders.json'

# 3. Preview without committing
curl -X POST 'http://localhost:7878/api/datasets/<dataset_id>/mappings/execute?preview=true' \
     -H 'Authorization: Bearer <token>' \
     -F 'people=@people.csv'
```

### Standalone preview

```bash
curl -X POST http://localhost:7878/api/rml/preview \
     -F 'mapping=@mapping.ttl' \
     -F 'data=@data.csv'
# → {"triples_count": 42, "turtle": "..."}
```

### Example mapping (CSV)

```turtle
@prefix rr:  <http://www.w3.org/ns/r2rml#> .
@prefix rml: <http://semweb.mmlab.be/ns/rml#> .
@prefix ql:  <http://semweb.mmlab.be/ns/ql#> .
@prefix ex:  <http://example.org/> .

<#PersonMap>
  rml:logicalSource [
    rml:source "people.csv" ;
    rml:referenceFormulation ql:CSV
  ] ;
  rr:subjectMap [
    rr:template "http://example.org/person/{id}" ;
    rr:class ex:Person
  ] ;
  rr:predicateObjectMap [
    rr:predicate ex:name ;
    rr:objectMap [ rml:reference "name" ]
  ] ;
  rr:predicateObjectMap [
    rr:predicate ex:age ;
    rr:objectMap [
      rml:reference "age" ;
      rr:datatype <http://www.w3.org/2001/XMLSchema#integer>
    ]
  ] .
```

See [docs/rml.md](docs/rml.md) for the full RML guide including JSON and XML sources.

---

## OWL 2 DL Reasoning

The `owl2-dl` regime runs on the backend `OTS_DL_BACKEND` names, and answers 503 when none is configured. The choices are:
- `sidecar`: an HTTP reasoner service. The project ships one, OWL API + HermiT (`sidecars/reasoner/`, image `ghcr.io/philipperenzen/open-triplestore-reasoner`); `docker compose --profile reasoner up` starts it, with `OTS_DL_BACKEND=sidecar` and a shared `OTS_REASONER_TOKEN` in `.env`. Its consistency, entailment and satisfiability checks are complete for OWL 2 DL, and CI runs it against the approved W3C OWL 2 DL test cases;
- `konclude`: a Konclude binary you install, driven through OWLlink;
- `native`: the OWL 2 RL rules plus DL-syntax rules (`owl:hasSelf`, `owl:ReflexiveProperty`, `owl:disjointUnionOf`) run to one joint fixed point. They are sound but not complete, and reports say `complete: false`.

Input is checked against the OWL 2 DL profile first (422 lists the violations). `POST /api/reasoning/check` answers consistency, entailment, satisfiability and profile questions with true, false or unknown, and `?async=true` runs materialisations and checks as background jobs.

```bash
# Query with OWL 2 DL entailment
curl "http://localhost:7878/sparql?query=SELECT+*+WHERE+{+?s+a+?t+}&entailment=owl2-dl"
```

See [docs/owl2-dl.md](docs/owl2-dl.md) for the full OWL 2 DL guide.

---

## Linked Data Platform (LDP) 1.0

Full W3C LDP 1.0 implementation under `/ldp/` — Basic, Direct, and Indirect Containers, Non-RDF Sources, PATCH with SPARQL Update, `Prefer` header, ETag concurrency, and Constrained-By Link headers.

```bash
# Create a Basic Container
curl -X PUT http://localhost:7878/ldp/my-container/ \
  -H "Content-Type: text/turtle" \
  -d '<http://localhost/ldp/my-container/> a <http://www.w3.org/ns/ldp#BasicContainer> .'

# PATCH a resource
curl -X PATCH http://localhost:7878/ldp/my-container/item1 \
  -H "Content-Type: application/sparql-update" \
  -d 'INSERT DATA { <http://localhost/ldp/my-container/item1> <http://example.org/updated> true }'
```

See [docs/ldp.md](docs/ldp.md) for the full LDP 1.0 guide.

---

## Architecture

```
open-triplestore
├── src/
│   ├── auth/           RBAC auth — models, db, JWT, middleware, handlers
│   ├── store/          TripleStore (Oxigraph wrapper)
│   ├── server/         Axum HTTP server — routes, OpenAPI spec, error handling
│   │   ├── openapi.rs  OpenAPI spec at /api-docs/openapi.json (the UI is a frontend page)
│   │   └── linked_data.rs  /.well-known/void (DCAT 3), /resource/* (dereference)
│   ├── shacl/          SHACL validation engine, SHACL-AF inference, reports
│   ├── shaclc/         W3C SHACL Compact Syntax parser and lossless-or-422 serializer (+ deprecated legacy dialect)
│   ├── dcat/           DCAT 3 catalog generator (VoID stats, distributions, PROV-O)
│   ├── rml/            RDF Mapping Language executor
│   │   └── sources/    CSV, JSON (JSONPath), XML (XPath) source adapters
│   ├── geo/            GeoSPARQL function registry (GEOS bindings)
│   ├── prefixes/       internal prefix service (bundled prefix.cc + LOV snapshot)
│   ├── vocab_search/   vocabulary search, recommender & offline install (internal LOV)
│   └── sparql/         Service description generator
├── frontend/
│   ├── src/
│   │   ├── lib/        api.ts, rdf-utils.ts, sparql-mode.ts, turtle-mode.ts, stores.ts
│   │   ├── components/ SparqlEditorCM, GraphCanvas, RdfTerm
│   │   └── pages/      One .svelte file per route
│   └── dist/           Production build (served by the Rust binary)
├── docs/               Feature guides (SHACL, DCAT 3, RML, performance, administration)
├── tests/              Conformance & benchmark test suites
├── benches/            Criterion performance benchmarks
└── scripts/            Test runners, conformance-table generator, benchmark tooling
```

---

## Conformance

The table below is generated from the test suites (`scripts/conformance_table.py`,
checked in CI), so the counts are what `cargo test` runs. Grades per standard,
and the known gaps behind them, are in [docs/standards.md](docs/standards.md).
None of this is a W3C or OGC conformance claim; for the vendored SPARQL 1.1
sections of the W3C test suite no score is published, as W3C's test-suite
licence policy allows no performance claims on a subset.

<!-- conformance-table:start -->
| Standard | Suite | Basis | Tests | Notes |
|---|---|---|---:|---|
| SPARQL 1.1 Protocol / Graph Store | `tests/api_protocol_conformance.rs` | spec-derived | 28 |  |
| buildingSMART IDS 1.0 | `tests/buildingsmart_ids_conformance.rs` | **buildingSMART IDS test corpus**, fetched at a pinned commit and SHA-256 checked (not in the repository) | 2 | runs in CI as a development and regression ratchet; no score is published, and the results are not a buildingSMART certification; known gaps in `docs/conformance/ids.md` |
| DCAT 3 / DCAT-AP 3 / VoID | `tests/dcat_conformance.rs` | spec-derived + **vendored SEMIC DCAT-AP 3.0.1 shapes** (unmodified; Geonovum DCAT-AP-NL 3 shapes fetched in CI) | 18 |  |
| GeoSPARQL 1.1 | `tests/geosparql_conformance.rs` | spec-derived | 195 |  |
| LDES 1.0 / TREE | `tests/ldes_conformance.rs` | spec-derived | 29 |  |
| LDP 1.0 (store level) | `tests/ldp_conformance.rs` | spec-derived | 43 |  |
| LDP 1.0 (HTTP) | `tests/ldp_http_conformance.rs` | spec-derived | 15 |  |
| OGC GeoSPARQL 1.1 validator shapes | `tests/ogc_geosparql_shacl_roundtrip.rs` | **vendored OGC corpus** (unmodified) | 2 |  |
| OWL 2 DL | `tests/owl2_dl_conformance.rs` | spec-derived (+ live tests against the reasoner sidecar) | 80 |  |
| OWL 2 EL | `tests/owl2_el_conformance.rs` | spec-derived | 57 |  |
| OWL 2 QL | `tests/owl2_ql_conformance.rs` | spec-derived | 45 |  |
| OWL 2 RL | `tests/owl2_rl_conformance.rs` | spec-derived | 73 |  |
| RDF 1.1 formats | `tests/rdf11_conformance.rs` | spec-derived | 69 |  |
| RDF Patch (RDF Delta) | `tests/rdf_patch_conformance.rs` | spec-derived | 24 |  |
| RDFS entailment | `tests/rdfs_conformance.rs` | spec-derived | 32 |  |
| RML / R2RML | `tests/rml_conformance.rs` | spec-derived | 51 |  |
| RML-Core | `tests/rml_core_conformance.rs` | **vendored KG-Construct CG corpus** (the RML-Core test cases, unmodified; manifest-driven) | 2 | 76 corpus cases: 75 pass, 1 known failure, 0 runner-side skips (floor ≥70 asserted) |
| RML-IO (sources) | `tests/rml_io_conformance.rs` | **vendored KG-Construct CG corpus** (the RML-IO source test cases, unmodified; manifest-driven) | 2 | 32 corpus cases: 29 pass, 1 known failure, 2 runner-side skips (floor ≥25 asserted) |
| RML (legacy vocabulary) | `tests/rml_legacy_conformance.rs` | **vendored RML.io corpus** (the CSV, JSON and XML cases of rml-test-cases, unmodified) | 2 | 117 corpus cases: 112 pass, 5 known failures, 0 runner-side skips (floor ≥100 asserted) |
| SHACL Advanced Features | `tests/shacl_af_corpus.rs` | **vendored TopQuadrant corpus** (expression, function, rule and target tests of TopQuadrant/shacl, unmodified; dash-driven, full report equality) | 1 | 10 corpus cases: 9 pass, 0 known failures, 1 expecting behaviour outside the spec (reported as the failure the spec requires), 0 runner-side skips (floor ≥9 asserted) |
| SHACL Core | `tests/shacl_conformance.rs` | spec-derived | 74 |  |
| SHACL-AF rules | `tests/shacl_rules_conformance.rs` | spec-derived | 44 |  |
| SHACL Compact Syntax | `tests/shaclc_conformance.rs` | spec-derived | 17 |  |
| ShEx | `tests/shex_conformance.rs` | spec-derived | 21 |  |
| ShEx 2.1 | `tests/shextest_conformance.rs` | **vendored shexTest corpus** (validation, representation, negative syntax/structure; manifest-driven) | 6 | 1917 corpus cases: 1795 pass, 0 known failures, 122 runner-side skips (floor ≥1795 asserted) |
| SPARQL 1.2 / RDF 1.2 | `tests/sparql12_conformance.rs` | spec-derived | 27 |  |
| SP2B / BSBM query shapes | `tests/sparql_benchmarks.rs` | benchmark-derived | 28 |  |
| SPARQL 1.1 functions | `tests/sparql_functions_conformance.rs` | spec-derived | 10 |  |
| SPARQL engine coverage (sparqloscope) | `tests/sparqloscope_conformance.rs` | sparqloscope-derived | 67 |  |
| Cross-standard HTTP smoke | `tests/standards_conformance.rs` | spec-derived | 28 |  |
| SWRL | `tests/swrl_conformance.rs` | spec-derived | 33 |  |
| JSON-LD 1.1 API | `tests/w3c_jsonld_api_manifests.rs` | **vendored W3C test-suite subset** (toRdf + fromRdf sections of w3c/json-ld-api, unmodified; manifest-driven) | 1 | runs in CI as a development and regression ratchet; no score is published (W3C test-suite policy); known gaps in `docs/conformance/jsonld.md` |
| OWL 2 DL | `tests/w3c_owl2_dl_manifests.rs` | **vendored W3C test cases** (approved OWL 2 DL / Direct Semantics cases of the OWL 2 Test Case Repository, unmodified; manifest-driven, against the reasoner sidecar) | 3 | runs in CI against the reasoner sidecar as a development and regression ratchet; no score is published (W3C licence: no performance claims on a partial run); known gaps in `docs/conformance/owl2-dl.md` |
| OWL 2 RL | `tests/w3c_owl2_rl_manifests.rs` | **vendored W3C test cases** (approved OWL 2 cases of the RL profile, unmodified; manifest-driven) | 2 | runs in CI as a development and regression ratchet; no score is published (W3C licence: no performance claims on a partial run); known gaps in `docs/conformance/owl2-rl.md` |
| R2RML | `tests/w3c_r2rml_conformance.rs` | **fetched W3C test cases** (pinned commit + sha256, not vendored; SQLite here, PostgreSQL and MySQL in the live-database job) | 5 | runs in CI as a development and regression ratchet over the cases fetched by `scripts/fetch-w3c-r2rml-tests.sh`; no score is published (W3C test-suite policy) |
| RDF 1.2 formats | `tests/w3c_rdf12_manifests.rs` | **vendored W3C test-suite subset** (N-Triples, N-Quads, Turtle, TriG, RDF/XML suites of `rdf/rdf12` + the `rdf/rdf11` suites they include, unmodified; manifest-driven) | 1 | runs in CI as a development and regression ratchet; no score is published (W3C test-suite policy); known gaps in `docs/conformance/rdf12.md` |
| RDF 1.1 Semantics (RDF/RDFS entailment) | `tests/w3c_rdf_mt_manifests.rs` | **vendored W3C test-suite subset** (rdf-mt section of w3c/rdf-tests, unmodified; manifest-driven) | 2 | runs in CI as a development and regression ratchet; no score is published (W3C test-suite policy); known gaps in `docs/conformance/entailment.md` |
| SHACL Core | `tests/w3c_shacl_conformance.rs` | **vendored W3C corpus** (core + sparql sections, manifest-driven, full report equality) | 1 | 136 corpus cases: 120 pass, 0 known failures, 1 optional feature unsupported (reported as the failure the spec requires), 15 runner-side skips (floor ≥90 asserted) |
| SHACL Compact Syntax | `tests/w3c_shaclc_conformance.rs` | **vendored W3C CG test cases** (SHACL-C report, line endings normalised; parse + round trip) | 2 | 32 corpus cases: 32 pass, 0 known failures, 0 runner-side skips (floor ≥32 asserted) |
| SPARQL 1.1 Query/Update | `tests/w3c_sparql11_conformance.rs` | spec-derived (+ cx01–cx15 high-complexity) | 131 |  |
| SPARQL 1.1 Entailment Regimes | `tests/w3c_sparql11_entailment_manifests.rs` | **vendored W3C test-suite subset** (entailment section of w3c/rdf-tests, unmodified; manifest-driven) | 2 | runs in CI as a development and regression ratchet; no score is published (W3C test-suite policy); known gaps in `docs/conformance/entailment.md` |
| SPARQL 1.1 Federated Query | `tests/w3c_sparql11_federation.rs` | **vendored W3C test-suite subset** (`service/` + `syntax-fed/` sections of w3c/rdf-tests, unmodified; manifest-driven, local endpoints) | 1 | runs in CI as a development and regression ratchet against local endpoints; no score is published (W3C test-suite policy); see `docs/conformance/sparql11.md` §Federation |
| SPARQL 1.1 Query/Update | `tests/w3c_sparql11_manifests.rs` | **vendored W3C test-suite subset** (query + update sections of w3c/rdf-tests, unmodified; manifest-driven) | 1 | runs in CI as a development and regression ratchet; no score is published (W3C test-suite policy); known gaps in `docs/conformance/sparql11.md` |
| SPARQL 1.2 | `tests/w3c_sparql12_manifests.rs` | **vendored W3C test-suite subset** (`sparql/sparql12` of w3c/rdf-tests, unmodified; manifest-driven, engine and mirror paths) | 1 | runs in CI as a development and regression ratchet; no score is published (W3C test-suite policy); known gaps in `docs/conformance/sparql12.md` |

1278 conformance tests across 44 suites; a further 1077 tests in 129 integration, security and regression suites under `tests/`, plus the crate's unit tests. Only the 19 **vendored** rows run a published corpus; every other suite is hand-written and derived from the specification text. A vendored row gives results only where its corpus licence allows performance claims; those are development and regression results on the vendored sections (`docs/conformance/`, `docs/shex.md`, the RML corpora), not W3C, TopQuadrant, OGC or other conformance claims. The W3C SPARQL 1.1 sections (query, update and federation), the SPARQL 1.2 suite, the RDF 1.2 syntax suites, the JSON-LD API sections and the OWL 2 DL test cases are partial runs of W3C test suites, so they carry no results and are used for development and bug tracking only; the same holds for the W3C R2RML test cases, which CI fetches at a pinned commit rather than vendoring. The buildingSMART IDS corpus (CC BY-ND 4.0) is downloaded at a pinned commit too; its results are development results, not a buildingSMART certification.

_Generated by `scripts/conformance_table.py` — edit the suites, not the table._
<!-- conformance-table:end -->

Optional build features — which are in the default `full` set and the published
image, and which CI compiles — are listed in [docs/build-features.md](docs/build-features.md).

---

## Development

```bash
# Backend
cargo build               # debug
cargo build --release     # optimised
cargo test                # all tests
cargo bench               # benchmarks (HTML report in target/criterion/)

# Frontend
cd frontend
npm install
npm run dev               # dev server → http://localhost:5173
npm run build             # production build

# Docker
docker build -t open-triplestore .
docker run --rm -p 7878:7878 -v ./data:/data open-triplestore
```

### Fast dev loop

For day-to-day work, run the server natively and let it rebuild on save instead
of rebuilding Docker each time. The `make` targets wrap the usual `cargo`
commands:

```bash
cargo install cargo-watch cargo-nextest   # one-time

make watch        # hot reload: rebuild + restart the server on every change
make watch-check  # fastest feedback: type-check only (errors in ~seconds)
make nextest      # run the test suite in parallel (faster than cargo test)
make dev-release  # run the fast-to-link, optimised `release-dev` profile

# Faster local Docker image (skips the slow fat-LTO link):
docker build --build-arg CARGO_PROFILE=release-dev -t open-triplestore:dev .
```

See **[docs/development.md](docs/development.md)** for the full build-performance
guide — profiles, the linker, Docker cache mounts, and rust-analyzer tuning.

---

## Versioning & releases

Open Triplestore follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html)
with a [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) — see
[`CHANGELOG.md`](CHANGELOG.md). Branch model: **`develop`** is active development,
**`main`** is the latest stable release (tagged `vX.Y.Z`), and **`release/X.Y`**
branches carry maintenance fixes. Releases are tag-driven and publish a GHCR image:

```bash
docker pull ghcr.io/philipperenzen/open-triplestore:latest
```

See [`docs/release-process.md`](docs/release-process.md) for the full release flow and
[`SECURITY.md`](SECURITY.md) for supported versions and vulnerability reporting.

---

## License

**Open Triplestore is source-available, not OSI "open source".** It is licensed under the
**GNU Affero General Public License v3.0 with the Commons Clause** — see [`LICENSE`](LICENSE).

In short:

- ✅ **Free to use, self-host, study, and modify** — for anyone, including companies, at no cost.
- ✅ **Contribute back** — if you run a modified version as a network service, the AGPL (§ 13) requires you to make your changes available to its users.
- ❌ **No selling** — the Commons Clause forbids selling the software, offering it as a paid or hosted service, or charging for support whose value derives substantially from it.

Third-party material in this repository keeps its own licence and is not under AGPL-3.0 or the Commons Clause: the bundled vocabularies (per file in [`frontend/public/vocab/NOTICE.md`](frontend/public/vocab/NOTICE.md)), the vendored test suites under `tests/fixtures/`, the demo datasets and the bundled libraries — see [`NOTICE`](NOTICE), with licence texts in [`LICENSES/`](LICENSES).

If you need terms beyond these, contact the author.

## Legal & Privacy

Open Triplestore is **self-hostable** software: whoever deploys it is the operator
and data controller. The project ships **no telemetry** to the maintainers. The
following templates and guides are starting points only — **not legal advice** —
and should be reviewed with counsel and adapted to your deployment.

- [`LICENSE`](LICENSE) — AGPL-3.0 with the Commons Clause (source-available; no selling/paid hosting).
- [`PRIVACY.md`](PRIVACY.md) — privacy-notice template: data the software stores, the no-telemetry stance, and every optional external call plus how to disable it.
- [`TERMS.md`](TERMS.md) — terms-of-use template tied to the licence (AS-IS, no warranty, acceptable use, operator duties).
- [`docs/gdpr.md`](docs/gdpr.md) — GDPR guide mapping data-subject rights to product features (export, deletion, ACLs, audit log); guidance, not certification.
- [`SECURITY.md`](SECURITY.md) — supported versions and how to report a vulnerability privately.

Copyright © 2026 Open Triplestore.
