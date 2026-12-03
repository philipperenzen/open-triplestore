//! HTTP routes implementing the SPARQL Protocol and Graph Store Protocol.
//!
//! Endpoints:
//! - GET/POST /sparql — SPARQL Query and Update
//! - GET/PUT/POST/DELETE /store — Graph Store HTTP Protocol
//! - GET / — Service Description
//! - GET /health — Readiness + subsystem diagnostics (O(1))
//! - GET /livez — Liveness probe (no subsystem access)
//!
//! # Prefix auto-resolution
//!
//! Before executing a SPARQL query or update, the route handlers scan the
//! query text for prefix labels that are used but not declared.  Any undeclared
//! prefixes are looked up via the [`PrefixRegistry`] (local cache first, then
//! prefix.cc) and the resulting `PREFIX label: <IRI>` declarations are
//! prepended automatically.  This lets clients write queries with common
//! prefixes like `foaf:`, `schema:`, or `owl:` without boilerplate.

use axum::body::Bytes;
use axum::extract::{Extension, Multipart, Path, Query, RawQuery, State};
use axum::http::header::{ACCEPT, CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use futures::StreamExt;
use oxigraph::model::Term;
use serde::Deserialize;
use tracing::debug;

use super::content_negotiation::*;
use super::error::AppError;
use super::AppState;
use crate::auth::acl::{check_graph_permission, filter_quad_indices_by_label, QuadKey};
use crate::auth::middleware::AuthenticatedUser;
use crate::prefixes::find_undeclared_prefixes;
use crate::sparql::service_description;
use spargebra::algebra::GraphTarget;
use spargebra::term::{GraphName, GraphNamePattern, NamedNodePattern};
use spargebra::GraphUpdateOperation;
use tokio::sync::{mpsc, oneshot};

/// Namespace for the asset technical-metadata predicates this server mints during
/// upload (`…asset#pointCount`, `…asset#rowCount`, …). Single source of truth for
/// BOTH the write side (deriving metadata into the asset graph) and the read side
/// (parsing it back), so the round-trip can never drift.
///
/// PLACEHOLDER default — repoint at your own domain if you have one. This is a
/// data-format constant: metadata already written under the old namespace will not
/// be read back after you change it.
const ASSET_NS: &str = "https://opentriplestore.org/ns/asset#";

// ─── Route construction ───────────────────────────────────────────────────────

pub fn sparql_routes() -> Router<AppState> {
    Router::new()
        .route("/sparql", get(sparql_query_get))
        .route("/sparql", post(sparql_post))
}

/// Batch SPARQL UPDATE routes (auth required).
pub fn sparql_batch_routes() -> Router<AppState> {
    Router::new().route("/sparql/batch", post(sparql_batch_update))
}

pub fn graph_store_read_routes() -> Router<AppState> {
    Router::new().route("/store", get(graph_store_get))
}

pub fn graph_store_write_routes() -> Router<AppState> {
    Router::new()
        .route("/store", put(graph_store_put))
        .route("/store", post(graph_store_post))
        .route("/store", delete(graph_store_delete))
}

pub fn management_routes() -> Router<AppState> {
    Router::new()
        .route("/", get(service_description_handler))
        .route("/health", get(health_check))
        .route("/api/admin/telemetry", get(admin_telemetry))
        .route("/api/admin/changes", get(admin_changes))
        .route("/api/admin/changes/status", get(admin_changes_status))
        .route(
            "/api/admin/changes/cursors/{name}",
            put(admin_changes_set_cursor).delete(admin_changes_delete_cursor),
        )
        .route(
            "/api/admin/changes/stats",
            get(crate::dataset_changes::admin_stats),
        )
        // A dataset's change feed: reads, on the SPARQL group's rate tier
        // (delta note §7).
        .route(
            "/api/datasets/{dataset_id}/changes",
            get(crate::dataset_changes::feed),
        )
        .route(
            "/api/datasets/{dataset_id}/changes/{seq}",
            get(crate::dataset_changes::change),
        )
        .route(
            "/api/datasets/{dataset_id}/changes/{seq}/inverse",
            get(crate::dataset_changes::change_inverse),
        )
        .route(
            "/api/datasets/{dataset_id}/settings",
            get(crate::dataset_settings::get_settings),
        )
        .route("/api/replication/status", get(replication_status))
        .route("/api/replication/manifest", get(replication_manifest))
        .route("/api/replication/identity", get(replication_identity))
        .route("/api/replication/raft/vote", post(raft_vote))
        .route("/api/replication/raft/append", post(raft_append))
        .route("/api/replication/raft/snapshot", post(raft_snapshot))
        .route("/livez", get(liveness_check))
}

// ─── Query parameters ─────────────────────────────────────────────────────────

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct SparqlQueryParams {
    pub query: Option<String>,
    /// Entailment regime: "rdfs", "owl2-rl", "owl2-el", "owl2-ql", "owl2-dl"
    pub entailment: Option<String>,
    /// A dataset whose own entailment graph (`urn:entailment:<regime>:<id>`)
    /// joins the query; the regime defaults to the dataset's configured one.
    pub entailment_dataset: Option<String>,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct GraphStoreParams {
    pub graph: Option<String>,
    pub default: Option<String>,
    /// Optional serialization override for browser-initiated downloads, where
    /// setting an Accept header isn't possible: `turtle`/`ttl`, `ntriples`/`nt`,
    /// `rdfxml`/`xml`, `jsonld`, `trig`, `nquads`/`nq`. Also switches the
    /// response to `Content-Disposition: attachment`.
    pub format: Option<String>,
}

impl GraphStoreParams {
    fn graph_iri(&self) -> Option<&str> {
        if self.default.is_some() {
            None // default graph
        } else {
            self.graph.as_deref()
        }
    }
}

// ─── SPARQL Protocol Handlers ─────────────────────────────────────────────────

/// GET /sparql?query=...
/// SPARQL Protocol §2.1.1: query via URL parameters
async fn sparql_query_get(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Query(params): Query<SparqlQueryParams>,
    RawQuery(raw_query): RawQuery,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let query = match params.query {
        Some(q) => q,
        None => {
            // A browser hard-refresh / deep link to the `/sparql` client route
            // arrives here with no `query` param. Serve the SPA shell so the
            // workspace renders instead of a JSON error; genuine API clients
            // (no `Accept: text/html`) still get the 400 below.
            if let Some(resp) = spa_shell_response(&state, &headers) {
                return Ok(resp);
            }
            // SPARQL 1.1 Service Description §2: the endpoint, dereferenced
            // with GET and no query, returns its service description. The
            // DCAT catalogue names it as the endpoint's
            // `dcat:endpointDescription`.
            return service_description_response(&state, user.as_deref());
        }
    };

    let accept = headers
        .get(ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/sparql-results+json");

    let protocol = protocol_dataset_from_url(raw_query.as_deref())?;
    execute_query(
        &state,
        user.as_deref(),
        &query,
        accept,
        params.entailment.as_deref(),
        params.entailment_dataset.as_deref(),
        &protocol,
    )
    .await
}

/// The `default-graph-uri` / `named-graph-uri` parameters of a URL query string
/// (SPARQL 1.1 Protocol §2.1.1, §2.1.3). `Query<SparqlQueryParams>` cannot
/// collect them: both may repeat.
fn protocol_dataset_from_url(raw_query: Option<&str>) -> Result<ProtocolDataset, AppError> {
    let pairs = url_pairs(raw_query);
    ProtocolDataset::from_pairs(pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())))
}

/// The `using-graph-uri` / `using-named-graph-uri` parameters of a URL query
/// string (SPARQL 1.1 Protocol §2.2.2).
fn update_dataset_from_url(raw_query: Option<&str>) -> Result<ProtocolDataset, AppError> {
    let pairs = url_pairs(raw_query);
    ProtocolDataset::from_update_pairs(pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())))
}

fn url_pairs(raw_query: Option<&str>) -> Vec<(String, String)> {
    url::form_urlencoded::parse(raw_query.unwrap_or("").as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

/// POST /sparql
/// Handles three content types per SPARQL Protocol:
/// - application/sparql-query: query in body
/// - application/sparql-update: update in body (requires authentication)
/// - application/x-www-form-urlencoded: query or update in form params
async fn sparql_post(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Query(url_params): Query<SparqlQueryParams>,
    RawQuery(raw_query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, AppError> {
    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_lowercase();

    let accept = headers
        .get(ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/sparql-results+json");

    let body_str = String::from_utf8(body.to_vec())
        .map_err(|_| AppError::BadRequest("Invalid UTF-8 in body".to_string()))?;

    let commit_msg = headers
        .get("x-commit-message")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if content_type.starts_with("application/sparql-query") {
        // Direct query in body; the dataset parameters ride in the URL (§2.1.2).
        let protocol = protocol_dataset_from_url(raw_query.as_deref())?;
        execute_query(
            &state,
            user.as_deref(),
            &body_str,
            accept,
            url_params.entailment.as_deref(),
            url_params.entailment_dataset.as_deref(),
            &protocol,
        )
        .await
    } else if content_type.starts_with("application/sparql-update") {
        // Updates require authentication
        if user.is_none() {
            return Err(AppError::Unauthorized(
                "Authentication required for SPARQL updates".to_string(),
            ));
        }
        let using = update_dataset_from_url(raw_query.as_deref())?;
        execute_update(&state, user.as_deref(), &body_str, commit_msg, &using).await
    } else if content_type.starts_with("application/x-www-form-urlencoded") {
        // Parse form body
        let params: Vec<(String, String)> = url::form_urlencoded::parse(body_str.as_bytes())
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();

        let query = params
            .iter()
            .find(|(k, _)| k == "query")
            .map(|(_, v)| v.as_str());
        let update = params
            .iter()
            .find(|(k, _)| k == "update")
            .map(|(_, v)| v.as_str());

        // Entailment selection: form fields first, then the URL's query parameters.
        let field = |name: &str| {
            params
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        };
        let ent = field("entailment").or(url_params.entailment.as_deref());
        let ent_ds = field("entailment_dataset").or(url_params.entailment_dataset.as_deref());
        if let Some(q) = query {
            // The dataset parameters ride in the form body (§2.1.3), or in the
            // URL when the form has none.
            let mut protocol =
                ProtocolDataset::from_pairs(params.iter().map(|(k, v)| (k.as_str(), v.as_str())))?;
            if protocol.is_empty() {
                protocol = protocol_dataset_from_url(raw_query.as_deref())?;
            }
            execute_query(&state, user.as_deref(), q, accept, ent, ent_ds, &protocol).await
        } else if let Some(u) = update {
            if user.is_none() {
                return Err(AppError::Unauthorized(
                    "Authentication required for SPARQL updates".to_string(),
                ));
            }
            let mut using = ProtocolDataset::from_update_pairs(
                params.iter().map(|(k, v)| (k.as_str(), v.as_str())),
            )?;
            if using.is_empty() {
                using = update_dataset_from_url(raw_query.as_deref())?;
            }
            execute_update(&state, user.as_deref(), u, commit_msg, &using).await
        } else {
            Err(AppError::BadRequest(
                "Missing 'query' or 'update' in form body".to_string(),
            ))
        }
    } else {
        Err(AppError::UnsupportedMediaType(format!(
            "Unsupported Content-Type: {}",
            content_type
        )))
    }
}

// ─── Streaming response plumbing ──────────────────────────────────────────────

/// `std::io::Write` adapter that pumps writes into a Tokio mpsc channel as
/// `Bytes` chunks. Lets `spawn_blocking` SPARQL serialisation stream straight
/// through `axum::body::Body::from_stream` without first buffering the whole
/// result in a `Vec<u8>`.
///
/// Writes are coalesced into `CHUNK_SIZE` blocks first. The serializers write in
/// very small pieces — oxigraph's SPARQL-results JSON writer emits as little as
/// one byte per call — and an unbuffered send turns each of those into a heap
/// allocation, a cross-thread channel handoff and its own HTTP chunk. That
/// per-write overhead, not the query itself, dominated response time: a 500-row
/// SELECT produced ~115k chunks averaging 1 byte each, making JSON results ~95x
/// slower to serialise than the same rows as CSV.
///
/// Callers MUST call [`ChannelWriter::finish`] when serialisation finishes, or
/// the last partial block is dropped and the response body is truncated.
struct ChannelWriter {
    tx: mpsc::Sender<Result<Bytes, std::io::Error>>,
    buf: Vec<u8>,
}

impl ChannelWriter {
    /// Big enough that per-chunk overhead vanishes, small enough to keep memory
    /// bounded and the stream responsive for slow-trickling results.
    const CHUNK_SIZE: usize = 64 * 1024;

    fn new(tx: mpsc::Sender<Result<Bytes, std::io::Error>>) -> Self {
        Self {
            tx,
            buf: Vec::with_capacity(Self::CHUNK_SIZE),
        }
    }

    /// Hand the buffered bytes to the channel, leaving an empty buffer behind.
    fn send_buffered(&mut self) -> std::io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let chunk = Bytes::from(std::mem::replace(
            &mut self.buf,
            Vec::with_capacity(Self::CHUNK_SIZE),
        ));
        // `blocking_send` is correct here: we run inside `spawn_blocking`, and
        // applying back-pressure on the runtime (rather than dropping bytes) is
        // what keeps memory bounded for huge result sets.
        self.tx
            .blocking_send(Ok(chunk))
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "client disconnected"))
    }

    /// Send the tail of the buffered stream. Inherent (rather than only
    /// `Write::flush`) so call sites don't need the trait in scope, and so the
    /// "must be called" contract is visible at the call site.
    fn finish(&mut self) -> std::io::Result<()> {
        self.send_buffered()
    }
}

impl std::io::Write for ChannelWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.buf.extend_from_slice(buf);
        if self.buf.len() >= Self::CHUNK_SIZE {
            self.send_buffered()?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.send_buffered()
    }
}

/// Wrap an mpsc receiver as a `futures::Stream` suitable for
/// `axum::body::Body::from_stream`.
fn receiver_stream(
    rx: mpsc::Receiver<Result<Bytes, std::io::Error>>,
) -> impl futures::Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static {
    futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    })
    .fuse()
}

#[cfg(test)]
mod receiver_stream_tests {
    use super::receiver_stream;
    use axum::body::Bytes;
    use futures::StreamExt;
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn receiver_stream_is_safe_to_poll_after_completion() {
        let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(4);
        tx.send(Ok(Bytes::from_static(b"chunk")))
            .await
            .expect("send should succeed");
        drop(tx);

        let stream = receiver_stream(rx);
        futures::pin_mut!(stream);

        let first = stream.next().await;
        assert!(first.is_some(), "first poll should return the sent chunk");

        let done = stream.next().await;
        assert!(done.is_none(), "stream should end once sender is dropped");

        let done_again = stream.next().await;
        assert!(
            done_again.is_none(),
            "stream should remain completed on repeated polls"
        );
    }
}

#[cfg(test)]
mod channel_writer_tests {
    use super::ChannelWriter;
    use axum::body::Bytes;
    use std::io::Write;
    use tokio::sync::mpsc;

    /// Drain everything currently queued on the receiver.
    fn drain(rx: &mut mpsc::Receiver<Result<Bytes, std::io::Error>>) -> Vec<Bytes> {
        let mut out = Vec::new();
        while let Ok(Ok(chunk)) = rx.try_recv() {
            out.push(chunk);
        }
        out
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn small_writes_are_coalesced_into_one_chunk() {
        let (tx, mut rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(64);
        tokio::task::spawn_blocking(move || {
            let mut w = ChannelWriter::new(tx);
            // The JSON results writer emits single bytes; 10k of them must not
            // become 10k chunks (the bug this guards against).
            for _ in 0..10_000 {
                w.write_all(b"x").expect("write should succeed");
            }
            w.finish().expect("finish should succeed");
        })
        .await
        .expect("writer task should not panic");

        let chunks = drain(&mut rx);
        assert_eq!(
            chunks.len(),
            1,
            "10k one-byte writes should coalesce into a single sub-chunk-size block"
        );
        assert_eq!(chunks[0].len(), 10_000, "no bytes may be lost");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn finish_emits_the_tail_so_the_body_is_never_truncated() {
        let (tx, mut rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(64);
        tokio::task::spawn_blocking(move || {
            let mut w = ChannelWriter::new(tx);
            w.write_all(b"tail").expect("write should succeed");
            // Nothing is sent yet: the buffer is far below CHUNK_SIZE.
            w.finish().expect("finish should succeed");
        })
        .await
        .expect("writer task should not panic");

        let body: Vec<u8> = drain(&mut rx).concat();
        assert_eq!(body, b"tail", "finish must flush the partial block");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn oversized_content_is_split_and_fully_delivered() {
        let total = ChannelWriter::CHUNK_SIZE * 2 + 7;
        let (tx, mut rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(64);
        tokio::task::spawn_blocking(move || {
            let mut w = ChannelWriter::new(tx);
            for _ in 0..total {
                w.write_all(b"y").expect("write should succeed");
            }
            w.finish().expect("finish should succeed");
        })
        .await
        .expect("writer task should not panic");

        let chunks = drain(&mut rx);
        assert!(
            chunks.len() > 1,
            "content past CHUNK_SIZE should stream as multiple chunks, got {}",
            chunks.len()
        );
        assert_eq!(
            chunks.concat().len(),
            total,
            "every byte must survive the split"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn write_reports_broken_pipe_once_the_client_is_gone() {
        let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(4);
        drop(rx);
        let err = tokio::task::spawn_blocking(move || {
            let mut w = ChannelWriter::new(tx);
            // Exceed CHUNK_SIZE so the write actually attempts a send.
            let payload = vec![b'z'; ChannelWriter::CHUNK_SIZE + 1];
            w.write_all(&payload).err().map(|e| e.kind())
        })
        .await
        .expect("writer task should not panic");

        assert_eq!(
            err,
            Some(std::io::ErrorKind::BrokenPipe),
            "a disconnected client should surface as BrokenPipe, not a silent success"
        );
    }
}

// ─── Core execution helpers ───────────────────────────────────────────────────

/// Execute a SPARQL query scoped to graphs accessible by the caller.
///
/// For unauthenticated requests, only graphs in public datasets are queryable.
/// For authenticated requests, graphs from accessible datasets are included.
/// Any prefix labels found in `query` that lack a `PREFIX` declaration are
/// looked up in the [`PrefixRegistry`] and prepended before the query reaches
/// the store engine.
async fn execute_query(
    state: &AppState,
    user: Option<&AuthenticatedUser>,
    query: &str,
    accept: &str,
    entailment: Option<&str>,
    entailment_dataset: Option<&str>,
    protocol: &ProtocolDataset,
) -> Result<Response, AppError> {
    debug!("Executing query, Accept: {}", accept);

    // Scope query dataset to graphs the caller can access.
    let user_id = user.map(|u| u.user_id.as_str());
    let cached_graphs = state
        .auth_db
        .get_accessible_graph_iris_cached(user_id)
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let mut accessible = cached_graphs.0.clone();
    let all_registered = &cached_graphs.1;

    // Merge in any extra graphs granted via the named-graph ACL table.
    if let Some(u) = user {
        match state
            .auth_db
            .get_graph_acl_readable_iris(&u.user_id, u.role.as_str())
        {
            Ok(acl_iris) => {
                for iri in acl_iris {
                    accessible.insert(iri);
                }
            }
            Err(e) => debug!("graph_acl lookup failed: {e}"),
        }
    } else {
        // Unauthenticated — include graphs with public graph_acl grants
        if let Ok(acl_iris) = state.auth_db.get_graph_acl_readable_iris("", "public") {
            for iri in acl_iris {
                accessible.insert(iri);
            }
        }
    }

    let is_admin = user.map(|u| u.is_admin()).unwrap_or(false);

    // Full-text preprocessing: `text:search` expansion + CONTAINS/STRSTARTS
    // push-down (text-search feature). It rewrites the caller's query before the
    // dataset is set below, and is handed the readable graph set so index hits
    // obey the same read boundary. Admins read every registered graph.
    #[cfg(feature = "text-search")]
    let query_after_text_search: String;
    #[cfg(feature = "text-search")]
    let query = {
        let scope = crate::text_search::sparql_fn::graph_scope(
            is_admin,
            std::sync::Arc::new(accessible.clone()),
        );
        query_after_text_search = state.apply_text_search(query, scope).await?;
        &query_after_text_search as &str
    };

    // Entailment: a dataset's own entailment graph (`entailment_dataset`, regime
    // from the parameter or the dataset's configuration), else the shared
    // `urn:entailment:<regime>` graph, joins the default graph (below). Several
    // default graphs make it their RDF merge, a set (vendored spareval), so a
    // triple both asserted and derived is one answer, not two.
    // Whether the regime is OWL 2 QL: its blank nodes are then rewritten
    // existentially over the TBox (see below).
    let mut ql_existentials = false;
    // Whether a regime applies: its literal constants then match by value
    // (D-entailment, `reasoning::value_match`).
    let mut match_values = false;
    let entailment_graph: Option<String> = if let Some(ds_id) = entailment_dataset {
        let ds = state
            .auth_db
            .get_dataset(ds_id)
            .map_err(|e| AppError::Internal(e.to_string()))?
            .ok_or_else(|| AppError::NotFound(format!("Dataset '{ds_id}' not found")))?;
        if !state
            .auth_db
            .can_access_dataset(user_id, &ds)
            .unwrap_or(false)
        {
            return Err(AppError::NotFound(format!("Dataset '{ds_id}' not found")));
        }
        // The regime: the parameter, else the dataset's configuration in
        // `materialize` mode. Without either, the graph the dataset's stored
        // SWRL rules write to, when they wrote anything; a dataset with
        // neither makes the parameter a no-op, so a client can always send it.
        let regime = match entailment {
            Some(r) => Some(r.to_string()),
            None => crate::entailment::config(&state.auth_db, ds_id)
                .ok()
                .flatten()
                .filter(|c| c.mode == "materialize")
                .map(|c| c.regime),
        };
        match regime {
            Some(r) if !crate::entailment::REGIMES.contains(&r.as_str()) => {
                return Err(AppError::BadRequest(format!(
                    "unknown entailment regime `{r}`"
                )));
            }
            Some(r) => {
                ql_existentials = r == "owl2-ql";
                match_values = true;
                Some(crate::entailment::dataset_entailment_graph(&r, ds_id))
            }
            None => {
                let rules_graph = crate::entailment::dataset_rules_graph(ds_id);
                (state
                    .store
                    .graph_count_cached(Some(&rules_graph))
                    .unwrap_or(0)
                    > 0)
                .then_some(rules_graph)
            }
        }
    } else if let Some(regime) = entailment {
        ql_existentials = regime == "owl2-ql";
        match_values = crate::entailment::REGIMES.contains(&regime);
        match regime {
            "rdfs" => Some(crate::reasoning::common::RDFS_ENTAILMENT_GRAPH.to_string()),
            "owl2-rl" => Some(crate::reasoning::common::OWL2_RL_ENTAILMENT_GRAPH.to_string()),
            "owl2-el" => Some(crate::reasoning::common::OWL2_EL_ENTAILMENT_GRAPH.to_string()),
            "owl2-ql" => Some(crate::reasoning::common::OWL2_QL_ENTAILMENT_GRAPH.to_string()),
            // Advertised in the OpenAPI spec and in docs/owl2-dl.md, but this
            // arm was missing: `?entailment=owl2-dl` fell through to `_ => None`
            // and the query silently ran with no entailment graph at all.
            "owl2-dl" => Some(crate::reasoning::common::OWL2_DL_ENTAILMENT_GRAPH.to_string()),
            _ => None,
        }
    } else {
        None
    };
    let match_values = match_values && entailment_graph.is_some();
    let resolved = resolve_prefixes(state, query).await;
    let query = resolved.as_deref().unwrap_or(query);

    // The query's RDF dataset (SPARQL 1.1 §13; Protocol §2.1.4), set on the parsed
    // query rather than spliced into its text (see [`scope_query_dataset`]):
    // `default-graph-uri` / `named-graph-uri` replace the query's own `FROM` /
    // `FROM NAMED`; whichever names a dataset keeps its meaning, confined to the
    // graphs the caller may read (admins: any graph); only a request naming no
    // dataset gets the union of the readable graphs (every registered graph,
    // for an admin) as its default graph. The server-owned entailment graph
    // joins the default graph. This store keeps its data in named graphs, so
    // a plain `?s ?p ?o` still sees it.
    let read_scope = if is_admin {
        ReadScope::Everything {
            registered: all_registered,
        }
    } else {
        ReadScope::Within(&accessible)
    };
    let effective_query_str = match scope_query_dataset(
        query,
        read_scope,
        Some(protocol),
        entailment_graph.as_deref(),
    ) {
        Some(scoped) => scoped,
        // Not parseable by our parser: the store will reject it too. Scope the
        // text the old way, so nothing reaches the store unscoped (the guard
        // below still checks it) — but a dataset given through the protocol
        // cannot be honoured on text we cannot parse.
        None if !protocol.is_empty() => return Err(AppError::BadRequest(
            "the query does not parse, so default-graph-uri / named-graph-uri cannot be applied"
                .to_string(),
        )),
        None if is_admin => query.to_string(),
        None => scope_query_to_authorized_text(query, &accessible),
    };

    // Fail-closed read boundary (non-admins only): parse the exact text about
    // to reach the store and refuse it unless its dataset names only graphs the
    // caller may read (plus the server-owned entailment graph). Runs before the
    // query reaches the store, so an out-of-scope graph is a 403, never a read.
    // Admins may read every graph. See [`ensure_query_within_scope`].
    if !is_admin {
        let mut allowed = accessible;
        if let Some(iri) = &entailment_graph {
            allowed.insert(iri.clone());
        }
        ensure_query_within_scope(&effective_query_str, &allowed)?;
    }

    // M-1: Enforce a configurable SPARQL query timeout to prevent runaway queries.
    let timeout = std::time::Duration::from_secs(state.query_timeout_secs);

    // Run query execution + serialisation inside spawn_blocking: both are CPU-bound
    // synchronous operations that would stall the Tokio async runtime if left on it.
    // The store is Arc-backed and clones cheaply.
    //
    // Serialisation streams through a bounded mpsc channel so the response body
    // is not buffered in memory — large CONSTRUCT/DESCRIBE results no longer
    // produce multi-MB allocations before the first byte is sent.
    let store = state.store.clone();
    let accept_owned = accept.to_string();
    let (ct_tx, ct_rx) = oneshot::channel::<Result<&'static str, AppError>>();
    let (chunk_tx, chunk_rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(8);

    let federated_identity = user.and_then(|u| crate::federation::identity_for(state, &u.user_id));
    let source_caller =
        crate::sources::virtual_source::SourceCaller::for_request(&state.auth_db, user);
    let cancel = oxigraph::sparql::CancellationToken::new();
    let cancel_eval = cancel.clone();
    tokio::task::spawn_blocking(move || {
        // SERVICE clauses evaluated inside this query act for the caller.
        let _identity = crate::federation::IdentityGuard::set(federated_identity);
        let _source_caller =
            crate::sources::virtual_source::SourceCallerGuard::set(Some(source_caller));
        // OWL 2 QL: the materialised graph answers every atom over named
        // individuals; blank nodes may also stand for the anonymous elements
        // the TBox's existentials imply, so those parts are rewritten. The
        // rewriting reads only the graphs the (already scoped) query reads.
        #[cfg(feature = "owl2-ql")]
        let effective_query_str = if ql_existentials {
            match crate::reasoning::owl2_ql::rewrite_existentials(&store, &effective_query_str) {
                Ok(Some(rewritten)) => rewritten,
                Ok(None) => effective_query_str,
                Err(e) => {
                    let _ = ct_tx.send(Err(AppError::Internal(e.to_string())));
                    return;
                }
            }
        } else {
            effective_query_str
        };
        #[cfg(not(feature = "owl2-ql"))]
        let _ = ql_existentials;
        #[cfg(feature = "rdfs-entailment")]
        let effective_query_str = if match_values {
            crate::reasoning::value_match::rewrite(&effective_query_str, None)
                .unwrap_or(effective_query_str)
        } else {
            effective_query_str
        };
        #[cfg(not(feature = "rdfs-entailment"))]
        let _ = match_values;
        let results = match store.query_cancellable(&effective_query_str, Some(&cancel_eval)) {
            Ok(r) => r,
            Err(e) => {
                // Preserve `From<StoreError> for AppError` so syntax errors
                // surface as 4xx (and don't leak internal library names).
                let _ = ct_tx.send(Err(AppError::from(e)));
                return;
            }
        };

        // Determine the response format from the result kind without consuming it.
        enum Mode {
            Tabular(ResultFormat),
            Graph(GraphFormat),
        }
        let mode = match &results {
            oxigraph::sparql::QueryResults::Solutions(_)
            | oxigraph::sparql::QueryResults::Boolean(_) => {
                Mode::Tabular(negotiate_result_format(&accept_owned))
            }
            oxigraph::sparql::QueryResults::Graph(_) => {
                Mode::Graph(negotiate_graph_format(&accept_owned))
            }
        };
        let content_type = match mode {
            Mode::Tabular(f) => f.content_type(),
            Mode::Graph(f) => f.content_type(),
        };
        // Headers go out before serialisation begins; any subsequent failure
        // surfaces as a truncated stream (no way to flip a 200 to a 500).
        if ct_tx.send(Ok(content_type)).is_err() {
            return;
        }

        let mut writer = ChannelWriter::new(chunk_tx.clone());
        let result = match mode {
            Mode::Tabular(f) => serialize_results_to(results, f, &mut writer),
            Mode::Graph(f) => serialize_graph_to(results, f, &mut writer),
        };
        // Emit the tail of the buffered stream before reporting success —
        // otherwise every response loses the bytes since the last full chunk.
        let result = result.and_then(|()| writer.finish().map_err(|e| e.to_string()));
        if let Err(msg) = result {
            let _ = chunk_tx.blocking_send(Err(std::io::Error::other(msg)));
        }
    });

    // M-1: Apply the configured query timeout to the time-to-first-byte
    // (i.e. parsing + planning + first row). Once the body is streaming, the
    // response is committed and the client controls how long it reads for.
    // Until then, a timeout or a client that goes away cancels the evaluation.
    let pending = CancelOnDrop::new(cancel);
    let content_type = tokio::time::timeout(timeout, ct_rx)
        .await
        .map_err(|_| AppError::BadRequest("Query execution timed out".to_string()))?
        .map_err(|_| AppError::Internal("Query task aborted".to_string()))??;
    pending.disarm();

    let body = axum::body::Body::from_stream(receiver_stream(chunk_rx));
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, content_type)
        .body(body)
        .unwrap())
}

/// Execute a SPARQL UPDATE, auto-resolving undeclared prefixes via prefix.cc.
///
/// H-1: Before executing, the update is parsed to extract all target named
/// graph IRIs. `require_graph_write` is called for each one so that the
/// graph-level ACL is enforced for SPARQL UPDATE the same way it is for
/// the Graph Store Protocol PUT/POST/DELETE endpoints.
/// Set the protocol's `using-graph-uri` / `using-named-graph-uri` dataset on
/// every `DELETE` / `INSERT … WHERE` operation of `update`. `400` when an
/// operation already names one (`USING`, `USING NAMED`, or `WITH`, which the
/// parser records the same way), as SPARQL 1.1 Protocol §2.2.3 requires.
fn apply_update_protocol_dataset(
    update: &mut spargebra::Update,
    using: &ProtocolDataset,
) -> Result<(), AppError> {
    use spargebra::term::NamedNode;
    let nodes = |list: &[String]| -> Vec<NamedNode> {
        list.iter()
            .map(|g| NamedNode::new_unchecked(g.clone()))
            .collect()
    };
    for op in &mut update.operations {
        if let GraphUpdateOperation::DeleteInsert {
            using: op_using, ..
        } = op
        {
            if op_using.is_some() {
                return Err(AppError::BadRequest(
                    "using-graph-uri / using-named-graph-uri cannot be combined with an \
                     operation that has its own USING, USING NAMED or WITH clause"
                        .to_string(),
                ));
            }
            *op_using = Some(spargebra::algebra::QueryDataset {
                default: nodes(&using.default),
                named: Some(nodes(&using.named)),
            });
        }
    }
    Ok(())
}

pub(crate) async fn execute_update(
    state: &AppState,
    user: Option<&AuthenticatedUser>,
    update: &str,
    message: Option<&str>,
    using: &ProtocolDataset,
) -> Result<Response, AppError> {
    debug!("Executing update");

    let effective_update = resolve_prefixes(state, update).await;
    let mut effective_str = effective_update.as_deref().unwrap_or(update).to_string();

    // Parse with spargebra to extract target graph IRIs for ACL checking.
    let mut parsed = crate::sparql::parser()
        .parse_update(&effective_str)
        .map_err(|e| AppError::BadRequest(format!("Invalid SPARQL UPDATE: {}", e)))?;

    // `using-graph-uri` / `using-named-graph-uri` (SPARQL 1.1 Protocol §2.2.3):
    // the RDF dataset of every `DELETE` / `INSERT … WHERE` operation, set on the
    // parsed request (and so seen by the read-side ACL check below). Combining
    // them with an operation's own `USING`, `USING NAMED` or `WITH` is an error.
    if !using.is_empty() {
        apply_update_protocol_dataset(&mut parsed, using)?;
        effective_str = parsed.to_string();
    }
    let effective_str = effective_str.as_str();

    // M-8: Enforce API token write scope — read-only tokens may not perform SPARQL UPDATE.
    if let Some(u) = user {
        if !u.write_access && !u.is_admin() {
            return Err(AppError::Unauthorized(
                "This API token does not have write scope".to_string(),
            ));
        }
    }

    // H-1: enforce the per-graph ACL on BOTH the write targets and the WHERE/USING
    // read side, and admin-gate variable-graph / SERVICE / all-graph operations.
    let authorized = authorize_update(state, user, &parsed)?;
    let guarded;
    let effective_str = if keep_variable_graph_writes_off_system_graphs(&mut parsed) {
        guarded = parsed.to_string();
        guarded.as_str()
    } else {
        effective_str
    };
    let (graph_iris, requires_admin) = (authorized.write_iris, authorized.requires_admin);
    // A write into a model version's graph: its licence record stops calling
    // the content unchanged before the write runs.
    mark_model_versions_written(state, &authorized.model_versions)?;

    // M-5: Use targeted graph index update (only re-count affected graphs).
    // W4-21: Wrap in a configurable timeout to abort runaway UPDATE operations.
    let effective = effective_str.to_string();
    let store = state.store.clone();
    let affected = graph_iris.clone();
    let ldes = {
        let st = state.clone();
        let gs = graph_iris.clone();
        tokio::task::spawn_blocking(move || crate::ldes::capture::Capture::begin(&st, &gs))
            .await
            .unwrap_or(crate::ldes::capture::Capture::Rows(Vec::new()))
    };
    let timeout = std::time::Duration::from_secs(state.query_timeout_secs);
    let stamp = crate::commit_log::CommitStamp::new(&state.base_url);
    let ctx = crate::server::write_effects::context(
        state,
        user,
        crate::commit_log::CommitKind::Sparql,
        &stamp,
    );
    // A write whose graphs could not be named before it ran: the model copies
    // a check vouched for are re-checked after it. The re-check runs in the
    // write's own blocking task, right after the write: that task cannot be
    // cancelled and commits even when this request stops waiting (the timeout
    // below, a client that goes away), so the re-check runs whenever the write
    // did. The result is handed over before the re-check, which therefore does
    // not count toward the timeout.
    let reverify = authorized.writes_unnamed_graphs;
    // Writer-pays text-index maintenance (below) for an update whose graphs
    // are named: the write runs under a claim, so the store's search journal
    // leaves it to this handler — and gets it back if the handler never gets
    // that far (a timeout drops the claim, which then publishes the write).
    // Any other update is left to the journal outright.
    let claim_index = !(requires_admin || graph_iris.is_empty());
    let st = state.clone();
    let source_caller =
        crate::sources::virtual_source::SourceCaller::for_request(&state.auth_db, user);
    let (result_tx, result_rx) = oneshot::channel();
    let write = tokio::task::spawn_blocking(move || {
        let claim = claim_index.then(|| store.claim_search_index());
        let result = {
            let _ctx = crate::store::changes::WriteContextGuard::set(ctx);
            // A SERVICE in the WHERE clause (admin only, see
            // `authorize_update`) acts for the caller.
            let _source_caller =
                crate::sources::virtual_source::SourceCallerGuard::set(Some(source_caller));
            let run = || store.update_targeted_delta(&effective, &affected, requires_admin);
            match &claim {
                Some(claim) => claim.run(run),
                None => run(),
            }
        };
        // A replica refuses every write before anything is written.
        let may_have_written =
            !matches!(result, Err(crate::store::engine::StoreError::ReadOnly(_)));
        let _ = result_tx.send((result, claim));
        if reverify && may_have_written {
            reverify_model_copies_after_write(&st);
        }
    });
    let (result, claim) = tokio::time::timeout(timeout, result_rx)
        .await
        .map_err(|_| {
            // Only the wait ends here: the write cannot be cancelled.
            AppError::BadRequest(
                "Update execution timed out: the server stopped waiting for it, but an update \
                 cannot be cancelled once it runs and may still complete; check the data before \
                 running it again"
                    .to_string(),
            )
        })?
        .map_err(|_| AppError::Internal("the update task ended without a result".to_string()))?;
    let delta = result.map_err(|e| match e {
        // A replica refuses every write: 503, not a client error.
        crate::store::engine::StoreError::ReadOnly(_) => AppError::from(e),
        other => AppError::BadRequest(other.to_string()),
    })?;
    if reverify {
        // Answer once the re-check is done, so a read right after this
        // response sees the records it marked.
        let _ = write.await;
    }
    // What the change log recorded of this write (nothing when it is off).
    let written = crate::server::write_effects::Written::read(state, &stamp);
    // Writer-pays text-index maintenance: a ground update (INSERT DATA /
    // DELETE DATA) knows its exact quads, so just those documents change; so
    // does any update the change log recorded in full; any other update with
    // known target graphs refreshes exactly those. A variable-graph /
    // default-graph / admin wildcard update ran unclaimed: the store's search
    // journal recorded what it touched, and the next search catches up on it.
    #[cfg(feature = "text-search")]
    if let Some(claim) = claim {
        let st = state.clone();
        let graphs = graph_iris.clone();
        let w = written.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if !w.sync_text_index(&st, &graphs) {
                match delta {
                    Some((inserted, deleted)) => {
                        st.text_index_apply_delta(&inserted, &deleted, &graphs)
                    }
                    None => st.refresh_text_index_graphs(&graphs),
                }
            }
            claim.handled();
        })
        .await;
    }
    #[cfg(not(feature = "text-search"))]
    let _ = (delta, claim);

    {
        let st = state.clone();
        let ent_graphs: Vec<String> = graph_iris.clone();
        let w = written.clone();
        let _ = tokio::task::spawn_blocking(move || {
            ldes.finish(&st, &w.rows);
            w.entailment(&st, &ent_graphs);
        })
        .await;
    }
    {
        use crate::auth::audit::{AuditEventBuilder, AuditEventType, AuditOutcome};
        let mut b = AuditEventBuilder::new(AuditEventType::SparqlUpdate, AuditOutcome::Success)
            .details(serde_json::json!({
                "graphs": graph_iris,
                "requires_admin": requires_admin,
                "message": message,
            }));
        if let Some(u) = user {
            b.actor_id = Some(u.user_id.clone());
            b.actor_role = Some(u.role.as_str().to_string());
        }
        state.audit.log(b);
    }

    // Record the update in the linked-data provenance trail, keyed by the graphs
    // it touched (so it surfaces on dataset pages), pointing at its rows in the
    // change log. Best-effort.
    if !graph_iris.is_empty() {
        crate::commit_log::record_stamped(
            &state.store,
            &state.base_url,
            &stamp,
            crate::commit_log::CommitKind::Sparql,
            message.unwrap_or("SPARQL update"),
            user.map(|u| u.user_id.as_str()),
            None,
            graph_iris.clone(),
            0,
            0,
            None,
        );
    }

    Ok(with_ack(state, StatusCode::NO_CONTENT.into_response()))
}

/// Graph access a SPARQL UPDATE performs, resolved for per-graph ACL enforcement.
///
/// H-1 (hardened): the previous implementation collected only ground `NamedNode`
/// *write* targets, so an UPDATE whose graph was a variable (`GRAPH ?g { … }`)
/// produced an empty target list and bypassed the ACL loop entirely, and the
/// `WHERE`/`USING` *read* side was never checked at all. That let any writer
/// rewrite/delete every graph (`DELETE { GRAPH ?g {…} } WHERE { GRAPH ?g {…} }`)
/// or copy data out of graphs they cannot read
/// (`INSERT { GRAPH <mine> {…} } WHERE { GRAPH <victim> {…} }`). This captures
/// the full picture so both sides are authorized.
#[derive(Default)]
struct UpdateGraphAccess {
    /// Ground named graphs the update writes to.
    write_iris: std::collections::BTreeSet<String>,
    /// Ground named graphs the update reads (`GRAPH <iri>` in WHERE, or `USING`).
    read_iris: std::collections::BTreeSet<String>,
    /// CLEAR/DROP targeting ALL or NAMED graphs — affects every graph; admin only.
    requires_admin: bool,
    /// A variable graph target/source (`GRAPH ?g`) or a `SERVICE` clause: the set
    /// of affected graphs cannot be bounded statically, so the operation is
    /// restricted to admins (non-admins must name explicit graphs).
    unscoped: bool,
    /// A variable graph in a DELETE/INSERT template: the graphs the update
    /// WRITES cannot be named before it runs (a variable graph read only in
    /// the WHERE clause leaves every write target named).
    unnamed_write: bool,
}

/// Recursively collect the named graphs a `WHERE` pattern reads, flagging a
/// variable `GRAPH ?g` block or a `SERVICE` call as unscoped. Default-graph leaf
/// reads (`Bgp`/`Path`/`Values` outside any `GRAPH`) are harmless here: the store
/// keeps all data in named graphs and the engine uses a non-union default graph.
/// The patterns inside `EXISTS` / `NOT EXISTS` expressions are reads too: a
/// `FILTER EXISTS { GRAPH <g> {…} }` learns whether `<g>` holds a triple.
fn collect_where_graph_access(p: &spargebra::algebra::GraphPattern, acc: &mut UpdateGraphAccess) {
    use spargebra::algebra::GraphPattern as GP;
    for inner in crate::sparql::exists_patterns(p) {
        collect_where_graph_access(inner, acc);
    }
    match p {
        GP::Graph { name, inner } => {
            match name {
                NamedNodePattern::NamedNode(nn) => {
                    acc.read_iris.insert(nn.as_str().to_string());
                }
                NamedNodePattern::Variable(_) => acc.unscoped = true,
            }
            collect_where_graph_access(inner, acc);
        }
        GP::Service { inner, .. } => {
            // Federated read — cannot be bounded to the caller's grants.
            acc.unscoped = true;
            collect_where_graph_access(inner, acc);
        }
        GP::Bgp { .. } | GP::Path { .. } | GP::Values { .. } => {}
        GP::Join { left, right, .. }
        | GP::Lateral { left, right, .. }
        | GP::Union { left, right, .. }
        | GP::Minus { left, right, .. }
        | GP::LeftJoin { left, right, .. } => {
            collect_where_graph_access(left, acc);
            collect_where_graph_access(right, acc);
        }
        GP::Filter { inner, .. }
        | GP::Extend { inner, .. }
        | GP::OrderBy { inner, .. }
        | GP::Project { inner, .. }
        | GP::Distinct { inner, .. }
        | GP::Reduced { inner, .. }
        | GP::Slice { inner, .. }
        | GP::Group { inner, .. } => collect_where_graph_access(inner, acc),
    }
}

/// Analyse a SPARQL UPDATE for the graphs it reads and writes so the per-graph
/// ACL can be enforced on both sides (H-1).
fn analyze_update_graph_access(update: &spargebra::Update) -> UpdateGraphAccess {
    let mut acc = UpdateGraphAccess::default();

    for op in &update.operations {
        match op {
            GraphUpdateOperation::InsertData { data } => {
                for quad in data {
                    if let GraphName::NamedNode(nn) = &quad.graph_name {
                        acc.write_iris.insert(nn.as_str().to_string());
                    }
                }
            }
            GraphUpdateOperation::DeleteData { data } => {
                for quad in data {
                    if let GraphName::NamedNode(nn) = &quad.graph_name {
                        acc.write_iris.insert(nn.as_str().to_string());
                    }
                }
            }
            GraphUpdateOperation::DeleteInsert {
                delete,
                insert,
                using,
                pattern,
            } => {
                // `USING`/`WITH` sets the default graph(s) the templates write to
                // and the WHERE reads from. Collect them as reads, and remember
                // them to resolve any `DefaultGraph`-targeted template below.
                let using_default: Vec<String> = using
                    .as_ref()
                    .map(|d| d.default.iter().map(|n| n.as_str().to_string()).collect())
                    .unwrap_or_default();
                if let Some(d) = using {
                    for nn in &d.default {
                        acc.read_iris.insert(nn.as_str().to_string());
                    }
                    if let Some(named) = &d.named {
                        for nn in named {
                            acc.read_iris.insert(nn.as_str().to_string());
                        }
                    }
                }
                for graph_name in delete
                    .iter()
                    .map(|q| &q.graph_name)
                    .chain(insert.iter().map(|q| &q.graph_name))
                {
                    match graph_name {
                        GraphNamePattern::NamedNode(nn) => {
                            acc.write_iris.insert(nn.as_str().to_string());
                        }
                        GraphNamePattern::Variable(_) => {
                            acc.unscoped = true;
                            acc.unnamed_write = true;
                        }
                        GraphNamePattern::DefaultGraph => {
                            // Resolves to the WITH/USING default graph(s); with no
                            // USING it is the unnamed default graph (allowed, like a
                            // Graph Store write with no `graph` param).
                            for iri in &using_default {
                                acc.write_iris.insert(iri.clone());
                            }
                        }
                    }
                }
                collect_where_graph_access(pattern, &mut acc);
            }
            GraphUpdateOperation::Load { destination, .. } => {
                if let GraphName::NamedNode(nn) = destination {
                    acc.write_iris.insert(nn.as_str().to_string());
                }
            }
            GraphUpdateOperation::Clear { graph, .. }
            | GraphUpdateOperation::Drop { graph, .. } => match graph {
                GraphTarget::NamedNode(nn) => {
                    acc.write_iris.insert(nn.as_str().to_string());
                }
                GraphTarget::NamedGraphs | GraphTarget::AllGraphs => {
                    acc.requires_admin = true;
                }
                GraphTarget::DefaultGraph => {}
            },
            GraphUpdateOperation::Create { graph, .. } => {
                acc.write_iris.insert(graph.as_str().to_string());
            }
        }
    }

    acc
}

/// Compute the set of named-graph IRIs `user` may READ, combining dataset-access
/// visibility with explicit `graph_acl` read grants — the exact set the query
/// path scopes to (see [`execute_query`]). Used to authorize the read
/// (`WHERE`/`USING`) side of SPARQL UPDATEs so a writer cannot copy data out of
/// graphs they cannot read.
pub(crate) fn accessible_read_graphs(
    state: &AppState,
    user: Option<&AuthenticatedUser>,
) -> Result<std::collections::HashSet<String>, AppError> {
    crate::auth::acl::readable_graph_iris(
        &state.auth_db,
        user.map(|u| (u.user_id.as_str(), u.role.as_str())),
    )
    .map_err(|e| AppError::Internal(e.to_string()))
}

/// What [`authorize_update`] found a SPARQL UPDATE may do.
struct AuthorizedUpdate {
    /// Ground write-target IRIs (for index recount, audit, and provenance).
    write_iris: Vec<String>,
    /// An all-graph operation (CLEAR/DROP ALL or NAMED).
    requires_admin: bool,
    /// The update writes graphs that cannot be named before it runs (a
    /// variable graph in a DELETE/INSERT template, CLEAR/DROP ALL or NAMED):
    /// admin only, and followed by a re-check of the model copies a check
    /// vouched for, since no guard could look at those graphs beforehand.
    writes_unnamed_graphs: bool,
    /// Model versions with a licence record among the write targets, to mark
    /// as possibly modified before the write runs.
    model_versions: Vec<crate::data_models::registry::AttributedVersion>,
}

/// Enforce the per-graph ACL for both the write and read side of a parsed
/// SPARQL UPDATE (H-1), and the model registry's guard on each ground write
/// target (a version whose licence allows no altered copies is refused).
fn authorize_update(
    state: &AppState,
    user: Option<&AuthenticatedUser>,
    parsed: &spargebra::Update,
) -> Result<AuthorizedUpdate, AppError> {
    let access = analyze_update_graph_access(parsed);
    let is_admin = user.map(|u| u.is_admin()).unwrap_or(false);

    // All-graph operations (CLEAR ALL / DROP ALL / …NAMED) require admin.
    if access.requires_admin && !is_admin {
        return Err(AppError::Unauthorized(
            "Clearing or dropping all graphs requires admin privileges".to_string(),
        ));
    }

    // H-1: a variable graph target/source (`GRAPH ?g`) or a SERVICE clause cannot
    // be bounded to the caller's grants, so it is admin-only. This closes the
    // `DELETE { GRAPH ?g {…} } WHERE { GRAPH ?g {…} }` whole-store rewrite.
    if access.unscoped && !is_admin {
        return Err(AppError::Forbidden(
            "SPARQL UPDATE with a variable graph target/source or a SERVICE clause requires \
             admin privileges; name the explicit graphs you have access to instead"
                .to_string(),
        ));
    }

    // Write permission for every ground target graph.
    let mut model_versions = Vec::new();
    for iri in &access.write_iris {
        if let Some(v) = require_graph_write_for(state, user, Some(iri.as_str()))? {
            model_versions.push(v);
        }
    }

    // H-1: read permission for every ground graph the WHERE/USING reads. Prevents
    // exfiltration via `INSERT { GRAPH <mine> {…} } WHERE { GRAPH <victim> {…} }`.
    if !is_admin && !access.read_iris.is_empty() {
        let readable = accessible_read_graphs(state, user)?;
        for iri in &access.read_iris {
            if !readable.contains(iri.as_str()) {
                return Err(AppError::Forbidden(format!(
                    "Read access denied for graph <{iri}> referenced in the UPDATE WHERE/USING clause"
                )));
            }
        }
    }

    Ok(AuthorizedUpdate {
        write_iris: access.write_iris.into_iter().collect(),
        requires_admin: access.requires_admin,
        writes_unnamed_graphs: access.requires_admin || access.unnamed_write,
        model_versions,
    })
}

/// Keep a DELETE/INSERT whose template writes a variable graph (an admin's
/// store-wide rewrite, the only kind [`authorize_update`] lets through) out
/// of the system-managed statement-provenance graphs: its WHERE clause gains
/// `FILTER(!BOUND(?g) || !STRSTARTS(STR(?g), "urn:ots:statement-provenance:"))`
/// for each such variable, so no solution binds one of them (#533). Named
/// targets are refused before the update runs ([`require_graph_write_for`]);
/// `CLEAR`/`DROP ALL` and `NAMED`, which wipe the store, wipe these graphs
/// with everything else. Returns whether `update` changed.
fn keep_variable_graph_writes_off_system_graphs(update: &mut spargebra::Update) -> bool {
    use spargebra::algebra::{Expression, Function, GraphPattern};
    let mut changed = false;
    for op in &mut update.operations {
        let GraphUpdateOperation::DeleteInsert {
            delete,
            insert,
            pattern,
            ..
        } = op
        else {
            continue;
        };
        let mut vars: Vec<spargebra::term::Variable> = Vec::new();
        for g in delete
            .iter()
            .map(|q| &q.graph_name)
            .chain(insert.iter().map(|q| &q.graph_name))
        {
            if let GraphNamePattern::Variable(v) = g {
                if !vars.contains(v) {
                    vars.push(v.clone());
                }
            }
        }
        for v in vars {
            let outside = Expression::Not(Box::new(Expression::FunctionCall(
                Function::StrStarts,
                vec![
                    Expression::FunctionCall(Function::Str, vec![Expression::Variable(v.clone())]),
                    Expression::Literal(spargebra::term::Literal::new_simple_literal(
                        "urn:ots:statement-provenance:",
                    )),
                ],
            )));
            let expr = Expression::Or(
                Box::new(Expression::Not(Box::new(Expression::Bound(v)))),
                Box::new(outside),
            );
            let inner = std::mem::replace(pattern.as_mut(), GraphPattern::Bgp { patterns: vec![] });
            **pattern = GraphPattern::Filter {
                expr,
                inner: Box::new(inner),
            };
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod update_graph_access_tests {
    use super::analyze_update_graph_access;

    fn access(update: &str) -> super::UpdateGraphAccess {
        analyze_update_graph_access(&spargebra::SparqlParser::new().parse_update(update).unwrap())
    }

    /// Only a write whose graphs cannot be named before it runs is followed by
    /// the re-check of the checked model copies: a variable graph in a
    /// DELETE/INSERT template (`DELETE WHERE` included), or CLEAR/DROP ALL or
    /// NAMED. A variable graph read only in the WHERE clause leaves every
    /// write target named, and each of those went through the write guard.
    #[test]
    fn only_writes_into_unnamed_graphs_need_the_recheck() {
        let a = access("INSERT { GRAPH <urn:mine> { ?s ?p ?o } } WHERE { GRAPH ?g { ?s ?p ?o } }");
        assert!(a.unscoped, "admin only: the read side is unbounded");
        assert!(!a.unnamed_write && !a.requires_admin);
        assert!(a.write_iris.contains("urn:mine"));

        for update in [
            "INSERT { GRAPH ?g { ?s <urn:p> 1 } } WHERE { GRAPH ?g { ?s ?p ?o } }",
            "DELETE { GRAPH ?g { ?s ?p ?o } } WHERE { GRAPH ?g { ?s ?p ?o } }",
            "DELETE WHERE { GRAPH ?g { ?s <urn:p> ?o } }",
        ] {
            let a = access(update);
            assert!(a.unnamed_write && a.unscoped, "{update}");
        }
        for update in ["CLEAR ALL", "DROP NAMED", "CLEAR SILENT ALL"] {
            let a = access(update);
            assert!(a.requires_admin && !a.unnamed_write, "{update}");
        }
        for update in [
            "INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 1 } }",
            "WITH <urn:g> DELETE { ?s ?p ?o } WHERE { ?s ?p ?o }",
            "CLEAR GRAPH <urn:g>",
            "COPY <urn:a> TO <urn:b>",
        ] {
            let a = access(update);
            assert!(!a.unnamed_write && !a.requires_admin, "{update}");
        }
    }
    /// A graph named only inside an EXISTS is read like any other, and a
    /// variable graph or a SERVICE inside one is as unbounded as outside.
    #[test]
    fn graphs_inside_exists_are_reads() {
        let a = access(
            "INSERT { GRAPH <urn:mine> { <urn:s> <urn:p> 1 } } WHERE { \
             FILTER NOT EXISTS { GRAPH <urn:secret> { ?s ?p ?o } } }",
        );
        assert!(a.read_iris.contains("urn:secret") && !a.unscoped);
        let a = access(
            "INSERT { GRAPH <urn:mine> { <urn:s> <urn:p> ?x } } WHERE { \
             BIND(EXISTS { GRAPH ?g { ?s ?p ?o } } AS ?x) }",
        );
        assert!(a.unscoped, "a variable graph inside EXISTS");
        let a = access(
            "INSERT { GRAPH <urn:mine> { <urn:s> <urn:p> 1 } } WHERE { \
             FILTER EXISTS { SERVICE <urn:source:x> { ?s ?p ?o } } }",
        );
        assert!(a.unscoped, "a SERVICE inside EXISTS");
    }
}

// ─── Batch SPARQL UPDATE ──────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct BatchUpdateRequest {
    updates: Vec<String>,
}

/// POST /sparql/batch — execute multiple SPARQL UPDATE statements in one batch.
///
/// The batch is one transaction: either every statement is applied or none
/// is. Amortises write-lock acquisition and SPARQL parse overhead across all
/// statements (3-7x faster than individual updates). Max 1000 statements.
async fn sparql_batch_update(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Json(body): Json<BatchUpdateRequest>,
) -> Result<impl IntoResponse, AppError> {
    if body.updates.len() > 1000 {
        return Err(AppError::BadRequest(
            "Batch size exceeds maximum of 1000 statements".to_string(),
        ));
    }

    // Resolve prefixes for each statement
    let mut resolved: Vec<String> = Vec::with_capacity(body.updates.len());
    for stmt in &body.updates {
        let effective = resolve_prefixes(&state, stmt).await;
        resolved.push(effective.unwrap_or_else(|| stmt.clone()));
    }

    // H-1: Enforce graph-level write ACL for every statement before executing any.
    // M-8: Also enforce API token write scope.
    if !user.write_access && !user.is_admin() {
        return Err(AppError::Unauthorized(
            "This API token does not have write scope".to_string(),
        ));
    }
    let mut model_versions = Vec::new();
    let mut writes_unnamed_graphs = false;
    for stmt in resolved.iter_mut() {
        let mut parsed = crate::sparql::parser()
            .parse_update(stmt.as_str())
            .map_err(|e| AppError::BadRequest(format!("Invalid SPARQL UPDATE: {}", e)))?;
        // H-1: per-graph read+write ACL, admin-gate variable-graph/SERVICE/all-graph ops.
        let authorized = authorize_update(&state, Some(&user), &parsed)?;
        if keep_variable_graph_writes_off_system_graphs(&mut parsed) {
            *stmt = parsed.to_string();
        }
        writes_unnamed_graphs |= authorized.writes_unnamed_graphs;
        model_versions.extend(authorized.model_versions);
    }
    // Every statement is authorized: the model versions the batch writes stop
    // being called unchanged before it runs.
    mark_model_versions_written(&state, &model_versions)?;

    let results = {
        let _source_caller = crate::sources::virtual_source::SourceCallerGuard::set(Some(
            crate::sources::virtual_source::SourceCaller::for_request(&state.auth_db, Some(&user)),
        ));
        state.store.batch_update(&resolved)?
    };
    if writes_unnamed_graphs {
        // In a blocking task of its own, which runs to the end even when the
        // client goes away while this request waits for it.
        let st = state.clone();
        let _ = tokio::task::spawn_blocking(move || reverify_model_copies_after_write(&st)).await;
    }

    // Build per-statement status
    use crate::store::engine::BatchStatement;
    let statuses: Vec<serde_json::Value> = results
        .iter()
        .enumerate()
        .map(|(i, r)| match r {
            BatchStatement::Applied => serde_json::json!({ "index": i, "status": "ok" }),
            BatchStatement::Failed(e) => {
                serde_json::json!({ "index": i, "status": "error", "error": e })
            }
            BatchStatement::RolledBack => {
                serde_json::json!({ "index": i, "status": "rolled_back" })
            }
        })
        .collect();

    let all_ok = results.iter().all(|r| *r == BatchStatement::Applied);

    if all_ok {
        Ok(with_ack(
            &state,
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "status": "ok",
                    "count": results.len(),
                })),
            )
                .into_response(),
        ))
    } else {
        // One transaction: a failing statement rolls every other statement
        // back, so `results` names the failure and marks the rest
        // `rolled_back`. 422: the request was understood, nothing was
        // applied, and `error` says which statement failed and why. (The
        // earlier 200-with-a-body was retired by the maintainer.)
        let error = results
            .iter()
            .enumerate()
            .find_map(|(i, r)| match r {
                BatchStatement::Failed(e) => {
                    Some(format!("statement {i} failed: {e}; nothing was applied"))
                }
                _ => None,
            })
            .unwrap_or_else(|| "a statement failed; nothing was applied".to_string());
        Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({
                "status": "rolled_back",
                "count": results.len(),
                "error": error,
                "results": statuses,
            })),
        )
            .into_response())
    }
}

/// Scan `sparql` for undeclared prefix labels, look them up in the registry,
/// and return a new string with the resolved `PREFIX` declarations prepended.
///
/// Returns `None` if no undeclared prefixes are found (avoids an allocation).
pub(crate) async fn resolve_prefixes(state: &AppState, sparql: &str) -> Option<String> {
    let undeclared = find_undeclared_prefixes(sparql);
    if undeclared.is_empty() {
        return None;
    }

    let mut prefix_block = String::new();
    for label in &undeclared {
        if let Some(iri) = state.prefix_registry.lookup_prefix(label).await {
            debug!("Auto-resolved prefix '{}' → <{}>", label, iri);
            prefix_block.push_str(&format!("PREFIX {}: <{}>\n", label, iri));
        }
    }

    if prefix_block.is_empty() {
        None
    } else {
        Some(format!("{}{}", prefix_block, sparql))
    }
}

// ─── Graph Store Protocol Handlers ───────────────────────────────────────────

/// GET /store?graph=... or /store?default
async fn graph_store_get(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Query(params): Query<GraphStoreParams>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let accept = headers
        .get(ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("text/turtle");

    // `?format=` wins over Accept — browser download links can't set headers.
    let format = match params.format.as_deref() {
        Some(p) => super::content_negotiation::graph_format_from_param(p).ok_or_else(|| {
            AppError::BadRequest(format!(
                "unknown format '{p}' (use turtle, ntriples, rdfxml, jsonld, trig or nquads)"
            ))
        })?,
        None => negotiate_graph_format(accept),
    };
    // Explicit-format requests are downloads: attach a filename derived from
    // the graph IRI so the browser saves e.g. `building.ttl`.
    let download_disposition = params.format.as_ref().map(|_| {
        let stem = params
            .graph_iri()
            .and_then(|iri| iri.rsplit(['/', '#']).find(|s| !s.is_empty()))
            .unwrap_or("graph")
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect::<String>();
        format!("attachment; filename=\"{}.{}\"", stem, format.extension())
    });

    // Graph-level access control: check visibility before serving graph data.
    let is_admin = user.as_deref().map(|u| u.is_admin()).unwrap_or(false);
    match params.graph_iri() {
        Some(iri) => {
            if !is_admin {
                let allowed = check_graph_read_access(&state, user.as_deref(), iri)
                    .map_err(|e| AppError::Internal(e.to_string()))?;
                if !allowed {
                    return Err(AppError::Unauthorized(
                        "Access denied to this graph".to_string(),
                    ));
                }
            }
        }
        // The default graph. This branch used to skip the check entirely, so
        // `GET /store` dumped it to any caller. No per-graph ACL covers the
        // default graph, and the SPARQL path never exposes it either (queries
        // are scoped with FROM/FROM NAMED over the caller's accessible named
        // graphs), so a bare dump was the one way to read it. It holds LDP
        // resources and anything loaded without a target graph — admin-only.
        None => {
            if !is_admin {
                return Err(AppError::Unauthorized(
                    "Reading the default graph requires admin privileges; name a graph with \
                     ?graph=<iri> instead"
                        .to_string(),
                ));
            }
        }
    }

    // JSON-LD has no syntax for RDF 1.2 triple terms: the serializer fails
    // mid-stream, after the 200 and the headers went out, leaving a truncated
    // body. Refuse up front instead (delta note §6.3).
    if matches!(format, super::content_negotiation::GraphFormat::JsonLd)
        && holds_triple_terms(&state.store, params.graph_iri())
    {
        return Err(AppError::NotAcceptable(
            "this graph holds RDF 1.2 triple terms, which JSON-LD cannot express; ask for Turtle, N-Triples, N-Quads or TriG"
                .to_string(),
        ));
    }

    // Triple-level security label filtering: when the target graph has labels,
    // we have to load+filter+re-serialize, which fundamentally needs the bytes
    // in memory. Otherwise we can stream the dump directly through axum.
    // Fail closed: if the label table cannot be read, the graph may carry
    // labels this read cannot apply, so the read is refused rather than served
    // unfiltered — the rule the endpoint ACL already follows on a DB error.
    // (`unwrap_or(false)` used to turn that error into an unfiltered 200.)
    let needs_label_filter = match params.graph_iri() {
        Some(iri) => state
            .auth_db
            .has_triple_security_labels(&[iri][..])
            .map_err(|e| {
                tracing::error!(error = %e, graph = iri, "triple-label check failed; refusing the read");
                AppError::ServiceUnavailable(
                    "triple security labels could not be checked; the read is refused".to_string(),
                )
            })?,
        None => false,
    };

    if needs_label_filter {
        let iri = params.graph_iri().expect("checked above");
        let bytes = state
            .store
            .graph_store_get(Some(iri), format.to_rdf_format())?;
        let filtered = apply_triple_label_filter(user.as_deref(), bytes, iri, format, &state)
            .map_err(|e| AppError::Internal(e.to_string()))?;
        let mut resp = (
            StatusCode::OK,
            [(CONTENT_TYPE, format.content_type())],
            filtered,
        )
            .into_response();
        if let Some(d) = &download_disposition {
            if let Ok(v) = axum::http::HeaderValue::from_str(d) {
                resp.headers_mut().insert(CONTENT_DISPOSITION, v);
            }
        }
        return Ok(resp);
    }

    // Stream the dump straight through the response body so multi-MB graphs
    // don't get buffered in a `Vec<u8>` before the first byte is sent.
    let store = state.store.clone();
    let registry = state.prefix_registry.clone();
    let graph_iri = params.graph_iri().map(|s| s.to_string());
    let rdf_format = format.to_rdf_format();
    // A dataset's graph also declares the dataset's own prefix table (what its
    // applied RDF Patches' `PA` / `PD` rows set), ahead of the registry's.
    let dataset_prefixes = match graph_iri.as_deref() {
        Some(g)
            if matches!(
                rdf_format,
                oxigraph::io::RdfFormat::Turtle | oxigraph::io::RdfFormat::TriG
            ) =>
        {
            state
                .auth_db
                .find_dataset_by_graph_iri(g)
                .ok()
                .flatten()
                .and_then(|ds| state.auth_db.dataset_prefix_pairs(&ds.id).ok())
                .unwrap_or_default()
        }
        _ => Vec::new(),
    };
    let (chunk_tx, chunk_rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(8);
    let (start_tx, start_rx) = oneshot::channel::<Result<(), AppError>>();

    tokio::task::spawn_blocking(move || {
        let mut writer = ChannelWriter::new(chunk_tx.clone());
        // Signal "ok to send headers" before producing data so the caller
        // can surface an error as a real 5xx if the dump cannot be initiated.
        let _ = start_tx.send(Ok(()));
        // Turtle and TriG get an `@prefix` header for the namespaces the graph
        // uses — the document a person opens reads as CURIEs, not as a wall of
        // full IRIs. The line-based formats fall straight through to the plain
        // dump; they have no header to fill.
        let result = store
            .dump_with_prefixes_to_writer(
                &mut writer,
                rdf_format,
                graph_iri.as_deref(),
                &dataset_prefixes,
                |ns| registry.declaration_for(ns),
            )
            .map_err(|e| e.to_string())
            // Emit the tail of the buffered stream, else the dump is truncated.
            .and_then(|_| writer.finish().map_err(|e| e.to_string()));
        if let Err(e) = result {
            let _ = chunk_tx.blocking_send(Err(std::io::Error::other(e)));
        }
    });

    start_rx
        .await
        .map_err(|_| AppError::Internal("Dump task aborted".to_string()))??;

    let body = axum::body::Body::from_stream(receiver_stream(chunk_rx));
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, format.content_type());
    if let Some(d) = &download_disposition {
        builder = builder.header(CONTENT_DISPOSITION, d.as_str());
    }
    Ok(builder.body(body).unwrap())
}

/// Parse `bytes` as NTriples/Turtle in `iri`, filter triples whose security
/// labels the caller cannot read, and re-serialize in the same format.
fn apply_triple_label_filter(
    user: Option<&AuthenticatedUser>,
    bytes: Vec<u8>,
    graph_iri: &str,
    format: super::content_negotiation::GraphFormat,
    state: &AppState,
) -> anyhow::Result<Vec<u8>> {
    // Admins bypass filtering
    if user.map(|u| u.is_admin()).unwrap_or(false) {
        return Ok(bytes);
    }

    let data_str = String::from_utf8(bytes)?;

    // Parse into a temp store
    let temp = crate::store::TripleStore::in_memory()?;
    let rdf_fmt = format.to_rdf_format();
    temp.load_str(&data_str, rdf_fmt, Some(graph_iri))?;

    // Dump as NTriples for processing
    let nt_bytes = temp.dump(oxigraph::io::RdfFormat::NTriples, Some(graph_iri))?;
    let nt_str = String::from_utf8(nt_bytes)?;

    // Parse triples and build QuadKeys
    let quad_keys: Vec<QuadKey> = nt_str
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .filter_map(|line| {
            let trimmed = line.trim_end_matches('.').trim();
            let parts: Vec<&str> = trimmed.splitn(3, ' ').collect();
            if parts.len() == 3 {
                Some(QuadKey {
                    subject: parts[0].trim().to_string(),
                    predicate: parts[1].trim().to_string(),
                    object: parts[2].trim().to_string(),
                    graph: graph_iri.to_string(),
                })
            } else {
                None
            }
        })
        .collect();

    let allowed_indices = filter_quad_indices_by_label(user, &quad_keys, &state.auth_db);

    // Build filtered NTriples string
    let filtered_lines: Vec<&str> = nt_str
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .enumerate()
        .filter_map(|(i, line)| {
            if allowed_indices.contains(&i) {
                Some(line)
            } else {
                None
            }
        })
        .collect();

    let filtered_nt = filtered_lines.join("\n");

    // Load filtered triples into another temp store and dump in original format
    let out_store = crate::store::TripleStore::in_memory()?;
    if !filtered_nt.is_empty() {
        out_store.load_str(
            &filtered_nt,
            oxigraph::io::RdfFormat::NTriples,
            Some(graph_iri),
        )?;
    }
    // The same prefix header the unfiltered stream gets: a reader with fewer
    // rights still gets a readable document.
    let result = out_store.dump_prefixed(rdf_fmt, Some(graph_iri), |ns| {
        state.prefix_registry.declaration_for(ns)
    })?;
    Ok(result)
}

/// The SHACL write gates of a write to `graph_iri`, in one pass
/// ([`crate::shacl_studio::gate`]): `gate_writes` pipelines, then
/// validation-layer bindings, then the owning dataset's `shacl_on_write`
/// shapes graph. Returns `Err(AppError::ValidationFailed)` with the first
/// failing gate's report. Shared with the validate-and-commit path so a
/// commit cannot bypass the dataset's effective shapes. A refusal's report
/// goes to `writer` (`None`: anonymous) less the shapes they may not read
/// ([`crate::shacl_studio::gate::report_for_writer`]). Every run of the
/// dataset gate, passing or not, is kept in the dataset's report history as
/// an `on-write` report.
pub(crate) fn validate_on_write(
    state: &AppState,
    writer: Option<&AuthenticatedUser>,
    graph_iri: Option<&str>,
    data: &str,
    format: oxigraph::io::RdfFormat,
    mode: crate::shacl_studio::gate::WriteMode,
) -> Result<(), AppError> {
    let iri = match graph_iri {
        Some(iri) => iri,
        None => return Ok(()), // default graph — no dataset association
    };
    let studio = crate::shacl_studio::store::ShaclStudioStore::new(state.auth_db.pool());
    let ctx = crate::shacl_studio::gate::GateContext {
        main_store: &state.store,
        auth_db: &state.auth_db,
        studio: &studio,
        base_url: &state.base_url,
        writer,
    };
    // Continuous mode: record a report for the dataset gate so it shares the
    // on-demand report history. Best-effort — a storage hiccup must never
    // block or fail a legitimate write. The report body is data-free, so
    // there is no Turtle-escaping risk here.
    let record = |dataset_id: &str,
                  shapes_graph: &str,
                  report: &crate::shacl::report::ValidationReport| {
        let report_ttl = format!(
            "@prefix sh: <http://www.w3.org/ns/shacl#> .\n[] a sh:ValidationReport ; sh:conforms {} . # {} result(s)\n",
            report.conforms, report.results_count
        );
        let _ = crate::dataset_versions::reports::persist_report(
            state,
            dataset_id,
            None,
            report.conforms,
            &report_ttl,
            Some(iri),
            Some(shapes_graph),
            "on-write",
            None,
        );
    };
    crate::shacl_studio::gate::check_write_gates(ctx, iri, data, format, mode, Some(&record))
        .map_err(AppError::ValidationFailed)
}

/// Check graph-level write permission for a caller, for a write that runs
/// right after the check: [`require_graph_write_for`], then the model-registry
/// mark of [`mark_model_versions_written`].
fn require_graph_write(
    state: &AppState,
    user: Option<&AuthenticatedUser>,
    graph_iri: Option<&str>,
) -> Result<(), AppError> {
    let model_version = require_graph_write_for(state, user, graph_iri)?;
    mark_model_versions_written(state, model_version.as_slice())
}

/// Check graph-level write permission for a caller.
/// Admins pass the graph ACL; non-admins must have an explicit write/admin
/// grant in `graph_acl` (dataset-visibility grants read-only access to SPARQL
/// queries — explicit write grants are required for Graph Store writes).
///
/// Then the model registry's guard, for admins too: a graph holding a
/// registered version whose licence allows no altered copies (IMBOR) is never
/// written directly (403). A graph holding any other version with a licence
/// record is returned, so the caller can mark that record as possibly
/// modified ([`mark_model_versions_written`]) once the whole request is
/// authorized and before its write runs. One registry query per graph.
fn require_graph_write_for(
    state: &AppState,
    user: Option<&AuthenticatedUser>,
    graph_iri: Option<&str>,
) -> Result<Option<crate::data_models::registry::AttributedVersion>, AppError> {
    // M-8: a read-only API token may never write, even to the default graph or a
    // graph it holds a stale grant on. SPARQL UPDATE enforces this separately too,
    // but centralising it here also covers the Graph Store Protocol PUT/POST/DELETE
    // handlers, which previously checked only the graph grant and not the scope.
    if let Some(u) = user {
        if !u.write_access && !u.is_admin() {
            return Err(AppError::Unauthorized(
                "This API token does not have write scope".to_string(),
            ));
        }
    }

    let iri = match graph_iri {
        Some(i) => i,
        None => return Ok(None), // default graph — handled by require_auth layer
    };

    // A system-managed graph is written by the server alone, admins included.
    crate::provenance::refuse_direct_write(iri).map_err(AppError::Forbidden)?;

    // Admins bypass graph ACL
    let is_admin = user.map(|u| u.is_admin()).unwrap_or(false);
    if !is_admin && !check_graph_permission(user, iri, "write", &state.auth_db) {
        return Err(AppError::Unauthorized(format!(
            "Write access denied for graph <{iri}>"
        )));
    }

    crate::data_models::write_guard::check(&state.store, &state.base_url, iri)
        .map_err(AppError::Forbidden)
}

/// Mark the licence records of the model versions an authorized direct write
/// is about to change as possibly modified (see
/// `crate::data_models::write_guard`).
fn mark_model_versions_written(
    state: &AppState,
    versions: &[crate::data_models::registry::AttributedVersion],
) -> Result<(), AppError> {
    if versions.is_empty() {
        return Ok(());
    }
    crate::data_models::write_guard::mark(&state.store, versions).map_err(AppError::from)?;
    state.mark_vocab_registry_dirty();
    Ok(())
}

/// After an admin's write whose graphs could not be named in advance (a
/// variable graph in a DELETE/INSERT template, `CLEAR ALL`): re-check every
/// model copy a check vouched for, and mark each one that changed; the
/// registry-derived vocab state is then rebuilt. Blocking: the callers run it
/// in the write's own blocking task, or one of its own, so it is never skipped
/// because the request stopped waiting.
fn reverify_model_copies_after_write(state: &AppState) {
    if crate::data_models::write_guard::reverify_checked_copies(&state.store) > 0 {
        state.mark_vocab_registry_dirty();
    }
}

/// Run a blocking store write off the async runtime, under the configured write
/// timeout (`write_timeout_secs`).
///
/// A single stuck or slow write (RocksDB write-stall, disk pressure, a crashed
/// mid-write job) must never pin a Tokio worker: `spawn_blocking` keeps it off the
/// async runtime so reads and the `/livez` probe stay responsive, and the timeout
/// aborts it so the connection isn't held open indefinitely. An elapsed write returns
/// `503` (retryable) — a possibly-stalled store, not a client error. A panic inside
/// the write is contained by `spawn_blocking` (surfaced as `500`), never a poisoned
/// lock. Bulk import is intentionally NOT routed through here — it is uncapped.
pub(crate) async fn run_store_write<F, T>(state: &AppState, what: &str, f: F) -> Result<T, AppError>
where
    F: FnOnce() -> Result<T, crate::store::engine::StoreError> + Send + 'static,
    T: Send + 'static,
{
    let timeout = std::time::Duration::from_secs(state.write_timeout_secs);
    tokio::time::timeout(timeout, tokio::task::spawn_blocking(f))
        .await
        .map_err(|_| AppError::ServiceUnavailable(format!("{what} timed out")))?
        .map_err(|e| AppError::Internal(format!("{what} task panicked: {e}")))?
        .map_err(AppError::from)
}

/// PUT /store?graph=... — Replace graph contents
async fn graph_store_put(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Query(params): Query<GraphStoreParams>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, AppError> {
    let model_version = require_graph_write_for(&state, user.as_deref(), params.graph_iri())?;
    let commit_graph = params.graph_iri().map(str::to_string);
    let before = commit_graph
        .as_deref()
        .and_then(|g| state.store.graph_count_cached(Some(g)))
        .unwrap_or(0);
    // LDES change capture: from the write's rows when the change log records
    // it, else the entity index before the write (empty unless the graph
    // belongs to a dataset that publishes a stream).
    let ldes = {
        let st = state.clone();
        let gs: Vec<String> = commit_graph.iter().cloned().collect();
        tokio::task::spawn_blocking(move || crate::ldes::capture::Capture::begin(&st, &gs))
            .await
            .unwrap_or(crate::ldes::capture::Capture::Rows(Vec::new()))
    };

    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("text/turtle");

    let format = parse_rdf_content_type(content_type)
        .ok_or_else(|| AppError::UnsupportedMediaType(content_type.to_string()))?;

    let data = String::from_utf8(body.to_vec())
        .map_err(|_| AppError::BadRequest("Invalid UTF-8".to_string()))?;

    validate_on_write(
        &state,
        user.as_deref(),
        params.graph_iri(),
        &data,
        format,
        crate::shacl_studio::gate::WriteMode::Replace,
    )?;
    mark_model_versions_written(&state, model_version.as_slice())?;

    let store = state.store.clone();
    let graph = params.graph_iri().map(|s| s.to_string());
    let touched = graph.clone();
    let stamp = crate::commit_log::CommitStamp::new(&state.base_url);
    let ctx = crate::server::write_effects::context(
        &state,
        user.as_deref(),
        crate::commit_log::CommitKind::GraphStore,
        &stamp,
    );
    let skolem = skolem_base_for(&state, graph.as_deref());
    let claim = run_store_write(&state, "graph store PUT", move || {
        let _ctx = crate::store::changes::WriteContextGuard::set(ctx);
        let _skolem = crate::store::engine::SkolemImportGuard::set(skolem);
        let claim = store.claim_search_index();
        claim
            .run(|| store.graph_store_put(graph.as_deref(), &data, format))
            .map(|()| claim)
    })
    .await?;
    let written = crate::server::write_effects::Written::read(&state, &stamp);
    sync_text_index_after_write(&state, &written, touched).await;
    claim.handled();
    {
        let st = state.clone();
        let ent_graphs: Vec<String> = commit_graph.iter().cloned().collect();
        let w = written.clone();
        let _ = tokio::task::spawn_blocking(move || {
            ldes.finish(&st, &w.rows);
            w.entailment(&st, &ent_graphs);
        })
        .await;
    }
    // Commit trail: Graph Store writes left no trace, while the dataset's
    // history endpoint presented the commit log as complete.
    let after = commit_graph
        .as_deref()
        .and_then(|g| state.store.graph_count_cached(Some(g)))
        .unwrap_or(0);
    crate::commit_log::record_stamped(
        &state.store,
        &state.base_url,
        &stamp,
        crate::commit_log::CommitKind::GraphStore,
        format!(
            "Graph Store PUT {}",
            commit_graph.as_deref().unwrap_or("default graph")
        ),
        user.as_deref().map(|u| u.user_id.as_str()),
        None,
        commit_graph.iter().cloned().collect(),
        after,
        before,
        None,
    );
    Ok(with_ack(&state, StatusCode::NO_CONTENT.into_response()))
}

/// POST /store?graph=... — Merge into graph
async fn graph_store_post(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Query(params): Query<GraphStoreParams>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, AppError> {
    let model_version = require_graph_write_for(&state, user.as_deref(), params.graph_iri())?;
    let commit_graph = params.graph_iri().map(str::to_string);
    let before = commit_graph
        .as_deref()
        .and_then(|g| state.store.graph_count_cached(Some(g)))
        .unwrap_or(0);
    // LDES change capture: from the write's rows when the change log records
    // it, else the entity index before the write (empty unless the graph
    // belongs to a dataset that publishes a stream).
    let ldes = {
        let st = state.clone();
        let gs: Vec<String> = commit_graph.iter().cloned().collect();
        tokio::task::spawn_blocking(move || crate::ldes::capture::Capture::begin(&st, &gs))
            .await
            .unwrap_or(crate::ldes::capture::Capture::Rows(Vec::new()))
    };

    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("text/turtle");

    let format = parse_rdf_content_type(content_type)
        .ok_or_else(|| AppError::UnsupportedMediaType(content_type.to_string()))?;

    // Checked in place: copying the body into a `String` held a second copy
    // of every chunk of a bulk load for the whole write (issue #469).
    let data = std::str::from_utf8(&body)
        .map_err(|_| AppError::BadRequest("Invalid UTF-8".to_string()))?;

    validate_on_write(
        &state,
        user.as_deref(),
        params.graph_iri(),
        data,
        format,
        crate::shacl_studio::gate::WriteMode::Merge,
    )?;
    mark_model_versions_written(&state, model_version.as_slice())?;

    let store = state.store.clone();
    let graph = params.graph_iri().map(|s| s.to_string());
    let touched = graph.clone();
    let stamp = crate::commit_log::CommitStamp::new(&state.base_url);
    let ctx = crate::server::write_effects::context(
        &state,
        user.as_deref(),
        crate::commit_log::CommitKind::GraphStore,
        &stamp,
    );
    let skolem = skolem_base_for(&state, graph.as_deref());
    let (inserted, claim) = run_store_write(&state, "graph store POST", move || {
        let _ctx = crate::store::changes::WriteContextGuard::set(ctx);
        let _skolem = crate::store::engine::SkolemImportGuard::set(skolem);
        let claim = store.claim_search_index();
        // `body` was checked to be UTF-8 above.
        let data = std::str::from_utf8(&body).unwrap_or_default();
        claim
            .run(|| store.graph_store_post_delta(graph.as_deref(), data, format))
            .map(|inserted| (inserted, claim))
    })
    .await?;
    let written = crate::server::write_effects::Written::read(&state, &stamp);
    // The appended quads are known exactly: index just those documents
    // instead of re-indexing every literal of the graph. A default-graph
    // merge is exact too when the change log recorded it.
    match touched {
        Some(g) => {
            let st = state.clone();
            let _ = tokio::task::spawn_blocking(move || {
                st.text_index_apply_delta(&inserted, &[], std::slice::from_ref(&g))
            })
            .await;
        }
        None => sync_text_index_after_write(&state, &written, None).await,
    }
    claim.handled();
    {
        let st = state.clone();
        let ent_graphs: Vec<String> = commit_graph.iter().cloned().collect();
        let w = written.clone();
        let _ = tokio::task::spawn_blocking(move || {
            ldes.finish(&st, &w.rows);
            // A merge only adds quads: the entailment graph is extended, not rebuilt.
            crate::entailment::after_additive_write(&st, &ent_graphs);
        })
        .await;
    }
    // Commit trail: Graph Store writes left no trace, while the dataset's
    // history endpoint presented the commit log as complete.
    let after = commit_graph
        .as_deref()
        .and_then(|g| state.store.graph_count_cached(Some(g)))
        .unwrap_or(0);
    crate::commit_log::record_stamped(
        &state.store,
        &state.base_url,
        &stamp,
        crate::commit_log::CommitKind::GraphStore,
        format!(
            "Graph Store POST {}",
            commit_graph.as_deref().unwrap_or("default graph")
        ),
        user.as_deref().map(|u| u.user_id.as_str()),
        None,
        commit_graph.iter().cloned().collect(),
        after.saturating_sub(before),
        0,
        None,
    );
    Ok(with_ack(&state, StatusCode::NO_CONTENT.into_response()))
}

/// DELETE /store?graph=... — Remove a graph
async fn graph_store_delete(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Query(params): Query<GraphStoreParams>,
) -> Result<Response, AppError> {
    let model_version = require_graph_write_for(&state, user.as_deref(), params.graph_iri())?;
    mark_model_versions_written(&state, model_version.as_slice())?;
    let commit_graph = params.graph_iri().map(str::to_string);
    let before = commit_graph
        .as_deref()
        .and_then(|g| state.store.graph_count_cached(Some(g)))
        .unwrap_or(0);
    // LDES change capture: from the write's rows when the change log records
    // it, else the entity index before the write (empty unless the graph
    // belongs to a dataset that publishes a stream).
    let ldes = {
        let st = state.clone();
        let gs: Vec<String> = commit_graph.iter().cloned().collect();
        tokio::task::spawn_blocking(move || crate::ldes::capture::Capture::begin(&st, &gs))
            .await
            .unwrap_or(crate::ldes::capture::Capture::Rows(Vec::new()))
    };
    let store = state.store.clone();
    let graph = params.graph_iri().map(|s| s.to_string());
    let touched = graph.clone();
    let stamp = crate::commit_log::CommitStamp::new(&state.base_url);
    let ctx = crate::server::write_effects::context(
        &state,
        user.as_deref(),
        crate::commit_log::CommitKind::GraphStore,
        &stamp,
    );
    let claim = run_store_write(&state, "graph store DELETE", move || {
        let _ctx = crate::store::changes::WriteContextGuard::set(ctx);
        let claim = store.claim_search_index();
        claim
            .run(|| store.graph_store_delete(graph.as_deref()))
            .map(|()| claim)
    })
    .await?;
    let written = crate::server::write_effects::Written::read(&state, &stamp);
    // Previously nothing invalidated the text index here, so a deleted graph's
    // literals kept turning up in search results until an unrelated write
    // forced a rebuild.
    sync_text_index_after_write(&state, &written, touched).await;
    claim.handled();
    {
        let st = state.clone();
        let ent_graphs: Vec<String> = commit_graph.iter().cloned().collect();
        let w = written.clone();
        let _ = tokio::task::spawn_blocking(move || {
            ldes.finish(&st, &w.rows);
            w.entailment(&st, &ent_graphs);
        })
        .await;
    }
    // Commit trail: Graph Store writes left no trace, while the dataset's
    // history endpoint presented the commit log as complete.
    let after = commit_graph
        .as_deref()
        .and_then(|g| state.store.graph_count_cached(Some(g)))
        .unwrap_or(0);
    crate::commit_log::record_stamped(
        &state.store,
        &state.base_url,
        &stamp,
        crate::commit_log::CommitKind::GraphStore,
        format!(
            "Graph Store DELETE {}",
            commit_graph.as_deref().unwrap_or("default graph")
        ),
        user.as_deref().map(|u| u.user_id.as_str()),
        None,
        commit_graph.iter().cloned().collect(),
        0,
        before.saturating_sub(after),
        None,
    );
    Ok(with_ack(&state, StatusCode::NO_CONTENT.into_response()))
}

/// Whether `graph` (the default graph for `None`) holds an RDF 1.2 triple
/// term. RDF 1.2 reaches one through `rdf:reifies` — a triple term is only
/// ever an object — so the predicate index answers without a scan.
pub(crate) fn holds_triple_terms(store: &crate::store::TripleStore, graph: Option<&str>) -> bool {
    #[cfg(feature = "rdf-12")]
    {
        let reifies = oxigraph::model::NamedNodeRef::new_unchecked(
            "http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies",
        );
        let name = match graph {
            Some(g) => match oxigraph::model::NamedNodeRef::new(g) {
                Ok(n) => oxigraph::model::GraphNameRef::NamedNode(n),
                Err(_) => return false,
            },
            None => oxigraph::model::GraphNameRef::DefaultGraph,
        };
        store
            .store()
            .quads_for_pattern(None, Some(reifies), None, Some(name))
            .flatten()
            .any(|q| matches!(q.object, oxigraph::model::Term::Triple(_)))
    }
    #[cfg(not(feature = "rdf-12"))]
    {
        let _ = (store, graph);
        false
    }
}

/// The Skolem base for RDF written into `graph`, when a dataset holding it
/// imports with Skolem IRIs (`dataset_settings`, delta note §5.2).
pub(crate) fn skolem_base_for(state: &AppState, graph: Option<&str>) -> Option<String> {
    graph
        .filter(|g| crate::dataset_settings::skolem_dataset_for_graph(&state.auth_db, g))
        .map(|_| state.base_url.to_string())
}

/// As [`sync_text_index_after_graph_write`], first trying the exact quads the
/// change log recorded for the write.
pub(crate) async fn sync_text_index_after_write(
    state: &AppState,
    written: &crate::server::write_effects::Written,
    graph: Option<String>,
) {
    if written.is_exact() {
        let st = state.clone();
        let w = written.clone();
        let graphs: Vec<String> = graph.iter().cloned().collect();
        let _ = tokio::task::spawn_blocking(move || w.sync_text_index(&st, &graphs)).await;
        return;
    }
    sync_text_index_after_graph_write(state, graph).await;
}

/// Keep the text index in step with a Graph Store write, writer-pays: refresh
/// exactly the touched graph (off the async runtime) so readers never inherit a
/// whole-store rebuild. A default-graph write has no graph key to refresh, so
/// that case falls back to the whole-index dirty flag (repaired by the
/// background sync).
pub(crate) async fn sync_text_index_after_graph_write(state: &AppState, graph: Option<String>) {
    #[cfg(feature = "text-search")]
    match graph {
        Some(g) => {
            let st = state.clone();
            let _ = tokio::task::spawn_blocking(move || st.refresh_text_index_graphs(&[g])).await;
        }
        None => state.mark_text_dirty(),
    }
    #[cfg(not(feature = "text-search"))]
    {
        let _ = (state, graph);
    }
}

// ─── Management endpoints ─────────────────────────────────────────────────────

/// GET / — Service Description (Turtle), filtered to caller-accessible graphs
/// True when the client prefers HTML (a browser) over RDF — used so the root route
/// serves the web UI to browsers while RDF/SPARQL clients still get the service
/// description.
fn prefers_html(headers: &HeaderMap) -> bool {
    headers
        .get(ACCEPT)
        .and_then(|v| v.to_str().ok())
        .map(|a| a.contains("text/html"))
        .unwrap_or(false)
}

/// Returns the SPA shell (`index.html`) as a 200 response when the web UI is
/// being served and the caller is a browser (`Accept: text/html`).
///
/// A few API routes share their path with a client-side route in the
/// History-mode SPA (`/` → Home, `/sparql` → the SPARQL workspace). Those API
/// routes are registered explicitly, so they shadow the `index.html` fallback
/// configured in `mod.rs`: a hard refresh or deep link to e.g. `/sparql` reaches
/// the API handler, which would otherwise answer a browser with a JSON error
/// ("Missing 'query' parameter") instead of the page. Handlers call this first
/// so a browser navigation renders the UI, while genuine API/RDF clients (which
/// do not send `Accept: text/html`) fall through to the API behaviour.
///
/// The gate is the server's own (`state.serve_frontend`, from
/// `--serve-frontend` / `OTS_FRONTEND_ENABLED`), so the root route serves the SPA
/// shell exactly when the web UI is being served.
fn spa_shell_response(state: &AppState, headers: &HeaderMap) -> Option<Response> {
    if state.serve_frontend && prefers_html(headers) {
        if let Ok(html) = std::fs::read_to_string("frontend/dist/index.html") {
            let mut resp = axum::response::Html(html).into_response();
            // Marker for the outermost frame-policy middleware (server::mod):
            // this response is the SPA *document* leaving through an API route,
            // so the API layers' strict CSP (`connect-src 'self'`, …) is about
            // to be stamped onto it — which would block the map's external tile
            // hosts and the Cesium CDN for the whole SPA session whenever a user
            // enters at `/`. The middleware swaps it for the SPA policy (same as
            // fallback-served index.html) and strips this internal header.
            resp.headers_mut()
                .insert("x-ots-spa-shell", axum::http::HeaderValue::from_static("1"));
            return Some(resp);
        }
    }
    None
}

async fn service_description_handler(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    // Content negotiation: a browser (Accept: text/html) gets the web UI; RDF/SPARQL
    // clients get the service description. The explicit `/` route shadows the SPA
    // fallback, so without this a browser at the root only ever sees Turtle.
    if let Some(resp) = spa_shell_response(&state, &headers) {
        return Ok(resp);
    }
    service_description_response(&state, user.as_deref())
}

/// The SPARQL 1.1 Service Description (Turtle), scoped to the graphs `user`
/// may read. Served at `/` and at `GET /sparql` without a query.
fn service_description_response(
    state: &AppState,
    user: Option<&AuthenticatedUser>,
) -> Result<Response, AppError> {
    let user_id = user.map(|u| u.user_id.as_str());
    let is_admin = user.map(|u| u.is_admin()).unwrap_or(false);

    // Collect accessible graph IRIs scoped to the caller's permissions.
    let accessible_graph_iris: Vec<String> = if is_admin {
        state
            .store
            .named_graphs()
            .unwrap_or_default()
            .into_iter()
            .map(|g| g.as_str().to_string())
            .collect()
    } else {
        let cached_graphs = state
            .auth_db
            .get_accessible_graph_iris_cached(user_id)
            .map_err(|e| AppError::Internal(e.to_string()))?;
        cached_graphs.0.iter().cloned().collect()
    };

    // Default-graph triple count. Hidden (0) for anonymous/non-admin callers so the
    // unauthenticated service description never reveals default-graph size.
    // Read the O(1) maintained count index, not count_graph() — the latter scans
    // the whole graph, and a public IFC dataset's `…/ifcowl` graph (millions of
    // triples) made the Turtle service description take tens of seconds per
    // request. Value-identical: the index tracks the exact per-graph quad count.
    let default_graph_count = if is_admin {
        state.store.graph_count_cached(None).unwrap_or(0)
    } else {
        0
    };

    // Pair each accessible named graph with its own triple count (void:triples) —
    // O(1) cached lookups rather than a per-graph scan (see above).
    let named_graph_counts: Vec<(&str, usize)> = accessible_graph_iris
        .iter()
        .map(|iri| {
            let count = state
                .store
                .graph_count_cached(Some(iri.as_str()))
                .unwrap_or(0);
            (iri.as_str(), count)
        })
        .collect();
    // Registry datasets the caller can access, each with its accessible graphs.
    // Private graphs are filtered out for non-admins so the description can't leak
    // them (datasets themselves are already scoped by list_accessible_datasets).
    let accessible_set: std::collections::HashSet<&str> =
        accessible_graph_iris.iter().map(|s| s.as_str()).collect();
    let base = state.base_url.trim_end_matches('/');
    let dataset_descs: Vec<service_description::DatasetDesc> = state
        .auth_db
        .list_accessible_datasets(user_id)
        .unwrap_or_default()
        .into_iter()
        .map(|d| {
            let graphs = state
                .auth_db
                .list_dataset_graphs(&d.id)
                .unwrap_or_default()
                .into_iter()
                .filter(|g| is_admin || accessible_set.contains(g.as_str()))
                .collect();
            service_description::DatasetDesc {
                iri: format!("{base}/dataset/{}", d.id),
                name: d.name,
                description: d.description,
                public: matches!(d.visibility, crate::auth::models::Visibility::Public),
                graphs,
            }
        })
        .collect();

    let desc = service_description::generate(
        default_graph_count,
        &named_graph_counts,
        &dataset_descs,
        crate::remote::enabled(crate::remote::Purpose::Service),
    );

    Ok((StatusCode::OK, [(CONTENT_TYPE, "text/turtle")], desc).into_response())
}

/// GET /livez — pure liveness probe. Touches no subsystem (no store, no DB), so
/// it returns instantly even while the process is busy with a large boot seed or
/// import. Container orchestration should probe THIS for restart decisions; a
/// long but healthy seed must never be mistaken for a dead process and killed.
/// Readiness/diagnostics live on the richer (now also O(1)) `/health`.
async fn liveness_check() -> impl IntoResponse {
    (StatusCode::OK, "ok")
}

/// GET /health — detailed subsystem probe
/// GET /api/admin/telemetry — the workload telemetry summary: which exit of
/// the query path answers and how fast, split by the analytical bit; SHACL
/// runs by path, source and duration; the inter-write gap histogram. Admins
/// only: latency distributions and validation scopes describe tenants.
async fn admin_telemetry(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    match user.as_deref() {
        None => Err((
            StatusCode::UNAUTHORIZED,
            "Authentication required".to_string(),
        )),
        Some(u) if !u.is_admin() => Err((StatusCode::FORBIDDEN, "Admin role required".to_string())),
        Some(_) => Ok(Json(state.store.telemetry().summary())),
    }
}

fn require_admin(
    user: Option<&AuthenticatedUser>,
) -> Result<&AuthenticatedUser, (StatusCode, String)> {
    match user {
        None => Err((
            StatusCode::UNAUTHORIZED,
            "Authentication required".to_string(),
        )),
        Some(u) if !u.is_admin() => Err((StatusCode::FORBIDDEN, "Admin role required".to_string())),
        Some(u) => Ok(u),
    }
}

#[derive(Deserialize)]
struct ChangesQuery {
    after: Option<i64>,
    limit: Option<usize>,
    graph: Option<String>,
    /// Long-poll: when no row is above `after`, hold the request up to
    /// this long for one to land (at most 30 s).
    wait_ms: Option<u64>,
}

/// GET /api/admin/changes?after=&limit=&graph= — rows of the change log with
/// a sequence number above `after`, in commit order; `graph` narrows to one
/// graph's rows plus the store-scoped rows every reader must see. With them,
/// how far retention has deleted rows (`max_deleted_seq`,
/// `max_deleted_ephemeral_seq`): a reader whose position is below either
/// was not given every write. Admins only: rows carry quads from every
/// tenant.
async fn admin_changes(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Query(q): Query<ChangesQuery>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    require_admin(user.as_deref())?;
    let after = q.after.unwrap_or(0).max(0);
    let limit = q.limit.unwrap_or(500).clamp(1, 5000);
    let log = state.store.changes();
    // Register for the wake-up before looking, so a row finalised between
    // the look and the wait is not missed.
    let mut notified = Box::pin(log.rows_notified());
    notified.as_mut().enable();
    let mut rows = log.rows_after_in(after, limit, q.graph.as_deref());
    let wait = q.wait_ms.unwrap_or(0).min(30_000);
    if rows.is_empty() && wait > 0 {
        let _ = tokio::time::timeout(std::time::Duration::from_millis(wait), notified).await;
        rows = log.rows_after_in(after, limit, q.graph.as_deref());
    }
    // Built after the rows were read: see `Page::of` for why that order.
    Ok(Json(crate::store::replication::Page::of(log, after, rows)))
}

/// GET /api/admin/changes/status — the log's epoch, sequence, row states,
/// cursors and caps.
async fn admin_changes_status(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    require_admin(user.as_deref())?;
    Ok(Json(state.store.changes().status()))
}

#[derive(Deserialize)]
struct CursorBody {
    seq: i64,
}

/// PUT /api/admin/changes/cursors/:name — bookmark a consumer's position.
/// Rows at or below the lowest live cursor are what retention keeps.
async fn admin_changes_set_cursor(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Path(name): Path<String>,
    Json(body): Json<CursorBody>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let u = require_admin(user.as_deref())?;
    let valid_name = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !valid_name {
        return Err((
            StatusCode::BAD_REQUEST,
            "cursor names are 1-64 characters of [A-Za-z0-9._-]".to_string(),
        ));
    }
    let log = state.store.changes();
    let last = log.last_seq();
    if body.seq < 0 || body.seq > last {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("seq must be between 0 and {last}"),
        ));
    }
    log.set_cursor(&name, body.seq, Some(&u.user_id))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    log.cursor(&name).map(Json).ok_or((
        StatusCode::INTERNAL_SERVER_ERROR,
        "cursor not stored".to_string(),
    ))
}

/// DELETE /api/admin/changes/cursors/:name — 204, or 404 for a name the log
/// does not hold.
async fn admin_changes_delete_cursor(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Path(name): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    require_admin(user.as_deref())?;
    if state.store.changes().delete_cursor(&name) {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err((StatusCode::NOT_FOUND, "no such cursor".to_string()))
    }
}

/// Stamp a write's response with what the synchronous followers said:
/// `X-Replication-Ack: sync` while the required ones keep up, `degraded`
/// while a success means "durable on the leader only". Absent when no
/// synchronous follower is configured.
fn with_ack(state: &AppState, mut resp: Response) -> Response {
    if let Some(ack) = state.store.replication().ack_state() {
        if let Ok(v) = axum::http::HeaderValue::from_str(ack) {
            resp.headers_mut().insert("x-replication-ack", v);
        }
    }
    resp
}

/// GET /api/replication/status — this node's role, temperature, scope and,
/// on a follower, its position and lag. Public, beside `/livez`: a load
/// balancer or an operator asks a replica how far behind it is without a
/// token; nothing in it names data.
async fn replication_status(State(state): State<AppState>) -> impl IntoResponse {
    Json(state.store.replication().status())
}

/// GET /api/replication/manifest — what a follower needs to start or to
/// resynchronise: the leader's epoch and position, every graph it holds, and
/// each dataset's graphs (so a follower can select datasets). Admins only.
async fn replication_manifest(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    require_admin(user.as_deref())?;
    let datasets = state
        .auth_db
        .list_datasets()
        .unwrap_or_default()
        .into_iter()
        .map(|d| crate::store::replication::DatasetGraphs {
            graphs: state.auth_db.list_dataset_graphs(&d.id).unwrap_or_default(),
            id: d.id,
        })
        .collect();
    Ok(Json(crate::store::replication::manifest_of(
        &state.store,
        datasets,
        state.auth_db.data_version(),
    )))
}

/// GET /api/replication/identity — the identity database, whole, as a
/// consistent SQLite snapshot (the online backup API). What a follower
/// applies in place when the manifest's `identity_version` moves. Admins
/// only: it holds every user, token and rule.
async fn replication_identity(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    require_admin(user.as_deref())?;
    let auth = state.auth_db.clone();
    let bytes = tokio::task::spawn_blocking(move || auth.snapshot_bytes())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(([(CONTENT_TYPE, "application/vnd.sqlite3")], bytes))
}

/// The Raft RPCs of a cluster member, over the server's own port. Not user
/// routes: the members share `OTS_REPLICATION_CLUSTER_SECRET`, sent as
/// `X-Cluster-Secret`, compared in constant time. 404 on a node that is not
/// a cluster member, 503 while the member is starting.
fn cluster_member(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<&'static crate::store::consensus::Member, (StatusCode, String)> {
    let Some(cluster) = state.store.replication().config().cluster.as_ref() else {
        return Err((StatusCode::NOT_FOUND, "not a cluster member".to_string()));
    };
    let given = headers
        .get("x-cluster-secret")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let (a, b) = (given.as_bytes(), cluster.secret.as_bytes());
    let equal = a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0;
    if !equal {
        return Err((StatusCode::UNAUTHORIZED, "cluster secret".to_string()));
    }
    crate::store::consensus::member().ok_or((
        StatusCode::SERVICE_UNAVAILABLE,
        "cluster member starting".to_string(),
    ))
}

async fn raft_vote(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(rpc): Json<openraft::raft::VoteRequest<u64>>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let m = cluster_member(&state, &headers)?;
    m.raft
        .vote(rpc)
        .await
        .map(Json)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

async fn raft_append(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(rpc): Json<openraft::raft::AppendEntriesRequest<crate::store::consensus::TypeConfig>>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let m = cluster_member(&state, &headers)?;
    m.raft
        .append_entries(rpc)
        .await
        .map(Json)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

async fn raft_snapshot(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(rpc): Json<openraft::raft::InstallSnapshotRequest<crate::store::consensus::TypeConfig>>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let m = cluster_member(&state, &headers)?;
    m.raft
        .install_snapshot(rpc)
        .await
        .map(Json)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

/// The standards this binary can serve, as short display names. The web UI's
/// Home page shows them as chips; built from the compiled feature set so the UI
/// never advertises an engine the build left out. Names, not grades: the grades
/// live in docs/standards.md.
pub(crate) fn server_capabilities() -> Vec<&'static str> {
    let mut caps = vec!["SPARQL 1.1"];
    if cfg!(feature = "rdf-12") {
        caps.extend(["SPARQL 1.2", "RDF 1.2"]);
    }
    caps.extend(["GeoSPARQL 1.1", "SHACL", "SHACL-AF"]);
    if cfg!(feature = "shex") {
        caps.push("ShEx");
    }
    if cfg!(feature = "rdfs-entailment") {
        caps.push("RDFS");
    }
    if cfg!(feature = "owl2-rl") {
        caps.push("OWL 2 RL");
    }
    if cfg!(feature = "owl2-el") {
        caps.push("OWL 2 EL");
    }
    if cfg!(feature = "owl2-ql") {
        caps.push("OWL 2 QL");
    }
    if cfg!(feature = "owl2-dl") {
        caps.push("OWL 2 DL");
    }
    if cfg!(feature = "swrl") {
        caps.push("SWRL");
    }
    if cfg!(feature = "ldp") {
        caps.push("LDP");
    }
    caps.extend(["DCAT", "LDES", "RDF Patch"]);
    caps
}

#[cfg(test)]
mod server_capabilities_tests {
    use super::server_capabilities;

    #[test]
    fn lists_the_compiled_engines_once_each() {
        let caps = server_capabilities();
        assert_eq!(caps.first(), Some(&"SPARQL 1.1"));
        let mut seen = std::collections::HashSet::new();
        assert!(
            caps.iter().all(|c| seen.insert(*c)),
            "duplicate in {caps:?}"
        );
        assert_eq!(caps.contains(&"SWRL"), cfg!(feature = "swrl"));
        assert_eq!(caps.contains(&"LDP"), cfg!(feature = "ldp"));
        assert_eq!(caps.contains(&"ShEx"), cfg!(feature = "shex"));
        assert_eq!(caps.contains(&"OWL 2 RL"), cfg!(feature = "owl2-rl"));
        assert_eq!(caps.contains(&"SPARQL 1.2"), cfg!(feature = "rdf-12"));
    }
}

async fn health_check(State(state): State<AppState>) -> impl IntoResponse {
    // Triplestore — read the maintained O(1) count index, NOT store.len() /
    // named_graphs(), which scan RocksDB (O(total quads)) and can block past the
    // healthcheck timeout while a large import holds the store under write
    // pressure. That blocking scan was the cause of the :7878 flap during a
    // heavy seed: the probe timed out, the container went unhealthy, despite the
    // server still serving. The cached reads can never be starved by a write
    // burst, so the store is reported healthy whenever the index is reachable.
    let store_triples = Some(state.store.cached_total_triples() as u64);
    let store_graphs = Some(state.store.cached_named_graph_count() as u64);
    let store_ok = true;

    // Auth / SQLite DB — lightweight read
    let db_ok = state.auth_db.count_users().is_ok();

    // Object store (S3 / local) — only "configured" counts as a health signal
    let object_store_configured = state.object_store.is_configured();

    // Backup subsystem
    let backup_enabled = state.backup.is_some();

    // Overall: unhealthy only if core services are down
    let overall = if store_ok && db_ok { "ok" } else { "degraded" };
    let http_status = if overall == "ok" {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };

    let body = serde_json::json!({
        "status": overall,
        "version": env!("CARGO_PKG_VERSION"),
        "capabilities": server_capabilities(),
        "services": {
            "triplestore": {
                "ok": store_ok,
                "triples": store_triples,
                "graphs": store_graphs,
            },
            "database": {
                "ok": db_ok,
            },
            "object_storage": {
                "ok": object_store_configured,
                "configured": object_store_configured,
            },
            "backup": {
                "ok": backup_enabled,
                "enabled": backup_enabled,
            },
        }
    });

    (
        http_status,
        [(CONTENT_TYPE, "application/json")],
        serde_json::to_string_pretty(&body).unwrap(),
    )
}

/// Check whether a user may read a named graph via the Graph Store Protocol.
///
/// Rules:
/// - `urn:system:*` graphs are admin-only (internal system graphs).
/// - All other graphs are checked against dataset-graph access control.
fn check_graph_read_access(
    state: &AppState,
    user: Option<&AuthenticatedUser>,
    iri: &str,
) -> anyhow::Result<bool> {
    // Block all system graphs for non-admins.
    if iri.starts_with("urn:system:") {
        return Ok(false);
    }

    // Use the same set the SPARQL path scopes to: dataset-derived visibility
    // MERGED with explicit `graph_acl` read grants. Consulting only the former
    // meant one grant behaved differently depending on the protocol — rows over
    // /sparql, 401 over /store — though docs/security.md promises both.
    let accessible =
        accessible_read_graphs(state, user).map_err(|e| anyhow::anyhow!(e.message()))?;
    Ok(accessible.contains(iri))
}

// ─── Triple Browsing API ──────────────────────────────────────────────────────

/// Validate a user-supplied IRI string to prevent SPARQL injection.
/// Rejects any string containing characters that could break out of an IRI literal.
pub(super) fn validate_iri(iri: &str) -> Result<(), AppError> {
    if iri.contains('>')
        || iri.contains('<')
        || iri.contains('"')
        || iri.contains('`')
        || iri.contains('^')
        || iri.contains('\n')
        || iri.contains('\r')
    {
        return Err(AppError::BadRequest(
            "Invalid IRI: contains disallowed characters".to_string(),
        ));
    }
    // Reject relative / non-absolute strings (e.g. "bim") — they would produce invalid
    // SPARQL like FILTER(?s = <bim>) which the query engine rejects with a syntax error.
    if !iri.contains(':') {
        return Err(AppError::BadRequest(
            "IRI must be absolute (e.g. http://example.org/resource)".to_string(),
        ));
    }
    Ok(())
}

/// Validate a plain literal value used in a SPARQL string filter to prevent injection.
/// Rejects characters that cannot be safely embedded in a SPARQL double-quoted string.
fn validate_literal_value(val: &str) -> Result<(), AppError> {
    if val.contains('\\') || val.contains('\n') || val.contains('\r') || val.contains('"') {
        return Err(AppError::BadRequest(
            "Object filter value contains disallowed characters".to_string(),
        ));
    }
    Ok(())
}

/// Validate a substring used in a CONTAINS()-style filter. Stricter than
/// `validate_literal_value` — also forbids `<`, `>` and backticks so we never
/// have to worry about a clever payload escaping the surrounding quotes.
fn validate_substring(val: &str) -> Result<(), AppError> {
    if val.is_empty() {
        return Err(AppError::BadRequest(
            "Substring filter is empty".to_string(),
        ));
    }
    if val.len() > 200 {
        return Err(AppError::BadRequest(
            "Substring filter is too long".to_string(),
        ));
    }
    if val.contains('\\')
        || val.contains('\n')
        || val.contains('\r')
        || val.contains('"')
        || val.contains('<')
        || val.contains('>')
        || val.contains('`')
    {
        return Err(AppError::BadRequest(
            "Substring filter contains disallowed characters".to_string(),
        ));
    }
    Ok(())
}

/// One advanced-filter chip from the triple browser. The browser sends an array
/// of these as a JSON string in the `filters` query param. Chips on the same
/// `field` are OR-ed together; different fields are AND-ed (and AND-ed with the
/// legacy single-field params and `q`).
#[derive(Debug, Deserialize)]
struct BrowseFilterChip {
    /// `subject` | `predicate` | `object` | `graph` | `vocabulary`
    field: String,
    value: String,
    /// `exact` (full IRI/literal match, picked from autosuggest), `contains`
    /// (case-insensitive substring — the default for free-typed values), or
    /// `regex` (case-insensitive SPARQL REGEX over the term's string form).
    #[serde(default)]
    mode: Option<String>,
    /// When true the chip is negated: rows that MATCH the clause are excluded
    /// (`FILTER(!(…))`). Negated chips AND together — each is an independent
    /// exclusion — unlike positive chips on the same field, which OR together.
    #[serde(default)]
    neg: Option<bool>,
}

/// Validate a regex pattern before embedding it in a SPARQL string literal.
/// Backslashes and quotes are escaped by the caller; here we only reject control
/// characters and over-long patterns. An invalid *regex* still parses safely —
/// Oxigraph rejects it at query time, surfaced as a normal error.
fn validate_regex(val: &str) -> Result<(), AppError> {
    if val.is_empty() {
        return Err(AppError::BadRequest("Regex filter is empty".to_string()));
    }
    if val.len() > 200 {
        return Err(AppError::BadRequest("Regex filter is too long".to_string()));
    }
    if val.contains('\n') || val.contains('\r') {
        return Err(AppError::BadRequest(
            "Regex filter contains disallowed characters".to_string(),
        ));
    }
    Ok(())
}

/// Build a single SPARQL boolean expression for one chip, bound to `var`
/// (`s`/`p`/`o`/`g`). Every value is validated before interpolation so the
/// same injection guards as the legacy single-field filters apply.
fn chip_clause(var: &str, value: &str, mode: &str, is_object: bool) -> Result<String, AppError> {
    match mode {
        "exact" => {
            // A stored blank node cannot be named in SPARQL: `_:x` in a query is a
            // fresh variable, `<_:x>` is a relative IRI (a parse error), and STR()
            // on a blank node is a type error. Anything reaching here is a
            // blank-node filter the scan path in `browse_triples` could not anchor
            // on — reject it with a usable message rather than emitting SPARQL that
            // fails to parse, or (for objects) a literal comparison that silently
            // matches nothing. See `detect_bnode_anchor`.
            if value.starts_with("_:") {
                return Err(AppError::BadRequest(
                    "Blank nodes can only be filtered as a single positive exact \
                     subject or object filter"
                        .to_string(),
                ));
            }
            let is_iri = is_object
                && (value.starts_with("http://")
                    || value.starts_with("https://")
                    || value.starts_with("urn:"));
            if is_object && !is_iri {
                validate_literal_value(value)?;
                Ok(format!("str(?{var}) = \"{value}\""))
            } else {
                validate_iri(value)?;
                Ok(format!("?{var} = <{value}>"))
            }
        }
        "regex" => {
            validate_regex(value)?;
            // Escape for a SPARQL double-quoted string: `\` so `\d` survives as a
            // regex escape (not an invalid SPARQL string escape), and `"` so the
            // pattern can't break out of the literal.
            let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
            Ok(format!("REGEX(STR(?{var}), \"{escaped}\", \"i\")"))
        }
        _ => {
            validate_substring(value)?;
            Ok(format!("CONTAINS(LCASE(STR(?{var})), LCASE(\"{value}\"))"))
        }
    }
}

/// Build a clause for the `vocabulary` filter field: a namespace (`value`) is
/// considered present when it appears in the subject, predicate OR object of a
/// triple. `exact` means the term is *in* that namespace (STRSTARTS); `contains`
/// is a case-insensitive substring; `regex` applies the pattern to each term.
fn vocab_clause(value: &str, mode: &str) -> Result<String, AppError> {
    let parts = match mode {
        "exact" => {
            validate_substring(value)?;
            ["s", "p", "o"]
                .iter()
                .map(|v| format!("STRSTARTS(STR(?{v}), \"{value}\")"))
                .collect::<Vec<_>>()
        }
        "regex" => {
            validate_regex(value)?;
            let e = value.replace('\\', "\\\\").replace('"', "\\\"");
            ["s", "p", "o"]
                .iter()
                .map(|v| format!("REGEX(STR(?{v}), \"{e}\", \"i\")"))
                .collect::<Vec<_>>()
        }
        _ => {
            validate_substring(value)?;
            ["s", "p", "o"]
                .iter()
                .map(|v| format!("CONTAINS(LCASE(STR(?{v})), LCASE(\"{value}\"))"))
                .collect::<Vec<_>>()
        }
    };
    Ok(format!("({})", parts.join(" || ")))
}

// ── Blank-node browse path ───────────────────────────────────────────────────
//
// SPARQL cannot name a stored blank node: `_:x` in a query is a fresh variable,
// `<_:x>` parses as a relative IRI, and STR() on a blank node is a type error.
// So a browse request pinned to a blank node — the deep link the resource page
// emits for `_:abc`, in both the table and the graph view — has no query form at
// all; it used to come back as a SPARQL parse error (subject) or silently empty
// (object, where the value fell into the literal branch of `chip_clause`).
//
// Oxigraph does keep blank-node labels in storage, so these requests are served
// by scanning the quad index for the pinned node across the same ACL-resolved
// graph set the query path would have used, then applying every remaining filter
// in Rust. `resolve_blank_node` (the resource endpoint) resolves blank nodes the
// same way.

/// The blank node(s) a browse request is pinned to; at least one field is set
/// whenever the scan path is taken. Values are bare labels, without the `_:`.
struct BnodeAnchor {
    subject: Option<String>,
    object: Option<String>,
}

fn bnode_filter_unsupported() -> AppError {
    AppError::BadRequest(
        "Blank nodes can only be filtered as a single positive exact subject or object filter"
            .to_string(),
    )
}

/// Decide whether a browse request has to take the blank-node scan path, and on
/// which column(s) the scan is pinned.
///
/// A field can anchor a scan when its *positive* constraint narrows to exactly
/// one `exact` blank node. Two OR-ed positive chips on the same field would
/// widen the result beyond the pinned node, which a quad-index lookup cannot
/// express, and a `contains`/`regex` blank-node value would mean scanning every
/// blank node in scope — both are rejected here. The legacy single-field param
/// AND-s with the chips, so it can pin the scan by itself; if it disagrees with a
/// chip-pinned node the post-filter simply yields no rows.
fn detect_bnode_anchor(
    params: &BrowseTripleParams,
    chips: &[BrowseFilterChip],
    contains_mode: bool,
) -> Result<Option<BnodeAnchor>, AppError> {
    let mut anchor = BnodeAnchor {
        subject: None,
        object: None,
    };

    for (field, legacy) in [
        ("subject", params.subject.as_deref()),
        ("object", params.object.as_deref()),
    ] {
        let positives: Vec<&BrowseFilterChip> = chips
            .iter()
            .filter(|c| c.field == field && !c.value.is_empty() && !c.neg.unwrap_or(false))
            .collect();

        let mut label: Option<String> = None;
        if positives.iter().any(|c| c.value.starts_with("_:")) {
            if positives.len() > 1 {
                return Err(bnode_filter_unsupported());
            }
            let chip = positives[0];
            if chip.mode.as_deref().unwrap_or("contains") != "exact" {
                return Err(bnode_filter_unsupported());
            }
            label = Some(chip.value[2..].to_string());
        }
        if let Some(v) = legacy.filter(|v| v.starts_with("_:")) {
            if contains_mode {
                return Err(bnode_filter_unsupported());
            }
            label.get_or_insert_with(|| v[2..].to_string());
        }

        match field {
            "subject" => anchor.subject = label,
            _ => anchor.object = label,
        }
    }

    Ok((anchor.subject.is_some() || anchor.object.is_some()).then_some(anchor))
}

/// Which column(s) a compiled clause applies to. `Vocabulary` spans s/p/o, the
/// same as `vocab_clause`'s three-way disjunction.
#[derive(Clone, Copy, PartialEq)]
enum RowField {
    Subject,
    Predicate,
    Object,
    Graph,
    Vocabulary,
}

/// One compiled comparison, mirroring the SPARQL `chip_clause`/`vocab_clause`
/// would have emitted for the same chip.
enum RowClause {
    /// `?x = <iri>` — term identity, so an IRI-shaped *literal* does not match.
    /// A `_:label` value matches the blank node with that label.
    Term(String),
    /// `str(?o) = "v"` — the object-exact form for non-IRI values, which
    /// deliberately also matches typed and language-tagged literals.
    Lexical(String),
    /// `CONTAINS(LCASE(STR(?x)), LCASE("v"))`; the needle is pre-lowercased.
    Contains(String),
    /// `REGEX(STR(?x), "…", "i")`.
    Regex(regex::Regex),
    /// `STRSTARTS(STR(?x), "ns")` — the `vocabulary` exact form.
    StartsWith(String),
}

/// A browse filter set compiled for row-by-row evaluation. Same shape as the
/// SPARQL the query path builds: positive clauses OR within a field and AND
/// across fields, each negated clause excludes independently, and `q` AND-s on
/// top of all of them.
#[derive(Default)]
struct RowFilter {
    positive: Vec<(RowField, Vec<RowClause>)>,
    negative: Vec<(RowField, RowClause)>,
    q: Option<QExpr>,
}

fn compile_row_clause(value: &str, mode: &str, is_object: bool) -> Result<RowClause, AppError> {
    match mode {
        "exact" => {
            if value.starts_with("_:") {
                return Ok(RowClause::Term(value.to_string()));
            }
            let is_iri = is_object
                && (value.starts_with("http://")
                    || value.starts_with("https://")
                    || value.starts_with("urn:"));
            if is_object && !is_iri {
                validate_literal_value(value)?;
                Ok(RowClause::Lexical(value.to_string()))
            } else {
                validate_iri(value)?;
                Ok(RowClause::Term(value.to_string()))
            }
        }
        "regex" => {
            validate_regex(value)?;
            compile_row_regex(value)
        }
        _ => {
            validate_substring(value)?;
            Ok(RowClause::Contains(value.to_lowercase()))
        }
    }
}

/// `(?i)` is the inline form of the `"i"` flag the query path passes to REGEX().
/// Oxigraph's evaluator compiles SPARQL REGEX with this same crate, so a pattern
/// accepted on one path is accepted on the other.
fn compile_row_regex(value: &str) -> Result<RowClause, AppError> {
    regex::Regex::new(&format!("(?i){value}"))
        .map(RowClause::Regex)
        .map_err(|e| AppError::BadRequest(format!("Invalid regex filter: {e}")))
}

fn compile_vocab_row_clause(value: &str, mode: &str) -> Result<RowClause, AppError> {
    match mode {
        "exact" => {
            validate_substring(value)?;
            Ok(RowClause::StartsWith(value.to_string()))
        }
        "regex" => {
            validate_regex(value)?;
            compile_row_regex(value)
        }
        _ => {
            validate_substring(value)?;
            Ok(RowClause::Contains(value.to_lowercase()))
        }
    }
}

/// Compile the chips, the legacy single-field params and `q` into a filter the
/// scan path can apply per row. Values go through the same validators as the
/// query path, so a rejected value is rejected identically on both.
fn compile_row_filter(
    params: &BrowseTripleParams,
    chips: &[BrowseFilterChip],
    contains_mode: bool,
) -> Result<RowFilter, AppError> {
    let mut filter = RowFilter::default();
    let mut groups: Vec<(RowField, Vec<RowClause>)> = Vec::new();

    for chip in chips.iter().filter(|c| !c.value.is_empty()) {
        let mode = chip.mode.as_deref().unwrap_or("contains");
        let (field, clause) = match chip.field.as_str() {
            "subject" => (
                RowField::Subject,
                compile_row_clause(&chip.value, mode, false)?,
            ),
            "predicate" => (
                RowField::Predicate,
                compile_row_clause(&chip.value, mode, false)?,
            ),
            "object" => (
                RowField::Object,
                compile_row_clause(&chip.value, mode, true)?,
            ),
            "graph" => (
                RowField::Graph,
                compile_row_clause(&chip.value, mode, false)?,
            ),
            "vocabulary" => (
                RowField::Vocabulary,
                compile_vocab_row_clause(&chip.value, mode)?,
            ),
            _ => {
                return Err(AppError::BadRequest(
                    "filter field must be subject, predicate, object, graph, or vocabulary"
                        .to_string(),
                ))
            }
        };
        if chip.neg.unwrap_or(false) {
            filter.negative.push((field, clause));
            continue;
        }
        match groups.iter_mut().find(|(f, _)| *f == field) {
            Some((_, clauses)) => clauses.push(clause),
            None => groups.push((field, vec![clause])),
        }
    }

    // Legacy single-field params AND with the chip groups above, so each becomes
    // its own single-clause group rather than joining one.
    //
    // `graph` is the exception: in `contains` mode the query path turns it into a
    // substring FILTER, which is reproduced here, while in exact mode it is a
    // scope that `resolve_scope_graphs` has already applied (or, when a graph chip
    // is present, that the query path drops — mirrored so both paths agree).
    let legacy_mode = if contains_mode { "contains" } else { "exact" };
    for (field, value, is_object) in [
        (RowField::Subject, params.subject.as_deref(), false),
        (RowField::Predicate, params.predicate.as_deref(), false),
        (RowField::Object, params.object.as_deref(), true),
        (
            RowField::Graph,
            params.graph.as_deref().filter(|_| contains_mode),
            false,
        ),
    ] {
        let Some(value) = value else { continue };
        // The pinned blank node is the scan's anchor, not a clause to re-check.
        if value.starts_with("_:") {
            continue;
        }
        groups.push((
            field,
            vec![compile_row_clause(value, legacy_mode, is_object)?],
        ));
    }

    filter.positive = groups;
    filter.q = params.q.as_deref().map(parse_q_expr).transpose()?.flatten();
    Ok(filter)
}

/// One column of a scanned quad: its `STR()`-equivalent text plus the term kind,
/// which term-identity clauses need so an IRI-shaped literal cannot satisfy
/// `?o = <iri>`.
struct RowCol {
    text: String,
    kind: RowKind,
}

#[derive(PartialEq, Clone, Copy)]
enum RowKind {
    Named,
    Blank,
    Literal,
}

/// Render a term the way the filters compare it.
///
/// Blank nodes get their displayed `_:label` form. SPARQL's STR() is a type
/// error on a blank node, so the query path can never match one on a substring,
/// regex or lexical comparison; on the path that exists precisely to reach blank
/// nodes, comparing against the label the UI shows (and deep-links with) is what
/// the filter UI implies.
fn row_col(term: &Term) -> RowCol {
    match term {
        Term::NamedNode(n) => RowCol {
            text: n.as_str().to_string(),
            kind: RowKind::Named,
        },
        Term::BlankNode(b) => RowCol {
            text: format!("_:{}", b.as_str()),
            kind: RowKind::Blank,
        },
        Term::Literal(l) => RowCol {
            text: l.value().to_string(),
            kind: RowKind::Literal,
        },
        other => RowCol {
            text: other.to_string(),
            kind: RowKind::Literal,
        },
    }
}

fn clause_matches_col(clause: &RowClause, col: &RowCol) -> bool {
    match clause {
        RowClause::Term(v) => {
            if let Some(label) = v.strip_prefix("_:") {
                col.kind == RowKind::Blank
                    && col.text.len() == label.len() + 2
                    && col.text[2..] == *label
            } else {
                col.kind == RowKind::Named && col.text == *v
            }
        }
        RowClause::Lexical(v) => col.kind != RowKind::Blank && col.text == *v,
        RowClause::Contains(needle) => col.text.to_lowercase().contains(needle),
        RowClause::Regex(re) => re.is_match(&col.text),
        RowClause::StartsWith(prefix) => col.text.starts_with(prefix),
    }
}

/// `cols` is `[s, p, o, g]`, matching the columns `q_leaf` searches.
fn clause_matches(clause: &RowClause, field: RowField, cols: &[RowCol; 4]) -> bool {
    match field {
        RowField::Subject => clause_matches_col(clause, &cols[0]),
        RowField::Predicate => clause_matches_col(clause, &cols[1]),
        RowField::Object => clause_matches_col(clause, &cols[2]),
        RowField::Graph => clause_matches_col(clause, &cols[3]),
        // vocab_clause ORs the same comparison over subject, predicate and object.
        RowField::Vocabulary => cols[..3].iter().any(|c| clause_matches_col(clause, c)),
    }
}

/// Evaluate a parsed `q` expression against a row. A leaf matches when the term
/// appears, case-insensitively, in any of the four columns — the Rust twin of
/// `q_leaf`.
fn q_expr_matches(e: &QExpr, cols: &[RowCol; 4]) -> bool {
    match e {
        QExpr::Term(t) => {
            let needle = t.to_lowercase();
            cols.iter().any(|c| c.text.to_lowercase().contains(&needle))
        }
        QExpr::Not(a) => !q_expr_matches(a, cols),
        QExpr::And(a, b) => q_expr_matches(a, cols) && q_expr_matches(b, cols),
        QExpr::Or(a, b) => q_expr_matches(a, cols) || q_expr_matches(b, cols),
        QExpr::Xor(a, b) => q_expr_matches(a, cols) != q_expr_matches(b, cols),
    }
}

fn row_filter_matches(filter: &RowFilter, cols: &[RowCol; 4]) -> bool {
    filter
        .positive
        .iter()
        .all(|(field, clauses)| clauses.iter().any(|c| clause_matches(c, *field, cols)))
        && !filter
            .negative
            .iter()
            .any(|(field, clause)| clause_matches(clause, *field, cols))
        && filter.q.as_ref().is_none_or(|q| q_expr_matches(q, cols))
}

/// Answer a blank-node-pinned browse request from the quad index. Returns the
/// same body shape as the query path.
fn browse_blank_node_scan(
    store: &oxigraph::store::Store,
    anchor: &BnodeAnchor,
    scope: &ScopeGraphs,
    filter: &RowFilter,
    limit: usize,
    offset: usize,
    want_count: bool,
) -> serde_json::Value {
    use oxigraph::model::{BlankNode, GraphNameRef, NamedNode, NamedOrBlankNodeRef, TermRef};

    // An unusable label simply names no stored node — an empty page, not an error.
    let parse = |l: &Option<String>| match l {
        Some(l) => match BlankNode::new(l) {
            Ok(b) => Some(Some(b)),
            Err(_) => None,
        },
        None => Some(None),
    };
    let (Some(subject), Some(object)) = (parse(&anchor.subject), parse(&anchor.object)) else {
        return empty_browse_body(limit, offset, want_count);
    };

    let graphs: Option<Vec<NamedNode>> = match scope {
        // Admin, unscoped — every named graph, as `GRAPH ?g { … }` would.
        ScopeGraphs::All => None,
        ScopeGraphs::Set(gs) => {
            let mut nodes: Vec<NamedNode> =
                gs.iter().filter_map(|g| NamedNode::new(g).ok()).collect();
            if nodes.is_empty() {
                return empty_browse_body(limit, offset, want_count);
            }
            // The accessible set is a HashSet with a per-rebuild RandomState, so
            // scanning in its iteration order would reshuffle pages on a 30s
            // cadence with no data change. See `sorted_iris`.
            nodes.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));
            Some(nodes)
        }
        ScopeGraphs::Empty => return empty_browse_body(limit, offset, want_count),
    };

    let subject_ref = subject
        .as_ref()
        .map(|b| NamedOrBlankNodeRef::BlankNode(b.as_ref()));
    let object_ref = object.as_ref().map(|b| TermRef::BlankNode(b.as_ref()));

    let mut rows: Vec<(String, String, String, serde_json::Value)> = Vec::new();
    let mut collect = |quads: oxigraph::store::QuadIter| {
        for quad in quads.flatten() {
            // `GRAPH ?g` never binds the default graph; keep the two paths aligned.
            let oxigraph::model::GraphName::NamedNode(ref g) = quad.graph_name else {
                continue;
            };
            let cols = [
                row_col(&Term::from(quad.subject.clone())),
                row_col(&Term::from(quad.predicate.clone())),
                row_col(&quad.object),
                row_col(&Term::from(g.clone())),
            ];
            if !row_filter_matches(filter, &cols) {
                continue;
            }
            let json = serde_json::json!({
                "subject": format_term(&Term::from(quad.subject.clone())),
                "predicate": format_term(&Term::from(quad.predicate.clone())),
                "object": format_term(&quad.object),
                "graph": format_term(&Term::from(g.clone())),
            });
            rows.push((
                cols[3].text.clone(),
                cols[1].text.clone(),
                cols[2].text.clone(),
                json,
            ));
        }
    };

    match &graphs {
        None => collect(store.quads_for_pattern(subject_ref, None, object_ref, None)),
        Some(gs) => {
            for g in gs {
                collect(store.quads_for_pattern(
                    subject_ref,
                    None,
                    object_ref,
                    Some(GraphNameRef::NamedNode(g.as_ref())),
                ));
            }
        }
    }

    // The query path has no ORDER BY, but it also never revisits the same row
    // twice; here the page has to stay put across requests, so order on the
    // columns that identify a row within the pinned node.
    rows.sort_by(|a, b| (&a.0, &a.1, &a.2).cmp(&(&b.0, &b.1, &b.2)));

    let total = rows.len();
    let triples: Vec<serde_json::Value> = rows
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|(_, _, _, json)| json)
        .collect();
    let mut body = serde_json::json!({
        "triples": triples,
        "has_more": total > offset.saturating_add(limit),
        "limit": limit,
        "offset": offset,
    });
    if want_count {
        body["total"] = serde_json::json!(total);
    }
    body
}

/// One token of the free-text search mini-language.
#[derive(Clone, PartialEq)]
enum QTok {
    And,
    Or,
    Xor,
    Not,
    LParen,
    RParen,
    Term(String),
}

/// Tokenise a `q` search string. Uppercase `AND`/`OR`/`XOR`/`NOT` are operators;
/// parentheses group; `"…"` is a phrase (kept whole, spaces allowed); any other
/// run of non-space, non-paren characters is a term.
fn tokenize_q(q: &str) -> Vec<QTok> {
    let chars: Vec<char> = q.chars().collect();
    let mut toks = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '(' {
            toks.push(QTok::LParen);
            i += 1;
            continue;
        }
        if c == ')' {
            toks.push(QTok::RParen);
            i += 1;
            continue;
        }
        if c == '"' {
            i += 1;
            let start = i;
            while i < chars.len() && chars[i] != '"' {
                i += 1;
            }
            toks.push(QTok::Term(chars[start..i].iter().collect()));
            if i < chars.len() {
                i += 1;
            } // skip closing quote
            continue;
        }
        let start = i;
        while i < chars.len()
            && !chars[i].is_whitespace()
            && chars[i] != '('
            && chars[i] != ')'
            && chars[i] != '"'
        {
            i += 1;
        }
        let word: String = chars[start..i].iter().collect();
        toks.push(match word.as_str() {
            "AND" => QTok::And,
            "OR" => QTok::Or,
            "XOR" => QTok::Xor,
            "NOT" => QTok::Not,
            _ => QTok::Term(word),
        });
    }
    toks
}

/// A parsed `q` expression.
///
/// The parser builds this tree rather than emitting SPARQL text directly because
/// the same expression has to be evaluated two ways: rendered into the browse
/// query (`q_expr_to_sparql`), and evaluated row-by-row in Rust (`q_expr_matches`)
/// on the blank-node scan path, where there is no SPARQL query to filter with.
#[derive(Clone, Debug, PartialEq)]
enum QExpr {
    Term(String),
    Not(Box<QExpr>),
    And(Box<QExpr>, Box<QExpr>),
    Or(Box<QExpr>, Box<QExpr>),
    Xor(Box<QExpr>, Box<QExpr>),
}

/// A leaf term matches if the substring appears in ANY column (s/p/o/g),
/// case-insensitively. The term is assumed pre-validated by `build_q_filter`.
fn q_leaf(term: &str) -> String {
    let n = format!("LCASE(\"{}\")", term);
    format!(
        "(CONTAINS(LCASE(STR(?s)), {n}) || CONTAINS(LCASE(STR(?p)), {n}) || CONTAINS(LCASE(STR(?o)), {n}) || CONTAINS(LCASE(STR(?g)), {n}))"
    )
}

/// Render a parsed `q` expression as a SPARQL boolean expression over s/p/o/g.
fn q_expr_to_sparql(e: &QExpr) -> String {
    match e {
        QExpr::Term(t) => q_leaf(t),
        QExpr::Not(a) => format!("(!{})", q_expr_to_sparql(a)),
        QExpr::And(a, b) => format!("({} && {})", q_expr_to_sparql(a), q_expr_to_sparql(b)),
        QExpr::Or(a, b) => format!("({} || {})", q_expr_to_sparql(a), q_expr_to_sparql(b)),
        QExpr::Xor(a, b) => {
            let (l, r) = (q_expr_to_sparql(a), q_expr_to_sparql(b));
            format!("(({l} || {r}) && !({l} && {r}))")
        }
    }
}

/// Recursive-descent parser for the search mini-language. Precedence (lowest→
/// highest): OR, XOR, AND (adjacent terms imply AND), NOT, atom/paren.
struct QParser {
    toks: Vec<QTok>,
    pos: usize,
}
impl QParser {
    fn peek(&self) -> Option<QTok> {
        self.toks.get(self.pos).cloned()
    }
    fn parse_or(&mut self) -> Result<QExpr, ()> {
        let mut left = self.parse_xor()?;
        while self.peek() == Some(QTok::Or) {
            self.pos += 1;
            let r = self.parse_xor()?;
            left = QExpr::Or(Box::new(left), Box::new(r));
        }
        Ok(left)
    }
    fn parse_xor(&mut self) -> Result<QExpr, ()> {
        let mut left = self.parse_and()?;
        while self.peek() == Some(QTok::Xor) {
            self.pos += 1;
            let r = self.parse_and()?;
            left = QExpr::Xor(Box::new(left), Box::new(r));
        }
        Ok(left)
    }
    fn parse_and(&mut self) -> Result<QExpr, ()> {
        let mut left = self.parse_not()?;
        loop {
            match self.peek() {
                Some(QTok::And) => {
                    self.pos += 1;
                    let r = self.parse_not()?;
                    left = QExpr::And(Box::new(left), Box::new(r));
                }
                // Implicit AND when an atom (term / NOT / "(") follows with no operator.
                Some(QTok::Term(_)) | Some(QTok::Not) | Some(QTok::LParen) => {
                    let r = self.parse_not()?;
                    left = QExpr::And(Box::new(left), Box::new(r));
                }
                _ => break,
            }
        }
        Ok(left)
    }
    fn parse_not(&mut self) -> Result<QExpr, ()> {
        if self.peek() == Some(QTok::Not) {
            self.pos += 1;
            let a = self.parse_not()?;
            Ok(QExpr::Not(Box::new(a)))
        } else {
            self.parse_atom()
        }
    }
    fn parse_atom(&mut self) -> Result<QExpr, ()> {
        match self.peek() {
            Some(QTok::LParen) => {
                self.pos += 1;
                let e = self.parse_or()?;
                if self.peek() != Some(QTok::RParen) {
                    return Err(());
                }
                self.pos += 1;
                Ok(e)
            }
            Some(QTok::Term(t)) => {
                self.pos += 1;
                Ok(QExpr::Term(t))
            }
            _ => Err(()),
        }
    }
}

/// Turn a `q` search string into a SPARQL boolean expression over s/p/o/g.
/// Supports AND/OR/XOR/NOT, parentheses, and quoted phrases; adjacent terms
/// imply AND. Returns `None` for an empty query. Every term is validated as a
/// substring so nothing can break out of the generated SPARQL.
fn build_q_filter(q: &str) -> Result<Option<String>, AppError> {
    Ok(parse_q_expr(q)?.as_ref().map(q_expr_to_sparql))
}

/// Parse a `q` search string into its expression tree, validating every term as
/// a substring so nothing can break out of the generated SPARQL. Returns `None`
/// for an empty query. Shared by the SPARQL path (`build_q_filter`) and the
/// blank-node scan path, so both apply exactly the same search semantics.
fn parse_q_expr(q: &str) -> Result<Option<QExpr>, AppError> {
    let q = q.trim();
    if q.is_empty() {
        return Ok(None);
    }
    let toks = tokenize_q(q);
    if toks.is_empty() {
        return Ok(None);
    }
    for t in &toks {
        if let QTok::Term(s) = t {
            validate_substring(s)?;
        }
    }
    let mut p = QParser { toks, pos: 0 };
    match p.parse_or() {
        Ok(expr) if p.pos == p.toks.len() => Ok(Some(expr)),
        _ => Err(AppError::BadRequest(
            "Invalid search syntax — check AND/OR/XOR/NOT operators and matching parentheses"
                .to_string(),
        )),
    }
}

/// Graph IRIs in a stable, sorted order.
///
/// The accessible-graph set is a `HashSet` rebuilt from scratch on a 30-second TTL,
/// and each rebuild gets a fresh `RandomState` — so its iteration order changes with
/// no data change at all. Every site that serialises that set into SPARQL text
/// (`FROM`/`FROM NAMED` prologues, `VALUES ?g { … }`) therefore emitted a different
/// query string on that cadence, and the result cache is keyed on the literal
/// string — so the whole cache went cold every ~30 seconds.
///
/// Order is semantically free here: a SPARQL dataset is a set, so membership (not
/// order) determines what is readable. This cannot add or drop a graph.
fn sorted_iris<'a, I>(iris: I) -> Vec<&'a str>
where
    I: IntoIterator<Item = &'a String>,
{
    let mut v: Vec<&str> = iris.into_iter().map(String::as_str).collect();
    v.sort_unstable();
    v
}

/// Resolved named-graph scope for a browse/facets request.
enum ScopeGraphs {
    /// Admin with no dataset/org scope — query every graph (`GRAPH ?g`).
    All,
    /// Explicit, ACL-checked set of graph IRIs (dataset/org/accessible/single).
    Set(Vec<String>),
    /// Caller has no graphs in scope — callers should short-circuit to empty.
    Empty,
}

/// The graphs a request scoped to the single graph `graph` reads, when that is
/// more than the graph itself: for the base graph of a model version kept in
/// sub-graphs, the version's graphs the caller may read, base graph first.
/// `None` for every other graph, which stands for itself.
///
/// A layered version keeps its triples in its sub-graphs; its base graph, the
/// one the registry and every link names the version by, may hold none. A
/// reader scoped to that base graph alone finds nothing: an empty resource
/// page, an empty triple browser and graph view, no facets.
///
/// `accessible` is the set of graphs the caller may read, `None` for an admin.
/// The caller has already checked that `graph` itself may be read.
fn layered_version_graphs(
    state: &AppState,
    graph: &str,
    accessible: Option<&std::collections::HashSet<String>>,
) -> Option<Vec<String>> {
    let graphs = crate::data_models::registry::version_content_graphs(&state.store, graph)?;
    Some(
        graphs
            .into_iter()
            .filter(|g| accessible.is_none_or(|a| a.contains(g)))
            .collect(),
    )
}

/// Resolve the named-graph set a browse/facets request should run over, applying
/// the same precedence and ACL rules as `browse_triples`: an explicit single
/// `graph` (or, for the base graph of a layered model version, that version's
/// graphs), else dataset/org scope (honouring version pins), else all graphs for
/// admins or the accessible set for everyone else.
fn resolve_scope_graphs(
    state: &AppState,
    params: &BrowseTripleParams,
    user_id: Option<&str>,
    is_admin: bool,
) -> Result<ScopeGraphs, AppError> {
    let versions_map = params
        .versions
        .as_deref()
        .map(parse_versions_map)
        .unwrap_or_default();

    if let Some(graph) = params.graph.as_ref() {
        validate_iri(graph)?;
        let cached = if is_admin {
            None
        } else {
            let cached = state
                .auth_db
                .get_accessible_graph_iris_cached(user_id)
                .map_err(|e| AppError::Internal(e.to_string()))?;
            if !cached.0.contains(graph.as_str())
                && !is_authorized_version_graph(state, graph, &versions_map, user_id)?
            {
                return Ok(ScopeGraphs::Empty);
            }
            Some(cached)
        };
        let graphs = layered_version_graphs(state, graph, cached.as_ref().map(|c| &c.0))
            .unwrap_or_else(|| vec![graph.clone()]);
        return Ok(ScopeGraphs::Set(graphs));
    }

    if let Some(ds_ids) = scope_dataset_ids(
        state,
        params.dataset_id.as_deref(),
        params.dataset_ids.as_deref(),
        params.org_id.as_deref(),
        params.org_ids.as_deref(),
    )? {
        let scoped = scope_dataset_graphs(state, &ds_ids, &versions_map, user_id, is_admin)?;
        return Ok(if scoped.is_empty() {
            ScopeGraphs::Empty
        } else {
            ScopeGraphs::Set(scoped)
        });
    }

    if is_admin {
        Ok(ScopeGraphs::All)
    } else {
        let cached = state
            .auth_db
            .get_accessible_graph_iris_cached(user_id)
            .map_err(|e| AppError::Internal(e.to_string()))?;
        if cached.0.is_empty() {
            Ok(ScopeGraphs::Empty)
        } else {
            Ok(ScopeGraphs::Set(cached.0.iter().cloned().collect()))
        }
    }
}

#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
pub struct BrowseTripleParams {
    pub graph: Option<String>,
    pub subject: Option<String>,
    pub predicate: Option<String>,
    pub object: Option<String>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    /// Opt-in exact row count. When omitted, the response returns `has_more`
    /// via a cheap LIMIT+1 probe instead of a full COUNT.
    pub count: Option<bool>,
    /// Filter mode: `"exact"` (default — match IRIs/literals verbatim) or
    /// `"contains"` (case-insensitive substring match against the term's
    /// stringified value, including the graph IRI).
    pub match_mode: Option<String>,
    /// Free-text quick-search substring. Matched case-insensitively against
    /// every column (subject, predicate, object, graph). Combined with the
    /// per-field filters via AND (a row must satisfy all per-field filters
    /// AND have `q` somewhere).
    pub q: Option<String>,
    /// Scope browse results to all named graphs belonging to this dataset ID.
    /// When `graph` is also supplied, `graph` takes precedence (single-graph
    /// drill-down). Non-admin users are additionally restricted to graphs they
    /// can access.
    pub dataset_id: Option<String>,
    /// Comma-separated list of dataset IDs. Scopes results to the union of all
    /// named graphs registered under those datasets. Unioned with `dataset_id`
    /// and with the organisation scopes below. Non-admin users are additionally
    /// restricted to graphs they can access.
    pub dataset_ids: Option<String>,
    /// Scope browse results to all named graphs of all datasets owned by this
    /// organisation ID. Unioned with any dataset scope rather than overridden by
    /// it. Non-admin users are additionally restricted to graphs they can access.
    pub org_id: Option<String>,
    /// Comma-separated list of organisation IDs, for a scope spanning several
    /// organisations. Unioned with `org_id` and with the dataset scopes.
    pub org_ids: Option<String>,
    /// Optional per-dataset version map: comma-separated `datasetId:version`
    /// pairs. For a dataset with a pinned version, results come from that
    /// version's snapshot graphs instead of its live graphs. Datasets absent
    /// from the map (or mapped to `live`) use live data.
    pub versions: Option<String>,
    /// Advanced filter chips as a JSON string: an array of
    /// `{ "field": "subject|predicate|object|graph", "value": "...",
    /// "mode": "exact|contains" }`. Chips on the same field are OR-ed; different
    /// fields are AND-ed (and AND-ed with the legacy single-field params + `q`).
    /// `mode` defaults to `contains`. Used by the triple browser's chip filters.
    pub filters: Option<String>,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct BrowseResourceParams {
    pub iri: String,
    pub graph: Option<String>,
    /// Scope to all named graphs belonging to this dataset ID. Mirrors
    /// `BrowseTripleParams` so the graph view can expand a resource within the
    /// same scope as the initial browse load. `graph` takes precedence.
    pub dataset_id: Option<String>,
    /// Comma-separated dataset IDs; union of their named graphs, unioned in turn
    /// with `dataset_id` and the organisation scopes.
    pub dataset_ids: Option<String>,
    /// Scope to all datasets owned by this organisation ID.
    pub org_id: Option<String>,
    /// Comma-separated organisation IDs, for a scope spanning several
    /// organisations.
    pub org_ids: Option<String>,
    /// Per-dataset version pins (comma-separated `datasetId:version`). A pinned
    /// dataset is read from its version snapshot graphs instead of live graphs.
    pub versions: Option<String>,
}

/// GET /api/browse/graphs — list named graphs accessible to the caller
///
/// Uses the in-memory graph index for O(1) graph enumeration and counts
/// instead of running per-graph SPARQL COUNT queries.
pub async fn browse_graphs(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
) -> Result<impl IntoResponse, AppError> {
    let user_id = user.as_deref().map(|u| u.user_id.as_str());
    let is_admin = user.as_deref().map(|u| u.is_admin()).unwrap_or(false);

    let mut result = Vec::new();

    // Filter to accessible graphs
    let accessible_set: std::collections::HashSet<String> = if is_admin {
        state
            .store
            .named_graphs()?
            .iter()
            .map(|g| g.as_str().to_string())
            .collect()
    } else {
        let cached_graphs = state
            .auth_db
            .get_accessible_graph_iris_cached(user_id)
            .map_err(|e| AppError::Internal(e.to_string()))?;
        cached_graphs.0.clone()
    };

    // Default graph (only shown to admins) — direct O(1) cache lookup,
    // no need to scan the full graph_counts list.
    if is_admin {
        let default_count = state.store.graph_count_cached(None).unwrap_or(0);
        result.push(serde_json::json!({
            "iri": null,
            "name": "Default Graph",
            "count": default_count,
        }));
    }

    // Iterate the accessible set directly (typically smaller than the full
    // graph index, especially for non-admin users) instead of scanning all
    // graphs and discarding the inaccessible ones.
    result.reserve(accessible_set.len() + 1);
    for iri in &accessible_set {
        let count = state
            .store
            .graph_count_cached(Some(iri.as_str()))
            .unwrap_or(0);
        result.push(serde_json::json!({
            "iri": iri,
            "name": iri.rsplit('/').next().unwrap_or(iri.as_str()),
            "count": count,
        }));
    }

    Ok(Json(result))
}

/// Empty `/api/browse/triples` response, used when the caller has no graphs in
/// scope. Includes an exact `total` of 0 when a count was requested so the UI
/// resolves to "0 triples" rather than leaving the count unknown.
fn empty_browse_body(limit: usize, offset: usize, want_count: bool) -> serde_json::Value {
    let mut body = serde_json::json!({
        "triples": [],
        "has_more": false,
        "limit": limit,
        "offset": offset,
    });
    if want_count {
        body["total"] = serde_json::json!(0);
    }
    body
}

/// Parse the `versions` browse param: comma-separated `datasetId:version` pairs
/// into a map. A pair with an empty/`live` version means "live data for that dataset".
fn parse_versions_map(s: &str) -> std::collections::HashMap<String, String> {
    s.split(',')
        .filter_map(|pair| {
            let pair = pair.trim();
            if pair.is_empty() {
                return None;
            }
            let mut it = pair.splitn(2, ':');
            let k = it.next()?.trim().to_string();
            let v = it.next().unwrap_or("").trim().to_string();
            if k.is_empty() {
                None
            } else {
                Some((k, v))
            }
        })
        .collect()
}

/// True when `version` names a real snapshot (not live/latest/current/empty).
fn is_pinned_version(version: &str) -> bool {
    !matches!(version.trim(), "" | "live" | "latest" | "current")
}

/// Build the delta versions a `versions=` pin names before the pin is
/// resolved to graphs (delta note §3.3): their graphs are empty until built.
/// Only datasets the caller can see are considered — the resolution after
/// this answers 404 for the rest — and an anonymous caller never builds
/// (503 with `Retry-After`).
async fn ensure_pinned_versions_built(
    state: &AppState,
    versions: Option<&str>,
    user: Option<&AuthenticatedUser>,
) -> Result<(), AppError> {
    let Some(versions) = versions else {
        return Ok(());
    };
    let uid = user.map(|u| u.user_id.as_str());
    for (ds_id, v) in parse_versions_map(versions) {
        if !is_pinned_version(&v) {
            continue;
        }
        let Ok(Some(ds)) = state.auth_db.get_dataset(&ds_id) else {
            continue;
        };
        if !state.auth_db.can_access_dataset(uid, &ds).unwrap_or(false) {
            continue;
        }
        if let Some(record) = crate::dataset_versions::registry::get_version(
            &state.store,
            &state.base_url,
            &ds_id,
            v.trim(),
        ) {
            crate::dataset_versions::materialise::ensure_built(state, &record, uid.is_none())
                .await?;
        }
    }
    Ok(())
}

/// The set of SNAPSHOT graph IRIs in `version` of `dataset_id` that a caller who
/// cannot write the dataset must not read: those whose SOURCE (live) graph is
/// flagged `private`, or was when it was detached from the dataset
/// (`dataset_versions::handlers::withheld_sources`).
///
/// A version snapshot copies *all* of a dataset's selected graphs — including
/// private ones — into version-scoped IRIs (`{base}/dataset/{id}/version/{v}/…`).
/// Those snapshot IRIs are absent from `list_dataset_graph_entries` (which only
/// records the LIVE graphs), so a naive `private.contains(snapshot_iri)` check
/// never matches and would leak private data to viewers through a pinned-version
/// read. To filter correctly we map each snapshot graph back to its source via
/// the version's `source_map` and drop snapshots whose source is private. A
/// snapshot the map does not tie to a source is dropped as well, as the version
/// data and saved-query paths do.
///
/// The label is trimmed exactly as [`version_snapshot_graphs`] trims it, so both
/// resolve the same version. Returns an empty set for live data and for a dataset
/// with no private graph. Fails closed: a pinned version that cannot be read, or
/// private flags that cannot be listed, are an error — an empty set would hide
/// nothing. Callers MUST only apply this filter to non-writers.
fn private_snapshot_graphs(
    state: &AppState,
    dataset_id: &str,
    version: &str,
) -> Result<std::collections::HashSet<String>, AppError> {
    let version = version.trim();
    if !is_pinned_version(version) {
        return Ok(std::collections::HashSet::new());
    }
    // The graphs flagged private now, and those that were private when they
    // left the dataset: the one set every version read withholds.
    let private_sources = crate::dataset_versions::handlers::withheld_sources(state, dataset_id)?;
    if private_sources.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let ver = crate::dataset_versions::registry::get_version(
        &state.store,
        state.base_url.as_str(),
        dataset_id,
        version,
    )
    .ok_or_else(|| AppError::NotFound(format!("dataset version '{version}' not found")))?;
    // Map snapshot → source via the version's recorded graph map, keeping the
    // snapshot IRIs whose source is private, plus any snapshot it leaves unmapped.
    let mapped: std::collections::HashSet<&str> = ver
        .source_map
        .iter()
        .map(|m| m.snapshot_graph.as_str())
        .collect();
    let unmapped: Vec<String> = ver
        .snapshot_graphs
        .iter()
        .filter(|g| !mapped.contains(g.as_str()))
        .cloned()
        .collect();
    Ok(ver
        .source_map
        .into_iter()
        .filter(|m| private_sources.contains(&m.source_graph))
        .map(|m| m.snapshot_graph)
        .chain(unmapped)
        .collect())
}

#[cfg(test)]
mod private_snapshot_tests {
    use super::private_snapshot_graphs;
    use crate::auth::models::{OwnerType, SystemRole, Visibility};
    use crate::dataset_versions::models::{DatasetVersion, VersionStatus};
    use crate::dataset_versions::{registry, snapshot_as_version};
    use crate::server::error::AppError;
    use crate::server::AppState;
    use crate::store::TripleStore;

    const PUB: &str = "http://example.org/g/public";
    const PRIV: &str = "http://example.org/g/private";

    /// A dataset with a public and a private graph, both snapshotted into
    /// version `1.0.0`. Returns the state and the private graph's snapshot IRI.
    fn state_with_version() -> (AppState, String) {
        let state = AppState::test_default_with_store(TripleStore::in_memory().unwrap());
        let db = &state.auth_db;
        db.create_user("owner", "owner", "owner@test.com", "hash", SystemRole::User)
            .unwrap();
        db.create_dataset(
            "ds1",
            "DS1",
            None,
            OwnerType::User,
            "owner",
            Visibility::Public,
            None,
        )
        .unwrap();
        for g in [PUB, PRIV] {
            db.add_dataset_graph("ds1", g).unwrap();
            state
                .store
                .update(&format!(
                    "INSERT DATA {{ GRAPH <{g}> {{ <urn:s> <urn:p> <urn:o> }} }}"
                ))
                .unwrap();
        }
        db.set_dataset_graph_private("ds1", PRIV, true).unwrap();
        let ver = snapshot_as_version(
            &state.store,
            state.base_url.as_str(),
            "ds1",
            "1.0.0",
            &[PUB.to_string(), PRIV.to_string()],
            VersionStatus::Published,
            None,
            None,
        )
        .unwrap();
        let snap = ver
            .source_map
            .iter()
            .find(|m| m.source_graph == PRIV)
            .map(|m| m.snapshot_graph.clone())
            .unwrap();
        (state, snap)
    }

    /// The label is trimmed as `version_snapshot_graphs` trims it, so a padded
    /// label withholds the same snapshot as the plain one.
    #[test]
    fn a_padded_label_withholds_the_same_snapshot() {
        let (state, priv_snap) = state_with_version();
        for label in ["1.0.0", " 1.0.0", "1.0.0 ", "\t1.0.0\n"] {
            let private = private_snapshot_graphs(&state, "ds1", label).unwrap();
            assert_eq!(
                private,
                std::collections::HashSet::from([priv_snap.clone()]),
                "{label:?}"
            );
        }
        for live in ["", " ", "live", " latest ", "current"] {
            let private = private_snapshot_graphs(&state, "ds1", live).unwrap();
            assert!(private.is_empty(), "{live:?}");
        }
    }

    /// A pinned label that names no readable version is refused rather than read
    /// as "nothing private", which would serve every snapshot graph.
    #[test]
    fn an_unreadable_pinned_version_fails_closed() {
        let (state, _) = state_with_version();
        for label in ["9.9.9", "1.0.0 x", "1.0.0%20"] {
            assert!(
                matches!(
                    private_snapshot_graphs(&state, "ds1", label),
                    Err(AppError::NotFound(_))
                ),
                "{label:?}"
            );
        }
    }

    /// A snapshot graph the version's map does not tie to a source is withheld.
    #[test]
    fn an_unmapped_snapshot_is_withheld() {
        let (state, _) = state_with_version();
        let base = state.base_url.as_str();
        let stray = format!("{base}/dataset/ds1/version/2.0.0/stray");
        let mut record = DatasetVersion::checkpoint(
            "ds1",
            "2.0.0",
            VersionStatus::Draft,
            format!("{base}/dataset/ds1/version/2.0.0"),
            Vec::new(),
            None,
            None,
            None,
        );
        record.snapshot_graphs = vec![stray.clone()];
        registry::insert_version(&state.store, base, &record).unwrap();
        let private = private_snapshot_graphs(&state, "ds1", "2.0.0").unwrap();
        assert!(private.contains(&stray), "{private:?}");
    }
}

/// Split a comma-separated id list, dropping surrounding whitespace and empty
/// entries — `a, ,b` names two ids, and a lone `,` names none.
fn split_id_csv(csv: &str) -> Vec<String> {
    csv.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// The dataset ids a browse request is scoped to: everything named by
/// `dataset_id` and `dataset_ids`, plus every dataset of every organisation
/// named by `org_id` and `org_ids`, deduplicated.
///
/// These four used to be resolved by an if/else chain, so a request that named
/// both datasets and an organisation — what the triple browser sends as soon as
/// a user picks some datasets *and* an organisation — silently lost the
/// organisation, and both the rows and the facets came back covering the
/// datasets alone. They name one scope together.
///
/// `None` means the request carried no dataset/organisation scope at all, which
/// is not the same as an empty union: an organisation with no datasets, or an
/// empty `dataset_ids`, has always narrowed the request to nothing rather than
/// widening it to everything, and still does.
///
/// Authorisation is deliberately left to `scope_dataset_graphs`, which every
/// caller applies to the whole list: a dataset reached through an organisation
/// is filtered exactly like one named directly, so a wider scope can never mean
/// a wider view.
fn scope_dataset_ids(
    state: &AppState,
    dataset_id: Option<&str>,
    dataset_ids: Option<&str>,
    org_id: Option<&str>,
    org_ids: Option<&str>,
) -> Result<Option<Vec<String>>, AppError> {
    if dataset_id.is_none() && dataset_ids.is_none() && org_id.is_none() && org_ids.is_none() {
        return Ok(None);
    }

    let mut ids: Vec<String> = Vec::new();
    if let Some(id) = dataset_id {
        ids.push(id.to_string());
    }
    if let Some(csv) = dataset_ids {
        ids.extend(split_id_csv(csv));
    }
    for org in org_id
        .map(str::to_string)
        .into_iter()
        .chain(org_ids.map(split_id_csv).unwrap_or_default())
    {
        ids.extend(
            state
                .auth_db
                .list_datasets_by_org(&org)
                .map_err(|e| AppError::Internal(e.to_string()))?
                .into_iter()
                .map(|ds| ds.id),
        );
    }

    // A dataset named directly and again through its organisation is still one
    // dataset. `scope_dataset_graphs` deduplicates the graphs it returns, so this
    // is not what keeps rows from appearing twice; it spares the repeated
    // per-dataset resolution and authorisation behind each duplicate id.
    ids.sort();
    ids.dedup();
    Ok(Some(ids))
}

/// Resolve the scoped named-graph set for a set of datasets, honouring an
/// optional per-dataset version map. For a pinned version we authorise at the
/// dataset level (the snapshot graphs are not in the live accessible-graph set)
/// and trust the version's snapshot graphs; for live datasets we intersect their
/// live graphs with the caller's accessible set (admins see all).
fn scope_dataset_graphs(
    state: &AppState,
    ds_ids: &[String],
    versions: &std::collections::HashMap<String, String>,
    user_id: Option<&str>,
    is_admin: bool,
) -> Result<Vec<String>, AppError> {
    let accessible = if is_admin {
        None
    } else {
        Some(
            state
                .auth_db
                .get_accessible_graph_iris_cached(user_id)
                .map_err(|e| AppError::Internal(e.to_string()))?
                .0
                .clone(),
        )
    };
    let mut out: Vec<String> = Vec::new();
    for id in ds_ids {
        if let Some(v) = versions.get(id) {
            if is_pinned_version(v) {
                // Authorise at the dataset level, then trust the snapshot graphs.
                let ds = state
                    .auth_db
                    .get_dataset(id)
                    .map_err(|e| AppError::Internal(e.to_string()))?;
                let allowed = match &ds {
                    Some(d) => state
                        .auth_db
                        .can_access_dataset(user_id, d)
                        .map_err(|e| AppError::Internal(e.to_string()))?,
                    None => false,
                };
                if !allowed {
                    continue;
                }
                // A snapshot copies private graphs too; their version-scoped IRIs are
                // not in the accessible set, so the live private filter can't see them.
                // For callers who cannot WRITE the dataset, drop snapshot graphs whose
                // SOURCE (live) graph is private so a viewer can't read it via a version.
                let can_write = match (user_id, &ds) {
                    (Some(uid), Some(d)) if !is_admin => {
                        state.auth_db.can_write_dataset(uid, d).unwrap_or(false)
                    }
                    _ => is_admin,
                };
                if let Some(snap) = version_snapshot_graphs(state, id, Some(v.as_str()))? {
                    if can_write {
                        out.extend(snap);
                    } else {
                        let private = private_snapshot_graphs(state, id, v.as_str())?;
                        out.extend(snap.into_iter().filter(|g| !private.contains(g)));
                    }
                }
                continue;
            }
        }
        // Live data: intersect this dataset's live graphs with the accessible
        // set. Its statement-provenance graph is annotations about the data,
        // not data: left out of the dataset's scope, readable by naming it
        // (`graph=`; delta note §6.3).
        let live: Vec<String> = state
            .auth_db
            .list_dataset_graphs(id)
            .map_err(|e| AppError::Internal(e.to_string()))?
            .into_iter()
            .filter(|g| !crate::provenance::is_any_statement_provenance_graph(g))
            .collect();
        match &accessible {
            None => out.extend(live),
            Some(acc) => out.extend(live.into_iter().filter(|g| acc.contains(g.as_str()))),
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// True when `graph` is a snapshot graph of one of the pinned dataset versions and
/// the caller can access that dataset — used to authorise single-graph drill-down
/// into a version snapshot (whose IRIs are absent from the live accessible set).
fn is_authorized_version_graph(
    state: &AppState,
    graph: &str,
    versions: &std::collections::HashMap<String, String>,
    user_id: Option<&str>,
) -> Result<bool, AppError> {
    for (ds_id, v) in versions {
        if !is_pinned_version(v) {
            continue;
        }
        if let Some(snap) = version_snapshot_graphs(state, ds_id, Some(v.as_str()))? {
            if snap.iter().any(|g| g == graph) {
                let ds = state
                    .auth_db
                    .get_dataset(ds_id)
                    .map_err(|e| AppError::Internal(e.to_string()))?;
                if let Some(d) = ds {
                    if state
                        .auth_db
                        .can_access_dataset(user_id, &d)
                        .map_err(|e| AppError::Internal(e.to_string()))?
                    {
                        // A snapshot of a PRIVATE source graph may only be read by a
                        // caller who can write the dataset — otherwise a viewer could
                        // read private data by drilling straight into the snapshot IRI.
                        if private_snapshot_graphs(state, ds_id, v.as_str())?.contains(graph) {
                            let can_write = match user_id {
                                Some(uid) => {
                                    state.auth_db.can_write_dataset(uid, &d).unwrap_or(false)
                                }
                                None => false,
                            };
                            if !can_write {
                                continue;
                            }
                        }
                        return Ok(true);
                    }
                }
            }
        }
    }
    Ok(false)
}

/// GET /api/browse/triples — browse triples with optional filters, scoped to accessible graphs
pub async fn browse_triples(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Query(params): Query<BrowseTripleParams>,
) -> Result<impl IntoResponse, AppError> {
    ensure_pinned_versions_built(&state, params.versions.as_deref(), user.as_deref()).await?;
    // Cap at 1 000 000 rows to guard against accidental memory exhaustion.
    // The previous 10 000 limit was unnecessarily restrictive for bulk data exports.
    let limit = params.limit.unwrap_or(100).min(1_000_000);
    let offset = params.offset.unwrap_or(0);

    let contains_mode = matches!(params.match_mode.as_deref(), Some("contains"));

    // The quick-search `q` is parsed as a boolean mini-language (AND/OR/XOR/NOT,
    // parentheses, quoted phrases) by build_q_filter, which validates each term.

    // Validate filter parameters. In `exact` mode, IRIs and literals are validated
    // separately; in `contains` mode every filter is treated as a free-form
    // substring with stricter validation (no quotes, no angle brackets).
    if contains_mode {
        if let Some(ref s) = params.subject {
            validate_substring(s)?;
        }
        if let Some(ref p) = params.predicate {
            validate_substring(p)?;
        }
        if let Some(ref o) = params.object {
            validate_substring(o)?;
        }
        if let Some(ref g) = params.graph {
            validate_substring(g)?;
        }
    } else {
        if let Some(ref s) = params.subject {
            validate_iri(s)?;
        }
        if let Some(ref p) = params.predicate {
            validate_iri(p)?;
        }
        if let Some(ref o) = params.object {
            if o.starts_with("http://") || o.starts_with("https://") || o.starts_with("urn:") {
                validate_iri(o)?;
            } else {
                validate_literal_value(o)?;
            }
        }
        if let Some(ref g) = params.graph {
            validate_iri(g)?;
        }
    }

    // Check graph access
    let user_id = user.as_deref().map(|u| u.user_id.as_str());
    let is_admin = user.as_deref().map(|u| u.is_admin()).unwrap_or(false);

    // Per-dataset version pins (datasetId:version). Empty when not version-scoped.
    let versions_map = params
        .versions
        .as_deref()
        .map(parse_versions_map)
        .unwrap_or_default();

    // Advanced filter chips (subject/predicate/object/graph). Chips on the same
    // field are OR-ed; different fields are AND-ed. Each value is validated by
    // `chip_clause` before interpolation, so the same injection guards apply.
    let chips: Vec<BrowseFilterChip> = match params.filters.as_deref() {
        Some(raw) if !raw.trim().is_empty() => serde_json::from_str(raw)
            .map_err(|_| AppError::BadRequest("invalid filters parameter".to_string()))?,
        _ => Vec::new(),
    };
    if chips.len() > 64 {
        return Err(AppError::BadRequest(
            "too many filter chips (max 64)".to_string(),
        ));
    }

    // A request pinned to a blank node has no SPARQL form (see the blank-node
    // browse path above), so it is served from the quad index instead. Detected
    // before any clause is built, which leaves `chip_clause`'s blank-node guard
    // to reject only the shapes no scan can anchor.
    if let Some(anchor) = detect_bnode_anchor(&params, &chips, contains_mode)? {
        let want_count = params.count.unwrap_or(false);
        // Mirror how the query path treats `?graph=`: a scope on the exact path,
        // but a substring filter in `contains` mode, and superseded by any graph
        // chip. `resolve_scope_graphs` reads it from `params`, so hide it when it
        // is not acting as a scope.
        let graph_is_scope = !contains_mode
            && !chips
                .iter()
                .any(|c| c.field == "graph" && !c.value.is_empty());
        let mut scope_params = params.clone();
        if !graph_is_scope {
            scope_params.graph = None;
        }
        let scope = resolve_scope_graphs(&state, &scope_params, user_id, is_admin)?;
        if matches!(scope, ScopeGraphs::Empty) {
            return Ok(Json(empty_browse_body(limit, offset, want_count)));
        }
        let filter = compile_row_filter(&params, &chips, contains_mode)?;

        let _browse_permit = state
            .browse_semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| AppError::Internal("browse concurrency limiter closed".to_string()))?;
        let store = state.store.clone();
        let body = tokio::task::spawn_blocking(move || {
            browse_blank_node_scan(
                store.store(),
                &anchor,
                &scope,
                &filter,
                limit,
                offset,
                want_count,
            )
        })
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
        return Ok(Json(body));
    }

    let mut subj_clauses: Vec<String> = Vec::new();
    let mut pred_clauses: Vec<String> = Vec::new();
    let mut obj_clauses: Vec<String> = Vec::new();
    let mut graph_clauses: Vec<String> = Vec::new();
    let mut vocab_clauses: Vec<String> = Vec::new();
    // Negated chips (`neg: true`): rows matching the clause are excluded. Each
    // exclusion ANDs independently (drop the row if it matches ANY of them), so
    // they share one list and emit one FILTER each — unlike the OR-ed positive
    // buckets above.
    let mut neg_clauses: Vec<String> = Vec::new();

    // ── Bind single exact-IRI chips into the triple pattern ────────────────────
    // An `exact` chip compiles to `FILTER(?s = <iri>)`, which leaves the pattern
    // fully unbound so the engine range-scans the whole scope and post-filters.
    // sparopt has no equality-into-pattern rewrite (`push_filters` only wraps a
    // QuadPattern in a Filter), so this is a full scan for a point lookup —
    // measured ~1.2s vs ~0.2s for the bound form on a 3.1M-triple store, paid
    // twice by every graph-view node expansion.
    //
    // A field qualifies only when it has EXACTLY ONE positive chip, in `exact`
    // mode, whose value is an IRI. Two positive chips on a field are OR-ed, so
    // binding either one would silently drop rows.
    //
    // `graph` is deliberately NOT eligible: substituting `GRAPH <chipvalue>`
    // would drop ?g from the pattern, so the ACL-bearing `VALUES ?g { … }` would
    // no longer join on anything — a cross-tenant read. Graph narrowing keeps
    // going through the ACL-checked candidate set.
    #[derive(Default)]
    struct BindSlot {
        iri: Option<String>,
        poisoned: bool,
    }
    impl BindSlot {
        fn offer(&mut self, iri: Option<&str>) {
            match iri {
                Some(v) if self.iri.is_none() && !self.poisoned => self.iri = Some(v.to_string()),
                // Second positive chip on this field (OR-ed), or a non-bindable
                // value — fall back to the FILTER form for the whole field.
                _ => {
                    self.poisoned = true;
                    self.iri = None;
                }
            }
        }
    }
    let is_iri_value =
        |v: &str| v.starts_with("http://") || v.starts_with("https://") || v.starts_with("urn:");
    let mut bind_s = BindSlot::default();
    let mut bind_p = BindSlot::default();
    let mut bind_o = BindSlot::default();

    for chip in &chips {
        if chip.value.is_empty() {
            continue;
        }
        let mode = chip.mode.as_deref().unwrap_or("contains");
        // Record bindability BEFORE the clause is built, for positive chips only.
        // A negated chip stays a FILTER and does not disturb a positive binding:
        // the variable is still bound by the BIND we emit alongside the pattern.
        if !chip.neg.unwrap_or(false) {
            let exact = mode == "exact";
            match chip.field.as_str() {
                "subject" => bind_s
                    .offer((exact && is_iri_value(&chip.value)).then_some(chip.value.as_str())),
                "predicate" => bind_p
                    .offer((exact && is_iri_value(&chip.value)).then_some(chip.value.as_str())),
                // Only IRI-valued object chips: for other values chip_clause emits
                // `str(?o) = "v"`, which deliberately also matches typed and
                // language-tagged literals AND an IRI of the same lexical form,
                // whereas `?s ?p "v"` matches only the plain literal.
                "object" => bind_o
                    .offer((exact && is_iri_value(&chip.value)).then_some(chip.value.as_str())),
                _ => {}
            }
        }
        let clause = match chip.field.as_str() {
            "subject" => chip_clause("s", &chip.value, mode, false)?,
            "predicate" => chip_clause("p", &chip.value, mode, false)?,
            "object" => chip_clause("o", &chip.value, mode, true)?,
            "graph" => chip_clause("g", &chip.value, mode, false)?,
            "vocabulary" => vocab_clause(&chip.value, mode)?,
            _ => {
                return Err(AppError::BadRequest(
                    "filter field must be subject, predicate, object, graph, or vocabulary"
                        .to_string(),
                ))
            }
        };
        if chip.neg.unwrap_or(false) {
            neg_clauses.push(format!("!({clause})"));
            continue;
        }
        match chip.field.as_str() {
            "subject" => subj_clauses.push(clause),
            "predicate" => pred_clauses.push(clause),
            "object" => obj_clauses.push(clause),
            "graph" => graph_clauses.push(clause),
            "vocabulary" => vocab_clauses.push(clause),
            _ => unreachable!("field validated above"),
        }
    }
    // NOTE: the decision to drop a field's equality FILTER is deliberately deferred
    // until after the legacy single-field params below have had their say — a legacy
    // param can poison a chip-derived binding, and clearing the chip's clause here
    // would then lose that constraint entirely.
    // Graph chips scan/bind ?g, which the single-graph fast path doesn't expose,
    // so any graph chip — positive or negated — forces a ?g-binding branch (ACL
    // still enforced by the candidate ?g set in every branch).
    let has_graph_chips = chips
        .iter()
        .any(|c| c.field == "graph" && !c.value.is_empty());

    // In exact mode the graph filter is bound directly via `GRAPH <iri>` and is
    // ACL-checked here. In contains mode the same access check is enforced by
    // restricting the candidate graphs (VALUES ?g { … }) to the accessible set.
    let exact_graph = if contains_mode || has_graph_chips {
        None
    } else {
        params.graph.as_ref()
    };
    // The graphs an exact graph stands for when it is the base graph of a model
    // version kept in sub-graphs (see `layered_version_graphs`); `None` when the
    // graph is read as itself.
    let mut layered_graphs: Option<Vec<String>> = None;
    if let Some(graph) = exact_graph {
        let cached_graphs = if is_admin {
            None
        } else {
            let cached_graphs = state
                .auth_db
                .get_accessible_graph_iris_cached(user_id)
                .map_err(|e| AppError::Internal(e.to_string()))?;
            // Allow a live accessible graph, or a snapshot graph of a pinned
            // version on a dataset the caller can access (snapshot IRIs are not
            // part of the live accessible set).
            if !cached_graphs.0.contains(graph.as_str())
                && !is_authorized_version_graph(&state, graph, &versions_map, user_id)?
            {
                return Err(AppError::NotFound("Graph not found".to_string()));
            }
            Some(cached_graphs)
        };
        layered_graphs =
            layered_version_graphs(&state, graph, cached_graphs.as_ref().map(|c| &c.0));
    }

    let mut filters = Vec::new();
    if contains_mode {
        // Lower-case both the term's stringification and the needle so the match
        // is case-insensitive — users typing "Person" still find rdf:type Person.
        if let Some(ref s) = params.subject {
            filters.push(format!(
                "FILTER(CONTAINS(LCASE(STR(?s)), LCASE(\"{}\")))",
                s
            ));
        }
        if let Some(ref p) = params.predicate {
            filters.push(format!(
                "FILTER(CONTAINS(LCASE(STR(?p)), LCASE(\"{}\")))",
                p
            ));
        }
        if let Some(ref o) = params.object {
            filters.push(format!(
                "FILTER(CONTAINS(LCASE(STR(?o)), LCASE(\"{}\")))",
                o
            ));
        }
        if let Some(ref g) = params.graph {
            filters.push(format!(
                "FILTER(CONTAINS(LCASE(STR(?g)), LCASE(\"{}\")))",
                g
            ));
        }
    } else {
        // Legacy single-field exact params get the same treatment as chips: bind
        // into the pattern when possible, else keep the equality FILTER.
        if let Some(ref s) = params.subject {
            bind_s.offer(is_iri_value(s).then_some(s.as_str()));
            if bind_s.iri.is_none() {
                filters.push(format!("FILTER(?s = <{}>)", s));
            }
        }
        if let Some(ref p) = params.predicate {
            bind_p.offer(is_iri_value(p).then_some(p.as_str()));
            if bind_p.iri.is_none() {
                filters.push(format!("FILTER(?p = <{}>)", p));
            }
        }
        if let Some(ref o) = params.object {
            if is_iri_value(o) {
                bind_o.offer(Some(o.as_str()));
                if bind_o.iri.is_none() {
                    filters.push(format!("FILTER(?o = <{}>)", o));
                }
            } else {
                bind_o.offer(None); // literal form — keep the lexical comparison
                filters.push(format!("FILTER(str(?o) = \"{}\")", o));
            }
        }
    }

    // Every bound term is validated exactly as chip_clause / the legacy path would
    // have, since we bypassed those calls for the bound field.
    for iri in [
        bind_s.iri.as_deref(),
        bind_p.iri.as_deref(),
        bind_o.iri.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        validate_iri(iri)?;
    }

    // Now that both chip and legacy bindings are final, a field that IS bound into
    // the pattern no longer needs its equality FILTER: the pattern restricts it, and
    // the BIND keeps the variable in scope for any other filter (`q`, vocabulary,
    // negations) that references it.
    if bind_s.iri.is_some() {
        subj_clauses.clear();
    }
    if bind_p.iri.is_some() {
        pred_clauses.clear();
    }
    if bind_o.iri.is_some() {
        obj_clauses.clear();
    }

    // The triple pattern, with any bound terms substituted. A BIND re-exposes each
    // substituted variable so the SELECT projection and every FILTER below still
    // see it. (A `SELECT (<iri> AS ?s)` projection would NOT be in scope for the
    // filters in the same group, which silently returns zero rows.)
    let bgp = {
        let term = |slot: &BindSlot, var: &str| match slot.iri.as_deref() {
            Some(iri) => format!("<{iri}>"),
            None => format!("?{var}"),
        };
        let mut binds = String::new();
        for (slot, var) in [(&bind_s, "s"), (&bind_p, "p"), (&bind_o, "o")] {
            if let Some(iri) = slot.iri.as_deref() {
                binds.push_str(&format!(" . BIND(<{iri}> AS ?{var})"));
            }
        }
        format!(
            "{} {} {}{}",
            term(&bind_s, "s"),
            term(&bind_p, "p"),
            term(&bind_o, "o"),
            binds
        )
    };

    // Free-text quick-search, parsed as a boolean mini-language (AND/OR/XOR/NOT,
    // parentheses, quoted phrases) over every bound column. ?g is bound in every
    // query branch (either as `(<iri> AS ?g)` for the single-graph case, or as the
    // GRAPH variable elsewhere) so it's safe to include in the disjunction.
    if let Some(ref q) = params.q {
        if let Some(expr) = build_q_filter(q)? {
            filters.push(format!("FILTER({})", expr));
        }
    }

    // Advanced filter chips: OR the clauses within each field, then AND the
    // per-field groups (and AND them with the legacy filters and `q` above).
    if !subj_clauses.is_empty() {
        filters.push(format!("FILTER({})", subj_clauses.join(" || ")));
    }
    if !pred_clauses.is_empty() {
        filters.push(format!("FILTER({})", pred_clauses.join(" || ")));
    }
    if !obj_clauses.is_empty() {
        filters.push(format!("FILTER({})", obj_clauses.join(" || ")));
    }
    if !graph_clauses.is_empty() {
        filters.push(format!("FILTER({})", graph_clauses.join(" || ")));
    }
    if !vocab_clauses.is_empty() {
        filters.push(format!("FILTER({})", vocab_clauses.join(" || ")));
    }
    // Negated chips: each is excluded independently (AND), so one FILTER apiece.
    for nc in &neg_clauses {
        filters.push(format!("FILTER({nc})"));
    }

    let filter_clause = filters.join("\n");

    // Build graph-scoped or accessible-graphs-scoped query.
    // ORDER BY is intentionally omitted: on large stores it forces a full sort and
    // caused 20s client timeouts. Pagination still works via stable OFFSET/LIMIT.
    //
    // By default we now skip the COUNT query entirely and issue a LIMIT+1 probe
    // to derive `has_more`. The exact total is opt-in via ?count=true — the
    // previous unconditional COUNT(*) was the main reason /browse took >1 min.
    //
    // Multi-graph scoping uses VALUES ?g { ... } rather than one FROM NAMED per
    // graph; the Oxigraph planner handles VALUES far better when a user has many
    // accessible graphs.
    let want_count = params.count.unwrap_or(false);
    let probe_limit = limit.saturating_add(1);
    // The filters sit after the GRAPH group, not inside it: SPARQL does not
    // bind the GRAPH variable inside the pattern it scopes (§18.6), so a filter
    // on `?g` (the graph chips, the `q` search) must see it from outside.
    let fc = if filter_clause.is_empty() {
        String::new()
    } else {
        format!(" {}", filter_clause)
    };

    let (query, count_query): (String, Option<String>) = if let Some(graphs) = layered_graphs {
        // The version's graphs, as a dataset's graphs are read below. `?g` is the
        // sub-graph each row comes from, not the base graph that was asked for.
        let mut values = String::with_capacity(graphs.len() * 40);
        for iri in &graphs {
            values.push('<');
            values.push_str(iri);
            values.push_str("> ");
        }
        (
            format!(
                "SELECT ?s ?p ?o ?g WHERE {{ VALUES ?g {{ {v}}} GRAPH ?g {{ {bgp} }}{fc} }} LIMIT {pl} OFFSET {off}",
                v = values, bgp = bgp, fc = fc, pl = probe_limit, off = offset,
            ),
            want_count.then(|| format!(
                "SELECT (COUNT(*) AS ?count) WHERE {{ SELECT ?s WHERE {{ VALUES ?g {{ {v}}} GRAPH ?g {{ {bgp} }}{fc} }} }}",
                v = values, bgp = bgp, fc = fc,
            )),
        )
    } else if let Some(graph) = exact_graph {
        (
            format!(
                "SELECT ?s ?p ?o ?g WHERE {{ GRAPH <{g}> {{ {bgp} }} BIND(<{g}> AS ?g){fc} }} LIMIT {pl} OFFSET {off}",
                g = graph, bgp = bgp, fc = fc, pl = probe_limit, off = offset,
            ),
            want_count.then(|| format!(
                "SELECT (COUNT(*) AS ?count) WHERE {{ SELECT ?s WHERE {{ GRAPH <{g}> {{ {bgp} }} BIND(<{g}> AS ?g){fc} }} }}",
                g = graph, bgp = bgp, fc = fc,
            )),
        )
    } else if let Some(ds_ids) = scope_dataset_ids(
        &state,
        params.dataset_id.as_deref(),
        params.dataset_ids.as_deref(),
        params.org_id.as_deref(),
        params.org_ids.as_deref(),
    )? {
        // The datasets in scope are the union of the dataset and organisation
        // parameters; their graphs come from each dataset's pinned version
        // snapshot (if any) or its live graphs.
        let scoped = scope_dataset_graphs(&state, &ds_ids, &versions_map, user_id, is_admin)?;

        if scoped.is_empty() {
            return Ok(Json(empty_browse_body(limit, offset, want_count)));
        }

        let mut values = String::with_capacity(scoped.len() * 40);
        for iri in &scoped {
            values.push('<');
            values.push_str(iri);
            values.push_str("> ");
        }
        (
            format!(
                "SELECT ?s ?p ?o ?g WHERE {{ VALUES ?g {{ {v}}} GRAPH ?g {{ {bgp} }}{fc} }} LIMIT {pl} OFFSET {off}",
                v = values, bgp = bgp, fc = fc, pl = probe_limit, off = offset,
            ),
            want_count.then(|| format!(
                "SELECT (COUNT(*) AS ?count) WHERE {{ SELECT ?s WHERE {{ VALUES ?g {{ {v}}} GRAPH ?g {{ {bgp} }}{fc} }} }}",
                v = values, bgp = bgp, fc = fc,
            )),
        )
    } else if is_admin {
        (
            format!(
                "SELECT ?s ?p ?o ?g WHERE {{ GRAPH ?g {{ {bgp} }}{fc} }} LIMIT {pl} OFFSET {off}",
                bgp = bgp, fc = fc, pl = probe_limit, off = offset,
            ),
            want_count.then(|| format!(
                "SELECT (COUNT(*) AS ?count) WHERE {{ SELECT ?s WHERE {{ GRAPH ?g {{ {bgp} }}{fc} }} }}",
                bgp = bgp, fc = fc,
            )),
        )
    } else {
        let cached_graphs = state
            .auth_db
            .get_accessible_graph_iris_cached(user_id)
            .map_err(|e| AppError::Internal(e.to_string()))?;
        let accessible = &cached_graphs.0;
        if accessible.is_empty() {
            return Ok(Json(empty_browse_body(limit, offset, want_count)));
        }
        let mut values = String::with_capacity(accessible.len() * 40);
        for iri in sorted_iris(accessible) {
            values.push('<');
            values.push_str(iri);
            values.push_str("> ");
        }
        (
            format!(
                "SELECT ?s ?p ?o ?g WHERE {{ VALUES ?g {{ {v}}} GRAPH ?g {{ {bgp} }}{fc} }} LIMIT {pl} OFFSET {off}",
                v = values, bgp = bgp, fc = fc, pl = probe_limit, off = offset,
            ),
            want_count.then(|| format!(
                "SELECT (COUNT(*) AS ?count) WHERE {{ SELECT ?s WHERE {{ VALUES ?g {{ {v}}} GRAPH ?g {{ {bgp} }}{fc} }} }}",
                v = values, bgp = bgp, fc = fc,
            )),
        )
    };

    // Bound how many browse queries run blocking work concurrently so a burst
    // of browse traffic can't exhaust the shared spawn_blocking pool. Held until
    // both the triples and (optional) count tasks complete.
    let _browse_permit = state
        .browse_semaphore
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| AppError::Internal("browse concurrency limiter closed".to_string()))?;

    let store1 = state.store.clone();
    let triples_task = tokio::task::spawn_blocking(move || {
        let results = store1.query(&query)?;
        format_sparql_results_as_triples(results)
    });

    let count_task = count_query.map(|cq| {
        let store2 = state.store.clone();
        tokio::task::spawn_blocking(move || -> usize {
            if let Ok(oxigraph::sparql::QueryResults::Solutions(mut solutions)) = store2.query(&cq)
            {
                if let Some(Ok(solution)) = solutions.next() {
                    // Use the literal's lexical value directly instead of
                    // re-parsing the term's debug/turtle string ("123"^^xsd:integer).
                    return solution
                        .get("count")
                        .and_then(|v| match v {
                            oxigraph::model::Term::Literal(lit) => {
                                lit.value().parse::<usize>().ok()
                            }
                            _ => None,
                        })
                        .unwrap_or(0);
                }
            }
            0
        })
    });

    let mut triples = triples_task
        .await
        .map_err(|e| AppError::Internal(e.to_string()))??;

    let has_more = triples.len() > limit;
    if has_more {
        triples.truncate(limit);
    }

    let mut body = serde_json::json!({
        "triples": triples,
        "has_more": has_more,
        "limit": limit,
        "offset": offset,
    });

    if let Some(task) = count_task {
        let total = task.await.unwrap_or(0);
        body["total"] = serde_json::json!(total);
    }

    Ok(Json(body))
}

/// GET /api/browse/facets — classes, properties and named graphs *present in the
/// current scope*, with counts. Reuses the same scope resolution as
/// `browse_triples` (single `graph`, else dataset/org scope with version pins,
/// else all graphs for admins / the accessible set otherwise), so the facets a
/// caller sees always match what they can browse. The frontend derives the
/// "vocabularies / namespaces" facet from the class+property IRIs and attaches
/// graph roles itself, so no extra endpoints are needed.
pub async fn browse_facets(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Query(params): Query<BrowseTripleParams>,
) -> Result<impl IntoResponse, AppError> {
    ensure_pinned_versions_built(&state, params.versions.as_deref(), user.as_deref()).await?;
    let user_id = user.as_deref().map(|u| u.user_id.as_str());
    let is_admin = user.as_deref().map(|u| u.is_admin()).unwrap_or(false);

    let empty = || serde_json::json!({ "classes": [], "properties": [], "graphs": [] });

    // Resolve the scope; `GRAPH ?g { … }` for admins with no scope, else a
    // `VALUES ?g { … }`-restricted set. Keep the resolved set — the graphs facet is
    // served from the maintained graph-count index rather than a SPARQL aggregate.
    let scope = resolve_scope_graphs(&state, &params, user_id, is_admin)?;
    let scoped_graphs: Option<Vec<String>> = match &scope {
        ScopeGraphs::Set(graphs) => Some(graphs.clone()),
        _ => None,
    };
    let (open, close) = match &scope {
        ScopeGraphs::Empty => return Ok(Json(empty())),
        ScopeGraphs::All => ("GRAPH ?g { ".to_string(), " }".to_string()),
        ScopeGraphs::Set(graphs) => {
            let mut values = String::with_capacity(graphs.len() * 40);
            for iri in sorted_iris(graphs) {
                values.push('<');
                values.push_str(iri);
                values.push_str("> ");
            }
            (
                format!("VALUES ?g {{ {values}}} GRAPH ?g {{ "),
                " }".to_string(),
            )
        }
    };

    const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
    let cls_q = format!(
        "SELECT ?cls (COUNT(DISTINCT ?s) AS ?c) WHERE {{ {open}?s a ?cls{close} }} GROUP BY ?cls ORDER BY DESC(?c) LIMIT 300"
    );
    let prop_q = format!(
        "SELECT ?p (COUNT(*) AS ?c) WHERE {{ {open}?s ?p ?o . FILTER(?p != <{RDF_TYPE}>){close} }} GROUP BY ?p ORDER BY DESC(?c) LIMIT 300"
    );
    let _browse_permit = state
        .browse_semaphore
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| AppError::Internal("browse concurrency limiter closed".to_string()))?;

    // The class and property aggregates are genuine scans; run them CONCURRENTLY
    // rather than back-to-back in one blocking task. Both handles must be spawned
    // before the first await — that is what buys the overlap, not the join itself.
    // (One semaphore permit still bounds the whole request, matching browse_triples,
    // which likewise fans out to two blocking tasks under a single permit.)
    let cls_task = {
        let store = state.store.clone();
        tokio::task::spawn_blocking(move || collect_facet(&store, &cls_q, "cls"))
    };
    let prop_task = {
        let store = state.store.clone();
        tokio::task::spawn_blocking(move || collect_facet(&store, &prop_q, "p"))
    };

    // The graphs facet was `SELECT ?g (COUNT(*)) … GROUP BY ?g` — a full scan of
    // every quad in scope purely to recover per-graph totals the process already
    // maintains in an index (the same one /api/browse/graphs serves). ~1.5s → ~0ms.
    let graphs_facet = {
        let store = state.store.clone();
        tokio::task::spawn_blocking(move || {
            let mut rows: Vec<(String, u64)> = match scoped_graphs {
                Some(graphs) => graphs
                    .into_iter()
                    .filter_map(|iri| {
                        // `or_else` mirrors try_fast_count: an index miss must fall
                        // back to a real count, never silently drop the graph.
                        let n = store
                            .graph_count_cached(Some(&iri))
                            .or_else(|| store.count_graph(Some(&iri)).ok())?;
                        (n > 0).then_some((iri, n as u64))
                    })
                    .collect(),
                // Admin, unscoped. `GRAPH ?g` never binds the default graph, so a
                // `None` key must not become an empty-labelled facet.
                None => store
                    .graph_counts()
                    .into_iter()
                    .filter_map(|(iri, n)| iri.filter(|_| n > 0).map(|i| (i, n as u64)))
                    .collect(),
            };
            // Explicit IRI tie-break: index iteration order is unspecified, so
            // without it the rail reshuffles between two identical refreshes.
            rows.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            rows.truncate(1000);
            rows.into_iter()
                .map(|(iri, count)| serde_json::json!({ "iri": iri, "count": count }))
                .collect::<Vec<_>>()
        })
    };

    let (classes, properties, graphs) = tokio::try_join!(cls_task, prop_task, graphs_facet)
        .map_err(|e| AppError::Internal(e.to_string()))?;

    Ok(Json(
        serde_json::json!({ "classes": classes, "properties": properties, "graphs": graphs }),
    ))
}

/// Pull `{ iri, count }` rows out of an aggregate facet query.
fn collect_facet(
    store: &crate::store::TripleStore,
    query: &str,
    key: &str,
) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    if let Ok(oxigraph::sparql::QueryResults::Solutions(solutions)) = store.query(query) {
        for sol in solutions.filter_map(|s| s.ok()) {
            let iri = match sol.get(key) {
                Some(oxigraph::model::Term::NamedNode(n)) => n.as_str().to_string(),
                _ => continue,
            };
            let count = match sol.get("c") {
                Some(oxigraph::model::Term::Literal(l)) => l.value().parse::<u64>().unwrap_or(0),
                _ => 0,
            };
            out.push(serde_json::json!({ "iri": iri, "count": count }));
        }
    }
    out
}

/// GET /api/browse/resource — get all triples about a resource (scoped to accessible graphs)
pub async fn browse_resource(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Query(params): Query<BrowseResourceParams>,
) -> Result<impl IntoResponse, AppError> {
    ensure_pinned_versions_built(&state, params.versions.as_deref(), user.as_deref()).await?;
    let iri = &params.iri;

    // Validate IRI parameters
    validate_iri(iri)?;
    if let Some(ref g) = params.graph {
        validate_iri(g)?;
    }

    let user_id = user.as_deref().map(|u| u.user_id.as_str());
    let is_admin = user.as_deref().map(|u| u.is_admin()).unwrap_or(false);

    // Build FROM + FROM NAMED clauses scoped to accessible graphs.
    //
    // Even for admins we always inject FROM clauses, because store data lives in
    // named graphs — without FROM, default-graph queries (the kind we issue here)
    // return nothing.
    // Graphs this request may read. Drives BOTH the SPARQL path (FROM clauses)
    // and the blank-node path (a low-level quad scan — SPARQL cannot address a
    // stored blank node by its label).
    //
    // The base graph of a model version kept in sub-graphs stands for the
    // version's graphs (see `layered_version_graphs`): scoped to the empty base
    // graph alone, a term of the model came back with no statement, no label
    // and nothing to follow.
    let mut layered_graphs: Option<Vec<String>> = None;
    if let Some(ref graph) = params.graph {
        let accessible = if is_admin {
            None
        } else {
            let cached_graphs = state
                .auth_db
                .get_accessible_graph_iris_cached(user_id)
                .map_err(|e| AppError::Internal(e.to_string()))?;
            if !cached_graphs.0.contains(graph.as_str()) {
                return Err(AppError::NotFound("Graph not found".to_string()));
            }
            Some(cached_graphs)
        };
        layered_graphs = layered_version_graphs(&state, graph, accessible.as_ref().map(|c| &c.0));
    }
    // The one graph to bind with `GRAPH <…>`, when the request names a graph
    // that stands for itself.
    let single_graph: Option<&str> = match layered_graphs {
        Some(_) => None,
        None => params.graph.as_deref(),
    };
    let mut search_graphs: Vec<String> = if let Some(ref graph) = params.graph {
        layered_graphs
            .clone()
            .unwrap_or_else(|| vec![graph.clone()])
    } else if let Some(ds_ids) = scope_dataset_ids(
        &state,
        params.dataset_id.as_deref(),
        params.dataset_ids.as_deref(),
        params.org_id.as_deref(),
        params.org_ids.as_deref(),
    )? {
        // Honour the browse scope (dataset/org + version pins), mirroring
        // browse_triples → resolve_scope_graphs, so expanding a resource in the
        // graph view reads the same (possibly version-snapshot) graphs as the
        // initial scoped load — not the broad accessible set. Access control is
        // enforced inside scope_dataset_graphs.
        let versions_map = params
            .versions
            .as_deref()
            .map(parse_versions_map)
            .unwrap_or_default();
        let scoped = scope_dataset_graphs(&state, &ds_ids, &versions_map, user_id, is_admin)?;
        if scoped.is_empty() {
            return Ok(Json(serde_json::json!({
                "iri": iri,
                "label": null,
                "outgoing": [],
                "incoming": [],
                "bnodes": {},
                "reason": "no_accessible_graphs",
            })));
        }
        scoped
    } else {
        let cached_graphs = state
            .auth_db
            .get_accessible_graph_iris_cached(user_id)
            .map_err(|e| AppError::Internal(e.to_string()))?;
        let visible: &std::collections::HashSet<String> = if is_admin {
            &cached_graphs.1
        } else {
            &cached_graphs.0
        };
        if visible.is_empty() {
            return Ok(Json(serde_json::json!({
                "iri": iri,
                "label": null,
                "outgoing": [],
                "incoming": [],
                "bnodes": {},
                "reason": "no_accessible_graphs",
            })));
        }
        visible.iter().cloned().collect()
    };

    // Blank-node subjects (`_:label`) can't be re-queried in SPARQL — a `_:x`
    // there is a fresh variable, and `<_:label>` parses as a relative IRI, so the
    // old code returned nothing and clicking a blank node opened an empty page.
    // Oxigraph preserves blank-node labels in storage, so resolve them via the
    // low-level quad API instead, scoped to the authorized graphs.
    if let Some(bnode_label) = iri.strip_prefix("_:") {
        let (outgoing, bnodes, incoming) = resolve_blank_node(
            state.store.store(),
            bnode_label,
            &search_graphs,
            MAX_BNODE_DEPTH,
        );
        return Ok(Json(serde_json::json!({
            "iri": iri,
            "label": null,
            "outgoing": outgoing,
            "incoming": incoming,
            "bnodes": bnodes,
        })));
    }

    // Dataset nodes: a dataset's DCAT description (title, members, contact),
    // its API services and its version history all live in `urn:system:*` graphs
    // that are deliberately excluded from general user SPARQL scoping. Without
    // them a clicked dataset IRI renders an empty node. So when the requested IRI
    // is a dataset IRI the caller may access, widen the scope to that dataset's
    // metadata graph plus the two shared registries — just for this browse. The
    // queries below only ever match the specific dataset IRI, so pulling in the
    // shared registries cannot leak other datasets' rows.
    if let Some(ds_id) = dataset_id_from_iri(iri, &state.base_url) {
        if let Ok(Some(ds)) = state.auth_db.get_dataset(&ds_id) {
            if state
                .auth_db
                .can_access_dataset(user_id, &ds)
                .unwrap_or(false)
            {
                search_graphs.push(crate::auth::dataset_graph::dataset_metadata_graph_iri(
                    &ds_id,
                ));
                search_graphs.push(crate::saved_queries::metadata::REGISTRY_GRAPH.to_string());
                search_graphs.push(crate::dataset_versions::registry::REGISTRY_GRAPH.to_string());
            }
        }
    }

    let from_clauses: Option<String> = if single_graph.is_some() {
        None // specific graph injected via GRAPH <…> in the query template below
    } else {
        let mut clauses = String::new();
        for g in &search_graphs {
            clauses.push_str(&format!("FROM <{}>\nFROM NAMED <{}>\n", g, g));
        }
        Some(clauses)
    };

    let build_query = |template: &str| -> String {
        if let Some(ref clauses) = from_clauses {
            inject_from_clauses(template, clauses)
        } else {
            template.to_string()
        }
    };

    // Outgoing triples (resource as subject) plus the triples of any blank nodes
    // reachable from it — a bounded Concise Bounded Description. Fetched in ONE
    // query so blank-node labels are internally consistent: a bnode that appears
    // as an object in `outgoing` is the same label that keys `bnodes`. (SPARQL
    // blank-node labels are scoped to a single result set, so we cannot re-query
    // a bnode by label across separate queries — hence the single-query closure.)
    const MAX_BNODE_DEPTH: usize = 5;
    let outgoing_query = build_query(&build_resource_closure_query(
        iri,
        single_graph,
        MAX_BNODE_DEPTH,
    ));

    // Incoming triples (resource as object)
    // Incoming links, capped. A high-in-degree hub (an rdf:type class node can have
    // 170k referrers) returned 29MB / 170k rows in 13-16s, then the client laid out
    // 170k table rows and a 170k-edge cytoscape graph. `ORDER BY` forced oxigraph to
    // sort ALL matches before the truncation (~7.9s vs ~1.0s for a bare LIMIT), and
    // the client re-sorts anyway (ResourceDetail byPredThenSubject), so the server
    // sort was pure waste. LIMIT 501 lets us detect "more than 500" from the row
    // count without a second query.
    const INCOMING_CAP: usize = 500;
    let incoming_query = build_query(&if let Some(graph) = single_graph {
        format!(
            "SELECT ?s ?p WHERE {{ GRAPH <{}> {{ ?s ?p <{}> }} }} LIMIT {}",
            graph,
            iri,
            INCOMING_CAP + 1
        )
    } else {
        format!(
            "SELECT ?s ?p WHERE {{ ?s ?p <{}> }} LIMIT {}",
            iri,
            INCOMING_CAP + 1
        )
    });

    // Both queries are CPU-bound store work. They used to run inline on a Tokio
    // worker with no concurrency bound, unlike every sibling browse handler — and a
    // single resource page fans out up to five of these concurrently, parking five
    // workers. Take a permit and move them onto the blocking pool, and run the two
    // concurrently (only the closure needs single-query blank-node label scoping).
    let _browse_permit = state
        .browse_semaphore
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| AppError::Internal("browse concurrency limiter closed".to_string()))?;

    let out_task = {
        let store = state.store.clone();
        tokio::task::spawn_blocking(move || -> Result<_, AppError> {
            split_resource_closure(store.query(&outgoing_query)?)
        })
    };
    let in_task = {
        let store = state.store.clone();
        tokio::task::spawn_blocking(move || -> Result<_, AppError> {
            format_sparql_results_as_pairs(store.query(&incoming_query)?, "s", "p")
        })
    };
    let (out_res, in_res) =
        tokio::try_join!(out_task, in_task).map_err(|e| AppError::Internal(e.to_string()))?;
    let (outgoing, bnodes) = out_res?;
    let mut incoming = in_res?;
    // Signal truncation to the client (label reads "500+") and cap the payload.
    let incoming_truncated = incoming.len() > INCOMING_CAP;
    incoming.truncate(INCOMING_CAP);

    // The label comes out of the closure we already have — the depth-0 branch of
    // build_resource_closure_query is `<iri> ?p ?o`, so rdfs:label is already in
    // `outgoing`. The old dedicated third query was not only redundant, it was
    // BROKEN in the `?graph=` case: `from_clauses` is None there, so it got neither
    // a FROM nor a GRAPH and evaluated against the (empty) default graph, always
    // returning null.
    // Shape note: this stays the full `format_term` object ({type, value, …}),
    // exactly what the dedicated query produced — not a bare string.
    const RDFS_LABEL: &str = "http://www.w3.org/2000/01/rdf-schema#label";
    let label = outgoing
        .iter()
        .find(|row| {
            row.get("p")
                .and_then(|p| p.get("value"))
                .and_then(|v| v.as_str())
                == Some(RDFS_LABEL)
        })
        .and_then(|row| row.get("o"))
        .cloned();

    Ok(Json(serde_json::json!({
        "iri": iri,
        "label": label,
        "outgoing": outgoing,
        "incoming": incoming,
        "incoming_truncated": incoming_truncated,
        "bnodes": bnodes,
    })))
}

/// GET /api/browse/stats — store statistics scoped to accessible graphs
pub async fn browse_stats(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
) -> Result<impl IntoResponse, AppError> {
    let user_id = user.as_deref().map(|u| u.user_id.as_str());
    let is_admin = user.as_deref().map(|u| u.is_admin()).unwrap_or(false);

    // Served entirely from the write-maintained graph-count index (the same one
    // /health and /api/browse/graphs already trust) — O(#graphs) DashMap reads, no
    // store scan. The old code was a full COUNT: for a non-admin it built a
    // 34-graph FROM/FROM NAMED prologue and ran `SELECT (COUNT(*))`, which
    // try_fast_count refuses for multiple FROM, so it materialised a ~3.1M-row scan
    // (~2.7s cold) on the endpoint the landing page hits; the admin path called
    // `store.len()`, an O(N) RocksDB key scan. Neither used spawn_blocking, so it
    // blocked a Tokio worker — now there is no multi-second work to offload.
    let (total_triples, named_graph_count) = if is_admin {
        (
            state.store.cached_total_triples(),
            state.store.cached_named_graph_count(),
        )
    } else {
        let cached_graphs = state
            .auth_db
            .get_accessible_graph_iris_cached(user_id)
            .map_err(|e| AppError::Internal(e.to_string()))?;
        let accessible = &cached_graphs.0;
        // Sum the per-graph counts. `.or_else(count_graph)` mirrors try_fast_count's
        // fallback so a momentarily-lagging index can't silently undercount. This is
        // a quad-sum (a triple counted once per graph it appears in), which equals
        // the old RDF-merge COUNT(*) when the accessible graphs are triple-disjoint
        // — true here (version snapshots, the only duplicate source, are excluded
        // from dataset_graphs) and consistent with /api/browse/graphs.
        let total: usize = accessible
            .iter()
            .map(|iri| {
                state
                    .store
                    .graph_count_cached(Some(iri))
                    .or_else(|| state.store.count_graph(Some(iri)).ok())
                    .unwrap_or(0)
            })
            .sum();
        (total, accessible.len())
    };

    Ok(Json(serde_json::json!({
        "total_triples": total_triples,
        "named_graphs": named_graph_count,
        "version": env!("CARGO_PKG_VERSION"),
    })))
}

// ─── Browse Suggest ───────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct BrowseSuggestParams {
    /// Which field to suggest values for: "subject", "predicate", "object", or "graph"
    pub field: String,
    /// Optional prefix to filter suggestions
    pub prefix: Option<String>,
    /// Maximum number of suggestions (default 30, max 200)
    pub limit: Option<usize>,
    /// Optional: restrict suggestions to a single dataset's graphs (used by the
    /// API-service variable autocomplete to stay scoped to the relevant data).
    pub dataset: Option<String>,
    /// Optional: when suggesting subjects/objects, only consider triples whose
    /// predicate is this IRI — position-aware completion for `{{param}}` values.
    pub predicate: Option<String>,
}

/// Reject anything that could break out of an `<iri>` term in injected SPARQL.
fn valid_suggest_iri(iri: &str) -> bool {
    (iri.starts_with("http://") || iri.starts_with("https://") || iri.starts_with("urn:"))
        && !iri.contains(['<', '>', '"', '{', '}', '\\', '|', '^', '`', ' '])
        && !iri.contains(char::is_control)
}

/// GET /api/browse/suggest — return distinct values for a triple-browser field
pub async fn browse_suggest(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Query(params): Query<BrowseSuggestParams>,
) -> Result<impl IntoResponse, AppError> {
    let limit = params.limit.unwrap_or(30).min(200);
    let user_id = user.as_deref().map(|u| u.user_id.as_str());
    let is_admin = user.as_deref().map(|u| u.is_admin()).unwrap_or(false);

    // Validate prefix if it looks like an IRI
    let prefix = params.prefix.as_deref().unwrap_or("");
    if (prefix.starts_with("http://")
        || prefix.starts_with("https://")
        || prefix.starts_with("urn:"))
        && prefix.contains('>')
    {
        return Err(AppError::BadRequest("Invalid prefix".to_string()));
    }

    // The variable name in SPARQL for the selected field
    let var = match params.field.as_str() {
        "subject" => "s",
        "predicate" => "p",
        "object" => "o",
        "graph" => "g",
        _ => {
            return Err(AppError::BadRequest(
                "field must be subject, predicate, object, or graph".to_string(),
            ))
        }
    };

    // Build prefix filter. Validate (not just quote-escape) the prefix: a trailing
    // backslash would otherwise escape the closing quote we append and corrupt the
    // generated SPARQL. `validate_substring` rejects `\ " < > ` ` and control chars.
    let filter = if prefix.is_empty() {
        String::new()
    } else {
        validate_substring(prefix)?;
        format!(" FILTER(STRSTARTS(STR(?{}), \"{}\"))", var, prefix)
    };

    // Optional predicate constraint (subject/object completion only).
    let predicate_term = match params.predicate.as_deref().filter(|p| !p.is_empty()) {
        None => "?p".to_string(),
        Some(p) if params.field == "subject" || params.field == "object" => {
            if !valid_suggest_iri(p) {
                return Err(AppError::BadRequest("invalid predicate IRI".to_string()));
            }
            format!("<{p}>")
        }
        Some(_) => "?p".to_string(),
    };

    // Build the base query pattern
    let pattern = if params.field == "graph" {
        format!("GRAPH ?g {{ ?s ?p ?o }}{}", filter)
    } else {
        format!(
            "GRAPH ?g {{ ?s {pred} ?o{} }}",
            filter,
            pred = predicate_term
        )
    };

    let base_query = format!(
        "SELECT DISTINCT ?{var} WHERE {{ {pattern} }} LIMIT {limit}",
        var = var,
        pattern = pattern,
        limit = limit,
    );

    // Determine the graph set to scope to:
    //   - an explicit `dataset` (only if the caller can access it) → that dataset's graphs;
    //   - otherwise non-admins are scoped to their accessible graphs; admins see all.
    let scoped_graphs: Option<Vec<String>> = if let Some(ds_id) = params.dataset.as_deref() {
        match state
            .auth_db
            .get_dataset(ds_id)
            .map_err(|e| AppError::Internal(e.to_string()))?
        {
            Some(ds)
                if state
                    .auth_db
                    .can_access_dataset(user_id, &ds)
                    .unwrap_or(false) =>
            {
                // Scope to the graphs this caller may READ: a viewer (or an
                // anonymous caller on a public dataset) must not get private
                // graphs' values suggested. Writers still see everything.
                Some(
                    state
                        .auth_db
                        .list_readable_dataset_graphs(user_id, &ds)
                        .map_err(|e| AppError::Internal(e.to_string()))?,
                )
            }
            // Unknown or inaccessible dataset → no suggestions (non-fatal for the UI).
            _ => return Ok(Json(serde_json::json!({ "values": [] }))),
        }
    } else if is_admin {
        None
    } else {
        Some(
            state
                .auth_db
                .get_accessible_graph_iris_cached(user_id)
                .map_err(|e| AppError::Internal(e.to_string()))?
                .0
                .iter()
                .cloned()
                .collect(),
        )
    };

    let query = match scoped_graphs {
        None => base_query,
        Some(graphs) => {
            if graphs.is_empty() {
                return Ok(Json(serde_json::json!({ "values": [] })));
            }
            let mut from_clauses = String::new();
            for iri in sorted_iris(&graphs) {
                from_clauses.push_str(&format!("FROM NAMED <{}>\n", iri));
            }
            inject_from_clauses(&base_query, &from_clauses)
        }
    };

    let mut values: Vec<serde_json::Value> = Vec::new();
    if let Ok(oxigraph::sparql::QueryResults::Solutions(solutions)) = state.store.query(&query) {
        for sol in solutions.filter_map(|s| s.ok()) {
            if let Some(term) = sol.get(var) {
                values.push(format_term(term));
            }
        }
    }

    Ok(Json(serde_json::json!({ "values": values })))
}

// ─── Dataset SPARQL Service Endpoint ──────────────────────────────────────────

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct DatasetSparqlParams {
    pub query: Option<String>,
    /// Optional dataset version label. When set to a real version, the query is
    /// scoped to that version's snapshot graphs instead of the live graphs.
    /// Empty / "live" / "latest" / "current" mean live data.
    pub version: Option<String>,
}

/// Resolve the snapshot graphs for an explicit dataset version label.
/// Returns `Ok(None)` for live data (empty / "live" / "latest" / "current"),
/// or `Ok(Some(graphs))` for a pinned version. Errors if the version is unknown.
fn version_snapshot_graphs(
    state: &AppState,
    dataset_id: &str,
    version: Option<&str>,
) -> Result<Option<Vec<String>>, AppError> {
    let v = match version.map(str::trim) {
        None | Some("") | Some("live") | Some("latest") | Some("current") => return Ok(None),
        Some(v) => v,
    };
    let ver = crate::dataset_versions::registry::get_version(
        &state.store,
        state.base_url.as_str(),
        dataset_id,
        v,
    )
    .ok_or_else(|| AppError::NotFound(format!("dataset version '{v}' not found")))?;
    Ok(Some(ver.snapshot_graphs))
}

/// GET /api/datasets/:dataset_id/services/:service_slug/sparql?query=...
pub async fn dataset_sparql_query(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Path((dataset_id, service_slug)): Path<(String, String)>,
    Query(params): Query<DatasetSparqlParams>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let query = params
        .query
        .ok_or_else(|| AppError::BadRequest("Missing 'query' parameter".to_string()))?;

    let accept = headers
        .get(ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/sparql-results+json");

    execute_dataset_query(
        &state,
        user.as_deref(),
        &dataset_id,
        &service_slug,
        &query,
        params.version.as_deref(),
        accept,
    )
    .await
}

/// POST /api/datasets/:dataset_id/services/:service_slug/sparql
pub async fn dataset_sparql_post(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Path((dataset_id, service_slug)): Path<(String, String)>,
    Query(params): Query<DatasetSparqlParams>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, AppError> {
    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_lowercase();

    let accept = headers
        .get(ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/sparql-results+json");

    // For POST the query lives in the body; the version (if any) is a URL query param.
    let version = params.version.as_deref();

    let body_str = String::from_utf8(body.to_vec())
        .map_err(|_| AppError::BadRequest("Invalid UTF-8".to_string()))?;

    if content_type.starts_with("application/sparql-query") {
        execute_dataset_query(
            &state,
            user.as_deref(),
            &dataset_id,
            &service_slug,
            &body_str,
            version,
            accept,
        )
        .await
    } else if content_type.starts_with("application/x-www-form-urlencoded") {
        let form: Vec<(String, String)> = url::form_urlencoded::parse(body_str.as_bytes())
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let query = form
            .iter()
            .find(|(k, _)| k == "query")
            .map(|(_, v)| v.as_str())
            .ok_or_else(|| AppError::BadRequest("Missing 'query' in form body".to_string()))?;
        // A version supplied in the form body overrides the URL one.
        let form_version = form
            .iter()
            .find(|(k, _)| k == "version")
            .map(|(_, v)| v.as_str());
        execute_dataset_query(
            &state,
            user.as_deref(),
            &dataset_id,
            &service_slug,
            query,
            form_version.or(version),
            accept,
        )
        .await
    } else {
        execute_dataset_query(
            &state,
            user.as_deref(),
            &dataset_id,
            &service_slug,
            &body_str,
            version,
            accept,
        )
        .await
    }
}

async fn execute_dataset_query(
    state: &AppState,
    user: Option<&AuthenticatedUser>,
    dataset_id: &str,
    service_slug: &str,
    query: &str,
    version: Option<&str>,
    accept: &str,
) -> Result<Response, AppError> {
    // Check dataset access
    let dataset = state
        .auth_db
        .get_dataset(dataset_id)
        .map_err(|e| AppError::Internal(e.to_string()))?
        .ok_or_else(|| AppError::NotFound("Dataset not found".to_string()))?;

    let user_id = user.map(|u| u.user_id.as_str());
    if !state
        .auth_db
        .can_access_dataset(user_id, &dataset)
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::NotFound("Dataset not found".to_string()));
    }

    // Find the service and its graphs. A deactivated service answers exactly like
    // a missing one, for every caller — the dataset's writers included: switching
    // a service off is how an owner stops its endpoint answering (the dataset page
    // stops showing its URL), and a writer can reactivate it or use /sparql.
    let service = state
        .auth_db
        .get_sparql_service_by_slug(dataset_id, service_slug)
        .map_err(|e| AppError::Internal(e.to_string()))?
        .filter(|s| s.is_active)
        .ok_or_else(|| AppError::NotFound("Service not found".to_string()))?;

    // One normalised label for both version lookups below: the snapshot graphs
    // and the private filter must resolve the same version. The filter used to
    // get the raw label, so `?version=1.0.0%20` found the snapshot but no version
    // to filter by, and served every snapshot graph, private ones included.
    let version = version.map(str::trim);

    // When a version is pinned, scope to that version's snapshot graphs instead of
    // the service's live graphs (dataset access was already checked above, and the
    // version belongs to this dataset). Otherwise use the service graphs, falling
    // back to all dataset graphs so the service works without manual registration.
    if let Some(v) = version.map(str::trim).filter(|v| is_pinned_version(v)) {
        if let Some(record) = crate::dataset_versions::registry::get_version(
            &state.store,
            &state.base_url,
            dataset_id,
            v,
        ) {
            crate::dataset_versions::materialise::ensure_built(state, &record, user.is_none())
                .await?;
        }
    }
    let graphs = if let Some(snapshot) = version_snapshot_graphs(state, dataset_id, version)? {
        snapshot
    } else {
        let service_graphs = state
            .auth_db
            .list_service_graphs(&service.id)
            .map_err(|e| AppError::Internal(e.to_string()))?;
        if service_graphs.is_empty() {
            state
                .auth_db
                .list_dataset_graphs(dataset_id)
                .map_err(|e| AppError::Internal(e.to_string()))?
        } else {
            // Serve only graphs the dataset holds. Adding a graph checks this,
            // but a row made before it did, one an admin added ahead of
            // registering its graph, or one whose graph was detached since
            // would otherwise read a graph outside the dataset — another
            // tenant's, or a `urn:system:` graph. A service left with none
            // serves nothing; it does not widen to the whole dataset.
            service_graphs
                .into_iter()
                .filter(|g| {
                    crate::auth::dataset_graph::dataset_holds_graph(
                        &state.auth_db,
                        &state.base_url,
                        dataset_id,
                        g,
                    )
                })
                .collect()
        }
    };

    // Drop graphs flagged `private` for callers who cannot write the dataset, so a
    // viewer (or anonymous user on a public dataset) cannot read a graph the owner
    // marked private — matching the global /sparql path (get_accessible_graph_iris).
    let can_write = match user {
        Some(u) => state
            .auth_db
            .can_write_dataset(&u.user_id, &dataset)
            .unwrap_or(false),
        None => false,
    };
    let graphs: Vec<String> = if can_write {
        graphs
    } else {
        // A failed lookup refuses the read rather than counting as "nothing private".
        let mut private: std::collections::HashSet<String> = state
            .auth_db
            .list_dataset_graph_entries(dataset_id)
            .map_err(|e| AppError::Internal(e.to_string()))?
            .into_iter()
            .filter(|e| e.private)
            .map(|e| e.graph_iri)
            .collect();
        // For a pinned version, `graphs` are SNAPSHOT IRIs that do not appear in
        // `list_dataset_graph_entries`; without mapping them back to their source
        // the private filter above is a no-op and private data leaks to viewers.
        // Add the snapshot IRIs whose SOURCE (live) graph is private (no-op for
        // live reads, where `private_snapshot_graphs` returns empty).
        if let Some(v) = version {
            private.extend(private_snapshot_graphs(state, dataset_id, v)?);
        }
        graphs
            .into_iter()
            .filter(|g| !private.contains(g))
            .collect()
    };

    // Fast path: detect "list all non-empty named graphs" queries and answer from the
    // in-memory graph index.  The pattern `GRAPH ?g { ?s ?p ?o }` forces Oxigraph to
    // enumerate every triple in every accessible graph (O(total_triples)), whereas the
    // graph index gives the same answer in O(N_graphs).  This makes the common
    // fetchGraphNames call ~100x faster on large datasets.
    if let Some(graph_var) = detect_graph_listing_query(query) {
        let sorted: Vec<String> = if graphs.is_empty() {
            Vec::new()
        } else {
            let mut filtered: Vec<String> = graphs
                .iter()
                .filter(|iri| {
                    state
                        .store
                        .graph_count_cached(Some(iri.as_str()))
                        .unwrap_or(1)
                        > 0
                })
                .cloned()
                .collect();
            filtered.sort();
            filtered
        };

        let bindings: Vec<serde_json::Value> = sorted
            .iter()
            .map(|iri| serde_json::json!({ &graph_var: { "type": "uri", "value": iri } }))
            .collect();

        let body = serde_json::json!({
            "head": { "vars": [&graph_var] },
            "results": { "bindings": bindings }
        });
        let bytes = serde_json::to_vec(&body).map_err(|e| AppError::Internal(e.to_string()))?;
        return Ok((
            StatusCode::OK,
            [(CONTENT_TYPE, "application/sparql-results+json")],
            bytes,
        )
            .into_response());
    }

    // Re-scope the query to the service's graphs. Any FROM / FROM NAMED clause the caller
    // supplied is intersected with these graphs (see scope_query_to_authorized), so a query
    // cannot name a graph from outside this dataset/service to read it. When the service has
    // no graphs the helper scopes to a non-existent graph, returning empty rather than
    // scanning the entire store.
    let graph_set: std::collections::HashSet<String> = graphs.iter().cloned().collect();
    run_scoped_sparql(state, query, &graph_set, accept).await
}

/// Cancels a query's evaluation when dropped armed: the request stopped waiting
/// for its first result (the query timeout, or a client that went away) and
/// nothing will read the rest. Without it the evaluation ran on to the end on
/// its blocking thread, taking a core from every query after it.
struct CancelOnDrop(Option<oxigraph::sparql::CancellationToken>);

impl CancelOnDrop {
    fn new(token: oxigraph::sparql::CancellationToken) -> Self {
        Self(Some(token))
    }

    /// The response is streaming: leave the evaluation alone.
    fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(token) = self.0.take() {
            token.cancel();
        }
    }
}

/// Execute `query` restricted to `graph_set`, streaming the serialised result.
///
/// This is the shared core behind the dataset-service endpoint and the saved-query
/// API: the query is first re-scoped with [`scope_query_to_authorized`] (the read
/// boundary), prefixes are auto-resolved, and the result is streamed through a
/// bounded channel so large CONSTRUCT/DESCRIBE responses are not fully buffered.
/// A query that fails to compile or evaluate surfaces as an `Err(AppError)` before
/// any body bytes are sent, so callers can react (e.g. notify on a broken `latest`).
pub(crate) async fn run_scoped_sparql(
    state: &AppState,
    query: &str,
    graph_set: &std::collections::HashSet<String>,
    accept: &str,
) -> Result<Response, AppError> {
    let effective_query = scope_query_to_authorized(query, graph_set);

    // Auto-resolve prefixes
    let resolved = resolve_prefixes(state, &effective_query).await;
    let final_query_str = resolved.as_deref().unwrap_or(&effective_query).to_string();

    // Fail-closed read boundary: confirm the rewritten query names only `graph_set`
    // (the service/saved-query scope), so a literal-spliced or unstripped `FROM`
    // clause cannot widen it to graphs outside the service. See
    // [`ensure_query_within_scope`].
    ensure_query_within_scope(&final_query_str, graph_set)?;

    // Stream serialisation through a channel so large CONSTRUCT/DESCRIBE
    // results are not fully buffered before the first byte is sent.
    let store = state.store.clone();
    let accept_owned = accept.to_string();
    let (ct_tx, ct_rx) = oneshot::channel::<Result<&'static str, AppError>>();
    let (chunk_tx, chunk_rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(8);
    let cancel = oxigraph::sparql::CancellationToken::new();
    let cancel_eval = cancel.clone();

    tokio::task::spawn_blocking(move || {
        let results = match store.query_cancellable(&final_query_str, Some(&cancel_eval)) {
            Ok(r) => r,
            Err(e) => {
                let _ = ct_tx.send(Err(AppError::from(e)));
                return;
            }
        };

        enum Mode {
            Tabular(ResultFormat),
            Graph(GraphFormat),
        }
        let mode = match &results {
            oxigraph::sparql::QueryResults::Solutions(_)
            | oxigraph::sparql::QueryResults::Boolean(_) => {
                Mode::Tabular(negotiate_result_format(&accept_owned))
            }
            oxigraph::sparql::QueryResults::Graph(_) => {
                Mode::Graph(negotiate_graph_format(&accept_owned))
            }
        };
        let content_type = match mode {
            Mode::Tabular(f) => f.content_type(),
            Mode::Graph(f) => f.content_type(),
        };
        if ct_tx.send(Ok(content_type)).is_err() {
            return;
        }

        let mut writer = ChannelWriter::new(chunk_tx.clone());
        let result = match mode {
            Mode::Tabular(f) => serialize_results_to(results, f, &mut writer),
            Mode::Graph(f) => serialize_graph_to(results, f, &mut writer),
        };
        // Emit the tail of the buffered stream before reporting success —
        // otherwise every response loses the bytes since the last full chunk.
        let result = result.and_then(|()| writer.finish().map_err(|e| e.to_string()));
        if let Err(msg) = result {
            let _ = chunk_tx.blocking_send(Err(std::io::Error::other(msg)));
        }
    });

    // M-1: bound time-to-first-byte with the configured query timeout, matching the
    // main `/sparql` endpoint. Without this the dataset-service and saved-query
    // `/run` paths (some anonymously reachable) could run pathological queries
    // unbounded.
    let timeout = std::time::Duration::from_secs(state.query_timeout_secs);
    let pending = CancelOnDrop::new(cancel);
    let content_type = tokio::time::timeout(timeout, ct_rx)
        .await
        .map_err(|_| AppError::BadRequest("Query execution timed out".to_string()))?
        .map_err(|_| AppError::Internal("Query task aborted".to_string()))??;
    pending.disarm();

    let body = axum::body::Body::from_stream(receiver_stream(chunk_rx));
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, content_type)
        .body(body)
        .unwrap())
}

/// Detect queries whose sole purpose is listing named graphs that contain at least one
/// triple, e.g.:
///   SELECT DISTINCT ?g WHERE { GRAPH ?g { ?s ?p ?o } } ORDER BY ?g
///   select ?g where { graph ?g { ?subject ?pred ?obj } }
///
/// The pattern is: SELECT clause projects exactly one variable, WHERE clause contains a
/// single GRAPH ?<same-var> { ?<v> ?<v> ?<v> } block where the inner triple variables
/// are not projected.  Returns the projected graph variable name (without `?`) when
/// matched, or `None` otherwise.
fn detect_graph_listing_query(query: &str) -> Option<String> {
    let q_upper = query.to_ascii_uppercase();

    // Must be a SELECT query
    let select_pos = q_upper.find("SELECT")?;
    let where_pos = q_upper[select_pos..]
        .find("WHERE")
        .map(|i| select_pos + i)?;

    // Collect projected variables between SELECT and WHERE (uppercased for case-insensitivity)
    let select_clause_upper = query[select_pos + 6..where_pos].to_ascii_uppercase();
    let select_vars_upper = select_clause_upper
        .replace("DISTINCT", "")
        .replace("REDUCED", "")
        .replace("ALL", "");
    let projected: Vec<&str> = select_vars_upper
        .split_whitespace()
        .filter(|t| t.starts_with('?'))
        .collect();
    // Must project exactly one variable (not `*`, not multiple vars)
    if projected.len() != 1 {
        return None;
    }

    // Find "GRAPH" keyword in the WHERE clause
    let where_clause_upper = &q_upper[where_pos..];
    let graph_pos = where_clause_upper.find("GRAPH ")?;
    let after_graph = query[where_pos + graph_pos + 6..].trim_start();

    // Must be followed by a variable (not a named-graph IRI <...>)
    if !after_graph.starts_with('?') {
        return None;
    }

    // Extract the graph variable name (without `?`)
    let var_end = after_graph[1..]
        .find(|c: char| !c.is_alphanumeric() && c != '_')
        .map(|i| i + 1)
        .unwrap_or(after_graph.len());
    let graph_var = &after_graph[1..var_end];

    // The projected variable must match the GRAPH variable
    if projected[0] != format!("?{}", graph_var).to_ascii_uppercase() {
        return None;
    }

    // After the graph variable, find the opening `{`
    let after_var = after_graph[var_end..].trim_start();
    if !after_var.starts_with('{') {
        return None;
    }

    // Find the matching closing `}` (simple — reject nested braces)
    let body_content = after_var[1..].trim_start();
    let close_pos = body_content.find('}')?;
    let body = body_content[..close_pos].trim();

    // Body must be empty OR exactly three `?variable` tokens (wildcard triple pattern)
    if !body.is_empty() {
        let tokens: Vec<&str> = body.split_whitespace().collect();
        if tokens.len() != 3 || !tokens.iter().all(|t| t.starts_with('?')) {
            return None;
        }
        // Inner variables must not be projected
        for tok in &tokens {
            if select_clause_upper.contains(tok.to_ascii_uppercase().as_str()) {
                return None;
            }
        }
    }

    Some(graph_var.to_string())
}

/// Byte index of the first top-level `WHERE` keyword (word-boundaried, followed
/// by whitespace or `{`), or `None` when the optional `WHERE` keyword is absent.
///
/// Case-insensitive comparison runs against the original bytes — uppercasing
/// into a separate buffer can change byte length for some Unicode (e.g. `ß` →
/// `SS`) and misalign the returned index against the source string.
fn first_top_level_where(query: &str) -> Option<usize> {
    let b = query.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i + 5 <= n {
        if b[i..i + 5].eq_ignore_ascii_case(b"WHERE") {
            let before_ok = i == 0 || b[i - 1].is_ascii_whitespace();
            let after_ok = i + 5 == n || matches!(b[i + 5], b' ' | b'\t' | b'\n' | b'\r' | b'{');
            if before_ok && after_ok {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// Where a `FROM` / `FROM NAMED` dataset clause must be inserted: before the
/// `WHERE` keyword, or — when it is omitted — before the group pattern's opening
/// `{`. Falls back to end-of-query (e.g. a bare `DESCRIBE <iri>`).
fn dataset_clause_anchor(query: &str) -> usize {
    first_top_level_where(query)
        .or_else(|| query.as_bytes().iter().position(|&c| c == b'{'))
        .unwrap_or(query.len())
}

/// Insert server-controlled `from_clauses` at the dataset-clause anchor,
/// preserving any dataset the caller already wrote. Use only for additive,
/// server-owned graphs (e.g. an entailment-regime graph) — never to enforce
/// access scoping, since it does not remove caller-supplied graphs.
fn inject_from_clauses(query: &str, from_clauses: &str) -> String {
    let at = dataset_clause_anchor(query);
    let (head, tail) = query.split_at(at);
    let sep = if head.is_empty() || head.ends_with(char::is_whitespace) {
        ""
    } else {
        "\n"
    };
    format!("{head}{sep}{from_clauses}{tail}")
}

/// Pull every top-level `FROM` / `FROM NAMED <iri>` clause out of `head` (the
/// text before the dataset-clause anchor), returning the requested IRIs and
/// `head` with those clauses removed.
///
/// `FROM` is a reserved keyword that is only legal in the dataset-clause
/// position, so scanning this region cannot misfire on `FROM` appearing inside
/// a triple pattern, filter expression, or string literal.
fn extract_and_strip_dataset(head: &str) -> (Vec<String>, String) {
    let b = head.as_bytes();
    let n = b.len();
    let mut iris = Vec::new();
    let mut out: Vec<u8> = Vec::with_capacity(n);
    let mut i = 0;
    while i < n {
        let boundary_before = i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_');
        let is_from = boundary_before
            && i + 4 <= n
            && b[i..i + 4].eq_ignore_ascii_case(b"FROM")
            && (i + 4 == n || b[i + 4].is_ascii_whitespace());
        if is_from {
            let mut j = i + 4;
            while j < n && b[j].is_ascii_whitespace() {
                j += 1;
            }
            // Optional NAMED keyword.
            if j + 5 <= n
                && b[j..j + 5].eq_ignore_ascii_case(b"NAMED")
                && (j + 5 == n || b[j + 5].is_ascii_whitespace())
            {
                j += 5;
                while j < n && b[j].is_ascii_whitespace() {
                    j += 1;
                }
            }
            if j < n && b[j] == b'<' {
                if let Some(rel) = b[j + 1..].iter().position(|&c| c == b'>') {
                    iris.push(head[j + 1..j + 1 + rel].to_string());
                    i = j + 1 + rel + 1; // consume through the closing '>'
                    continue;
                }
            }
        }
        out.push(b[i]);
        i += 1;
    }
    (
        iris,
        String::from_utf8(out).unwrap_or_else(|_| head.to_string()),
    )
}

/// The RDF dataset a SPARQL Protocol request names through its
/// `default-graph-uri` and `named-graph-uri` parameters (SPARQL 1.1 Protocol
/// §2.1.4), each repeatable. When either is present it replaces any `FROM` /
/// `FROM NAMED` in the query text.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ProtocolDataset {
    pub default: Vec<String>,
    pub named: Vec<String>,
}

impl ProtocolDataset {
    /// Collect a query's dataset parameters (`default-graph-uri`,
    /// `named-graph-uri`) from `key=value` pairs (a URL query string or a form
    /// body). An IRI that is not absolute is a 400.
    pub(crate) fn from_pairs<'a>(
        pairs: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<Self, AppError> {
        Self::from_pairs_named(pairs, "default-graph-uri", "named-graph-uri")
    }

    /// Collect an update's dataset parameters (`using-graph-uri`,
    /// `using-named-graph-uri`, SPARQL 1.1 Protocol §2.2.3).
    pub(crate) fn from_update_pairs<'a>(
        pairs: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<Self, AppError> {
        Self::from_pairs_named(pairs, "using-graph-uri", "using-named-graph-uri")
    }

    fn from_pairs_named<'a>(
        pairs: impl IntoIterator<Item = (&'a str, &'a str)>,
        default_key: &str,
        named_key: &str,
    ) -> Result<Self, AppError> {
        let mut out = Self::default();
        for (k, v) in pairs {
            let list = if k == default_key {
                &mut out.default
            } else if k == named_key {
                &mut out.named
            } else {
                continue;
            };
            oxigraph::model::NamedNode::new(v).map_err(|e| {
                AppError::BadRequest(format!("{k} is not an absolute IRI: <{v}>: {e}"))
            })?;
            list.push(v.to_string());
        }
        Ok(out)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.default.is_empty() && self.named.is_empty()
    }
}

/// Which graphs a query may read, for [`scope_query_dataset`].
#[derive(Clone, Copy)]
pub(crate) enum ReadScope<'a> {
    /// An admin: any graph it names, and every registered graph when it names
    /// none.
    Everything {
        registered: &'a std::collections::HashSet<String>,
    },
    /// Everyone else: only these graphs.
    Within(&'a std::collections::HashSet<String>),
}

/// Give a query the RDF dataset SPARQL 1.1 defines for it, confined to what the
/// caller may read, by parsing it and setting its dataset — never by splicing
/// text. `None` when the query does not parse with [`crate::sparql::parser`].
///
/// - The dataset the request names — the protocol's `default-graph-uri` /
///   `named-graph-uri` if given, else the query's own `FROM` / `FROM NAMED` —
///   keeps its meaning: `FROM <a>` alone makes `<a>` the default graph and
///   leaves no named graphs, `FROM NAMED <b>` alone gives an empty default
///   graph. Each graph the caller may not read is dropped, exactly as if it
///   were empty, so the answer does not reveal whether it exists.
/// - Only a request that names no dataset gets the union default: every
///   readable graph merged into the default graph (several `FROM`, merged as a
///   set), each also a named graph. This store keeps its data in named graphs,
///   so a plain `?s ?p ?o` sees it.
/// - `extra_default` (a server-owned entailment graph) joins the default graph,
///   and in the union case the named graphs too.
///
/// A dataset with nothing left in it is pinned to [`EMPTY_SCOPE_GRAPH`].
pub(crate) fn scope_query_dataset(
    query: &str,
    scope: ReadScope<'_>,
    protocol: Option<&ProtocolDataset>,
    extra_default: Option<&str>,
) -> Option<String> {
    use spargebra::algebra::QueryDataset;
    use spargebra::term::NamedNode;

    let mut parsed = crate::sparql::parser().parse_query(query).ok()?;
    let slot = match &mut parsed {
        spargebra::Query::Select { dataset, .. }
        | spargebra::Query::Construct { dataset, .. }
        | spargebra::Query::Describe { dataset, .. }
        | spargebra::Query::Ask { dataset, .. } => dataset,
    };
    let requested: Option<(Vec<String>, Vec<String>)> = match protocol {
        Some(p) if !p.is_empty() => Some((p.default.clone(), p.named.clone())),
        _ => slot.as_ref().map(|ds| {
            (
                ds.default.iter().map(|g| g.as_str().to_string()).collect(),
                ds.named
                    .iter()
                    .flatten()
                    .map(|g| g.as_str().to_string())
                    .collect(),
            )
        }),
    };
    let readable = |g: &str| match scope {
        ReadScope::Everything { .. } => true,
        ReadScope::Within(allowed) => allowed.contains(g),
    };
    // Requested lists keep their order, minus duplicates and unreadable graphs.
    let confine = |list: Vec<String>| {
        let mut seen = std::collections::HashSet::new();
        list.into_iter()
            .filter(|g| readable(g) && seen.insert(g.clone()))
            .collect::<Vec<_>>()
    };
    let (mut default, mut named, union) = match requested {
        Some((d, n)) => (confine(d), confine(n), false),
        None => {
            let all = match scope {
                ReadScope::Everything { registered } => registered,
                ReadScope::Within(allowed) => allowed,
            };
            // Sorted: `all` is a HashSet rebuilt on a TTL with a fresh
            // RandomState, and this text is the result-cache key.
            let all: Vec<String> = sorted_iris(all).into_iter().map(str::to_string).collect();
            if all.is_empty() && extra_default.is_none() {
                if let ReadScope::Everything { .. } = scope {
                    // An admin on a store with no registered graph keeps the
                    // store's own default graph.
                    return Some(query.to_string());
                }
            }
            (all.clone(), all, true)
        }
    };
    if let Some(g) = extra_default {
        if !default.iter().any(|d| d == g) {
            default.push(g.to_string());
        }
        if union && !named.iter().any(|n| n == g) {
            named.push(g.to_string());
        }
    }
    if default.is_empty() && named.is_empty() {
        // A dataset with no graph at all prints as no dataset clause, which
        // would read the store's default graph; pin it to a graph that holds
        // nothing instead (and name no graph, so `GRAPH ?g` stays empty).
        default.push(EMPTY_SCOPE_GRAPH.to_string());
    }
    let to_nodes = |list: Vec<String>| -> Vec<NamedNode> {
        list.into_iter()
            .filter_map(|g| NamedNode::new(g).ok())
            .collect()
    };
    *slot = Some(QueryDataset {
        default: to_nodes(default),
        named: Some(to_nodes(named)),
    });
    Some(parsed.to_string())
}

/// Re-scope a caller-supplied query so it can only read graphs in `authorized`.
///
/// [`scope_query_dataset`] with [`ReadScope::Within`]: the query's own
/// `FROM` / `FROM NAMED` keep their meaning, intersected with `authorized`
/// (graphs the caller may not read are dropped), and a query that names no
/// dataset is scoped to the union of the `authorized` graphs, so a plain
/// `?s ?p ?o` still sees data held in named graphs (this store keeps all data
/// in named graphs).
///
/// This is the read-access security boundary: it is what stops an
/// unauthenticated or under-privileged caller from naming a private graph in
/// `FROM NAMED <…>` to exfiltrate it. A query that does not parse falls back to
/// the textual rewriter, [`scope_query_to_authorized_text`]; the store then
/// rejects it, and [`ensure_query_within_scope`] backstops both paths.
pub(crate) fn scope_query_to_authorized(
    query: &str,
    authorized: &std::collections::HashSet<String>,
) -> String {
    scope_query_dataset(query, ReadScope::Within(authorized), None, None)
        .unwrap_or_else(|| scope_query_to_authorized_text(query, authorized))
}

/// The textual fallback of [`scope_query_to_authorized`], for a query
/// [`crate::sparql::parser`] cannot parse: strips the `FROM` / `FROM NAMED`
/// clauses it recognises, intersects them with `authorized` and injects one
/// `FROM` / `FROM NAMED` pair per graph it keeps (all of `authorized` if the
/// caller named none) before the first `WHERE`.
fn scope_query_to_authorized_text(
    query: &str,
    authorized: &std::collections::HashSet<String>,
) -> String {
    let anchor = dataset_clause_anchor(query);
    let (head, tail) = query.split_at(anchor);
    let (requested, head_clean) = extract_and_strip_dataset(head);

    let effective: Vec<&str> = if requested.is_empty() {
        authorized.iter().map(String::as_str).collect()
    } else {
        let mut seen = std::collections::HashSet::new();
        requested
            .iter()
            .map(String::as_str)
            .filter(|g| authorized.contains(*g) && seen.insert(*g))
            .collect()
    };

    // Deterministic order. `authorized` is a HashSet rebuilt every 30s (TTL), and a
    // fresh HashSet gets a fresh RandomState — so this prologue, and therefore the
    // query-cache key for EVERY non-admin /sparql query, changed on a 30s cadence
    // with no data change. It also made the browser's unordered OFFSET/LIMIT
    // pagination unstable across pages fetched either side of a refresh.
    let mut effective = effective;
    effective.sort_unstable();
    let mut from_clauses = String::new();
    if effective.is_empty() {
        // Nothing the caller may read — scope to a non-existent graph so the
        // query stays valid but returns no rows (rather than scanning the store).
        from_clauses.push_str("FROM <urn:empty:graph>\nFROM NAMED <urn:empty:graph>\n");
    } else {
        for iri in effective {
            from_clauses.push_str("FROM <");
            from_clauses.push_str(iri);
            from_clauses.push_str(">\nFROM NAMED <");
            from_clauses.push_str(iri);
            from_clauses.push_str(">\n");
        }
    }

    let sep = if head_clean.is_empty() || head_clean.ends_with(char::is_whitespace) {
        ""
    } else {
        "\n"
    };
    format!("{head_clean}{sep}{from_clauses}{tail}")
}

/// The IRI a scoped-but-empty caller is pinned to (see `scope_query_to_authorized`).
/// Always allowed by [`ensure_query_within_scope`]: it is server-injected and holds
/// no data, so a query pinned to it returns nothing.
const EMPTY_SCOPE_GRAPH: &str = "urn:empty:graph";

/// Fail-closed post-condition for the read boundary: after
/// [`scope_query_to_authorized`] (and any server-owned `FROM` injection) has
/// rewritten a non-admin query, parse the exact text about to reach the engine
/// and confirm its effective dataset names only graphs in `allowed`.
///
/// This backstops the *textual* rewriter, which cannot be made perfect: if an
/// injected `FROM` prologue landed inside a string literal (so the query ends up
/// with no dataset clause and reads every named graph), or a caller's
/// `FROM`/`FROM NAMED` clause slipped past the scanner (a prefixed-name source, no
/// space before `<`, a comment between the keyword and the IRI), the parsed query
/// would read graphs outside `allowed`. Rather than trusting the scanner, we
/// re-derive the dataset from the final query and refuse anything wider than the
/// caller may read. `allowed` is `EMPTY_SCOPE_GRAPH` plus the graphs the caller
/// may read (for the entailment path, the server-owned regime graph too).
///
/// A correctly-scoped non-admin query always carries the injected
/// `FROM <g>\nFROM NAMED <g>` prologue, so `dataset` and `dataset.named` are both
/// `Some`; either being absent means the prologue was neutralised, which we treat
/// as a scope violation. Admins never reach here — they are scoped additively over
/// every registered graph and read everything.
fn ensure_query_within_scope(
    final_query: &str,
    allowed: &std::collections::HashSet<String>,
) -> Result<(), AppError> {
    use spargebra::Query;

    let scope_error = || {
        AppError::Forbidden(
            "Query scope could not be enforced; name the graphs to read in FROM / FROM NAMED"
                .to_string(),
        )
    };

    // Parse with the same grammar the store analyses queries with (`try_fast_count`,
    // `validate_sparql`). A query the engine would also reject surfaces as a 400.
    let parsed = spargebra::SparqlParser::new()
        .parse_query(final_query)
        .map_err(|e| AppError::BadRequest(format!("query parse: {e}")))?;
    let dataset = match &parsed {
        Query::Select { dataset, .. }
        | Query::Construct { dataset, .. }
        | Query::Describe { dataset, .. }
        | Query::Ask { dataset, .. } => dataset.as_ref(),
    };
    // No dataset clause → the query reads the whole store's named graphs.
    let dataset = dataset.ok_or_else(scope_error)?;
    // `FROM` without `FROM NAMED` (`named: None`) leaves every named graph readable
    // through `GRAPH ?g { … }`; the prologue always pairs the two, so treat the
    // asymmetry as tampering.
    let named = dataset.named.as_ref().ok_or_else(scope_error)?;
    for iri in dataset.default.iter().chain(named.iter()) {
        let g = iri.as_str();
        if g != EMPTY_SCOPE_GRAPH && !allowed.contains(g) {
            return Err(AppError::Forbidden(format!(
                "Query names graph <{g}>, which is outside the graphs you may read"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod query_scoping_tests {
    use super::{
        ensure_query_within_scope, extract_and_strip_dataset, first_top_level_where,
        scope_query_dataset, scope_query_to_authorized, scope_query_to_authorized_text,
        ProtocolDataset, ReadScope,
    };
    use std::collections::HashSet;

    fn authz(iris: &[&str]) -> HashSet<String> {
        iris.iter().map(|s| s.to_string()).collect()
    }

    /// `scope_query_to_authorized` followed by the fail-closed guard: whatever the
    /// textual rewriter produces, the guard must reject any query that would read a
    /// graph outside the authorized set. The tuple is (verdict, the scoped query).
    fn scope_then_guard(query: &str, iris: &[&str]) -> (bool, String) {
        let set = authz(iris);
        let scoped = scope_query_to_authorized(query, &set);
        (ensure_query_within_scope(&scoped, &set).is_ok(), scoped)
    }

    #[test]
    fn guard_admits_a_normally_scoped_query() {
        let iris = ["http://ex.org/g/a", "http://ex.org/g/b"];
        let (ok, scoped) = scope_then_guard("SELECT * WHERE { ?s ?p ?o }", &iris);
        assert!(ok, "a plainly scoped query must pass: {scoped}");
        // A caller naming one of their own graphs is fine.
        let (ok, scoped) = scope_then_guard(
            "SELECT * FROM NAMED <http://ex.org/g/a> WHERE { GRAPH ?g { ?s ?p ?o } }",
            &iris,
        );
        assert!(ok, "naming an authorized graph must pass: {scoped}");
    }

    #[test]
    fn guard_admits_the_empty_scope_sentinel() {
        // A caller with nothing readable is pinned to `urn:empty:graph`; that
        // server-injected graph must not itself trip the guard.
        let (ok, scoped) = scope_then_guard("SELECT * WHERE { ?s ?p ?o }", &[]);
        assert!(scoped.contains("urn:empty:graph"), "{scoped}");
        assert!(ok, "the empty-scope sentinel must pass: {scoped}");
    }

    #[test]
    fn guard_rejects_a_from_named_that_the_scanner_left_in_place() {
        // No space before `<`, so the textual fallback never strips it and the
        // caller's own graph survives beside the injected prologue.
        let iris = ["http://ex.org/g/a"];
        let attack = "SELECT * FROM NAMED<http://secret/private> WHERE { GRAPH ?g { ?s ?p ?o } }";
        let set = authz(&iris);
        let scoped = scope_query_to_authorized_text(attack, &set);
        assert!(
            ensure_query_within_scope(&scoped, &set).is_err(),
            "an unstripped FROM NAMED of an unauthorized graph must be refused: {scoped}"
        );
        // The parse-based scoper reads the clause as the grammar does and drops it.
        let (ok, scoped) = scope_then_guard(attack, &iris);
        assert!(ok, "{scoped}");
        assert!(!scoped.contains("secret"), "{scoped}");
    }

    #[test]
    fn guard_rejects_a_prologue_spliced_into_a_string_literal() {
        // A ` WHERE ` inside a triple-quoted literal mis-anchors the textual
        // fallback, so the injected prologue lands inside the literal and the query
        // is left with no dataset clause — which would read every named graph.
        let iris = ["http://ex.org/g/a"];
        let attack = "SELECT ?g ?o (\"\"\"x WHERE x\"\"\" AS ?z) \
             WHERE { GRAPH ?g { ?s ?p ?o } }";
        let set = authz(&iris);
        let scoped = scope_query_to_authorized_text(attack, &set);
        assert!(
            ensure_query_within_scope(&scoped, &set).is_err(),
            "a query whose scope prologue was neutralised must be refused: {scoped}"
        );
        // Setting the dataset on the parsed query cannot be mis-anchored.
        let (ok, scoped) = scope_then_guard(attack, &iris);
        assert!(ok, "{scoped}");
        assert!(
            scoped.contains("FROM NAMED <http://ex.org/g/a>"),
            "{scoped}"
        );
    }

    /// Parse a scoped query back and return its (default, named) graph lists.
    fn dataset_of(query: &str) -> (Vec<String>, Option<Vec<String>>) {
        let parsed = crate::sparql::parser().parse_query(query).unwrap();
        let ds = match &parsed {
            spargebra::Query::Select { dataset, .. }
            | spargebra::Query::Construct { dataset, .. }
            | spargebra::Query::Describe { dataset, .. }
            | spargebra::Query::Ask { dataset, .. } => dataset.clone(),
        }
        .expect("a scoped query always has a dataset");
        (
            ds.default.iter().map(|g| g.as_str().to_string()).collect(),
            ds.named
                .map(|n| n.iter().map(|g| g.as_str().to_string()).collect()),
        )
    }

    fn strings(iris: &[&str]) -> Vec<String> {
        iris.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn from_alone_keeps_its_meaning_and_names_no_graph() {
        let set = authz(&["urn:g:a", "urn:g:b"]);
        let scoped = scope_query_to_authorized("SELECT * FROM <urn:g:a> WHERE { ?s ?p ?o }", &set);
        assert_eq!(dataset_of(&scoped), (strings(&["urn:g:a"]), Some(vec![])));
    }

    #[test]
    fn from_named_alone_keeps_an_empty_default_graph() {
        let set = authz(&["urn:g:a", "urn:g:b"]);
        let scoped = scope_query_to_authorized(
            "SELECT * FROM NAMED <urn:g:b> WHERE { GRAPH ?g { ?s ?p ?o } }",
            &set,
        );
        assert_eq!(dataset_of(&scoped), (vec![], Some(strings(&["urn:g:b"]))));
    }

    #[test]
    fn a_sub_select_without_an_outer_where_gets_the_dataset_at_the_top() {
        // No outer `WHERE` keyword: the textual rewriter spliced the prologue into
        // the inner sub-select, which the grammar does not allow (400).
        let set = authz(&["urn:g:a"]);
        let scoped =
            scope_query_to_authorized("SELECT ?s { { SELECT ?s WHERE { ?s ?p ?o } } }", &set);
        assert_eq!(
            dataset_of(&scoped),
            (strings(&["urn:g:a"]), Some(strings(&["urn:g:a"])))
        );
    }

    #[test]
    fn protocol_dataset_replaces_the_query_dataset() {
        let set = authz(&["urn:g:a", "urn:g:b", "urn:g:c"]);
        let protocol = ProtocolDataset {
            default: strings(&["urn:g:b", "urn:g:secret"]),
            named: strings(&["urn:g:c"]),
        };
        let scoped = scope_query_dataset(
            "SELECT * FROM <urn:g:a> WHERE { ?s ?p ?o }",
            ReadScope::Within(&set),
            Some(&protocol),
            None,
        )
        .unwrap();
        assert_eq!(
            dataset_of(&scoped),
            (strings(&["urn:g:b"]), Some(strings(&["urn:g:c"])))
        );
    }

    #[test]
    fn an_admin_dataset_is_kept_as_named_and_the_union_only_without_one() {
        let registered = authz(&["urn:g:a", "urn:g:b"]);
        let admin = ReadScope::Everything {
            registered: &registered,
        };
        let scoped = scope_query_dataset(
            "SELECT * FROM <urn:system:x> WHERE { ?s ?p ?o }",
            admin,
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            dataset_of(&scoped),
            (strings(&["urn:system:x"]), Some(vec![]))
        );
        let scoped = scope_query_dataset("SELECT * { ?s ?p ?o }", admin, None, None).unwrap();
        assert_eq!(
            dataset_of(&scoped),
            (
                strings(&["urn:g:a", "urn:g:b"]),
                Some(strings(&["urn:g:a", "urn:g:b"]))
            )
        );
        // No registered graph: the admin's query keeps the store's default graph.
        let none = authz(&[]);
        let q = "SELECT * { ?s ?p ?o }";
        assert_eq!(
            scope_query_dataset(q, ReadScope::Everything { registered: &none }, None, None),
            Some(q.to_string())
        );
    }

    #[test]
    fn the_entailment_graph_joins_the_default_graph() {
        let set = authz(&["urn:g:a"]);
        let named = scope_query_dataset(
            "SELECT * FROM <urn:g:a> WHERE { ?s ?p ?o }",
            ReadScope::Within(&set),
            None,
            Some("urn:entailment:rdfs"),
        )
        .unwrap();
        assert_eq!(
            dataset_of(&named),
            (strings(&["urn:g:a", "urn:entailment:rdfs"]), Some(vec![]))
        );
        let union = scope_query_dataset(
            "SELECT * { ?s ?p ?o }",
            ReadScope::Within(&set),
            None,
            Some("urn:entailment:rdfs"),
        )
        .unwrap();
        assert_eq!(
            dataset_of(&union),
            (
                strings(&["urn:g:a", "urn:entailment:rdfs"]),
                Some(strings(&["urn:g:a", "urn:entailment:rdfs"]))
            )
        );
    }

    #[test]
    fn protocol_parameters_must_be_absolute_iris() {
        assert!(ProtocolDataset::from_pairs([("default-graph-uri", "relative")]).is_err());
        let p = ProtocolDataset::from_pairs([
            ("default-graph-uri", "urn:g:a"),
            ("named-graph-uri", "urn:g:b"),
            ("default-graph-uri", "urn:g:c"),
            ("query", "ignored"),
        ])
        .unwrap();
        assert_eq!(p.default, strings(&["urn:g:a", "urn:g:c"]));
        assert_eq!(p.named, strings(&["urn:g:b"]));
    }

    /// The scoped prologue must be byte-identical for the same SET of graphs,
    /// regardless of `HashSet` iteration order.
    ///
    /// The accessible-graph set is rebuilt on a 30s TTL and each rebuild gets a
    /// fresh `RandomState`, so the order changed with no data change — which
    /// changed this prologue, which is the result-cache key. Effect: every
    /// non-admin `/sparql` query went cold roughly twice a minute. It also made
    /// the browser's unordered `OFFSET/LIMIT` pagination unstable across pages
    /// fetched either side of a refresh.
    #[test]
    fn scoped_prologue_is_stable_across_hashset_orderings() {
        let iris = [
            "http://ex.org/g/zulu",
            "http://ex.org/g/alpha",
            "http://ex.org/g/mike",
            "http://ex.org/g/bravo",
            "http://ex.org/g/echo",
        ];
        let query = "SELECT * WHERE { ?s ?p ?o }";
        let first = scope_query_to_authorized(query, &authz(&iris));

        // Independently-constructed sets: different RandomState, and we insert in a
        // different order each round to shake the iteration order further.
        for round in 0..12 {
            let mut rotated: Vec<&str> = iris.to_vec();
            rotated.rotate_left(round % iris.len());
            let set: HashSet<String> = rotated.iter().map(|s| s.to_string()).collect();
            assert_eq!(
                scope_query_to_authorized(query, &set),
                first,
                "prologue must not depend on HashSet iteration order (round {round})",
            );
        }

        // …and it still scopes to every authorised graph.
        for iri in iris {
            assert!(first.contains(&format!("FROM <{iri}>")), "{first}");
            assert!(first.contains(&format!("FROM NAMED <{iri}>")), "{first}");
        }
    }

    #[test]
    fn finds_where_case_insensitively_at_word_boundary() {
        assert_eq!(
            first_top_level_where("SELECT * WHERE { ?s ?p ?o }"),
            Some(9)
        );
        assert_eq!(first_top_level_where("select * where{?s ?p ?o}"), Some(9));
        // `?whereabouts` must not match.
        assert_eq!(
            first_top_level_where("SELECT ?whereabouts { ?s ?p ?o }"),
            None
        );
    }

    #[test]
    fn strips_caller_from_clauses_and_collects_iris() {
        let (iris, head) =
            extract_and_strip_dataset("SELECT * FROM <urn:g:a> FROM NAMED <urn:g:b> ");
        assert_eq!(iris, vec!["urn:g:a".to_string(), "urn:g:b".to_string()]);
        assert!(
            !head.contains("FROM"),
            "dataset clauses must be removed: {head:?}"
        );
        assert!(head.starts_with("SELECT *"));
    }

    // The core security property: an unauthorized graph named by the caller in
    // FROM NAMED is dropped, so the query cannot read it.
    #[test]
    fn drops_unauthorized_named_graph() {
        let scoped = scope_query_to_authorized(
            "SELECT * FROM NAMED <urn:private:grouch> WHERE { GRAPH ?g { ?s ?p ?o } }",
            &authz(&["urn:public:open"]),
        );
        assert!(
            !scoped.contains("urn:private:grouch"),
            "private graph must not survive scoping: {scoped}"
        );
        // The caller named a dataset, none of it authorized → empty sentinel scope.
        assert!(scoped.contains("urn:empty:graph"), "got: {scoped}");
    }

    #[test]
    fn keeps_authorized_graph_the_caller_requested() {
        let scoped = scope_query_to_authorized(
            "SELECT * FROM <urn:public:open> WHERE { ?s ?p ?o }",
            &authz(&["urn:public:open", "urn:public:other"]),
        );
        assert!(scoped.contains("FROM <urn:public:open>"));
        // `FROM` alone names no graph, so it is not turned into a `FROM NAMED`.
        assert!(!scoped.contains("FROM NAMED"), "got: {scoped}");
        // Intersection: a graph the caller did NOT ask for is not added back.
        assert!(!scoped.contains("urn:public:other"), "got: {scoped}");
    }

    #[test]
    fn mixed_request_keeps_only_authorized_intersection() {
        let scoped = scope_query_to_authorized(
            "SELECT * FROM <urn:public:open> FROM NAMED <urn:private:grouch> WHERE { ?s ?p ?o }",
            &authz(&["urn:public:open"]),
        );
        assert!(scoped.contains("urn:public:open"));
        assert!(!scoped.contains("urn:private:grouch"), "got: {scoped}");
    }

    #[test]
    fn no_caller_dataset_scopes_to_all_authorized() {
        let scoped =
            scope_query_to_authorized("SELECT * WHERE { ?s ?p ?o }", &authz(&["urn:g:one"]));
        assert!(scoped.contains("FROM <urn:g:one>"));
        assert!(scoped.contains("FROM NAMED <urn:g:one>"));
        assert!(!scoped.contains("urn:empty:graph"));
    }

    #[test]
    fn empty_authorized_yields_empty_sentinel() {
        let scoped = scope_query_to_authorized("SELECT * WHERE { ?s ?p ?o }", &authz(&[]));
        assert!(scoped.contains("urn:empty:graph"), "got: {scoped}");
    }

    #[test]
    fn scopes_query_without_where_keyword() {
        // WHERE is optional; the dataset clause must still land before the group `{`.
        let scoped = scope_query_to_authorized("SELECT * { ?s ?p ?o }", &authz(&["urn:g:one"]));
        let from_pos = scoped.find("FROM <urn:g:one>").expect("FROM injected");
        let brace_pos = scoped.find('{').expect("group present");
        assert!(
            from_pos < brace_pos,
            "FROM must precede the group `{{`: {scoped}"
        );
    }

    #[test]
    fn from_inside_string_literal_is_not_stripped() {
        // A `FROM` substring inside a WHERE-clause literal must be untouched.
        let q = "SELECT * WHERE { ?s ?p \"data FROM <x>\" }";
        let scoped = scope_query_to_authorized(q, &authz(&["urn:g:one"]));
        assert!(
            scoped.contains("\"data FROM <x>\""),
            "literal corrupted: {scoped}"
        );
    }
}

#[cfg(test)]
mod blank_node_resolution_tests {
    use super::resolve_blank_node;
    use crate::store::TripleStore;
    use oxigraph::io::RdfFormat;
    use oxigraph::sparql::QueryResults;

    // The blank-node browse fix assumes a label observed in a SPARQL result can be
    // re-resolved through the low-level quad API — i.e. Oxigraph preserves blank
    // node labels across both APIs. This pins that end-to-end: if it regresses,
    // clicking a blank node would silently open an empty resource page again.
    #[test]
    fn resolves_blank_node_by_sparql_observed_label() {
        let store = TripleStore::in_memory().unwrap();
        let g = "urn:test:bn";
        store
            .graph_store_put(
                Some(g),
                r#"@prefix ex: <http://ex/> .
                   ex:Bridge ex:hasGeometry [ ex:asWKT "POINT(1 2)" ; a ex:Geometry ] ."#,
                RdfFormat::Turtle,
            )
            .unwrap();

        // Capture the blank node's label exactly as SPARQL hands it to the UI.
        let label = match store
            .query(&format!(
                "SELECT ?o WHERE {{ GRAPH <{g}> {{ <http://ex/Bridge> <http://ex/hasGeometry> ?o }} }}"
            ))
            .unwrap()
        {
            QueryResults::Solutions(mut sols) => {
                let sol = sols.next().expect("a solution").expect("ok solution");
                match sol.get("o").expect("bound ?o") {
                    oxigraph::model::Term::BlankNode(bn) => bn.as_str().to_string(),
                    other => panic!("expected a blank node, got {other:?}"),
                }
            }
            _ => panic!("expected SELECT solutions"),
        };

        let (outgoing, _bnodes, incoming) =
            resolve_blank_node(store.store(), &label, &[g.to_string()], 5);

        // The blank node's own properties resolve (detail page isn't empty)…
        assert!(
            outgoing
                .iter()
                .any(|p| p["p"]["value"] == "http://ex/asWKT"),
            "expected ex:asWKT in outgoing, got {outgoing:?}"
        );
        // …and the triple pointing at it is found as an incoming reference.
        assert!(
            incoming
                .iter()
                .any(|p| p["s"]["value"] == "http://ex/Bridge"
                    && p["p"]["value"] == "http://ex/hasGeometry"),
            "expected incoming from ex:Bridge, got {incoming:?}"
        );
    }

    // A graph the caller may not read must contribute nothing, even if it holds a
    // blank node with the requested label (blank-node identity is graph-local).
    #[test]
    fn respects_graph_authorization_scope() {
        let store = TripleStore::in_memory().unwrap();
        store
            .graph_store_put(
                Some("urn:test:secret"),
                r#"<http://ex/s> <http://ex/p> [ <http://ex/q> "hidden" ] ."#,
                RdfFormat::Turtle,
            )
            .unwrap();
        let label = match store
            .query("SELECT ?o WHERE { GRAPH <urn:test:secret> { <http://ex/s> <http://ex/p> ?o } }")
            .unwrap()
        {
            QueryResults::Solutions(mut sols) => {
                match sols.next().unwrap().unwrap().get("o").unwrap() {
                    oxigraph::model::Term::BlankNode(bn) => bn.as_str().to_string(),
                    _ => panic!("expected bnode"),
                }
            }
            _ => panic!("expected solutions"),
        };
        // Scope the scan to an unrelated, empty authorized graph.
        let (outgoing, _b, incoming) =
            resolve_blank_node(store.store(), &label, &["urn:test:other".to_string()], 5);
        assert!(
            outgoing.is_empty(),
            "must not leak across graphs: {outgoing:?}"
        );
        assert!(
            incoming.is_empty(),
            "must not leak across graphs: {incoming:?}"
        );
    }
}

#[cfg(test)]
mod dataset_iri_tests {
    use super::dataset_id_from_iri;

    #[test]
    fn parses_canonical_dataset_iri() {
        let b = "http://localhost:7878";
        assert_eq!(
            dataset_id_from_iri("http://localhost:7878/dataset/spatial", b),
            Some("spatial".into())
        );
        // Trailing slash on the configured base is tolerated.
        assert_eq!(
            dataset_id_from_iri(
                "http://localhost:7878/dataset/bridge-inventory",
                "http://localhost:7878/"
            ),
            Some("bridge-inventory".into())
        );
    }

    #[test]
    fn rejects_non_dataset_iris() {
        let b = "http://localhost:7878";
        // Different base.
        assert_eq!(dataset_id_from_iri("http://elsewhere/dataset/x", b), None);
        // A graph / sub-resource (extra path segment) is not the dataset node.
        assert_eq!(
            dataset_id_from_iri("http://localhost:7878/dataset/spatial/geo", b),
            None
        );
        // The aggregate VoID dataset and empty id are not per-dataset IRIs.
        assert_eq!(
            dataset_id_from_iri("http://localhost:7878/dataset", b),
            None
        );
        assert_eq!(
            dataset_id_from_iri("http://localhost:7878/dataset/", b),
            None
        );
        // A plural REST-ish path must not be mistaken for the singular IRI.
        assert_eq!(
            dataset_id_from_iri("http://localhost:7878/datasets/spatial", b),
            None
        );
    }
}

// ─── Asset helpers ───────────────────────────────────────────────────────────

pub(crate) fn asset_iri(base_url: &str, dataset_id: &str, asset_id: &str) -> String {
    format!("{}/datasets/{}/assets/{}", base_url, dataset_id, asset_id)
}

pub(crate) fn assets_graph_iri(base_url: &str, dataset_id: &str) -> String {
    format!("{}/datasets/{}/assets", base_url, dataset_id)
}

fn sparql_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

/// Write an asset's RDF description into the dataset's assets graph. The triple
/// store is the *authority* for how an asset is modelled: in addition to the DCAT
/// distribution, the node is typed by kind (schema.org class + DCMI Type) and
/// carries kind-specific detail (image dimensions, PDF pages, 3D format, geo
/// bbox/CRS, …) derived from the bytes. See `crate::assets`.
pub(crate) fn insert_asset_triples(
    state: &AppState,
    asset: &crate::auth::models::Asset,
    dataset_id: &str,
    kind: crate::assets::AssetKind,
    meta: &crate::assets::AssetMetadata,
) -> Result<(), String> {
    let iri = asset_iri(&state.base_url, dataset_id, &asset.id);
    let graph = assets_graph_iri(&state.base_url, dataset_id);
    // Link the distribution to the canonical dataset IRI (singular, styleguide §3.3)
    // so the asset attaches to the same dataset node the catalogue/metadata use.
    let dataset_iri_str = format!(
        "{}/dataset/{}",
        state.base_url.trim_end_matches('/'),
        dataset_id
    );
    let display_title = asset.title.as_deref().unwrap_or(&asset.filename);
    let title_escaped = sparql_escape(display_title);
    let media_type = asset
        .content_type
        .split(';')
        .next()
        .unwrap_or(&asset.content_type)
        .trim();
    let media_iri = format!(
        "https://www.iana.org/assignments/media-types/{}",
        media_type
    );

    let desc_triple = if let Some(desc) = &asset.description {
        format!("\n        dct:description \"{}\" ;", sparql_escape(desc))
    } else {
        String::new()
    };
    let modified_triple = if let Some(upd) = &asset.updated_at {
        format!("\n        dct:modified \"{}\"^^xsd:dateTime ;", upd)
    } else {
        String::new()
    };
    // File-manager folder ("docs/reports"); root-level assets carry no triple.
    let folder_triple = if asset.folder.is_empty() {
        String::new()
    } else {
        format!(
            "\n        <{}folder> \"{}\" ;",
            ASSET_NS,
            sparql_escape(&asset.folder)
        )
    };

    // Kind typing: an extra rdf:type (schema.org class, always) + a coarse DCMI Type.
    // Full IRIs (not prefixed) because schema:3DModel is not a legal prefixed name.
    let (schema_class, dcmi_type) = kind.class_iris();
    let type_clause = format!(", <{}>", schema_class);
    let dcmi_triple = match dcmi_type {
        Some(d) => format!("\n        dct:type <{}> ;", d),
        None => String::new(),
    };

    // Per-kind detail predicates.
    let mut detail = String::new();
    if let Some(w) = meta.width {
        detail.push_str(&format!(
            "\n        <http://schema.org/width> \"{}\"^^xsd:integer ;",
            w
        ));
    }
    if let Some(h) = meta.height {
        detail.push_str(&format!(
            "\n        <http://schema.org/height> \"{}\"^^xsd:integer ;",
            h
        ));
    }
    if let Some(p) = meta.pages {
        detail.push_str(&format!(
            "\n        <http://schema.org/numberOfPages> \"{}\"^^xsd:integer ;",
            p
        ));
    }
    if let Some(d) = meta.duration_secs {
        detail.push_str(&format!(
            "\n        <http://schema.org/duration> \"PT{}S\"^^xsd:duration ;",
            d
        ));
    }
    if let Some(fmt) = &meta.format {
        detail.push_str(&format!(
            "\n        <http://schema.org/encodingFormat> \"{}\" ;",
            sparql_escape(fmt)
        ));
    }
    if let Some(pc) = meta.point_count {
        detail.push_str(&format!("\n        <{}pointCount> {} ;", ASSET_NS, pc));
    }
    if let Some(sum) = &meta.checksum_sha256 {
        // Integrity + dedup. SPDX checksum vocabulary (DCAT-AP convention).
        detail.push_str(&format!(
            "\n        <http://spdx.org/rdf/terms#checksum> [ \
                <http://spdx.org/rdf/terms#algorithm> <http://spdx.org/rdf/terms#checksumAlgorithm_sha256> ; \
                <http://spdx.org/rdf/terms#checksumValue> \"{}\" ] ;", sum));
    }
    if let Some(bbox) = &meta.bbox_wkt {
        // GeoSPARQL extended WKT: optional `<crs> ` prefix inside the literal value.
        let lit = match &meta.crs {
            Some(crs) => format!("<{}> {}", crs, bbox),
            None => bbox.clone(),
        };
        detail.push_str(&format!(
            "\n        dcat:bbox \"{}\"^^geo:wktLiteral ;",
            sparql_escape(&lit)
        ));
        if let Some(crs) = &meta.crs {
            detail.push_str(&format!("\n        dct:conformsTo <{}> ;", crs));
        }
    }
    // Archive detail.
    if let Some(n) = meta.entry_count {
        detail.push_str(&format!("\n        <{}entryCount> {} ;", ASSET_NS, n));
    }
    if let Some(sz) = meta.uncompressed_size {
        detail.push_str(&format!(
            "\n        <{}uncompressedSize> {} ;",
            ASSET_NS, sz
        ));
    }
    // Spreadsheet detail.
    if let Some(s) = meta.sheet_count {
        detail.push_str(&format!("\n        <{}sheetCount> {} ;", ASSET_NS, s));
    }
    if let Some(r) = meta.row_count {
        detail.push_str(&format!("\n        <{}rowCount> {} ;", ASSET_NS, r));
    }
    // A 360° equirectangular panorama (schema.org has no dedicated class; flag it).
    if meta.is_panorama {
        detail.push_str(&format!(
            "\n        <{}panorama> true ;\
             \n        <http://schema.org/encodingFormat> \"equirectangular\" ;",
            ASSET_NS
        ));
    }
    // Image capture timestamp (EXIF DateTimeOriginal).
    if let Some(ts) = &meta.captured_at {
        detail.push_str(&format!(
            "\n        <http://schema.org/dateCreated> \"{}\"^^xsd:dateTime ;",
            sparql_escape(ts)
        ));
    }
    // Audio sample rate (Hz).
    if let Some(sr) = meta.sample_rate {
        detail.push_str(&format!("\n        <{}sampleRate> {} ;", ASSET_NS, sr));
    }

    let update = format!(
        r#"PREFIX dcat: <http://www.w3.org/ns/dcat#>
PREFIX dct:  <http://purl.org/dc/terms/>
PREFIX xsd:  <http://www.w3.org/2001/XMLSchema#>
PREFIX geo:  <http://www.opengis.net/ont/geosparql#>
INSERT DATA {{
  GRAPH <{graph}> {{
    <{iri}> a dcat:Distribution{type_clause} ;
        dct:title "{title}" ;{desc}{modified}{folder}{dcmi}
        dcat:mediaType <{media_iri}> ;
        dcat:byteSize {size} ;
        dct:created "{created}"^^xsd:dateTime ;
        dct:isPartOf <{dataset_iri}> ;{detail}
        dcat:downloadURL <{iri}> .
  }}
}}"#,
        graph = graph,
        iri = iri,
        type_clause = type_clause,
        title = title_escaped,
        desc = desc_triple,
        modified = modified_triple,
        folder = folder_triple,
        dcmi = dcmi_triple,
        media_iri = media_iri,
        size = asset.size_bytes,
        created = asset.created_at,
        dataset_iri = dataset_iri_str,
        detail = detail,
    );
    // Targeted: only the assets graph is mutated, so skip the full GraphIndex
    // rebuild and re-count just that graph.
    state
        .store
        .update_targeted(&update, std::slice::from_ref(&graph), false)
        .map_err(|e| e.to_string())
}

/// Re-derive and write an asset's typed RDF by re-reading its bytes from the
/// object store. Used after a metadata edit (which rebuilds the node) so the
/// kind class + detail survive a title/description change.
async fn rebuild_asset_triples(
    state: &AppState,
    asset: &crate::auth::models::Asset,
    dataset_id: &str,
) -> Result<(), String> {
    let (data, _ct) = state
        .object_store
        .download(&asset.s3_key)
        .await
        .map_err(|e| e.to_string())?;
    let kind = crate::assets::classify(&asset.content_type, &asset.filename, &data);
    let meta = crate::assets::extract_for(kind, &data, &asset.content_type, &asset.filename);
    insert_asset_triples(state, asset, dataset_id, kind, &meta)
}

pub(crate) fn remove_dcat_triples(
    state: &AppState,
    asset_iri_str: &str,
    graph_iri: &str,
) -> Result<(), String> {
    let update = format!(
        "DELETE WHERE {{ GRAPH <{}> {{ <{}> ?p ?o . }} }}",
        graph_iri, asset_iri_str
    );
    state
        .store
        .update_targeted(&update, &[graph_iri.to_string()], false)
        .map_err(|e| e.to_string())
}

#[derive(serde::Serialize, utoipa::ToSchema)]
struct AssetResponse {
    #[serde(flatten)]
    asset: crate::auth::models::Asset,
    iri: String,
}

// ─── Asset handlers ──────────────────────────────────────────────────────────

/// Hard ceiling, in bytes, for a single uploaded asset. Mirrors the form service's
/// `Settings.asset_max_bytes` so a body that the form front-door accepts is not then rejected
/// here. Enforced two ways: a streaming read in [`upload_asset`] that aborts past this, and a
/// matching `DefaultBodyLimit` on the asset route (see `server::mod`).
pub const ASSET_MAX_BYTES: usize = 50 * 1024 * 1024;

/// POST /api/datasets/:dataset_id/assets — upload an asset
pub async fn upload_asset(
    user: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
    mut multipart: Multipart,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = crate::auth::handlers::require_user(user)?;
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    if !state
        .auth_db
        .can_write_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Write access required".to_string()));
    }

    if !state.object_store.is_configured() {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "S3 storage not configured".to_string(),
        ));
    }

    // Parse the multipart body: an optional `folder` text field (the file-manager
    // destination) plus the file part, in either order. The first file part wins;
    // extra file parts are skipped (one asset per request, like before).
    let mut folder_raw: Option<String> = None;
    let mut file_part: Option<(String, String, Bytes)> = None; // (name, declared type, bytes)
    loop {
        let field = multipart
            .next_field()
            .await
            // e.status() maps a body-limit overflow to 413 (an oversized single frame trips the
            // transport limit here, before the per-chunk accumulator below runs); other parse
            // failures keep their 400.
            .map_err(|e| (e.status(), e.to_string()))?;
        let Some(mut field) = field else { break };

        // A text part named "folder" carries the destination path.
        if field.file_name().is_none() && field.name() == Some("folder") {
            let text = field
                .text()
                .await
                .map_err(|e| (e.status(), e.to_string()))?;
            if text.len() > 4096 {
                return Err((StatusCode::BAD_REQUEST, "folder path too long".to_string()));
            }
            folder_raw = Some(text);
            continue;
        }
        if file_part.is_some() {
            continue; // drain and ignore any extra parts
        }

        // SECURITY: sanitize the client-supplied filename to a bare basename before it is used
        // in the storage key or persisted — prevents path traversal (e.g. "../../etc/passwd")
        // on the local-filesystem object store.
        let file_name = crate::assets::sanitize_filename(field.file_name().unwrap_or("unnamed"));
        let declared_type = field
            .content_type()
            .unwrap_or("application/octet-stream")
            .to_string();

        // Bounded read: stream the part and abort the instant it would exceed the asset
        // ceiling, so a hostile multipart body cannot be buffered unbounded in memory.
        // Mirrors the form service's streaming cap; the route also carries a matching
        // DefaultBodyLimit as a transport-level backstop.
        let mut buf: Vec<u8> = Vec::new();
        loop {
            match field.chunk().await {
                Ok(Some(chunk)) => {
                    if buf.len() + chunk.len() > ASSET_MAX_BYTES {
                        return Err((
                            StatusCode::PAYLOAD_TOO_LARGE,
                            format!("asset exceeds the maximum size of {ASSET_MAX_BYTES} bytes"),
                        ));
                    }
                    buf.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                // A body-limit overflow surfaces here as a length-limit error; e.status() maps
                // that to 413 (PAYLOAD_TOO_LARGE) rather than a misleading 400. This covers the
                // case where the body arrives as one oversized frame and the transport limit
                // trips before the per-chunk accumulator above can.
                Err(e) => return Err((e.status(), format!("Multipart read error: {e}"))),
            }
        }
        file_part = Some((file_name, declared_type, Bytes::from(buf)));
    }

    let folder = crate::assets::sanitize_folder_path(folder_raw.as_deref().unwrap_or(""))
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;

    if let Some((file_name, declared_type, data)) = file_part {
        // Malware scan (ClamAV INSTREAM) on the fully-buffered bytes, BEFORE anything
        // is persisted. Disabled unless `OTS_CLAMAV_ADDR` is set, in which case an empty
        // address ⇒ `Skipped`. Only an explicit `Infected` verdict blocks the upload
        // (422); Skipped/Clean/Error fall through (fail-open on a scanner outage, by
        // design — see `ScanVerdict::allows_storage`). Entirely cfg-gated so non-clamav
        // builds are byte-for-byte unchanged.
        #[cfg(feature = "asset-clamav")]
        {
            let clamd_addr = crate::assets::metadata::clamav_addr();
            let verdict = crate::assets::metadata::scan_clamav(&data, &clamd_addr);
            if !verdict.allows_storage() {
                let signature = match &verdict {
                    crate::assets::metadata::ScanVerdict::Infected(sig) => sig.as_str(),
                    _ => "unknown",
                };
                tracing::warn!(
                    "asset upload rejected by malware scan (dataset {}, file {}): {}",
                    dataset_id,
                    file_name,
                    signature
                );
                return Err((
                    StatusCode::UNPROCESSABLE_ENTITY,
                    format!("asset rejected by malware scan: {signature}"),
                ));
            }
        }

        // The triple store is the authority for how an asset is modelled: classify
        // by kind from the bytes (a magic-byte sniff overrides a spoofed/missing
        // Content-Type) and extract per-kind detail BEFORE `data` is moved into the
        // object store. The stored content_type is corrected when it was generic.
        let kind = crate::assets::classify(&declared_type, &file_name, &data);
        let asset_meta = crate::assets::extract_for(kind, &data, &declared_type, &file_name);
        let content_type = match crate::assets::sniff_mime(&data) {
            Some(sniffed)
                if declared_type.is_empty() || declared_type == "application/octet-stream" =>
            {
                sniffed
            }
            _ => declared_type,
        };

        let asset_id = uuid::Uuid::new_v4().to_string();
        let s3_key = format!("datasets/{}/{}/{}", dataset_id, asset_id, file_name);
        let size = data.len() as i64;

        // Derive a thumbnail from image bytes BEFORE `data` is moved into the store. Stored as a
        // sibling asset (own IRI, reusing the asset download/linked-data routes) and linked from
        // the parent via schema:thumbnail. Feature-gated; best-effort (never fails the upload).
        #[cfg(feature = "asset-thumbnail")]
        let thumb_png: Option<Vec<u8>> = if kind == crate::assets::AssetKind::Image {
            crate::assets::metadata::make_thumbnail(&data, 256)
        } else {
            None
        };

        state
            .object_store
            .upload(&s3_key, data, &content_type)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

        // New uploads inherit the dataset's visibility (matching bulk import):
        // a file added to a public dataset is expected to work for anonymous
        // visitors — e.g. as a 3D model reference — without a manual per-asset
        // toggle. The visibility route still lets managers opt one out.
        let default_public = {
            use crate::auth::models::Visibility;
            dataset.visibility == Visibility::Public
        };
        let asset = state
            .auth_db
            .create_asset(
                &asset_id,
                &dataset_id,
                &file_name,
                &content_type,
                &s3_key,
                size,
                &current_user.user_id,
                default_public,
                &folder,
            )
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

        // Make the destination folder (and its ancestors) explicit so it survives
        // the asset later moving out or being deleted.
        if let Err(e) = state.auth_db.create_asset_folder(&dataset_id, &folder) {
            tracing::warn!("Failed to record asset folder '{}': {}", folder, e);
        }

        let graph = assets_graph_iri(&state.base_url, &dataset_id);
        if let Err(e) = insert_asset_triples(&state, &asset, &dataset_id, kind, &asset_meta) {
            tracing::warn!("Asset metadata insert failed for asset {}: {}", asset.id, e);
        }
        // Register the assets named graph in the dataset so it participates in
        // dataset-scoped SPARQL queries and is visible in the graph list.
        if let Err(e) = state.auth_db.add_dataset_graph(&dataset_id, &graph) {
            tracing::warn!(
                "Failed to register assets graph for dataset {}: {}",
                dataset_id,
                e
            );
        }
        let iri = asset_iri(&state.base_url, &dataset_id, &asset.id);

        // Store the derived thumbnail as its own (PNG) asset and link parent → thumbnail.
        #[cfg(feature = "asset-thumbnail")]
        if let Some(png) = thumb_png {
            if let Err(e) = store_thumbnail(
                &state,
                &dataset_id,
                &asset.id,
                &iri,
                png,
                &current_user.user_id,
                asset.public,
            )
            .await
            {
                tracing::warn!("thumbnail generation failed for asset {}: {}", asset.id, e);
            }
        }
        return Ok((StatusCode::CREATED, Json(AssetResponse { asset, iri })));
    }

    Err((StatusCode::BAD_REQUEST, "No file uploaded".to_string()))
}

/// Store a derived thumbnail PNG as its own asset and link the parent image to it via
/// `schema:thumbnail`. Best-effort helper for `upload_asset` (feature `asset-thumbnail`).
#[cfg(feature = "asset-thumbnail")]
async fn store_thumbnail(
    state: &AppState,
    dataset_id: &str,
    parent_id: &str,
    parent_iri: &str,
    png: Vec<u8>,
    user_id: &str,
    public: bool,
) -> Result<(), String> {
    let thumb_id = uuid::Uuid::new_v4().to_string();
    let filename = format!("{}-thumb.png", parent_id);
    let s3_key = format!("datasets/{}/{}/{}", dataset_id, thumb_id, filename);
    let size = png.len() as i64;
    state
        .object_store
        .upload(&s3_key, Bytes::from(png), "image/png")
        .await
        .map_err(|e| e.to_string())?;
    let thumb = state
        .auth_db
        .create_asset(
            &thumb_id,
            dataset_id,
            &filename,
            "image/png",
            &s3_key,
            size,
            user_id,
            public,
            // Thumbnails are derived siblings, never browsable rows of their own:
            // they stay at the root and the file browser hides them.
            "",
        )
        .map_err(|e| e.to_string())?;
    // Type the thumbnail node (schema:ImageObject + dimensions), then link parent → thumb.
    let kind = crate::assets::AssetKind::Image;
    let (data, _ct) = state
        .object_store
        .download(&s3_key)
        .await
        .map_err(|e| e.to_string())?;
    let meta = crate::assets::extract_for(kind, &data, "image/png", &filename);
    insert_asset_triples(state, &thumb, dataset_id, kind, &meta)?;
    let thumb_iri = asset_iri(&state.base_url, dataset_id, &thumb.id);
    let graph = assets_graph_iri(&state.base_url, dataset_id);
    let update = format!(
        "INSERT DATA {{ GRAPH <{g}> {{ <{p}> <http://schema.org/thumbnail> <{t}> . }} }}",
        g = graph,
        p = parent_iri,
        t = thumb_iri,
    );
    state
        .store
        .update_targeted(&update, &[graph], false)
        .map_err(|e| e.to_string())
}

/// GET /api/datasets/:dataset_id/assets — list assets
pub async fn list_assets(
    user: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    let user_id = user.as_deref().map(|u| u.user_id.as_str());
    if !state
        .auth_db
        .can_access_dataset(user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::NOT_FOUND, "Dataset not found".to_string()));
    }

    // Asset.public gates anonymity, not membership: logged-out callers (only
    // reachable here on a public dataset) see the public files; any
    // authenticated caller with dataset access sees them all.
    let anonymous = user_id.is_none();
    let assets = state
        .auth_db
        .list_dataset_assets(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let base_url = state.base_url.clone();
    let response: Vec<AssetResponse> = assets
        .into_iter()
        .filter(|asset| !anonymous || asset.public)
        .map(|asset| {
            let iri = asset_iri(&base_url, &dataset_id, &asset.id);
            AssetResponse { asset, iri }
        })
        .collect();
    Ok(Json(response))
}

/// GET /api/datasets/:dataset_id/assets/:asset_id — download an asset
pub async fn download_asset(
    user: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path((dataset_id, asset_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, (StatusCode, String)> {
    let current_user = crate::auth::handlers::require_user(user)?;
    serve_asset(
        &state,
        Some(&current_user.user_id),
        &dataset_id,
        &asset_id,
        &headers,
    )
    .await
}

/// Anonymous-capable asset download (`…/assets/:id/download`, optional auth):
/// dataset visibility decides — a public dataset's files (e.g. the original IFC
/// behind a 3D model) are fetchable by the viewer without a session, exactly
/// like its graphs are readable through the scoped SPARQL endpoint.
pub async fn download_asset_public(
    user: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path((dataset_id, asset_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, (StatusCode, String)> {
    let user_id = user.as_deref().map(|u| u.user_id.as_str());
    serve_asset(&state, user_id, &dataset_id, &asset_id, &headers).await
}

/// Strong-enough validator for an asset's bytes: assets are immutable per id in
/// the object store (a re-upload mints a new id; only title/description rows
/// change), so id + size + created stamp identifies the payload.
fn asset_etag(asset: &crate::auth::models::Asset) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in asset
        .id
        .as_bytes()
        .iter()
        .chain(asset.created_at.as_bytes())
        .chain(asset.s3_key.as_bytes())
    {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("\"{:x}-{:x}\"", h, asset.size_bytes)
}

/// Why an asset's bytes could not be served.
///
/// Bytes this node simply does not hold are a `404`, not a `500`: a follower
/// replicates the store and the identity database but not the object store, so
/// it lists the leader's files — their metadata travels with the identity
/// database — without holding any of them. Saying "internal server error" there
/// blames the node for working as designed, and tells the caller nothing about
/// where the file actually is, so a follower names its leader.
///
/// Anything else is a real fault and keeps its `500`.
fn asset_download_error(
    state: &AppState,
    filename: &str,
    err: &anyhow::Error,
) -> (StatusCode, String) {
    if err.downcast_ref::<crate::storage::AssetMissing>().is_none() {
        return (StatusCode::INTERNAL_SERVER_ERROR, err.to_string());
    }
    let replication = state.store.replication();
    let message = match (replication.role(), replication.leader_url()) {
        (crate::store::replication::Role::Follower, Some(leader)) => format!(
            "This node replicates data, not files: {filename} is stored on the leader at {leader}"
        ),
        _ => format!("No stored bytes for {filename}"),
    };
    (StatusCode::NOT_FOUND, message)
}

async fn serve_asset(
    state: &AppState,
    user_id: Option<&str>,
    dataset_id: &str,
    asset_id: &str,
    req_headers: &HeaderMap,
) -> Result<Response, (StatusCode, String)> {
    let dataset = state
        .auth_db
        .get_dataset(dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    if !state
        .auth_db
        .can_access_dataset(user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Access denied".to_string()));
    }

    let asset = state
        .auth_db
        .get_asset(asset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Asset not found".to_string()))?;

    if asset.dataset_id != dataset_id {
        return Err((
            StatusCode::NOT_FOUND,
            "Asset not in this dataset".to_string(),
        ));
    }

    // Asset.public gates anonymity (a public dataset grants anonymous callers a
    // Viewer role, so the dataset check above cannot express "this file needs a
    // login"). Same rule as asset_metadata / linked_data_asset.
    if user_id.is_none() && !asset.public {
        return Err((
            StatusCode::UNAUTHORIZED,
            "Authentication required".to_string(),
        ));
    }

    // Conditional request: asset bytes are immutable per id (a re-upload mints a
    // new id + s3_key), so a matching ETag can answer 304 without touching the
    // object store. This is what stops the viewer re-downloading a 50 MB IFC on
    // every open. `immutable` lets browsers skip even the revalidation.
    let etag = asset_etag(&asset);
    const ASSET_CACHE_CONTROL: &str = "private, max-age=31536000, immutable";
    let if_none_match = req_headers
        .get(axum::http::header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if if_none_match
        .split(',')
        .any(|t| t.trim().trim_start_matches("W/") == etag || t.trim() == "*")
    {
        return Ok((
            StatusCode::NOT_MODIFIED,
            [
                (axum::http::header::ETAG, etag.as_str()),
                (axum::http::header::CACHE_CONTROL, ASSET_CACHE_CONTROL),
            ],
        )
            .into_response());
    }

    let (data, content_type) = state
        .object_store
        .download(&asset.s3_key)
        .await
        .map_err(|e| asset_download_error(state, &asset.filename, &e))?;

    // Active content types (SVG / HTML / XML) can execute script when a browser
    // renders them inline in the app's origin — stored XSS. Serve those as a
    // neutral octet-stream + `attachment` so they download instead of rendering.
    // Inert types (images, PDF, audio, video) keep inline rendering for UX.
    let ct_lower = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let is_active = ct_lower == "image/svg+xml"
        || ct_lower == "text/html"
        || ct_lower == "application/xhtml+xml"
        || ct_lower.ends_with("/xml")
        || ct_lower.ends_with("+xml");
    let (served_ct, disposition) = if is_active {
        (
            "application/octet-stream".to_string(),
            format!("attachment; filename=\"{}\"", asset.filename),
        )
    } else {
        (
            content_type.clone(),
            format!("inline; filename=\"{}\"", asset.filename),
        )
    };

    Ok((
        StatusCode::OK,
        [
            (CONTENT_TYPE, served_ct.as_str()),
            (CONTENT_DISPOSITION, disposition.as_str()),
            (axum::http::header::ETAG, etag.as_str()),
            (axum::http::header::CACHE_CONTROL, ASSET_CACHE_CONTROL),
        ],
        data,
    )
        .into_response())
}

/// DELETE /api/datasets/:dataset_id/assets/:asset_id — delete an asset
pub async fn delete_asset(
    user: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path((dataset_id, asset_id)): Path<(String, String)>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = crate::auth::handlers::require_user(user)?;
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    if !state
        .auth_db
        .can_write_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Write access required".to_string()));
    }

    let asset = state
        .auth_db
        .get_asset(&asset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Asset not found".to_string()))?;

    if asset.dataset_id != dataset_id {
        return Err((
            StatusCode::NOT_FOUND,
            "Asset not in this dataset".to_string(),
        ));
    }

    state
        .object_store
        .delete(&asset.s3_key)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    state
        .auth_db
        .delete_asset(&asset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let iri = asset_iri(&state.base_url, &dataset_id, &asset_id);
    let graph = assets_graph_iri(&state.base_url, &dataset_id);
    if let Err(e) = remove_dcat_triples(&state, &iri, &graph) {
        tracing::warn!("DCAT remove failed for asset {}: {}", asset_id, e);
    }

    // If no assets remain for this dataset, remove the assets graph from dataset_graphs.
    match state.auth_db.list_dataset_assets(&dataset_id) {
        Ok(remaining) if remaining.is_empty() => {
            if let Err(e) = state.auth_db.remove_dataset_graph(&dataset_id, &graph) {
                tracing::warn!(
                    "Failed to unregister assets graph for dataset {}: {}",
                    dataset_id,
                    e
                );
            }
        }
        _ => {}
    }

    Ok(StatusCode::NO_CONTENT)
}

/// PATCH /api/datasets/:dataset_id/assets/:asset_id — update asset metadata (title, description)
pub async fn patch_asset_metadata(
    user: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path((dataset_id, asset_id)): Path<(String, String)>,
    Json(body): Json<serde_json::Value>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = crate::auth::handlers::require_user(user)?;
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    if !state
        .auth_db
        .can_write_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Write access required".to_string()));
    }

    let asset = state
        .auth_db
        .get_asset(&asset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Asset not found".to_string()))?;

    if asset.dataset_id != dataset_id {
        return Err((
            StatusCode::NOT_FOUND,
            "Asset not in this dataset".to_string(),
        ));
    }

    // Field semantics: a key that is ABSENT keeps the stored value; a key that is
    // present-but-empty/null clears (title/description) or moves to the root
    // (folder). This lets the file manager PATCH just {folder} without wiping the
    // title a metadata dialog set earlier.
    let title: Option<&str> = if body.get("title").is_some() {
        body.get("title")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
    } else {
        asset.title.as_deref()
    };
    let description: Option<&str> = if body.get("description").is_some() {
        body.get("description")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
    } else {
        asset.description.as_deref()
    };

    // Rename (filename) and move (folder) — validated exactly like an upload.
    let new_filename: Option<String> = match body.get("filename") {
        Some(v) => {
            let raw = v.as_str().map(str::trim).unwrap_or("");
            if raw.is_empty() {
                return Err((StatusCode::BAD_REQUEST, "filename cannot be empty".into()));
            }
            let cleaned = crate::assets::sanitize_filename(raw);
            if cleaned == "unnamed" && raw != "unnamed" {
                return Err((StatusCode::BAD_REQUEST, "invalid filename".into()));
            }
            Some(cleaned)
        }
        None => None,
    };
    let new_folder: Option<String> = match body.get("folder") {
        Some(serde_json::Value::Null) => Some(String::new()), // null ⇒ move to root
        Some(v) => {
            let raw = v.as_str().ok_or((
                StatusCode::BAD_REQUEST,
                "folder must be a string or null".to_string(),
            ))?;
            Some(
                crate::assets::sanitize_folder_path(raw)
                    .map_err(|e| (StatusCode::BAD_REQUEST, e))?,
            )
        }
        None => None,
    };

    let mut updated = state
        .auth_db
        .update_asset_metadata(&asset_id, title, description)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    if new_filename.is_some() || new_folder.is_some() {
        updated = state
            .auth_db
            .update_asset_location(&asset_id, new_filename.as_deref(), new_folder.as_deref())
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        if let Some(folder) = &new_folder {
            if let Err(e) = state.auth_db.create_asset_folder(&dataset_id, folder) {
                tracing::warn!("Failed to record asset folder '{}': {}", folder, e);
            }
        }
    }

    // Rebuild DCAT triples: delete existing, re-insert with new metadata
    let graph = assets_graph_iri(&state.base_url, &dataset_id);
    let iri = asset_iri(&state.base_url, &dataset_id, &asset_id);
    if let Err(e) = remove_dcat_triples(&state, &iri, &graph) {
        tracing::warn!(
            "DCAT remove failed during metadata update for asset {}: {}",
            asset_id,
            e
        );
    }
    if let Err(e) = rebuild_asset_triples(&state, &updated, &dataset_id).await {
        tracing::warn!(
            "Asset metadata insert failed during update for asset {}: {}",
            asset_id,
            e
        );
    }

    let iri = asset_iri(&state.base_url, &dataset_id, &asset_id);
    Ok(Json(AssetResponse {
        asset: updated,
        iri,
    }))
}

/// PUT /api/datasets/:dataset_id/assets/:asset_id/visibility — set asset public/private
pub async fn update_asset_visibility(
    user: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path((dataset_id, asset_id)): Path<(String, String)>,
    Json(body): Json<serde_json::Value>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = crate::auth::handlers::require_user(user)?;
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    if !state
        .auth_db
        .can_write_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Write access required".to_string()));
    }

    let asset = state
        .auth_db
        .get_asset(&asset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Asset not found".to_string()))?;

    if asset.dataset_id != dataset_id {
        return Err((
            StatusCode::NOT_FOUND,
            "Asset not in this dataset".to_string(),
        ));
    }

    let public = body
        .get("public")
        .and_then(|v| v.as_bool())
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "Missing 'public' boolean field".to_string(),
            )
        })?;

    // An asset in a non-public dataset cannot be made publicly accessible.
    if public {
        use crate::auth::models::Visibility;
        if dataset.visibility != Visibility::Public {
            let vis = match dataset.visibility {
                Visibility::Private => "private",
                Visibility::Members => "members-only",
                Visibility::Public => "public",
            };
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                format!(
                    "Cannot make an asset public in a {} dataset. Make the dataset public first.",
                    vis
                ),
            ));
        }
    }

    state
        .auth_db
        .update_asset_public(&asset_id, public)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(StatusCode::NO_CONTENT)
}

/// GET /api/datasets/:dataset_id/assets/:asset_id/metadata — the asset's typed metadata as JSON.
///
/// Returns the kind-specific detail the triplestore derived on upload (dimensions, duration, page/
/// point/entry/sheet/row counts, panorama flag, SHA-256 checksum, geo bbox, thumbnail IRI, …) by
/// querying the asset node's predicates across all graphs. This is the queryable, UI-friendly view
/// of what `linked_data_asset` serves as Turtle. Same access control as the rest of the asset API.
pub async fn asset_metadata(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Path((dataset_id, asset_id)): Path<(String, String)>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;
    let asset = state
        .auth_db
        .get_asset(&asset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Asset not found".to_string()))?;
    if asset.dataset_id != dataset_id {
        return Err((
            StatusCode::NOT_FOUND,
            "Asset not in this dataset".to_string(),
        ));
    }
    use crate::auth::models::Visibility;
    let publicly_available = asset.public && dataset.visibility == Visibility::Public;
    if !publicly_available {
        // A public dataset grants anonymous callers a Viewer role, so the
        // dataset check alone would let logged-out callers through — the
        // non-public asset must additionally see a real login.
        let user_id = user.as_ref().map(|u| u.0.user_id.as_str());
        let authorised = match user_id {
            None => false,
            Some(_) => state
                .auth_db
                .can_access_dataset(user_id, &dataset)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
        };
        if !authorised {
            return Err((
                StatusCode::UNAUTHORIZED,
                "Authentication required".to_string(),
            ));
        }
    }

    let iri = asset_iri(&state.base_url, &dataset_id, &asset_id);
    // SELECT the asset node's predicate/object pairs across the default + all named graphs (the
    // assets graph's base_url may differ from the current one, as in linked_data_asset). The third
    // UNION reaches the SHA-256 one hop through the `spdx:checksum [ spdx:checksumValue … ]` blank
    // node and surfaces it as a direct `spdx:checksumValue` pair so the flat matcher below sees it.
    let q = format!(
        "SELECT ?p ?o WHERE {{ \
           {{ <{iri}> ?p ?o }} \
           UNION {{ GRAPH ?g {{ <{iri}> ?p ?o }} }} \
           UNION {{ <{iri}> <{spdx}checksum> ?c . ?c <{spdx}checksumValue> ?o . \
                    BIND(<{spdx}checksumValue> AS ?p) }} \
           UNION {{ GRAPH ?g2 {{ <{iri}> <{spdx}checksum> ?c . ?c <{spdx}checksumValue> ?o . }} \
                    BIND(<{spdx}checksumValue> AS ?p) }} \
         }}",
        iri = iri,
        spdx = "http://spdx.org/rdf/terms#"
    );
    let results = state
        .store
        .query(&q)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    const SCHEMA: &str = "http://schema.org/";
    const SPDX: &str = "http://spdx.org/rdf/terms#";
    const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
    const DCAT: &str = "http://www.w3.org/ns/dcat#";

    let mut out = serde_json::Map::new();
    out.insert("iri".into(), serde_json::Value::String(iri.clone()));
    let mut classes: Vec<String> = Vec::new();

    if let oxigraph::sparql::QueryResults::Solutions(solutions) = results {
        for sol in solutions.flatten() {
            let (Some(p), Some(o)) = (sol.get("p"), sol.get("o")) else {
                continue;
            };
            let pred = match p {
                Term::NamedNode(n) => n.as_str().to_string(),
                _ => continue,
            };
            // Literal lexical value, or IRI string for named-node objects.
            let lit = match o {
                Term::Literal(l) => l.value().to_string(),
                Term::NamedNode(n) => n.as_str().to_string(),
                _ => continue,
            };
            let as_u64 = || lit.parse::<u64>().ok();
            match pred.as_str() {
                RDF_TYPE if pred_starts(&lit, SCHEMA) || lit == format!("{}3DModel", SCHEMA) => {
                    classes.push(lit.clone());
                }
                _ if pred == format!("{}width", SCHEMA) => {
                    insert_u64(&mut out, "width", as_u64());
                }
                _ if pred == format!("{}height", SCHEMA) => {
                    insert_u64(&mut out, "height", as_u64());
                }
                _ if pred == format!("{}numberOfPages", SCHEMA) => {
                    insert_u64(&mut out, "pages", as_u64());
                }
                _ if pred == format!("{}duration", SCHEMA) => {
                    out.insert("duration".into(), lit.clone().into());
                }
                _ if pred == format!("{}encodingFormat", SCHEMA) => {
                    out.insert("format".into(), lit.clone().into());
                }
                _ if pred == format!("{}thumbnail", SCHEMA) => {
                    out.insert("thumbnail".into(), lit.clone().into());
                }
                _ if pred == format!("{}pointCount", ASSET_NS) => {
                    insert_u64(&mut out, "point_count", as_u64());
                }
                _ if pred == format!("{}entryCount", ASSET_NS) => {
                    insert_u64(&mut out, "entry_count", as_u64());
                }
                _ if pred == format!("{}uncompressedSize", ASSET_NS) => {
                    insert_u64(&mut out, "uncompressed_size", as_u64());
                }
                _ if pred == format!("{}sheetCount", ASSET_NS) => {
                    insert_u64(&mut out, "sheet_count", as_u64());
                }
                _ if pred == format!("{}rowCount", ASSET_NS) => {
                    insert_u64(&mut out, "row_count", as_u64());
                }
                _ if pred == format!("{}panorama", ASSET_NS) => {
                    out.insert("panorama".into(), (lit == "true").into());
                }
                _ if pred == format!("{}sampleRate", ASSET_NS) => {
                    insert_u64(&mut out, "sample_rate", as_u64());
                }
                _ if pred == format!("{}dateCreated", SCHEMA) => {
                    out.insert("captured_at".into(), lit.clone().into());
                }
                _ if pred == format!("{}checksumValue", SPDX) => {
                    out.insert("sha256".into(), lit.clone().into());
                }
                _ if pred == format!("{}bbox", DCAT) => {
                    out.insert("bbox".into(), lit.clone().into());
                }
                _ if pred == format!("{}byteSize", DCAT) => {
                    insert_u64(&mut out, "byte_size", as_u64());
                }
                _ => {}
            }
        }
    }
    if let Some(c) = classes
        .into_iter()
        .find(|c| c != &format!("{}MediaObject", SCHEMA))
    {
        out.insert("schema_class".into(), c.into());
    }
    Ok(Json(serde_json::Value::Object(out)))
}

fn pred_starts(s: &str, prefix: &str) -> bool {
    s.starts_with(prefix)
}

fn insert_u64(map: &mut serde_json::Map<String, serde_json::Value>, key: &str, v: Option<u64>) {
    if let Some(n) = v {
        map.insert(key.to_string(), serde_json::Value::Number(n.into()));
    }
}

// ─── Asset folder handlers ───────────────────────────────────────────────────

#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct AssetFolderEntry {
    /// Normalized relative path ("docs/reports").
    pub path: String,
    /// Number of assets directly inside this folder (not descendants).
    pub asset_count: usize,
    /// Total bytes of the assets directly inside this folder.
    pub total_bytes: i64,
}

/// GET /api/datasets/:dataset_id/folders — every folder of the dataset's file
/// manager: explicitly-created ones plus those implied by asset paths (including
/// all ancestors), with direct-content counts. Optional auth, like the asset
/// list: dataset visibility decides.
pub async fn list_asset_folders(
    user: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;
    let user_id = user.as_deref().map(|u| u.user_id.as_str());
    if !state
        .auth_db
        .can_access_dataset(user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::NOT_FOUND, "Dataset not found".to_string()));
    }

    let mut paths: std::collections::BTreeSet<String> = state
        .auth_db
        .list_asset_folders(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .into_iter()
        .collect();

    let assets = state
        .auth_db
        .list_dataset_assets(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut direct_count: std::collections::HashMap<String, (usize, i64)> =
        std::collections::HashMap::new();
    for asset in &assets {
        // Implicit folders: the asset's folder and every ancestor prefix.
        if !asset.folder.is_empty() {
            let mut prefix = String::new();
            for seg in asset.folder.split('/') {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(seg);
                paths.insert(prefix.clone());
            }
        }
        let entry = direct_count.entry(asset.folder.clone()).or_default();
        entry.0 += 1;
        entry.1 += asset.size_bytes;
    }

    let folders: Vec<AssetFolderEntry> = paths
        .into_iter()
        .map(|path| {
            let (asset_count, total_bytes) = direct_count.get(&path).copied().unwrap_or((0, 0));
            AssetFolderEntry {
                path,
                asset_count,
                total_bytes,
            }
        })
        .collect();
    Ok(Json(serde_json::json!({ "folders": folders })))
}

/// POST /api/datasets/:dataset_id/folders — create an (empty) folder.
pub async fn create_asset_folder(
    user: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    // optional_auth on the router (public datasets list anonymously) — a
    // mutation must still demand a session before the write-access check.
    let current_user = crate::auth::handlers::require_user(user)?;
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;
    if !state
        .auth_db
        .can_write_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Write access required".to_string()));
    }

    let raw = body.get("path").and_then(|v| v.as_str()).unwrap_or("");
    let path =
        crate::assets::sanitize_folder_path(raw).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    if path.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "folder path cannot be empty".to_string(),
        ));
    }
    state
        .auth_db
        .create_asset_folder(&dataset_id, &path)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "path": path })),
    ))
}

/// PATCH /api/datasets/:dataset_id/folders — rename/move a folder subtree
/// (`{"from": "docs", "to": "archive/docs"}`). Every asset under `from` moves
/// with it, and each moved asset's RDF folder literal is rewritten.
pub async fn rename_asset_folder(
    user: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    // optional_auth on the router (public datasets list anonymously) — a
    // mutation must still demand a session before the write-access check.
    let current_user = crate::auth::handlers::require_user(user)?;
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;
    if !state
        .auth_db
        .can_write_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Write access required".to_string()));
    }

    let from = crate::assets::sanitize_folder_path(
        body.get("from").and_then(|v| v.as_str()).unwrap_or(""),
    )
    .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let to =
        crate::assets::sanitize_folder_path(body.get("to").and_then(|v| v.as_str()).unwrap_or(""))
            .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    if from.is_empty() || to.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "'from' and 'to' folder paths are required".to_string(),
        ));
    }
    if to == from || to.starts_with(&format!("{}/", from)) {
        return Err((
            StatusCode::BAD_REQUEST,
            "cannot move a folder into itself".to_string(),
        ));
    }

    let moved = state
        .auth_db
        .rename_asset_folder(&dataset_id, &from, &to)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Keep the RDF authority in sync: rewrite each moved asset's folder literal.
    let graph = assets_graph_iri(&state.base_url, &dataset_id);
    let ns_folder = format!("{}folder", ASSET_NS);
    for id in &moved {
        if let Ok(Some(asset)) = state.auth_db.get_asset(id) {
            let iri = asset_iri(&state.base_url, &dataset_id, id);
            let update = format!(
                "DELETE WHERE {{ GRAPH <{g}> {{ <{iri}> <{p}> ?f . }} }} ;\n\
                 INSERT DATA {{ GRAPH <{g}> {{ <{iri}> <{p}> \"{v}\" . }} }}",
                g = graph,
                iri = iri,
                p = ns_folder,
                v = sparql_escape(&asset.folder),
            );
            if let Err(e) =
                state
                    .store
                    .update_targeted(&update, std::slice::from_ref(&graph), false)
            {
                tracing::warn!("folder triple rewrite failed for asset {}: {}", id, e);
            }
        }
    }

    Ok(Json(serde_json::json!({
        "from": from,
        "to": to,
        "moved_assets": moved.len(),
    })))
}

/// DELETE /api/datasets/:dataset_id/folders?path=…&recursive=true — delete a
/// folder. A folder that still contains assets (at any depth) is refused with
/// 409 unless `recursive=true`, which deletes the contained assets too (object
/// store, database rows and RDF).
pub async fn delete_asset_folder(
    user: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    // optional_auth on the router (public datasets list anonymously) — a
    // mutation must still demand a session before the write-access check.
    let current_user = crate::auth::handlers::require_user(user)?;
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;
    if !state
        .auth_db
        .can_write_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Write access required".to_string()));
    }

    let path =
        crate::assets::sanitize_folder_path(params.get("path").map(String::as_str).unwrap_or(""))
            .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    if path.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "folder path is required".to_string(),
        ));
    }
    let recursive = params
        .get("recursive")
        .map(|v| v == "true" || v == "1")
        .unwrap_or(false);

    let contained = state
        .auth_db
        .list_assets_under_folder(&dataset_id, &path)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !contained.is_empty() && !recursive {
        return Err((
            StatusCode::CONFLICT,
            format!(
                "folder contains {} file(s); pass recursive=true to delete them too",
                contained.len()
            ),
        ));
    }

    let graph = assets_graph_iri(&state.base_url, &dataset_id);
    for asset in &contained {
        if let Err(e) = state.object_store.delete(&asset.s3_key).await {
            tracing::warn!("object delete failed for asset {}: {}", asset.id, e);
        }
        state
            .auth_db
            .delete_asset(&asset.id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let iri = asset_iri(&state.base_url, &dataset_id, &asset.id);
        if let Err(e) = remove_dcat_triples(&state, &iri, &graph) {
            tracing::warn!("DCAT remove failed for asset {}: {}", asset.id, e);
        }
    }

    state
        .auth_db
        .delete_asset_folder(&dataset_id, &path)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Mirror single-asset delete: an empty file manager unregisters its graph.
    match state.auth_db.list_dataset_assets(&dataset_id) {
        Ok(remaining) if remaining.is_empty() => {
            if let Err(e) = state.auth_db.remove_dataset_graph(&dataset_id, &graph) {
                tracing::warn!(
                    "Failed to unregister assets graph for dataset {}: {}",
                    dataset_id,
                    e
                );
            }
        }
        _ => {}
    }

    Ok(StatusCode::NO_CONTENT)
}

/// GET /datasets/:dataset_id/assets/:asset_id — linked data endpoint with content negotiation.
///
/// - RDF Accept types (text/turtle, application/n-triples, etc.) → DCAT description from triplestore
/// - All other Accept types → stream the actual file (inline so browsers can display PDFs, images, etc.)
/// - Public datasets: accessible without authentication
/// - Non-public datasets: authentication required
pub async fn linked_data_asset(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Path((dataset_id, asset_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, (StatusCode, String)> {
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    let asset = state
        .auth_db
        .get_asset(&asset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Asset not found".to_string()))?;

    if asset.dataset_id != dataset_id {
        return Err((
            StatusCode::NOT_FOUND,
            "Asset not in this dataset".to_string(),
        ));
    }

    // Access control: public assets on public datasets need no auth. All other
    // cases require a LOGGED-IN caller who can access the dataset (a public
    // dataset grants anonymous callers a Viewer role, so the dataset check
    // alone cannot express "this file needs a login").
    use crate::auth::models::Visibility;
    let publicly_available = asset.public && dataset.visibility == Visibility::Public;
    if !publicly_available {
        let user_id = user.as_ref().map(|u| u.0.user_id.as_str());
        let authorised = match user_id {
            None => false,
            Some(_) => state
                .auth_db
                .can_access_dataset(user_id, &dataset)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
        };
        if !authorised {
            return Err((
                StatusCode::UNAUTHORIZED,
                "Authentication required".to_string(),
            ));
        }
    }

    let accept = headers
        .get(ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_lowercase();

    let wants_rdf = accept.contains("text/turtle")
        || accept.contains("application/x-turtle")
        || accept.contains("application/n-triples")
        || accept.contains("application/rdf+xml")
        || accept.contains("application/ld+json")
        || accept.contains("application/trig")
        || accept.contains("application/n-quads");

    if wants_rdf {
        let graph_fmt = negotiate_graph_format(&accept);
        let asset_iri_str = asset_iri(&state.base_url, &dataset_id, &asset_id);
        // Query across all named graphs so the description is found regardless of
        // which base_url was in effect when the asset was uploaded.
        let sparql = format!(
            "CONSTRUCT {{ <{iri}> ?p ?o }} WHERE {{ \
                {{ <{iri}> ?p ?o }} \
                UNION \
                {{ GRAPH ?g {{ <{iri}> ?p ?o }} }} \
            }}",
            iri = asset_iri_str
        );
        let results = state
            .store
            .query(&sparql)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let body = serialize_graph(results, graph_fmt)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let link_header = format!("<{}>; rel=\"describedby\"", asset_iri_str);
        axum::http::Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, graph_fmt.content_type())
            .header("vary", "Accept")
            .header("link", link_header)
            .body(axum::body::Body::from(body))
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
    } else {
        // Same immutable-per-id caching contract as `serve_asset` (the bytes of
        // an asset id never change; a re-upload mints a new id).
        let etag = asset_etag(&asset);
        const ASSET_CACHE_CONTROL: &str = "private, max-age=31536000, immutable";
        let if_none_match = headers
            .get(axum::http::header::IF_NONE_MATCH)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if if_none_match
            .split(',')
            .any(|t| t.trim().trim_start_matches("W/") == etag || t.trim() == "*")
        {
            return axum::http::Response::builder()
                .status(StatusCode::NOT_MODIFIED)
                .header(axum::http::header::ETAG, etag.as_str())
                .header(axum::http::header::CACHE_CONTROL, ASSET_CACHE_CONTROL)
                .header("vary", "Accept")
                .body(axum::body::Body::empty())
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()));
        }
        let (data, content_type) = state
            .object_store
            .download(&asset.s3_key)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let disposition = format!("attachment; filename=\"{}\"", asset.filename);
        axum::http::Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, content_type.as_str())
            .header(CONTENT_DISPOSITION, disposition)
            .header(axum::http::header::ETAG, etag.as_str())
            .header(axum::http::header::CACHE_CONTROL, ASSET_CACHE_CONTROL)
            .header("vary", "Accept")
            .body(axum::body::Body::from(data))
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
    }
}

// ─── SHACL handlers ──────────────────────────────────────────────────────────

/// Shapes-graph sources for a dataset, in resolution order: the configured
/// `shapes_graph_iri` (legacy column), SHACL Studio validation-layer bindings,
/// and dataset graphs carrying the `shapes` role.
pub(crate) struct DatasetShapesSources {
    configured: Option<String>,
    bound: Vec<String>,
    role_graphs: Vec<String>,
}

impl DatasetShapesSources {
    pub(crate) fn is_empty(&self) -> bool {
        self.configured.is_none() && self.bound.is_empty() && self.role_graphs.is_empty()
    }
}

pub(crate) fn dataset_shapes_sources(
    state: &AppState,
    dataset: &crate::auth::models::Dataset,
) -> DatasetShapesSources {
    let configured = dataset.shapes_graph_iri.clone().filter(|s| !s.is_empty());
    let studio = crate::shacl_studio::store::ShaclStudioStore::new(state.auth_db.pool());
    let bound: Vec<String> = crate::shacl_studio::bindings::effective_shape_graphs_for_dataset(
        &state.store,
        &state.auth_db,
        &studio,
        &state.base_url,
        dataset,
    )
    .into_iter()
    .map(|s| s.graph_iri)
    .collect();
    let role_graphs: Vec<String> = state
        .auth_db
        .list_dataset_graph_entries(&dataset.id)
        .unwrap_or_default()
        .into_iter()
        .filter(|e| e.graph_role == Some(crate::auth::models::GraphKind::Shapes))
        .map(|e| e.graph_iri)
        .collect();
    DatasetShapesSources {
        configured,
        bound,
        role_graphs,
    }
}

/// Union of every shapes source — configured `shapes_graph_iri`, Studio
/// bindings, and shapes-role dataset graphs — deduped, in that order. The
/// union (rather than first-source-wins) keeps validation consistent with the
/// dataset page's "Effective shapes" panel: everything the user sees attached
/// is what actually validates.
pub(crate) fn resolve_shapes_graphs(sources: DatasetShapesSources) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let candidates = sources
        .configured
        .into_iter()
        .chain(sources.bound)
        .chain(sources.role_graphs);
    for iri in candidates {
        if !out.contains(&iri) {
            out.push(iri);
        }
    }
    out
}

pub(crate) const NO_SHAPES_GRAPH_MSG: &str =
    "No shapes graph found for this dataset. Upload a SHACL \
     shapes file, set a graph's role to 'shapes', or bind a shape graph in SHACL Studio.";

pub(crate) const NO_READABLE_SHAPES_GRAPH_MSG: &str =
    "No shapes graph of this dataset is one you may read.";

/// POST /api/datasets/:dataset_id/validate — validate dataset against SHACL shapes
///
/// Shapes resolution order: explicit `shapes_graph` in the JSON body, the
/// dataset's configured `shapes_graph_iri`, SHACL Studio bindings, then dataset
/// graphs with the `shapes` role (auto-registered into the Studio on use).
/// The shapes graphs are validated a unit at a time and merged into one
/// report ([`crate::shacl::profiles`]): a shapes graph by itself, a
/// requirement profile together with its base. The base of a profile is what
/// it names (`prof:isProfileOf`, `owl:imports`) or restates, found among the
/// dataset's shapes graphs and the graphs of the model version it conforms
/// to, or a graph of that name the caller may read; an explicit
/// `shapes_graph` that is a profile gets its base the same way. The report
/// says per unit what was read as one and how it came out
/// (`report.units`): a unit whose shapes selected no node is
/// `nothing_checked`, not `conforms`, and every result names the shapes graph
/// that states its constraint (`shapes_graph`).
///
/// A SHACL report carries the focus nodes and values of the graphs it
/// validated, so a run reads only the dataset graphs its caller may read, by
/// the rule a `/sparql` query is scoped to
/// ([`crate::auth::acl::readable_graph_iris`]: a private graph only for the
/// dataset's writers, plus graph-ACL read grants); admins read them all. The
/// same goes for its shapes: a private graph of any dataset shapes only the
/// runs of who may read it, and a profile whose base the caller may not read
/// is not validated at all (its unit is `withheld`), never without its base.
/// A run that could not see every graph or shapes graph of the dataset is
/// not official: it is answered as a test run
/// (`test: true`, `partial: true`), records nothing and leaves the dataset's
/// official status as it was.
pub async fn validate_dataset(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
    Query(q): Query<ValidateQuery>,
    // `Result(..).ok()`, not `Option<Json<_>>`: axum 0.8's optional Json
    // rejects a JSON content type with an empty body; an absent body is fine.
    body: Result<Json<ValidateBody>, axum::extract::rejection::JsonRejection>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    // Bound concurrent expensive operations (SHACL validation) — see expensive_semaphore.
    let _permit = state.expensive_semaphore.acquire().await.map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "Server overloaded".to_string(),
        )
    })?;
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    if !state
        .auth_db
        .can_access_dataset(Some(&current_user.user_id), &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Access denied".to_string()));
    }

    // Recording an official run writes the dataset's stored status and
    // history, and the shapes self-heal below adopts/binds Library entries —
    // both are writes. A reader may run validation (as a test) but may do
    // neither. `can_write_dataset` only knows dataset/org roles, so admins
    // (writers everywhere) are added explicitly.
    let can_write = current_user.is_admin()
        || state
            .auth_db
            .can_write_dataset(&current_user.user_id, &dataset)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // What the caller may read; admins read every graph.
    let readable = if current_user.is_admin() {
        None
    } else {
        Some(
            accessible_read_graphs(&state, Some(&current_user))
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.message()))?,
        )
    };
    let may_read = |g: &str| readable.as_ref().is_none_or(|r| r.contains(g));

    // The dataset's graphs, less the persisted-report graph (a run must not
    // read its own report back as data), and those of them the caller may
    // not read: they are no part of this caller's run.
    let entries: Vec<crate::auth::models::DatasetGraphEntry> = state
        .auth_db
        .list_dataset_graph_entries(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .into_iter()
        .filter(|e| !e.graph_iri.starts_with("urn:system:reports:"))
        // Statement-provenance annotations are not data (delta note §6.3).
        .filter(|e| !crate::provenance::is_any_statement_provenance_graph(&e.graph_iri))
        .collect();
    let hidden: std::collections::HashSet<&str> = entries
        .iter()
        .map(|e| e.graph_iri.as_str())
        .filter(|g| !may_read(g))
        .collect();
    // Graphs some dataset holds as private: a shapes graph may be another
    // dataset's, linked or bound here.
    let private_graphs = state
        .auth_db
        .list_private_dataset_graph_iris()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    // Whether the run leaves out a shapes graph of the dataset the caller may
    // not read: then it is not the dataset's run either.
    let mut shapes_withheld = false;

    // Resolve the shapes graph(s): explicit body override, else configured /
    // bound / shapes-role sources.
    let explicit = body
        .as_ref()
        .ok()
        .and_then(|b| b.shapes_graph.clone())
        .filter(|s| !s.trim().is_empty());
    // The dataset's own shapes graphs the caller may read: what validates
    // it, or, under an explicit `shapes_graph`, where that graph's base is
    // looked for when it is a profile. A graph of the dataset the caller may
    // not read (a private shapes-role graph), or another dataset's private
    // graph linked or bound here, shapes no run of theirs, whichever source
    // names it: its messages and paths would reach them in the report.
    let all_sources = resolve_shapes_graphs(dataset_shapes_sources(&state, &dataset));
    let readable_sources: Vec<String> = all_sources
        .iter()
        .filter(|g| !hidden.contains(g.as_str()) && (may_read(g) || !private_graphs.contains(*g)))
        .cloned()
        .collect();
    let shapes_graphs: Vec<String> = if let Some(iri) = explicit {
        validate_iri(&iri).map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                "Invalid shapes_graph IRI: contains disallowed characters or is not absolute"
                    .to_string(),
            )
        })?;
        if !may_read(&iri)
            && !crate::auth::acl::check_graph_permission(
                Some(&current_user),
                &iri,
                "read",
                &state.auth_db,
            )
        {
            return Err((
                StatusCode::FORBIDDEN,
                format!("Read access denied for shapes graph <{iri}>"),
            ));
        }
        vec![iri]
    } else {
        if all_sources.is_empty() {
            return Err((StatusCode::BAD_REQUEST, NO_SHAPES_GRAPH_MSG.to_string()));
        }
        let resolved = readable_sources.clone();
        shapes_withheld = resolved.len() < all_sources.len();
        if resolved.is_empty() {
            return Err((
                StatusCode::BAD_REQUEST,
                NO_READABLE_SHAPES_GRAPH_MSG.to_string(),
            ));
        }
        // Self-heal: shapes graphs that never made it into the Studio Library
        // get adopted + bound now (idempotent, best-effort). Only a writer may
        // trigger it — adopting a Library entry and binding it is a write, and
        // it must not run under a mere reader's authority.
        if can_write {
            for iri in &resolved {
                if let Err(e) =
                    crate::shacl_studio::registration::auto_register_dataset_shapes_graph(
                        &state,
                        &dataset,
                        iri,
                        Some(&current_user.user_id),
                    )
                {
                    debug!("auto-register of shapes graph <{iri}> skipped: {e}");
                }
            }
        }
        resolved
    };

    // Data graphs: the dataset's graphs the caller may read. Shapes graphs
    // stay IN the data set: SHACL allows the shapes graph and data graph to
    // coincide (merged uploads), and excluding them would make a merged
    // shapes+instances graph validate vacuously to "conforms".
    let mut data_graphs: Vec<String> = entries
        .iter()
        .map(|e| e.graph_iri.clone())
        .filter(|g| !hidden.contains(g.as_str()))
        .collect();

    // The declared model version's graphs join the data graphs. SHACL reads
    // the class hierarchy out of the data graph it is given — "all the
    // rdfs:subClassOf declarations needed to walk the class hierarchy need to
    // exist in the data graph" (§2.1.3.2), "the data graph is expected to
    // include all the ontology axioms related to the data" (§3.2) — but model
    // graphs live in the model registry, not in `dataset_graphs`, so a dataset
    // that declares `dct:conformsTo` was validated without the model it
    // conforms to: `sh:targetClass` on a superclass targeted nothing and
    // `sh:class` on one failed, silently. Reasoning already reads them
    // (`conformance::reasoning_sources`); validation now does too. Only graphs
    // the caller may read are added, on the registry's own visibility rule.
    let model_graphs = crate::conformance::model_graphs_for_dataset(
        &state.store,
        &state.auth_db,
        &state.base_url,
        &dataset,
        Some(current_user.user_id.as_str()),
    );
    {
        let existing: std::collections::HashSet<String> = data_graphs.iter().cloned().collect();
        data_graphs.extend(
            model_graphs
                .iter()
                .filter(|g| !existing.contains(*g))
                .cloned(),
        );
    }

    // What is validated as one. A requirement profile restates shapes of its
    // base and names no target, so validated by itself it selects no node and
    // reads as conforming: it is validated together with its base. The base
    // is looked for among the dataset's shapes graphs and its model version's
    // graphs; a graph a profile names outside those joins only when the
    // caller may read it, and a profile whose base they may not read is not
    // run at all: then the run is not the dataset's either.
    let scope_graphs: Vec<String> = {
        let mut graphs = shapes_graphs.clone();
        for g in readable_sources.iter().chain(&model_graphs) {
            if !graphs.contains(g) {
                graphs.push(g.clone());
            }
        }
        graphs
    };
    let reader = std::cell::OnceCell::new();
    let may_read_named = |g: &str| -> bool {
        if hidden.contains(g) {
            return false;
        }
        reader
            .get_or_init(|| {
                crate::shacl_studio::read_scope::ReadScope::for_user(&state.auth_db, &current_user)
                    .map_err(|e| {
                        tracing::warn!(
                            "dataset {dataset_id}: the caller's read scope could not be settled: {e}"
                        )
                    })
                    .ok()
            })
            .as_ref()
            .is_some_and(|r| r.may_read_shapes_graph(&state, g))
    };
    let units = crate::shacl::profiles::units(
        &state.store,
        &shapes_graphs,
        &crate::shacl::profiles::Scope {
            graphs: &scope_graphs,
            may_read: Some(&may_read_named),
        },
    );
    shapes_withheld |= units.iter().any(|u| u.withheld);
    // Every shapes graph the run reads, the bases of its profiles included:
    // what its report is shaped by.
    let shapes_graphs = crate::shacl::profiles::graphs_read(&units);

    // Run SHACL validation once per unit and merge into one report. The path
    // label is a thread-local and must not outlive this block: the awaits
    // below would let it leak onto whatever task runs here next.
    let report = {
        let _path = crate::store::telemetry::ValidationPathGuard::set("dataset");
        crate::shacl::profiles::validate_units(&state.store, &units, &data_graphs, None)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?
    };

    // A test run validates but records nothing — no run row, so it doesn't
    // count officially and the dataset's stored status is left unchanged. A
    // run that could not see every graph or shapes graph of the dataset is
    // one: a caller who may not read the whole dataset must not overwrite its
    // official status with a partial result.
    let partial = !hidden.is_empty() || shapes_withheld;
    // Recording an official run sets the dataset's stored status and history:
    // a write. A reader whose run was COMPLETE (nothing hidden) would otherwise
    // record it — evicting the owner's history, forging a verdict, or setting
    // the official status against an explicit shapes graph. Refuse it, and say
    // to ask for a test run instead. A partial run is answered as a test run
    // just below and never recorded, so it needs no write and stays a `200`.
    if !q.test.unwrap_or(false) && !partial && !can_write {
        return Err((
            StatusCode::FORBIDDEN,
            "Recording a validation run requires write access to the dataset; retry with ?test=true."
                .to_string(),
        ));
    }
    if q.test.unwrap_or(false) || partial {
        return validation_report_response(
            serde_json::json!({
                "run_id": null,
                "ran_at": null,
                "test": true,
                "partial": partial,
            }),
            report,
        );
    }

    // Best-effort private usage telemetry. Only real (non-test) runs count.
    let _ =
        state
            .auth_db
            .record_dataset_usage(&dataset_id, Some(&current_user.user_id), "validate");

    // Persist this run so status + history survive reloads.
    let summary = persist_validation_run(
        &state,
        &dataset_id,
        &report,
        Some(current_user.user_id.as_str()),
        &data_graphs,
        &shapes_graphs,
    )
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Compliance-as-data: also persist the report as standard sh:ValidationReport
    // RDF in a per-dataset system graph, replaced on every official run, so
    // dashboards can query failures via SPARQL (history stays in run rows).
    // Best-effort: an RDF-persistence failure must not fail the validation call.
    {
        let report_graph = format!("urn:system:reports:dataset:{dataset_id}");
        // Registered to the dataset, the report is read by the dataset's
        // readers, so it is private there when a graph it reports on is: one
        // of the dataset's private graphs, or a model graph not everyone may
        // read (the dataset's graphs are all in: the run is official).
        let private = entries.iter().any(|e| e.private)
            || data_graphs.iter().any(|g| {
                !entries.iter().any(|e| &e.graph_iri == g)
                    && !crate::conformance::model_graph_readable(&state, None, g)
            });
        // The base of a profile that is no shapes graph of the dataset, no
        // graph of it and none of its model version joined the run by the
        // caller's own read access. Unless anyone may read it, it is read by
        // whoever that is, not by this dataset's writers.
        let foreign_base = {
            let outside: Vec<&String> = shapes_graphs
                .iter()
                .filter(|g| !units.iter().any(|u| &u.graph == *g))
                .filter(|g| !all_sources.contains(g))
                .filter(|g| !entries.iter().any(|e| &e.graph_iri == *g))
                .filter(|g| !model_graphs.contains(g))
                .collect();
            !outside.is_empty()
                && crate::shacl_studio::read_scope::ReadScope::for_creator(&state.auth_db, None)
                    .map(|anyone| {
                        outside
                            .iter()
                            .any(|g| !anyone.may_read_shapes_graph(&state, g))
                    })
                    .unwrap_or(true)
        };
        // A shapes graph another dataset holds as private is read by that
        // dataset's writers, not by this one's, and a graph registered here
        // is read by this one's at least: no report of such a run is written,
        // and the last one is cleared rather than left to stand for it. The
        // same goes for such a base.
        let foreign_private_shapes = foreign_base
            || shapes_graphs
                .iter()
                .any(|g| private_graphs.contains(g) && !entries.iter().any(|e| &e.graph_iri == g));
        if foreign_private_shapes {
            if let Err(e) = clear_dataset_report_graph(&state, &dataset_id) {
                tracing::warn!(
                    "dataset {dataset_id}: the last report in <{report_graph}> could not be \
                     cleared: {e}"
                );
            }
        } else {
            match place_dataset_report_graph(&state.auth_db, &dataset_id, &report_graph, private) {
                Ok(()) => {
                    let report_iri = format!("{report_graph}#run-{}", summary.id);
                    let ttl =
                        crate::shacl_studio::report_rdf::report_to_turtle(&report, &report_iri);
                    if let Err(e) = state.store.graph_store_put(
                        Some(&report_graph),
                        &ttl,
                        oxigraph::io::RdfFormat::Turtle,
                    ) {
                        debug!("report-RDF persistence skipped: {e}");
                    }
                }
                Err(e) => tracing::warn!(
                    "dataset {dataset_id}: skipped report write to <{report_graph}>: who may read \
                 it could not be settled: {e}"
                ),
            }
        }
    }

    validation_report_response(
        serde_json::json!({
            "run_id": summary.id,
            "ran_at": summary.run_timestamp,
        }),
        report,
    )
}

/// The response of `validate_dataset`: `fields` and `"report": report` as
/// one JSON object, the same bytes `Json(json!({..}))` gave, streamed: the
/// report is never converted into a value tree and written into one buffer
/// beside itself, which at 50 000 results held it three times over (issue
/// #532; see [`crate::shacl::report::ReportJson`]).
fn validation_report_response(
    fields: serde_json::Value,
    report: crate::shacl::report::ValidationReport,
) -> Result<axum::response::Response, (StatusCode, String)> {
    let serde_json::Value::Object(fields) = fields else {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            "validation response fields are not an object".to_string(),
        ));
    };
    let pieces = crate::shacl::report::ReportJson::new(fields, report)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let stream = futures::stream::iter(
        pieces.map(|piece| piece.map(bytes::Bytes::from).map_err(std::io::Error::other)),
    );
    Ok((
        [(
            axum::http::header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static("application/json"),
        )],
        axum::body::Body::from_stream(stream),
    )
        .into_response())
}

/// Query params for `validate_dataset`. `test=true` runs a non-persisted
/// (unofficial) validation.
#[derive(Debug, Deserialize)]
pub struct ValidateQuery {
    pub test: Option<bool>,
}

/// Optional JSON body for `validate_dataset`. `shapes_graph` overrides the
/// dataset's resolved shapes graph(s) for this run.
#[derive(Debug, Deserialize)]
pub struct ValidateBody {
    pub shapes_graph: Option<String>,
}

/// Settle who may read a dataset's report graph before an official run
/// writes into it: registered to the dataset (role System), and private there
/// when `private`. A report graph once private stays private: making it
/// public again is a decision for whoever may change the dataset's graphs.
/// On `Err` the report is not written.
fn place_dataset_report_graph(
    auth_db: &crate::auth::db::AuthDb,
    dataset_id: &str,
    report_graph: &str,
    private: bool,
) -> anyhow::Result<()> {
    let registered = auth_db
        .list_dataset_graph_entries(dataset_id)?
        .into_iter()
        .find(|e| e.graph_iri == report_graph);
    if registered.is_none() {
        auth_db.add_dataset_graph(dataset_id, report_graph)?;
    }
    if private && !registered.is_some_and(|e| e.private) {
        auth_db.set_dataset_graph_private(dataset_id, report_graph, true)?;
    }
    auth_db.set_dataset_graph_role(
        dataset_id,
        report_graph,
        Some(crate::auth::models::GraphKind::System),
    )?;
    Ok(())
}

/// Empty `dataset_id`'s report graph: its last report may not stand where the
/// dataset's readers read it.
fn clear_dataset_report_graph(state: &AppState, dataset_id: &str) -> anyhow::Result<()> {
    let report_graph = format!("urn:system:reports:dataset:{dataset_id}");
    state
        .store
        .update(&format!("CLEAR SILENT GRAPH <{report_graph}>"))
        .map_err(|e| anyhow::anyhow!("{e}"))
}

/// `graph_iri` has just been made private in a dataset: every dataset's report
/// graph holding a report on it follows. A report graph holds its dataset's
/// latest official run; when that run validated the graph, or was shaped by
/// it, the report graph is made private where the dataset holds the graph
/// privately (its writers read it), and cleared where the dataset does not
/// hold it (a shapes graph linked from another dataset: see
/// `validate_dataset`). Where the dataset holds it non-private, its readers
/// read the graph through it anyway. A run stored before runs recorded their
/// graphs counts as reading every graph of its dataset. Stored runs need
/// nothing: `stored_run_view` checks at every read.
pub(crate) fn report_graphs_follow_private_graph(
    state: &AppState,
    graph_iri: &str,
) -> anyhow::Result<()> {
    let db = &state.auth_db;
    for (dataset_id, latest_run) in db.list_datasets_with_report_graph()? {
        let entry = db
            .list_dataset_graph_entries(&dataset_id)?
            .into_iter()
            .find(|e| e.graph_iri == graph_iri);
        if entry.as_ref().is_some_and(|e| !e.private) {
            continue;
        }
        let holds = entry.is_some();
        let read = match &latest_run {
            None => false,
            Some(run) => match (
                db.get_validation_run_graphs(run)?,
                db.get_validation_run_shapes_graphs(run)?,
            ) {
                (None, _) => holds,
                (Some(data), shapes) => {
                    data.iter().any(|g| g == graph_iri)
                        || shapes.is_some_and(|s| s.iter().any(|g| g == graph_iri))
                }
            },
        };
        if !read {
            continue;
        }
        let report_graph = format!("urn:system:reports:dataset:{dataset_id}");
        if holds {
            db.set_dataset_graph_private(&dataset_id, &report_graph, true)?;
        } else {
            clear_dataset_report_graph(state, &dataset_id)?;
        }
    }
    Ok(())
}

/// Count severities, serialize the report, and store a validation run with
/// the graphs it validated (`data_graphs`) and the shapes graphs it validated
/// them against (`shapes_graphs`).
fn persist_validation_run(
    state: &AppState,
    dataset_id: &str,
    report: &crate::shacl::report::ValidationReport,
    triggered_by: Option<&str>,
    data_graphs: &[String],
    shapes_graphs: &[String],
) -> anyhow::Result<crate::auth::models::ShaclRunSummary> {
    use crate::shacl::report::Severity;
    let mut violation_count = 0i64;
    let mut warning_count = 0i64;
    let mut info_count = 0i64;
    for r in &report.results {
        match r.severity {
            Severity::Violation => violation_count += 1,
            Severity::Warning => warning_count += 1,
            Severity::Info => info_count += 1,
        }
    }
    let report_json = serde_json::to_string(report)?;
    let mut summary = state.auth_db.insert_validation_run(
        dataset_id,
        report.conforms,
        report.results_count as i64,
        violation_count,
        warning_count,
        info_count,
        &report_json,
        triggered_by,
    )?;
    // A run that checked nothing says so in the history too: its `conforms`
    // is not a pass.
    if report.nothing_checked() {
        match state
            .auth_db
            .set_validation_run_nothing_checked(&summary.id)
        {
            Ok(()) => summary.nothing_checked = true,
            Err(e) => tracing::warn!(
                "validation run {}: not recorded as having checked nothing: {e}",
                summary.id
            ),
        }
    }
    // What the run read and how long it took, so the history survives a
    // restart (the telemetry rings do not).
    if let Some(m) = &report.metrics {
        if let Err(e) = state.auth_db.set_validation_run_metrics(
            &summary.id,
            m.duration_ms as i64,
            m.quads as i64,
            &m.source,
            m.run_index,
        ) {
            tracing::warn!("validation run {}: metrics not stored: {e}", summary.id);
        }
    }
    // What the run validated, and against what: its report goes in full only
    // to who may read all of it (`stored_run_view`). Unrecorded, it goes to
    // writers only.
    if let Err(e) = state
        .auth_db
        .set_validation_run_graphs(&summary.id, data_graphs, shapes_graphs)
    {
        tracing::warn!(
            "validation run {}: validated graphs not stored, so its report goes to the \
             dataset's writers only: {e}",
            summary.id
        );
    }
    Ok(summary)
}

/// A stored validation run as `user` sees it. Its report carries the focus
/// nodes and values of every graph the run validated, so it goes in full to
/// admins, the dataset's writers, and callers who may read each of those
/// graphs now (by the `/sparql` rule, or the model registry's for a model
/// graph); a graph made private since the run counts as private. It also
/// names its shapes, their paths and messages, so it is withheld from anyone
/// but an admin who may not read a shapes graph it used that some dataset
/// holds as private now, the dataset's writers included: one linked from
/// another dataset need not be theirs to read. The same goes for the base of
/// a requirement profile the run found outside the dataset's own shapes
/// graphs, which they may not read. Anyone else gets the run's
/// summary: `report` is null and `report_withheld` true. A run stored before
/// runs recorded their graphs goes in full to writers only.
fn stored_run_view(
    state: &AppState,
    user: &AuthenticatedUser,
    dataset: &crate::auth::models::Dataset,
    run: crate::auth::models::ShaclValidationRun,
) -> anyhow::Result<serde_json::Value> {
    let shapes_withheld = !user.is_admin()
        && match state.auth_db.get_validation_run_shapes_graphs(&run.id)? {
            None => false,
            Some(shapes) => {
                let withheld =
                    crate::auth::acl::withheld_private_graphs(&state.auth_db, Some(user))?;
                shapes.iter().any(|g| withheld.contains(g))
            }
        };
    // The base of a profile that is no shapes graph of the dataset joined the
    // run by its caller's own read access (`validate_dataset`): the run goes
    // in full only to who may read that base too.
    let base_withheld = !user.is_admin() && {
        let heads: Vec<&String> = run.report.units.iter().map(|u| &u.shapes_graph).collect();
        let bases: Vec<&String> = run
            .report
            .units
            .iter()
            .flat_map(|u| u.shapes_graphs.iter().skip(1))
            .filter(|g| !heads.contains(g))
            .collect();
        if bases.is_empty() {
            false
        } else {
            let sources = resolve_shapes_graphs(dataset_shapes_sources(state, dataset));
            let own = state.auth_db.list_dataset_graphs(&dataset.id)?;
            let outside: Vec<&String> = bases
                .into_iter()
                .filter(|g| !sources.contains(g) && !own.contains(g))
                .collect();
            !outside.is_empty() && {
                let reader =
                    crate::shacl_studio::read_scope::ReadScope::for_user(&state.auth_db, user)?;
                outside
                    .iter()
                    .any(|g| !reader.may_read_shapes_graph(state, g))
            }
        }
    };
    let full = user.is_admin()
        || (!shapes_withheld
            && !base_withheld
            && (state.auth_db.can_write_dataset(&user.user_id, dataset)?
                || match state.auth_db.get_validation_run_graphs(&run.id)? {
                    None => false,
                    Some(graphs) => {
                        let readable = crate::auth::acl::readable_graph_iris(
                            &state.auth_db,
                            Some((user.user_id.as_str(), user.role.as_str())),
                        )?;
                        graphs.iter().all(|g| {
                            readable.contains(g)
                                || crate::conformance::model_graph_readable(
                                    state,
                                    Some(&user.user_id),
                                    g,
                                )
                        })
                    }
                }));
    let mut view = serde_json::to_value(run)?;
    if !full {
        view["report"] = serde_json::Value::Null;
    }
    view["report_withheld"] = serde_json::Value::Bool(!full);
    Ok(view)
}

/// GET /api/datasets/:dataset_id/validation/latest — latest stored run or null
/// (its full report only as `stored_run_view` allows)
pub async fn get_latest_validation_run(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;
    if !state
        .auth_db
        .can_access_dataset(Some(&current_user.user_id), &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Access denied".to_string()));
    }
    let run = state
        .auth_db
        .get_latest_validation_run(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map(|run| stored_run_view(&state, &current_user, &dataset, run))
        .transpose()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(run))
}

/// GET /api/datasets/:dataset_id/validation/history?limit=N — run summaries, newest first
pub async fn get_validation_history(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;
    if !state
        .auth_db
        .can_access_dataset(Some(&current_user.user_id), &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Access denied".to_string()));
    }
    let limit = params
        .get("limit")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(50)
        .clamp(1, 50);
    let runs = state
        .auth_db
        .list_validation_run_summaries(&dataset_id, limit)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(runs))
}

/// GET /api/datasets/:dataset_id/validation/runs/:run_id — one stored run
/// (its full report only as `stored_run_view` allows)
pub async fn get_validation_run(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(state): State<AppState>,
    Path((dataset_id, run_id)): Path<(String, String)>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;
    if !state
        .auth_db
        .can_access_dataset(Some(&current_user.user_id), &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Access denied".to_string()));
    }
    let run = state
        .auth_db
        .get_validation_run(&run_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .filter(|r| r.dataset_id == dataset_id)
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Run not found".to_string()))?;
    let run = stored_run_view(&state, &current_user, &dataset, run)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(run))
}

#[derive(Deserialize)]
pub struct LatestRunsRequest {
    pub dataset_ids: Vec<String>,
}

/// POST /api/shacl/validation/latest — latest run summary per requested dataset
pub async fn list_latest_validation_runs(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(state): State<AppState>,
    Json(req): Json<LatestRunsRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    // Only include datasets the caller may access.
    let mut accessible: Vec<String> = Vec::new();
    for id in &req.dataset_ids {
        if let Some(ds) = state
            .auth_db
            .get_dataset(id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        {
            if state
                .auth_db
                .can_access_dataset(Some(&current_user.user_id), &ds)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            {
                accessible.push(id.clone());
            }
        }
    }
    let runs = state
        .auth_db
        .list_latest_run_summaries(&accessible)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(runs))
}

/// GET /api/datasets/:dataset_id/shapes — get shapes graph
///
/// Supports `Accept: text/shaclc` or `?format=shaclc` to return the W3C SHACL
/// Compact Syntax (422 with a `losses` list when the syntax cannot carry the
/// whole graph; `?lossy=true` for the partial document). Default is Turtle. A shapes graph some dataset holds as private is served
/// only to who may read it, by the rule a `/sparql` query is scoped to; 404
/// when that leaves none.
pub async fn get_shapes(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
    Query(fmt_params): Query<std::collections::HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<Response, (StatusCode, String)> {
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    if !state
        .auth_db
        .can_access_dataset(Some(&current_user.user_id), &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Access denied".to_string()));
    }

    // Same resolution order as validate_dataset: configured shapes_graph_iri,
    // Studio bindings, then shapes-role dataset graphs.
    let resolved = resolve_shapes_graphs(dataset_shapes_sources(&state, &dataset));
    if resolved.is_empty() {
        return Err((StatusCode::NOT_FOUND, NO_SHAPES_GRAPH_MSG.to_string()));
    }
    // A graph some dataset holds as private goes only to who may read it, by
    // the rule a `/sparql` query is scoped to (admins read every graph): this
    // dataset's private shapes-role graph to its writers, not its viewers,
    // and another dataset's, linked or bound here, to that one's.
    let withheld = crate::auth::acl::withheld_private_graphs(&state.auth_db, Some(&current_user))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let shapes_graphs: Vec<String> = resolved
        .into_iter()
        .filter(|g| !withheld.contains(g))
        .collect();
    if shapes_graphs.is_empty() {
        return Err((
            StatusCode::NOT_FOUND,
            NO_READABLE_SHAPES_GRAPH_MSG.to_string(),
        ));
    }

    // Detect SHACLC format request via query param or Accept header
    let want_shaclc = fmt_params
        .get("format")
        .map(|v| v == "shaclc")
        .unwrap_or(false)
        || headers
            .get(ACCEPT)
            .and_then(|v| v.to_str().ok())
            .map(|a| a.contains("text/shaclc"))
            .unwrap_or(false);

    if want_shaclc {
        // SHACLC documents cannot be concatenated (single BASE/prefix block),
        // so the compact syntax is only available for a single shapes graph.
        if shapes_graphs.len() > 1 {
            return Err((
                StatusCode::BAD_REQUEST,
                "SHACLC export supports a single shapes graph, but this dataset resolves to \
                 several. Request Turtle instead."
                    .to_string(),
            ));
        }
        return Ok(shaclc_response(&state, &shapes_graphs[0], &fmt_params));
    }

    // Merge the Turtle of every resolved shapes graph (Turtle allows repeated
    // @prefix directives, so concatenation stays valid — each graph's header
    // binds its labels for the statements that follow it).
    let mut data: Vec<u8> = Vec::new();
    for iri in &shapes_graphs {
        let ttl = state
            .store
            .dump_prefixed(oxigraph::io::RdfFormat::Turtle, Some(iri), |ns| {
                state.prefix_registry.declaration_for(ns)
            })
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        if !data.is_empty() {
            data.extend_from_slice(b"\n");
        }
        data.extend_from_slice(&ttl);
    }

    Ok((StatusCode::OK, [(CONTENT_TYPE, "text/turtle")], data).into_response())
}

/// Whether `user` may replace `dataset_id`'s shapes graph `shapes_iri` through
/// `PUT /api/datasets/:id/shapes` (see there). `Ok(None)` when the dataset
/// already holds the graph (or it is a Library graph the caller may edit),
/// `Ok(Some(claim))` when the write claims it for the dataset (register it
/// with that claim if `claim_registers_with_dataset` agrees: an admin's
/// write of a new graph leaves it to the dataset's editors, of anyone
/// else's graph does not), 403 otherwise.
fn authorize_shapes_graph_write(
    state: &AppState,
    dataset_id: &str,
    shapes_iri: &str,
    user: &AuthenticatedUser,
) -> Result<Option<crate::auth::dataset_graph::GraphClaim>, (StatusCode, String)> {
    use crate::auth::dataset_graph;
    let forbidden = |m: String| (StatusCode::FORBIDDEN, m);
    dataset_graph::refuse_reserved_write_target(
        &state.store,
        &state.base_url,
        dataset_id,
        shapes_iri,
    )
    .map_err(forbidden)?;
    if dataset_graph::dataset_holds_graph(&state.auth_db, &state.base_url, dataset_id, shapes_iri) {
        return Ok(None);
    }
    if shapes_iri.starts_with("urn:shapes:") {
        let orgs = state
            .auth_db
            .get_user_org_ids(&user.user_id)
            .unwrap_or_default();
        let manageable = user.is_admin()
            || crate::shacl_studio::store::ShaclStudioStore::new(state.auth_db.pool())
                .get_shape_graph_by_iri(shapes_iri)
                .ok()
                .flatten()
                .is_some_and(|set| {
                    crate::shacl_studio::access::can_manage_set(
                        &set,
                        Some(&user.user_id),
                        &orgs,
                        false,
                    )
                });
        return if manageable {
            Ok(None)
        } else {
            Err(forbidden(format!(
                "Shapes graph <{shapes_iri}> is a SHACL Studio Library graph you may not edit."
            )))
        };
    }
    dataset_graph::gate_dataset_graph_target(
        &state.store,
        &state.auth_db,
        &state.base_url,
        dataset_id,
        shapes_iri,
        user,
    )
    .map(Some)
    .map_err(forbidden)
}

/// PUT /api/datasets/:dataset_id/shapes — upload shapes graph
pub async fn put_shapes(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
    Query(query): Query<std::collections::HashMap<String, String>>,
    _headers: HeaderMap,
    body: Bytes,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    if !state
        .auth_db
        .can_write_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Write access required".to_string()));
    }

    // Create a shapes graph IRI if not yet set
    let shapes_iri = dataset
        .shapes_graph_iri
        .clone()
        .unwrap_or_else(|| format!("urn:dataset:{}:shapes", dataset_id));

    // The shapes graph is replaced below, on the dataset's authority. That
    // covers a graph the dataset holds (its namespace, or registered to it) and
    // a SHACL Studio Library graph the caller may edit there. A shapes graph
    // that is only linked (`PUT /shacl`) is someone else's to write: it is
    // claimed through the dataset graph gate like any other target, so it
    // holds no data yet or the caller may write it directly, and it is then
    // registered to the dataset (after an admin's write, only a new graph a
    // non-admin could have claimed). A model-registry graph is refused for
    // everyone — an old setting may still name one.
    let shapes_claim =
        authorize_shapes_graph_write(&state, &dataset_id, &shapes_iri, &current_user)?;

    let raw = String::from_utf8(body.to_vec())
        .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid UTF-8".to_string()))?;

    // Detect SHACLC input via Content-Type
    let content_type = _headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("text/turtle");
    let data = if content_type.contains("shaclc") {
        // The W3C SHACL Compact Syntax, parsed strictly: unrecognised input is
        // a 400, never an emptied shapes graph. `?dialect=legacy` (deprecated)
        // parses the pre-W3C dialect, with `lenient=true` its old
        // drop-what-you-cannot-parse behaviour.
        crate::shaclc::parse_request(&raw, &query, "PUT /api/datasets/{id}/shapes")
            .map_err(|e| (StatusCode::BAD_REQUEST, e))?
    } else {
        raw
    };

    state
        .store
        .graph_store_put(Some(&shapes_iri), &data, oxigraph::io::RdfFormat::Turtle)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Update dataset to point to shapes graph
    state
        .auth_db
        .update_dataset_shacl(&dataset_id, dataset.shacl_on_write, Some(&shapes_iri))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if let Some(claim) = shapes_claim.filter(|claim| {
        crate::auth::dataset_graph::claim_registers_with_dataset(
            &state.auth_db,
            &state.base_url,
            &dataset_id,
            &shapes_iri,
            *claim,
            current_user.is_admin(),
        )
    }) {
        crate::auth::dataset_graph::register_claimed_graph(
            &state.auth_db,
            &dataset_id,
            &shapes_iri,
            claim,
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let _ = state.auth_db.set_dataset_graph_role(
            &dataset_id,
            &shapes_iri,
            Some(crate::auth::models::GraphKind::Shapes),
        );
    }

    // Adopt the uploaded shapes into the SHACL Studio Library + validation
    // layer so they are visible and effective (idempotent, best-effort).
    let mut ds_after = dataset.clone();
    ds_after.shapes_graph_iri = Some(shapes_iri.clone());
    if let Err(e) = crate::shacl_studio::registration::auto_register_dataset_shapes_graph(
        &state,
        &ds_after,
        &shapes_iri,
        Some(&current_user.user_id),
    ) {
        tracing::warn!(
            "failed to auto-register uploaded shapes graph <{shapes_iri}> for dataset {dataset_id}: {e}"
        );
    }

    Ok(StatusCode::NO_CONTENT)
}

/// POST /api/datasets/:dataset_id/infer — run SHACL rules to materialize inferred triples
///
/// Runs the rules of the dataset's shapes graphs (resolved as for
/// `validate_dataset`) that the caller may read: the rules of a graph some
/// dataset holds as private run only for who may read it. `partial: true`
/// says a shapes graph was left out; 400 when none is left.
pub async fn infer_dataset(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    // Bound concurrent expensive operations (SHACL inference) — see expensive_semaphore.
    let _permit = state.expensive_semaphore.acquire().await.map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "Server overloaded".to_string(),
        )
    })?;
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    if !state
        .auth_db
        .can_write_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Write access required".to_string()));
    }

    // Same shapes resolution as validate_dataset: configured field, Studio
    // bindings, and shapes-role graphs (union, deduped).
    let all = resolve_shapes_graphs(dataset_shapes_sources(&state, &dataset));
    if all.is_empty() {
        return Err((StatusCode::BAD_REQUEST, NO_SHAPES_GRAPH_MSG.to_string()));
    }
    // What the rules derive is written into the dataset, where its writers
    // and readers read their constants and structure back. So a graph some
    // dataset holds as private, linked or bound here by one of its writers,
    // is no rule of a run by who may not read it (admins read every graph).
    let withheld = crate::auth::acl::withheld_private_graphs(&state.auth_db, Some(&current_user))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let shapes_graphs: Vec<String> = all
        .iter()
        .filter(|g| !withheld.contains(*g))
        .cloned()
        .collect();
    if shapes_graphs.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            NO_READABLE_SHAPES_GRAPH_MSG.to_string(),
        ));
    }
    let partial = shapes_graphs.len() < all.len();

    let data_graphs: Vec<String> = state
        .auth_db
        .list_dataset_graphs(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .into_iter()
        .filter(|g| {
            !g.starts_with("urn:system:reports:")
                && !crate::provenance::is_any_statement_provenance_graph(g)
        })
        .collect();

    // A dataset with no graphs has nothing to infer over. Running anyway would
    // hand the rules the store's *default* graph as their scope — every
    // tenant's data is outside it, but so is anything this dataset owns, so
    // there is nothing to gain and a boundary to lose.
    if data_graphs.is_empty() {
        return Ok(Json(serde_json::json!({
            "inferred_triples": 0,
            "partial": partial,
        })));
    }

    // Where the derived triples go. One data graph: into it, in place, as
    // always. Several: into the dataset's own inference graph — never the
    // store's global default graph, which no dataset holds and which
    // `scope_query_to_authorized` puts out of reach of every reader, so
    // triples materialised there were both unowned and invisible.
    let target_graph = match data_graphs.as_slice() {
        [one] => one.clone(),
        _ => {
            let iri = crate::auth::dataset_graph::dataset_inference_graph_iri(&dataset_id);
            // Registered so it is a graph of the dataset like any other:
            // ACL'd, listed, versioned, and removed with the dataset. It is
            // inside the dataset's own namespace, so the dataset makes it —
            // `origin = created`, which is what lets a detach delete it.
            crate::auth::dataset_graph::register_claimed_graph(
                &state.auth_db,
                &dataset_id,
                &iri,
                crate::auth::dataset_graph::GraphClaim::Created,
            )
            .and_then(|()| {
                state.auth_db.set_dataset_graph_role(
                    &dataset_id,
                    &iri,
                    Some(crate::auth::models::GraphKind::Entailment),
                )
            })
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            iri
        }
    };
    // The engine writes only here, so this is the one graph to authorize. The
    // rules come from a shapes graph the caller may have uploaded themselves.
    if !crate::auth::dataset_graph::dataset_holds_graph(
        &state.auth_db,
        &state.base_url,
        &dataset_id,
        &target_graph,
    ) {
        return Err((
            StatusCode::FORBIDDEN,
            format!("Graph <{target_graph}> is not a graph of dataset '{dataset_id}'"),
        ));
    }

    let mut count = 0usize;
    for shapes_graph_iri in &shapes_graphs {
        count += crate::shacl::infer_into(
            &state.store,
            shapes_graph_iri,
            &data_graphs,
            Some(&target_graph),
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }

    Ok(Json(serde_json::json!({
        "inferred_triples": count,
        "partial": partial,
    })))
}

// ─── SHACLC standalone endpoints ─────────────────────────────────────────────

/// POST /api/shaclc/parse — convert SHACL-C text → Turtle
///
/// Body: W3C SHACL Compact Syntax (Content-Type: text/shaclc or text/plain).
/// `?base=<iri>` sets the initial base IRI; `?dialect=legacy` (deprecated)
/// parses the pre-W3C dialect instead. Response: Turtle.
pub async fn shaclc_parse(
    Query(query): Query<std::collections::HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, (StatusCode, String)> {
    let input = String::from_utf8(body.to_vec())
        .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid UTF-8".to_string()))?;
    let turtle = crate::shaclc::parse_request(&input, &query, "POST /api/shaclc/parse")
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    Ok((StatusCode::OK, [(CONTENT_TYPE, "text/turtle")], turtle).into_response())
}

/// POST /api/shaclc/serialize — convert a shapes graph (by IRI) from the store → SHACLC
///
/// Body: JSON `{"shapes_graph_iri": "urn:..."}` or the IRI directly as plain text.
/// Requires a token, and the caller must be allowed to read the graph they
/// name: the handler reads whatever IRI it is given straight out of the
/// store, so without that check any caller could read any graph.
pub async fn shaclc_serialize(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(state): State<AppState>,
    Query(query): Query<std::collections::HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, (StatusCode, String)> {
    let body_str = String::from_utf8(body.to_vec())
        .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid UTF-8".to_string()))?;

    // Accept both plain IRI text and JSON {"shapes_graph_iri": "..."}
    let shapes_iri = if body_str.trim().starts_with('{') {
        let v: serde_json::Value = serde_json::from_str(&body_str)
            .map_err(|e| (StatusCode::BAD_REQUEST, format!("Invalid JSON: {e}")))?;
        v["shapes_graph_iri"]
            .as_str()
            .ok_or_else(|| {
                (
                    StatusCode::BAD_REQUEST,
                    "Missing shapes_graph_iri field".to_string(),
                )
            })?
            .to_string()
    } else {
        body_str.trim().to_string()
    };

    // The IRI comes from the caller, so it is only theirs to read if the
    // same visibility rules that gate /store and /sparql say so. A graph the
    // caller may not read is refused with the same answer whether or not it
    // exists, so this cannot be used to discover graph IRIs.
    if !check_graph_read_access(&state, Some(&current_user), &shapes_iri)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((
            StatusCode::FORBIDDEN,
            "No read access to that graph".to_string(),
        ));
    }

    Ok(shaclc_response(&state, &shapes_iri, &query))
}

/// A shapes graph as SHACL-C: `200 text/shaclc` when the compact syntax can
/// carry every triple, else `422` with the `losses` list (subject,
/// predicate, object, reason per triple). `?lossy=true` asks for the partial
/// document instead: `200` with an `X-SHACLC-Losses` count header and the
/// losses named in a comment block at the top. The caller has checked that
/// the graph is readable.
pub(crate) fn shaclc_response(
    state: &AppState,
    graph_iri: &str,
    query: &std::collections::HashMap<String, String>,
) -> Response {
    use crate::shaclc::SerializeError;
    let resolve = |ns: &str| state.prefix_registry.declaration_for(ns);
    let lossy = query.get("lossy").is_some_and(|v| v == "true" || v == "1");
    let result = if lossy {
        crate::shaclc::serialize_lossy_with(&state.store, graph_iri, resolve)
    } else {
        crate::shaclc::serialize_with(&state.store, graph_iri, resolve).map(|t| (t, Vec::new()))
    };
    match result {
        Ok((text, losses)) => {
            let mut resp = (StatusCode::OK, [(CONTENT_TYPE, "text/shaclc")], text).into_response();
            if lossy {
                resp.headers_mut()
                    .insert("x-shaclc-losses", losses.len().into());
            }
            resp
        }
        Err(SerializeError::Losses(losses)) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({
                "error": format!(
                    "this shapes graph cannot be written in SHACL Compact Syntax without losing {} triple{}; \
                     request Turtle, or pass lossy=true for the partial document",
                    losses.len(),
                    if losses.len() == 1 { "" } else { "s" }
                ),
                "losses": losses,
            })),
        )
            .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

// ─── RML endpoints ───────────────────────────────────────────────────────────

/// PUT /api/datasets/:dataset_id/mappings — store an RML mapping document
pub async fn put_rml_mapping(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
    body: Bytes,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    if !state
        .auth_db
        .can_write_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Write access required".to_string()));
    }

    let mapping_turtle = String::from_utf8(body.to_vec())
        .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid UTF-8".to_string()))?;

    // Validate that it parses as a valid RML mapping
    crate::rml::parse_rml(&mapping_turtle)
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("Invalid RML mapping: {e}")))?;

    // Store in a named graph: urn:dataset:{id}:rml-mappings
    let mapping_graph = format!("urn:dataset:{}:rml-mappings", dataset_id);
    state
        .store
        .graph_store_put(
            Some(&mapping_graph),
            &mapping_turtle,
            oxigraph::io::RdfFormat::Turtle,
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Register the mapping graph in dataset_graphs
    let _ = state.auth_db.add_dataset_graph(&dataset_id, &mapping_graph);

    Ok(StatusCode::NO_CONTENT)
}

/// GET /api/datasets/:dataset_id/mappings — retrieve the stored RML mapping
pub async fn get_rml_mapping(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
) -> Result<Response, (StatusCode, String)> {
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    if !state
        .auth_db
        .can_access_dataset(Some(&current_user.user_id), &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Access denied".to_string()));
    }

    let mapping_graph = format!("urn:dataset:{}:rml-mappings", dataset_id);
    // A mapping is read and edited by people: `rr:` and `rml:` beat their IRIs.
    let data = state
        .store
        .dump_prefixed(
            oxigraph::io::RdfFormat::Turtle,
            Some(&mapping_graph),
            |ns| state.prefix_registry.declaration_for(ns),
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    if data.is_empty() {
        return Err((
            StatusCode::NOT_FOUND,
            "No RML mapping stored for this dataset".to_string(),
        ));
    }

    Ok((StatusCode::OK, [(CONTENT_TYPE, "text/turtle")], data).into_response())
}

/// POST /api/datasets/:dataset_id/mappings/execute
///
/// Execute the stored RML mapping with source file(s) provided as multipart.
/// Multipart parts:
///   - Optional: `mapping` (text/turtle) — override the stored mapping
///   - One or more: named parts whose name matches the rml:source value
///
/// Query params:
/// - `?preview=true` — return generated triples without persisting
/// - `?graph=<iri>` — override target named graph (default: dataset default graph)
/// - `?base=<iri>` — the base IRI relative IRIs resolve against (R2RML §11.2);
///   a triples map's own `rml:baseIRI` wins
pub async fn execute_rml_mapping(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
    Query(params): Query<std::collections::HashMap<String, String>>,
    mut multipart: Multipart,
) -> Result<Response, (StatusCode, String)> {
    // Bound concurrent expensive operations (RML execution) — see expensive_semaphore.
    let _permit = state.expensive_semaphore.acquire().await.map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "Server overloaded".to_string(),
        )
    })?;
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    if !state
        .auth_db
        .can_write_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Write access required".to_string()));
    }

    let preview = params.get("preview").map(|v| v == "true").unwrap_or(false);
    let on_data_error = on_data_error_param(&params)?;
    let target_graph = params
        .get("graph")
        .cloned()
        .unwrap_or_else(|| format!("urn:dataset:{}:rml-output", dataset_id));

    // Cross-tenant write boundary (fail fast, before any work). `can_write_dataset`
    // only authorizes writing *into this dataset*, not which graph the RML output
    // targets. A non-admin may therefore only write the dataset's own namespaced
    // graphs: gate the `?graph=` target here, and every `rml:graphMap` override at
    // execution. Without this a writer of any dataset could inject triples into
    // another tenant's graph. A model-registry graph is refused for everyone,
    // admins included: this path runs none of the registry's licence checks.
    let target_claim = match crate::auth::dataset_graph::gate_dataset_graph_target(
        &state.store,
        &state.auth_db,
        &state.base_url,
        &dataset_id,
        &target_graph,
        &current_user,
    ) {
        Ok(claim) => claim,
        Err(msg) => {
            state.audit.log_denied(
                Some(current_user.user_id.clone()),
                None,
                "dataset_graph",
                &dataset_id,
                "rml_execute",
                None,
            );
            return Err((StatusCode::FORBIDDEN, msg));
        }
    };

    // Parse multipart: collect mapping override and source files
    let mut mapping_turtle_override: Option<String> = None;
    // Source parts are bytes: a source may be compressed or in an encoding
    // other than UTF-8, which its logical source declares (RML-IO).
    let mut source_data: std::collections::HashMap<String, Vec<u8>> =
        std::collections::HashMap::new();

    while let Ok(Some(field)) = multipart.next_field().await {
        let name = field.name().unwrap_or("").to_string();
        let bytes = field.bytes().await.map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                format!("Multipart read error: {e}"),
            )
        })?;

        if name == "mapping" {
            let text = String::from_utf8(bytes.to_vec()).map_err(|_| {
                (
                    StatusCode::BAD_REQUEST,
                    "The mapping part is not UTF-8".to_string(),
                )
            })?;
            mapping_turtle_override = Some(text);
        } else {
            source_data.insert(name, bytes.to_vec());
        }
    }

    // Load the mapping: override or stored
    let mapping_turtle = if let Some(override_turtle) = mapping_turtle_override {
        override_turtle
    } else {
        let mapping_graph = format!("urn:dataset:{}:rml-mappings", dataset_id);
        let data = state
            .store
            .graph_store_get(Some(&mapping_graph), oxigraph::io::RdfFormat::Turtle)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        if data.is_empty() {
            return Err((
                StatusCode::BAD_REQUEST,
                "No RML mapping stored. Upload one first or provide it as the 'mapping' part."
                    .to_string(),
            ));
        }
        String::from_utf8(data).map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Stored mapping is not valid UTF-8".to_string(),
            )
        })?
    };

    let mut mapping = crate::rml::parse_rml(&mapping_turtle)
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("Invalid RML mapping: {e}")))?;
    if let Some(base) = params.get("base").filter(|b| !b.trim().is_empty()) {
        oxigraph::model::NamedNode::new(base.trim()).map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                format!("base '{base}' is not an absolute IRI: {e}"),
            )
        })?;
        mapping.base_iri = Some(base.trim().to_string());
    }

    if preview {
        // Execute into a temporary in-memory store and return the triples
        let temp = crate::store::TripleStore::in_memory().map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Temp store error: {e}"),
            )
        })?;
        let outcome = crate::rml::execute_with(
            &mapping,
            &source_data,
            &temp,
            Some(&target_graph),
            on_data_error,
            |_| Ok(()),
        )
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
        let turtle_bytes = temp
            .dump_prefixed(oxigraph::io::RdfFormat::Turtle, Some(&target_graph), |ns| {
                state.prefix_registry.declaration_for(ns)
            })
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let turtle = String::from_utf8(turtle_bytes).unwrap_or_default();
        let mut body = serde_json::json!({
            "preview": true,
            "triples_count": outcome.triples,
            "turtle": turtle,
        });
        if !outcome.data_errors.is_empty() {
            body["data_errors"] = serde_json::json!(outcome.data_errors);
        }
        return Ok(Json(body).into_response());
    }

    // Execute into the real store, enforcing the same boundary on every effective
    // (graphMap-overridden) destination graph — a mapping's `rml:graphMap` can name
    // a target other than `?graph=`, so the gate must cover the resolved set too.
    // Each destination the gate lets through is recorded with its claim, so
    // the run registers every graph it writes and the next run finds them
    // held by the dataset (an unregistered graph that now holds data would
    // refuse it).
    let authz_user = current_user.clone();
    let authz_base = state.base_url.clone();
    let authz_db = state.auth_db.clone();
    let authz_store = state.store.clone();
    let authz_ds = dataset_id.clone();
    let claims = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let authz_claims = claims.clone();
    let outcome = crate::rml::execute_with(
        &mapping,
        &source_data,
        &state.store,
        Some(&target_graph),
        on_data_error,
        move |g: &str| {
            let claim = crate::auth::dataset_graph::gate_dataset_graph_target(
                &authz_store,
                &authz_db,
                &authz_base,
                &authz_ds,
                g,
                &authz_user,
            )?;
            authz_claims
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push((g.to_string(), claim));
            Ok(())
        },
    )
    .map_err(|e| (StatusCode::BAD_REQUEST, e))?;

    // Register the target graph in the dataset, and every graphMap
    // destination the dataset may hold, with how the gate found each (created
    // by this run, or taken over by a caller who may write it). The stored
    // mapping is the dataset's editors' to write, so an admin's run registers
    // only destinations a non-admin could have claimed (see
    // `claim_registers_with_dataset`).
    let _ = crate::auth::dataset_graph::register_claimed_graph(
        &state.auth_db,
        &dataset_id,
        &target_graph,
        target_claim,
    );
    let written = claims.lock().unwrap_or_else(|p| p.into_inner()).clone();
    for (g, claim) in written {
        if g == target_graph
            || !crate::auth::dataset_graph::claim_registers_with_dataset(
                &state.auth_db,
                &state.base_url,
                &dataset_id,
                &g,
                claim,
                current_user.is_admin(),
            )
        {
            continue;
        }
        let _ = crate::auth::dataset_graph::register_claimed_graph(
            &state.auth_db,
            &dataset_id,
            &g,
            claim,
        );
    }

    let mut body = serde_json::json!({
        "triples_inserted": outcome.triples,
        "target_graph": target_graph,
    });
    if !outcome.data_errors.is_empty() {
        body["data_errors"] = serde_json::json!(outcome.data_errors);
    }
    Ok(Json(body).into_response())
}

/// `?on_data_error=abort|skip` on the file-mapping endpoints.
fn on_data_error_param(
    params: &std::collections::HashMap<String, String>,
) -> Result<crate::rml::checks::OnDataError, (StatusCode, String)> {
    match params.get("on_data_error") {
        None => Ok(crate::rml::checks::OnDataError::Abort),
        Some(v) => crate::rml::checks::OnDataError::parse(v).ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                format!("unknown on_data_error '{v}'; expected abort (the default) or skip"),
            )
        }),
    }
}

/// POST /api/rml/preview — dry-run RML mapping without persisting
///
/// Multipart: `mapping` (Turtle) + named source file parts.
pub async fn rml_preview(
    State(state): State<AppState>,
    Query(params): Query<std::collections::HashMap<String, String>>,
    mut multipart: Multipart,
) -> Result<Response, (StatusCode, String)> {
    let on_data_error = on_data_error_param(&params)?;
    let mut mapping_turtle: Option<String> = None;
    let mut source_data: std::collections::HashMap<String, Vec<u8>> =
        std::collections::HashMap::new();

    while let Ok(Some(field)) = multipart.next_field().await {
        let name = field.name().unwrap_or("").to_string();
        let bytes = field.bytes().await.map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                format!("Multipart read error: {e}"),
            )
        })?;
        if name == "mapping" {
            let text = String::from_utf8(bytes.to_vec()).map_err(|_| {
                (
                    StatusCode::BAD_REQUEST,
                    "The mapping part is not UTF-8".to_string(),
                )
            })?;
            mapping_turtle = Some(text);
        } else {
            source_data.insert(name, bytes.to_vec());
        }
    }

    let turtle = mapping_turtle.ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "Missing 'mapping' part".to_string(),
        )
    })?;

    let mapping = crate::rml::parse_rml(&turtle)
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("Invalid RML mapping: {e}")))?;

    let temp = crate::store::TripleStore::in_memory().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Temp store error: {e}"),
        )
    })?;
    let outcome =
        crate::rml::execute_with(&mapping, &source_data, &temp, None, on_data_error, |_| {
            Ok(())
        })
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;

    let turtle_bytes = temp
        .dump_prefixed(oxigraph::io::RdfFormat::Turtle, None, |ns| {
            state.prefix_registry.declaration_for(ns)
        })
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut body = serde_json::json!({
        "triples_count": outcome.triples,
        "turtle": String::from_utf8(turtle_bytes).unwrap_or_default(),
    });
    if !outcome.data_errors.is_empty() {
        body["data_errors"] = serde_json::json!(outcome.data_errors);
    }
    Ok(Json(body).into_response())
}

// ─── Helper functions ────────────────────────────────────────────────────────

/// Format a SPARQL term for JSON output.
fn format_term(term: &Term) -> serde_json::Value {
    use oxigraph::model::Term as ModelTerm;
    match term {
        ModelTerm::NamedNode(nn) => serde_json::json!({
            "type": "uri",
            "value": nn.as_str(),
        }),
        ModelTerm::BlankNode(bn) => serde_json::json!({
            "type": "bnode",
            "value": bn.as_str(),
        }),
        ModelTerm::Literal(lit) => {
            let mut obj = serde_json::json!({
                "type": "literal",
                "value": lit.value(),
            });
            if let Some(lang) = lit.language() {
                obj["xml:lang"] = serde_json::json!(lang);
                obj["language"] = serde_json::json!(lang);
            }
            // RDF 1.2 base direction, keyed as in the SPARQL 1.2 JSON results.
            #[cfg(feature = "rdf-12")]
            if let Some(dir) = lit.direction() {
                obj["its:dir"] = serde_json::json!(dir.to_string());
            }
            let dt = lit.datatype();
            if dt.as_str() != "http://www.w3.org/2001/XMLSchema#string" {
                obj["datatype"] = serde_json::json!(dt.as_str());
            }
            obj
        }
        #[cfg(feature = "rdf-12")]
        ModelTerm::Triple(t) => crate::sparql::rdf12_functions::triple_term_to_json(t),
        #[cfg(not(feature = "rdf-12"))]
        _ => serde_json::json!({"type": "unknown", "value": term.to_string()}),
    }
}

#[cfg(all(test, feature = "rdf-12"))]
mod format_term_tests {
    use super::format_term;
    use oxigraph::model::{BaseDirection, Literal, NamedNode, Term, Triple};

    /// The RDF 1.2 base direction is part of the literal: without `its:dir`
    /// `"مرحبا"@ar--rtl` would read back as the different term `"مرحبا"@ar`.
    #[test]
    fn directional_literal_keeps_its_direction() {
        let lit =
            Literal::new_directional_language_tagged_literal("مرحبا", "ar", BaseDirection::Rtl)
                .unwrap();
        let json = format_term(&Term::Literal(lit));
        assert_eq!(json["xml:lang"], "ar");
        assert_eq!(json["its:dir"], "rtl");
        assert!(json.get("datatype").is_none() || json["datatype"].is_string());
        let plain = format_term(&Term::Literal(
            Literal::new_language_tagged_literal_unchecked("hi", "en"),
        ));
        assert!(plain.get("its:dir").is_none(), "{plain}");
    }

    /// A triple term nests its components, direction included.
    #[test]
    fn triple_term_keeps_components_and_direction() {
        let lit =
            Literal::new_directional_language_tagged_literal("hello", "en", BaseDirection::Ltr)
                .unwrap();
        let t = Triple::new(
            NamedNode::new_unchecked("http://ex/s"),
            NamedNode::new_unchecked("http://ex/p"),
            lit,
        );
        let json = format_term(&Term::Triple(Box::new(t)));
        assert_eq!(json["type"], "triple");
        assert_eq!(json["value"]["subject"]["value"], "http://ex/s");
        assert_eq!(json["value"]["object"]["xml:lang"], "en");
        assert_eq!(json["value"]["object"]["its:dir"], "ltr");
    }
}

fn format_sparql_results_as_triples(
    results: oxigraph::sparql::QueryResults,
) -> Result<Vec<serde_json::Value>, AppError> {
    if let oxigraph::sparql::QueryResults::Solutions(solutions) = results {
        let triples: Vec<serde_json::Value> = solutions
            .filter_map(|s| s.ok())
            .map(|solution| {
                let s = solution
                    .get("s")
                    .map(format_term)
                    .unwrap_or(serde_json::Value::Null);
                let p = solution
                    .get("p")
                    .map(format_term)
                    .unwrap_or(serde_json::Value::Null);
                let o = solution
                    .get("o")
                    .map(format_term)
                    .unwrap_or(serde_json::Value::Null);
                let g = solution
                    .get("g")
                    .map(format_term)
                    .unwrap_or(serde_json::Value::Null);
                serde_json::json!({ "subject": s, "predicate": p, "object": o, "graph": g })
            })
            .collect();
        Ok(triples)
    } else {
        Err(AppError::Internal("Expected SELECT results".to_string()))
    }
}

/// Build a query that returns a resource's own triples plus the triples of every
/// blank node reachable from it through a chain of blank nodes (a bounded
/// Concise Bounded Description). All rows are projected as `?s ?p ?o`, where `?s`
/// is the resource IRI for its own triples and a blank node for nested ones.
///
/// Everything is gathered in a single query on purpose: SPARQL blank-node labels
/// are only stable within one result set, so the only way to correlate "the
/// bnode I saw as an object" with "that bnode's properties" is to read them
/// together. `max_depth` bounds how many blank-node hops we follow (cycles and
/// long RDF lists are therefore naturally truncated rather than looping).
fn build_resource_closure_query(iri: &str, graph: Option<&str>, max_depth: usize) -> String {
    let mut branches: Vec<String> = Vec::new();
    // Depth 0 — the resource's own triples.
    branches.push(format!("{{ <{iri}> ?p ?o . BIND(<{iri}> AS ?s) }}"));
    // Depth d — a chain of d blank-node hops ending at the described bnode `?s`.
    for d in 1..=max_depth {
        let mut pat = format!("<{iri}> ?cp0 ");
        for k in 1..d {
            pat.push_str(&format!("?cb{k} . FILTER(isBlank(?cb{k})) ?cb{k} ?cp{k} "));
        }
        pat.push_str("?s . FILTER(isBlank(?s)) ?s ?p ?o .");
        branches.push(format!("{{ {pat} }}"));
    }
    let body = branches.join("\n  UNION ");
    let where_body = match graph {
        Some(g) => format!("GRAPH <{g}> {{\n  {body}\n}}"),
        None => body,
    };
    format!("SELECT DISTINCT ?s ?p ?o WHERE {{\n  {where_body}\n}} ORDER BY ?s ?p ?o")
}

/// Split the rows of a `build_resource_closure_query` result into the resource's
/// own outgoing `{p, o}` pairs and a map of blank-node id → its `{p, o}` pairs.
fn split_resource_closure(
    results: oxigraph::sparql::QueryResults,
) -> Result<
    (
        Vec<serde_json::Value>,
        serde_json::Map<String, serde_json::Value>,
    ),
    AppError,
> {
    use oxigraph::model::Term;
    let mut outgoing: Vec<serde_json::Value> = Vec::new();
    let mut bnodes: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    if let oxigraph::sparql::QueryResults::Solutions(solutions) = results {
        for sol in solutions.filter_map(|s| s.ok()) {
            let p = sol
                .get("p")
                .map(format_term)
                .unwrap_or(serde_json::Value::Null);
            let o = sol
                .get("o")
                .map(format_term)
                .unwrap_or(serde_json::Value::Null);
            let pair = serde_json::json!({ "p": p, "o": o });
            match sol.get("s") {
                Some(Term::BlankNode(bn)) => {
                    bnodes
                        .entry(bn.as_str().to_string())
                        .or_insert_with(|| serde_json::Value::Array(Vec::new()))
                        .as_array_mut()
                        .expect("bnode closure entry is always an array")
                        .push(pair);
                }
                Some(_) => outgoing.push(pair),
                None => {}
            }
        }
        Ok((outgoing, bnodes))
    } else {
        Err(AppError::Internal("Expected SELECT results".to_string()))
    }
}

/// Extract the dataset id from a canonical dataset IRI `{base}/dataset/{id}`
/// (styleguide §3.3). Returns `None` when `iri` is not a dataset IRI — a
/// different base, or extra path segments (a sub-resource), or empty id.
fn dataset_id_from_iri(iri: &str, base_url: &str) -> Option<String> {
    let prefix = format!("{}/dataset/", base_url.trim_end_matches('/'));
    let id = iri.strip_prefix(&prefix)?;
    if id.is_empty() || id.contains('/') {
        return None;
    }
    Some(id.to_string())
}

/// Resolve a blank-node subject (addressed by its stored label) through the
/// low-level quad API, because SPARQL cannot reference a stored blank node by
/// label. Oxigraph preserves blank-node labels in storage, so the label the UI
/// captured from an earlier browse is the same label stored here.
///
/// Returns the same `(outgoing, bnodes, incoming)` shape the named-resource path
/// produces: the requested node's own `{p, o}` pairs, a map of nested blank-node
/// label → its `{p, o}` pairs (a bounded description, so geometry/contact chains
/// still expand inline), and `{s, p}` pairs for triples pointing at it. The scan
/// is restricted to `graphs` (the caller's authorized set) so blank-node identity
/// stays graph-local and access control is respected.
fn resolve_blank_node(
    store: &oxigraph::store::Store,
    label: &str,
    graphs: &[String],
    max_depth: usize,
) -> (
    Vec<serde_json::Value>,
    serde_json::Map<String, serde_json::Value>,
    Vec<serde_json::Value>,
) {
    use oxigraph::model::{BlankNode, GraphNameRef, NamedNode, NamedOrBlankNodeRef, Term, TermRef};
    use std::collections::{HashSet, VecDeque};

    let mut outgoing: Vec<serde_json::Value> = Vec::new();
    let mut bnodes: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    let mut incoming: Vec<serde_json::Value> = Vec::new();

    // Authorized graphs to scan (skip any unparsable IRI defensively).
    let graph_nodes: Vec<NamedNode> = graphs
        .iter()
        .filter_map(|g| NamedNode::new(g).ok())
        .collect();
    if graph_nodes.is_empty() {
        return (outgoing, bnodes, incoming);
    }

    // BFS over blank-node hops. Depth 0 is the requested node (its pairs are the
    // resource's own `outgoing`); deeper hops are nested anonymous nodes keyed in
    // `bnodes`. `seen` guards cycles and `max_depth` bounds the description.
    let mut seen: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<(String, usize)> = VecDeque::new();
    seen.insert(label.to_string());
    queue.push_back((label.to_string(), 0));

    while let Some((bn_label, depth)) = queue.pop_front() {
        let bn = match BlankNode::new(&bn_label) {
            Ok(b) => b,
            Err(_) => continue,
        };
        let mut pairs: Vec<serde_json::Value> = Vec::new();
        for g in &graph_nodes {
            let subj = NamedOrBlankNodeRef::BlankNode(bn.as_ref());
            for quad in store.quads_for_pattern(
                Some(subj),
                None,
                None,
                Some(GraphNameRef::NamedNode(g.as_ref())),
            ) {
                let quad = match quad {
                    Ok(q) => q,
                    Err(_) => continue,
                };
                // Follow nested blank nodes so the inline expander gets the closure.
                if let Term::BlankNode(child) = &quad.object {
                    let cl = child.as_str().to_string();
                    if depth < max_depth && !seen.contains(&cl) {
                        seen.insert(cl.clone());
                        queue.push_back((cl, depth + 1));
                    }
                }
                let p = format_term(&Term::from(quad.predicate));
                let o = format_term(&quad.object);
                pairs.push(serde_json::json!({ "p": p, "o": o }));
            }
        }
        if depth == 0 {
            outgoing = pairs;
        } else {
            bnodes
                .entry(bn_label)
                .or_insert_with(|| serde_json::Value::Array(pairs));
        }
    }

    // Incoming: subjects that reference the requested blank node as an object.
    if let Ok(target) = BlankNode::new(label) {
        for g in &graph_nodes {
            let obj = TermRef::BlankNode(target.as_ref());
            for quad in store.quads_for_pattern(
                None,
                None,
                Some(obj),
                Some(GraphNameRef::NamedNode(g.as_ref())),
            ) {
                let quad = match quad {
                    Ok(q) => q,
                    Err(_) => continue,
                };
                let s = format_term(&Term::from(quad.subject));
                let p = format_term(&Term::from(quad.predicate));
                incoming.push(serde_json::json!({ "s": s, "p": p }));
            }
        }
    }

    (outgoing, bnodes, incoming)
}

fn format_sparql_results_as_pairs(
    results: oxigraph::sparql::QueryResults,
    key1: &str,
    key2: &str,
) -> Result<Vec<serde_json::Value>, AppError> {
    if let oxigraph::sparql::QueryResults::Solutions(solutions) = results {
        let pairs: Vec<serde_json::Value> = solutions
            .filter_map(|s| s.ok())
            .map(|solution| {
                let v1 = solution
                    .get(key1)
                    .map(format_term)
                    .unwrap_or(serde_json::Value::Null);
                let v2 = solution
                    .get(key2)
                    .map(format_term)
                    .unwrap_or(serde_json::Value::Null);
                serde_json::json!({ key1: v1, key2: v2 })
            })
            .collect();
        Ok(pairs)
    } else {
        Err(AppError::Internal("Expected SELECT results".to_string()))
    }
}

// ─── Reasoning API ────────────────────────────────────────────────────────────

pub fn reasoning_routes() -> Router<AppState> {
    Router::new()
        .route("/api/reasoning/materialize", post(reasoning_materialize))
        .route("/api/reasoning/check", post(reasoning_check))
        .route("/api/reasoning/jobs", get(reasoning_jobs_list))
        .route("/api/reasoning/jobs/{job_id}", get(reasoning_job))
        .route("/api/reasoning/status", get(reasoning_status))
        .route("/api/reasoning/rewrite", post(reasoning_rewrite))
        .route("/api/text-search/reindex", post(text_search_reindex))
        .route("/api/text-search/status", get(text_search_status))
        // Identity policy (owl:sameAs) — per dataset and per organisation.
        .route(
            "/api/datasets/{dataset_id}/identity",
            get(crate::entailment::get_dataset_identity)
                .put(crate::entailment::put_dataset_identity)
                .delete(crate::entailment::delete_dataset_identity),
        )
        .route(
            "/api/organisations/{org_id}/identity",
            get(crate::entailment::get_org_identity)
                .put(crate::entailment::put_org_identity)
                .delete(crate::entailment::delete_org_identity),
        )
}

#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
struct MaterializeRequest {
    regime: String,
    /// Graphs the rules may read. Omitted (and no `dataset`): the unnamed
    /// default graph only — the historical behaviour.
    source_graphs: Option<Vec<String>>,
    target_graph: Option<String>,
    /// Reason over this dataset's conformance layer: its data-bearing graphs
    /// plus the model version it conforms to (`GET …/conformance`). Any
    /// `source_graphs` are added on top.
    dataset: Option<String>,
    /// `owl2-rl` only: also run eq-ref, writing `x owl:sameAs x` for every
    /// term (about one triple per term). Omitted: the dataset's entailment
    /// setting with `dataset`, else `false`.
    #[serde(default)]
    eq_ref: Option<bool>,
    /// What `owl:sameAs` may do in a run without `dataset`: `sameas-off`,
    /// `sameas-narrow` (default) or `sameas-full`. A dataset run applies the
    /// dataset's policy (`PUT …/identity`), so this is refused with `dataset`.
    #[serde(default)]
    identity: Option<String>,
    /// `rdfs` only: also apply `rdfD1`, writing a blank node for each typed
    /// literal's value (about two triples per literal-valued triple).
    /// Default `false`.
    #[serde(default)]
    rdfd1: bool,
}

/// `?async=true`: queue the run as a job and answer 202 at once.
#[derive(Debug, Default, serde::Deserialize)]
struct AsyncParam {
    #[serde(default, rename = "async")]
    run_async: bool,
}

/// The HTTP error for a failed reasoning run. An inconsistent ontology, a
/// run that did not reach its fixed point, input outside OWL 2 DL and a
/// request a backend cannot honour are facts about the caller's data, so they
/// are a 422 whose body says what happened (an inconsistent run keeps the
/// derived triples in `target`). A DL backend that is not configured or not
/// reachable is a 503, one that ran out of time a 504 (the answer is
/// unknown), too much input a 413 and a backend crash a 502.
pub(crate) fn reasoning_failure(
    e: crate::reasoning::ReasoningError,
    regime: &str,
    target: &str,
) -> AppError {
    use crate::reasoning::ReasoningError;
    match e {
        ReasoningError::Inconsistency { rule, detail } => {
            AppError::Unprocessable(serde_json::json!({
                "error": format!("the ontology is inconsistent ({rule}): {detail}"),
                "consistent": false,
                "rule": rule,
                "detail": detail,
                "regime": regime,
                "target_graph": target,
            }))
        }
        ReasoningError::NotConverged { iterations, .. } => {
            AppError::Unprocessable(serde_json::json!({
                "error": format!(
                    "{regime} did not reach a fixed point within {iterations} iterations; \
                     the target graph holds only part of the closure"
                ),
                "converged": false,
                "iterations": iterations,
                "regime": regime,
                "target_graph": target,
            }))
        }
        other => backend_failure(other, regime),
    }
}

/// The non-result failures shared by materialisation and checks.
fn backend_failure(e: crate::reasoning::ReasoningError, regime: &str) -> AppError {
    use crate::reasoning::ReasoningError;
    let message = e.to_string();
    match e {
        ReasoningError::NotInProfile { violations } => AppError::Unprocessable(serde_json::json!({
            "error": message,
            "in_profile": false,
            "violations": violations,
            "regime": regime,
        })),
        ReasoningError::NotSupported(_) => AppError::Unprocessable(serde_json::json!({
            "error": message,
            "regime": regime,
        })),
        ReasoningError::Unavailable(_) => AppError::Status(
            StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({ "error": message, "regime": regime }),
        ),
        ReasoningError::Timeout { backend, seconds } => AppError::Status(
            StatusCode::GATEWAY_TIMEOUT,
            serde_json::json!({
                "error": message,
                "result": "unknown",
                "backend": backend,
                "timeout_secs": seconds,
                "regime": regime,
            }),
        ),
        ReasoningError::TooLarge {
            backend,
            triples,
            limit,
        } => AppError::Status(
            StatusCode::PAYLOAD_TOO_LARGE,
            serde_json::json!({
                "error": message,
                "backend": backend,
                "triples": triples,
                "limit": limit,
                "regime": regime,
            }),
        ),
        ReasoningError::Backend { backend, .. } => {
            tracing::warn!("reasoning backend failure: {message}");
            AppError::Status(
                StatusCode::BAD_GATEWAY,
                serde_json::json!({ "error": message, "backend": backend, "regime": regime }),
            )
        }
        other => AppError::Internal(other.to_string()),
    }
}

/// A successful run: the report, plus what a DL backend adds to it.
#[derive(Debug, Clone)]
pub(crate) struct RegimeRun {
    pub report: crate::reasoning::ReasoningReport,
    /// `native` | `konclude` | `sidecar` (owl2-dl only).
    pub backend: Option<String>,
    pub backend_version: Option<String>,
    /// `false`: the backend is sound but not complete (owl2-dl native).
    pub complete: Option<bool>,
    pub warnings: Vec<String>,
}

impl RegimeRun {
    fn plain(report: crate::reasoning::ReasoningReport) -> Self {
        RegimeRun {
            report,
            backend: None,
            backend_version: None,
            complete: None,
            warnings: Vec::new(),
        }
    }
}

/// Run `regime` over `sources` (None = the whole store) into `target`.
/// Shared by `POST /api/reasoning/materialize` and the per-dataset
/// materialisation (`crate::entailment`). `Ok(None)`: unknown regime.
pub(crate) fn run_regime(
    state: &AppState,
    regime: &str,
    sources: Option<Vec<String>>,
    target: &str,
    identity: crate::reasoning::identity::IdentityPolicy,
    options: RegimeOptions,
) -> Result<Option<RegimeRun>, AppError> {
    run_reasoner_with(state, regime, sources, target, identity, options)
        .map_err(|e| reasoning_failure(e, regime, target))
}

/// Per-run switches a regime may honour; the defaults are what every
/// per-dataset run uses.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RegimeOptions {
    /// `owl2-rl`: run eq-ref (`Owl2RLReasoner::with_eq_ref`).
    pub eq_ref: bool,
    /// `rdfs`: apply rdfD1 (`RdfsMaterializer::with_rdfd1`).
    pub rdfd1: bool,
}

/// [`run_regime`] with the reasoner's own error, for a caller that records
/// what the run found (`crate::entailment`).
pub(crate) fn run_reasoner_with(
    state: &AppState,
    regime: &str,
    sources: Option<Vec<String>>,
    target: &str,
    identity: crate::reasoning::identity::IdentityPolicy,
    options: RegimeOptions,
) -> Result<Option<RegimeRun>, crate::reasoning::ReasoningError> {
    // Apply the scope to whichever reasoner the regime selects.
    // Unused when every regime feature is off (`--no-default-features`).
    #[allow(unused_macros)]
    macro_rules! scoped {
        ($m:expr) => {{
            let m = $m;
            match &sources {
                Some(s) => m.with_sources(s.clone()),
                None => m,
            }
        }};
    }
    // Silence unused-variable warnings for the case where no reasoning feature is
    // compiled in (only the `_ => Err(...)` arm fires, leaving state/target unused).
    let _ = (&state, target, identity, &sources, options);

    // Match returns Some(report) for a recognised regime or None for an unknown one.
    // Both branches are always present in the match so no unreachable-code warning fires.
    let report: Option<crate::reasoning::ReasoningReport> = match regime {
        #[cfg(feature = "rdfs-entailment")]
        "rdfs" => {
            let m = scoped!(crate::reasoning::rdfs::RdfsMaterializer::with_target(
                &state.store,
                target
            )
            .with_rdfd1(options.rdfd1));
            Some(m.materialize()?)
        }
        #[cfg(feature = "owl2-rl")]
        "owl2-rl" => {
            let m = scoped!(crate::reasoning::owl2_rl::Owl2RLReasoner::new(&state.store)
                .with_target(target)
                .with_identity_policy(identity)
                .with_eq_ref(options.eq_ref));
            Some(m.materialize()?)
        }
        #[cfg(feature = "owl2-el")]
        "owl2-el" => {
            let m = scoped!(
                crate::reasoning::owl2_el::El2Classifier::new(&state.store).with_target(target)
            );
            Some(m.classify()?)
        }
        #[cfg(feature = "owl2-ql")]
        "owl2-ql" => {
            let rw = scoped!(
                crate::reasoning::owl2_ql::QLQueryRewriter::new(&state.store).with_target(target)
            );
            Some(rw.materialize()?)
        }
        #[cfg(feature = "owl2-dl")]
        "owl2-dl" => {
            // The backend `OTS_DL_BACKEND` names — native rules, Konclude or
            // the reasoner sidecar. None configured is a 503, and a failing
            // external backend never falls back to the native rules.
            let run = crate::reasoning::dl_backend::materialize(
                &state.store,
                &state.dl,
                sources.as_deref(),
                target,
                identity,
            )?;
            return Ok(Some(RegimeRun {
                report: run.report,
                backend: Some(run.backend.to_string()),
                backend_version: run.version,
                complete: Some(run.complete),
                warnings: run.warnings,
            }));
        }
        _ => None,
    };
    Ok(report.map(RegimeRun::plain))
}

/// The identity policy a request without a dataset asked for: `identity`
/// parsed, else the built-in default (`sameas-narrow`, the same default every
/// dataset starts from). With a dataset the dataset's own policy applies and
/// `identity` is refused: `PUT …/identity` is the one place it is set.
fn requested_identity(
    dataset: Option<&str>,
    identity: Option<&str>,
) -> Result<crate::reasoning::identity::IdentityPolicy, AppError> {
    use crate::reasoning::identity::IdentityPolicy;
    match (dataset, identity) {
        (_, None) => Ok(IdentityPolicy::default()),
        (Some(_), Some(_)) => Err(AppError::BadRequest(
            "a dataset run applies the dataset's identity policy; set it with \
             PUT /api/datasets/{id}/identity, or leave `dataset` out to choose one per run"
                .into(),
        )),
        (None, Some(raw)) => IdentityPolicy::parse(raw).ok_or_else(|| {
            AppError::BadRequest(format!(
                "unknown identity policy `{raw}`; one of {}",
                IdentityPolicy::ALL.join(", ")
            ))
        }),
    }
}

/// The graphs a reasoning request may read: a dataset's conformance layer
/// (only the graphs the caller can read), explicit `source_graphs` the caller
/// can read, or — neither given — `None`, the unnamed default graph. Also the
/// identity policy that applies: the dataset's, else the one the request
/// names ([`requested_identity`], default `sameas-narrow`).
fn reasoning_scope(
    state: &AppState,
    user: &AuthenticatedUser,
    dataset: Option<&str>,
    source_graphs: Option<Vec<String>>,
    identity: Option<&str>,
) -> Result<
    (
        Option<Vec<String>>,
        crate::reasoning::identity::IdentityPolicy,
    ),
    AppError,
> {
    // A dataset run applies the dataset's identity policy (what owl:sameAs
    // may do, whether linksets are premises); a run without one takes the
    // policy it names, by default the dataset default `sameas-narrow`.
    let mut identity = requested_identity(dataset, identity)?;
    let sources: Option<Vec<String>> = if let Some(ds_id) = dataset {
        let ds = state
            .auth_db
            .get_dataset(ds_id)
            .map_err(|e| AppError::Internal(e.to_string()))?
            .ok_or_else(|| AppError::NotFound(format!("Dataset '{ds_id}' not found")))?;
        let visible = state
            .auth_db
            .can_access_dataset(Some(&user.user_id), &ds)
            .map_err(|e| AppError::Internal(e.to_string()))?;
        if !visible {
            return Err(AppError::NotFound(format!("Dataset '{ds_id}' not found")));
        }
        let (layer, effective) = crate::entailment::reasoning_sources(state, &ds);
        identity = effective.policy;
        // `reasoning_sources` (via `conformance::resolve`) hands back the
        // dataset's whole reasoning layer, its private graphs included: it does
        // not filter on who is asking. But materialisation writes the derived
        // consequences into a caller-chosen target the caller can read (and a
        // check reports what follows), so a viewer could launder a private
        // graph's triples out through it. Keep only the layer graphs the caller
        // may read — the model registry's own visibility rule still admits model
        // graphs — exactly as the explicit `source_graphs` below are
        // read-checked. Admins read every graph.
        let mut layer: Vec<String> = if user.is_admin() {
            layer
        } else {
            let mut kept = Vec::with_capacity(layer.len());
            for g in layer {
                if check_graph_read_access(state, Some(user), &g)
                    .map_err(|e| AppError::Internal(e.to_string()))?
                    || crate::conformance::model_graph_readable(state, Some(&user.user_id), &g)
                {
                    kept.push(g);
                }
            }
            kept
        };
        for g in source_graphs.unwrap_or_default() {
            if !check_graph_read_access(state, Some(user), &g)
                .map_err(|e| AppError::Internal(e.to_string()))?
                && !crate::conformance::model_graph_readable(state, Some(&user.user_id), &g)
            {
                return Err(AppError::Forbidden(format!("no read access to <{g}>")));
            }
            if !layer.contains(&g) {
                layer.push(g);
            }
        }
        Some(layer)
    } else if let Some(explicit) = source_graphs {
        for g in &explicit {
            if !check_graph_read_access(state, Some(user), g)
                .map_err(|e| AppError::Internal(e.to_string()))?
                && !crate::conformance::model_graph_readable(state, Some(&user.user_id), g)
            {
                return Err(AppError::Forbidden(format!("no read access to <{g}>")));
            }
        }
        Some(explicit)
    } else {
        None
    };
    Ok((sources, identity))
}

/// [`reasoning_scope`] over a borrowed `source_graphs` list, for
/// `POST /api/swrl/execute`.
fn resolve_reasoning_scope(
    state: &AppState,
    user: &AuthenticatedUser,
    dataset: Option<&str>,
    source_graphs: Option<&[String]>,
    identity: Option<&str>,
) -> Result<
    (
        Option<Vec<String>>,
        crate::reasoning::identity::IdentityPolicy,
    ),
    AppError,
> {
    reasoning_scope(
        state,
        user,
        dataset,
        source_graphs.map(<[String]>::to_vec),
        identity,
    )
}

/// Run `work` on the blocking pool under the expensive-operations semaphore —
/// now, or (`run_async`) as a background job that answers 202 at once.
async fn run_reasoning_work<F>(
    state: &AppState,
    user: &AuthenticatedUser,
    kind: &'static str,
    dataset: Option<String>,
    run_async: bool,
    work: F,
) -> Result<Response, AppError>
where
    F: FnOnce() -> Result<serde_json::Value, AppError> + Send + 'static,
{
    if run_async {
        let id = super::reasoning_jobs::create(&user.user_id, kind, dataset);
        let sem = state.expensive_semaphore.clone();
        let job = id.clone();
        tokio::spawn(async move {
            // Bound concurrent expensive operations, as the synchronous path does.
            let _permit = sem.acquire_owned().await;
            super::reasoning_jobs::start(&job);
            let (status, body) = match tokio::task::spawn_blocking(work).await {
                Ok(Ok(body)) => (StatusCode::OK, body),
                Ok(Err(e)) => e.status_and_body(),
                Err(e) => AppError::Internal(format!("reasoning job: {e}")).status_and_body(),
            };
            super::reasoning_jobs::finish(&job, status, body);
        });
        return Ok(super::reasoning_jobs::accepted(&id));
    }
    // Bound concurrent expensive operations so a burst of reasoning calls can't
    // occupy every Tokio worker and starve the runtime.
    let permit = state
        .expensive_semaphore
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| AppError::Internal("Server overloaded".to_string()))?;
    // The rules are synchronous store work that can run for minutes: keep it
    // off the async workers. The permit moves into the blocking task, so a
    // client that disconnects (dropping this handler) does not free the slot
    // while the work — and any sidecar call it makes — is still running.
    let body = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .map_err(|e| AppError::Internal(format!("reasoning task: {e}")))??;
    Ok((StatusCode::OK, Json(body)).into_response())
}

/// POST /api/reasoning/materialize — run an entailment regime
/// (`?async=true`: as a background job, `GET /api/reasoning/jobs/{id}`).
async fn reasoning_materialize(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Query(params): Query<AsyncParam>,
    Json(body): Json<MaterializeRequest>,
) -> Result<Response, AppError> {
    let job_dataset = body.dataset.clone();
    // A dataset run with no target writes the dataset's own entailment graph
    // for the regime, `urn:entailment:<regime>:<dataset>`, which the
    // dataset's writers may fill (as `PUT …/entailment` and a dataset-scoped
    // `/api/swrl/execute` do). Otherwise the shared graph of the regime.
    let dataset_target = match (&body.target_graph, body.dataset.as_deref()) {
        (None, Some(ds_id)) => {
            if !crate::entailment::REGIMES.contains(&body.regime.as_str()) {
                return Err(AppError::BadRequest(format!(
                    "Unknown reasoning regime: {}",
                    body.regime
                )));
            }
            let ds = state
                .auth_db
                .get_dataset(ds_id)
                .map_err(|e| AppError::Internal(e.to_string()))?
                .ok_or_else(|| AppError::NotFound(format!("Dataset '{ds_id}' not found")))?;
            let can_write = user.is_admin()
                || (user.write_access
                    && state
                        .auth_db
                        .can_write_dataset(&user.user_id, &ds)
                        .map_err(|e| AppError::Internal(e.to_string()))?);
            if !can_write {
                return Err(AppError::Forbidden(format!(
                    "writing dataset '{ds_id}''s entailment graph needs write access to the \
                     dataset; pass a target_graph you may write instead"
                )));
            }
            Some(crate::entailment::dataset_entailment_graph(
                &body.regime,
                ds_id,
            ))
        }
        _ => None,
    };
    let target = match dataset_target.clone() {
        Some(t) => t,
        None => body
            .target_graph
            .clone()
            .unwrap_or_else(|| match body.regime.as_str() {
                "rdfs" => crate::reasoning::common::RDFS_ENTAILMENT_GRAPH.to_string(),
                "owl2-rl" => crate::reasoning::common::OWL2_RL_ENTAILMENT_GRAPH.to_string(),
                "owl2-el" => crate::reasoning::common::OWL2_EL_ENTAILMENT_GRAPH.to_string(),
                "owl2-ql" => crate::reasoning::common::OWL2_QL_ENTAILMENT_GRAPH.to_string(),
                "owl2-dl" => crate::reasoning::common::OWL2_DL_ENTAILMENT_GRAPH.to_string(),
                _ => format!("urn:entailment:{}", body.regime),
            }),
    };

    // Materialization writes derived triples into `target` — previously with NO
    // authorization, so any authenticated caller could write arbitrary (incl.
    // shared entailment / other tenants') graphs. Require write permission on the
    // target graph (admins bypass; server-owned entailment graphs therefore need
    // an explicit grant or admin). The dataset's own graph was checked above.
    if dataset_target.is_none() {
        require_graph_write(&state, Some(&user), Some(target.as_str()))?;
    }

    // The graphs the rules may read. `source_graphs` used to be parsed and then
    // ignored — every regime materialised over the unnamed default graph, so a
    // dataset's named graphs were invisible to this endpoint however it was
    // called. Scoped now: a dataset's conformance layer, explicit graphs the
    // caller may read, or (neither given) the default graph as before.
    let (sources, identity) = reasoning_scope(
        &state,
        &user,
        body.dataset.as_deref(),
        body.source_graphs.clone(),
        body.identity.as_deref(),
    )?;
    let regime = body.regime.clone();
    let st = state.clone();
    // eq-ref: as asked, else as the dataset's entailment setting has it.
    let eq_ref = body.eq_ref.unwrap_or_else(|| {
        body.dataset.as_deref().is_some_and(|d| {
            crate::entailment::config(&state.auth_db, d)
                .ok()
                .flatten()
                .is_some_and(|c| c.eq_ref)
        })
    });
    let options = RegimeOptions {
        eq_ref,
        rdfd1: body.rdfd1,
    };
    let work = move || -> Result<serde_json::Value, AppError> {
        // Entailment graphs are derived data and must be rebuilt from
        // scratch each run. Materialisation only ever INSERTed, so after a
        // source triple was deleted or edited its stale consequences stayed
        // in `urn:entailment:*` forever — and were still folded into every
        // `?entailment=` query. Only the server-owned entailment namespace
        // is cleared: a caller may legitimately target one of their own
        // graphs, and clearing that would destroy data.
        if target.starts_with("urn:entailment:") {
            st.store
                .update(&format!("CLEAR SILENT GRAPH <{target}>"))
                .map_err(|e| AppError::Internal(format!("clearing <{target}>: {e}")))?;
        }
        let run = run_regime(&st, &regime, sources.clone(), &target, identity, options)?
            .ok_or_else(|| AppError::BadRequest(format!("Unknown reasoning regime: {regime}")))?;
        let r = &run.report;
        let mut out = serde_json::json!({
            "regime": r.regime,
            "triples_added": r.triples_added,
            "iterations": r.iterations,
            "elapsed_ms": r.elapsed_ms,
            "target_graph": r.target_graph,
            // The graphs the rules read (null: the unnamed default graph).
            "sources": sources,
            // true: the regime checked consistency and found none violated;
            // null: the regime has no inconsistency rules (an inconsistent
            // run is a 422, never a 200).
            "consistent": crate::reasoning::common::checks_consistency(&r.regime).then_some(true),
            // The identity policy the run applied (the dataset's, or the
            // request's, default `sameas-narrow`).
            "identity": identity.as_str(),
        });
        // Axioms the regime could not use (outside its profile), by
        // construct (D9: `owl2-el`, `owl2-ql`); only present when there were
        // any.
        if !r.ignored.is_empty() {
            out["ignored"] = serde_json::json!(r.ignored);
        }
        if let Some(b) = &run.backend {
            out["backend"] = serde_json::json!(b);
            out["backend_version"] = serde_json::json!(run.backend_version);
            out["complete"] = serde_json::json!(run.complete);
            out["warnings"] = serde_json::json!(run.warnings);
        }
        Ok(out)
    };
    run_reasoning_work(
        &state,
        &user,
        "materialize",
        job_dataset,
        params.run_async,
        work,
    )
    .await
}

#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
struct CheckRequest {
    /// `consistency` | `entailment` | `satisfiability` | `profile`
    task: String,
    /// Reason over this dataset's conformance layer (graphs the caller can read).
    dataset: Option<String>,
    /// Graphs to read (each read-checked); with `dataset`, added to its layer.
    source_graphs: Option<Vec<String>>,
    /// The premise as Turtle, instead of `dataset` / `source_graphs`.
    premise: Option<String>,
    /// `entailment`: the conclusion as Turtle.
    conclusion: Option<String>,
    /// `satisfiability`: the class IRI.
    class: Option<String>,
    /// What `owl:sameAs` may do without `dataset` (see `MaterializeRequest`).
    identity: Option<String>,
}

/// POST /api/reasoning/check — an OWL 2 DL consistency, entailment,
/// satisfiability or profile check (OWL 2 Conformance §2.2). A check that ran
/// is a 200 whose `result` is `true`, `false` or `unknown`; an inconsistent
/// input adds the fields of the materialisation 422 (`consistent: false`,
/// `rule`, `detail`). `?async=true` runs it as a background job.
async fn reasoning_check(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Query(params): Query<AsyncParam>,
    Json(body): Json<CheckRequest>,
) -> Result<Response, AppError> {
    #[cfg(not(feature = "owl2-dl"))]
    {
        let _ = (&state, &user, &params, &body);
        Err(AppError::Status(
            StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({ "error": "this build has no OWL 2 DL support (feature owl2-dl)" }),
        ))
    }
    #[cfg(feature = "owl2-dl")]
    {
        use crate::reasoning::dl_backend::CheckTask;
        let parse = |what: &str, ttl: &str| -> Result<Vec<oxigraph::model::Triple>, AppError> {
            oxigraph::io::RdfParser::from_format(oxigraph::io::RdfFormat::Turtle)
                .for_slice(ttl.as_bytes())
                .map(|q| q.map(oxigraph::model::Triple::from))
                .collect::<Result<_, _>>()
                .map_err(|e| AppError::BadRequest(format!("{what} is not valid Turtle: {e}")))
        };
        let task = match body.task.trim().to_ascii_lowercase().as_str() {
            "consistency" => CheckTask::Consistency,
            "profile" => CheckTask::Profile,
            "entailment" => CheckTask::Entailment {
                conclusion: parse(
                    "conclusion",
                    body.conclusion.as_deref().ok_or_else(|| {
                        AppError::BadRequest(
                            "an entailment check needs `conclusion` (Turtle)".into(),
                        )
                    })?,
                )?,
            },
            "satisfiability" => {
                let class = body.class.clone().ok_or_else(|| {
                    AppError::BadRequest("a satisfiability check needs `class` (an IRI)".into())
                })?;
                oxigraph::model::NamedNode::new(class.as_str())
                    .map_err(|e| AppError::BadRequest(format!("class <{class}>: {e}")))?;
                CheckTask::Satisfiability { class }
            }
            other => {
                return Err(AppError::BadRequest(format!(
                "unknown task `{other}`; one of consistency, entailment, satisfiability, profile"
            )))
            }
        };
        let premise = match &body.premise {
            Some(ttl) => {
                if body.dataset.is_some() || body.source_graphs.is_some() {
                    return Err(AppError::BadRequest(
                        "give either `premise` or `dataset` / `source_graphs`, not both".into(),
                    ));
                }
                Some(parse("premise", ttl)?)
            }
            None => None,
        };
        let (sources, identity) = if premise.is_some() {
            (None, requested_identity(None, body.identity.as_deref())?)
        } else {
            reasoning_scope(
                &state,
                &user,
                body.dataset.as_deref(),
                body.source_graphs.clone(),
                body.identity.as_deref(),
            )?
        };
        let st = state.clone();
        let work = move || -> Result<serde_json::Value, AppError> {
            let task_name = task.name();
            let (o, backend, complete) = crate::reasoning::dl_backend::check(
                &st.store,
                &st.dl,
                sources.as_deref(),
                premise,
                &task,
                identity,
            )
            .map_err(|e| backend_failure(e, "owl2-dl"))?;
            let mut out = serde_json::json!({
                "task": task_name,
                "result": o.result,
                "regime": "owl2-dl",
                "backend": backend,
                "backend_version": o.version,
                "complete": complete,
                "sources": sources,
                "warnings": o.warnings,
            });
            if let Some(d) = &o.detail {
                out["detail"] = serde_json::json!(d);
            }
            if task_name == "profile" {
                out["in_profile"] = serde_json::json!(o.violations.is_empty());
                out["violations"] = serde_json::json!(o.violations);
            }
            if task_name == "consistency" {
                out["consistent"] = match o.result {
                    crate::reasoning::dl_backend::Tri::True => serde_json::json!(true),
                    crate::reasoning::dl_backend::Tri::False => serde_json::json!(false),
                    crate::reasoning::dl_backend::Tri::Unknown => serde_json::Value::Null,
                };
            }
            // The same fields as the materialisation 422 for an inconsistent input.
            if let Some((rule, detail)) = o.inconsistency {
                out["consistent"] = serde_json::json!(false);
                out["rule"] = serde_json::json!(rule);
                out["detail"] = serde_json::json!(detail);
            }
            Ok(out)
        };
        let job_dataset = body.dataset.clone();
        run_reasoning_work(&state, &user, "check", job_dataset, params.run_async, work).await
    }
}

/// GET /api/reasoning/jobs/{job_id} — a background run's status and, once it
/// finished, the HTTP status and body the synchronous call would have sent.
/// Visible to the user who started it and to admins; anyone else gets 404.
async fn reasoning_job(
    Extension(user): Extension<AuthenticatedUser>,
    Path(job_id): Path<String>,
) -> Result<Response, AppError> {
    match super::reasoning_jobs::get(&job_id, &user.user_id, user.is_admin()) {
        Some(job) => Ok((StatusCode::OK, Json(job.to_json())).into_response()),
        None => Err(AppError::NotFound(format!(
            "reasoning job {job_id} not found"
        ))),
    }
}

#[derive(Debug, Default, serde::Deserialize)]
struct JobsQuery {
    /// Only the jobs run over this dataset.
    dataset: Option<String>,
}

/// GET /api/reasoning/jobs — the caller's background runs (an admin's view
/// holds everyone's), newest first; `?dataset=` narrows them to one dataset.
async fn reasoning_jobs_list(
    Extension(user): Extension<AuthenticatedUser>,
    Query(q): Query<JobsQuery>,
) -> Result<Response, AppError> {
    let jobs: Vec<serde_json::Value> =
        super::reasoning_jobs::list(&user.user_id, user.is_admin(), q.dataset.as_deref())
            .iter()
            .map(|j| j.to_json())
            .collect();
    Ok((StatusCode::OK, Json(serde_json::json!({ "jobs": jobs }))).into_response())
}

/// GET /api/reasoning/status — counts of entailed triples per shared
/// entailment graph, and the server's OWL 2 DL backend (`null`: `owl2-dl` is
/// unavailable).
async fn reasoning_status(State(state): State<AppState>) -> Result<Response, AppError> {
    let graphs = [
        crate::reasoning::common::RDFS_ENTAILMENT_GRAPH,
        crate::reasoning::common::OWL2_RL_ENTAILMENT_GRAPH,
        crate::reasoning::common::OWL2_EL_ENTAILMENT_GRAPH,
        crate::reasoning::common::OWL2_QL_ENTAILMENT_GRAPH,
        crate::reasoning::common::OWL2_DL_ENTAILMENT_GRAPH,
    ];
    let mut counts = serde_json::json!({});
    for g in &graphs {
        let count = crate::reasoning::common::count_graph(&state.store, g).unwrap_or(0);
        counts[*g] = serde_json::json!(count);
    }
    let result = serde_json::json!({
        "graphs": counts,
        "dl_backend": state.dl.backend.map(|b| b.as_str()),
    });
    Ok((StatusCode::OK, Json(result)).into_response())
}

#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
struct RewriteRequest {
    query: String,
    regime: Option<String>,
    /// Read the TBox from this dataset's reasoning sources (as far as the
    /// caller may read them) instead of every graph the caller may read.
    #[serde(default)]
    dataset: Option<String>,
}

/// POST /api/reasoning/rewrite — debug endpoint: return the rewritten query.
/// With `dataset` the TBox comes from that dataset's reasoning sources.
///
/// The rewriting spells out the TBox it was computed from (every subclass and
/// sub-property it unions in), so the TBox is read only from graphs the
/// caller may read — the same set `/sparql` scopes them to. An admin's
/// rewriting reads the unnamed default graph, as it always did.
async fn reasoning_rewrite(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Json(body): Json<RewriteRequest>,
) -> Result<Response, AppError> {
    // Silence unused-variable warning when no reasoning features are compiled in.
    let _ = (&state, &user);
    let regime = body.regime.as_deref().unwrap_or("owl2-ql");
    let rewritten = match regime {
        #[cfg(feature = "owl2-ql")]
        "owl2-ql" => {
            let rw = crate::reasoning::owl2_ql::QLQueryRewriter::new(&state.store);
            let rw = if let Some(ds) = body.dataset.as_deref() {
                // The dataset's layer, read-checked as a materialisation's is.
                let (sources, _) = reasoning_scope(&state, &user, Some(ds), None, None)?;
                let mut sources = sources.unwrap_or_default();
                if sources.is_empty() {
                    sources.push(EMPTY_SCOPE_GRAPH.to_string());
                }
                rw.with_sources(sources)
            } else if user.is_admin() {
                rw
            } else {
                let mut readable: Vec<String> = accessible_read_graphs(&state, Some(&user))?
                    .into_iter()
                    .collect();
                readable.sort_unstable();
                if readable.is_empty() {
                    // An empty scope must read nothing, not fall back to a default.
                    readable.push(EMPTY_SCOPE_GRAPH.to_string());
                }
                rw.with_sources(readable)
            };
            rw.rewrite_query(&body.query)
                .map_err(|e| AppError::Internal(e.to_string()))?
        }
        _ => body.query.clone(),
    };
    Ok((
        StatusCode::OK,
        Json(serde_json::json!({ "rewritten": rewritten })),
    )
        .into_response())
}

/// POST /api/text-search/reindex — rebuild the Tantivy index from the store.
///
/// A full reindex is a global, store-wide, expensive operation, so it is
/// restricted to admins (previously any authenticated caller could trigger it,
/// an easy CPU/IO DoS lever).
async fn text_search_reindex(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
) -> Result<Response, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden(
            "Admin access required to reindex".to_string(),
        ));
    }
    // Suppress unused-variable warning when text-search feature is disabled.
    let _ = &state;
    #[cfg(feature = "text-search")]
    {
        if state.text_index.is_some() {
            // A whole-store rebuild takes seconds to minutes, and the text_search
            // module's own contract says it must never be called straight from an
            // async task — this handler did exactly that, pinning a Tokio worker
            // for the duration. It also skipped `text_sync_lock`, so a manual
            // reindex could run concurrently with the background auto-sync and the
            // two would delete each other's documents.
            let st = state.clone();
            let started = std::time::Instant::now();
            let started_at = chrono::Utc::now().to_rfc3339();
            REINDEX_RUNNING.store(true, std::sync::atomic::Ordering::Relaxed);
            let result = tokio::task::spawn_blocking(move || {
                let idx = st.text_index.as_ref().expect("checked above");
                let _guard = st
                    .text_sync_lock
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                // Clear the dirty mark before the rebuild, so a write landing
                // mid-rebuild leaves the index dirty afterwards rather than
                // having its mark erased (mirrors sync_text_index_if_dirty).
                st.text_dirty
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                // The rebuild covers every write recorded so far.
                let _ = st.store.search_journal().take();
                let res = idx.reindex_from_store(&st.store);
                if res.is_err() {
                    st.text_dirty
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                }
                res
            })
            .await;
            REINDEX_RUNNING.store(false, std::sync::atomic::Ordering::Relaxed);
            let result = match result {
                Ok(r) => r.map_err(|e| e.to_string()),
                Err(e) => Err(format!("reindex task panicked: {e}")),
            };
            let record = ReindexRecord {
                started_at,
                finished_at: chrono::Utc::now().to_rfc3339(),
                duration_ms: started.elapsed().as_millis() as u64,
                indexed: result.as_ref().ok().copied(),
                error: result.as_ref().err().cloned(),
                by: Some(user.user_id.clone()),
            };
            *last_reindex().lock().unwrap_or_else(|p| p.into_inner()) = Some(record);
            let count = result.map_err(AppError::Internal)?;
            return Ok((
                StatusCode::OK,
                Json(serde_json::json!({ "indexed": count })),
            )
                .into_response());
        }
    }
    Ok((
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({
            "error": "text-search feature not enabled or index not available"
        })),
    )
        .into_response())
}

/// The latest full reindex this process ran, for the status endpoint.
#[cfg_attr(not(feature = "text-search"), allow(dead_code))]
#[derive(Debug, Clone, serde::Serialize)]
struct ReindexRecord {
    started_at: String,
    finished_at: String,
    duration_ms: u64,
    indexed: Option<usize>,
    error: Option<String>,
    by: Option<String>,
}

#[cfg_attr(not(feature = "text-search"), allow(dead_code))]
static REINDEX_RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg_attr(not(feature = "text-search"), allow(dead_code))]
fn last_reindex() -> &'static std::sync::Mutex<Option<ReindexRecord>> {
    static LAST: std::sync::OnceLock<std::sync::Mutex<Option<ReindexRecord>>> =
        std::sync::OnceLock::new();
    LAST.get_or_init(|| std::sync::Mutex::new(None))
}

/// GET /api/text-search/status — whether the full-text index exists, how many
/// literals it holds, whether writes are waiting to reach it, and the latest
/// reindex (its time, count, duration or error). Admin only, like reindex.
async fn text_search_status(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
) -> Result<Response, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden(
            "Admin access required for the text index status".to_string(),
        ));
    }
    let _ = &state;
    #[cfg(feature = "text-search")]
    if let Some(idx) = state.text_index.clone() {
        let st = state.clone();
        let (docs, stale, substring) = tokio::task::spawn_blocking(move || {
            (
                idx.num_docs(),
                st.text_index_stale(),
                idx.substring_pushdown_available(),
            )
        })
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
        return Ok(Json(serde_json::json!({
            "available": true,
            "documents": docs,
            "stale": stale,
            "substring_pushdown": substring,
            "reindexing": REINDEX_RUNNING.load(std::sync::atomic::Ordering::Relaxed),
            "last_reindex": last_reindex().lock().unwrap_or_else(|p| p.into_inner()).clone(),
        }))
        .into_response());
    }
    Ok(Json(serde_json::json!({
        "available": false,
        "reason": if cfg!(feature = "text-search") {
            "the full-text index is not open on this server"
        } else {
            "this server was built without the text-search feature"
        },
    }))
    .into_response())
}

// ─── ShEx validation routes ─────────────────────────────────────────────

/// ShEx validation routes (auth required).
#[cfg(feature = "shex")]
pub fn shex_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/datasets/{dataset_id}/shex/validate",
            post(shex_validate),
        )
        .route("/api/shex/validate", post(shex_validate_inline))
}

#[cfg(feature = "shex")]
#[derive(Debug, Deserialize)]
struct ShExValidateRequest {
    /// The schema: ShExC text, ShExJ text, or a ShExJ object.
    schema: serde_json::Value,
    /// `shexc`, `shexj`, or absent to detect it (JSON object → ShExJ).
    #[serde(default)]
    schema_format: Option<String>,
    /// Base IRI for relative IRIs in the schema and the shape map.
    #[serde(default)]
    base: Option<String>,
    /// Which nodes to validate against which shapes: the ShapeMap language
    /// (`"<n>@<S>, {FOCUS a ex:T}@START"`), ShapeMap JSON
    /// (`[{"node": …, "shape": …}]`), or `{shape: [nodes]}`. Absent or empty:
    /// every shape is checked on the nodes that use one of its predicates.
    #[serde(default)]
    shape_map: Option<ShExShapeMap>,
}

#[cfg(feature = "shex")]
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ShExShapeMap {
    Text(String),
    Pairs(Vec<ShExPair>),
    Legacy(std::collections::HashMap<String, Vec<String>>),
}

#[cfg(feature = "shex")]
#[derive(Debug, Deserialize)]
struct ShExPair {
    node: String,
    shape: String,
}

/// Parse, import and check the request's schema, and read its shape map.
/// Imports come only from graphs `import_scope` reads.
#[cfg(feature = "shex")]
fn shex_prepare(
    state: &AppState,
    body: &ShExValidateRequest,
    import_scope: &crate::shex::GraphScope,
) -> Result<(crate::shex::ResolvedSchema, crate::shex::ShapeMapInput), (StatusCode, String)> {
    let bad = |e: String| (StatusCode::BAD_REQUEST, e);
    let format = crate::shex::SchemaFormat::parse(body.schema_format.as_deref()).map_err(bad)?;
    let base = body.base.as_deref();
    let schema = match &body.schema {
        serde_json::Value::String(text) => crate::shex::parse_schema(text, format, base),
        v @ serde_json::Value::Object(_) => crate::shex::shexj::from_value(v, base),
        _ => Err("'schema' must be ShExC or ShExJ text, or a ShExJ object".to_string()),
    }
    .map_err(bad)?;
    let imports = crate::shex::StoreImports {
        store: &state.store,
        scope: import_scope,
    };
    let resolved = crate::shex::check::resolve(schema, base, &imports).map_err(bad)?;
    let map = match &body.shape_map {
        None => crate::shex::ShapeMapInput::Discover,
        Some(ShExShapeMap::Text(t)) if t.trim().is_empty() => crate::shex::ShapeMapInput::Discover,
        Some(ShExShapeMap::Text(t)) => crate::shex::ShapeMapInput::Text(t.clone()),
        Some(ShExShapeMap::Pairs(p)) if p.is_empty() => crate::shex::ShapeMapInput::Discover,
        Some(ShExShapeMap::Pairs(p)) => crate::shex::ShapeMapInput::Pairs(
            p.iter()
                .map(|x| (x.node.clone(), x.shape.clone()))
                .collect(),
        ),
        Some(ShExShapeMap::Legacy(m)) if m.is_empty() => crate::shex::ShapeMapInput::Discover,
        Some(ShExShapeMap::Legacy(m)) => crate::shex::ShapeMapInput::Legacy(m.clone()),
    };
    crate::shex::check_shape_map(&map, &resolved).map_err(bad)?;
    Ok((resolved, map))
}

/// What the caller may read: the `/sparql` rule ([`accessible_read_graphs`]);
/// an admin reads the whole store.
#[cfg(feature = "shex")]
fn shex_readable_scope(
    state: &AppState,
    user: &AuthenticatedUser,
) -> Result<crate::shex::GraphScope, (StatusCode, String)> {
    if user.is_admin() {
        return Ok(crate::shex::GraphScope::All);
    }
    Ok(crate::shex::GraphScope::named(
        accessible_read_graphs(state, Some(user))
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.message()))?,
    ))
}

/// POST /api/datasets/:dataset_id/shex/validate — validate dataset using ShEx
///
/// Reads the dataset's own graphs that the caller may read (the `/sparql`
/// rule, [`accessible_read_graphs`]; admins read them all) and nothing else:
/// a report names its focus nodes, and a verdict answers a question about the
/// data. Stored SHACL report graphs are no part of the data. `IMPORT`s are
/// read (as ShExR) from graphs the caller may read, never fetched.
#[cfg(feature = "shex")]
async fn shex_validate(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
    Json(body): Json<ShExValidateRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    if !state
        .auth_db
        .can_access_dataset(Some(&current_user.user_id), &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Access denied".to_string()));
    }

    let readable = shex_readable_scope(&state, &current_user)?;
    let (schema, map) = shex_prepare(&state, &body, &readable)?;
    let graphs: Vec<String> = state
        .auth_db
        .list_dataset_graphs(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .into_iter()
        .filter(|g| !g.starts_with("urn:system:reports:"))
        .filter(|g| !crate::provenance::is_any_statement_provenance_graph(g))
        .filter(|g| readable.includes(g))
        .collect();
    let scope = crate::shex::GraphScope::named(graphs);
    let report = shex_run(&state, scope, schema, map).await?;
    Ok(Json(report))
}

/// Validate off the async runtime, on a thread with the stack the engine's
/// recursion needs. A validation that goes deeper than the engine allows is
/// a 422, not a verdict.
#[cfg(feature = "shex")]
async fn shex_run(
    state: &AppState,
    scope: crate::shex::GraphScope,
    schema: crate::shex::ResolvedSchema,
    map: crate::shex::ShapeMapInput,
) -> Result<crate::shex::ShExReport, (StatusCode, String)> {
    let store = state.store.clone();
    tokio::task::spawn_blocking(move || {
        crate::shex::validate_on_large_stack(|| {
            crate::shex::validate_in(&store, &scope, &schema, &map)
        })
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| (StatusCode::UNPROCESSABLE_ENTITY, e))
}

/// POST /api/shex/validate — validate inline (no dataset context)
///
/// Reads what `/sparql` would let the caller read ([`accessible_read_graphs`]);
/// an admin reads the whole store. `IMPORT`s likewise.
#[cfg(feature = "shex")]
async fn shex_validate_inline(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(state): State<AppState>,
    Json(body): Json<ShExValidateRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let scope = shex_readable_scope(&state, &current_user)?;
    let (schema, map) = shex_prepare(&state, &body, &scope)?;
    let report = shex_run(&state, scope, schema, map).await?;
    Ok(Json(report))
}

// ─── SWRL rule execution routes ─────────────────────────────────────────

/// SWRL rule execution routes (auth required).
#[cfg(feature = "swrl")]
pub fn swrl_routes() -> Router<AppState> {
    Router::new().route("/api/swrl/execute", post(swrl_execute))
}

#[cfg(feature = "swrl")]
#[derive(Debug, Deserialize)]
struct SwrlExecuteRequest {
    /// The rules, in `format`.
    rules: String,
    /// `text` (default), `xml` (OWL/XML; also `owlxml`), `rdf` (the SWRL RDF
    /// syntax, serialised as `rdf_format`), `functional` (OWL 2 functional
    /// syntax), `swrlapi` (the SWRLAPI human-readable syntax) or `ruleml`
    /// (the SWRL §4 RuleML XML syntax); anything else is refused.
    #[serde(default = "default_swrl_format")]
    format: String,
    /// Serialisation of `rules` for format `rdf` (default `turtle`).
    #[serde(default)]
    rdf_format: Option<String>,
    /// Base IRI for relative IRIs in format `rdf`.
    #[serde(default)]
    base_iri: Option<String>,
    /// Prefixes for format `swrlapi` (`""` is the default prefix), ahead of
    /// the server's prefix registry.
    #[serde(default)]
    prefixes: std::collections::HashMap<String, String>,
    /// Maximum fixed-point iterations (default: 100)
    #[serde(default = "default_max_iterations")]
    max_iterations: usize,
    /// Target named graph for inferred triples. Default: the dataset's
    /// inference graph with a `dataset`, else the default graph.
    target_graph: Option<String>,
    /// Run over this dataset's reasoning sources (its conformance layer, as
    /// far as the caller may read it), like `/api/reasoning/materialize`.
    #[serde(default)]
    dataset: Option<String>,
    /// Graphs rule bodies read (each read-checked), on top of the dataset's.
    /// Neither given: the unnamed default graph.
    #[serde(default)]
    source_graphs: Option<Vec<String>>,
    /// Run the rules jointly with this entailment regime (`rdfs`, `owl2-rl`,
    /// `owl2-el`, `owl2-ql`, `owl2-dl`) to one fixed point in the target graph:
    /// the regime's consequences feed rule bodies and the other way round.
    /// Needed by class-expression atoms, whose membership the regime
    /// materialises. Needs a scope (`dataset` or `source_graphs`) and a target.
    #[serde(default)]
    regime: Option<String>,
    /// What `owl:sameAs` may do without `dataset` (see `MaterializeRequest`).
    #[serde(default)]
    identity: Option<String>,
}

#[cfg(feature = "swrl")]
fn default_swrl_format() -> String {
    "text".to_string()
}

#[cfg(feature = "swrl")]
fn default_max_iterations() -> usize {
    100
}

/// An [`AppError`] as the `(status, message)` pair the SWRL handler returns.
#[cfg(feature = "swrl")]
fn swrl_err(e: AppError) -> (StatusCode, String) {
    let message = e.message();
    (e.into_response().status(), message)
}

/// POST /api/swrl/execute — parse and execute SWRL rules
#[cfg(feature = "swrl")]
async fn swrl_execute(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Json(body): Json<SwrlExecuteRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    // The target goes into the generated update as `GRAPH <…>`, so it must be
    // an IRI before it is used for anything.
    if let Some(g) = body.target_graph.as_deref() {
        crate::swrl::engine::validate_target_graph(g).map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    }

    // What rule bodies read: a dataset's reasoning sources and explicit
    // graphs, each as far as the caller may read them (the checks of
    // `/api/reasoning/materialize`), or the default graph.
    let (sources, identity) = resolve_reasoning_scope(
        &state,
        &user,
        body.dataset.as_deref(),
        body.source_graphs.as_deref(),
        body.identity.as_deref(),
    )
    .map_err(swrl_err)?;

    // Rule execution INSERTs derived triples into the target — previously
    // with no authorization at all (the handler took no `AuthenticatedUser`), so
    // any caller could materialise arbitrary triples into any graph, including
    // the shared `urn:entailment:*` graphs and other tenants'. An explicit
    // target needs write access, as for `/api/reasoning/materialize`; a `None`
    // target means the default graph, which carries the write-scope check but
    // no per-graph ACL. With a dataset and no target, the derived triples go
    // to the dataset's inference graph, which its writers may fill.
    let target: Option<String> = match (body.target_graph.clone(), body.dataset.as_deref()) {
        (Some(t), _) => {
            require_graph_write(&state, Some(&user), Some(&t)).map_err(swrl_err)?;
            Some(t)
        }
        (None, Some(ds_id)) => {
            let ds = state
                .auth_db
                .get_dataset(ds_id)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
                .ok_or_else(|| {
                    (
                        StatusCode::NOT_FOUND,
                        format!("Dataset '{ds_id}' not found"),
                    )
                })?;
            let can_write = user.is_admin()
                || state
                    .auth_db
                    .can_write_dataset(&user.user_id, &ds)
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            if !can_write {
                return Err((
                    StatusCode::FORBIDDEN,
                    format!(
                        "writing dataset '{ds_id}''s inference graph needs write access to \
                         the dataset; pass a target_graph you may write instead"
                    ),
                ));
            }
            Some(crate::entailment::inference_graph(&state.auth_db, ds_id))
        }
        (None, None) => {
            require_graph_write(&state, Some(&user), None).map_err(swrl_err)?;
            None
        }
    };

    let registry = state.prefix_registry.clone();
    let options = crate::swrl::ParseOptions {
        rdf_format: body.rdf_format.as_deref(),
        base_iri: body.base_iri.as_deref(),
        prefixes: body.prefixes.clone(),
        prefix_fallback: Some(std::sync::Arc::new(move |p: &str| {
            registry.lookup_local(p).map(|r| r.namespace)
        })),
    };
    let rules = crate::swrl::parse_rules(body.format.as_str(), &body.rules, &options)
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;

    if rules.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "No valid rules found".to_string()));
    }
    let rules_count = rules.len();

    // A joint run with a regime needs named graphs to read and a graph to
    // write: the regime reads the scope plus its own target.
    if let Some(regime) = body.regime.as_deref() {
        if !["rdfs", "owl2-rl", "owl2-el", "owl2-ql", "owl2-dl"].contains(&regime) {
            return Err((
                StatusCode::BAD_REQUEST,
                format!(
                    "Unknown regime '{regime}': use rdfs, owl2-rl, owl2-el, owl2-ql or owl2-dl"
                ),
            ));
        }
        if sources.is_none() || target.is_none() {
            return Err((
                StatusCode::BAD_REQUEST,
                "a run with a regime needs a dataset or source_graphs to read and a target \
                 graph to write (target_graph, or the dataset's inference graph)"
                    .to_string(),
            ));
        }
    }

    // Every rule is translated before any runs; a rule that cannot run as
    // written (unsafe, a head built-in, a built-in pattern with infinitely
    // many solutions, a class expression without a regime) refuses the
    // request and nothing is written.
    let compiled = crate::swrl::compile_rules_for_regime(
        &rules,
        target.as_deref(),
        sources.as_deref(),
        body.regime.as_deref(),
    )
    .map_err(|e| (StatusCode::BAD_REQUEST, e))?;

    // Rule execution is a store-wide fixed point: bounded like the other
    // expensive operations, run off the async runtime, and stopped by the
    // write timeout. The permit moves into the blocking task, so a run that
    // outlives the HTTP timeout still counts against the bound until it stops
    // at its next deadline check.
    let permit = state
        .expensive_semaphore
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "Server overloaded".to_string(),
            )
        })?;
    let max_iter = body.max_iterations.min(1000);
    let limit = std::time::Duration::from_secs(state.write_timeout_secs);
    let deadline = std::time::Instant::now() + limit;
    let run_state = state.clone();
    let regime = body.regime.clone();
    let (run_sources, run_target) = (sources.clone(), target.clone());
    let task = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
        let _permit = permit;
        let Some(regime) = regime else {
            let result = crate::swrl::execute_compiled(
                &run_state.store,
                &compiled,
                max_iter,
                Some(deadline),
            )?;
            return serde_json::to_value(&result).map_err(|e| e.to_string());
        };
        let (scope, target) = (
            run_sources.expect("checked above"),
            run_target.expect("checked above"),
        );
        let run = crate::entailment::run_rules_jointly(
            &run_state,
            &compiled,
            &scope,
            &target,
            Some((regime.as_str(), identity, RegimeOptions::default())),
            true,
            max_iter,
            deadline,
        );
        let mut v = match &run.last {
            Some(last) => serde_json::to_value(last).map_err(|e| e.to_string())?,
            None => serde_json::json!({ "rules_count": rules_count, "rule_results": [] }),
        };
        if let Some(obj) = v.as_object_mut() {
            obj.insert(
                "triples_inferred".into(),
                serde_json::json!(run.rules_triples),
            );
            obj.insert("converged".into(), serde_json::json!(run.converged));
            obj.insert("regime".into(), serde_json::json!(regime));
            obj.insert("rounds".into(), serde_json::json!(run.rounds));
            obj.insert(
                "regime_triples".into(),
                serde_json::json!(run.regime_triples),
            );
            obj.insert("error".into(), serde_json::json!(run.error));
        }
        Ok(v)
    });
    // The engine stops itself at the deadline between rules and reports
    // `stop_reason: "timeout"`; this outer limit only fires when a single
    // rule's update runs far past it.
    let result = tokio::time::timeout(limit + std::time::Duration::from_secs(10), task)
        .await
        .map_err(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                format!(
                    "SWRL execution timed out after {}s; triples derived so far stay written",
                    state.write_timeout_secs
                ),
            )
        })?
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("SWRL execution task failed: {e}"),
            )
        })?
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let mut report = result;
    if let Some(obj) = report.as_object_mut() {
        obj.insert("target_graph".into(), serde_json::json!(target));
        // The graphs rule bodies read (null: the unnamed default graph).
        obj.insert("sources".into(), serde_json::json!(sources));
    }
    Ok(Json(report))
}

// ─── SHACL detect-shapes ─────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct DetectShapesParams {
    pub graph: String,
}

/// GET /api/shacl/detect-shapes?graph=<iri>
///
/// Checks whether the named graph identified by `graph` contains any SHACL
/// NodeShape or PropertyShape declarations.  Also returns the count of shapes
/// found and the accessible datasets as link candidates, each flagged with
/// `has_shapes` when the dataset already resolves a shapes graph.
pub async fn detect_shapes(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(state): State<AppState>,
    Query(params): Query<DetectShapesParams>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let graph_iri = &params.graph;

    // The graph IRI comes from the caller, so its shape count is only theirs to
    // learn if the same visibility rules that gate /store and /sparql say they
    // may read it — otherwise any signed-in principal could probe the shape
    // count of another tenant's private shapes graph or a `urn:system:*` graph.
    // Same gate and answer as `shaclc_serialize`. Admins bypass, because
    // `check_graph_read_access` denies `urn:system:*` and unregistered graphs
    // even to them, and an admin's own imports land in unregistered graphs
    // (which is exactly what `DataImport.svelte` probes right after writing).
    if !current_user.is_admin()
        && !check_graph_read_access(&state, Some(&current_user), graph_iri)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((
            StatusCode::FORBIDDEN,
            "No read access to that graph".to_string(),
        ));
    }

    // Count SHACL shapes in the graph. Direct index scans, not SPARQL: this
    // probe runs right after an import (per uploaded graph), exactly when the
    // in-memory query accelerator is stale — a SPARQL aggregate here used to
    // queue behind its full rebuild.
    const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
    let shape_count: usize = state
        .store
        .count_pattern_in_graph(graph_iri, RDF_TYPE, "http://www.w3.org/ns/shacl#NodeShape")
        .unwrap_or(0)
        + state
            .store
            .count_pattern_in_graph(
                graph_iri,
                RDF_TYPE,
                "http://www.w3.org/ns/shacl#PropertyShape",
            )
            .unwrap_or(0);

    let shapes_detected = shape_count > 0;

    // Return every dataset accessible to this user as a link candidate. Datasets
    // that already resolve shapes (configured, bound, or via a shapes-role
    // graph) are included too — flagged with `has_shapes` so the caller can
    // render them differently instead of hiding them.
    let accessible_datasets = state
        .auth_db
        .list_accessible_datasets(Some(&current_user.user_id))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let suggested: Vec<serde_json::Value> = accessible_datasets
        .into_iter()
        .map(|d| {
            let has_shapes = !dataset_shapes_sources(&state, &d).is_empty();
            serde_json::json!({ "id": d.id, "name": d.name, "has_shapes": has_shapes })
        })
        .collect();

    Ok(Json(serde_json::json!({
        "shapes_detected": shapes_detected,
        "shape_count": shape_count,
        "suggested_datasets": suggested,
    })))
}

/// GET /api/shacl/dataset-shape-graphs
///
/// Returns the shapes graphs of every dataset accessible to the current user —
/// the configured `shapes_graph_iri`, SHACL Studio bindings, and shapes-role
/// dataset graphs (one entry per dataset × graph, deduped). This powers the
/// shape-graph selector in the Validation page so users only see shapes for
/// data they can access. A graph some dataset holds as private is listed
/// only to who may read it, by the rule a `/sparql` query is scoped to
/// (admins read every graph), whichever dataset links or binds it.
pub async fn list_accessible_shape_graphs(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let datasets = state
        .auth_db
        .list_accessible_datasets(Some(&current_user.user_id))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let withheld = crate::auth::acl::withheld_private_graphs(&state.auth_db, Some(&current_user))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut shape_graphs: Vec<serde_json::Value> = Vec::new();
    for d in datasets {
        let sources = dataset_shapes_sources(&state, &d);
        let mut iris: Vec<String> = Vec::new();
        if let Some(iri) = sources.configured.clone() {
            iris.push(iri);
        }
        for iri in sources.bound.iter().chain(sources.role_graphs.iter()) {
            if !iris.contains(iri) {
                iris.push(iri.clone());
            }
        }
        for iri in iris {
            if withheld.contains(&iri) {
                continue;
            }
            let source = if sources.configured.as_deref() == Some(iri.as_str()) {
                "configured"
            } else if sources.bound.contains(&iri) {
                "binding"
            } else {
                "graph_role"
            };
            shape_graphs.push(serde_json::json!({
                "dataset_id": d.id,
                "dataset_name": d.name,
                "shapes_graph_iri": iri,
                "source": source,
            }));
        }
    }

    Ok(Json(serde_json::json!({ "shape_graphs": shape_graphs })))
}

// ─── Viewer feed (geometry + 3D-file references per element) ────────────────────

#[derive(Deserialize)]
pub struct ViewerFeedQuery {
    /// Optional root object IRI: restrict the feed to this object and its
    /// directly contained elements.
    pub root: Option<String>,
    /// `located=true` returns only coordinate-bearing elements (+ their model
    /// refs) — the subset the 2D map renders. Lets the client paint the map fast
    /// while the full feed (the structure tree) loads behind it. Taken as a
    /// string (not a bool) so a stray value never 400s the whole feed request.
    #[serde(default)]
    pub located: Option<String>,
    /// Reader's UI language (`nl`, `en-GB`, …). Picks which `rdfs:label` an
    /// element gets when it carries several languages; omitted = English first.
    #[serde(default)]
    pub lang: Option<String>,
}

use crate::geo::viewer_feed::is_tiles3d_graph;

/// GET /api/datasets/:dataset_id/viewer-feed — per-element geometry (reprojected
/// to EPSG:4326/3857) plus FOG 3D-file references (glTF/IFC/…), resolved from the
/// BOT/OMG/FOG/GeoSPARQL layering. Feeds the map and 3D viewers; element detail
/// is fetched separately on selection. Anonymous access works for public datasets.
pub async fn viewer_feed(
    user: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
    Query(q): Query<ViewerFeedQuery>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;
    let user_id = user.as_ref().map(|u| u.user_id.as_str());
    if !state
        .auth_db
        .can_access_dataset(user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Access denied".to_string()));
    }
    if let Some(root) = q.root.as_deref() {
        validate_iri(root)
            .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid root IRI".to_string()))?;
    }
    // Exclude the verbose ifcOWL lift graph (`…/ifcowl`): it is the full 1:1 IFC
    // schema (millions of triples) and carries none of the BOT/OMG/FOG/GeoSPARQL
    // the feed resolves, but its unbounded predicate scan dominates the query
    // time. The BOT topology + geometry live in the sibling building graph.
    // Also exclude `tiles3d-*` graphs: those hold CityJSON lifted to volumetric
    // WKT-Z purely to feed the 3D-Tiles pipeline — the 2D map already renders the
    // same blocks from their client-side CityJSON file-links, so surfacing the
    // lifted footprints here would double them up and swamp the element list.
    let data_graphs: Vec<String> = state
        .auth_db
        .list_readable_dataset_graphs(user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .into_iter()
        .filter(|g| !g.ends_with("/ifcowl") && !is_tiles3d_graph(g))
        .collect();
    // Tolerant truthy parse so a stray ?located value can't 400 the feed.
    let located = matches!(
        q.located.as_deref().map(str::trim),
        Some("true" | "1" | "yes" | "on")
    );
    // The feed walks every element of the dataset: CPU- and store-bound work
    // that belongs on the blocking pool, not on an async worker.
    let (store, base_url) = (state.store.clone(), state.base_url.clone());
    let elements = tokio::task::spawn_blocking(move || {
        let mut elements = crate::geo::viewer_feed::build_viewer_feed_opts(
            &store,
            &data_graphs,
            q.root.as_deref(),
            located,
            q.lang.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        );
        // Hand the browser origin-relative URLs for models this deployment serves
        // itself, so they resolve against the host the user actually opened — a
        // LAN IP, a reverse-proxy hostname — and not the origin baked in at seed
        // time (which is `localhost` on a default install, and therefore dead for
        // every device except this one).
        crate::geo::viewer_feed::relativise_self_urls(&mut elements, &base_url);
        // Administrative place path (country → region → city) for the viewer's
        // "Group by location" lens, inferred from the RDF only.
        crate::geo::viewer_feed::resolve_places(&store, &data_graphs, &mut elements, &base_url);
        elements
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({
        "dataset_id": dataset_id,
        "count": elements.len(),
        "elements": elements,
    })))
}

/// GET /api/datasets/:dataset_id/geo-stats — cheap geo capability summary that
/// gates the UI: whether the dataset has mappable coordinates (2D map), loadable
/// 3D models and/or volumetric geometry (3D viewer). Anonymous access works for
/// public datasets, mirroring the viewer feed.
pub async fn geo_stats(
    user: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;
    let user_id = user.as_ref().map(|u| u.user_id.as_str());
    if !state
        .auth_db
        .can_access_dataset(user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Access denied".to_string()));
    }
    // Skip the verbose ifcOWL lift graph (see viewer_feed) — it has no geometry
    // and only slows the capability probe — and the `tiles3d-*` lift graphs, whose
    // geometry the map view does not render (see viewer_feed).
    let data_graphs: Vec<String> = state
        .auth_db
        .list_readable_dataset_graphs(user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .into_iter()
        .filter(|g| !g.ends_with("/ifcowl") && !is_tiles3d_graph(g))
        .collect();
    Ok(Json(geo_stats_blocking(&state, data_graphs).await?))
}

/// `dataset_geo_stats` (four store probes) on the blocking pool.
async fn geo_stats_blocking(
    state: &AppState,
    data_graphs: Vec<String>,
) -> Result<crate::geo::viewer_feed::GeoStats, (StatusCode, String)> {
    let store = state.store.clone();
    tokio::task::spawn_blocking(move || {
        crate::geo::viewer_feed::dataset_geo_stats(&store, &data_graphs)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

#[derive(Deserialize)]
pub struct GeoStatsBatchQuery {
    /// Comma-separated dataset ids to OR-aggregate the geo capability over.
    pub datasets: Option<String>,
}

/// GET /api/geo-stats?datasets=a,b,c — geo capability summary OR-aggregated across
/// a whole browse scope in ONE request. The triple browser gates its Map / 3D
/// affordances on "does ANY dataset in scope carry geometry", which previously
/// meant one `/geo-stats` request (4 SPARQL each) per dataset. This collapses that
/// fan-out: the accessible datasets' graphs are unioned and probed once, so a
/// geometry-free scope costs a single ASK regardless of how many datasets it spans.
/// Inaccessible / unknown ids are silently skipped (mirrors per-dataset 403 → no map).
pub async fn geo_stats_batch(
    user: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Query(q): Query<GeoStatsBatchQuery>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    // Bound the request: a scope of more than a few hundred datasets is never a
    // real UI gate, and an unbounded id list is a cheap way to fan out work.
    const MAX_DATASETS: usize = 512;
    let user_id = user.as_ref().map(|u| u.user_id.as_str());

    let ids: Vec<&str> = q
        .datasets
        .as_deref()
        .unwrap_or("")
        .split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .take(MAX_DATASETS)
        .collect();

    // Union the (ifcOWL-filtered) data graphs of every dataset the user may read.
    // Probing the union answers "does the scope have geometry" in one shot, and an
    // ASK/COUNT over the union is the exact OR-aggregate the per-dataset loop produced.
    let mut data_graphs: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for id in ids {
        if !seen.insert(id.to_string()) {
            continue;
        }
        let dataset = match state
            .auth_db
            .get_dataset(id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        {
            Some(d) => d,
            None => continue,
        };
        if !state
            .auth_db
            .can_access_dataset(user_id, &dataset)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        {
            continue;
        }
        for g in state
            .auth_db
            .list_readable_dataset_graphs(user_id, &dataset)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .into_iter()
            .filter(|g| !g.ends_with("/ifcowl") && !is_tiles3d_graph(g))
        {
            data_graphs.push(g);
        }
    }

    // No accessible/known datasets in scope: report empty stats. (An empty graph
    // list would otherwise make `dataset_geo_stats` probe the default graph.)
    if data_graphs.is_empty() {
        return Ok(Json(crate::geo::viewer_feed::GeoStats::default()));
    }

    Ok(Json(geo_stats_blocking(&state, data_graphs).await?))
}

#[cfg(test)]
mod asset_etag_tests {
    use super::asset_etag;
    use crate::auth::models::Asset;

    fn asset(id: &str, key: &str, size: i64, created: &str) -> Asset {
        Asset {
            id: id.to_string(),
            dataset_id: "ds".to_string(),
            filename: "f.ifc".to_string(),
            content_type: "application/x-step".to_string(),
            s3_key: key.to_string(),
            size_bytes: size,
            uploaded_by: "u".to_string(),
            created_at: created.to_string(),
            updated_at: None,
            title: None,
            description: None,
            public: true,
            folder: String::new(),
        }
    }

    // The validator is the browser's cache key for immutable asset bytes — it must
    // be stable across requests and be a well-formed strong ETag (quoted, no
    // whitespace), or the 50 MB IFC gets re-downloaded on every viewer open.
    #[test]
    fn etag_is_deterministic_and_quoted() {
        let a = asset("a1", "datasets/ds/a1/f.ifc", 1234, "2026-01-01T00:00:00Z");
        let e1 = asset_etag(&a);
        let e2 = asset_etag(&a);
        assert_eq!(e1, e2);
        assert!(e1.starts_with('"') && e1.ends_with('"'), "quoted: {e1}");
        assert!(!e1.trim_matches('"').contains(' '), "no spaces: {e1}");
    }

    // Different assets (id/key/size/created) must never collide on the validator —
    // a collision would serve one asset's cached bytes for another.
    #[test]
    fn etag_differs_per_asset() {
        let a = asset("a1", "datasets/ds/a1/f.ifc", 1234, "2026-01-01T00:00:00Z");
        let b = asset("a2", "datasets/ds/a2/f.ifc", 1234, "2026-01-01T00:00:00Z");
        let c = asset("a1", "datasets/ds/a1/f.ifc", 999, "2026-01-01T00:00:00Z");
        assert_ne!(asset_etag(&a), asset_etag(&b));
        assert_ne!(asset_etag(&a), asset_etag(&c));
    }
}

#[cfg(test)]
mod reasoning_permit_tests {
    use super::run_reasoning_work;
    use crate::auth::middleware::AuthenticatedUser;
    use crate::server::AppState;
    use crate::store::TripleStore;
    use std::sync::mpsc;
    use std::time::Duration;

    fn user() -> AuthenticatedUser {
        AuthenticatedUser {
            user_id: "u".to_string(),
            role: crate::auth::models::SystemRole::User,
            can_publish: false,
            write_access: true,
            can_mint_api_tokens: false,
            scopes: Vec::new(),
        }
    }

    // A client that disconnects drops the handler future, but blocking work
    // cannot be cancelled: the reasoning (and its sidecar call) runs on. Its
    // expensive-operations slot must stay taken until the work ends, or the
    // server admits more concurrent reasoning than its capacity allows.
    #[tokio::test]
    async fn disconnected_request_holds_its_slot_until_the_work_ends() {
        let mut state = AppState::test_default_with_store(TripleStore::in_memory().unwrap());
        state.expensive_semaphore = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
        let sem = state.expensive_semaphore.clone();
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel::<()>();

        let request = tokio::spawn({
            let state = state.clone();
            async move {
                run_reasoning_work(&state, &user(), "check", None, false, move || {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    done_tx.send(()).unwrap();
                    Ok(serde_json::json!({}))
                })
                .await
            }
        });
        tokio::task::spawn_blocking(move || started_rx.recv().unwrap())
            .await
            .unwrap();

        // The client goes away while the work is running.
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        assert_eq!(
            sem.available_permits(),
            0,
            "slot freed while work still runs"
        );

        release_tx.send(()).unwrap();
        tokio::task::spawn_blocking(move || done_rx.recv().unwrap())
            .await
            .unwrap();
        let reacquired = tokio::time::timeout(Duration::from_secs(5), sem.acquire()).await;
        assert!(reacquired.is_ok(), "slot not returned once the work ended");
    }
}

#[cfg(test)]
mod write_timeout_tests {
    use super::run_store_write;
    use crate::server::error::AppError;
    use crate::server::AppState;
    use crate::store::TripleStore;

    fn state_with_write_timeout(secs: u64) -> AppState {
        let mut state = AppState::test_default_with_store(TripleStore::in_memory().unwrap());
        state.write_timeout_secs = secs;
        state
    }

    // A write that outlives `write_timeout_secs` must be aborted and surfaced as a
    // retryable 503, not left to pin the connection. The blocking closure keeps
    // running in the background (blocking tasks can't be cancelled), but the caller
    // is freed the moment the timeout elapses — which is the whole point.
    #[tokio::test]
    async fn stuck_write_times_out_as_service_unavailable() {
        let state = state_with_write_timeout(1);
        let result: Result<(), AppError> = run_store_write(&state, "slow write", || {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            Ok(())
        })
        .await;
        match result {
            Err(AppError::ServiceUnavailable(msg)) => {
                assert!(
                    msg.contains("slow write"),
                    "message should name the op: {msg}"
                );
            }
            other => panic!("expected ServiceUnavailable, got {other:?}"),
        }
    }

    // The happy path returns the closure's value unchanged.
    #[tokio::test]
    async fn fast_write_returns_value() {
        let state = state_with_write_timeout(30);
        let result: Result<u32, AppError> = run_store_write(&state, "quick write", || Ok(42)).await;
        assert_eq!(result.unwrap(), 42);
    }
}
