#[cfg(test)]
mod account_lifecycle_tests;
#[cfg(test)]
mod accounts_introspection_tests;
pub mod client_ip;
pub mod content_negotiation;
pub mod error;
#[cfg(test)]
mod guest_registration_tests;
mod linked_data;
pub mod llm_guard;
pub mod llm_history;
pub mod llm_sparql;
#[cfg(test)]
mod oidc_provider_tests;
pub mod openapi;
#[cfg(test)]
mod passkey_tests;
/// Background reasoning jobs (`?async=true`).
pub mod reasoning_jobs;
pub mod resource_context;
#[cfg(test)]
mod role_visibility_tests;
pub mod routes;
#[cfg(test)]
mod security_regression_tests;
#[cfg(test)]
mod security_tests;
pub(crate) mod write_effects;

#[cfg(feature = "text-search")]
use crate::text_search::TextIndex;
// AtomicBool/Ordering back BOTH the text-search dirty flag (feature-gated) and
// the always-present vocab-registry dirty flag — the import must be unconditional
// or a default-features build fails to name the `vocab_registry_dirty` field type.
use std::sync::atomic::{AtomicBool, Ordering};

use crate::auth::acl_handlers;
use crate::auth::db::AuthDb;
use crate::auth::handlers;
use crate::auth::jwt::JwtConfig;
use crate::auth::middleware::{endpoint_acl_guard, optional_auth, require_admin, require_auth};
use crate::auth::oauth::OAuthSessions;
use crate::auth::oauth_handlers;
use crate::catalog::routes::catalog_routes;
use crate::data_models::routes::{data_model_auth_routes, data_model_public_routes};
use crate::dataset_versions::routes::{dataset_version_auth_routes, dataset_version_public_routes};
use crate::prefixes::PrefixRegistry;
use crate::saved_queries::routes::{saved_query_auth_routes, saved_query_public_routes};
use crate::storage::ObjectStore;
use crate::store::TripleStore;
use axum::extract::DefaultBodyLimit;
use axum::http::{HeaderName, HeaderValue, Method, Request, StatusCode};
use axum::middleware;
use axum::routing::{delete, get, post, put};
use axum::Router;
use ipnet::IpNet;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use tower_governor::governor::GovernorConfigBuilder;
use tower_governor::key_extractor::KeyExtractor;
use tower_governor::{GovernorError, GovernorLayer};
use tower_http::compression::CompressionLayer;
use tower_http::cors::{AllowHeaders, AllowOrigin, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::trace::TraceLayer;
use tracing::info;

/// Rate-limiter key: the client IP from [`client_ip::resolve`].
///
/// H-2: XFF/X-Real-IP headers are only trusted when the TCP peer IP falls within one of the
/// configured trusted proxies. This prevents attackers from spoofing their IP by injecting
/// an arbitrary X-Forwarded-For header.
#[derive(Clone)]
struct SmartIpExtractor {
    trusted: client_ip::TrustedProxies,
}

impl KeyExtractor for SmartIpExtractor {
    type Key = IpAddr;

    fn extract<B>(&self, req: &Request<B>) -> Result<IpAddr, GovernorError> {
        let peer = client_ip::peer_ip(req.extensions());
        if let Some(ip) = client_ip::resolve(req.headers(), peer, &self.trusted) {
            return Ok(ip);
        }
        // Fallback: bucket all unidentifiable clients together rather than hard-erroring.
        Ok(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED))
    }
}

/// The rate limiter's error response. We shape the 429 ourselves: tower_governor's
/// default only sets its own `x-ratelimit-after` header, so standards-compliant
/// clients (and our frontend's fetchRetry429) never saw a `Retry-After` to honor
/// and surfaced "Too Many Requests! Wait for 1s" as an error.
fn rate_limit_response(err: GovernorError) -> axum::response::Response {
    match err {
        GovernorError::TooManyRequests { wait_time, headers } => {
            let mut resp = axum::response::Response::new(axum::body::Body::from(format!(
                "Rate limit reached — retry in {wait_time}s."
            )));
            *resp.status_mut() = StatusCode::TOO_MANY_REQUESTS;
            if let Some(h) = headers {
                *resp.headers_mut() = h;
            }
            let secs = HeaderValue::from_str(&wait_time.to_string())
                .unwrap_or(HeaderValue::from_static("1"));
            resp.headers_mut()
                .insert(axum::http::header::RETRY_AFTER, secs);
            resp
        }
        GovernorError::UnableToExtractKey => {
            let mut resp = axum::response::Response::new(axum::body::Body::from(
                "Unable to extract rate-limit key".to_string(),
            ));
            *resp.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
            resp
        }
        GovernorError::Other { code, msg, headers } => {
            let mut resp = axum::response::Response::new(axum::body::Body::from(
                msg.unwrap_or_else(|| "rate limiter error".to_string()),
            ));
            *resp.status_mut() = code;
            if let Some(h) = headers {
                *resp.headers_mut() = h;
            }
            resp
        }
    }
}

/// Build a CORS layer from a comma-separated list of allowed origins.
///
/// Three modes, selected by the `OTS_CORS_ORIGINS` value:
/// * empty — same-origin only (no `Access-Control-Allow-Origin` is emitted).
/// * an explicit comma-separated list — only those origins are reflected, with
///   credentials. The tightest option; prefer it in production.
/// * `*` — reflect ANY origin (and the requested headers) with credentials, by mirroring
///   the request's `Origin` rather than the literal `*`, which the Fetch spec forbids
///   alongside credentials. This lets a browser client served from any origin
///   connect to this store.
///
/// Why mirroring any origin *with credentials* is safe here — and what it depends on:
/// this server authenticates a request from EITHER an `Authorization: Bearer <token>`
/// header OR an `access_token` cookie (`auth::middleware::extract_token`), so the cookie
/// **is** a real ambient credential. What keeps mirror mode safe is that both session
/// cookies (`access_token`, `refresh_token`) are `SameSite=Strict`, so the browser
/// withholds them on every cross-site request — even a credentialed `fetch` to a
/// mirrored origin. (Two short-lived sign-in nonces are not `Strict`: `oauth_state`
/// (`SameSite=Lax`, path `/api/auth/oauth`) and `saml_state` (`SameSite=None; Secure`
/// over HTTPS, because the IdP returns to the ACS with a cross-site POST; path
/// `/api/auth/saml`). Each only binds a pending sign-in to the browser that started it,
/// is consumed once, and confers no access; there is no HTTP Basic auth.) A hostile origin therefore cannot make the browser attach a usable
/// credential, and cannot forge the bearer header — so it gains nothing it could not
/// already reach unauthenticated. **Load-bearing invariant:** if any auth cookie is ever
/// downgraded to `SameSite=Lax`/`None`, mirror mode becomes a credentialed-CORS / CSRF
/// hole. The `auth_session_cookies_are_samesite_strict` regression test pins this.
fn build_cors_layer(cors_origins: &str) -> CorsLayer {
    let origins: Vec<&str> = cors_origins
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();

    let layer = CorsLayer::new()
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::PATCH,
            Method::OPTIONS,
        ])
        .allow_headers([
            axum::http::header::AUTHORIZATION,
            axum::http::header::CONTENT_TYPE,
            axum::http::header::ACCEPT,
            axum::http::header::IF_MATCH,
        ])
        // Expose the revision token so the browser can read it for optimistic
        // concurrency (If-Match) on draft edits across origins, and the Bearer
        // challenge so a page on another origin can tell a rejected token
        // (renew it) from a refusal a fresh token would not change.
        .expose_headers([
            axum::http::header::ETAG,
            axum::http::header::WWW_AUTHENTICATE,
        ]);

    // `*` ⇒ permissive mirror mode. The literal `*` cannot be paired with
    // `Access-Control-Allow-Credentials: true` (the Fetch spec rejects it), so mirror
    // the caller's `Origin` instead — a concrete value that *is* legal with credentials.
    // Also mirror the requested headers: in "any origin" mode we don't control the client,
    // so a fixed allow-list would silently break a preflight the moment a client sends a
    // header it doesn't enumerate. tower-http adds `Vary: Origin` automatically. See the
    // safety rationale on this fn's doc comment.
    if origins.contains(&"*") {
        tracing::warn!(
            "OTS_CORS_ORIGINS contains '*': reflecting ANY request origin with credentials \
             (mirror mode). Safe only while both session cookies stay SameSite=Strict (the \
             browser then withholds them cross-site, leaving the unforgeable Authorization \
             bearer token as the only cross-origin credential). For a tighter posture in \
             production, list explicit origins instead."
        );
        return layer
            .allow_credentials(true)
            .allow_origin(AllowOrigin::mirror_request())
            .allow_headers(AllowHeaders::mirror_request());
    }

    if origins.is_empty() {
        // No extra origins — same-origin only. No `Access-Control-Allow-Origin` is
        // emitted, so `allow_credentials` is intentionally left off here.
        layer
    } else {
        let allowed: Vec<HeaderValue> = origins
            .iter()
            .filter_map(|o| HeaderValue::from_str(o).ok())
            .collect();
        if allowed.is_empty() {
            tracing::error!(
                "OTS_CORS_ORIGINS set but no valid origins parsed; allowing same-origin only."
            );
            return layer;
        }
        // Credentials are only meaningful (and only safe) with an explicit,
        // operator-configured origin allow-list.
        layer.allow_credentials(true).allow_origin(allowed)
    }
}

/// Max number of browse queries executing concurrently (see `AppState::browse_semaphore`).
const MAX_CONCURRENT_BROWSE_QUERIES: usize = 64;

/// Capacity for the expensive-op semaphore: half the available parallelism (min 1)
/// so heavy synchronous handlers (reasoning, SHACL validate/infer, RML execute)
/// can never occupy every Tokio worker and starve the async runtime.
pub fn expensive_op_capacity() -> usize {
    std::thread::available_parallelism()
        .map(|n| (n.get() / 2).max(1))
        .unwrap_or(2)
}

/// Shared application state, cloned cheaply via `Arc`.
#[derive(Clone)]
pub struct AppState {
    pub store: TripleStore,
    /// Prefix registry for auto-resolving undeclared SPARQL prefixes.
    pub prefix_registry: Arc<PrefixRegistry>,
    /// SQLite-backed auth/identity database.
    pub auth_db: Arc<AuthDb>,
    /// Append-only audit logger (shares the auth_db connection pool).
    pub audit: Arc<crate::auth::audit::AuditLogger>,
    /// Backup subsystem. `None` when no backup directory is configured.
    pub backup: Option<Arc<crate::backup::BackupManager>>,
    /// JWT configuration.
    pub jwt_config: Arc<JwtConfig>,
    /// S3 object storage for assets.
    pub object_store: Arc<ObjectStore>,
    /// Transactional email for account flows (verification, password reset).
    /// Falls back to a log-only backend when SMTP is not configured.
    pub mailer: Arc<crate::email::Mailer>,
    /// Base URL for minting linked data IRIs (no trailing slash).
    pub base_url: Arc<String>,
    /// In-memory PKCE session store for OAuth 2.0 / OIDC flows.
    pub oauth_sessions: OAuthSessions,
    /// In-memory WebAuthn challenge store for passkey registration/login.
    pub passkey_sessions: crate::auth::passkey::PasskeySessions,
    /// OIDC resource-server config (env-driven): JWT verification + legacy-token flag.
    pub auth_ext: Arc<crate::auth::oidc_rs::AuthExt>,
    /// This store's own OIDC-provider signing keys (Unified Accounts). None
    /// only when key load/generation failed at boot — provider endpoints then
    /// answer 503 while everything else keeps working.
    pub oidc_provider: Option<Arc<crate::auth::oidc_provider::ProviderKeys>>,
    /// M-1/W4-21: SPARQL query and update timeout in seconds.
    pub query_timeout_secs: u64,
    /// Write-path timeout in seconds for GSP PUT/POST/DELETE and data-model/dataset
    /// DELETE/PATCH. Larger than `query_timeout_secs`; bulk import is exempt.
    pub write_timeout_secs: u64,
    /// When true, auth cookies are issued with the `Secure` attribute (HTTPS only).
    /// Disabled by default so plain-HTTP local development still works.
    pub secure_cookies: bool,
    /// Whether the bundled web UI is served (`--serve-frontend` /
    /// `OTS_FRONTEND_ENABLED`, as clap parsed it). The routes that share a path with
    /// a client-side route (`/`, `/sparql`) read this rather than the
    /// environment, so the flag and the variable cannot disagree.
    pub serve_frontend: bool,
    /// Reverse proxies whose `X-Forwarded-For` is believed (`OTS_TRUSTED_PROXY_CIDRS`).
    /// [`build_router`] sets it from its `trusted_cidrs` argument, so the rate
    /// limiter, the audit log and the LLM guard all derive the client IP alike.
    pub trusted_proxies: client_ip::TrustedProxies,
    /// Bounds concurrent browse query execution so a flood of browse requests
    /// cannot monopolise the `spawn_blocking` thread pool and starve other work.
    pub browse_semaphore: Arc<tokio::sync::Semaphore>,
    /// Caps concurrent EXPENSIVE operations (reasoning, SHACL validate/infer, RML
    /// execute) so a burst cannot occupy every Tokio worker and starve the runtime.
    pub expensive_semaphore: Arc<tokio::sync::Semaphore>,
    /// Tantivy full-text search index (text-search feature).
    #[cfg(feature = "text-search")]
    pub text_index: Option<Arc<TextIndex>>,
    /// Set to `true` after any write; triggers lazy Tantivy reindex before next search.
    #[cfg(feature = "text-search")]
    pub text_dirty: Arc<AtomicBool>,
    /// Held for the duration of a Tantivy rebuild so only one runs at a time.
    #[cfg(feature = "text-search")]
    pub text_sync_lock: Arc<std::sync::Mutex<()>>,
    /// True while a background Tantivy rebuild thread is running — deduplicates
    /// [`AppState::spawn_text_index_sync`] so a burst of queries starts one
    /// thread, not one each.
    #[cfg(feature = "text-search")]
    pub text_bg_syncing: Arc<AtomicBool>,
    /// Vocabulary catalog (bundled LOV metadata + public registry overlay).
    pub vocab_catalog: Arc<crate::vocab_search::catalog::VocabCatalog>,
    /// Set after model/vocabulary registry mutations; vocab routes rebuild
    /// their registry-derived state (catalog overlay, platform prefixes,
    /// platform term index) before serving.
    pub vocab_registry_dirty: Arc<AtomicBool>,
    /// Location of the LOV corpus file once found/downloaded (offline install
    /// + term indexing source).
    pub vocab_corpus: Arc<std::sync::RwLock<Option<std::path::PathBuf>>>,
    /// Vocabulary term search engine (vocab-search feature).
    #[cfg(feature = "vocab-search")]
    pub vocab_engine: Option<Arc<crate::vocab_search::index::VocabSearchEngine>>,
    /// The OWL 2 DL backend configuration (`OTS_DL_BACKEND`, …).
    pub dl: Arc<crate::reasoning::dl_config::DlConfig>,
    /// Every setting, validated at startup ([`crate::config`]). The server's
    /// is the snapshot `main` installed; a test state's is the live view.
    pub config: Arc<crate::config::Config>,
}

/// Construct a minimal `AppState` for tests (unit and integration).
/// Available when the `test-utils` feature is enabled, or during `cargo test`.
#[cfg(any(test, feature = "test-utils"))]
impl AppState {
    pub fn test_default_with_store(store: TripleStore) -> Self {
        use crate::auth::db::AuthDb;
        use crate::auth::jwt::JwtConfig;
        use crate::storage::ObjectStore;
        let auth_db = Arc::new(AuthDb::in_memory().unwrap());
        let audit = Arc::new(crate::auth::audit::AuditLogger::new(auth_db.pool()));
        let oidc_provider =
            crate::auth::oidc_provider::ProviderKeys::load_or_generate(&auth_db, "test-secret")
                .ok()
                .map(Arc::new);
        AppState {
            store,
            prefix_registry: Arc::new(PrefixRegistry::empty()),
            auth_db,
            audit,
            backup: None,
            jwt_config: Arc::new(JwtConfig::new("test-secret".to_string(), 30, 30)),
            object_store: Arc::new(
                ObjectStore::local(std::env::temp_dir().join("triplestore-test-objects")).unwrap(),
            ),
            mailer: Arc::new(crate::email::Mailer::log_only("http://localhost")),
            base_url: Arc::new("http://localhost".to_string()),
            oauth_sessions: crate::auth::oauth::new_session_store(),
            passkey_sessions: crate::auth::passkey::new_session_store(),
            auth_ext: Arc::new(crate::auth::oidc_rs::AuthExt::disabled()),
            oidc_provider,
            query_timeout_secs: 30,
            write_timeout_secs: 120,
            secure_cookies: false,
            serve_frontend: true,
            trusted_proxies: client_ip::TrustedProxies::default(),
            browse_semaphore: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_BROWSE_QUERIES)),
            expensive_semaphore: Arc::new(tokio::sync::Semaphore::new(expensive_op_capacity())),
            #[cfg(feature = "text-search")]
            text_index: None,
            #[cfg(feature = "text-search")]
            text_dirty: Arc::new(AtomicBool::new(false)),
            #[cfg(feature = "text-search")]
            text_sync_lock: Arc::new(std::sync::Mutex::new(())),
            #[cfg(feature = "text-search")]
            text_bg_syncing: Arc::new(AtomicBool::new(false)),
            vocab_catalog: Arc::new(crate::vocab_search::catalog::VocabCatalog::bundled()),
            vocab_registry_dirty: Arc::new(AtomicBool::new(false)),
            vocab_corpus: Arc::new(std::sync::RwLock::new(None)),
            dl: Default::default(),
            config: crate::config::current().clone(),
            #[cfg(feature = "vocab-search")]
            vocab_engine: None,
        }
    }
}

impl AppState {
    /// Mark the text index as stale after a write operation.
    ///
    /// The index will be rebuilt lazily on the next query that uses text search.
    #[cfg(feature = "text-search")]
    #[inline]
    pub fn mark_text_dirty(&self) {
        self.text_dirty.store(true, Ordering::Relaxed);
    }

    /// Mark registry-derived vocabulary state (catalog overlay, platform
    /// prefixes, platform term index) stale after a model/vocabulary
    /// registry mutation.  Vocab routes rebuild lazily before serving.
    #[inline]
    pub fn mark_vocab_registry_dirty(&self) {
        self.vocab_registry_dirty.store(true, Ordering::Relaxed);
        // The registry's published versions feed the readable-graph set too.
        self.auth_db.invalidate_accessible_graphs_cache();
    }

    /// Rebuild the Tantivy index if it has been marked dirty since the last sync.
    ///
    /// Called automatically before each SPARQL query that may use `text:search`.
    ///
    /// Rebuilds are serialised: `reindex_from_store` empties the index before
    /// refilling it, so two concurrent rebuilds would race a `delete_all` against
    /// the other's inserts and leave the index missing documents. Waiters re-check
    /// the flag and take the finished rebuild instead of repeating it.
    ///
    /// BLOCKING: reads every literal in the store — seconds to minutes on a
    /// large instance, and it parks on a `std::sync::Mutex` while another
    /// rebuild runs. Call it from `spawn_blocking` (or a blocking context),
    /// never directly from an async task; [`AppState::apply_text_search`] is
    /// the async-safe entry point.
    #[cfg(feature = "text-search")]
    pub fn sync_text_index_if_dirty(&self) {
        if !self.text_index_stale() {
            return;
        }
        let Some(ref idx) = self.text_index else {
            return;
        };
        let _guard = self
            .text_sync_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !self.text_index_stale() {
            return;
        }
        // Both taken *before* the work: a write landing mid-sync must leave
        // the index stale afterwards, not have its record erased by a sync
        // that could not have seen it.
        let touched = self.store.search_journal().take();
        let full = self.text_dirty.swap(false, Ordering::Relaxed) || touched.all;
        let result = if full {
            idx.reindex_from_store(&self.store)
        } else {
            idx.apply_touched(&self.store, &touched)
        };
        match result {
            Ok(n) => tracing::debug!(
                "Text index auto-synced ({}): {} documents",
                if full { "rebuild" } else { "touched graphs" },
                n
            ),
            Err(e) => {
                tracing::warn!("Text index auto-sync failed: {}", e);
                self.text_dirty.store(true, Ordering::Relaxed);
            }
        }
    }

    /// Whether the text index may lag the store: marked dirty, or a store
    /// write has been recorded in the store's search journal since the last
    /// sync (see [`crate::store::search_journal`]). Every store write is
    /// recorded there — LDP, RDF Patch, RML runs, SHACL rule output,
    /// entailment, replication, LDES and repair included — so no writer has
    /// to remember the index. Also switches the journal on: the first look
    /// at the index starts the recording.
    #[cfg(feature = "text-search")]
    pub fn text_index_stale(&self) -> bool {
        if self.text_index.is_none() {
            return false;
        }
        let journal = self.store.search_journal();
        journal.enable();
        self.text_dirty.load(Ordering::Relaxed) || journal.has_pending()
    }

    /// Run [`AppState::sync_text_index_if_dirty`] on a detached thread.
    ///
    /// This is how the query path reacts to a dirty index without paying for the
    /// rebuild itself: the whole-store reindex (seconds to minutes on a large
    /// instance) happens off the request, and the query that noticed simply runs
    /// without the index this once. Spawns are deduplicated — a burst of queries
    /// after a write starts one rebuild thread, not one each.
    #[cfg(feature = "text-search")]
    pub fn spawn_text_index_sync(&self) {
        if !self.text_index_stale() {
            return;
        }
        if self
            .text_bg_syncing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let state = self.clone();
        let spawned = std::thread::Builder::new()
            .name("text-index-sync".to_string())
            .spawn(move || {
                state.sync_text_index_if_dirty();
                state.text_bg_syncing.store(false, Ordering::Release);
            });
        if spawned.is_err() {
            self.text_bg_syncing.store(false, Ordering::Release);
        }
    }

    /// Refresh the text index for exactly `graphs` — the write path's way of
    /// keeping search warm for the cost of the data it just wrote, instead of
    /// marking the whole index dirty and making a later query pay for a
    /// whole-store rebuild. Blocking (Tantivy commit + a scan of the named
    /// graphs); call it from the same `spawn_blocking` the write ran in.
    /// Best-effort: on failure it falls back to the dirty flag so the
    /// background rebuild eventually repairs the index.
    #[cfg(feature = "text-search")]
    pub fn refresh_text_index_graphs(&self, graphs: &[String]) {
        let Some(ref idx) = self.text_index else {
            return;
        };
        if graphs.is_empty() {
            return;
        }
        // Serialise against full rebuilds: interleaving a targeted commit with
        // `reindex_from_store`'s delete_all+refill would lose these documents.
        let _guard = self
            .text_sync_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Err(e) = idx.refresh_graphs(&self.store, graphs) {
            tracing::warn!("text index graph refresh failed ({e}); falling back to full resync");
            self.mark_text_dirty();
        }
    }

    /// No-op without the text-search feature (so write paths can call it
    /// unconditionally).
    #[cfg(not(feature = "text-search"))]
    pub fn refresh_text_index_graphs(&self, _graphs: &[String]) {}

    /// Maintain the text index for a write whose exact inserted and deleted
    /// quads are known: add and remove just those documents instead of
    /// re-indexing every literal of the affected graphs (which made each
    /// write cost O(graph)). Falls back to a graph refresh on error.
    #[cfg(feature = "text-search")]
    pub fn text_index_apply_delta(
        &self,
        inserted: &[oxigraph::model::Quad],
        deleted: &[oxigraph::model::Quad],
        graphs: &[String],
    ) {
        let Some(ref idx) = self.text_index else {
            return;
        };
        if inserted.is_empty() && deleted.is_empty() {
            return;
        }
        let _guard = self
            .text_sync_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let r = idx
            .remove_quads(deleted)
            .and_then(|_| idx.index_quads(inserted));
        if let Err(e) = r {
            tracing::warn!("text index incremental update failed ({e}); refreshing the graphs");
            drop(_guard);
            self.refresh_text_index_graphs(graphs);
        }
    }

    #[cfg(not(feature = "text-search"))]
    pub fn text_index_apply_delta(
        &self,
        _inserted: &[oxigraph::model::Quad],
        _deleted: &[oxigraph::model::Quad],
        _graphs: &[String],
    ) {
    }

    /// Apply the full-text preprocessing pipeline to an already read-scoped query.
    ///
    /// Expands the `text:search` / `ft:search` magic property and pushes
    /// `CONTAINS` / `STRSTARTS` filters down to the index. Every caller that
    /// runs user- or model-authored SPARQL must go through this, or the same
    /// query answers differently depending on which endpoint ran it.
    ///
    /// `scope` is the graph set the query was scoped to. It is applied to the
    /// index lookups as well: an expanded `text:search` can consist of nothing
    /// but a `VALUES` clause, which has no triple pattern for the query's
    /// `FROM` scoping to constrain.
    ///
    /// The work happens on `spawn_blocking`. Everything below is blocking —
    /// a possible whole-store reindex, then Tantivy reads that hit the index
    /// files — and both call sites are async handlers, so running it inline
    /// would park a Tokio worker for the duration.
    #[cfg(feature = "text-search")]
    pub async fn apply_text_search(
        &self,
        sparql: &str,
        scope: crate::text_search::index::GraphScopeOwned,
    ) -> Result<String, error::AppError> {
        // Decided on the runtime: with no index, or a query the index cannot
        // affect, there is no blocking work to hand off and no reason to pay
        // for a thread hop.
        if self.text_index.is_none()
            || !crate::text_search::sparql_fn::query_uses_text_index(sparql)
        {
            return Ok(sparql.to_string());
        }

        let state = self.clone();
        let owned = sparql.to_string();
        tokio::task::spawn_blocking(move || state.apply_text_search_blocking(&owned, scope))
            .await
            .map_err(|e| error::AppError::Internal(format!("text search task failed: {e}")))
    }

    /// The blocking half of [`AppState::apply_text_search`].
    ///
    /// BLOCKING: see [`AppState::sync_text_index_if_dirty`]. Only call this
    /// from inside `spawn_blocking`.
    #[cfg(feature = "text-search")]
    fn apply_text_search_blocking(
        &self,
        sparql: &str,
        scope: crate::text_search::index::GraphScopeOwned,
    ) -> String {
        use crate::text_search::sparql_fn;

        let Some(ref idx) = self.text_index else {
            return sparql.to_string();
        };
        if self.text_index_stale() {
            if sparql_fn::mentions_text_search(sparql) {
                // `text:search` REQUIRES the index — its expansion IS the result
                // set — so this query waits for the sync.
                self.sync_text_index_if_dirty();
            } else {
                // Substring push-down (`CONTAINS`/`STRSTARTS`) is only an
                // accelerator: the query is fully correct evaluated plainly. A
                // stale index must not be consulted (its candidate set could
                // drop rows), and rebuilding here made the first such query
                // after any write pay for a whole-store reindex — measured at
                // ~40s on a laptop-sized store, which read as "the store is
                // slow after an upload". Skip the push-down this once and let a
                // background thread repair the index.
                self.spawn_text_index_sync();
                return sparql.to_string();
            }
        }

        let scope = scope.as_scope();
        let expanded = sparql_fn::preprocess_text_search(sparql, idx, scope);
        sparql_fn::preprocess_substring_pushdown(&expanded, idx, scope)
    }
}

/// Cookie issuance policy, extracted from `AppState` for the auth handlers.
#[derive(Clone, Copy)]
pub struct CookieConfig {
    /// Issue cookies with the `Secure` attribute (HTTPS-only transport).
    pub secure: bool,
}

impl axum::extract::FromRef<AppState> for CookieConfig {
    fn from_ref(state: &AppState) -> Self {
        CookieConfig {
            secure: state.secure_cookies,
        }
    }
}

impl axum::extract::FromRef<AppState> for client_ip::TrustedProxies {
    fn from_ref(state: &AppState) -> Self {
        state.trusted_proxies.clone()
    }
}

impl axum::extract::FromRef<AppState> for Arc<AuthDb> {
    fn from_ref(state: &AppState) -> Self {
        state.auth_db.clone()
    }
}

/// Extractor newtype for the linked-data base URL, so handlers that only take
/// `State<Arc<AuthDb>>` can also obtain `base_url` (e.g. to surface a dataset's
/// canonical IRI) without pulling in the whole `AppState`. A newtype is required
/// because the orphan rule forbids `impl FromRef<AppState> for Arc<String>`.
#[derive(Clone)]
pub struct BaseUrl(pub Arc<String>);

impl axum::extract::FromRef<AppState> for BaseUrl {
    fn from_ref(state: &AppState) -> Self {
        BaseUrl(state.base_url.clone())
    }
}

impl axum::extract::FromRef<AppState> for Arc<crate::auth::audit::AuditLogger> {
    fn from_ref(state: &AppState) -> Self {
        state.audit.clone()
    }
}

impl axum::extract::FromRef<AppState> for Option<Arc<crate::backup::BackupManager>> {
    fn from_ref(state: &AppState) -> Self {
        state.backup.clone()
    }
}

impl axum::extract::FromRef<AppState> for Arc<JwtConfig> {
    fn from_ref(state: &AppState) -> Self {
        state.jwt_config.clone()
    }
}

impl axum::extract::FromRef<AppState> for Arc<crate::auth::oidc_rs::AuthExt> {
    fn from_ref(state: &AppState) -> Self {
        state.auth_ext.clone()
    }
}

/// The provider keys as an extractable substate (Option: 503s when key init
/// failed). Newtype because of the orphan rule (like [`BaseUrl`]).
#[derive(Clone)]
pub struct OidcProviderState(pub Option<Arc<crate::auth::oidc_provider::ProviderKeys>>);

impl axum::extract::FromRef<AppState> for OidcProviderState {
    fn from_ref(state: &AppState) -> Self {
        OidcProviderState(state.oidc_provider.clone())
    }
}

/// Surface the LDP capability headers (`Accept-Post`, `Accept-Patch`, `Allow`) on
/// `OPTIONS /ldp/*` responses even when the global CORS layer answers the preflight
/// before the LDP handler runs.
///
/// tower-http's `CorsLayer` short-circuits CORS *preflight* requests (an `OPTIONS`
/// carrying `Access-Control-Request-Method`) and replies directly, so the LDP
/// `OPTIONS` handler never executes and its capability headers are lost. This
/// middleware is layered just outside CORS, so it observes that short-circuited
/// response and fills the headers in when they are missing. A plain (non-preflight)
/// `OPTIONS` still reaches the handler, which sets them — `accept-post` is then
/// already present and this is a no-op. The values match `ldp::handler::ldp_options`.
/// The `Link: rel="acl"` every LDP response carries is filled in the same way.
async fn ldp_options_capabilities(
    axum::extract::State(state): axum::extract::State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let is_ldp_options = req.method() == Method::OPTIONS && req.uri().path().starts_with("/ldp/");
    let path = req.uri().path().to_string();
    let mut resp = next.run(req).await;
    if is_ldp_options && !resp.headers().contains_key("accept-post") {
        let headers = resp.headers_mut();
        #[cfg(feature = "ldp")]
        if let Some(iri) = crate::ldp::wac::iri_for_request_path(&state.base_url, &path) {
            let acl = match crate::ldp::wac::governed_resource(&iri) {
                Some(_) => iri.clone(),
                None => crate::ldp::wac::acl_iri(&iri),
            };
            if let Ok(v) = HeaderValue::from_str(&format!("<{acl}>; rel=\"acl\"")) {
                headers.insert(HeaderName::from_static("link"), v);
            }
        }
        #[cfg(not(feature = "ldp"))]
        let _ = (&state, &path);
        headers.insert(
            axum::http::header::ALLOW,
            HeaderValue::from_static("GET, HEAD, POST, PUT, PATCH, DELETE, OPTIONS"),
        );
        headers.insert(
            HeaderName::from_static("accept-post"),
            HeaderValue::from_static("text/turtle, application/ld+json"),
        );
        headers.insert(
            HeaderName::from_static("accept-patch"),
            HeaderValue::from_static("application/sparql-update"),
        );
    }
    resp
}

/// Build the application router.
///
/// Per-IP rate limiting is applied to three groups of endpoints, each with its own
/// quota: the auth endpoints (brute-force protection), the SPARQL / Graph Store
/// endpoints, and bulk import. See the individual configs below.
/// Response-side middleware for the data-model write router: any successful
/// registry mutation invalidates the vocabulary service's registry-derived
/// state (rebuilt lazily by the next vocab request).
async fn mark_vocab_dirty_after_success(
    axum::extract::State(state): axum::extract::State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let resp = next.run(req).await;
    if resp.status().is_success() {
        state.mark_vocab_registry_dirty();
    }
    resp
}

pub fn build_router(state: AppState, cors_origins: &str, trusted_cidrs: Vec<IpNet>) -> Router {
    let mut state = state;
    let trusted_proxies = client_ip::TrustedProxies::new(trusted_cidrs);
    state.trusted_proxies = trusted_proxies.clone();

    // The graphs a principal may read include those of the model registry's
    // published versions (a public entry's to everyone). The registry lives
    // in the store, which the identity database cannot see, so it is handed
    // the lookup here, where both are at hand: every read path that scopes
    // by `get_accessible_graph_iris` (`/sparql`, the Graph Store, the SHACL
    // Studio, dereferencing) then agrees with the data-model API.
    {
        let store = state.store.clone();
        state.auth_db.set_registry_graph_source(Arc::new(move || {
            crate::data_models::registry::published_version_graphs(&store)
        }));
    }

    // What a prefix means on this deployment is configuration, held in the
    // identity database and answered from an in-memory overlay. Load it here,
    // where the routes that answer with it are assembled: a router over an
    // identity database that ignored the overrides stored in it would resolve
    // CURIEs differently from the same database a moment later, and the
    // difference would only show up after the first admin write.
    match state.auth_db.list_prefix_overrides() {
        Ok(rows) => state
            .prefix_registry
            .set_admin_prefixes(rows.into_iter().map(|o| (o.label, o.namespace))),
        Err(e) => tracing::warn!("prefix overrides not loaded: {e}"),
    }

    // NOTE: `per_second(n)` in tower_governor is misleadingly named — it sets the
    // replenish *period* to n seconds (one token every n seconds), NOT n tokens per
    // second. So `per_second(6)` means one request per 6s, i.e. 10/min sustained.
    //
    // Per-IP rate limiting can be relaxed with `OTS_RATE_LIMIT_ENABLED=false`
    // (refused under OTS_ENV=production). This is for trusted/internal
    // deployments and the e2e/CI harness, which drives many requests from a
    // single IP and would otherwise trip the brute-force and runaway-query
    // limiters. SECURE BY DEFAULT: unset, the production quotas below apply
    // unchanged; off, every tier gets an effectively-unlimited burst so
    // legitimate automation is never throttled.
    let disable_rate_limit = !state.config.get(&crate::config::RATE_LIMIT_ENABLED);
    if disable_rate_limit {
        tracing::warn!(
            "OTS_RATE_LIMIT_ENABLED is false — per-IP rate limiting is effectively OFF. \
             Intended for trusted/internal or test deployments only; never enable on a public server."
        );
    }
    // Build a per-IP governor config from a production `(replenish_period_secs, burst)`
    // pair, collapsing to an effectively-unlimited burst when rate limiting is disabled.
    let make_rate_conf = |period_secs: u64, burst: u32| {
        let (period_secs, burst) = if disable_rate_limit {
            (1, 1_000_000)
        } else {
            (period_secs, burst)
        };
        Arc::new(
            GovernorConfigBuilder::default()
                .key_extractor(SmartIpExtractor {
                    trusted: trusted_proxies.clone(),
                })
                .per_second(period_secs)
                .burst_size(burst)
                .finish()
                .unwrap(),
        )
    };

    // Brute-force protection on auth: 10/min sustained (1 token / 6s), burst of 8.
    // Applied only to login/register/refresh — not to the whole API.
    let auth_rate_conf = make_rate_conf(6, 8);

    // M-6: SPARQL / graph-store rate limiting — looser than auth (these are functional, not auth).
    // 60/min sustained (1 token/s) with a burst of 40: one interactive page can
    // legitimately fire a dozen-plus small scoped queries at once (per-graph
    // content-kind checks, ontology loads, graph expansions, previews), and the
    // old 15-burst tripped real users mid-click. A runaway query loop still gets
    // cut off within seconds, and clients are told when to come back via
    // Retry-After (see rate_limit_response).
    let sparql_rate_conf = make_rate_conf(1, 40);

    // Bulk import: a single authenticated upload may legitimately ship many
    // files, and power users ramp through the wizard repeatedly, so the burst
    // allowance is large (30 — bigger than the SPARQL limiter's 15). The sustained
    // refill is deliberately slow, one token every 10s (6/min), because each import
    // is heavy: a bigger burst than SPARQL, but a tighter sustained rate.
    let bulk_import_rate_conf = make_rate_conf(10, 30);

    // Public map / 3D viewer surface (viewer feed, geo stats, asset download,
    // 3D Tiles): anonymous-capable and expensive per request, so it carries
    // the SPARQL quota (60/min sustained, burst 40) in its own bucket — one
    // viewer open fires a handful of these, and browsing a map must not eat
    // the caller's SPARQL allowance.
    let viewer_rate_conf = make_rate_conf(1, 40);

    // Feedback reports: one token a minute with a burst of 5 — enough to send a
    // few reports back to back, too slow to flood the admins' inbox. A per-user
    // daily cap in the handler backs this up for users on many addresses.
    let feedback_rate_conf = make_rate_conf(60, 5);

    // Public auth routes (no auth required) — rate-limited against brute force
    let auth_public_routes = Router::new()
        .route("/api/auth/register", post(handlers::register))
        .route("/api/auth/login", post(handlers::login))
        .route("/api/auth/refresh", post(handlers::refresh))
        .route("/api/auth/logout", post(handlers::logout))
        // Account recovery + email confirmation: enumeration-safe by design,
        // but still behind the brute-force limiter (token/code guessing).
        .route("/api/auth/forgot-password", post(handlers::forgot_password))
        .route("/api/auth/forgot-username", post(handlers::forgot_username))
        .route("/api/auth/reset-password", post(handlers::reset_password))
        .route("/api/auth/verify-email", post(handlers::verify_email))
        // Second step of a 2FA login (code guessing → same limiter).
        .route("/api/auth/2fa/verify", post(handlers::verify_2fa))
        // Passkey (WebAuthn) login: discoverable-credential challenge +
        // assertion. Unauthenticated by nature → same brute-force limiter.
        .route(
            "/api/auth/passkeys/login/start",
            post(crate::auth::passkey::login_start),
        )
        .route(
            "/api/auth/passkeys/login/finish",
            post(crate::auth::passkey::login_finish),
        )
        .route("/api/auth/features", get(handlers::auth_features))
        .route_layer(GovernorLayer::new(auth_rate_conf.clone()).error_handler(rate_limit_response))
        .with_state(state.clone());

    // ── This store as an OIDC PROVIDER (Unified Accounts) ────────────────────
    // Public protocol surface. Discovery + JWKS are static reads; the token
    // endpoint mints credentials from single-use codes/refresh tokens, so it
    // shares the auth brute-force limiter (code/verifier guessing).
    let oidc_provider_public_routes = Router::new()
        .route(
            "/.well-known/openid-configuration",
            get(crate::auth::oidc_provider::discovery),
        )
        .route("/oauth/jwks", get(crate::auth::oidc_provider::jwks))
        .route("/oauth/userinfo", get(crate::auth::oidc_provider::userinfo))
        .route("/oauth/token", post(crate::auth::oidc_provider::token))
        .route(
            "/oauth/logout",
            get(crate::auth::oidc_provider::end_session),
        )
        .route_layer(GovernorLayer::new(auth_rate_conf.clone()).error_handler(rate_limit_response))
        .with_state(state.clone());
    // Code minting happens on the signed-in session (the /oauth/authorize SPA
    // route drives it) — auth required, same strict limiter.
    let oidc_provider_authorize_routes = Router::new()
        .route(
            "/api/oauth/authorize",
            post(crate::auth::oidc_provider::authorize),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .route_layer(GovernorLayer::new(auth_rate_conf.clone()).error_handler(rate_limit_response))
        .with_state(state.clone());

    // Sensitive protected auth routes: require auth AND the brute-force limiter.
    // These are the high-value mutations a hijacked session could abuse —
    // password changes, API-token minting/revocation and account destruction —
    // so they share the strict auth limiter. The frequently-polled read routes
    // (e.g. GET /api/auth/me) stay in the unthrottled protected group below.
    let auth_sensitive_routes = Router::new()
        .route("/api/auth/change-password", post(handlers::change_password))
        .route("/api/auth/change-email", post(handlers::change_email))
        .route(
            "/api/auth/verify-email/resend",
            post(handlers::resend_verification),
        )
        .route("/api/auth/2fa/setup", post(handlers::totp_setup))
        .route("/api/auth/2fa/enable", post(handlers::totp_enable))
        .route("/api/auth/2fa/disable", post(handlers::totp_disable))
        // Passkey management: enrolling a new credential is as sensitive as a
        // password change; removal additionally re-proves the password.
        .route(
            "/api/auth/passkeys",
            get(crate::auth::passkey::list_passkeys),
        )
        .route(
            "/api/auth/passkeys/register/start",
            post(crate::auth::passkey::register_start),
        )
        .route(
            "/api/auth/passkeys/register/finish",
            post(crate::auth::passkey::register_finish),
        )
        .route(
            "/api/auth/passkeys/{credential_id}",
            delete(crate::auth::passkey::delete_passkey),
        )
        .route(
            "/api/auth/tokens",
            get(handlers::list_api_tokens).post(handlers::create_api_token),
        )
        .route(
            "/api/auth/tokens/{token_id}",
            delete(handlers::revoke_api_token),
        )
        // Self-service account management (deactivate / permanently delete own account)
        .route("/api/auth/account", delete(handlers::self_deactivate))
        .route("/api/auth/account/purge", post(handlers::self_purge))
        .route_layer(GovernorLayer::new(auth_rate_conf.clone()).error_handler(rate_limit_response))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state.clone());

    // Protected auth routes (auth required). Read-mostly / frequently polled by
    // the frontend, so intentionally not rate-limited.
    let auth_protected_routes = Router::new()
        .route("/api/auth/me", get(handlers::me).put(handlers::update_me))
        .route("/api/me/dataset-usage", get(handlers::my_dataset_usage))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state.clone());

    // Admin user management routes (auth + admin required)
    let admin_routes = Router::new()
        .route(
            "/api/admin/users",
            get(handlers::admin_list_users).post(handlers::admin_create_user),
        )
        .route(
            "/api/admin/users/{user_id}",
            get(handlers::admin_get_user)
                .put(handlers::admin_update_user)
                .delete(handlers::admin_delete_user),
        )
        .route(
            "/api/admin/users/{user_id}/identities",
            get(handlers::admin_list_user_identities),
        )
        .route(
            "/api/admin/users/{user_id}/reset-password",
            post(handlers::admin_reset_password),
        )
        .route(
            "/api/admin/users/{user_id}/purge",
            post(handlers::admin_purge_user),
        )
        .route(
            "/api/admin/dataset-usage",
            get(handlers::admin_dataset_usage),
        )
        .route(
            "/api/admin/audit",
            get(crate::auth::audit::admin_list_audit),
        )
        .route(
            "/api/admin/audit/export",
            get(crate::auth::audit::admin_export_audit),
        )
        .route(
            "/api/admin/backup",
            get(crate::backup::admin_list_backups).post(crate::backup::admin_create_backup),
        )
        .route(
            "/api/admin/backup/{id}/verify",
            post(crate::backup::admin_verify_backup),
        )
        .route(
            "/api/admin/backup/status",
            get(crate::backup::admin_backup_status),
        )
        .route(
            "/api/admin/backup/{id}/restore",
            post(crate::backup::admin_stage_restore),
        )
        .route(
            "/api/admin/backup/restore",
            delete(crate::backup::admin_cancel_restore),
        )
        .route(
            "/api/admin/ldes/syncs",
            get(crate::ldes::client::admin_list_syncs)
                .delete(crate::ldes::client::admin_forget_sync),
        )
        .route(
            "/api/admin/ldes/syncs/schedule",
            put(crate::ldes::schedule::admin_set_schedule),
        )
        .route(
            "/api/admin/llm/requests",
            get(llm_guard::admin_list_llm_requests),
        )
        .route("/api/admin/llm/stats", get(llm_guard::admin_llm_stats))
        .route(
            "/api/admin/config",
            get(crate::config::admin::admin_get_config),
        )
        .route(
            "/api/admin/settings",
            get(crate::config::admin::admin_list_settings),
        )
        .route(
            "/api/admin/settings/{name}",
            put(crate::config::admin::admin_set_setting),
        )
        .route(
            "/api/admin/settings/guest-registration",
            get(handlers::admin_get_guest_registration).put(handlers::admin_set_guest_registration),
        )
        .route(
            "/api/admin/oauth-clients",
            get(crate::auth::oidc_provider::admin_list_clients)
                .post(crate::auth::oidc_provider::admin_upsert_client),
        )
        .route(
            "/api/admin/oauth-clients/{client_id}",
            delete(crate::auth::oidc_provider::admin_delete_client),
        )
        .route_layer(middleware::from_fn(require_admin))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state.clone());

    // SQL datasources, RML mapping registry and materialisation runs. Admin
    // territory — a datasource carries a pointer to a production credential,
    // and a run writes instance data — with one exception the guard knows: a
    // service token scoped for the mapping proposer (src/sources/access.rs).
    let source_routes = crate::sources::routes::source_routes()
        .route_layer(middleware::from_fn(crate::sources::access::guard))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state.clone());

    // Spark chat history + user memory (strictly per-user, so auth required).
    let llm_history_routes = llm_history::llm_history_routes()
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state.clone());

    // Organisation routes – optional_auth so unauthenticated requests reach the handler;
    // write handlers enforce authentication themselves via require_user().
    let org_mixed_routes = Router::new()
        .route(
            "/api/organisations",
            get(handlers::list_organisations).post(handlers::create_organisation),
        )
        .route(
            "/api/organisations/{org_id}",
            get(handlers::get_organisation)
                .put(handlers::update_organisation)
                .delete(handlers::delete_organisation),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), optional_auth))
        .with_state(state.clone());

    // Organisation & Group sub-routes (auth required for all methods)
    let org_routes = Router::new()
        .route(
            "/api/organisations/{org_id}/members",
            get(handlers::list_org_members).post(handlers::add_org_member),
        )
        .route(
            "/api/organisations/{org_id}/members/{user_id}",
            delete(handlers::remove_org_member).put(handlers::update_org_member_role),
        )
        .route(
            "/api/organisations/{org_id}/groups",
            post(handlers::create_group).get(handlers::list_groups),
        )
        .route(
            "/api/organisations/{org_id}/groups/{group_id}",
            get(handlers::get_group)
                .put(handlers::update_group)
                .delete(handlers::delete_group),
        )
        .route(
            "/api/organisations/{org_id}/groups/{group_id}/members",
            get(handlers::list_group_members).post(handlers::add_group_member),
        )
        .route(
            "/api/organisations/{org_id}/groups/{group_id}/members/{user_id}",
            delete(handlers::remove_group_member),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state.clone());

    // Public user listing (no auth required — only returns id/username/avatar_key).
    // Must be registered before user_routes so the static segment "public" wins
    // over the dynamic ":user_id" capture.
    //
    // optional_auth, not "no auth": the handler scopes the list to the users the
    // caller can already infer, so it needs to know who — if anyone — is asking.
    let public_user_routes = Router::new()
        .route("/api/users/public", get(handlers::list_public_users))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), optional_auth))
        .with_state(state.clone());

    // User admin routes (auth required) — legacy, kept for backward compat
    let user_routes = Router::new()
        .route("/api/users", get(handlers::list_users))
        .route(
            "/api/users/{user_id}",
            get(handlers::get_user).delete(handlers::delete_user),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state.clone());

    // Dataset routes – optional_auth so unauthenticated requests reach the handler;
    // write handlers enforce authentication themselves via require_user().
    let dataset_mixed_routes = Router::new()
        .route(
            "/api/datasets",
            get(handlers::list_datasets).post(handlers::create_dataset),
        )
        .route(
            "/api/datasets/{dataset_id}",
            get(handlers::get_dataset)
                .put(handlers::update_dataset)
                .delete(handlers::delete_dataset),
        )
        .route(
            "/api/datasets/{dataset_id}/permissions/me",
            get(handlers::dataset_permissions_me),
        )
        .route(
            "/api/datasets/{dataset_id}/graphs",
            get(handlers::list_dataset_graphs)
                .post(handlers::add_dataset_graph)
                .patch(handlers::patch_dataset_graph_role)
                .delete(handlers::remove_dataset_graph),
        )
        .route(
            "/api/datasets/{dataset_id}/conformance",
            get(crate::conformance::get_dataset_conformance),
        )
        .route(
            "/api/datasets/{dataset_id}/profiles/completeness",
            get(crate::shacl_profiles::handlers::completeness),
        )
        .route(
            "/api/datasets/{dataset_id}/profiles/instance",
            get(crate::shacl_profiles::handlers::instance_profiles),
        )
        .route(
            "/api/shacl/profiles",
            get(crate::shacl_profiles::handlers::list_profiles),
        )
        .route(
            "/api/datasets/{dataset_id}/provenance",
            get(crate::provenance::get_dataset_provenance),
        )
        .route(
            "/api/datasets/{dataset_id}/ldes",
            get(crate::ldes::publish::get_stream).put(crate::ldes::publish::put_stream),
        )
        .route(
            "/api/datasets/{dataset_id}/ldes/config",
            get(crate::ldes::publish::get_config),
        )
        .route(
            "/api/datasets/{dataset_id}/ldes/nodes/{n}",
            get(crate::ldes::publish::get_node),
        )
        .route(
            "/api/datasets/{dataset_id}/ldes/members/{member_id}",
            get(crate::ldes::publish::get_member),
        )
        .route("/api/ldes/sync", post(crate::ldes::client::sync_handler))
        .route(
            "/api/datasets/{dataset_id}/properties",
            get(crate::property_states::list_properties),
        )
        .route(
            "/api/datasets/{dataset_id}/properties/state",
            post(crate::property_states::set_state),
        )
        .route(
            "/api/datasets/{dataset_id}/properties/delete",
            post(crate::property_states::delete_property),
        )
        .route(
            "/api/datasets/{dataset_id}/properties/restore",
            post(crate::property_states::restore_property),
        )
        .route(
            "/api/datasets/{dataset_id}/properties/export",
            get(crate::property_states::export_states),
        )
        .route(
            "/api/datasets/{dataset_id}/properties/import",
            post(crate::property_states::import_states),
        )
        .route(
            "/api/datasets/{dataset_id}/properties/validate",
            get(crate::property_states::validate_states),
        )
        .route(
            "/api/datasets/{dataset_id}/properties/calculations",
            get(crate::property_states::list_calculations)
                .post(crate::property_states::create_calculation),
        )
        .route(
            "/api/datasets/{dataset_id}/properties/calculations/{calc}",
            get(crate::property_states::get_calculation)
                .post(crate::property_states::post_calculation)
                .put(crate::property_states::put_calculation)
                .delete(crate::property_states::delete_calculation),
        )
        .route(
            "/api/datasets/{dataset_id}/properties/calculations/{calc}/outdated",
            get(crate::property_states::outdated_calculation),
        )
        .route(
            "/api/properties/profile",
            get(crate::property_states::profile_shapes),
        )
        .route(
            "/api/datasets/{dataset_id}/properties/history",
            get(crate::property_states::history),
        )
        .route(
            "/api/datasets/{dataset_id}/properties/as-of",
            get(crate::property_states::as_of),
        )
        .route(
            "/api/datasets/{dataset_id}/prefixes",
            get(crate::prefixes::dataset_table::list).put(crate::prefixes::dataset_table::replace),
        )
        .route(
            "/api/datasets/{dataset_id}/prefixes/{label}",
            put(crate::prefixes::dataset_table::put_one)
                .delete(crate::prefixes::dataset_table::delete_one),
        )
        .route(
            "/api/datasets/{dataset_id}/log",
            get(crate::rdf_patch_log::describe_log).post(crate::rdf_patch_log::append_patch),
        )
        .route(
            "/api/datasets/{dataset_id}/log/init",
            get(crate::rdf_patch_log::get_init),
        )
        .route(
            "/api/datasets/{dataset_id}/log/current",
            get(crate::rdf_patch_log::get_current),
        )
        .route(
            "/api/datasets/{dataset_id}/log/patch/{reference}",
            get(crate::rdf_patch_log::get_patch),
        )
        .route(
            "/api/datasets/{dataset_id}/entailment",
            get(crate::entailment::get_entailment).put(crate::entailment::put_entailment),
        )
        .route(
            "/api/datasets/{dataset_id}/rules",
            get(crate::dataset_rules::list_rules).post(crate::dataset_rules::create_rules),
        )
        .route(
            "/api/datasets/{dataset_id}/rules/run",
            post(crate::dataset_rules::run_rules),
        )
        .route(
            "/api/datasets/{dataset_id}/rules/{set_id}",
            put(crate::dataset_rules::update_rules).delete(crate::dataset_rules::delete_rules),
        )
        .route(
            "/api/datasets/{dataset_id}/containers/export",
            get(crate::containers::export_container),
        )
        .route(
            "/api/datasets/{dataset_id}/commits",
            get(handlers::list_dataset_commits),
        )
        .route(
            "/api/datasets/{dataset_id}/services",
            get(handlers::list_services).post(handlers::create_service),
        )
        .route(
            "/api/datasets/{dataset_id}/services/{service_id}",
            get(handlers::get_service)
                .put(handlers::update_service)
                .delete(handlers::delete_service),
        )
        .route(
            "/api/datasets/{dataset_id}/services/{service_id}/graphs",
            get(handlers::list_service_graphs)
                .post(handlers::add_service_graph)
                .delete(handlers::remove_service_graph),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), optional_auth))
        .with_state(state.clone());

    // Dataset routes that have no conflicting public variant (auth required for all methods)
    let dataset_protected_routes = Router::new()
        // RDF Patch apply. It declares an authenticated user, so it lives here:
        // under optional_auth an anonymous POST reached the handler and failed
        // its extractor with a 500 instead of a 401.
        // The repair layer's opt-in `if-base-*` preconditions run after
        // `require_auth`, so they see the caller.
        .route(
            "/api/datasets/{dataset_id}/patch",
            post(crate::rdf_patch::apply_patch_handler).layer(middleware::from_fn_with_state(
                state.clone(),
                crate::repair::apply::patch_route_layer,
            )),
        )
        .route(
            "/api/datasets/{dataset_id}/shacl",
            put(handlers::update_dataset_shacl),
        )
        .route(
            "/api/datasets/{dataset_id}/role",
            put(handlers::update_dataset_role),
        )
        .route(
            "/api/datasets/{dataset_id}/access",
            get(handlers::list_access).post(handlers::grant_access),
        )
        .route(
            "/api/datasets/{dataset_id}/access/{user_id}",
            delete(handlers::revoke_access),
        )
        .route(
            "/api/datasets/{dataset_id}/grants",
            get(handlers::list_dataset_grants).put(handlers::set_dataset_grant),
        )
        .route(
            "/api/datasets/{dataset_id}/grants/{principal_type}/{principal_id}",
            delete(handlers::revoke_dataset_grant),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state.clone());

    // Asset upload/management — binary uploads, so a larger per-route body limit than the 8 MB
    // global default. The ceiling mirrors the form service's absolute asset max
    // (Settings.asset_max_bytes) so a body the form front-door accepts is not then rejected here;
    // upload_asset additionally streams the part and aborts past ASSET_MAX_BYTES. The +1 MiB is
    // headroom for the multipart envelope so a full-size file isn't refused at the transport edge.
    let asset_routes = Router::new()
        .route(
            "/api/datasets/{dataset_id}/assets",
            get(routes::list_assets).post(routes::upload_asset),
        )
        .route(
            "/api/datasets/{dataset_id}/assets/{asset_id}",
            get(routes::download_asset)
                .delete(routes::delete_asset)
                .patch(routes::patch_asset_metadata),
        )
        .route(
            "/api/datasets/{dataset_id}/assets/{asset_id}/visibility",
            put(routes::update_asset_visibility),
        )
        // File-manager folders: listing is read-only (same anonymous reach as the
        // asset list), the rest create / rename-move / delete.
        .route(
            "/api/datasets/{dataset_id}/folders",
            get(routes::list_asset_folders)
                .post(routes::create_asset_folder)
                .patch(routes::rename_asset_folder)
                .delete(routes::delete_asset_folder),
        )
        // optional_auth (not require_auth): a public dataset's asset LIST must be
        // reachable anonymously — the dataset page's Files section is primary UI
        // for logged-out visitors, exactly like its graphs/viewer-feed. Write
        // handlers demand a user themselves via require_user(); per-asset
        // visibility (Asset.public) is enforced in the handlers.
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), optional_auth))
        .layer(DefaultBodyLimit::max(routes::ASSET_MAX_BYTES + 1024 * 1024))
        .with_state(state.clone());

    // Dataset SPARQL service endpoint (optional auth for access control).
    // Anonymously reachable for public datasets, so it carries the SPARQL rate
    // limiter (the global /sparql endpoint already does) to bound query-DoS.
    let dataset_sparql_routes = Router::new()
        .route(
            "/api/datasets/{dataset_id}/services/{service_slug}/sparql",
            get(routes::dataset_sparql_query).post(routes::dataset_sparql_post),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), optional_auth))
        .route_layer(
            GovernorLayer::new(sparql_rate_conf.clone()).error_handler(rate_limit_response),
        )
        .with_state(state.clone());

    // User avatar — upload requires auth, download is public
    let avatar_routes = Router::new()
        .route("/api/users/me/avatar", put(handlers::upload_user_avatar))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state.clone());

    let avatar_get_routes = Router::new()
        .route(
            "/api/users/{user_id}/avatar",
            get(handlers::get_user_avatar),
        )
        .with_state(state.clone());

    // Org image
    let org_image_routes = Router::new()
        .route(
            "/api/organisations/{org_id}/image",
            put(handlers::upload_org_image).get(handlers::get_org_image),
        )
        .route(
            "/api/organisations/{org_id}/banner",
            put(handlers::upload_org_banner).get(handlers::get_org_banner),
        )
        .route(
            "/api/organisations/{org_id}/banner-preset",
            put(handlers::set_org_banner_preset),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), optional_auth))
        .with_state(state.clone());

    // Dataset image
    let dataset_image_routes = Router::new()
        .route(
            "/api/datasets/{dataset_id}/image",
            put(handlers::upload_dataset_image).get(handlers::get_dataset_image),
        )
        .route(
            "/api/datasets/{dataset_id}/banner",
            put(handlers::upload_dataset_banner).get(handlers::get_dataset_banner),
        )
        .route(
            "/api/datasets/{dataset_id}/banner-preset",
            put(handlers::set_dataset_banner_preset),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), optional_auth))
        .with_state(state.clone());

    // Map / 3D viewer reads, rate-limited (see `viewer_rate_conf`).
    let viewer_routes = Router::new()
        // Viewer feed: per-element geometry + 3D-file references (map/3D viewers).
        // Optional auth so public datasets are viewable anonymously.
        .route(
            "/api/datasets/{dataset_id}/viewer-feed",
            get(routes::viewer_feed),
        )
        // Geo capability summary (gates the map / 3D-viewer UI affordances).
        .route(
            "/api/datasets/{dataset_id}/geo-stats",
            get(routes::geo_stats),
        )
        // Batched, scope-wide geo capability — one OR-aggregated probe instead of
        // one `/geo-stats` request per dataset (the triple browser's Map gate).
        .route("/api/geo-stats", get(routes::geo_stats_batch))
        // Anonymous-capable asset download (dataset visibility decides) — the
        // viewer fetches e.g. the original IFC file through this without auth.
        .route(
            "/api/datasets/{dataset_id}/assets/{asset_id}/download",
            get(routes::download_asset_public),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), optional_auth))
        .route_layer(
            GovernorLayer::new(viewer_rate_conf.clone()).error_handler(rate_limit_response),
        )
        .with_state(state.clone());

    // SHACL validation routes
    let shacl_routes = Router::new()
        .route(
            "/api/datasets/{dataset_id}/validate",
            post(routes::validate_dataset),
        )
        .route(
            "/api/datasets/{dataset_id}/validation/latest",
            get(routes::get_latest_validation_run),
        )
        .route(
            "/api/datasets/{dataset_id}/validation/history",
            get(routes::get_validation_history),
        )
        .route(
            "/api/datasets/{dataset_id}/validation/runs/{run_id}",
            get(routes::get_validation_run),
        )
        .route(
            "/api/shacl/validation/latest",
            post(routes::list_latest_validation_runs),
        )
        .route(
            "/api/datasets/{dataset_id}/shapes",
            get(routes::get_shapes).put(routes::put_shapes),
        )
        .route(
            "/api/datasets/{dataset_id}/infer",
            post(routes::infer_dataset),
        )
        .route("/api/shacl/detect-shapes", get(routes::detect_shapes))
        // Legacy "datasets that have a shapes graph" selector (Validation page).
        // Distinct from the Studio's /api/shacl/shape-graphs Library CRUD.
        .route(
            "/api/shacl/dataset-shape-graphs",
            get(routes::list_accessible_shape_graphs),
        )
        // SHACLC parsing joins its authenticated SHACL siblings: it discloses
        // nothing stored, but it runs a parser over caller-supplied text, and an
        // anonymous caller had no reason to spend the instance's CPU on that.
        .route("/api/shaclc/parse", post(routes::shaclc_parse))
        // Serialisation reads a caller-named graph out of the store. It was
        // anonymous, which let anyone name a private dataset's shapes graph
        // and read it back; the handler now also checks that the caller may
        // read that graph, because a token alone would only narrow the leak
        // from everyone to every signed-in user.
        .route("/api/shaclc/serialize", post(routes::shaclc_serialize))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state.clone());

    // Repair proposals (docs/repair.md): beside /validate and /infer, behind
    // the same token and endpoint-ACL gate.
    let repair_routes = crate::repair::handlers::routes()
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state.clone());

    // Internal prefix service (bundled prefix.cc/LOV snapshot + platform
    // registry) — anonymous, in-memory, rate-limited like every public
    // anonymous surface.
    let prefix_service_routes = crate::prefixes::routes::prefix_routes()
        .route_layer(
            GovernorLayer::new(sparql_rate_conf.clone()).error_handler(rate_limit_response),
        )
        .with_state(state.clone());

    // Vocabulary search service (catalog + term search + recommender).
    // optional_auth so owners also see their private registry entries in the
    // catalog; the shared term index and prefix overlay stay public-only.
    let vocab_service_routes = crate::vocab_search::routes::vocab_public_routes()
        .route_layer(
            GovernorLayer::new(sparql_rate_conf.clone()).error_handler(rate_limit_response),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), optional_auth))
        .with_state(state.clone());

    // What a prefix means on this deployment. Read-only for everyone (above);
    // changing one is admin-only, because repointing a prefix changes what
    // every stored CURIE expands to.
    let prefix_admin_routes = crate::prefixes::routes::prefix_admin_routes()
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_admin))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state.clone());

    // Vocabulary install (copies a vocabulary from the bundled LOV corpus
    // into the model registry) — admin only.
    let vocab_service_admin_routes = crate::vocab_search::routes::vocab_admin_routes()
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_admin))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state.clone());

    // SHACL Studio: shape graphs (Library), pipelines, runs, model-context, derive.
    let studio_auth = crate::shacl_studio::routes::studio_auth_routes()
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state.clone());

    // SHACL Studio (optional auth) — the form-manifest is anonymous-readable
    // for public datasets and auth-gated otherwise (enforced inside the handler).
    let studio_optional = crate::shacl_studio::routes::studio_optional_auth_routes()
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), optional_auth))
        .with_state(state.clone());

    // RML mapping routes (auth required)
    let rml_routes = Router::new()
        .route(
            "/api/datasets/{dataset_id}/mappings",
            get(routes::get_rml_mapping).put(routes::put_rml_mapping),
        )
        .route(
            "/api/datasets/{dataset_id}/mappings/execute",
            post(routes::execute_rml_mapping),
        )
        // The standalone preview runs a mapping into a throwaway store and
        // persists nothing, so it discloses nothing — but it is the same
        // parse-and-transform work as `mappings/execute`, and the instance no
        // longer does it for callers it cannot name.
        .route("/api/rml/preview", post(routes::rml_preview))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state.clone());

    // Linked-document containers: import into a dataset, and validate without
    // storing anything. Archives carry documents, so the body limit is the
    // RDF-upload one (OTS_MAX_UPLOAD_BYTES), not the 8 MB default; the unpacker
    // caps entries and the unpacked total on its own.
    let container_routes = Router::new()
        .route(
            "/api/datasets/{dataset_id}/containers/import",
            post(crate::containers::import_container),
        )
        .route(
            "/api/containers/validate",
            post(crate::containers::validate_container),
        )
        .route(
            "/api/containers/profiles",
            get(crate::containers::list_profiles),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .layer(DefaultBodyLimit::max(upload_limit_bytes(512)))
        .with_state(state.clone());

    // Triple browsing API (optional auth)
    let browse_routes = Router::new()
        .route("/api/browse/graphs", get(routes::browse_graphs))
        .route("/api/browse/triples", get(routes::browse_triples))
        .route("/api/browse/facets", get(routes::browse_facets))
        .route("/api/browse/resource", get(routes::browse_resource))
        .route(
            "/api/browse/resource/context",
            get(resource_context::browse_resource_context),
        )
        .route("/api/browse/stats", get(routes::browse_stats))
        .route("/api/browse/suggest", get(routes::browse_suggest))
        // endpoint_acl_guard is the inner layer (runs after optional_auth sets the user)
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        // optional_auth is the outer layer (runs first, sets AuthenticatedUser in extensions)
        .route_layer(middleware::from_fn_with_state(state.clone(), optional_auth))
        .with_state(state.clone());

    // SPARQL query + Graph Store reads + management routes (optional auth for visibility scoping)
    // SetResponseHeaderLayer adds Vary: Accept to all responses (required for correct caching
    // M-6: SPARQL query/update routes — rate-limited per IP (separate from auth rate limit).
    let sparql_routes = Router::new()
        .merge(routes::sparql_routes())
        .merge(llm_sparql::llm_routes())
        .merge(routes::graph_store_read_routes())
        .merge(routes::management_routes())
        .route_layer(
            GovernorLayer::new(sparql_rate_conf.clone()).error_handler(rate_limit_response),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), optional_auth))
        .layer(SetResponseHeaderLayer::if_not_present(
            HeaderName::from_static("vary"),
            HeaderValue::from_static("Accept"),
        ))
        .with_state(state.clone());

    // Graph Store write routes (authentication required)
    // M-6: Generous 50 MB per-route body limit for RDF file uploads; rate-limited.
    let graph_store_write_routes = Router::new()
        .merge(routes::graph_store_write_routes())
        .route_layer(
            GovernorLayer::new(sparql_rate_conf.clone()).error_handler(rate_limit_response),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .layer(DefaultBodyLimit::max(upload_limit_bytes(512)))
        .with_state(state.clone());

    // Bulk multi-file import (authentication required)
    // 200 MB body limit (multi-file upload); rate-limited like other write paths.
    let bulk_import_routes = Router::new()
        .merge(crate::imports::routes::bulk_import_routes())
        .route_layer(GovernorLayer::new(bulk_import_rate_conf).error_handler(rate_limit_response))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .layer(DefaultBodyLimit::max(upload_limit_bytes(1024)))
        .with_state(state.clone());

    // Batch SPARQL UPDATE routes (authentication required)
    // M-6: 10 MB body limit for batch updates; rate-limited.
    let batch_update_routes = Router::new()
        .merge(routes::sparql_batch_routes())
        .route_layer(
            GovernorLayer::new(sparql_rate_conf.clone()).error_handler(rate_limit_response),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .layer(DefaultBodyLimit::max(10 * 1024 * 1024))
        .with_state(state.clone());

    // Linked data asset endpoint — public IRI, optional auth (public datasets accessible unauthenticated)
    let asset_ld_routes = Router::new()
        .route(
            "/datasets/{dataset_id}/assets/{asset_id}",
            axum::routing::get(routes::linked_data_asset),
        )
        // Typed-metadata JSON view — same optional-auth access control as the linked-data endpoint.
        .route(
            "/api/datasets/{dataset_id}/assets/{asset_id}/metadata",
            axum::routing::get(routes::asset_metadata),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), optional_auth))
        .with_state(state.clone());

    // IRI dereference + VoID dataset description (FAIR A + I)
    let dereference_routes = Router::new()
        .merge(linked_data::dereference_routes())
        .merge(linked_data::well_known_routes())
        .merge(linked_data::well_known_org_routes())
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), optional_auth))
        .with_state(state.clone());

    // `frame-ancestors 'none'` (anti-clickjacking), `object-src 'none'` and
    // `base-uri 'self'` (anti-injection) added alongside the existing directives.
    let csp_value = HeaderValue::from_static(
        "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; object-src 'none'; base-uri 'self'; form-action 'self'"
    );

    // Reasoning routes (always compiled; feature gates are inside the handler)
    let reasoning_api_routes = Router::new()
        .merge(routes::reasoning_routes())
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state.clone());

    // Data-model registry — public read routes
    let data_model_read = Router::new()
        .merge(data_model_public_routes())
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), optional_auth))
        .with_state(state.clone());

    // Data-model registry — write routes.  Every successful mutation marks
    // the registry-derived vocabulary state (catalog overlay, platform
    // prefixes, term index) stale via the outermost layer below.
    //
    // Authorization is per handler, mirroring datasets: any signed-in account
    // may create models it owns and version them (`can_act_as_owner` /
    // `can_write_ontology`); publisher rights gate PUBLIC exposure
    // (create/update with `is_public`), and destructive/lifecycle admin ops
    // keep their admin gates. The old blanket `require_publisher` layer here
    // made the registry read-only for regular users, which contradicted the
    // ownership model — and the import wizard's "register this model file"
    // path.
    let data_model_write = Router::new()
        .merge(data_model_auth_routes())
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            mark_vocab_dirty_after_success,
        ))
        .with_state(state.clone());

    // Dataset versioning — public read routes (visibility scoped via optional_auth)
    let dataset_version_read = Router::new()
        .merge(dataset_version_public_routes())
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), optional_auth))
        .with_state(state.clone());

    // Dataset versioning — write routes (per-dataset write checks inside handlers)
    let dataset_version_write = Router::new()
        .merge(dataset_version_auth_routes())
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state.clone());

    // Saved queries — read/run routes (optional_auth; public scopes reachable
    // anonymously, non-public require an API token, enforced in the handlers).
    let saved_query_read = Router::new()
        .merge(saved_query_public_routes())
        // Anonymous-reachable parameterised SPARQL (`…/run`, `…/openapi.json`) — throttle like the
        // other expensive SPARQL groups so a single IP can't saturate the blocking pool for free.
        .route_layer(
            GovernorLayer::new(sparql_rate_conf.clone()).error_handler(rate_limit_response),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), optional_auth))
        .with_state(state.clone());

    // Saved queries — management routes (require_auth; owner-admin + write scope
    // checked inside the handlers).
    let saved_query_write = Router::new()
        .merge(saved_query_auth_routes())
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state.clone());

    // LDP routes (feature-gated). Mounted behind `require_auth`: an
    // unauthenticated mount allowed anonymous `PATCH /ldp/*` (arbitrary SPARQL
    // UPDATE — e.g. `DROP GRAPH`) and `Slug`/path SPARQL injection against ANY
    // tenant's graphs.
    //
    // `PATCH` now runs its body through `routes::execute_update`, the same gate
    // as `POST /sparql`, so it gets the write-scope check, the admin gate on
    // all-graph/variable-graph operations, and per-graph read+write ACLs. The
    // remaining verbs write LDP resources into the DEFAULT graph, which carries
    // no per-graph ACL of its own — scoping LDP resources into per-owner named
    // graphs is the follow-up.
    #[cfg(feature = "ldp")]
    let ldp_router = {
        use crate::ldp::ldp_routes;
        Router::new()
            .merge(ldp_routes())
            .route_layer(middleware::from_fn_with_state(
                state.clone(),
                endpoint_acl_guard,
            ))
            .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
            .with_state(state.clone())
    };

    // ── ACL management routes (admin required) ────────────────────────────
    let acl_admin_routes = Router::new()
        .route(
            "/api/admin/acl/endpoints",
            get(acl_handlers::list_endpoint_acl_rules).post(acl_handlers::create_endpoint_acl_rule),
        )
        .route(
            "/api/admin/acl/endpoints/{id}",
            put(acl_handlers::update_endpoint_acl_rule)
                .delete(acl_handlers::delete_endpoint_acl_rule),
        )
        .route(
            "/api/admin/acl/graphs",
            get(acl_handlers::list_graph_acl_rules).post(acl_handlers::grant_graph_permission),
        )
        .route(
            "/api/admin/acl/graphs/{id}",
            delete(acl_handlers::revoke_graph_permission),
        )
        .route(
            "/api/admin/acl/triples",
            get(acl_handlers::list_triple_security_labels)
                .post(acl_handlers::create_triple_security_label),
        )
        .route(
            "/api/admin/acl/triples/{id}",
            delete(acl_handlers::delete_triple_security_label),
        )
        .route_layer(middleware::from_fn(require_admin))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state.clone());

    // ── OAuth provider admin routes (admin required) ──────────────────────
    let oauth_admin_routes = Router::new()
        .route(
            "/api/admin/oauth/providers",
            get(oauth_handlers::admin_list_providers).post(oauth_handlers::admin_create_provider),
        )
        .route(
            "/api/admin/oauth/providers/{id}",
            get(oauth_handlers::admin_get_provider)
                .put(oauth_handlers::admin_update_provider)
                .delete(oauth_handlers::admin_delete_provider),
        )
        .route(
            "/api/admin/oauth/saml-metadata",
            post(oauth_handlers::admin_read_saml_metadata),
        )
        .route(
            "/api/admin/oauth/providers/{id}/saml",
            get(oauth_handlers::admin_saml_overview),
        )
        .route(
            "/api/admin/oauth/providers/{id}/saml/metadata",
            get(oauth_handlers::admin_saml_metadata),
        )
        .route(
            "/api/admin/oauth/providers/{id}/saml/keys",
            post(oauth_handlers::admin_create_saml_key),
        )
        .route(
            "/api/admin/oauth/providers/{id}/saml/keys/{kid}/activate",
            post(oauth_handlers::admin_activate_saml_key),
        )
        .route(
            "/api/admin/oauth/providers/{id}/saml/keys/{kid}",
            delete(oauth_handlers::admin_delete_saml_key),
        )
        .route_layer(middleware::from_fn(require_admin))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state.clone());

    // ── OAuth/SAML flow routes (public, rate-limited) ─────────────────────
    let oauth_flow_routes = Router::new()
        .route(
            "/api/auth/oauth/providers",
            get(oauth_handlers::list_active_providers),
        )
        .route(
            "/api/auth/oauth/{slug}/authorize",
            get(oauth_handlers::oidc_authorize),
        )
        .route(
            "/api/auth/oauth/{slug}/callback",
            get(oauth_handlers::oidc_callback),
        )
        .route(
            "/api/auth/saml/{slug}/login",
            get(oauth_handlers::saml_login),
        )
        .route(
            "/api/auth/saml/{slug}/metadata",
            get(oauth_handlers::saml_metadata),
        )
        .route("/api/auth/saml/{slug}/acs", post(oauth_handlers::saml_acs))
        .route(
            "/api/auth/saml/{slug}/slo",
            get(oauth_handlers::saml_slo_redirect).post(oauth_handlers::saml_slo_post),
        )
        // Inject the OAuth session store as a layer extension
        .layer(axum::Extension(state.oauth_sessions.clone()))
        // Brute-force / DoS limiter on the unauthenticated SSO surface: `authorize`
        // triggers outbound OIDC discovery + creates server-side PKCE session state,
        // and `acs` parses signed XML — both are cheap-to-spam without a throttle.
        .route_layer(GovernorLayer::new(auth_rate_conf.clone()).error_handler(rate_limit_response))
        .with_state(state.clone());

    // In-app documentation API (optional auth; admin-only docs filtered + admin
    // CRUD enforced in-handler).
    let docs_routes = crate::docs::routes()
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), optional_auth))
        .with_state(state.clone());

    // Feedback: reporters read back their own reports; the admin inbox is
    // admin-gated in-handler. Submitting has its own rate limit.
    let feedback_submit_routes = crate::feedback::submit_routes()
        .route_layer(GovernorLayer::new(feedback_rate_conf).error_handler(rate_limit_response))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state.clone());
    let feedback_routes = crate::feedback::routes()
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state.clone());

    let mut router = Router::new()
        .merge(docs_routes)
        .merge(feedback_submit_routes)
        .merge(feedback_routes)
        .merge(auth_public_routes)
        .merge(oidc_provider_public_routes)
        .merge(oidc_provider_authorize_routes)
        .merge(auth_sensitive_routes)
        .merge(auth_protected_routes)
        .merge(admin_routes)
        .merge(acl_admin_routes)
        .merge(oauth_admin_routes)
        .merge(oauth_flow_routes)
        .merge(org_mixed_routes)
        .merge(org_routes)
        .merge(public_user_routes)
        .merge(user_routes)
        .merge(avatar_routes)
        .merge(avatar_get_routes)
        .merge(org_image_routes)
        .merge(dataset_image_routes)
        .merge(viewer_routes)
        .merge(dataset_mixed_routes)
        .merge(dataset_protected_routes)
        .merge(asset_routes)
        .merge(dataset_sparql_routes)
        .merge(shacl_routes)
        .merge(repair_routes)
        .merge(studio_auth)
        .merge(studio_optional)
        .merge(rml_routes)
        .merge(container_routes)
        .merge(source_routes)
        .merge(browse_routes)
        .merge(sparql_routes)
        .merge(llm_history_routes)
        .merge(graph_store_write_routes)
        .merge(bulk_import_routes)
        .merge(batch_update_routes)
        .merge(asset_ld_routes)
        .merge(dereference_routes)
        .merge(reasoning_api_routes)
        .merge(data_model_read)
        .merge(data_model_write)
        .merge(dataset_version_read)
        .merge(dataset_version_write)
        .merge(saved_query_read)
        .merge(saved_query_write)
        .merge(prefix_service_routes)
        .merge(prefix_admin_routes)
        .merge(vocab_service_routes)
        .merge(vocab_service_admin_routes)
        .merge(
            Router::new()
                .merge(catalog_routes())
                .route_layer(middleware::from_fn_with_state(
                    state.clone(),
                    endpoint_acl_guard,
                ))
                .route_layer(middleware::from_fn_with_state(state.clone(), optional_auth))
                .with_state(state.clone()),
        );

    // OGC API – Features (Core, P4). Nested router so `optional_auth` populates
    // AuthenticatedUser for logged-in callers while public datasets stay
    // anonymously reachable (handlers gate on can_access_dataset).
    router = router.merge(
        Router::new()
            .merge(crate::ogcapi::ogcapi_routes())
            .route_layer(middleware::from_fn_with_state(
                state.clone(),
                endpoint_acl_guard,
            ))
            .route_layer(middleware::from_fn_with_state(state.clone(), optional_auth))
            .with_state(state.clone()),
    );

    // 3D Tiles 1.1 (P5): tileset.json + content.glb, anonymous-capable, in the
    // viewer rate-limit bucket.
    #[cfg(feature = "geometry3d")]
    {
        let tiles3d_routes = Router::new()
            .merge(crate::tiles3d::tiles3d_routes())
            .route_layer(middleware::from_fn_with_state(
                state.clone(),
                endpoint_acl_guard,
            ))
            .route_layer(middleware::from_fn_with_state(state.clone(), optional_auth))
            .route_layer(
                GovernorLayer::new(viewer_rate_conf.clone()).error_handler(rate_limit_response),
            )
            .with_state(state.clone());
        router = router.merge(tiles3d_routes);
    }

    #[cfg(feature = "ldp")]
    {
        router = router.merge(ldp_router);
    }

    // ShEx validation routes (feature-gated, auth required)
    #[cfg(feature = "shex")]
    {
        let shex_auth_routes = Router::new()
            .merge(routes::shex_routes())
            .route_layer(middleware::from_fn_with_state(
                state.clone(),
                endpoint_acl_guard,
            ))
            .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
            .with_state(state.clone());
        router = router.merge(shex_auth_routes);
    }

    // SWRL rule execution routes (feature-gated, auth required)
    #[cfg(feature = "swrl")]
    {
        let swrl_auth_routes = Router::new()
            .merge(routes::swrl_routes())
            .route_layer(middleware::from_fn_with_state(
                state.clone(),
                endpoint_acl_guard,
            ))
            .route_layer(middleware::from_fn_with_state(state.clone(), require_auth))
            .with_state(state.clone());
        router = router.merge(swrl_auth_routes);
    }

    // NOTE: only the OpenAPI JSON spec is served — there is no server-side Swagger
    // UI route. The frontend's API docs page renders this spec with
    // `swagger-ui-dist`, scoped to the caller, so a utoipa-swagger-ui mount would
    // only duplicate it.
    // optional_auth so the handler can tailor the spec to the caller: token-required
    // operations are hidden from anonymous callers, and Admin operations from non-admins.
    let openapi_doc_route = Router::new()
        .route("/api-docs/openapi.json", get(openapi::openapi_json_handler))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            endpoint_acl_guard,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), optional_auth))
        .with_state(state.clone());
    router = router.merge(openapi_doc_route);

    // Compile-time plugins (src/plugins.rs): `GET /api/plugins` lists what's
    // compiled in, and each registered plugin's routes are nested under
    // `/ext/<name>`. Both are unconditional — with zero `plugin-*` features
    // enabled the list is empty and no `/ext/*` routes exist, matching
    // upstream behavior exactly.
    let plugin_ctx = crate::plugins::plugin_context(&state);
    router = router.route("/api/plugins", get(crate::plugins::list_plugins));
    router = crate::plugins::mount_plugins(router, &plugin_ctx);

    let mut router = router
        // Innermost global layer (added first ⇒ closest to the route handlers): turn a
        // panic in any handler into a clean `500` instead of letting it unwind the
        // per-connection task. Without this a single malformed request that trips a
        // panic (a failed `unwrap`, an out-of-bounds slice, a debug-build arithmetic
        // overflow, or a panic raised deep inside a parsing library on adversarial
        // input) drops the connection with no status code. Placing it *inside* the
        // timeout / compression / CORS / security-header / trace / request-id layers
        // means the synthesised 500 still receives all of those (security headers,
        // gzip, an `x-request-id`, a trace span), exactly like a normal error response.
        .layer(tower_http::catch_panic::CatchPanicLayer::custom(
            handle_request_panic,
        ))
        // Generous global request timeout as a DoS backstop for stuck/slow handlers.
        // It bounds the time to PRODUCE a response, not body streaming: SPARQL
        // results stream after a fast first-byte response, so large exports are not
        // truncated. The per-query 30s timeout and the expensive-op semaphore are the
        // primary guards; this catches anything that slips past them. (Slow-header
        // Slowloris is handled at the reverse proxy.)
        // `with_status_code` replaces the deprecated `TimeoutLayer::new`; passing
        // REQUEST_TIMEOUT (408) keeps the exact response status `new` defaulted to.
        .layer(tower_http::timeout::TimeoutLayer::with_status_code(
            axum::http::StatusCode::REQUEST_TIMEOUT,
            std::time::Duration::from_secs(300),
        ))
        // M-6: Default body limit for all other endpoints (JSON API, image uploads, etc.).
        // Graph store and batch-update routes have their own per-route limits applied above.
        .layer(DefaultBodyLimit::max(8 * 1024 * 1024)) // 8 MB global default
        // Compress responses with gzip or brotli when the client sends Accept-Encoding.
        // This can reduce SPARQL JSON payloads by 70–90 % (e.g. 50 MB → 5 MB).
        .layer(CompressionLayer::new())
        .layer(build_cors_layer(cors_origins))
        // Re-attach the LDP capability headers that the CORS preflight short-circuit
        // would otherwise drop. Must sit just outside the CORS layer so it runs on the
        // preflight response CORS produced (see `ldp_options_capabilities`).
        .layer(middleware::from_fn_with_state(
            state.clone(),
            ldp_options_capabilities,
        ))
        .layer(SetResponseHeaderLayer::overriding(
            HeaderName::from_static("content-security-policy"),
            csp_value,
        ))
        // Defense-in-depth security headers applied to every response:
        //  - X-Frame-Options: belt-and-braces clickjacking defense for agents that
        //    don't honour CSP `frame-ancestors`.
        //  - X-Content-Type-Options: stop MIME sniffing (e.g. an uploaded SVG/HTML
        //    asset being interpreted as active content — see asset handlers).
        //  - Referrer-Policy: don't leak full URLs (which can carry IRIs/ids) cross-origin.
        //  - Permissions-Policy: drop access to powerful features the app doesn't use.
        //  - Cross-Origin-Opener-Policy: isolate the browsing context.
        .layer(SetResponseHeaderLayer::overriding(
            HeaderName::from_static("x-frame-options"),
            HeaderValue::from_static("DENY"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            HeaderName::from_static("x-content-type-options"),
            HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            HeaderName::from_static("referrer-policy"),
            HeaderValue::from_static("no-referrer"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            HeaderName::from_static("permissions-policy"),
            HeaderValue::from_static("geolocation=(), microphone=(), camera=(), payment=()"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            HeaderName::from_static("cross-origin-opener-policy"),
            HeaderValue::from_static("same-origin"),
        ))
        .layer(TraceLayer::new_for_http())
        .layer(middleware::from_fn(request_id_middleware));

    // HSTS only when TLS is in use (the `secure_cookies` flag is the operator's
    // signal that the service is fronted by HTTPS). Sending HSTS over plain HTTP
    // would be wrong and could brick local-dev access.
    if state.secure_cookies {
        router = router.layer(SetResponseHeaderLayer::if_not_present(
            HeaderName::from_static("strict-transport-security"),
            HeaderValue::from_static("max-age=63072000; includeSubDomains"),
        ));
    }

    router
}

/// Per-request correlation ID. Inserted as a request extension and as the
/// `x-request-id` response header so audit events and traces can be linked
/// back to a specific HTTP request.
#[derive(Debug, Clone)]
pub struct RequestId(pub String);

async fn request_id_middleware(
    mut req: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let id = req
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let span = tracing::Span::current();
    span.record("request_id", tracing::field::display(&id));
    req.extensions_mut().insert(RequestId(id.clone()));
    let mut resp = next.run(req).await;
    if let Ok(hv) = axum::http::HeaderValue::from_str(&id) {
        resp.headers_mut().insert("x-request-id", hv);
    }
    resp
}

/// Panic handler for the [`tower_http::catch_panic::CatchPanicLayer`] wrapped around
/// every route (see [`build_router`]).
///
/// A panic in a handler — a failed `unwrap`/`expect`, an out-of-bounds index, a
/// debug-build arithmetic overflow, or a panic raised deep inside a parsing library
/// on adversarial input — would otherwise unwind the per-connection task, leaving the
/// client with an abrupt connection reset (no status code) and the failure visible
/// only as a stack trace in the logs. Catching it turns every such panic into a
/// normal `500 Internal Server Error`, so one malformed request can no longer drop
/// its connection. The response is deliberately generic: the panic payload is logged
/// server-side but never sent to the client, matching [`error::AppError::Internal`].
fn handle_request_panic(err: Box<dyn std::any::Any + Send + 'static>) -> axum::response::Response {
    // The panic payload is the value passed to `panic!` — almost always a `&str`
    // (string literals) or a `String` (formatted messages, e.g. from `unwrap`).
    let detail = if let Some(s) = err.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = err.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_string()
    };
    // This layer runs inside TraceLayer + request_id_middleware, so the error line is
    // emitted within the per-request span and is correlated with its `x-request-id`.
    tracing::error!("caught panic in request handler: {detail}");

    axum::http::Response::builder()
        .status(axum::http::StatusCode::INTERNAL_SERVER_ERROR)
        .header(
            axum::http::header::CONTENT_TYPE,
            "text/plain; charset=utf-8",
        )
        .body(axum::body::Body::from("Internal server error"))
        // Infallible: a static status + header + body can never be a builder error.
        .expect("static 500 response is always valid")
}

/// Path-aware framing policy, applied OUTSIDE the whole router (API routes,
/// their security-header layers, and the static SPA fallback):
///
///  - `/embed/*` pages exist to be iframed by third-party sites, so they get
///    `Content-Security-Policy: frame-ancestors <OTS_EMBED_FRAME_ANCESTORS>`
///    (default `*`) and no `X-Frame-Options`. Operators can restrict embedding
///    to specific hosts (`OTS_EMBED_FRAME_ANCESTORS="https://example.com"`) or
///    disable it (`"'none'"`).
///  - Every other response that carries NO CSP — which is exactly the static
///    SPA files, since they are served by the fallback service that the
///    security-header layers in [`build_router`] do not wrap — gets the
///    anti-clickjacking pair the API already has. This closes the gap where
///    the app shell itself was frameable while the API was not.
///
/// API responses already carry the strict CSP from [`build_router`]; those are
/// left untouched (except under `/embed`, a path no API route uses).
async fn frame_policy_headers(
    axum::extract::State(db): axum::extract::State<Arc<AuthDb>>,
    req: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let is_embed = req.uri().path().starts_with("/embed");
    // A runtime setting (an admin can change it without a restart), so it is
    // read per /embed request; other paths never need it.
    let ancestors = is_embed
        .then(|| {
            let v = crate::config::runtime::get(&db, &crate::config::EMBED_FRAME_ANCESTORS);
            if v == "'none'" {
                None // embedding disabled — /embed falls through to the default policy
            } else {
                HeaderValue::from_str(&format!("frame-ancestors {v}")).ok()
            }
        })
        .flatten();
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    // The SPA document can also leave through content-negotiating API routes
    // (`/` and `/sparql` serve index.html to browsers — see `spa_shell_response`).
    // Those picked up the strict API CSP (`connect-src 'self'`, …) from the
    // inner layers, which blocks the viewer's external basemap tiles and the
    // Cesium CDN for the whole SPA session — the "map never loads" failure in
    // production. The marker tells us to re-stamp them with the SPA policy.
    let spa_shell = headers.remove("x-ots-spa-shell").is_some();
    match ancestors {
        Some(allow) if is_embed => {
            headers.insert(HeaderName::from_static("content-security-policy"), allow);
            headers.remove("x-frame-options");
        }
        _ => {
            if spa_shell || !headers.contains_key("content-security-policy") {
                headers.insert(
                    HeaderName::from_static("content-security-policy"),
                    HeaderValue::from_static("frame-ancestors 'self'"),
                );
                headers.insert(
                    HeaderName::from_static("x-frame-options"),
                    HeaderValue::from_static("SAMEORIGIN"),
                );
                headers.insert(
                    HeaderName::from_static("x-content-type-options"),
                    HeaderValue::from_static("nosniff"),
                );
            }
        }
    }
    resp
}

/// Start the HTTP server.
#[allow(clippy::too_many_arguments)]
pub async fn run(
    store: TripleStore,
    prefix_registry: Arc<PrefixRegistry>,
    auth_db: Arc<AuthDb>,
    jwt_config: Arc<JwtConfig>,
    object_store: Arc<ObjectStore>,
    // Every setting, validated by `main` (the same snapshot it installed).
    config: Arc<crate::config::Config>,
    addr: &str,
    // The service-registry bearer, resolved through the secrets module.
    registry_token: String,
    // Data directory — vocab corpus cache + term index live under it.
    data_dir: std::path::PathBuf,
    // The identity DB file main.rs actually opened (`--db-path`, else
    // `<data-dir>/auth.db`). The backup subsystem must copy THIS file: it used
    // to re-derive the path from OTS_AUTH_DB_PATH with a different default
    // (`data/auth.sqlite`), so on any install that did not set that variable the
    // scheduled backup opened a file that does not exist and failed — after
    // writing the RDF dump, leaving no manifest and only a warn! line.
    db_path: std::path::PathBuf,
    // Where backups go (`OTS_BACKUP_DIR`, else `<data-dir>/backups`), resolved once
    // by main.rs with [`default_backup_dir`] so restore, store recovery and the
    // scheduled backups cannot disagree.
    backup_dir: std::path::PathBuf,
    #[cfg(feature = "text-search")] text_index: Option<Arc<TextIndex>>,
    #[cfg(feature = "vocab-search")] vocab_engine: Option<
        Arc<crate::vocab_search::index::VocabSearchEngine>,
    >,
) -> anyhow::Result<()> {
    use crate::config as c;
    let base_url_owned = config.get(&c::BASE_URL);
    let base_url = base_url_owned.as_str();
    // Whether the operator set the base URL, as opposed to the built-in
    // default: federated identity assertions are only audience-checked
    // against a base URL somebody configured.
    let base_url_configured = config.entry(c::BASE_URL.name()).source != c::Source::Default;
    let cors_origins = config.get(&c::CORS_ORIGINS).join(",");
    let cors_origins = cors_origins.as_str();
    // Every entry parsed when the registry validated it.
    let trusted_cidrs: Vec<IpNet> = config
        .get(&c::TRUSTED_PROXY_CIDRS)
        .iter()
        .filter_map(|s| s.parse::<IpNet>().ok())
        .collect();
    if !trusted_cidrs.is_empty() {
        info!("Trusting XFF headers from {} CIDR(s)", trusted_cidrs.len());
    }
    let query_timeout_secs = config.get(&c::SPARQL_QUERY_TIMEOUT).as_secs();
    let write_timeout_secs = config.get(&c::WRITE_TIMEOUT).as_secs();
    let secure_cookies = config.get(&c::SECURE_COOKIES_ENABLED);
    let serve_frontend = config.get(&c::FRONTEND_ENABLED);
    let seed_dir = config.get(&c::SEED_DIR);
    let port_fallback = config.get(&c::PORT_FALLBACK_ENABLED);
    let discovery = config.get(&c::DISCOVERY_ENABLED);
    let registry_url = config.get(&c::REGISTRY_URL);
    let audit = Arc::new(crate::auth::audit::AuditLogger::new(auth_db.pool()));

    // ── Backup subsystem (optional) ─────────────────────────────────────────
    let backup = {
        let dir = backup_dir;
        let sqlite = db_path.clone();
        let retention: usize = config.get(&crate::config::BACKUP_RETENTION_COUNT);
        let encrypt = config.get(&crate::config::BACKUP_ENCRYPTION_ENABLED);

        // Resolve the operator-supplied age recipient. A failure here is FATAL:
        // continuing with `encrypt = true` and no key produced a manager whose
        // every run failed inside maybe_encrypt, so "encrypted backups are on"
        // and "no backup has ever succeeded" looked identical from the outside.
        let key_path = if encrypt {
            let key_file = config
                .get(&crate::config::BACKUP_ENCRYPTION_KEY_PATH)
                .unwrap_or_else(|| data_dir.join("backup_key.age"));
            crate::backup::init_backup_encryption(&key_file)?
        } else {
            None
        };

        if !encrypt && std::path::Path::new(&dir).starts_with("data") {
            tracing::warn!(
                "Backup encryption is disabled. Recommended if data/ is not on an encrypted volume — set OTS_BACKUP_ENCRYPTION_ENABLED=true"
            );
        }
        if !sqlite.exists() {
            // Not fatal (the DB is created on first open), but the operator
            // should see it rather than discover it at restore time.
            tracing::warn!(
                "backup: identity DB {} does not exist yet; backups will include it once it does",
                sqlite.display()
            );
        }
        match crate::backup::BackupManager::new(
            dir,
            sqlite,
            store.clone(),
            audit.clone(),
            retention,
            encrypt,
            key_path,
        ) {
            Ok(m) => Some(Arc::new(m)),
            Err(e) => {
                tracing::warn!("backup: disabled — init failed: {}", e);
                None
            }
        }
    };

    // OIDC resource-server config from the environment (disabled unless OTS_OIDC_ISSUER set).
    let auth_ext = Arc::new(crate::auth::oidc_rs::AuthExt::from_env_with_base_url(
        base_url_configured.then_some(base_url),
    ));
    if let Some(verifier) = auth_ext.oidc.as_ref() {
        match crate::auth::oidc_rs::ensure_env_provider(
            &auth_db,
            verifier.issuer(),
            &auth_ext.default_role,
        ) {
            Ok(_) => tracing::info!(
                "OIDC resource-server enabled (issuer={}, accept_legacy_tokens={})",
                verifier.issuer(),
                auth_ext.accept_legacy_tokens
            ),
            Err(e) => tracing::warn!("OIDC provider bootstrap failed: {e}"),
        }
    }

    // Transactional account email (verification, password reset). Logs-only
    // until OTS_SMTP_HOST is configured; links default to the public base URL.
    let mailer = Arc::new(crate::email::Mailer::from_env(
        base_url.trim_end_matches('/'),
    ));
    if mailer.smtp_configured() {
        tracing::info!("email: SMTP relay configured — account emails will be delivered");
    } else {
        tracing::info!(
            "email: SMTP not configured (set OTS_SMTP_HOST) — account emails are written to the log"
        );
    }

    // Declarative OIDC-client seed for infra-as-code deployments (idempotent).
    // A client secret goes through the secrets module: a raw one is refused
    // under OTS_ENV=production, like OTS_JWT_SECRET, and stops the start.
    crate::auth::oidc_provider::seed_clients_from_env(&auth_db, &jwt_config.secret)?;

    let dl_config = crate::reasoning::dl_config::DlConfig::from_env();
    match dl_config.backend {
        Some(kind) => tracing::info!("OWL 2 DL: backend `{}`", kind.as_str()),
        None => tracing::info!(
            "OWL 2 DL: no backend configured (OTS_DL_BACKEND) — the owl2-dl regime answers 503"
        ),
    }

    // Hold a flush handle for graceful shutdown — `store` is moved into AppState below.
    let shutdown_store = store.clone();
    let state = AppState {
        store,
        prefix_registry,
        auth_db: auth_db.clone(),
        audit,
        backup: backup.clone(),
        jwt_config: jwt_config.clone(),
        object_store,
        mailer,
        base_url: Arc::new(base_url.trim_end_matches('/').to_string()),
        oauth_sessions: crate::auth::oauth::new_session_store(),
        passkey_sessions: crate::auth::passkey::new_session_store(),
        auth_ext,
        // OIDC-provider keys: generated once, persisted encrypted. Fail-soft —
        // a broken key store 503s the provider endpoints, nothing else.
        oidc_provider: match crate::auth::oidc_provider::ProviderKeys::load_or_generate(
            &auth_db,
            &jwt_config.secret,
        ) {
            Ok(k) => Some(Arc::new(k)),
            Err(e) => {
                tracing::warn!("OIDC provider keys unavailable: {e}");
                None
            }
        },
        query_timeout_secs,
        write_timeout_secs,
        secure_cookies,
        serve_frontend,
        trusted_proxies: client_ip::TrustedProxies::new(trusted_cidrs.clone()),
        browse_semaphore: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_BROWSE_QUERIES)),
        expensive_semaphore: Arc::new(tokio::sync::Semaphore::new(expensive_op_capacity())),
        #[cfg(feature = "text-search")]
        text_index,
        // Start dirty: the index is a derived cache that can be missing, wiped
        // or left behind by a restore, and nothing else rebuilds it until the
        // first write. Booting clean would leave every text query answering
        // "no results" against a fully populated store.
        #[cfg(feature = "text-search")]
        text_dirty: Arc::new(AtomicBool::new(true)),
        #[cfg(feature = "text-search")]
        text_sync_lock: Arc::new(std::sync::Mutex::new(())),
        #[cfg(feature = "text-search")]
        text_bg_syncing: Arc::new(AtomicBool::new(false)),
        vocab_catalog: Arc::new(crate::vocab_search::catalog::VocabCatalog::bundled()),
        // Start dirty: persisted registry entries from earlier boots become
        // visible on the first vocab request even before the boot seed chain
        // finishes its own refresh.
        vocab_registry_dirty: Arc::new(AtomicBool::new(true)),
        vocab_corpus: Arc::new(std::sync::RwLock::new(None)),
        dl: Arc::new(dl_config),
        config: config.clone(),
        #[cfg(feature = "vocab-search")]
        vocab_engine,
    };
    // Repair proposals are kept beside the store (docs/repair.md).
    crate::repair::configure(&state.store, &data_dir);
    if let Some(keys) = state.oidc_provider.clone() {
        crate::federation::init(keys, &state.base_url);
    }
    // Keep the in-memory query accelerator fresh: after a write burst goes
    // quiet, rebuild it in the background instead of making the next
    // aggregate query wait for — or run without — it.
    {
        let st = state.clone();
        tokio::spawn(async move {
            let mut every = tokio::time::interval(std::time::Duration::from_millis(500));
            every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                every.tick().await;
                let s = st.clone();
                let _ = tokio::task::spawn_blocking(move || s.store.accelerator_tick()).await;
            }
        });
    }
    // Delta versions: drop builds unused for their time-to-live (all expired
    // ones in one store write), and now and then release the change-log pins
    // of versions the registry no longer holds (delta note §3.3, §2.5).
    {
        let st = state.clone();
        tokio::spawn(async move {
            let mut every = tokio::time::interval(std::time::Duration::from_secs(30));
            every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut ticks: u64 = 0;
            loop {
                every.tick().await;
                ticks += 1;
                if !st.store.changes().readable() || st.store.replication().read_only() {
                    continue;
                }
                let s = st.clone();
                let reconcile = ticks.is_multiple_of(20);
                let _ = tokio::task::spawn_blocking(move || {
                    crate::dataset_versions::materialise::sweep(&s.store);
                    if reconcile {
                        crate::dataset_versions::materialise::reconcile_pins(&s.store);
                    }
                })
                .await;
            }
        });
    }
    // The change log's retention, on a timer: a minute after the start and
    // hourly from then on. The write path sweeps only every 1,000 recorded
    // rows, counted from the start, so without this an instance that writes
    // little keeps rows past `OTS_CHANGE_RETENTION_DAYS` and idle cursors
    // past `OTS_CURSOR_TTL_DAYS`, and a log left behind with capture off is
    // never swept at all. Every node runs it, a follower included (see
    // `spawn_retention_sweep`), and it is a no-op where there is no log.
    crate::store::changes::spawn_retention_sweep(
        state.store.changes_shared(),
        crate::store::changes::SWEEP_START_DELAY,
        crate::store::changes::SWEEP_INTERVAL,
    );

    // Compile-time plugins (src/plugins.rs): on_boot + any background task,
    // once per process. A no-op with zero `plugin-*` features enabled.
    crate::plugins::boot_plugins(&crate::plugins::plugin_context(&state));

    // Datasource drivers a plugin contributes (PostgreSQL, MySQL, SQL Server
    // …) join core's SQLite one. Before any datasource is registered or run,
    // so a dialect is either available from the first request or not at all.
    crate::sources::connector::register_plugin_connectors();
    // Virtual sources resolve `SERVICE <urn:source:id>`; their endpoints are
    // read once here and kept in step by the registry from then on.
    crate::sources::virtual_source::load_all(&state.store);
    // Scratch graphs a dry-run left behind when an earlier process stopped
    // before their TTL: unreachable through any dataset, so only occupying space.
    crate::sources::dryrun::sweep_leftovers(&state.store);

    // Spawn a background task to periodically prune expired PKCE OAuth sessions (L-7)
    {
        let sessions = state.oauth_sessions.clone();
        tokio::spawn(async move {
            let interval = std::time::Duration::from_secs(300); // 5 minutes
            loop {
                tokio::time::sleep(interval).await;
                crate::auth::oauth::prune_sessions(&sessions);
                // In-flight SAML requests and the assertion replay cache.
                crate::auth::saml::prune_state();
            }
        });
    }

    // Same periodic pruning for in-flight WebAuthn passkey challenges.
    {
        let sessions = state.passkey_sessions.clone();
        tokio::spawn(async move {
            let interval = std::time::Duration::from_secs(300); // 5 minutes
            loop {
                tokio::time::sleep(interval).await;
                crate::auth::passkey::prune_sessions(&sessions);
            }
        });
    }

    // Backup scheduler.
    if let Some(ref mgr) = backup {
        crate::backup::spawn_scheduler(
            mgr.clone(),
            config.get(&crate::config::BACKUP_SCHEDULE),
            Some(state.object_store.clone()),
        );
    }

    // Boot-time migration + seeding + the SHACL pipeline scheduler.
    {
        // One SEQUENTIAL blocking task, not two concurrent ones. The SHACL/standards
        // migration and the demo-data seed both write the same SQLite identity DB and
        // the same RDF store; running them concurrently produced "database is locked"
        // contention and a boot deadlock that left the public demo datasets
        // half-seeded — registered graphs with zero triples, which read as "no data"
        // to logged-out users and made the landing-page total count show zero.
        // Sequencing removes the contention and lets the dataset-metadata audit run
        // *after* the datasets it audits exist. Spawned (not awaited) so the server
        // still starts serving immediately.
        let seed_state = state.clone();
        let base = state.base_url.to_string();
        let boot_seed_dir = seed_dir.clone();
        let seed_handle = tokio::task::spawn_blocking(move || {
            run_boot_seed(&seed_state, &base, boot_seed_dir.as_deref());
        });
        // 7. Vocabulary search boot (corpus discovery + LOV term index +
        //    catalog/prefix platform overlay) — sequenced after the seed
        //    chain so the registry it reads is fully populated; runs in the
        //    background and never blocks serving.
        {
            let vocab_state = state.clone();
            let vocab_data_dir = data_dir.clone();
            tokio::spawn(async move {
                let _ = seed_handle.await;
                // 6a. Count what each registry version holds, for the versions
                //     that were seeded or uploaded before the counts existed.
                //     Its own background task: it never holds the vocabulary
                //     search boot back, and a follower, whose registry arrives
                //     from the leader, leaves it to the leader.
                if !vocab_state.store.replication().read_only() {
                    let facet_state = vocab_state.clone();
                    tokio::task::spawn_blocking(move || {
                        crate::data_models::facets::backfill(&facet_state);
                    });
                }
                // 6b. Full-text index build. The index is a derived cache that
                //     can be absent, wiped or restored from a backup out of
                //     sync with the store, and `AppState` therefore boots
                //     dirty. Building it here — after the seed chain, off the
                //     request path — means the first search hits a warm index
                //     instead of paying for a whole-store reindex inline.
                #[cfg(feature = "text-search")]
                {
                    let text_state = vocab_state.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        text_state.sync_text_index_if_dirty();
                    })
                    .await;
                }
                crate::vocab_search::boot_vocab_search(vocab_state, vocab_data_dir).await;
            });
        }
        crate::shacl_studio::scheduler::spawn_scheduler(
            state.store.clone(),
            state.auth_db.clone(),
            state.base_url.to_string(),
        );
        // LDES sync jobs with a schedule (docs/ldes.md): due runs start on
        // the blocking pool, on the node that writes only.
        crate::ldes::schedule::spawn(
            state.clone(),
            crate::ldes::schedule::TICK,
            Arc::new(chrono::Utc::now),
        );
        // Change-log consumers, every few seconds: write-triggered pipelines
        // and statement provenance. While change capture is off they have
        // nothing to consume; the statement-provenance tick still runs, for
        // the part of it that does not read the log (a graph that has become
        // private takes its annotations along).
        {
            let st = state.clone();
            tokio::spawn(async move {
                let mut every = tokio::time::interval(std::time::Duration::from_secs(5));
                every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    every.tick().await;
                    if st.store.replication().read_only() {
                        continue;
                    }
                    let s = st.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        if s.store.changes().enabled() {
                            crate::shacl_studio::trigger::tick(&s.store, &s.auth_db, &s.base_url);
                        }
                        crate::statement_provenance::tick(&s);
                    })
                    .await;
                }
            });
        }
        // Statement provenance written before a dataset had a private
        // statement-provenance graph: what it says about private graphs moves
        // there, once, on the node that writes (the marker on the identity
        // database makes every later start skip it). Not tied to change
        // capture: the annotations are there whether it is still on or not.
        {
            let st = state.clone();
            tokio::spawn(async move {
                let mut every = tokio::time::interval(std::time::Duration::from_secs(30));
                loop {
                    every.tick().await;
                    if crate::statement_provenance::existing_annotations_split(&st.auth_db) {
                        break;
                    }
                    if st.store.replication().read_only() {
                        continue;
                    }
                    let s = st.clone();
                    let split = tokio::task::spawn_blocking(move || {
                        crate::statement_provenance::split_existing_annotations(&s)
                    })
                    .await;
                    match split {
                        Ok(Ok(n)) if n > 0 => tracing::warn!(
                            "moved {n} statement-provenance quad(s) about private graphs out of \
                             the graphs every reader of their dataset reads"
                        ),
                        Ok(Err(e)) => tracing::warn!(
                            "moving the statement provenance of private graphs failed, trying \
                             again: {e}"
                        ),
                        _ => {}
                    }
                }
            });
        }
        // A Raft cluster member boots as a follower and skips the boot seed,
        // so the one-time release of dataset claims on model-registry graphs
        // runs here instead, once this member leads (the marker it sets on the
        // shared identity database makes every later leader skip it).
        if state.store.replication().role() == crate::store::replication::Role::Cluster {
            let claims_state = state.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
                loop {
                    tick.tick().await;
                    if crate::auth::dataset_graph::model_registry_claims_released(
                        &claims_state.auth_db,
                    ) {
                        break;
                    }
                    if claims_state.store.replication().read_only() {
                        continue;
                    }
                    let st = claims_state.clone();
                    let released = tokio::task::spawn_blocking(move || {
                        crate::auth::dataset_graph::release_model_registry_claims(
                            &st.store,
                            &st.auth_db,
                            &st.base_url,
                        )
                    })
                    .await;
                    match released {
                        Ok(Ok(n)) if n > 0 => tracing::warn!(
                            "released {n} dataset claim(s) on model-registry graphs made before \
                             they were refused"
                        ),
                        Ok(Err(e)) => tracing::warn!(
                            "releasing dataset claims on model-registry graphs failed: {e}"
                        ),
                        _ => {}
                    }
                }
            });
        }
    }

    // GDPR/AVG: pseudonymise old audit rows daily.
    {
        let days: u64 = config.get(&crate::config::AUDIT_PSEUDONYMISE_AFTER_DAYS);
        crate::auth::audit::spawn_pseudonymisation_task(state.audit.clone(), days);
    }

    // Build router — auth endpoint rate limiting is applied inside build_router.
    let frame_db = state.auth_db.clone();
    let app = build_router(state, cors_origins, trusted_cidrs);

    // Serve frontend SPA from frontend/dist. Gated by --serve-frontend /
    // OTS_FRONTEND_ENABLED (default on); disable for an API-only server. SPARQL, Graph
    // Store and REST endpoints are unaffected.
    //
    // Use `.fallback` (NOT `.not_found_service`) for the index.html catch-all:
    // svelte-routing uses history mode, so a deep link or hard refresh to a client
    // route such as /browse must return index.html with a 200. `.not_found_service`
    // serves the body but forces a 404 status, which breaks deep links and caching.
    let frontend_dir = std::path::Path::new("frontend/dist");
    let mut app = Router::new().merge(app);
    if serve_frontend && frontend_dir.exists() {
        app = app.fallback_service(
            ServeDir::new("frontend/dist").fallback(ServeFile::new("frontend/dist/index.html")),
        );
        info!("Web UI served at http://{}/", addr);
    } else if !serve_frontend {
        info!("Web UI disabled (OTS_FRONTEND_ENABLED=false); serving API only");
    }
    // Outermost, path-aware framing policy: /embed/* is iframable (that is its
    // purpose), everything else that carries no CSP (the static SPA) gets the
    // anti-clickjacking headers. See `frame_policy_headers`.
    let app = app.layer(middleware::from_fn_with_state(
        frame_db,
        frame_policy_headers,
    ));

    // Use into_make_service_with_connect_info so TCP peer IP is available to rate limiter.
    let requested_port = addr.rsplit(':').next().and_then(|p| p.parse::<u16>().ok());
    let bind_host = addr.rsplit_once(':').map(|(h, _)| h).unwrap_or(addr);
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        // Opt-in fallback (--port-fallback / OTS_PORT_FALLBACK_ENABLED, default off): bind any
        // free port instead of refusing to start. Checked ONLY on AddrInUse, so a
        // permission error or an invalid bind address still surfaces immediately
        // below rather than silently wandering off to an unrelated port.
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && port_fallback => {
            tracing::warn!(
                "OTS_PORT_FALLBACK_ENABLED: {addr} is already in use — falling back to any free port on {bind_host}"
            );
            crate::netutil::bind_free_port(bind_host)
                .await
                .map_err(|e2| {
                    anyhow::anyhow!(
                        "port fallback failed: could not bind any free port on {bind_host}: {e2}"
                    )
                })?
        }
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            // Fail LOUDLY instead of killing whatever holds the port. The previous behaviour
            // (lsof + kill -9, then re-bind) was a data-corruption footgun: if the occupant was
            // another open-triplestore on the same data dir, killing it and re-opening RocksDB
            // races the store into "SST ahead of WALs" (after which it refuses to reopen). Refuse
            // to start and tell the operator how to resolve it.
            let port_str = addr.rsplit(':').next().unwrap_or(addr);
            anyhow::bail!(
                "Refusing to start: {addr} is already in use (port {port_str}). Another process — \
                 most likely another open-triplestore — holds it. NOT killing it: doing so and \
                 reopening the same data dir can corrupt RocksDB (\"SST ahead of WALs\"). Stop the \
                 other instance first (find it with `lsof -ti :{port_str}`), start this one on a \
                 different --port and/or --data-dir, or pass --port-fallback / set OTS_PORT_FALLBACK_ENABLED=1 \
                 to bind any free port automatically."
            );
        }
        Err(e) => return Err(e.into()),
    };
    let bound_addr = listener.local_addr()?;
    // Only true when --port-fallback actually moved the bind: the common case
    // (flag off, or the requested port was free) leaves this false and every
    // downstream URL exactly as configured.
    let port_changed = requested_port.is_some_and(|p| p != bound_addr.port());
    if port_changed {
        tracing::warn!(
            "OTS_PORT_FALLBACK_ENABLED: bound port {} instead of the requested {} — the advertised base URL \
             is rewritten to match for service-registry self-registration, where it references \
             the requested port",
            bound_addr.port(),
            requested_port.unwrap_or(0)
        );
    }
    info!("Listening on {}", bound_addr);

    // Cross-app service discovery is opt-in (OTS_DISCOVERY_ENABLED). Self-registration is done HERE
    // (after the real bind, not in main.rs before it) so the advertised self_url reflects any
    // --port-fallback rewrite rather than the originally requested port.
    if discovery {
        let self_url = if port_changed {
            crate::netutil::rewrite_url_port(
                base_url,
                requested_port.unwrap_or(0),
                bound_addr.port(),
            )
        } else {
            base_url.to_string()
        };
        crate::svc_registry::spawn_registrar(self_url, registry_url, registry_token);
    }

    serve_on(listener, app, shutdown_signal()).await?;

    // The server has stopped accepting connections and drained in-flight requests. Flush RocksDB to
    // disk so the store closes in a consistent state: this triplestore has no other shutdown path,
    // and an abrupt SIGINT/SIGTERM mid-write can leave RocksDB as "SST ahead of WALs" — which then
    // refuses to reopen. flush() forces all column-family memtables out to synced SST files.
    info!("Shutdown signal received — flushing store to disk…");
    match shutdown_store.store().flush() {
        Ok(()) => info!("Store flushed cleanly; exiting."),
        Err(e) => tracing::error!("Store flush on shutdown failed: {e}"),
    }

    Ok(())
}

/// Serve `app` on `listener` until `shutdown` resolves, the way the server
/// does: with the caller's address available to the rate limiter and
/// `TCP_NODELAY` on every accepted connection.
///
/// A streamed response — every SPARQL result: the head goes out once the query
/// has started, the body as it is serialised — is two or more small writes.
/// With Nagle's algorithm on, a body written after the head waits for the
/// client's ACK of the head, which a Linux client may delay by 40 ms. Public so
/// the benchmarks serve through the same setup.
pub async fn serve_on(
    listener: tokio::net::TcpListener,
    app: Router,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    use axum::serve::ListenerExt as _;
    let listener = listener.tap_io(|tcp| {
        if let Err(e) = tcp.set_nodelay(true) {
            tracing::debug!("TCP_NODELAY not set on an accepted connection: {e}");
        }
    });
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await
}

/// Resolves when the process receives SIGINT (Ctrl-C) or SIGTERM, so the server can shut down
/// gracefully (drain in-flight requests) and the store can be flushed before exit. Without an
/// explicit handler the default signal disposition kills the process immediately, skipping the
/// flush — the exact failure mode that corrupted the RocksDB store as "SST ahead of WALs".
async fn shutdown_signal() {
    use tokio::signal;
    let ctrl_c = async {
        if let Err(e) = signal::ctrl_c().await {
            tracing::error!("failed to install Ctrl-C handler: {e}");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match signal::unix::signal(signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(e) => {
                tracing::error!("failed to install SIGTERM handler: {e}");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

#[cfg(test)]
mod panic_safety_net_tests {
    //! Regression test for the panic safety net wired into [`build_router`]: a
    //! panic inside a handler must surface as a clean `500` produced by
    //! [`handle_request_panic`], never as an unwound (reset) connection.
    //!
    //! NB: the default panic hook still prints a "thread '…' panicked" line to
    //! stderr when the panic is caught — that output is expected here and is not
    //! a test failure.
    use super::handle_request_panic;
    use axum::body::Body;
    use axum::http::{header, Request, StatusCode};
    use axum::routing::get;
    use axum::Router;
    use http_body_util::BodyExt as _;
    use tower::ServiceExt as _; // for `oneshot`

    async fn always_panics() -> axum::response::Response {
        panic!("simulated handler panic");
    }

    #[tokio::test]
    async fn handler_panic_becomes_clean_500() {
        let app = Router::new().route("/boom", get(always_panics)).layer(
            tower_http::catch_panic::CatchPanicLayer::custom(handle_request_panic),
        );

        let resp = app
            .oneshot(Request::builder().uri("/boom").body(Body::empty()).unwrap())
            .await
            // The panic must be caught: the service resolves to a response rather
            // than propagating the unwind to the caller (the connection task).
            .expect("service resolved to a response");

        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("text/plain; charset=utf-8"),
        );

        let body = resp.into_body().collect().await.unwrap().to_bytes();
        // Generic message only — the panic payload is never leaked to the client.
        assert_eq!(body.as_ref(), b"Internal server error");
    }
}

/// Where backups go: `OTS_BACKUP_DIR`, else `<data-dir>/backups`. The default used
/// to be the *relative* `data/backups`, resolved against the working directory
/// — in the Docker image that is `/app`, root-owned and read-only for the
/// service user, so unattended backups were silently disabled on every
/// default deployment ("backup: disabled — init failed: create backup dir").
///
/// The one place `OTS_BACKUP_DIR` is read (main.rs passes the result on): an
/// empty or blank value counts as unset everywhere.
pub fn default_backup_dir(data_dir: &std::path::Path) -> std::path::PathBuf {
    crate::config::BACKUP_DIR
        .get()
        .unwrap_or_else(|| data_dir.join("backups"))
}

#[cfg(test)]
mod backup_dir_tests {
    #[test]
    fn backup_dir_defaults_under_the_data_dir() {
        use std::path::{Path, PathBuf};
        std::env::remove_var("OTS_BACKUP_DIR");
        let d = super::default_backup_dir(Path::new("/data"));
        assert_eq!(d, PathBuf::from("/data/backups"));
        std::env::set_var("OTS_BACKUP_DIR", "/mnt/backups");
        assert_eq!(
            super::default_backup_dir(Path::new("/data")),
            PathBuf::from("/mnt/backups")
        );
        // Empty and blank mean unset, for every reader (they used to be the
        // working directory for restore and store recovery).
        for blank in ["", "  "] {
            std::env::set_var("OTS_BACKUP_DIR", blank);
            assert_eq!(
                super::default_backup_dir(Path::new("/data")),
                PathBuf::from("/data/backups")
            );
        }
        std::env::remove_var("OTS_BACKUP_DIR");
    }
}

/// Request-body limit for RDF uploads (Graph Store writes, bulk imports):
/// `OTS_MAX_UPLOAD_BYTES` when set, else `default_mb` MiB. Uploads are buffered and
/// parsed into a temporary store before they replace anything, so the limit
/// bounds memory as well as wire size; the 50 MB the Graph Store routes used
/// to have rejected a 226 MB dataset that loaded fine in five appends.
fn upload_limit_bytes(default_mb: usize) -> usize {
    match crate::config::MAX_UPLOAD_BYTES.get() {
        Some(bytes) => usize::try_from(bytes).unwrap_or(usize::MAX),
        None => default_mb.saturating_mul(1024 * 1024),
    }
}

/// What the boot seed did, so the caller and its tests can tell the difference
/// between "seeded" and "deliberately did not".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootSeed {
    /// The chain ran (it is idempotent, so this covers "was already seeded").
    Ran,
    /// This node keeps its store read-only, so there was nothing to seed.
    SkippedReadOnly,
}

/// The boot-time migration and seed chain: the Studio's meta-shapes, the
/// per-standard shape graphs, the bundled demo organisation and its data, any
/// operator seed bundle, the standard vocabularies, the dataset-metadata
/// reconciliation and audit, and the built-in documentation.
///
/// **A follower does not run it.** Every one of those writes is refused on a
/// node that keeps its store read-only, and every refusal was logged as a
/// warning — so a follower's first boot printed a wall of warnings describing
/// a node working exactly as designed, with nothing to distinguish them from a
/// real fault. Skipping loses nothing: the same graphs arrive from the leader,
/// and a follower's identity database is replaced wholesale by the leader's
/// snapshot, so anything seeded locally would be overwritten at the first
/// catch-up anyway.
///
/// Sequential on purpose, and spawned rather than awaited by the caller: the
/// migration and the demo seed write the same SQLite identity database and the
/// same RDF store, and running them concurrently produced "database is locked"
/// contention and a boot deadlock that left the public demo datasets
/// half-seeded.
pub fn run_boot_seed(
    seed_state: &AppState,
    base: &str,
    seed_dir: Option<&std::path::Path>,
) -> BootSeed {
    if seed_state.store.replication().read_only() {
        tracing::info!(
            "boot seed skipped: this node replicates a leader and keeps its \
             store read-only; its shapes, demo data, vocabularies and docs \
             arrive from the leader"
        );
        return BootSeed::SkippedReadOnly;
    }
    let store = &seed_state.store;
    let auth = &seed_state.auth_db;
    // 0. The LDP root ACL, once (`OTS_LDP_ROOT_ACL`): today's behaviour written
    // where an admin can change it (`docs/ldp.md`, "Access control"). The
    // first LDP request seeds it too, should it arrive before this runs.
    #[cfg(feature = "ldp")]
    {
        use crate::ldp::wac;
        match wac::seed_root_acl_if_missing(store, base) {
            Ok(Some(policy)) => tracing::info!(
                policy = policy.label(),
                "ldp: seeded the root ACL at {base}/ldp/.acl"
            ),
            Ok(None) => {}
            Err(e) => tracing::warn!("ldp: seeding the root ACL failed: {e}"),
        }
        let open = wac::root_acl_is_open(store, base).unwrap_or(false);
        if open && crate::config::LDP_ROOT_ACL.get() == "owners" {
            // The root ACL is seeded once; the setting does not rewrite it.
            tracing::warn!(
                "ldp: OTS_LDP_ROOT_ACL=owners, but the root ACL seeded on an earlier start is open: \
                 every signed-in user may write under /ldp/. Tighten it with PUT \
                 {base}/ldp/.acl (see docs/ldp.md)"
            );
        } else if open {
            tracing::info!(
                "ldp: the root ACL is open: every signed-in user may read, write and append \
                 under /ldp/; tighten it with PUT {base}/ldp/.acl (see docs/ldp.md)"
            );
        }
    }
    // 1. SHACL Studio meta-shapes, legacy shape import, per-standard shapes.
    if let Err(e) = crate::shacl_studio::seed::seed_shacl_shacl(store, auth) {
        tracing::warn!("shacl_studio: SHACL-SHACL seed failed: {e}");
    }
    if let Err(e) = crate::shacl_studio::seed::seed_skos_integrity(store, auth) {
        tracing::warn!("shacl_studio: SKOS integrity seed failed: {e}");
    }
    // Registrations of model-registry graphs made before the dataset graph
    // gate refused them go first, so the Library adoptions below no longer
    // treat those graphs as a dataset's (runs once; see the function).
    match crate::auth::dataset_graph::release_model_registry_claims(store, auth, base) {
        Ok(0) => {}
        Ok(n) => tracing::warn!(
            "released {n} dataset claim(s) on model-registry graphs made before they were refused"
        ),
        Err(e) => tracing::warn!("releasing dataset claims on model-registry graphs failed: {e}"),
    }
    if let Err(e) = crate::shacl_studio::migrate::migrate_legacy(store, auth, base) {
        tracing::warn!("shacl_studio: legacy migration failed: {e}");
    }
    // Self-healing: adopt every dataset's shapes graph(s) — configured
    // `shapes_graph_iri` or shapes-role dataset graphs — into the Studio
    // Library and bind them in the validation layer (idempotent).
    crate::shacl_studio::migrate::backfill_dataset_shapes(seed_state);
    if let Err(e) = crate::shacl_studio::seed_standards::seed_standards(store, auth) {
        tracing::warn!("shacl_studio: standards seed failed: {e}");
    }
    // 2. Dataset-structure governance shapes (must exist before the audit).
    let _ = crate::auth::dataset_audit::seed_dataset_structure_shapes(store, auth);
    // 3. Bundled public demo org + datasets + graph data + saved queries.
    //    Idempotent and self-healing: back-fills any registered-but-empty
    //    public demo graph left behind by an earlier interrupted seed.
    crate::saved_queries::seed::seed_open_triplestore(seed_state);
    // 3b. Operator-supplied seed bundles (--seed-dir / OTS_SEED_DIR), if any —
    //     same idempotent/fail-soft engine as the reference bundle above.
    //     Sequenced here (not a separate spawn) for the same reason the
    //     demo seed is: concurrent writers to the same SQLite identity DB
    //     and RDF store previously produced boot-time lock contention.
    if let Some(dir) = seed_dir {
        crate::seed_bundles::load_seed_dir(seed_state, dir);
    }
    // 4. Standard RDF vocabularies into the model registry.
    crate::data_models::seed_vocab::seed_standard_vocabularies(seed_state);
    // 4b. A copy the registry calls unchanged that no longer is — a write whose
    //     re-check a crash cut short — is labelled before it is served as such.
    if crate::data_models::write_guard::reverify_checked_copies(&seed_state.store) > 0 {
        seed_state.mark_vocab_registry_dirty();
    }
    // 5. Canonical dataset-metadata IRIs, then audit/repair — datasets exist now.
    crate::auth::dataset_graph::reconcile_all_dataset_metadata(store, &seed_state.base_url, auth);
    // 5b. Model/Vocabulary/Instance reframe: reclassify stored property
    //     graphs (model→vocabulary) and rewrite legacy …/ontology/ IRIs to …/ns#.
    crate::auth::dataset_graph::migrate_model_vocabulary_reframe(store, &seed_state.base_url, auth);
    if let Err(e) = crate::auth::dataset_audit::audit_dataset_metadata(store, auth, base) {
        tracing::warn!("dataset metadata audit failed: {e}");
    }
    // 6. Built-in documentation pages (idempotent; preserves user edits).
    if let Err(e) = crate::docs::seed_builtin_docs(auth) {
        tracing::warn!("docs seed failed: {e}");
    }
    BootSeed::Ran
}
