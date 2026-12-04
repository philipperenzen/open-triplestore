use axum::{
    extract::{Extension, Multipart, Path, Query, State},
    http::{
        header::{CONTENT_TYPE, SET_COOKIE},
        HeaderMap, StatusCode,
    },
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::ToSchema;

use super::audit::{self, AuditEventBuilder, AuditEventType, AuditLogger, AuditOutcome};
use super::authz;
use super::db::AuthDb;
use super::jwt::{self, hash_token, JwtConfig};
use super::middleware::AuthenticatedUser;
use super::models::*;
use super::password;
use super::{dataset_graph, secret, totp, user_graph, validate};
use crate::server::client_ip::ClientIp;
use crate::server::{AppState, CookieConfig};

/// Runtime admin toggle (app_settings key): allow public self-registration of
/// low-privilege `guest` accounts while normal registration is closed. Default off.
pub const GUEST_SELF_REGISTRATION_SETTING: &str = "guest_self_registration";
/// `users.deactivated_reason` stamped when the toggle is switched OFF: these
/// accounts auto-reactivate when it comes back on.
pub const GUEST_DISABLED_REASON: &str = "guest_disabled";
/// What a disabled guest is told at sign-in / introspection — client apps
/// surface this text verbatim.
pub const GUEST_DISABLED_MESSAGE: &str = "Guest access has been disabled by the administrator";

/// How a public registration attempt is handled (see `register`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistrationDecision {
    /// Normal open registration (or the very first, bootstrap account).
    Open,
    /// Normal registration closed, but the guest toggle admits `guest` accounts.
    GuestOnly,
    /// No public registration at all.
    Closed,
}

/// Pure decision: `disabled` = `OTS_REGISTRATION_ENABLED` is off, `existing_users` =
/// current account count (the first account always registers — bootstrap),
/// `guest_toggle` = the runtime guest_self_registration setting.
pub fn decide_registration(
    disabled: bool,
    existing_users: i64,
    guest_toggle: bool,
) -> RegistrationDecision {
    if !disabled || existing_users == 0 {
        return RegistrationDecision::Open;
    }
    if guest_toggle {
        return RegistrationDecision::GuestOnly;
    }
    RegistrationDecision::Closed
}

/// Lifetime of email-verification and change-email links.
pub(crate) const EMAIL_TOKEN_TTL_HOURS: i64 = 24;
/// Lifetime of password-reset links.
const RESET_TOKEN_TTL_MINUTES: i64 = 60;
/// Minimum seconds between two emails of the same kind to one account.
const EMAIL_RESEND_THROTTLE_SECS: i64 = 600;
/// Number of single-use 2FA recovery codes issued on enablement.
const RECOVERY_CODE_COUNT: usize = 10;
/// Issuer label shown in authenticator apps.
const TOTP_ISSUER: &str = "Open Triplestore";

/// True when password logins require a verified email address
/// (`OTS_LOGIN_EMAIL_VERIFICATION_ENABLED=1`). Off by default so existing deployments
/// and local development keep working without an SMTP relay.
pub(crate) fn require_verified_email() -> bool {
    crate::config::LOGIN_EMAIL_VERIFICATION_ENABLED.get()
}

// ─── Request / Response types ─────────────────────────────────────────────────

#[derive(Debug, Deserialize, ToSchema)]
pub struct RegisterRequest {
    pub username: String,
    pub email: String,
    pub password: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AuthResponse {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: u64,
    pub user: UserResponse,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UserResponse {
    pub id: String,
    pub username: String,
    pub email: String,
    /// Whether ownership of `email` has been confirmed.
    pub email_verified: bool,
    /// Whether TOTP two-factor login is active.
    pub totp_enabled: bool,
    /// A requested new email address awaiting confirmation, if any.
    /// Populated only by GET /api/auth/me.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email_pending: Option<String>,
    pub role: SystemRole,
    pub is_active: bool,
    pub is_public: bool,
    pub can_publish: bool,
    pub avatar_key: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    // FOAF / VCARD profile fields
    pub display_name: Option<String>,
    pub bio: Option<String>,
    pub website: Option<String>,
    pub phone: Option<String>,
    pub organization: Option<String>,
}

impl From<User> for UserResponse {
    fn from(u: User) -> Self {
        Self {
            id: u.id,
            username: u.username,
            email: u.email,
            email_verified: u.email_verified,
            totp_enabled: u.totp_enabled,
            email_pending: None,
            role: u.role,
            is_active: u.is_active,
            is_public: u.is_public,
            can_publish: u.can_publish,
            avatar_key: u.avatar_key,
            created_at: u.created_at,
            updated_at: u.updated_at,
            display_name: u.display_name,
            bio: u.bio,
            website: u.website,
            phone: u.phone,
            organization: u.organization,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateProfileRequest {
    pub username: Option<String>,
    pub email: Option<String>,
    // FOAF / VCARD profile fields
    pub display_name: Option<String>,
    pub bio: Option<String>,
    pub website: Option<String>,
    pub phone: Option<String>,
    pub organization: Option<String>,
    pub is_public: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct RefreshRequest {
    pub refresh_token: String,
}

// ─── Account recovery / verification / 2FA request types ─────────────────────

#[derive(Debug, Deserialize, ToSchema)]
pub struct ForgotPasswordRequest {
    /// Username or email address.
    pub identifier: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ForgotUsernameRequest {
    pub email: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ResetPasswordRequest {
    pub token: String,
    pub new_password: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct VerifyEmailRequest {
    pub token: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ChangeEmailRequest {
    pub new_email: String,
    /// Current password — an email change is an account-takeover lever, so a
    /// hijacked session alone must not be enough.
    pub password: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct TotpEnableRequest {
    /// A current code from the authenticator app, proving enrollment worked.
    pub code: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct TotpDisableRequest {
    pub password: String,
    /// A current TOTP code or an unused recovery code.
    pub code: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct MfaVerifyRequest {
    /// The short-lived `mfa_token` returned by POST /api/auth/login.
    pub mfa_token: String,
    /// A TOTP code or an unused recovery code.
    pub code: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TotpSetupResponse {
    /// Base32 shared secret (for manual entry).
    pub secret: String,
    /// otpauth:// provisioning URI (rendered as a QR code by the frontend).
    pub otpauth_url: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TotpEnableResponse {
    /// Single-use recovery codes — shown exactly once.
    pub recovery_codes: Vec<String>,
}

/// Returned by POST /api/auth/login when the account has 2FA enabled: the
/// password was correct, but a code is required to finish signing in.
#[derive(Debug, Serialize, ToSchema)]
pub struct MfaRequiredResponse {
    pub mfa_required: bool,
    pub mfa_token: String,
    pub expires_in: u64,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct LogoutRequest {
    /// The refresh token to revoke; without it, the `refresh_token` cookie's.
    #[serde(default)]
    pub refresh_token: Option<String>,
}

// ─── API Token request/response types ────────────────────────────────────────

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateApiTokenRequest {
    pub name: String,
    pub scopes: Vec<String>,
    pub expires_in_days: Option<u64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ApiTokenResponse {
    pub id: String,
    pub name: String,
    pub token_prefix: String,
    pub scopes: Vec<ApiScope>,
    pub expires_at: Option<String>,
    pub last_used_at: Option<String>,
    pub created_at: String,
    pub revoked: bool,
}

impl From<ApiToken> for ApiTokenResponse {
    fn from(t: ApiToken) -> Self {
        Self {
            id: t.id,
            name: t.name,
            token_prefix: t.token_prefix,
            scopes: t.scopes,
            expires_at: t.expires_at,
            last_used_at: t.last_used_at,
            created_at: t.created_at,
            revoked: t.revoked,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ApiTokenCreatedResponse {
    pub token: String,
    pub id: String,
    pub name: String,
    pub token_prefix: String,
    pub scopes: Vec<ApiScope>,
    pub expires_at: Option<String>,
}

// ─── Admin user management request types ─────────────────────────────────────

#[derive(Debug, Deserialize, ToSchema)]
pub struct AdminCreateUserRequest {
    pub username: String,
    pub email: String,
    pub password: String,
    pub role: Option<String>,
    pub can_publish: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AdminUpdateUserRequest {
    pub email: Option<String>,
    pub role: Option<String>,
    pub is_active: Option<bool>,
    pub can_publish: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AdminResetPasswordRequest {
    pub new_password: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct PaginationParams {
    pub page: Option<i64>,
    pub limit: Option<i64>,
    pub search: Option<String>,
}

// ─── Organisation request types ───────────────────────────────────────────────

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateOrgRequest {
    pub name: String,
    pub slug: String,
    pub description: Option<String>,
    /// Optional parent organisation (`org:subOrganizationOf`).
    pub parent_org_id: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateOrgRequest {
    pub name: String,
    pub description: Option<String>,
    /// `foaf:homepage` — primary web page IRI/URL.
    pub homepage: Option<String>,
    /// `dct:identifier` — official identifier (KVK, LEI, company registration…).
    pub identifier: Option<String>,
    /// Contact name → `vcard:fn`.
    pub contact_name: Option<String>,
    /// Contact e-mail → `vcard:hasEmail`.
    pub contact_email: Option<String>,
    /// Contact URL → `vcard:hasURL`.
    pub contact_url: Option<String>,
    /// RDF type suffix: `"Organization"` | `"FormalOrganization"` | `"OrganizationalUnit"`.
    pub org_type: Option<String>,
    /// Parent organisation (`org:subOrganizationOf`). Empty string or null clears it.
    pub parent_org_id: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AddMemberRequest {
    pub user_id: String,
    pub role: String,
}

// ─── Group request types ──────────────────────────────────────────────────────

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateGroupRequest {
    pub name: String,
    pub parent_group_id: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateGroupRequest {
    pub name: String,
    pub parent_group_id: Option<String>,
}

// ─── Dataset response type ───────────────────────────────────────────────────

/// Dataset with caller's write permission flag, used in GET responses.
#[derive(Debug, serde::Serialize)]
pub struct DatasetView {
    #[serde(flatten)]
    pub dataset: crate::auth::models::Dataset,
    /// Canonical dataset IRI (`{base_url}/dataset/{id}`). Clients mint graph IRIs
    /// for this dataset under `{dataset_iri}/...`; the bulk-import write boundary
    /// only admits targets registered to the dataset or under this namespace.
    pub dataset_iri: String,
    pub can_write: bool,
    /// Whether the caller can manage this dataset's settings and access grants.
    pub can_manage: bool,
    /// The caller's effective role on this dataset (viewer | editor | admin),
    /// or null for an anonymous/no-access caller.
    pub effective_role: Option<crate::auth::models::ResourceRole>,
    /// Distinct roles across this dataset's registered graphs (e.g. a dataset
    /// holding a model + vocabulary + instances reports all three). Empty when
    /// no graph has a role tag yet.
    #[serde(default)]
    pub roles: Vec<crate::auth::models::GraphKind>,
    /// See [`DatasetRecord::shapes_graph_withheld`].
    pub shapes_graph_withheld: bool,
}

/// A stored dataset as one of its readers is served it ([`record_for_reader`]).
#[derive(Debug, serde::Serialize)]
pub struct DatasetRecord {
    #[serde(flatten)]
    pub dataset: Dataset,
    /// The dataset is configured with a shapes graph the caller may not read:
    /// `shapes_graph_iri` is `null` all the same, and the graph still gates
    /// writes when `shacl_on_write` is set. Lets a client tell "no shapes
    /// graph" from "one you may not read" (which `GET …/shapes` already tells
    /// by its 404 message) instead of offering to link one over it.
    pub shapes_graph_withheld: bool,
}

/// A dataset record as one of its readers is served it: without the shapes
/// graph it is configured with (`shapes_graph_iri` served as `null`, and
/// `shapes_graph_withheld` set) when `withheld` says the reader may not be
/// told of that graph. That is a graph some dataset holds as private that the
/// reader may not read by the `/sparql` rule
/// ([`crate::auth::acl::private_graph_withheld`]): the dataset's own private
/// graph for its viewers and anonymous callers, and another dataset's private
/// graph linked here for this dataset's writers too, who need not be readers
/// of that one. Every handler that serves a stored [`Dataset`] goes through
/// this (a dataset just created has no shapes graph yet); the record names no
/// other graph.
fn record_for_reader(mut dataset: Dataset, withheld: impl FnOnce(&str) -> bool) -> DatasetRecord {
    let shapes_graph_withheld = dataset
        .shapes_graph_iri
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .is_some_and(withheld);
    if shapes_graph_withheld {
        dataset.shapes_graph_iri = None;
    }
    DatasetRecord {
        dataset,
        shapes_graph_withheld,
    }
}

/// Whether `user` (`None`: an anonymous caller) is not to be told of
/// `graph_iri` as a dataset's shapes graph. A lookup that fails shows no one
/// to be a reader of the graph: it is withheld. An admin needs no lookup.
fn shapes_link_withheld(db: &AuthDb, user: Option<&AuthenticatedUser>, graph_iri: &str) -> bool {
    crate::auth::acl::private_graph_withheld(db, user, graph_iri).unwrap_or_else(|e| {
        tracing::warn!("private graph flags unreadable, shapes graph withheld: {e}");
        true
    })
}

// ─── Dataset request types ────────────────────────────────────────────────────

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateDatasetRequest {
    pub name: String,
    pub description: Option<String>,
    pub owner_type: String,
    pub owner_id: String,
    pub visibility: Option<String>,
    #[serde(alias = "conforms_to_ontology")]
    pub conforms_to_model: Option<String>,
    pub conforms_to_version: Option<String>,
    /// Optional role classification: "instances" | "model" | "vocabulary" | "shapes" | "domain-values" | "linkset" | "provenance" | "catalog" | "entailment" | "system"
    pub graph_role: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateDatasetRequest {
    pub name: String,
    pub description: Option<String>,
    pub visibility: String,
    #[serde(alias = "conforms_to_ontology")]
    pub conforms_to_model: Option<String>,
    pub conforms_to_version: Option<String>,
    // DCAT / ADMS / VoID metadata
    pub license: Option<String>,
    /// IRI array serialised by the client as a JSON array (e.g. `["https://…"]`)
    pub themes: Option<Vec<String>>,
    pub keywords: Option<Vec<String>>,
    pub contact_name: Option<String>,
    pub contact_email: Option<String>,
    pub contact_url: Option<String>,
    pub adms_status: Option<String>,
    pub version_notes: Option<String>,
    pub spatial: Option<String>,
    pub landing_page: Option<String>,
    /// Start of the period the data covers (`dct:temporal`): `YYYY-MM-DD` or an
    /// RFC 3339 date-time.
    pub temporal_start: Option<String>,
    /// End of the period the data covers; same forms, not before the start.
    pub temporal_end: Option<String>,
    /// Update frequency (`dct:accrualPeriodicity`): a code of the EU frequency
    /// table (`ANNUAL`, `MONTHLY`, …) or its IRI. Stored as the IRI.
    pub accrual_periodicity: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct DatasetShaclRequest {
    pub shacl_on_write: bool,
    pub shapes_graph_iri: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct GraphIriRequest {
    pub graph_iri: String,
}

/// Parse an optional graph-role string. An unknown value is a 400: it used to
/// fold to `None`, so a typo (or a role the server did not know yet) silently
/// CLEARED the graph's role with a 200.
fn parse_graph_role(raw: Option<&str>) -> Result<Option<GraphKind>, (StatusCode, String)> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(r) => GraphKind::from_str(r).map(Some).ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                format!(
                    "unknown graph role '{r}'; expected one of {}",
                    GraphKind::ALL
                        .iter()
                        .map(|k| k.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )
        }),
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct PatchDatasetGraphRoleRequest {
    pub graph_iri: String,
    pub graph_role: Option<String>,
    /// When present, sets the graph's privacy flag. Omitted leaves it unchanged.
    pub private: Option<bool>,
}

// ─── Service request types ────────────────────────────────────────────────────

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateServiceRequest {
    pub name: String,
    pub slug: String,
    pub description: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateServiceRequest {
    pub name: String,
    pub description: Option<String>,
    /// `false` switches the service's SPARQL endpoint off (404 to every caller
    /// until reactivated); omitted leaves it unchanged.
    pub is_active: Option<bool>,
}

// ─── Token helpers ───────────────────────────────────────────────────────────

/// The path prefix a reverse proxy serves this instance under, from the
/// `X-Forwarded-Prefix` request header (Traefik's `StripPrefix` middleware sets
/// it; nginx needs `proxy_set_header X-Forwarded-Prefix /ots;`), or `""` when
/// there is none. See docs/operations.md, "Serving under a path prefix".
///
/// The browser sees `/ots/api/auth/refresh` where this server sees
/// `/api/auth/refresh`, so a cookie scoped to `Path=/api/auth` would never be
/// sent back: the session would end at the first access-token expiry. Only a
/// plain path is accepted (`/ots`, `/tools/ots`: unreserved characters, no
/// empty, `.` or `..` segment); anything else counts as no prefix, so the header
/// can never inject cookie attributes. The value only scopes the requester's
/// own cookies, so it needs no proxy allowlist.
pub(crate) fn forwarded_prefix(headers: &HeaderMap) -> String {
    let Some(raw) = headers
        .get("x-forwarded-prefix")
        .and_then(|v| v.to_str().ok())
    else {
        return String::new();
    };
    let p = raw.split(',').next().unwrap_or("").trim();
    let p = p.trim_end_matches('/');
    let plain = p.len() > 1
        && p.len() <= 256
        && p.starts_with('/')
        && p[1..].split('/').all(|seg| {
            !seg.is_empty()
                && seg != "."
                && seg != ".."
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
        });
    if plain {
        p.to_string()
    } else {
        String::new()
    }
}

/// A cookie `Path` for `path` (an absolute path on this server) under the
/// proxy prefix: `/` → `/ots`, `/api/auth` → `/ots/api/auth`.
pub(crate) fn cookie_path(prefix: &str, path: &str) -> String {
    match (prefix.is_empty(), path) {
        (true, _) => path.to_string(),
        (false, "/") => prefix.to_string(),
        (false, _) => format!("{prefix}{path}"),
    }
}

/// Build `Set-Cookie` headers for access and refresh tokens (M-2: HttpOnly
/// cookies), scoped below `prefix` (see [`forwarded_prefix`]).
pub(crate) fn auth_cookie_headers(
    access_token: &str,
    refresh_token: &str,
    access_expiry_secs: u64,
    refresh_expiry_secs: u64,
    secure: bool,
    prefix: &str,
) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let secure_attr = if secure { "; Secure" } else { "" };
    let access_cookie = format!(
        "access_token={}; HttpOnly; SameSite=Strict; Path={}; Max-Age={}{}",
        access_token,
        cookie_path(prefix, "/"),
        access_expiry_secs,
        secure_attr
    );
    let refresh_cookie = format!(
        "refresh_token={}; HttpOnly; SameSite=Strict; Path={}; Max-Age={}{}",
        refresh_token,
        cookie_path(prefix, "/api/auth"),
        refresh_expiry_secs,
        secure_attr
    );
    if let (Ok(a), Ok(r)) = (
        axum::http::HeaderValue::from_str(&access_cookie),
        axum::http::HeaderValue::from_str(&refresh_cookie),
    ) {
        headers.append(SET_COOKIE, a);
        headers.append(SET_COOKIE, r);
    }
    headers
}

/// Build `Set-Cookie` headers that clear access and refresh tokens on logout
/// (same `Path`s as [`auth_cookie_headers`], or the browser keeps them).
pub(crate) fn clear_auth_cookie_headers(secure: bool, prefix: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let secure_attr = if secure { "; Secure" } else { "" };
    for (name, path) in &[("access_token", "/"), ("refresh_token", "/api/auth")] {
        let val = format!(
            "{}=; HttpOnly; SameSite=Strict; Path={}; Max-Age=0{}",
            name,
            cookie_path(prefix, path),
            secure_attr
        );
        if let Ok(v) = axum::http::HeaderValue::from_str(&val) {
            headers.append(SET_COOKIE, v);
        }
    }
    headers
}

/// Mint an access+refresh token pair and persist the refresh token's hash under
/// `family_id` (the session/rotation chain it belongs to). A fresh login passes a
/// brand-new family id; a rotation passes the family of the token being rotated,
/// so every token from one login shares a family and reuse-detection can be scoped
/// to that single session.
pub(crate) fn issue_tokens(
    jwt_config: &JwtConfig,
    auth_db: &AuthDb,
    user: &User,
    family_id: &str,
) -> Result<(String, String, u64), (StatusCode, String)> {
    let access_token =
        jwt::issue_access_token(jwt_config, &user.id, &user.username, user.role.as_str())
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let refresh_token =
        jwt::issue_refresh_token(jwt_config, &user.id, &user.username, user.role.as_str())
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Store refresh token hash in DB
    let refresh_hash = hash_token(&refresh_token);
    let refresh_id = uuid::Uuid::new_v4().to_string();
    let expires_at =
        chrono::Utc::now() + chrono::Duration::days(jwt_config.refresh_expiry_days as i64);
    auth_db
        .create_refresh_token(
            &refresh_id,
            &user.id,
            &refresh_hash,
            &expires_at.to_rfc3339(),
            family_id,
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let expires_in = jwt_config.access_expiry_secs;
    Ok((access_token, refresh_token, expires_in))
}

/// Window during which a just-rotated refresh token may still be replayed by a
/// legitimate client (a second tab / the browser session-restore herd that hasn't
/// observed the new cookie yet) without being treated as token theft.
const REFRESH_ROTATION_GRACE_SECS: i64 = 30;

/// True if `created_at` (RFC 3339) is within the rotation grace window of now.
fn within_rotation_grace(created_at: &str) -> bool {
    chrono::DateTime::parse_from_rfc3339(created_at)
        .map(|t| {
            (chrono::Utc::now() - t.with_timezone(&chrono::Utc)).num_seconds()
                <= REFRESH_ROTATION_GRACE_SECS
        })
        .unwrap_or(false)
}

// ─── Linked-data graph helpers ────────────────────────────────────────────────

/// Best-effort: (re)write the DCAT metadata named graph for `dataset_id`.
/// Silently ignores any error so callers never abort on a metadata failure.
fn refresh_dataset_metadata(state: &AppState, dataset_id: &str) {
    if let Ok(Some(ds)) = state.auth_db.get_dataset(dataset_id) {
        let entries = state
            .auth_db
            .list_dataset_graph_entries(dataset_id)
            .unwrap_or_default();
        dataset_graph::write_dataset_metadata_graph(&state.store, &state.base_url, &ds, &entries);
    }
}

/// Best-effort: (re)write the organisation knowledge graph for `org_id`,
/// including its `org:hasSubOrganization` links to direct children.
fn refresh_org_metadata(state: &AppState, org_id: &str) {
    if let Ok(Some(org)) = state.auth_db.get_organisation(org_id) {
        let children = state
            .auth_db
            .list_child_organisations(org_id)
            .unwrap_or_default();
        crate::auth::org_graph::write_org_metadata_graph(
            &state.store,
            &state.base_url,
            &org,
            &children,
        );
    }
}

// ─── Auth handlers ────────────────────────────────────────────────────────────

/// POST /api/auth/register
pub async fn register(
    State(db): State<Arc<AuthDb>>,
    State(jwt_config): State<Arc<JwtConfig>>,
    State(state): State<AppState>,
    State(cookie_config): State<CookieConfig>,
    headers: HeaderMap,
    Json(req): Json<RegisterRequest>,
) -> Result<Response, (StatusCode, String)> {
    validate::validate_username(&req.username)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    validate::validate_password(&req.password)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let email = req.email.trim().to_string();
    validate::validate_email(&email).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;

    // Operators can close open self-registration with OTS_REGISTRATION_ENABLED=false
    // (the production default; a runtime setting an admin can change)
    // (provision users out-of-band instead). The very FIRST account is still allowed
    // so a fresh instance can be bootstrapped through the UI; thereafter registration
    // is closed. This prevents an attacker on an exposed fresh deployment from
    // racing to claim the first-user super_admin once the operator has locked it.
    //
    // Guest tier: with normal registration closed, the runtime-changeable admin
    // toggle `guest_self_registration` (default OFF) may still open a low-privilege
    // path — public registration then creates `guest` accounts (no publish/design/
    // admin rights; client apps decide what guests may fill).
    let registration_disabled =
        !crate::config::runtime::get(&db, &crate::config::REGISTRATION_ENABLED);
    let existing_users = db
        .count_users()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let register_as_guest = match decide_registration(
        registration_disabled,
        existing_users,
        db.app_setting_bool(GUEST_SELF_REGISTRATION_SETTING, false),
    ) {
        RegistrationDecision::Open => false,
        RegistrationDecision::GuestOnly => true,
        RegistrationDecision::Closed => {
            return Err((
                StatusCode::FORBIDDEN,
                "Self-registration is disabled".to_string(),
            ))
        }
    };

    // Check if username already exists
    if db
        .get_user_by_username(&req.username)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .is_some()
    {
        return Err((StatusCode::CONFLICT, "Username already taken".to_string()));
    }
    // Pre-check the email too: the column is UNIQUE, and a constraint violation
    // would surface as an opaque 500 instead of a clean 409.
    if db
        .get_user_by_email(&email)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .is_some()
    {
        return Err((StatusCode::CONFLICT, "Email already in use".to_string()));
    }

    let hash = password::hash_password(&req.password)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // First user gets super_admin; guest-path registrations get guest; all others user.
    let role = if db.count_users().unwrap_or(0) == 0 {
        SystemRole::SuperAdmin
    } else if register_as_guest {
        SystemRole::Guest
    } else {
        SystemRole::User
    };

    let id = uuid::Uuid::new_v4().to_string();
    let user = db
        .create_user(&id, &req.username, &email, &hash, role)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Send the email-verification link (best-effort; logged when SMTP is not
    // configured). Failures never block registration.
    match issue_email_token(
        &db,
        &user.id,
        "verify_email",
        None,
        EMAIL_TOKEN_TTL_HOURS * 60,
    ) {
        Ok(token) => state
            .mailer
            .send_verification_email(&user.email, &user.username, &token),
        Err(e) => tracing::warn!("register: could not issue verification token: {e}"),
    }

    // Write the FOAF/VCARD profile named graph for the new user.
    user_graph::write_user_profile_graph(&state.store, &state.base_url, &user);

    // First-admin bootstrap: the startup seed creates the org and its public data
    // on first boot, but defers content that must be attributed to a user
    // (saved-query services, the IFC demo, org membership) until an admin exists.
    // This is the moment the first admin appears, so kick off the (idempotent)
    // reseed now to back-fill that content instead of waiting for the next restart.
    if matches!(role, SystemRole::SuperAdmin) {
        let seed_state = state.clone();
        tokio::task::spawn_blocking(move || {
            crate::saved_queries::seed::seed_open_triplestore(&seed_state)
        });
    }

    // When verified email is required for login, registration must not hand
    // out a session either — the account first has to confirm its inbox.
    if require_verified_email() && !matches!(role, SystemRole::SuperAdmin) {
        return Ok((
            StatusCode::CREATED,
            Json(serde_json::json!({
                "verification_required": true,
                "user": UserResponse::from(user),
            })),
        )
            .into_response());
    }

    // Registration auto-logs the new user in — a fresh session family.
    let family_id = uuid::Uuid::new_v4().to_string();
    let (access_token, refresh_token, expires_in) =
        issue_tokens(&jwt_config, &db, &user, &family_id)?;

    let cookie_headers = auth_cookie_headers(
        &access_token,
        &refresh_token,
        expires_in,
        jwt_config.refresh_expiry_days * 86400,
        cookie_config.secure,
        &forwarded_prefix(&headers),
    );

    Ok((
        StatusCode::CREATED,
        cookie_headers,
        Json(AuthResponse {
            access_token,
            refresh_token,
            expires_in,
            user: user.into(),
        }),
    )
        .into_response())
}

/// Mint a single-use email action token: random 256-bit value, stored hashed.
/// Outstanding tokens of the same kind are voided first (newest link wins).
/// Returns the raw token for inclusion in the email link.
pub(crate) fn issue_email_token(
    db: &AuthDb,
    user_id: &str,
    kind: &str,
    new_email: Option<&str>,
    ttl_minutes: i64,
) -> anyhow::Result<String> {
    use rand::Rng;
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let token = base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, bytes);

    db.invalidate_email_tokens(user_id, kind)?;
    let expires_at = (chrono::Utc::now() + chrono::Duration::minutes(ttl_minutes)).to_rfc3339();
    db.create_email_token(
        &uuid::Uuid::new_v4().to_string(),
        user_id,
        kind,
        &hash_token(&token),
        new_email,
        &expires_at,
    )?;
    Ok(token)
}

/// Per-account resend throttle: true when a still-valid token of `kind` was
/// minted within the last [`EMAIL_RESEND_THROTTLE_SECS`].
pub(crate) fn email_recently_sent(db: &AuthDb, user_id: &str, kind: &str) -> bool {
    db.latest_email_token_created_at(user_id, kind)
        .ok()
        .flatten()
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(&t).ok())
        .map(|t| {
            (chrono::Utc::now() - t.with_timezone(&chrono::Utc)).num_seconds()
                < EMAIL_RESEND_THROTTLE_SECS
        })
        .unwrap_or(false)
}

/// A fixed, valid Argon2id hash used to equalize login timing for unknown
/// usernames. Verifying a submitted password against this (always-failing) hash
/// costs the same as verifying against a real user's hash, so an attacker cannot
/// distinguish "no such user" from "wrong password" by response latency.
fn dummy_password_hash() -> &'static str {
    static DUMMY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    DUMMY.get_or_init(|| {
        password::hash_password("argon2-timing-equalization-placeholder").unwrap_or_default()
    })
}

/// POST /api/auth/login
#[allow(clippy::too_many_arguments)] // axum extractors, one per capability
pub async fn login(
    State(db): State<Arc<AuthDb>>,
    State(jwt_config): State<Arc<JwtConfig>>,
    State(audit_log): State<Arc<AuditLogger>>,
    State(cookie_config): State<CookieConfig>,
    State(state): State<AppState>,
    client_ip: ClientIp,
    headers: HeaderMap,
    Json(req): Json<LoginRequest>,
) -> Result<Response, (StatusCode, String)> {
    let ip = client_ip.as_string();
    let ua = audit::user_agent(&headers);
    let req_id = audit::request_id_from_headers(&headers);

    let log_failure = |username: &str, reason: &str, actor_id: Option<String>| {
        let mut b = AuditEventBuilder::new(AuditEventType::LoginFailure, AuditOutcome::Failure)
            .actor_username(username.to_string())
            .details(serde_json::json!({ "reason": reason }));
        b.actor_id = actor_id;
        b.ip_address = ip.clone();
        b.user_agent = ua.clone();
        b.request_id = req_id.clone();
        audit_log.log(b);
    };

    // Per-account lockout (independent of the per-IP rate limiter) — blocks
    // distributed credential-stuffing against one username. Keyed by the submitted
    // username, checked before any work; returns the same generic message so lock
    // state isn't revealed to a third party.
    if db.is_login_locked(&req.username).unwrap_or(false) {
        log_failure(&req.username, "account_locked", None);
        return Err((StatusCode::UNAUTHORIZED, "Invalid credentials".to_string()));
    }

    let user = match db
        .get_user_by_username(&req.username)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        Some(u) => u,
        None => {
            // Run a real Argon2 verify against a dummy hash so the unknown-user
            // path takes the same time as the wrong-password path (no timing
            // oracle for user enumeration), and return the same generic message.
            let _ = password::verify_password(&req.password, dummy_password_hash());
            let _ = db.record_login_failure(&req.username);
            log_failure(&req.username, "user_not_found", None);
            return Err((StatusCode::UNAUTHORIZED, "Invalid credentials".to_string()));
        }
    };

    // Verify the password before branching on account state, and return ONE
    // generic message for every failure (unknown user / bad password / disabled
    // account). The specific reason is recorded server-side in the audit log only,
    // so the response can't be used to enumerate accounts or their status.
    let valid = password::verify_password(&req.password, &user.password_hash)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    if !valid {
        let _ = db.record_login_failure(&req.username);
        log_failure(&user.username, "bad_password", Some(user.id.clone()));
        return Err((StatusCode::UNAUTHORIZED, "Invalid credentials".to_string()));
    }

    if !user.is_active {
        let _ = db.record_login_failure(&req.username);
        log_failure(&user.username, "account_deactivated", Some(user.id.clone()));
        // The password above already checked out, so a specific message here is
        // not an enumeration oracle (same reasoning as the verified-email gate).
        // Guests disabled by the admin's toggle get told exactly that.
        if matches!(db.deactivation_reason(&user.id), Ok(Some(ref r)) if r == GUEST_DISABLED_REASON)
        {
            return Err((StatusCode::UNAUTHORIZED, GUEST_DISABLED_MESSAGE.to_string()));
        }
        return Err((StatusCode::UNAUTHORIZED, "Invalid credentials".to_string()));
    }

    // Optional verified-email gate (OTS_LOGIN_EMAIL_VERIFICATION_ENABLED=1). The caller
    // has already proven the password, so a specific message is not an
    // enumeration oracle. A fresh link is auto-(re)sent, throttled per account.
    if require_verified_email() && !user.email_verified {
        if !email_recently_sent(&db, &user.id, "verify_email") {
            match issue_email_token(
                &db,
                &user.id,
                "verify_email",
                None,
                EMAIL_TOKEN_TTL_HOURS * 60,
            ) {
                Ok(token) => {
                    state
                        .mailer
                        .send_verification_email(&user.email, &user.username, &token)
                }
                Err(e) => tracing::warn!("login: could not issue verification token: {e}"),
            }
        }
        log_failure(&user.username, "email_not_verified", Some(user.id.clone()));
        return Err((
            StatusCode::FORBIDDEN,
            "Email address not verified. A confirmation link has been sent to your inbox."
                .to_string(),
        ));
    }

    // Two-factor: the password alone is not enough. Hand back a short-lived
    // challenge token; the session is only minted by POST /api/auth/2fa/verify.
    if user.totp_enabled {
        let mfa_token =
            jwt::issue_mfa_token(&jwt_config, &user.id, &user.username, user.role.as_str())
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        return Ok(Json(MfaRequiredResponse {
            mfa_required: true,
            mfa_token,
            expires_in: jwt::MFA_TOKEN_EXPIRY_MINUTES * 60,
        })
        .into_response());
    }

    // Successful authentication — reset the failure counter.
    let _ = db.clear_login_attempts(&req.username);

    // A fresh login starts a new session family — independent from any other
    // browser/device the user is already signed in on.
    let family_id = uuid::Uuid::new_v4().to_string();
    let (access_token, refresh_token, expires_in) =
        issue_tokens(&jwt_config, &db, &user, &family_id)?;

    {
        let mut b = AuditEventBuilder::new(AuditEventType::LoginSuccess, AuditOutcome::Success)
            .actor(&user.id, &user.username, user.role.as_str());
        b.ip_address = ip;
        b.user_agent = ua;
        b.request_id = req_id;
        audit_log.log(b);
    }

    let cookie_headers = auth_cookie_headers(
        &access_token,
        &refresh_token,
        expires_in,
        jwt_config.refresh_expiry_days * 86400,
        cookie_config.secure,
        &forwarded_prefix(&headers),
    );

    Ok((
        cookie_headers,
        Json(AuthResponse {
            access_token,
            refresh_token,
            expires_in,
            user: user.into(),
        }),
    )
        .into_response())
}

/// POST /api/auth/2fa/verify — finish a two-factor login.
///
/// Public (the caller is not signed in yet) and behind the auth rate limiter.
/// Failed codes count toward the same per-account lockout as bad passwords.
pub async fn verify_2fa(
    State(db): State<Arc<AuthDb>>,
    State(jwt_config): State<Arc<JwtConfig>>,
    State(audit_log): State<Arc<AuditLogger>>,
    State(cookie_config): State<CookieConfig>,
    client_ip: ClientIp,
    headers: HeaderMap,
    Json(req): Json<MfaVerifyRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let claims = jwt::verify_token(&jwt_config, &req.mfa_token).map_err(|_| {
        (
            StatusCode::UNAUTHORIZED,
            "Invalid or expired login".to_string(),
        )
    })?;
    if claims.token_type != "mfa" {
        return Err((
            StatusCode::UNAUTHORIZED,
            "Invalid or expired login".to_string(),
        ));
    }

    let ip = client_ip.as_string();
    let ua = audit::user_agent(&headers);
    let req_id = audit::request_id_from_headers(&headers);

    let user = db
        .get_user_by_id(&claims.sub)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| {
            (
                StatusCode::UNAUTHORIZED,
                "Invalid or expired login".to_string(),
            )
        })?;

    if !user.is_active || !user.totp_enabled {
        return Err((
            StatusCode::UNAUTHORIZED,
            "Invalid or expired login".to_string(),
        ));
    }

    // The same per-account lockout as the password step: codes are 6 digits,
    // so unthrottled guessing would be feasible.
    if db.is_login_locked(&user.username).unwrap_or(false) {
        return Err((StatusCode::UNAUTHORIZED, "Invalid code".to_string()));
    }

    let secret_enc = db
        .get_totp_secret(&user.id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| {
            (
                StatusCode::UNAUTHORIZED,
                "Invalid or expired login".to_string(),
            )
        })?;
    let secret_b32 = secret::decrypt_secret(&secret_enc, &jwt_config.secret)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Try a TOTP code first; fall back to a single-use recovery code.
    let min_step = db
        .get_totp_last_step(&user.id)
        .unwrap_or(0)
        .saturating_add(1);
    let mfa_method = if let Some(step) = totp::verify_code(&secret_b32, &req.code, min_step) {
        // Compare-and-set the replay guard: if another login just consumed
        // this step, reject this one.
        match db.try_advance_totp_step(&user.id, step) {
            Ok(true) => Some("totp"),
            _ => None,
        }
    } else {
        let normalized = req.code.trim().to_lowercase();
        match db.consume_recovery_code(&user.id, &hash_token(&normalized)) {
            Ok(true) => Some("recovery_code"),
            _ => None,
        }
    };

    let Some(mfa_method) = mfa_method else {
        let _ = db.record_login_failure(&user.username);
        let mut b = AuditEventBuilder::new(AuditEventType::LoginFailure, AuditOutcome::Failure)
            .actor_username(user.username.clone())
            .details(serde_json::json!({ "reason": "bad_2fa_code" }));
        b.actor_id = Some(user.id.clone());
        b.ip_address = ip;
        b.user_agent = ua;
        b.request_id = req_id;
        audit_log.log(b);
        return Err((StatusCode::UNAUTHORIZED, "Invalid code".to_string()));
    };

    let _ = db.clear_login_attempts(&user.username);

    let family_id = uuid::Uuid::new_v4().to_string();
    let (access_token, refresh_token, expires_in) =
        issue_tokens(&jwt_config, &db, &user, &family_id)?;

    {
        let mut b = AuditEventBuilder::new(AuditEventType::LoginSuccess, AuditOutcome::Success)
            .actor(&user.id, &user.username, user.role.as_str())
            .details(serde_json::json!({ "mfa": mfa_method }));
        b.ip_address = client_ip.as_string();
        b.user_agent = audit::user_agent(&headers);
        b.request_id = audit::request_id_from_headers(&headers);
        audit_log.log(b);
    }

    let cookie_headers = auth_cookie_headers(
        &access_token,
        &refresh_token,
        expires_in,
        jwt_config.refresh_expiry_days * 86400,
        cookie_config.secure,
        &forwarded_prefix(&headers),
    );

    Ok((
        cookie_headers,
        Json(AuthResponse {
            access_token,
            refresh_token,
            expires_in,
            user: user.into(),
        }),
    ))
}

/// POST /api/auth/refresh
pub async fn refresh(
    State(db): State<Arc<AuthDb>>,
    State(jwt_config): State<Arc<JwtConfig>>,
    State(cookie_config): State<CookieConfig>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    // Accept refresh token from JSON body OR from HttpOnly cookie (M-2)
    let refresh_token_str: String = {
        // Try JSON body first
        let body_token = if !body.is_empty() {
            serde_json::from_slice::<RefreshRequest>(&body)
                .ok()
                .map(|r| r.refresh_token)
        } else {
            None
        };
        // Fall back to cookie
        if let Some(t) = body_token {
            t
        } else {
            headers
                .get("cookie")
                .and_then(|v| v.to_str().ok())
                .and_then(|c| {
                    c.split(';')
                        .find_map(|p| p.trim().strip_prefix("refresh_token=").map(str::to_string))
                })
                .ok_or_else(|| {
                    (
                        StatusCode::UNAUTHORIZED,
                        "Missing refresh token".to_string(),
                    )
                })?
        }
    };

    // Verify the refresh JWT
    let claims = jwt::verify_token(&jwt_config, &refresh_token_str).map_err(|_| {
        (
            StatusCode::UNAUTHORIZED,
            "Invalid or expired refresh token".to_string(),
        )
    })?;

    if claims.token_type != "refresh" {
        return Err((
            StatusCode::UNAUTHORIZED,
            "Expected refresh token".to_string(),
        ));
    }

    // Check refresh token hash exists in DB
    let token_hash = hash_token(&refresh_token_str);
    let mut stored = db
        .get_refresh_token_by_hash(&token_hash)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| {
            (
                StatusCode::UNAUTHORIZED,
                "Refresh token not found".to_string(),
            )
        })?;

    if stored.revoked {
        // The presented token was already rotated away. This is EITHER a benign
        // concurrent-refresh race (a second tab / the browser session-restore herd
        // replaying the just-rotated cookie before it saw the new one) OR genuine
        // token-chain theft (RFC 6819 §5.2.2.3). We tell them apart by the family:
        //
        // - If this token's session family still has a live, recently-issued head,
        //   the session is plainly still in use, so we rotate from that head and let
        //   the caller through — no false logout for honest multi-tab clients.
        // - Otherwise the whole chain is already dead (or aged out of the grace
        //   window): treat it as reuse and revoke ONLY this session family. Crucially
        //   we do NOT revoke every token for the user — that was the old behaviour and
        //   it logged people out of all their other browsers/devices the moment one
        //   session glitched.
        let live_head = stored
            .family_id
            .as_deref()
            .and_then(|fid| db.get_active_family_head(fid).ok().flatten())
            .filter(|head| within_rotation_grace(&head.created_at));

        match live_head {
            Some(head) => {
                stored = head; // rotate from the session's current head instead
            }
            None => {
                match stored.family_id.as_deref() {
                    Some(fid) => {
                        tracing::warn!(
                            user_id = %claims.sub,
                            "refresh-token reuse detected; revoking session family"
                        );
                        let _ = db.revoke_refresh_token_family(fid);
                    }
                    None => {
                        // Legacy token with no family (pre-migration): fall back to the
                        // conservative blast radius so theft is still contained.
                        tracing::warn!(
                            user_id = %claims.sub,
                            "refresh-token reuse detected on familyless token; revoking all user tokens"
                        );
                        let _ = db.revoke_all_user_refresh_tokens(&claims.sub);
                    }
                }
                return Err((
                    StatusCode::UNAUTHORIZED,
                    "Refresh token has been revoked".to_string(),
                ));
            }
        }
    }

    // Revoke the old refresh token (rotation)
    db.revoke_refresh_token(&stored.id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Load user and check active
    let user = db
        .get_user_by_id(&claims.sub)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::UNAUTHORIZED, "User not found".to_string()))?;

    if !user.is_active {
        return Err((
            StatusCode::UNAUTHORIZED,
            "Account is deactivated".to_string(),
        ));
    }

    // Issue new token pair within the SAME session family so the whole chain stays
    // revocable as one unit. (Legacy familyless rows adopt a fresh family here.)
    let family_id = stored
        .family_id
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let (access_token, refresh_token, expires_in) =
        issue_tokens(&jwt_config, &db, &user, &family_id)?;

    let cookie_headers = auth_cookie_headers(
        &access_token,
        &refresh_token,
        expires_in,
        jwt_config.refresh_expiry_days * 86400,
        cookie_config.secure,
        &forwarded_prefix(&headers),
    );

    Ok((
        cookie_headers,
        Json(AuthResponse {
            access_token,
            refresh_token,
            expires_in,
            user: user.into(),
        }),
    ))
}

/// POST /api/auth/logout
///
/// Revokes the refresh token (from the JSON body's `refresh_token`, else the
/// HttpOnly cookie) and clears the auth cookies: `204`. For a session that a
/// SAML sign-in started, the whole refresh-token family is revoked, and when
/// the IdP has a Single Logout endpoint the answer is `200` with
/// `{"saml_logout_url": …}`, where the browser goes next to end the IdP
/// session. Access tokens already issued stay valid until they expire.
#[allow(clippy::too_many_arguments)] // axum extractors
pub async fn logout(
    State(db): State<Arc<AuthDb>>,
    State(jwt_config): State<Arc<JwtConfig>>,
    State(audit_log): State<Arc<AuditLogger>>,
    State(cookie_config): State<CookieConfig>,
    State(base_url): State<crate::server::BaseUrl>,
    client_ip: ClientIp,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<axum::response::Response, (StatusCode, String)> {
    let mut logged_actor: Option<String> = None;
    // Accept refresh token from JSON body OR from HttpOnly cookie (M-2). A
    // body without one (the SPA sends `{}` when it holds no token) falls back
    // to the cookie.
    let from_body = (!body.is_empty())
        .then(|| serde_json::from_slice::<LogoutRequest>(&body).ok())
        .flatten()
        .and_then(|r| r.refresh_token)
        .filter(|t| !t.is_empty());
    let refresh_token_str: Option<String> = from_body.or_else(|| {
        headers
            .get("cookie")
            .and_then(|v| v.to_str().ok())
            .and_then(|c| {
                c.split(';')
                    .find_map(|p| p.trim().strip_prefix("refresh_token=").map(str::to_string))
            })
    });

    // Best effort: revoke the refresh token if valid
    let mut saml_logout_url = None;
    let mut saml_session = false;
    if let Some(ref tok) = refresh_token_str {
        if let Ok(claims) = jwt::verify_token(&jwt_config, tok) {
            if claims.token_type == "refresh" {
                logged_actor = Some(claims.sub.clone());
                let token_hash = hash_token(tok);
                if let Ok(Some(stored)) = db.get_refresh_token_by_hash(&token_hash) {
                    let _ = db.revoke_refresh_token(&stored.id);
                    if let Some(family) = stored.family_id.as_deref() {
                        saml_session = matches!(db.get_saml_session(family), Ok(Some(_)));
                        match crate::auth::saml::begin_saml_logout(
                            &db,
                            family,
                            &base_url.0,
                            &jwt_config.secret,
                        ) {
                            Ok(url) => saml_logout_url = url,
                            Err(e) => tracing::warn!("SAML logout could not reach the IdP: {e:#}"),
                        }
                    }
                }
            }
        }
    }

    {
        let mut b = AuditEventBuilder::new(AuditEventType::Logout, AuditOutcome::Success);
        b.actor_id = logged_actor;
        if saml_session {
            b = b.details(serde_json::json!({
                "auth_method": "saml_slo",
                "initiated_by": "sp",
                "idp_logout": saml_logout_url.is_some(),
            }));
        }
        b.ip_address = client_ip.as_string();
        b.user_agent = audit::user_agent(&headers);
        b.request_id = audit::request_id_from_headers(&headers);
        audit_log.log(b);
    }

    let cleared = clear_auth_cookie_headers(cookie_config.secure, &forwarded_prefix(&headers));
    Ok(match saml_logout_url {
        Some(url) => (
            StatusCode::OK,
            cleared,
            Json(serde_json::json!({ "saml_logout_url": url })),
        )
            .into_response(),
        None => (StatusCode::NO_CONTENT, cleared).into_response(),
    })
}

/// GET /api/auth/me
pub async fn me(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let user = db
        .get_user_by_id(&current_user.user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "User not found".to_string()))?;

    let mut resp = UserResponse::from(user);
    resp.email_pending = db
        .pending_email_change(&current_user.user_id)
        .unwrap_or(None);

    // Memberships ride along (additively) so resource servers introspecting a
    // token can authorize on org/team membership without extra round-trips.
    // Failures degrade to empty arrays — /me must keep working.
    let organisations: Vec<serde_json::Value> = db
        .list_user_membership_summaries(&current_user.user_id)
        .unwrap_or_default()
        .into_iter()
        .map(|(slug, name, role)| serde_json::json!({ "slug": slug, "name": name, "role": role }))
        .collect();
    let groups: Vec<serde_json::Value> = db
        .list_user_group_summaries(&current_user.user_id)
        .unwrap_or_default()
        .into_iter()
        .map(|(org_slug, id, name)| {
            serde_json::json!({ "org_slug": org_slug, "id": id, "name": name })
        })
        .collect();
    let mut body = serde_json::to_value(&resp)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if let Some(obj) = body.as_object_mut() {
        obj.insert(
            "organisations".into(),
            serde_json::Value::Array(organisations),
        );
        obj.insert("groups".into(), serde_json::Value::Array(groups));
        // The IRI this user has in LDP `.acl` resources (Web Access Control).
        #[cfg(feature = "ldp")]
        obj.insert(
            "agent_iri".into(),
            serde_json::Value::String(crate::ldp::wac::user_agent_iri(&current_user.user_id)),
        );
    }
    Ok(Json(body))
}

/// PUT /api/auth/me
pub async fn update_me(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    State(state): State<AppState>,
    Json(req): Json<UpdateProfileRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let user = db
        .get_user_by_id(&current_user.user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "User not found".to_string()))?;

    // Update the username (fall back to the current value when not provided).
    let username = req.username.as_deref().unwrap_or(&user.username);

    // Pre-check uniqueness so a collision returns a clean 409 rather than a 500 that
    // would leak the SQLite constraint text (and confirm the value is taken).
    if username != user.username {
        validate::validate_username(username)
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
        if let Some(other) = db
            .get_user_by_username(username)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        {
            if other.id != current_user.user_id {
                return Err((StatusCode::CONFLICT, "Username already taken".to_string()));
            }
        }
    }
    // The email address is identity-bearing and switches only after the new
    // mailbox is confirmed — POST /api/auth/change-email owns that flow.
    if let Some(ref email) = req.email {
        if email.trim() != user.email {
            return Err((
                StatusCode::BAD_REQUEST,
                "Email changes must use POST /api/auth/change-email".to_string(),
            ));
        }
    }

    db.update_user(&current_user.user_id, username, &user.email)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Update FOAF profile fields when this looks like a full profile update
    // (i.e. username or a FOAF field was explicitly included in the request).
    // The privacy-toggle path only sends `is_public` and no name/FOAF keys.
    let is_profile_update = req.username.is_some()
        || req.email.is_some()
        || req.display_name.is_some()
        || req.bio.is_some()
        || req.website.is_some()
        || req.phone.is_some()
        || req.organization.is_some();

    if is_profile_update {
        // `None` in the request means "clear the field" (the frontend sends
        // explicit nulls when the user empties an input).
        db.update_user_profile(
            &current_user.user_id,
            req.display_name.as_deref(),
            req.bio.as_deref(),
            req.website.as_deref(),
            req.phone.as_deref(),
            req.organization.as_deref(),
            req.is_public.unwrap_or(user.is_public),
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    } else if let Some(is_public) = req.is_public {
        // Privacy-toggle-only path.
        db.update_user_public(&current_user.user_id, is_public)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }

    let updated = db
        .get_user_by_id(&current_user.user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "User not found".to_string()))?;

    // Rewrite the FOAF/VCARD profile named graph.
    user_graph::write_user_profile_graph(&state.store, &state.base_url, &updated);

    Ok(Json(UserResponse::from(updated)))
}

/// POST /api/auth/change-password
pub async fn change_password(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    State(audit_log): State<Arc<AuditLogger>>,
    client_ip: ClientIp,
    headers: HeaderMap,
    Json(req): Json<ChangePasswordRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let user = db
        .get_user_by_id(&current_user.user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "User not found".to_string()))?;

    let valid = password::verify_password(&req.current_password, &user.password_hash)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    if !valid {
        return Err((
            StatusCode::UNAUTHORIZED,
            "Current password is incorrect".to_string(),
        ));
    }

    if req.new_password.len() < 8 || req.new_password.len() > 1024 {
        return Err((
            StatusCode::BAD_REQUEST,
            "New password must be between 8 and 1024 characters".to_string(),
        ));
    }

    let new_hash = password::hash_password(&req.new_password)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    db.update_password(&current_user.user_id, &new_hash)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Invalidate all existing sessions on password change: a changed password must
    // cut off any other (possibly attacker-held) session. Refresh tokens are
    // revoked so they can no longer mint access tokens; the short-lived access JWT
    // for the current caller expires on its own. API tokens are intentionally left
    // intact (they are managed separately under /api/auth/tokens).
    let _ = db.revoke_all_user_refresh_tokens(&current_user.user_id);

    {
        let mut b = AuditEventBuilder::new(AuditEventType::PasswordChanged, AuditOutcome::Success)
            .actor(&current_user.user_id, &user.username, user.role.as_str());
        b.ip_address = client_ip.as_string();
        b.user_agent = audit::user_agent(&headers);
        b.request_id = audit::request_id_from_headers(&headers);
        audit_log.log(b);
    }

    Ok(StatusCode::NO_CONTENT)
}

// ─── Email verification / account recovery / 2FA handlers ────────────────────

/// GET /api/auth/features — public capability flags the auth UI adapts to
/// (e.g. wording flows differently when no SMTP relay is configured).
pub async fn auth_features(
    State(db): State<Arc<AuthDb>>,
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let registration_disabled =
        !crate::config::runtime::get(&db, &crate::config::REGISTRATION_ENABLED)
            && db.count_users().unwrap_or(0) > 0;
    Ok(Json(serde_json::json!({
        "email_delivery": state.mailer.smtp_configured(),
        "require_verified_email": require_verified_email(),
        "registration_disabled": registration_disabled,
        // With registration closed, the guest toggle may still open the
        // low-privilege guest path — the register UI adapts its wording.
        "guest_self_registration": db.app_setting_bool(GUEST_SELF_REGISTRATION_SETTING, false),
    })))
}

/// GET /api/admin/settings/guest-registration — the toggle + current guest counts.
pub async fn admin_get_guest_registration(
    State(db): State<Arc<AuthDb>>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let enabled = db.app_setting_bool(GUEST_SELF_REGISTRATION_SETTING, false);
    Ok(Json(serde_json::json!({ "enabled": enabled })))
}

#[derive(Deserialize)]
pub struct GuestRegistrationRequest {
    pub enabled: bool,
}

/// PUT /api/admin/settings/guest-registration — flip guest self-registration.
///
/// Turning it OFF bulk-deactivates every active guest account (stamped
/// `guest_disabled`, so their sign-in shows [`GUEST_DISABLED_MESSAGE`]);
/// turning it back ON reactivates exactly those accounts. Guests an admin
/// deactivated individually are never touched by the sweep.
pub async fn admin_set_guest_registration(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    State(audit_log): State<Arc<AuditLogger>>,
    client_ip: ClientIp,
    headers: axum::http::HeaderMap,
    Json(req): Json<GuestRegistrationRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    db.set_app_setting(
        GUEST_SELF_REGISTRATION_SETTING,
        if req.enabled { "true" } else { "false" },
    )
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let swept = if req.enabled {
        db.reactivate_guests(GUEST_DISABLED_REASON)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    } else {
        db.deactivate_guests(GUEST_DISABLED_REASON)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    };

    let evt = if req.enabled {
        AuditEventType::UserActivated
    } else {
        AuditEventType::UserDeactivated
    };
    let mut b = AuditEventBuilder::new(evt, AuditOutcome::Success)
        .actor_id(&current_user.user_id)
        .resource("setting", GUEST_SELF_REGISTRATION_SETTING)
        .details(serde_json::json!({ "enabled": req.enabled, "guests_swept": swept }));
    b.ip_address = client_ip.as_string();
    b.user_agent = audit::user_agent(&headers);
    b.request_id = audit::request_id_from_headers(&headers);
    audit_log.log(b);

    Ok(Json(
        serde_json::json!({ "enabled": req.enabled, "guests_swept": swept }),
    ))
}

/// POST /api/auth/verify-email — redeem an emailed confirmation link.
///
/// Public: handles both first-time address verification and the confirmation
/// step of an email change. One generic error for every invalid case so the
/// endpoint can't be used to probe token state.
pub async fn verify_email(
    State(db): State<Arc<AuthDb>>,
    State(audit_log): State<Arc<AuditLogger>>,
    State(state): State<AppState>,
    client_ip: ClientIp,
    headers: HeaderMap,
    Json(req): Json<VerifyEmailRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    const INVALID: (StatusCode, &str) = (StatusCode::BAD_REQUEST, "Invalid or expired link");
    let invalid = || (INVALID.0, INVALID.1.to_string());

    let token = db
        .get_email_token_by_hash(&hash_token(req.token.trim()))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(invalid)?;
    if token.used_at.is_some() || token.is_expired() {
        return Err(invalid());
    }
    let user = db
        .get_user_by_id(&token.user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(invalid)?;

    let (event, email_now) = match token.kind.as_str() {
        "verify_email" => {
            db.set_email_verified(&user.id, true)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            (AuditEventType::EmailVerified, user.email.clone())
        }
        "change_email" => {
            let new_email = token.new_email.clone().ok_or_else(invalid)?;
            // Re-check uniqueness — another account may have claimed the
            // address between request and confirmation.
            if let Some(other) = db
                .get_user_by_email(&new_email)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            {
                if other.id != user.id {
                    return Err((StatusCode::CONFLICT, "Email already in use".to_string()));
                }
            }
            db.update_user_email_verified(&user.id, &new_email)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            (AuditEventType::EmailChanged, new_email)
        }
        // reset_password tokens are redeemed at POST /api/auth/reset-password.
        _ => return Err(invalid()),
    };

    db.mark_email_token_used(&token.id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Keep the FOAF/VCARD profile graph in sync with the confirmed address.
    if let Ok(Some(updated)) = db.get_user_by_id(&user.id) {
        user_graph::write_user_profile_graph(&state.store, &state.base_url, &updated);
    }

    {
        let mut b = AuditEventBuilder::new(event, AuditOutcome::Success)
            .actor(&user.id, &user.username, user.role.as_str())
            .details(serde_json::json!({ "email": email_now }));
        b.ip_address = client_ip.as_string();
        b.user_agent = audit::user_agent(&headers);
        b.request_id = audit::request_id_from_headers(&headers);
        audit_log.log(b);
    }

    Ok(Json(serde_json::json!({
        "verified": true,
        "kind": token.kind,
        "email": email_now,
    })))
}

/// POST /api/auth/verify-email/resend — mail a fresh confirmation link to the
/// signed-in (but unverified) account. Throttled per account.
pub async fn resend_verification(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let user = db
        .get_user_by_id(&current_user.user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "User not found".to_string()))?;

    if user.email_verified {
        return Err((
            StatusCode::BAD_REQUEST,
            "Email address is already verified".to_string(),
        ));
    }
    if email_recently_sent(&db, &user.id, "verify_email") {
        return Err((
            StatusCode::TOO_MANY_REQUESTS,
            "A confirmation link was sent recently — check your inbox or try again later"
                .to_string(),
        ));
    }
    let token = issue_email_token(
        &db,
        &user.id,
        "verify_email",
        None,
        EMAIL_TOKEN_TTL_HOURS * 60,
    )
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    state
        .mailer
        .send_verification_email(&user.email, &user.username, &token);

    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "sent": true })),
    ))
}

/// POST /api/auth/forgot-password — start self-service password recovery.
///
/// Public and deliberately enumeration-safe: the response is identical whether
/// or not the identifier matches an account, and delivery happens on a
/// background task so timing reveals nothing either.
pub async fn forgot_password(
    State(db): State<Arc<AuthDb>>,
    State(audit_log): State<Arc<AuditLogger>>,
    State(state): State<AppState>,
    client_ip: ClientIp,
    headers: HeaderMap,
    Json(req): Json<ForgotPasswordRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let identifier = req.identifier.trim();
    let user = if identifier.contains('@') {
        db.get_user_by_email(identifier)
    } else {
        db.get_user_by_username(identifier)
    }
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    if let Some(user) = user.filter(|u| u.is_active) {
        if !email_recently_sent(&db, &user.id, "reset_password") {
            match issue_email_token(
                &db,
                &user.id,
                "reset_password",
                None,
                RESET_TOKEN_TTL_MINUTES,
            ) {
                Ok(token) => {
                    state
                        .mailer
                        .send_password_reset_email(&user.email, &user.username, &token);
                    let mut b = AuditEventBuilder::new(
                        AuditEventType::PasswordResetRequested,
                        AuditOutcome::Success,
                    )
                    .actor_username(user.username.clone());
                    b.actor_id = Some(user.id.clone());
                    b.ip_address = client_ip.as_string();
                    b.user_agent = audit::user_agent(&headers);
                    b.request_id = audit::request_id_from_headers(&headers);
                    audit_log.log(b);
                }
                Err(e) => tracing::warn!("forgot-password: could not issue token: {e}"),
            }
        }
    }

    Ok(Json(serde_json::json!({
        "message": "If the account exists, a password reset link has been sent to its email address."
    })))
}

/// POST /api/auth/reset-password — redeem a reset link and set a new password.
pub async fn reset_password(
    State(db): State<Arc<AuthDb>>,
    State(audit_log): State<Arc<AuditLogger>>,
    client_ip: ClientIp,
    headers: HeaderMap,
    Json(req): Json<ResetPasswordRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let invalid = || {
        (
            StatusCode::BAD_REQUEST,
            "Invalid or expired link".to_string(),
        )
    };
    validate::validate_password(&req.new_password)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;

    let token = db
        .get_email_token_by_hash(&hash_token(req.token.trim()))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(invalid)?;
    if token.kind != "reset_password" || token.used_at.is_some() || token.is_expired() {
        return Err(invalid());
    }
    let user = db
        .get_user_by_id(&token.user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .filter(|u| u.is_active)
        .ok_or_else(invalid)?;

    let new_hash = password::hash_password(&req.new_password)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    db.update_password(&user.id, &new_hash)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    db.mark_email_token_used(&token.id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let _ = db.invalidate_email_tokens(&user.id, "reset_password");

    // Completing the reset proves mailbox control — the address is verified.
    let _ = db.set_email_verified(&user.id, true);
    // A reset must cut off every existing (possibly attacker-held) session,
    // and a locked-out rightful owner gets back in immediately.
    let _ = db.revoke_all_user_refresh_tokens(&user.id);
    let _ = db.clear_login_attempts(&user.username);

    {
        let mut b = AuditEventBuilder::new(AuditEventType::PasswordChanged, AuditOutcome::Success)
            .actor(&user.id, &user.username, user.role.as_str())
            .details(serde_json::json!({ "via": "reset_token" }));
        b.ip_address = client_ip.as_string();
        b.user_agent = audit::user_agent(&headers);
        b.request_id = audit::request_id_from_headers(&headers);
        audit_log.log(b);
    }

    Ok(StatusCode::NO_CONTENT)
}

/// POST /api/auth/forgot-username — mail the username tied to an address.
/// Public and enumeration-safe, like forgot-password.
pub async fn forgot_username(
    State(db): State<Arc<AuthDb>>,
    State(audit_log): State<Arc<AuditLogger>>,
    State(state): State<AppState>,
    client_ip: ClientIp,
    headers: HeaderMap,
    Json(req): Json<ForgotUsernameRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let email = req.email.trim();
    if validate::validate_email(email).is_ok() {
        if let Ok(Some(user)) = db.get_user_by_email(email) {
            if user.is_active {
                state.mailer.send_username_reminder_email(
                    &user.email,
                    std::slice::from_ref(&user.username),
                );
                let mut b = AuditEventBuilder::new(
                    AuditEventType::UsernameReminderRequested,
                    AuditOutcome::Success,
                )
                .actor_username(user.username.clone());
                b.actor_id = Some(user.id.clone());
                b.ip_address = client_ip.as_string();
                b.user_agent = audit::user_agent(&headers);
                b.request_id = audit::request_id_from_headers(&headers);
                audit_log.log(b);
            }
        }
    }
    Ok(Json(serde_json::json!({
        "message": "If the address belongs to an account, its username has been sent there."
    })))
}

/// POST /api/auth/change-email — start (or, without SMTP, apply) an email change.
///
/// With a mail relay configured the new address only takes effect once its
/// mailbox confirms via the emailed link; without one the change applies
/// immediately but the address is marked unverified.
pub async fn change_email(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    State(audit_log): State<Arc<AuditLogger>>,
    State(state): State<AppState>,
    client_ip: ClientIp,
    headers: HeaderMap,
    Json(req): Json<ChangeEmailRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let new_email = req.new_email.trim().to_string();
    validate::validate_email(&new_email).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;

    let user = db
        .get_user_by_id(&current_user.user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "User not found".to_string()))?;

    let valid = password::verify_password(&req.password, &user.password_hash)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !valid {
        return Err((
            StatusCode::UNAUTHORIZED,
            "Current password is incorrect".to_string(),
        ));
    }

    if new_email == user.email {
        return Err((
            StatusCode::BAD_REQUEST,
            "This is already the account's email address".to_string(),
        ));
    }
    if let Some(other) = db
        .get_user_by_email(&new_email)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        if other.id != user.id {
            return Err((StatusCode::CONFLICT, "Email already in use".to_string()));
        }
    }

    if state.mailer.smtp_configured() {
        if email_recently_sent(&db, &user.id, "change_email") {
            return Err((
                StatusCode::TOO_MANY_REQUESTS,
                "A confirmation link was sent recently — check the new inbox or try again later"
                    .to_string(),
            ));
        }
        let token = issue_email_token(
            &db,
            &user.id,
            "change_email",
            Some(&new_email),
            EMAIL_TOKEN_TTL_HOURS * 60,
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        state
            .mailer
            .send_change_email_confirmation(&new_email, &user.username, &token);

        {
            let mut b =
                AuditEventBuilder::new(AuditEventType::EmailChangeRequested, AuditOutcome::Success)
                    .actor(&user.id, &user.username, user.role.as_str())
                    .details(serde_json::json!({ "new_email": new_email }));
            b.ip_address = client_ip.as_string();
            b.user_agent = audit::user_agent(&headers);
            b.request_id = audit::request_id_from_headers(&headers);
            audit_log.log(b);
        }

        Ok((
            StatusCode::ACCEPTED,
            Json(serde_json::json!({
                "pending": true,
                "message": "Confirmation link sent to the new address — the change applies once confirmed.",
            })),
        ))
    } else {
        // No relay: apply directly but flag the address as unverified.
        db.update_user(&user.id, &user.username, &new_email)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        db.set_email_verified(&user.id, false)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        if let Ok(Some(updated)) = db.get_user_by_id(&user.id) {
            user_graph::write_user_profile_graph(&state.store, &state.base_url, &updated);
        }

        {
            let mut b = AuditEventBuilder::new(AuditEventType::EmailChanged, AuditOutcome::Success)
                .actor(&user.id, &user.username, user.role.as_str())
                .details(serde_json::json!({ "email": new_email, "direct": true }));
            b.ip_address = client_ip.as_string();
            b.user_agent = audit::user_agent(&headers);
            b.request_id = audit::request_id_from_headers(&headers);
            audit_log.log(b);
        }

        Ok((
            StatusCode::OK,
            Json(serde_json::json!({ "pending": false })),
        ))
    }
}

// ─── TOTP two-factor handlers ─────────────────────────────────────────────────

/// POST /api/auth/2fa/setup — begin TOTP enrollment: mint a secret and return
/// it (with the otpauth:// URI) for the authenticator app. 2FA only becomes
/// active once POST /api/auth/2fa/enable proves a correct code.
pub async fn totp_setup(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    State(jwt_config): State<Arc<JwtConfig>>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let user = db
        .get_user_by_id(&current_user.user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "User not found".to_string()))?;

    if user.totp_enabled {
        return Err((
            StatusCode::CONFLICT,
            "Two-factor authentication is already enabled — disable it first to re-enroll"
                .to_string(),
        ));
    }

    let secret_b32 = totp::generate_secret();
    let secret_enc = secret::encrypt_secret(&secret_b32, &jwt_config.secret)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    db.set_totp_secret(&user.id, Some(&secret_enc))
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let otpauth_url = totp::otpauth_url(&secret_b32, &user.username, TOTP_ISSUER);
    Ok(Json(TotpSetupResponse {
        secret: secret_b32,
        otpauth_url,
    }))
}

/// POST /api/auth/2fa/enable — confirm enrollment with a live code; returns
/// the single-use recovery codes (shown exactly once).
pub async fn totp_enable(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    State(jwt_config): State<Arc<JwtConfig>>,
    State(audit_log): State<Arc<AuditLogger>>,
    client_ip: ClientIp,
    headers: HeaderMap,
    Json(req): Json<TotpEnableRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let user = db
        .get_user_by_id(&current_user.user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "User not found".to_string()))?;

    if user.totp_enabled {
        return Err((
            StatusCode::CONFLICT,
            "Two-factor authentication is already enabled".to_string(),
        ));
    }
    let secret_enc = db
        .get_totp_secret(&user.id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "No pending enrollment — call POST /api/auth/2fa/setup first".to_string(),
            )
        })?;
    let secret_b32 = secret::decrypt_secret(&secret_enc, &jwt_config.secret)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let step = totp::verify_code(&secret_b32, &req.code, 0).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "Incorrect code — check the authenticator app and try again".to_string(),
        )
    })?;
    let _ = db.try_advance_totp_step(&user.id, step);

    let codes = totp::generate_recovery_codes(RECOVERY_CODE_COUNT);
    let hashes: Vec<String> = codes.iter().map(|c| hash_token(c)).collect();
    db.replace_recovery_codes(&user.id, &hashes)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    db.set_totp_enabled(&user.id, true)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    {
        let mut b = AuditEventBuilder::new(AuditEventType::TwoFactorEnabled, AuditOutcome::Success)
            .actor(&user.id, &user.username, user.role.as_str());
        b.ip_address = client_ip.as_string();
        b.user_agent = audit::user_agent(&headers);
        b.request_id = audit::request_id_from_headers(&headers);
        audit_log.log(b);
    }

    Ok(Json(TotpEnableResponse {
        recovery_codes: codes,
    }))
}

/// POST /api/auth/2fa/disable — turn 2FA off. Requires the current password
/// AND a live TOTP code (or an unused recovery code): a hijacked session must
/// not be able to strip the second factor.
pub async fn totp_disable(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    State(jwt_config): State<Arc<JwtConfig>>,
    State(audit_log): State<Arc<AuditLogger>>,
    client_ip: ClientIp,
    headers: HeaderMap,
    Json(req): Json<TotpDisableRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let user = db
        .get_user_by_id(&current_user.user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "User not found".to_string()))?;

    let valid = password::verify_password(&req.password, &user.password_hash)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !valid {
        return Err((
            StatusCode::UNAUTHORIZED,
            "Current password is incorrect".to_string(),
        ));
    }
    if !user.totp_enabled {
        return Err((
            StatusCode::BAD_REQUEST,
            "Two-factor authentication is not enabled".to_string(),
        ));
    }

    let secret_enc = db
        .get_totp_secret(&user.id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "2FA state corrupt".to_string(),
            )
        })?;
    let secret_b32 = secret::decrypt_secret(&secret_enc, &jwt_config.secret)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let min_step = db
        .get_totp_last_step(&user.id)
        .unwrap_or(0)
        .saturating_add(1);
    let code_ok = match totp::verify_code(&secret_b32, &req.code, min_step) {
        Some(step) => db.try_advance_totp_step(&user.id, step).unwrap_or(false),
        None => {
            let normalized = req.code.trim().to_lowercase();
            db.consume_recovery_code(&user.id, &hash_token(&normalized))
                .unwrap_or(false)
        }
    };
    if !code_ok {
        return Err((StatusCode::UNAUTHORIZED, "Invalid code".to_string()));
    }

    db.set_totp_secret(&user.id, None)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let _ = db.clear_recovery_codes(&user.id);

    {
        let mut b = AuditEventBuilder::new(
            AuditEventType::TwoFactorDisabled,
            AuditOutcome::Success,
        )
        .actor(&user.id, &user.username, user.role.as_str());
        b.ip_address = client_ip.as_string();
        b.user_agent = audit::user_agent(&headers);
        b.request_id = audit::request_id_from_headers(&headers);
        audit_log.log(b);
    }

    Ok(StatusCode::NO_CONTENT)
}

// ─── API Token handlers ──────────────────────────────────────────────────────

/// GET /api/auth/tokens
pub async fn list_api_tokens(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let tokens = db
        .list_api_tokens(&current_user.user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let response: Vec<ApiTokenResponse> = tokens.into_iter().map(ApiTokenResponse::from).collect();
    Ok(Json(response))
}

/// POST /api/auth/tokens
pub async fn create_api_token(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    State(audit_log): State<Arc<AuditLogger>>,
    client_ip: ClientIp,
    headers: HeaderMap,
    Json(req): Json<CreateApiTokenRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    // Minting a long-lived credential is a first-party session action. An OIDC
    // access token delegated to a client — possibly consented for read-only
    // scopes — must not be able to upgrade itself into permanent account access,
    // and an API token may not breed more tokens. See auth::policy.
    if !current_user.can_mint_api_tokens {
        return Err((
            StatusCode::FORBIDDEN,
            "This credential may not create API tokens; sign in directly to create one".to_string(),
        ));
    }
    if req.name.is_empty() || req.name.len() > 100 {
        return Err((
            StatusCode::BAD_REQUEST,
            "Token name must be 1-100 characters".to_string(),
        ));
    }

    let scopes: Vec<ApiScope> = req
        .scopes
        .iter()
        .filter_map(|s| ApiScope::from_str(s))
        .collect();
    if scopes.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "At least one valid scope required (read, write, admin)".to_string(),
        ));
    }

    // Non-admins cannot request admin scope
    if scopes.contains(&ApiScope::Admin) && !current_user.is_admin() {
        return Err((
            StatusCode::FORBIDDEN,
            "Admin scope requires admin privileges".to_string(),
        ));
    }

    let raw_token = jwt::generate_api_token();
    let token_hash = hash_token(&raw_token);
    let token_prefix = if raw_token.len() > 11 {
        format!("{}...", &raw_token[..11])
    } else {
        raw_token.clone()
    };

    let expires_at = req.expires_in_days.map(|days| {
        let exp = chrono::Utc::now() + chrono::Duration::days(days as i64);
        exp.to_rfc3339()
    });

    let id = uuid::Uuid::new_v4().to_string();
    let token = db
        .create_api_token(
            &id,
            &current_user.user_id,
            &req.name,
            &token_hash,
            &token_prefix,
            &scopes,
            expires_at.as_deref(),
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    {
        let mut b = AuditEventBuilder::new(AuditEventType::TokenCreated, AuditOutcome::Success)
            .actor_id(&current_user.user_id)
            .resource("api_token", &token.id)
            .details(serde_json::json!({ "name": token.name, "scopes": token.scopes }));
        b.ip_address = client_ip.as_string();
        b.user_agent = audit::user_agent(&headers);
        b.request_id = audit::request_id_from_headers(&headers);
        audit_log.log(b);
    }

    Ok((
        StatusCode::CREATED,
        Json(ApiTokenCreatedResponse {
            token: raw_token,
            id: token.id,
            name: token.name,
            token_prefix: token.token_prefix,
            scopes: token.scopes,
            expires_at: token.expires_at,
        }),
    ))
}

/// DELETE /api/auth/tokens/:token_id
pub async fn revoke_api_token(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    State(audit_log): State<Arc<AuditLogger>>,
    client_ip: ClientIp,
    headers: HeaderMap,
    Path(token_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let token = db
        .get_api_token_by_id(&token_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Token not found".to_string()))?;

    if token.user_id != current_user.user_id && !current_user.is_admin() {
        return Err((StatusCode::FORBIDDEN, "Access denied".to_string()));
    }

    db.revoke_api_token(&token_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    {
        let mut b = AuditEventBuilder::new(AuditEventType::TokenRevoked, AuditOutcome::Success)
            .actor_id(&current_user.user_id)
            .resource("api_token", &token_id);
        b.ip_address = client_ip.as_string();
        b.user_agent = audit::user_agent(&headers);
        b.request_id = audit::request_id_from_headers(&headers);
        audit_log.log(b);
    }

    Ok(StatusCode::NO_CONTENT)
}

// ─── Admin user management handlers ──────────────────────────────────────────

/// GET /api/admin/users
pub async fn admin_list_users(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Query(params): Query<PaginationParams>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    authz::require_admin(&current_user)?;

    let page = params.page.unwrap_or(1).max(1);
    let limit = params.limit.unwrap_or(50).clamp(1, 100);
    let search = params.search.as_deref();

    let (users, total) = db
        .list_users_paginated(page, limit, search)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let response: Vec<UserResponse> = users.into_iter().map(UserResponse::from).collect();
    Ok(Json(serde_json::json!({
        "users": response,
        "total": total,
        "page": page,
        "limit": limit,
    })))
}

/// POST /api/admin/users
pub async fn admin_create_user(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    State(audit_log): State<Arc<AuditLogger>>,
    State(state): State<AppState>,
    client_ip: ClientIp,
    headers: HeaderMap,
    Json(req): Json<AdminCreateUserRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    authz::require_admin(&current_user)?;

    validate::validate_username(&req.username)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    validate::validate_password(&req.password)
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
    let email = req.email.trim().to_string();
    validate::validate_email(&email).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;

    if db
        .get_user_by_username(&req.username)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .is_some()
    {
        return Err((StatusCode::CONFLICT, "Username already taken".to_string()));
    }
    if db
        .get_user_by_email(&email)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .is_some()
    {
        return Err((StatusCode::CONFLICT, "Email already in use".to_string()));
    }

    let role = req
        .role
        .as_deref()
        .map(|r| {
            SystemRole::from_str(r)
                .ok_or_else(|| (StatusCode::BAD_REQUEST, "Invalid role".to_string()))
        })
        .transpose()?
        .unwrap_or(SystemRole::User);

    // Enforce role hierarchy: can't create users above your own level
    if !authz::can_grant_role(&current_user, role) {
        return Err((
            StatusCode::FORBIDDEN,
            "Cannot create user with higher role than your own".to_string(),
        ));
    }

    let hash = password::hash_password(&req.password)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let id = uuid::Uuid::new_v4().to_string();
    let user = db
        .create_user(&id, &req.username, &email, &hash, role)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // An admin vouches for the address they provision — mark it verified.
    let _ = db.set_email_verified(&id, true);

    if req.can_publish == Some(true) {
        let _ = db.update_user_can_publish(&id, true);
    }

    {
        let mut b = AuditEventBuilder::new(AuditEventType::UserCreated, AuditOutcome::Success)
            .actor_id(&current_user.user_id)
            .resource("user", &user.id)
            .details(serde_json::json!({ "username": user.username, "role": role.as_str() }));
        b.ip_address = client_ip.as_string();
        b.user_agent = audit::user_agent(&headers);
        b.request_id = audit::request_id_from_headers(&headers);
        audit_log.log(b);
    }

    // Write the FOAF/VCARD profile named graph for the new user.
    user_graph::write_user_profile_graph(&state.store, &state.base_url, &user);

    Ok((StatusCode::CREATED, Json(UserResponse::from(user))))
}

/// GET /api/admin/users/:user_id
pub async fn admin_get_user(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Path(user_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    authz::require_admin(&current_user)?;

    let user = db
        .get_user_by_id(&user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "User not found".to_string()))?;

    Ok(Json(UserResponse::from(user)))
}

/// GET /api/admin/users/:user_id/identities — list OAuth/SAML identities linked to a user.
pub async fn admin_list_user_identities(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Path(user_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    authz::require_admin(&current_user)?;

    let identities = db
        .list_oauth_identities_for_user(&user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(identities))
}

/// PUT /api/admin/users/:user_id
#[allow(clippy::too_many_arguments)] // axum extractors, one per capability
pub async fn admin_update_user(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    State(audit_log): State<Arc<AuditLogger>>,
    State(state): State<AppState>,
    client_ip: ClientIp,
    headers: HeaderMap,
    Path(user_id): Path<String>,
    Json(req): Json<AdminUpdateUserRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    authz::require_admin(&current_user)?;

    let target = db
        .get_user_by_id(&user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "User not found".to_string()))?;

    // Admin cannot modify users at or above their own level (except themselves)
    if !authz::can_administer_user(&current_user, &user_id, target.role) {
        return Err((
            StatusCode::FORBIDDEN,
            "Cannot modify user with equal or higher role".to_string(),
        ));
    }

    // Cannot self-promote
    if user_id == current_user.user_id {
        if let Some(ref role_str) = req.role {
            if let Some(new_role) = SystemRole::from_str(role_str) {
                if !authz::can_grant_role(&current_user, new_role) {
                    return Err((StatusCode::FORBIDDEN, "Cannot self-promote".to_string()));
                }
            }
        }
    }

    if let Some(ref email) = req.email {
        let email = email.trim();
        validate::validate_email(email).map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
        if let Some(other) = db
            .get_user_by_email(email)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        {
            if other.id != user_id {
                return Err((StatusCode::CONFLICT, "Email already in use".to_string()));
            }
        }
        db.update_user(&user_id, &target.username, email)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        // Admin-set addresses are treated as verified.
        if email != target.email {
            let _ = db.set_email_verified(&user_id, true);
        }
    }

    if let Some(ref role_str) = req.role {
        let new_role = SystemRole::from_str(role_str)
            .ok_or_else(|| (StatusCode::BAD_REQUEST, "Invalid role".to_string()))?;

        // Can't assign role above your own level
        if !authz::can_grant_role(&current_user, new_role) {
            return Err((
                StatusCode::FORBIDDEN,
                "Cannot assign role higher than your own".to_string(),
            ));
        }

        // Don't let demotion of the last active super_admin lock the system out.
        if target.role == SystemRole::SuperAdmin
            && new_role != SystemRole::SuperAdmin
            && target.is_active
            && db.count_active_super_admins().unwrap_or(0) <= 1
        {
            return Err((
                StatusCode::CONFLICT,
                "Cannot demote the last active super admin".to_string(),
            ));
        }

        db.update_user_role(&user_id, new_role)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

        let mut b = AuditEventBuilder::new(AuditEventType::RoleChanged, AuditOutcome::Success)
            .actor_id(&current_user.user_id)
            .resource("user", &user_id)
            .details(serde_json::json!({
                "from": target.role.as_str(),
                "to": new_role.as_str(),
            }));
        b.ip_address = client_ip.as_string();
        b.user_agent = audit::user_agent(&headers);
        b.request_id = audit::request_id_from_headers(&headers);
        audit_log.log(b);
    }

    if let Some(is_active) = req.is_active {
        // Don't let deactivation of the last active super_admin lock the system out.
        if !is_active
            && target.role == SystemRole::SuperAdmin
            && target.is_active
            && db.count_active_super_admins().unwrap_or(0) <= 1
        {
            return Err((
                StatusCode::CONFLICT,
                "Cannot deactivate the last active super admin".to_string(),
            ));
        }

        db.set_user_active(&user_id, is_active)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

        // If deactivating, revoke all tokens and apply side-effects
        if !is_active {
            let _ = db.revoke_all_user_refresh_tokens(&user_id);
            let _ = db.revoke_all_user_api_tokens(&user_id);
            apply_deactivation_effects(&db, &user_id);
        }

        let evt = if is_active {
            AuditEventType::UserActivated
        } else {
            AuditEventType::UserDeactivated
        };
        let mut b = AuditEventBuilder::new(evt, AuditOutcome::Success)
            .actor_id(&current_user.user_id)
            .resource("user", &user_id);
        b.ip_address = client_ip.as_string();
        b.user_agent = audit::user_agent(&headers);
        b.request_id = audit::request_id_from_headers(&headers);
        audit_log.log(b);
    }

    if let Some(can_publish) = req.can_publish {
        db.update_user_can_publish(&user_id, can_publish)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }

    let updated = db
        .get_user_by_id(&user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "User not found".to_string()))?;

    // Rewrite the FOAF/VCARD profile named graph to reflect any changes.
    user_graph::write_user_profile_graph(&state.store, &state.base_url, &updated);

    Ok(Json(UserResponse::from(updated)))
}

/// DELETE /api/admin/users/:user_id — deactivates user and revokes tokens
pub async fn admin_delete_user(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    State(audit_log): State<Arc<AuditLogger>>,
    client_ip: ClientIp,
    headers: HeaderMap,
    Path(user_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    authz::require_admin(&current_user)?;

    if user_id == current_user.user_id {
        return Err((
            StatusCode::BAD_REQUEST,
            "Cannot deactivate yourself".to_string(),
        ));
    }

    let target = db
        .get_user_by_id(&user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "User not found".to_string()))?;

    if !authz::can_administer_user(&current_user, &user_id, target.role) {
        return Err((
            StatusCode::FORBIDDEN,
            "Cannot deactivate user with equal or higher role".to_string(),
        ));
    }

    db.set_user_active(&user_id, false)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let _ = db.revoke_all_user_refresh_tokens(&user_id);
    let _ = db.revoke_all_user_api_tokens(&user_id);

    apply_deactivation_effects(&db, &user_id);

    {
        let mut b = AuditEventBuilder::new(AuditEventType::UserDeactivated, AuditOutcome::Success)
            .actor_id(&current_user.user_id)
            .resource("user", &user_id)
            .details(serde_json::json!({ "via": "admin_delete_user" }));
        b.ip_address = client_ip.as_string();
        b.user_agent = audit::user_agent(&headers);
        b.request_id = audit::request_id_from_headers(&headers);
        audit_log.log(b);
    }

    Ok(StatusCode::NO_CONTENT)
}

/// POST /api/admin/users/:user_id/reset-password
pub async fn admin_reset_password(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    State(audit_log): State<Arc<AuditLogger>>,
    client_ip: ClientIp,
    headers: HeaderMap,
    Path(user_id): Path<String>,
    Json(req): Json<AdminResetPasswordRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    authz::require_admin(&current_user)?;

    let target = db
        .get_user_by_id(&user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "User not found".to_string()))?;

    if !authz::can_administer_user(&current_user, &user_id, target.role) {
        return Err((
            StatusCode::FORBIDDEN,
            "Cannot reset password for user with equal or higher role".to_string(),
        ));
    }

    if req.new_password.len() < 8 || req.new_password.len() > 1024 {
        return Err((
            StatusCode::BAD_REQUEST,
            "Password must be between 8 and 1024 characters".to_string(),
        ));
    }

    let new_hash = password::hash_password(&req.new_password)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    db.update_password(&user_id, &new_hash)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Revoke all refresh and API tokens to force re-login (mirrors change_password
    // and the deactivation paths — a forced reset must not leave long-lived API
    // tokens valid for the old credentials).
    let _ = db.revoke_all_user_refresh_tokens(&user_id);
    let _ = db.revoke_all_user_api_tokens(&user_id);

    {
        let mut b =
            AuditEventBuilder::new(AuditEventType::PasswordResetForced, AuditOutcome::Success)
                .actor_id(&current_user.user_id)
                .resource("user", &user_id);
        b.ip_address = client_ip.as_string();
        b.user_agent = audit::user_agent(&headers);
        b.request_id = audit::request_id_from_headers(&headers);
        audit_log.log(b);
    }

    Ok(StatusCode::NO_CONTENT)
}

/// POST /api/admin/users/:user_id/purge — permanently delete a deactivated user
pub async fn admin_purge_user(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    State(audit_log): State<Arc<AuditLogger>>,
    State(state): State<AppState>,
    client_ip: ClientIp,
    headers: HeaderMap,
    Path(user_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    authz::require_admin(&current_user)?;
    if user_id == current_user.user_id {
        return Err((StatusCode::BAD_REQUEST, "Cannot purge yourself".to_string()));
    }
    let target = db
        .get_user_by_id(&user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "User not found".to_string()))?;
    if target.is_active {
        return Err((
            StatusCode::CONFLICT,
            "User must be deactivated before permanent deletion".to_string(),
        ));
    }
    if !authz::can_administer_user(&current_user, &user_id, target.role) {
        return Err((
            StatusCode::FORBIDDEN,
            "Cannot purge user with equal or higher role".to_string(),
        ));
    }
    // The account's stored files, before anything else: the object store is
    // the step most likely to fail, and a store that cannot delete one
    // refuses the purge with nothing else changed.
    let objects = erase_account_objects(&state, &target).await?;

    // What the store's history keeps of the account (`OTS_PURGE_ATTRIBUTION`).
    // The last step that can refuse the purge: the account row is untouched,
    // so the account is still there to purge again.
    let replaced = replace_history_attribution(&state, &db, &user_id)?;

    // Delete the user's FOAF/VCARD profile named graph before removing the row.
    let profile_graph = user_graph::user_profile_graph_iri(&user_id);
    let _ = state.store.graph_store_delete(Some(&profile_graph));

    let files = db
        .delete_user(&user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    erase_account_files(&state, &user_id, &files, &objects).await;
    let replaced = sweep_history_attribution(&state, &user_id, replaced);

    {
        let mut details = serde_json::json!({ "username": target.username });
        if let Some(r) = replaced {
            details["history_attribution"] = r.audit_detail();
        }
        let mut b = AuditEventBuilder::new(AuditEventType::UserDeleted, AuditOutcome::Success)
            .actor_id(&current_user.user_id)
            .resource("user", &user_id)
            .details(details);
        b.ip_address = client_ip.as_string();
        b.user_agent = audit::user_agent(&headers);
        b.request_id = audit::request_id_from_headers(&headers);
        audit_log.log(b);
    }

    Ok(StatusCode::NO_CONTENT)
}

// ─── What an erase removes outside the identity database ─────────────────────

/// The image types `upload_user_avatar` accepts. It names the object after
/// the type (`avatars/{id}.{type}`), so an avatar replaced by one of another
/// type leaves the earlier object in the store.
const AVATAR_TYPES: [&str; 5] = ["png", "jpeg", "jpg", "gif", "webp"];

/// The object keys an account's avatar is, or was, stored under. Empty for an
/// account that never uploaded one: `avatar_key` is set by the first upload
/// and never cleared.
fn avatar_object_keys(user_id: &str, avatar_key: Option<&str>) -> Vec<String> {
    let Some(current) = avatar_key else {
        return Vec::new();
    };
    let mut keys = vec![current.to_string()];
    for kind in AVATAR_TYPES {
        let key = format!("avatars/{user_id}.{kind}");
        if key != current {
            keys.push(key);
        }
    }
    keys
}

/// The first step of every erase route (`admin_purge_user`, `self_purge`,
/// the legacy `delete_user`): delete the account's stored files, its avatar
/// and the files it uploaded to datasets, from the object store.
///
/// [`AuthDb::delete_user`] removes the rows that name those objects, and
/// nothing knows their keys after that, so they go before the rows do. A
/// store that cannot delete one refuses the erase, as deleting a single file
/// through the API does: the account is then still there to erase again,
/// rather than gone with its files left behind. For that reason this runs
/// before any other effect of the route, [`replace_history_attribution`]
/// included: the object store is the step most likely to fail, and a refusal
/// here must not cost the history an attribution that cannot be put back.
/// Returns the keys it deleted.
///
/// An instance without an object store has stored nothing.
async fn erase_account_objects(
    state: &AppState,
    user: &User,
) -> Result<std::collections::HashSet<String>, (StatusCode, String)> {
    let mut deleted = std::collections::HashSet::new();
    if !state.object_store.is_configured() {
        return Ok(deleted);
    }
    let uploads = state
        .auth_db
        .list_assets_uploaded_by(&user.id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let keys = avatar_object_keys(&user.id, user.avatar_key.as_deref())
        .into_iter()
        .chain(uploads.into_iter().map(|a| a.s3_key));
    for key in keys {
        if let Err(e) = state.object_store.delete(&key).await {
            tracing::error!("erase of {}: stored object {key} not deleted: {e}", user.id);
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "A stored file of the account could not be deleted, so the account was not \
                 erased. Try again."
                    .to_string(),
            ));
        }
        deleted.insert(key);
    }
    Ok(deleted)
}

/// The last step of every erase route, with the file rows
/// [`AuthDb::delete_user`] removed. Each file is described in its dataset's
/// assets graph (title, type, size, download URL); that description goes
/// here, as it does when the file is deleted through the API, and a dataset
/// left without files gives up its assets graph the same way.
///
/// `deleted` is what [`erase_account_objects`] removed. A file that is not in
/// it was uploaded after that step (an account that erases itself, or is
/// deleted through the legacy route, is active until its row is gone), so its
/// bytes are deleted here. The account no longer exists to erase again, so a
/// failure is logged, not returned.
async fn erase_account_files(
    state: &AppState,
    user_id: &str,
    files: &[Asset],
    deleted: &std::collections::HashSet<String>,
) {
    use crate::server::routes::{asset_iri, assets_graph_iri, remove_dcat_triples};

    let mut datasets = std::collections::BTreeSet::new();
    for file in files {
        if state.object_store.is_configured() && !deleted.contains(&file.s3_key) {
            if let Err(e) = state.object_store.delete(&file.s3_key).await {
                tracing::error!(
                    "erase of {user_id}: stored object {} not deleted: {e}",
                    file.s3_key
                );
            }
        }
        let iri = asset_iri(&state.base_url, &file.dataset_id, &file.id);
        let graph = assets_graph_iri(&state.base_url, &file.dataset_id);
        if let Err(e) = remove_dcat_triples(state, &iri, &graph) {
            tracing::warn!(
                "erase of {user_id}: description of file {} not removed: {e}",
                file.id
            );
        }
        datasets.insert(file.dataset_id.as_str());
    }
    for dataset_id in datasets {
        if let Ok(remaining) = state.auth_db.list_dataset_assets(dataset_id) {
            if remaining.is_empty() {
                let graph = assets_graph_iri(&state.base_url, dataset_id);
                if let Err(e) = state.auth_db.remove_dataset_graph(dataset_id, &graph) {
                    tracing::warn!(
                        "erase of {user_id}: assets graph of dataset {dataset_id} not \
                         unregistered: {e}"
                    );
                }
            }
        }
    }
}

// ─── History attribution on purge ────────────────────────────────────────────

/// What a purge replaced where the RDF store says who made a write.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct AttributionReplaced {
    /// Commits of the trail that named the account.
    commits: usize,
    /// Change events of `full` statement provenance that named it.
    statement_changes: usize,
}

impl AttributionReplaced {
    /// What the `user_deleted` audit event of an erase records under
    /// `details.history_attribution`.
    fn audit_detail(self) -> serde_json::Value {
        serde_json::json!({
            "replaced_by": "deleted-user",
            "commits": self.commits,
            "statement_changes": self.statement_changes,
        })
    }
}

/// Attribute what the commit trail and the statement-provenance graphs say
/// the account did to the agent that stands for purged accounts.
fn reattribute_history(state: &AppState, user_id: &str) -> anyhow::Result<AttributionReplaced> {
    let account = crate::commit_log::account_iri(&state.base_url, user_id);
    Ok(AttributionReplaced {
        commits: crate::commit_log::reattribute_to_deleted_user(
            &state.store,
            &state.base_url,
            &account,
        )?,
        statement_changes: crate::statement_provenance::reattribute_to_deleted_user(
            &state.store,
            &state.base_url,
            &account,
        )?,
    })
}

/// What a purge does to the account's name where the RDF store says who made
/// a write, by `OTS_PURGE_ATTRIBUTION`. `keep`, the default, leaves the store
/// as it is: the account's IRI stays on its commits and statement changes.
/// `deleted-user` attributes them to the one agent that stands for purged
/// accounts (`{base}/users/deleted`); the writes themselves stay, with their
/// times, messages and counts.
///
/// Called before the account row or anything keyed to it changes, and after
/// [`erase_account_objects`], the one step likelier to fail. A failure
/// refuses the purge: the account is then still there to purge again
/// (without its stored files), rather than gone with its IRI left where the
/// operator chose not to keep it. `None` under `keep`.
fn replace_history_attribution(
    state: &AppState,
    db: &AuthDb,
    user_id: &str,
) -> Result<Option<AttributionReplaced>, (StatusCode, String)> {
    if crate::auth::policy::purge_attribution(db)
        != crate::auth::policy::PurgeAttribution::DeletedUser
    {
        return Ok(None);
    }
    reattribute_history(state, user_id).map(Some).map_err(|e| {
        tracing::error!("purge of {user_id}: history attribution not replaced: {e}");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "The account's name could not be replaced in the commit trail and statement \
             provenance, so the account was not purged. Try again."
                .to_string(),
        )
    })
}

/// The second pass of [`replace_history_attribution`], once the account row
/// is gone and nothing can be written in its name any more: it catches a
/// write that landed between the first pass and the delete (an account that
/// purges itself, or is deleted through the legacy route, is still active
/// then). The account no longer exists to purge again, so a failure here is
/// logged, not returned. Passes `replaced` through with what it added.
fn sweep_history_attribution(
    state: &AppState,
    user_id: &str,
    replaced: Option<AttributionReplaced>,
) -> Option<AttributionReplaced> {
    let first = replaced?;
    match reattribute_history(state, user_id) {
        Ok(second) => Some(AttributionReplaced {
            commits: first.commits + second.commits,
            statement_changes: first.statement_changes + second.statement_changes,
        }),
        Err(e) => {
            tracing::error!(
                "purge of {user_id}: late writes may still name the account in the commit \
                 trail or statement provenance: {e}"
            );
            Some(first)
        }
    }
}

/// The audit record of an account erased through `self_purge` or the legacy
/// `delete_user`: the same `user_deleted` event `admin_purge_user` writes,
/// with the route in `details.via` and, where `OTS_PURGE_ATTRIBUTION`
/// replaced the account in the history, what it replaced
/// (`details.history_attribution`). The erased account is named by its id
/// alone. The audit log is append-only, and pseudonymisation by age reaches
/// the actor columns only, so a username written here would stay for good.
fn audit_account_erased(
    audit_log: &AuditLogger,
    actor_id: &str,
    erased_id: &str,
    via: &str,
    replaced: Option<AttributionReplaced>,
    client_ip: &ClientIp,
    headers: &HeaderMap,
) {
    let mut details = serde_json::json!({ "via": via });
    if let Some(r) = replaced {
        details["history_attribution"] = r.audit_detail();
    }
    let mut b = AuditEventBuilder::new(AuditEventType::UserDeleted, AuditOutcome::Success)
        .actor_id(actor_id)
        .resource("user", erased_id)
        .details(details);
    b.ip_address = client_ip.as_string();
    b.user_agent = audit::user_agent(headers);
    b.request_id = audit::request_id_from_headers(headers);
    audit_log.log(b);
}

// ─── Deactivation side-effects helper ────────────────────────────────────────

/// Called whenever a user account is deactivated (by admin or by the user themselves).
///
/// - Makes all personal datasets private so their data is no longer publicly visible.
/// - For each org the user belongs to: if no other active member remains, makes all
///   org-owned datasets private as well (the org effectively "goes dark").
/// - Removes the user from every group and organisation.
fn apply_deactivation_effects(db: &AuthDb, user_id: &str) {
    let _ = db.make_user_datasets_private(user_id);

    let org_ids = db.get_user_org_ids(user_id).unwrap_or_default();
    for org_id in &org_ids {
        if let Ok(0) = db.count_org_other_active_members(org_id, user_id) {
            let _ = db.make_org_datasets_private(org_id);
        }
    }

    let _ = db.remove_user_from_all_orgs_and_groups(user_id);
}

// ─── Self-account management ──────────────────────────────────────────────────

#[derive(Debug, Deserialize, ToSchema)]
pub struct AccountActionRequest {
    pub password: String,
}

/// DELETE /api/auth/account — the authenticated user deactivates their own account.
///
/// Requires password confirmation. Super admins are blocked (use admin panel).
/// After deactivation: all tokens revoked, datasets made private, org memberships removed.
pub async fn self_deactivate(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Json(req): Json<AccountActionRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if current_user.role == SystemRole::SuperAdmin {
        return Err((
            StatusCode::FORBIDDEN,
            "Super admins cannot deactivate their own account via self-service. Contact another super admin.".to_string(),
        ));
    }

    let user = db
        .get_user_by_id(&current_user.user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "User not found".to_string()))?;

    let valid = password::verify_password(&req.password, &user.password_hash)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !valid {
        return Err((StatusCode::UNAUTHORIZED, "Incorrect password".to_string()));
    }

    db.set_user_active(&current_user.user_id, false)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let _ = db.revoke_all_user_refresh_tokens(&current_user.user_id);
    let _ = db.revoke_all_user_api_tokens(&current_user.user_id);

    apply_deactivation_effects(&db, &current_user.user_id);

    Ok(StatusCode::NO_CONTENT)
}

/// POST /api/auth/account/purge — the authenticated user permanently deletes their own account.
///
/// Requires password confirmation. Account must not be super_admin.
/// The account row and what is keyed to it, the profile graph, the avatar and
/// the files the account uploaded are removed permanently; `PRIVACY.md` §4.11
/// lists what is kept.
pub async fn self_purge(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    State(audit_log): State<Arc<AuditLogger>>,
    State(state): State<AppState>,
    client_ip: ClientIp,
    headers: HeaderMap,
    Json(req): Json<AccountActionRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if current_user.role == SystemRole::SuperAdmin {
        return Err((
            StatusCode::FORBIDDEN,
            "Super admins cannot delete their own account via self-service.".to_string(),
        ));
    }

    let user = db
        .get_user_by_id(&current_user.user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "User not found".to_string()))?;

    let valid = password::verify_password(&req.password, &user.password_hash)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !valid {
        return Err((StatusCode::UNAUTHORIZED, "Incorrect password".to_string()));
    }

    // The account's stored files, before any other effect: the object store
    // is the step most likely to fail, and a store that cannot delete one
    // refuses the purge with nothing else changed.
    let objects = erase_account_objects(&state, &user).await?;

    // What the store's history keeps of the account (`OTS_PURGE_ATTRIBUTION`).
    // The last step that can refuse the purge, and before any side-effect on
    // the account: it stays active, to purge itself again.
    let replaced = replace_history_attribution(&state, &db, &current_user.user_id)?;

    // Apply side-effects before deleting (org cleanup, make datasets private)
    apply_deactivation_effects(&db, &current_user.user_id);
    let _ = db.revoke_all_user_refresh_tokens(&current_user.user_id);
    let _ = db.revoke_all_user_api_tokens(&current_user.user_id);

    // Delete the FOAF/VCARD profile named graph.
    let profile_graph = user_graph::user_profile_graph_iri(&current_user.user_id);
    let _ = state.store.graph_store_delete(Some(&profile_graph));

    let files = db
        .delete_user(&current_user.user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    erase_account_files(&state, &current_user.user_id, &files, &objects).await;
    let replaced = sweep_history_attribution(&state, &current_user.user_id, replaced);

    audit_account_erased(
        &audit_log,
        &current_user.user_id,
        &current_user.user_id,
        "self_purge",
        replaced,
        &client_ip,
        &headers,
    );

    Ok(StatusCode::NO_CONTENT)
}

// ─── Auth helper ─────────────────────────────────────────────────────────────

/// Extract the authenticated user from an optional extension, returning 401
/// when no valid token was provided.  Used by handlers that sit behind
/// `optional_auth` middleware but still require authentication for their
/// specific HTTP method (e.g. POST on a path whose GET is public).
pub(crate) fn require_user(
    user: Option<Extension<AuthenticatedUser>>,
) -> Result<AuthenticatedUser, (StatusCode, String)> {
    user.map(|Extension(u)| u).ok_or_else(|| {
        (
            StatusCode::UNAUTHORIZED,
            "Authentication required".to_string(),
        )
    })
}

// ─── Organisation handlers ────────────────────────────────────────────────────

/// POST /api/organisations
pub async fn create_organisation(
    user_opt: Option<Extension<AuthenticatedUser>>,
    State(db): State<Arc<AuthDb>>,
    State(state): State<AppState>,
    Json(req): Json<CreateOrgRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = require_user(user_opt)?;
    // Creating an organisation grants the caller org-admin powers (line below
    // adds them as Admin) — which then lets them invite arbitrary users and
    // own datasets/ontologies under that org. Restrict to platform admins so
    // org provisioning stays an explicit operator action.
    if !current_user.is_admin() {
        return Err((
            StatusCode::FORBIDDEN,
            "Admin access required to create an organisation".to_string(),
        ));
    }
    // A parent, if given, must reference an existing organisation.
    let parent = req.parent_org_id.as_deref().filter(|s| !s.is_empty());
    if let Some(pid) = parent {
        if db
            .get_organisation(pid)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .is_none()
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "Parent organisation not found".to_string(),
            ));
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    let org = db
        .create_organisation(
            &id,
            &req.name,
            &req.slug,
            req.description.as_deref(),
            parent,
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Creator becomes admin
    db.add_org_member(&current_user.user_id, &id, Role::Admin)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Write the organisation knowledge graph; refresh the parent so its
    // hasSubOrganization list picks up the new child.
    refresh_org_metadata(&state, &id);
    if let Some(pid) = parent {
        refresh_org_metadata(&state, pid);
    }

    Ok((StatusCode::CREATED, Json(org)))
}

/// GET /api/organisations
pub async fn list_organisations(
    user: Option<Extension<AuthenticatedUser>>,
    State(db): State<Arc<AuthDb>>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    // Admins see all organisations.
    // Regular authenticated users see the organisations they are a member of
    // (so they can't accidentally import into orgs they don't belong to).
    // Everyone — including unauthenticated callers — additionally sees any
    // organisation that owns at least one public dataset, so public reference
    // orgs (e.g. the bundled "Open Triplestore" demo) are discoverable.
    let mut orgs = match user {
        Some(Extension(ref u)) if u.is_admin() => db.list_organisations(),
        Some(Extension(ref u)) => db.list_user_organisations(&u.user_id),
        None => Ok(vec![]),
    }
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let is_admin = matches!(&user, Some(Extension(u)) if u.is_admin());
    if !is_admin {
        let seen: std::collections::HashSet<String> = orgs.iter().map(|o| o.id.clone()).collect();
        let public = public_dataset_orgs(&db)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        for org in public {
            if !seen.contains(&org.id) {
                orgs.push(org);
            }
        }
    }

    Ok(Json(orgs))
}

/// Organisations that own at least one public dataset (anonymously visible).
fn public_dataset_orgs(db: &AuthDb) -> anyhow::Result<Vec<crate::auth::models::Organisation>> {
    let mut ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for d in db.list_datasets()? {
        if matches!(d.owner_type, OwnerType::Organisation)
            && matches!(d.visibility, Visibility::Public)
        {
            ids.insert(d.owner_id);
        }
    }
    let mut orgs = Vec::new();
    for id in ids {
        if let Some(org) = db.get_organisation(&id)? {
            orgs.push(org);
        }
    }
    Ok(orgs)
}

/// True when `org_id` owns at least one public dataset.
fn org_has_public_dataset(db: &AuthDb, org_id: &str) -> bool {
    db.list_datasets()
        .map(|datasets| {
            datasets.iter().any(|d| {
                d.owner_id == org_id
                    && matches!(d.owner_type, OwnerType::Organisation)
                    && matches!(d.visibility, Visibility::Public)
            })
        })
        .unwrap_or(false)
}

/// GET /api/organisations/:org_id
pub async fn get_organisation(
    user_opt: Option<Extension<AuthenticatedUser>>,
    State(db): State<Arc<AuthDb>>,
    Path(org_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let org = db
        .get_organisation(&org_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Organisation not found".to_string()))?;

    // Readable by: admins; members; or anyone when the org owns a public dataset
    // (public reference orgs like the demo are browsable without an account).
    let is_admin = user_opt
        .as_ref()
        .map(|Extension(u)| u.is_admin())
        .unwrap_or(false);
    let is_member = match &user_opt {
        Some(Extension(u)) => db
            .get_org_membership(&u.user_id, &org_id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .is_some(),
        None => false,
    };
    if !is_admin && !is_member && !org_has_public_dataset(&db, &org_id) {
        // Preserve the prior contract: anonymous → 401, signed-in non-member → 403.
        return Err(match user_opt {
            Some(_) => (StatusCode::FORBIDDEN, "Not a member".to_string()),
            None => (
                StatusCode::UNAUTHORIZED,
                "Authentication required".to_string(),
            ),
        });
    }

    Ok(Json(org))
}

/// Schemes permitted in stored DCAT / vCard URL metadata. Mirrors the frontend
/// `safeExternalUrl` allowlist (frontend/src/lib/safeUrl.ts): `mailto:` is kept
/// for contact URLs, everything dangerous (`javascript:`, `data:`, `file:`, …)
/// is rejected.
const SAFE_METADATA_URL_SCHEMES: &[&str] = &["http", "https", "mailto"];

/// Reject DCAT / vCard URL metadata that does not use a safe web scheme.
///
/// These fields are later rendered as `<a href>` on public (and anonymously
/// viewable) pages, so a `javascript:`/`data:` value would be stored XSS in
/// waiting. The frontend gates the href as defence-in-depth; this is the
/// root-cause fix that keeps such values out of storage entirely. An empty /
/// `None` value clears the field and is always allowed.
fn validate_metadata_url(field: &str, value: Option<&str>) -> Result<(), (StatusCode, String)> {
    if let Some(raw) = value {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let scheme_ok = url::Url::parse(trimmed)
            .map(|u| SAFE_METADATA_URL_SCHEMES.contains(&u.scheme()))
            .unwrap_or(false);
        if !scheme_ok {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("{field} must be an http(s) or mailto URL"),
            ));
        }
    }
    Ok(())
}

/// PUT /api/organisations/:org_id
pub async fn update_organisation(
    user_opt: Option<Extension<AuthenticatedUser>>,
    State(db): State<Arc<AuthDb>>,
    State(state): State<AppState>,
    Path(org_id): Path<String>,
    Json(req): Json<UpdateOrgRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = require_user(user_opt)?;
    if !current_user.is_admin() {
        match db
            .get_org_membership(&current_user.user_id, &org_id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        {
            Some(Role::Admin) => {}
            _ => return Err((StatusCode::FORBIDDEN, "Admin access required".to_string())),
        }
    }

    // Reject unsafe URL schemes before they reach storage (these surface as
    // <a href> on the org's public page).
    validate_metadata_url("homepage", req.homepage.as_deref())?;
    validate_metadata_url("contact_url", req.contact_url.as_deref())?;

    // Resolve and validate the requested parent (empty string clears it).
    let existing = db
        .get_organisation(&org_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Organisation not found".to_string()))?;
    let new_parent = req
        .parent_org_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(pid) = new_parent {
        if pid == org_id {
            return Err((
                StatusCode::BAD_REQUEST,
                "An organisation cannot be its own parent".to_string(),
            ));
        }
        if db
            .get_organisation(pid)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .is_none()
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "Parent organisation not found".to_string(),
            ));
        }
        // Reject cycles: the chosen parent must not be a descendant of this org.
        if db
            .is_org_ancestor(&org_id, pid)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "Cannot set a descendant organisation as the parent (would create a cycle)"
                    .to_string(),
            ));
        }
    }

    db.update_organisation(
        &org_id,
        &req.name,
        req.description.as_deref(),
        req.homepage.as_deref(),
        req.identifier.as_deref(),
        req.contact_name.as_deref(),
        req.contact_email.as_deref(),
        req.contact_url.as_deref(),
        // org_type is NOT NULL; preserve the existing value when the request
        // omits it rather than writing NULL (which violates the constraint).
        req.org_type.as_deref().or(existing.org_type.as_deref()),
        new_parent,
    )
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let org = db
        .get_organisation(&org_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Organisation not found".to_string()))?;

    // Rewrite this org's knowledge graph, plus the old and new parent graphs so
    // their hasSubOrganization links stay in sync after a re-parenting.
    refresh_org_metadata(&state, &org_id);
    let old_parent = existing.parent_org_id.as_deref().filter(|s| !s.is_empty());
    if let Some(p) = old_parent {
        refresh_org_metadata(&state, p);
    }
    if let Some(p) = new_parent {
        if Some(p) != old_parent {
            refresh_org_metadata(&state, p);
        }
    }

    Ok(Json(org))
}

/// DELETE /api/organisations/:org_id
pub async fn delete_organisation(
    user_opt: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path(org_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = require_user(user_opt)?;
    if !current_user.is_admin() {
        match state
            .auth_db
            .get_org_membership(&current_user.user_id, &org_id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        {
            Some(Role::Admin) => {}
            _ => return Err((StatusCode::FORBIDDEN, "Admin access required".to_string())),
        }
    }

    // Delete all datasets owned by this organisation (and their named graphs).
    let dataset_ids = state
        .auth_db
        .list_dataset_ids_by_owner(&org_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    for dataset_id in &dataset_ids {
        let dataset = state
            .auth_db
            .get_dataset(dataset_id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let mut graph_iris = state
            .auth_db
            .list_dataset_graphs(dataset_id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        // The shapes graph lives only in the datasets table; one the dataset
        // owns goes through the same filter as the registered graphs (any
        // other one is only linked; see `shapes_graph_goes_with_dataset`).
        if let Some(shapes_iri) = dataset
            .as_ref()
            .and_then(|d| d.shapes_graph_iri.clone())
            .filter(|g| {
                dataset_graph::shapes_graph_goes_with_dataset(
                    &state.auth_db,
                    &state.base_url,
                    dataset_id,
                    g,
                )
            })
        {
            graph_iris.push(shapes_iri);
        }
        // Drop only the dataset's own graphs (or those the caller may delete
        // directly) that no other dataset uses and that are neither system,
        // SHACL Studio nor model-registry graphs (see
        // `graphs_deletable_with_dataset`).
        let removed_graphs = dataset_graph::graphs_deletable_with_dataset(
            &state.store,
            &state.auth_db,
            &state.base_url,
            dataset_id,
            &graph_iris,
            &current_user,
        );
        for iri in &removed_graphs {
            let _ = state.store.graph_store_delete(Some(iri.as_str()));
        }
        remove_deleted_dataset_bindings(&state, dataset_id, &removed_graphs)?;
        // A private graph the loop above kept stays private by its name
        // (`AuthDb::delete_dataset`).
        state
            .auth_db
            .delete_dataset(dataset_id, |g| {
                dataset_graph::graph_holds_data(&state.store, g)
            })
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        purge_dataset_versions(&state, dataset_id).await;
    }

    // Capture hierarchy before deletion so we can keep graphs consistent and
    // avoid the parent_org_id foreign key blocking the delete.
    let former_parent = state
        .auth_db
        .get_organisation(&org_id)
        .ok()
        .flatten()
        .and_then(|o| o.parent_org_id)
        .filter(|p| !p.is_empty());
    let children = state
        .auth_db
        .list_child_organisations(&org_id)
        .unwrap_or_default();
    // Orphan direct children (promote to top-level) so the FK reference clears.
    for child in &children {
        let _ = state.auth_db.update_organisation(
            &child.id,
            &child.name,
            child.description.as_deref(),
            child.homepage.as_deref(),
            child.identifier.as_deref(),
            child.contact_name.as_deref(),
            child.contact_email.as_deref(),
            child.contact_url.as_deref(),
            child.org_type.as_deref(),
            None,
        );
    }

    state
        .auth_db
        .delete_organisation(&org_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Tear down the org knowledge graph and refresh affected neighbours.
    crate::auth::org_graph::delete_org_metadata_graph(&state.store, &org_id);
    if let Some(p) = former_parent {
        refresh_org_metadata(&state, &p);
    }
    for child in &children {
        refresh_org_metadata(&state, &child.id);
    }

    Ok(StatusCode::NO_CONTENT)
}

/// GET /api/organisations/:org_id/members
pub async fn list_org_members(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Path(org_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if !current_user.is_admin() {
        db.get_org_membership(&current_user.user_id, &org_id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .ok_or_else(|| (StatusCode::FORBIDDEN, "Not a member".to_string()))?;
    }

    let members = db
        .list_org_members(&org_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Flat shape consumed by both frontends (user_id / username / role).
    let response: Vec<serde_json::Value> = members
        .into_iter()
        .map(|(user, role)| {
            serde_json::json!({
                "user_id": user.id,
                "username": user.username,
                "email": user.email,
                "display_name": user.display_name,
                "role": role.as_str(),
            })
        })
        .collect();

    Ok(Json(response))
}

/// POST /api/organisations/:org_id/members
pub async fn add_org_member(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Path(org_id): Path<String>,
    Json(req): Json<AddMemberRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if !current_user.is_admin() {
        match db
            .get_org_membership(&current_user.user_id, &org_id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        {
            Some(Role::Admin) => {}
            _ => return Err((StatusCode::FORBIDDEN, "Admin access required".to_string())),
        }
    }

    let role = Role::from_str(&req.role)
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "Invalid role".to_string()))?;

    // Validate the target user exists before writing a membership row (the DB uses
    // INSERT OR REPLACE with no FK check, so a bogus user_id would otherwise create
    // a phantom membership).
    if db
        .get_user_by_id(&req.user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .is_none()
    {
        return Err((StatusCode::BAD_REQUEST, "User not found".to_string()));
    }

    db.add_org_member(&req.user_id, &org_id, role)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(StatusCode::CREATED)
}

/// DELETE /api/organisations/:org_id/members/:user_id
pub async fn remove_org_member(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Path((org_id, user_id)): Path<(String, String)>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if !current_user.is_admin() {
        match db
            .get_org_membership(&current_user.user_id, &org_id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        {
            Some(Role::Admin) => {}
            _ => return Err((StatusCode::FORBIDDEN, "Admin access required".to_string())),
        }
    }

    // Super admins cannot be removed from any organisation.
    let target = db
        .get_user_by_id(&user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if let Some(u) = target {
        if u.role == SystemRole::SuperAdmin {
            return Err((
                StatusCode::FORBIDDEN,
                "Super admins cannot be removed from an organisation".to_string(),
            ));
        }
    }

    db.remove_org_member(&user_id, &org_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(StatusCode::NO_CONTENT)
}

/// PUT /api/organisations/:org_id/members/:user_id
/// Update the role of an existing member.
pub async fn update_org_member_role(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Path((org_id, user_id)): Path<(String, String)>,
    Json(req): Json<serde_json::Value>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if !current_user.is_admin() {
        match db
            .get_org_membership(&current_user.user_id, &org_id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        {
            Some(Role::Admin) => {}
            _ => return Err((StatusCode::FORBIDDEN, "Admin access required".to_string())),
        }
    }

    let role = req["role"]
        .as_str()
        .and_then(Role::from_str)
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "Invalid or missing role".to_string(),
            )
        })?;

    // add_org_member uses INSERT OR REPLACE so it also handles updates
    db.add_org_member(&user_id, &org_id, role)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(StatusCode::NO_CONTENT)
}

// ─── Group handlers ───────────────────────────────────────────────────────────

/// POST /api/organisations/:org_id/groups
pub async fn create_group(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Path(org_id): Path<String>,
    Json(req): Json<CreateGroupRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if !current_user.is_admin() {
        match db
            .get_org_membership(&current_user.user_id, &org_id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        {
            Some(Role::Admin) => {}
            _ => return Err((StatusCode::FORBIDDEN, "Admin access required".to_string())),
        }
    }

    let id = uuid::Uuid::new_v4().to_string();
    let group = db
        .create_group(&id, &org_id, &req.name, req.parent_group_id.as_deref())
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok((StatusCode::CREATED, Json(group)))
}

/// GET /api/organisations/:org_id/groups
pub async fn list_groups(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Path(org_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if !current_user.is_admin() {
        db.get_org_membership(&current_user.user_id, &org_id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .ok_or_else(|| (StatusCode::FORBIDDEN, "Not a member".to_string()))?;
    }

    let groups = db
        .list_org_groups(&org_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(groups))
}

/// GET /api/organisations/:org_id/groups/:group_id
pub async fn get_group(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Path((org_id, group_id)): Path<(String, String)>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if !current_user.is_admin() {
        db.get_org_membership(&current_user.user_id, &org_id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .ok_or_else(|| (StatusCode::FORBIDDEN, "Not a member".to_string()))?;
    }

    let group = db
        .get_group(&group_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Group not found".to_string()))?;

    if group.org_id != org_id {
        return Err((
            StatusCode::NOT_FOUND,
            "Group not found in this organisation".to_string(),
        ));
    }

    Ok(Json(group))
}

/// PUT /api/organisations/:org_id/groups/:group_id
pub async fn update_group(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Path((org_id, group_id)): Path<(String, String)>,
    Json(req): Json<UpdateGroupRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if !current_user.is_admin() {
        match db
            .get_org_membership(&current_user.user_id, &org_id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        {
            Some(Role::Admin) => {}
            _ => return Err((StatusCode::FORBIDDEN, "Admin access required".to_string())),
        }
    }

    // Confirm the group belongs to this organisation BEFORE mutating. The org-Admin
    // membership check above only proves authority over `org_id`; without this guard
    // an org admin could mutate a group belonging to a *different* org by naming it
    // in the path. Mirrors get_group's org-scope guard.
    let existing = db
        .get_group(&group_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Group not found".to_string()))?;
    if existing.org_id != org_id {
        return Err((
            StatusCode::NOT_FOUND,
            "Group not found in this organisation".to_string(),
        ));
    }

    db.update_group(&group_id, &req.name, req.parent_group_id.as_deref())
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let group = db
        .get_group(&group_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Group not found".to_string()))?;

    Ok(Json(group))
}

/// DELETE /api/organisations/:org_id/groups/:group_id
pub async fn delete_group(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Path((org_id, group_id)): Path<(String, String)>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if !current_user.is_admin() {
        match db
            .get_org_membership(&current_user.user_id, &org_id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        {
            Some(Role::Admin) => {}
            _ => return Err((StatusCode::FORBIDDEN, "Admin access required".to_string())),
        }
    }

    // Confirm the group belongs to this organisation BEFORE deleting. The org-Admin
    // membership check above only proves authority over `org_id`; without this guard
    // an org admin could delete a group belonging to a *different* org by naming it
    // in the path. Mirrors get_group's org-scope guard.
    let existing = db
        .get_group(&group_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Group not found".to_string()))?;
    if existing.org_id != org_id {
        return Err((
            StatusCode::NOT_FOUND,
            "Group not found in this organisation".to_string(),
        ));
    }

    db.delete_group(&group_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(StatusCode::NO_CONTENT)
}

/// Confirm `group_id` names a group that belongs to `org_id`, returning it.
///
/// The membership/admin checks in the group-member handlers only prove authority
/// over `org_id` (the path segment the caller controls); they say nothing about
/// which org the group actually lives in. Without this guard an admin of *any*
/// org could list, add or remove members of another org's group simply by
/// naming that group under their own org's path — a cross-tenant IDOR (and, via
/// add, a self-service privilege escalation). Called unconditionally, so a
/// platform admin also gets a `404` on a mismatch, mirroring the org-scope guard
/// already inlined in `get_group` / `update_group` / `delete_group`.
fn group_in_org(db: &AuthDb, org_id: &str, group_id: &str) -> Result<Group, (StatusCode, String)> {
    db.get_group(group_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .filter(|g| g.org_id == org_id)
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                "Group not found in this organisation".to_string(),
            )
        })
}

/// GET /api/organisations/:org_id/groups/:group_id/members
pub async fn list_group_members(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Path((org_id, group_id)): Path<(String, String)>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if !current_user.is_admin() {
        db.get_org_membership(&current_user.user_id, &org_id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            .ok_or_else(|| (StatusCode::FORBIDDEN, "Not a member".to_string()))?;
    }

    // The group must belong to the org in the path, or a member of any org could
    // read another org's group membership through their own org's path.
    group_in_org(&db, &org_id, &group_id)?;

    let members = db
        .list_group_members(&group_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Flat shape consumed by both frontends (user_id / username / role).
    let response: Vec<serde_json::Value> = members
        .into_iter()
        .map(|(user, role)| {
            serde_json::json!({
                "user_id": user.id,
                "username": user.username,
                "email": user.email,
                "display_name": user.display_name,
                "role": role.as_str(),
            })
        })
        .collect();

    Ok(Json(response))
}

/// POST /api/organisations/:org_id/groups/:group_id/members
pub async fn add_group_member(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Path((org_id, group_id)): Path<(String, String)>,
    Json(req): Json<AddMemberRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if !current_user.is_admin() {
        match db
            .get_org_membership(&current_user.user_id, &org_id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        {
            Some(Role::Admin) => {}
            _ => return Err((StatusCode::FORBIDDEN, "Admin access required".to_string())),
        }
    }

    // The group must belong to the org in the path. Otherwise an admin of any org
    // could add members to another org's group — including themselves, escalating
    // into a tenant they have no authority over.
    group_in_org(&db, &org_id, &group_id)?;

    let role = Role::from_str(&req.role)
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "Invalid role".to_string()))?;

    // Validate the target user exists (INSERT OR REPLACE has no FK check).
    if db
        .get_user_by_id(&req.user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .is_none()
    {
        return Err((StatusCode::BAD_REQUEST, "User not found".to_string()));
    }

    db.add_group_member(&req.user_id, &group_id, role)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(StatusCode::CREATED)
}

/// DELETE /api/organisations/:org_id/groups/:group_id/members/:user_id
pub async fn remove_group_member(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Path((org_id, group_id, user_id)): Path<(String, String, String)>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if !current_user.is_admin() {
        match db
            .get_org_membership(&current_user.user_id, &org_id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        {
            Some(Role::Admin) => {}
            _ => return Err((StatusCode::FORBIDDEN, "Admin access required".to_string())),
        }
    }

    // The group must belong to the org in the path, or an admin of any org could
    // remove members from another org's group through their own org's path.
    group_in_org(&db, &org_id, &group_id)?;

    // Super admins cannot be removed from any group.
    let target = db
        .get_user_by_id(&user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if let Some(u) = target {
        if u.role == SystemRole::SuperAdmin {
            return Err((
                StatusCode::FORBIDDEN,
                "Super admins cannot be removed from a group".to_string(),
            ));
        }
    }

    db.remove_group_member(&user_id, &group_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(StatusCode::NO_CONTENT)
}

// ─── Dataset handlers ─────────────────────────────────────────────────────────

/// POST /api/datasets
pub async fn create_dataset(
    user_opt: Option<Extension<AuthenticatedUser>>,
    State(db): State<Arc<AuthDb>>,
    State(state): State<AppState>,
    Json(req): Json<CreateDatasetRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = require_user(user_opt)?;
    // Guests only create datasets where the deployment has granted it
    // (OTS_GUEST_CAPABILITIES); every other role always may.
    if !current_user.can_create_datasets(&db) {
        return Err((
            StatusCode::FORBIDDEN,
            "This account is not permitted to create datasets".to_string(),
        ));
    }
    let owner_type = OwnerType::from_str(&req.owner_type)
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "Invalid owner_type".to_string()))?;

    let visibility = req
        .visibility
        .as_deref()
        .map(Visibility::from_str)
        .unwrap_or(Some(Visibility::Private))
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "Invalid visibility".to_string()))?;

    // Authorization: a non-admin may only create datasets owned by themselves or
    // by an organisation/group they belong to — otherwise `owner_id` could be
    // forged to impersonate another principal or attribute data to a foreign
    // catalogue. Publishing (visibility=public) additionally requires publisher
    // rights, so the public flag cannot be forged at creation; `update_dataset`
    // enforces the same publisher gate on a later widening to public, so the two
    // paths into a public dataset are gated identically.
    if !current_user.is_admin() {
        if !db
            .can_act_as_owner(&current_user.user_id, owner_type, &req.owner_id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        {
            return Err((
                StatusCode::FORBIDDEN,
                "You may only create datasets owned by yourself or an organisation/group you belong to"
                    .to_string(),
            ));
        }
        if visibility == Visibility::Public && !current_user.is_publisher() {
            return Err((
                StatusCode::FORBIDDEN,
                "Publisher access is required to create a public dataset".to_string(),
            ));
        }
    }

    // Human-readable, unique slug id → IRI `{base}/dataset/{id}` reads semantically
    // (e.g. `…/dataset/bridge-inventory`) instead of exposing a raw UUID.
    let id = unique_dataset_slug(&db, &req.name);
    let graph_role = parse_graph_role(req.graph_role.as_deref())?;
    let dataset = db
        .create_dataset(
            &id,
            &req.name,
            req.description.as_deref(),
            owner_type,
            &req.owner_id,
            visibility,
            graph_role,
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Set model conformance if provided
    if req.conforms_to_model.is_some() || req.conforms_to_version.is_some() {
        db.update_dataset_conformance(
            &id,
            req.conforms_to_model.as_deref(),
            req.conforms_to_version.as_deref(),
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }

    let dataset = db
        .get_dataset(&id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .unwrap_or(dataset);

    // Auto-provision a default SPARQL service so the dataset is immediately
    // queryable via /api/datasets/:id/services/sparql/sparql without any
    // manual setup step.
    let svc_id = uuid::Uuid::new_v4().to_string();
    let _ = db.create_sparql_service(&svc_id, &id, "SPARQL Endpoint", "sparql", None);

    // Write the DCAT metadata named graph for the new dataset, enforcing the
    // built-in dataset-structure SHACL model. A well-formed dataset always
    // carries title/identifier/visibility (emitted by the writer) so this only
    // trips on genuinely malformed metadata — rejected as 422 + report.
    if let Err(report) = dataset_graph::write_dataset_metadata_graph_checked(
        &state.store,
        &state.base_url,
        &dataset,
        &[],
    ) {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            serde_json::to_string(&report)
                .unwrap_or_else(|_| "dataset metadata failed validation".to_string()),
        ));
    }

    // Surface the canonical dataset IRI alongside the raw fields so clients can
    // immediately mint graph IRIs under `{dataset_iri}/...` (which the bulk-import
    // write boundary admits) — important for the import wizard's lazy
    // create-then-import flow, where the new id isn't known until now.
    let mut body = serde_json::to_value(&dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if let Some(obj) = body.as_object_mut() {
        obj.insert(
            "dataset_iri".to_string(),
            serde_json::Value::String(dataset_graph::dataset_iri(&state.base_url, &dataset.id)),
        );
    }
    Ok((StatusCode::CREATED, Json(body)))
}

/// GET /api/datasets
pub async fn list_datasets(
    user: Option<Extension<AuthenticatedUser>>,
    State(db): State<Arc<AuthDb>>,
    State(base_url): State<crate::server::BaseUrl>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let user_id = user.as_ref().map(|u| u.user_id.as_str());
    let datasets = db
        .list_accessible_datasets(user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    // Distinct roles per dataset, fetched once for the whole list.
    let mut roles_by_dataset = db.all_dataset_roles().unwrap_or_default();
    // The private graphs the caller may not read, looked up once for the
    // whole list: a record names none of them as its shapes graph. A failed
    // lookup withholds every shapes graph (an admin needs none).
    let withheld = crate::auth::acl::withheld_private_graphs(&db, user.as_deref());
    if let Err(e) = &withheld {
        tracing::warn!("private graph flags unreadable, shapes graphs withheld: {e}");
    }

    let views: Vec<DatasetView> = datasets
        .into_iter()
        .map(|ds| {
            let DatasetRecord {
                dataset: ds,
                shapes_graph_withheld,
            } = record_for_reader(ds, |g| withheld.as_ref().map_or(true, |w| w.contains(g)));
            let effective_role = db.effective_dataset_role(user_id, &ds).ok().flatten();
            let can_write = effective_role.map(|r| r.can_write()).unwrap_or(false);
            let can_manage = effective_role.map(|r| r.can_manage()).unwrap_or(false);
            let mut roles = roles_by_dataset.remove(&ds.id).unwrap_or_default();
            // Fall back to the dataset-level role tag if no per-graph roles exist.
            if roles.is_empty() {
                if let Some(r) = ds.graph_role {
                    roles.push(r);
                }
            }
            let dataset_iri = dataset_graph::dataset_iri(&base_url.0, &ds.id);
            DatasetView {
                dataset: ds,
                dataset_iri,
                can_write,
                can_manage,
                effective_role,
                roles,
                shapes_graph_withheld,
            }
        })
        .collect();

    Ok(Json(views))
}

/// GET /api/datasets/:dataset_id
/// GET /api/datasets/:dataset_id/permissions/me — the caller's effective
/// access on one dataset, evaluated through the full ACL stack (system role,
/// ownership, org/group membership × visibility, grants, public readability).
///
/// For services that must answer "may this user write this dataset?"
/// server-side — e.g. an external validation service's owner-gated runs — without
/// re-deriving ACL logic. Anonymous callers get the public-visibility answer;
/// an existing-but-invisible dataset answers 404 (not 403) so the endpoint
/// cannot be used to probe private dataset ids.
pub async fn dataset_permissions_me(
    user: Option<Extension<AuthenticatedUser>>,
    State(db): State<Arc<AuthDb>>,
    Path(dataset_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    let user_id = user.as_ref().map(|u| u.user_id.as_str());
    let role = db
        .effective_dataset_role(user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let Some(role) = role else {
        // No access at all: indistinguishable from a nonexistent dataset.
        return Err((StatusCode::NOT_FOUND, "Dataset not found".to_string()));
    };
    Ok(Json(serde_json::json!({
        "dataset_id": dataset.id,
        "role": role.as_str(),
        "read": role.can_read(),
        "write": role.can_write(),
        "manage": role.can_manage(),
    })))
}

pub async fn get_dataset(
    user: Option<Extension<AuthenticatedUser>>,
    State(db): State<Arc<AuthDb>>,
    State(base_url): State<crate::server::BaseUrl>,
    Path(dataset_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    let user_id = user.as_ref().map(|u| u.user_id.as_str());
    if !db
        .can_access_dataset(user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Access denied".to_string()));
    }

    // Best-effort private usage telemetry (powers the "recently used" ranking).
    let _ = db.record_dataset_usage(&dataset_id, user_id, "view");

    let effective_role = db.effective_dataset_role(user_id, &dataset).ok().flatten();
    let can_write = effective_role.map(|r| r.can_write()).unwrap_or(false);
    let can_manage = effective_role.map(|r| r.can_manage()).unwrap_or(false);
    let mut roles: Vec<crate::auth::models::GraphKind> = db
        .list_dataset_graph_entries(&dataset.id)
        .map(|entries| {
            let mut rs: Vec<_> = entries.into_iter().filter_map(|e| e.graph_role).collect();
            rs.sort_by_key(|r| r.as_str());
            rs.dedup();
            rs
        })
        .unwrap_or_default();
    if roles.is_empty() {
        if let Some(r) = dataset.graph_role {
            roles.push(r);
        }
    }
    let dataset_iri = dataset_graph::dataset_iri(&base_url.0, &dataset.id);
    let DatasetRecord {
        dataset,
        shapes_graph_withheld,
    } = record_for_reader(dataset, |g| shapes_link_withheld(&db, user.as_deref(), g));
    Ok(Json(DatasetView {
        dataset,
        dataset_iri,
        can_write,
        can_manage,
        effective_role,
        roles,
        shapes_graph_withheld,
    }))
}

/// GET /api/me/dataset-usage — the calling user's OWN dataset usage, aggregated
/// per dataset (count + last used), most-used first. This is the caller reading
/// their own footprint (used to rank "recently used / use a lot"); it never
/// exposes anyone else's activity.
pub async fn my_dataset_usage(
    user_opt: Option<Extension<AuthenticatedUser>>,
    State(db): State<Arc<AuthDb>>,
) -> Result<Json<Vec<DatasetUsageStat>>, (StatusCode, String)> {
    let current_user = require_user(user_opt)?;
    let stats = db
        .dataset_usage_for_user(&current_user.user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(stats))
}

#[derive(Debug, Deserialize)]
pub struct UsageQuery {
    pub since: Option<String>,
    pub limit: Option<i64>,
}

/// GET /api/admin/dataset-usage — cross-user dataset usage aggregate. This is
/// private activity data, so it is super_admin only (the route layer requires
/// admin; the explicit check below narrows it to super_admin).
pub async fn admin_dataset_usage(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Query(q): Query<UsageQuery>,
) -> Result<Json<Vec<DatasetUsageStat>>, (StatusCode, String)> {
    if current_user.role != SystemRole::SuperAdmin {
        return Err((StatusCode::FORBIDDEN, "super_admin only".into()));
    }
    let limit = q.limit.unwrap_or(1000).clamp(1, 100_000);
    let stats = db
        .dataset_usage_all(q.since.as_deref(), limit)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(stats))
}

/// PUT /api/datasets/:dataset_id
pub async fn update_dataset(
    user_opt: Option<Extension<AuthenticatedUser>>,
    State(db): State<Arc<AuthDb>>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
    Json(req): Json<UpdateDatasetRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = require_user(user_opt)?;
    let dataset = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    if !db
        .can_write_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Write access required".to_string()));
    }

    let visibility = Visibility::from_str(&req.visibility)
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "Invalid visibility".to_string()))?;

    // Changing visibility (especially widening to public) is an owner/manager
    // action, not a plain write: a mere Editor (e.g. a regular org member on a
    // `members`-visibility org dataset) must not be able to publish it.
    if visibility != dataset.visibility
        && !db
            .can_manage_dataset(&current_user.user_id, &dataset)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((
            StatusCode::FORBIDDEN,
            "Manage access required to change visibility".to_string(),
        ));
    }

    // Publishing (widening to public) additionally requires publisher rights —
    // the same gate `create_dataset` applies to public creation. Manage access
    // alone is not enough: an owner/manager without the publish capability could
    // otherwise create a dataset private and then PUT it public, sidestepping the
    // creation-time gate entirely. Only the transition *into* public is gated, so
    // an unchanged or narrowing visibility (and editing an already-public
    // dataset's metadata, which the frontend resends with the current visibility)
    // is unaffected. `is_publisher()` already covers platform admins.
    if visibility == Visibility::Public
        && dataset.visibility != Visibility::Public
        && !current_user.is_publisher()
    {
        return Err((
            StatusCode::FORBIDDEN,
            "Publisher access is required to make a dataset public".to_string(),
        ));
    }

    // Reject unsafe URL schemes before they reach storage (these surface as
    // <a href> on the dataset's public DCAT metadata page).
    validate_metadata_url("license", req.license.as_deref())?;
    validate_metadata_url("spatial", req.spatial.as_deref())?;
    validate_metadata_url("landing_page", req.landing_page.as_deref())?;
    validate_metadata_url("contact_url", req.contact_url.as_deref())?;
    let coverage = crate::dcat::catalog::check_coverage(
        req.temporal_start.as_deref(),
        req.temporal_end.as_deref(),
        req.accrual_periodicity.as_deref(),
    )
    .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    validate_metadata_url(
        "accrual_periodicity",
        coverage.accrual_periodicity.as_deref(),
    )?;

    db.update_dataset(
        &dataset_id,
        &req.name,
        req.description.as_deref(),
        visibility,
    )
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Update model conformance
    db.update_dataset_conformance(
        &dataset_id,
        req.conforms_to_model.as_deref(),
        req.conforms_to_version.as_deref(),
    )
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Update DCAT / ADMS / VoID metadata fields.
    // Themes and keywords arrive as Vec<String> and are stored as JSON arrays.
    let themes_json = req
        .themes
        .as_ref()
        .map(|v| serde_json::to_string(v).unwrap_or_default());
    let keywords_json = req
        .keywords
        .as_ref()
        .map(|v| serde_json::to_string(v).unwrap_or_default());
    db.update_dataset_metadata(
        &dataset_id,
        req.license.as_deref(),
        themes_json.as_deref(),
        keywords_json.as_deref(),
        req.contact_name.as_deref(),
        req.contact_email.as_deref(),
        req.contact_url.as_deref(),
        req.adms_status.as_deref(),
        req.version_notes.as_deref(),
        req.spatial.as_deref(),
        req.landing_page.as_deref(),
    )
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    db.update_dataset_coverage(
        &dataset_id,
        coverage.temporal_start.as_deref(),
        coverage.temporal_end.as_deref(),
        coverage.accrual_periodicity.as_deref(),
    )
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let updated = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    // Rewrite the DCAT metadata named graph.
    refresh_dataset_metadata(&state, &dataset_id);

    // A writer of this dataset need not be a reader of a private graph of
    // another dataset linked as its shapes graph.
    Ok(Json(record_for_reader(updated, |g| {
        shapes_link_withheld(&db, Some(&current_user), g)
    })))
}

/// DELETE /api/datasets/:dataset_id
pub async fn delete_dataset(
    user_opt: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = require_user(user_opt)?;
    let dataset = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    // Deleting a dataset is a destructive/structural operation, not a plain data
    // write: gate it on manage (owner/admin), matching update_dataset's policy for
    // structural changes. A mere Editor must not be able to delete the dataset.
    if !state
        .auth_db
        .can_manage_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Manage access required".to_string()));
    }

    // Delete the named graphs associated with this dataset from Oxigraph, but only
    // those that are the dataset's own (or the caller may delete directly), that
    // no other dataset still uses and that are neither system, SHACL Studio nor
    // model-registry graphs (`graphs_deletable_with_dataset`; a lookup error keeps
    // the graph). Run the whole sequence off the async runtime under the write
    // timeout: this can touch many (potentially large) graphs, and a stalled store
    // must not pin a Tokio worker or block reads/liveness. Individual deletes stay
    // best-effort (a graph may already be absent); a timeout aborts the batch with
    // 503.
    let mut graph_iris = state
        .auth_db
        .list_dataset_graphs(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    // The shapes graph is stored only in the datasets table (not listed in
    // dataset_graphs), so it is added explicitly or it is orphaned in Oxigraph;
    // it goes through the same filter. Only a shapes graph the dataset owns
    // is a candidate (`shapes_graph_goes_with_dataset`): any other one is
    // merely linked (a shapes graph the dataset wrote outside its namespace
    // is registered to it, and listed above).
    if let Some(shapes_iri) = dataset.shapes_graph_iri.clone().filter(|g| {
        dataset_graph::shapes_graph_goes_with_dataset(
            &state.auth_db,
            &state.base_url,
            &dataset_id,
            g,
        )
    }) {
        graph_iris.push(shapes_iri);
    }
    let store = state.store.clone();
    let auth_db = state.auth_db.clone();
    let base_url = state.base_url.clone();
    let del_dataset_id = dataset_id.clone();
    let actor = current_user.clone();
    let meta_graph = dataset_graph::dataset_metadata_graph_iri(&dataset_id);
    let write_timeout = std::time::Duration::from_secs(state.write_timeout_secs);
    let removed_graphs = tokio::time::timeout(
        write_timeout,
        tokio::task::spawn_blocking(move || {
            let removed = dataset_graph::graphs_deletable_with_dataset(
                &store,
                &auth_db,
                &base_url,
                &del_dataset_id,
                &graph_iris,
                &actor,
            );
            for iri in &removed {
                let _ = store.graph_store_delete(Some(iri.as_str()));
            }
            // The DCAT metadata named graph for this dataset.
            let _ = store.graph_store_delete(Some(&meta_graph));
            removed
        }),
    )
    .await
    .map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "Dataset delete timed out".to_string(),
        )
    })?
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("dataset delete task panicked: {e}"),
        )
    })?;

    remove_deleted_dataset_bindings(&state, &dataset_id, &removed_graphs)?;
    // The store deletes above kept some graphs. Each that the dataset held
    // as private stays private by its name, whatever else names it
    // (`AuthDb::delete_dataset`).
    state
        .auth_db
        .delete_dataset(&dataset_id, |g| {
            dataset_graph::graph_holds_data(&state.store, g)
        })
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    purge_dataset_versions(&state, &dataset_id).await;

    Ok(StatusCode::NO_CONTENT)
}

/// A deleted dataset's SHACL Studio bindings go with it: the dataset's own
/// (`{base}/dataset/{id}`) and those of each graph the delete removed from
/// the store. Bindings are keyed by IRI, and a dataset id is a slug of its
/// name that is free again after the delete: left behind, they passed to the
/// next dataset of that name, or to a graph written again under a removed
/// graph's name, which then served the bound shapes (form manifest,
/// effective shapes) to its readers and was gated by them. A graph the delete
/// keeps keeps its bindings, which travel with it.
///
/// Runs before the dataset row goes, so a failure leaves the dataset, and its
/// id, in place.
fn remove_deleted_dataset_bindings(
    state: &AppState,
    dataset_id: &str,
    removed_graphs: &[String],
) -> Result<(), (StatusCode, String)> {
    let dataset_iri =
        crate::shacl_studio::bindings::dataset_target_iri(&state.base_url, dataset_id);
    for target in std::iter::once(&dataset_iri).chain(removed_graphs) {
        crate::shacl_studio::bindings::remove_target_bindings(&state.store, target).map_err(
            |e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!(
                        "The SHACL bindings of <{target}> could not be removed, so dataset \
                         '{dataset_id}' was kept (its graphs may already be deleted): {e}"
                    ),
                )
            },
        )?;
    }
    Ok(())
}

/// A deleted dataset's versions go with it: snapshot and built graphs,
/// validation graphs, registry records, change-log pins. They used to stay
/// behind — taking disk, holding back the change log's retention, and
/// showing up for a new dataset that reused the id. Best-effort.
async fn purge_dataset_versions(state: &AppState, dataset_id: &str) {
    let version_lock = crate::dataset_versions::lock::dataset(dataset_id);
    let _held = version_lock.lock().await;
    let st = state.clone();
    let id = dataset_id.to_string();
    match tokio::task::spawn_blocking(move || {
        crate::dataset_versions::handlers::purge_all_for_dataset(&st, &id)
    })
    .await
    {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => tracing::warn!(
            "versions of deleted dataset {dataset_id} not purged: {}",
            e.message()
        ),
        Err(e) => tracing::warn!("versions of deleted dataset {dataset_id} not purged: {e}"),
    }
}

// ─── Dataset Graphs handlers ──────────────────────────────────────────────────

/// GET /api/datasets/:dataset_id/graphs
pub async fn list_dataset_graphs(
    user: Option<Extension<AuthenticatedUser>>,
    State(db): State<Arc<AuthDb>>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    let user_id = user.as_ref().map(|u| u.user_id.as_str());
    let effective_role = db
        .effective_dataset_role(user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let role = match effective_role {
        Some(r) => r,
        None => return Err((StatusCode::FORBIDDEN, "Access denied".to_string())),
    };
    // Private graphs are only visible to writers (owner / maintainer / admin).
    let can_see_private = role.can_write();

    // Return rich entries { graph_iri, graph_role, private, triple_count } so the UI can
    // show names, role badges, privacy state, and sizes (the bare string list was
    // unusable client-side).
    let entries = db
        .list_dataset_graph_entries(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let entries: Vec<_> = entries
        .into_iter()
        .filter(|e| can_see_private || !e.private)
        .collect();
    // A shapes graph that is a requirement profile names the graphs of its
    // base (`profile_of`). Its role stays `shapes`; every other entry is as it
    // was.
    let shapes: Vec<String> = entries
        .iter()
        .filter(|e| matches!(e.graph_role, Some(crate::auth::models::GraphKind::Shapes)))
        .map(|e| e.graph_iri.clone())
        .collect();
    let mut profile_of =
        crate::shacl_profiles::dataset_profile_of(&state, &dataset, user.as_deref(), &shapes);
    let graphs: Vec<serde_json::Value> = entries
        .into_iter()
        .map(|e| {
            let triple_count = state.store.graph_count_cached(Some(&e.graph_iri));
            let mut entry = serde_json::json!({
                "graph_iri": e.graph_iri,
                "graph_role": e.graph_role.map(|r| r.as_str()),
                "private": e.private,
                "triple_count": triple_count,
            });
            if let Some(bases) = profile_of.remove(&e.graph_iri) {
                entry["profile_of"] = serde_json::json!(bases);
            }
            entry
        })
        .collect();

    Ok(Json(graphs))
}

/// GET /api/datasets/:dataset_id/commits — provenance trail for writes touching
/// any graph registered to this dataset. Readable by anyone with dataset access;
/// the actor of a commit only by `OTS_ACTOR_VISIBILITY`'s audience.
pub async fn list_dataset_commits(
    user: Option<Extension<AuthenticatedUser>>,
    State(db): State<Arc<AuthDb>>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
    Query(params): Query<crate::commit_log::CommitsParams>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    let user_id = user.as_ref().map(|u| u.user_id.as_str());
    if !db
        .can_access_dataset(user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Access denied".to_string()));
    }

    // Scope the commit log to the graphs this caller may READ: a viewer (or an
    // anonymous caller on a public dataset) must not see private graphs' commit
    // history (graph IRI, message, add/remove counts, actor). Writers still see
    // every registered graph's provenance.
    let graphs = db
        .list_readable_dataset_graphs(user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let scope = crate::commit_log::CommitScope::Graphs(graphs.clone());
    let mut commits = crate::commit_log::list_commits(&state.store, &scope, &params.to_query());
    // A commit can touch graphs the caller may not read besides the one that
    // put it in this trail (one update over a public and a private graph, or
    // over two datasets): those are not named.
    for c in &mut commits {
        c.affected_graphs.retain(|g| graphs.contains(g));
    }
    // Who made a commit is for `OTS_ACTOR_VISIBILITY`'s audience; below it the
    // trail keeps its messages, times and counts and names nobody.
    if crate::auth::policy::shows_actors(db.as_ref(), &dataset, user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        crate::commit_log::resolve_actors(db.as_ref(), &mut commits);
    } else {
        crate::commit_log::withhold_actors(&mut commits);
    }
    Ok(Json(commits))
}

/// POST /api/datasets/:dataset_id/graphs
pub async fn add_dataset_graph(
    user_opt: Option<Extension<AuthenticatedUser>>,
    State(db): State<Arc<AuthDb>>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
    Json(req): Json<GraphIriRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = require_user(user_opt)?;
    let dataset = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    if !db
        .can_write_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Write access required".to_string()));
    }

    // Per-graph registration boundary. `can_write_dataset` only proves the caller
    // may write *into this dataset*; it does not constrain which graph IRI they
    // attach to it. Without this gate a writer could register another tenant's
    // private graph IRI to their own dataset and then read it, since
    // `get_accessible_graph_iris` makes any graph registered to an accessible
    // dataset readable (cross-tenant read — the IDOR the bulk-import path already
    // defends against), and write or delete it, since a dataset's editors
    // import into and detach its graphs: a graph that already holds data is
    // attached only by a caller who may write it directly. A model-registry
    // graph is refused for everyone, admins included: registered, it could be
    // bulk-imported over past the registry's licence checks and wiped by a
    // detach. Admins are otherwise unrestricted.
    let claim = match crate::auth::dataset_graph::gate_dataset_graph_target(
        &state.store,
        &db,
        &state.base_url,
        &dataset_id,
        &req.graph_iri,
        &current_user,
    ) {
        Ok(claim) => claim,
        Err(msg) => {
            state.audit.log_denied(
                Some(current_user.user_id.clone()),
                None,
                "dataset_graph",
                &dataset_id,
                "register_graph",
                None,
            );
            return Err((StatusCode::FORBIDDEN, msg));
        }
    };

    crate::auth::dataset_graph::register_claimed_graph(&db, &dataset_id, &req.graph_iri, claim)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Rewrite DCAT metadata graph to include the new void:subset entry.
    refresh_dataset_metadata(&state, &dataset_id);

    Ok(StatusCode::CREATED)
}

/// DELETE /api/datasets/:dataset_id/graphs
pub async fn remove_dataset_graph(
    user_opt: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
    Json(req): Json<GraphIriRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = require_user(user_opt)?;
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

    // Whether the stored graph goes too, decided while the registration (and
    // the origin it records) still exists: only a graph that is the dataset's
    // own — in its namespace, created by it, or one the caller may delete
    // directly — that no other dataset uses, that is not this dataset's own
    // shapes graph, and that is neither a system, SHACL Studio nor
    // model-registry graph (a registration made before registry graphs were
    // refused only loses its row). Any lookup error keeps the graph.
    let own_shapes_graph = dataset.shapes_graph_iri.as_deref() == Some(req.graph_iri.as_str());
    let deletable = !own_shapes_graph
        && !dataset_graph::graphs_deletable_with_dataset(
            &state.store,
            &state.auth_db,
            &state.base_url,
            &dataset_id,
            std::slice::from_ref(&req.graph_iri),
            &current_user,
        )
        .is_empty();

    // Only a registration this dataset actually had is removed, and only then may
    // the stored graph go: detaching a graph the dataset never registered must not
    // delete whatever graph of that name exists (the model registry, a kept
    // no-derivatives copy, another user's model).
    let removed = state
        .auth_db
        .remove_dataset_graph(&dataset_id, &req.graph_iri)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !removed {
        return Err((
            StatusCode::NOT_FOUND,
            format!(
                "Graph <{}> is not registered to dataset '{dataset_id}'",
                req.graph_iri
            ),
        ));
    }
    if deletable {
        let _ = state.store.graph_store_delete(Some(req.graph_iri.as_str()));
    }

    // Rewrite DCAT metadata graph to remove the void:subset entry.
    refresh_dataset_metadata(&state, &dataset_id);

    Ok(StatusCode::NO_CONTENT)
}

/// PATCH /api/datasets/:dataset_id/graphs
/// Update the `graph_role` of an already-registered dataset graph.
pub async fn patch_dataset_graph_role(
    user_opt: Option<Extension<AuthenticatedUser>>,
    State(db): State<Arc<AuthDb>>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
    Json(req): Json<PatchDatasetGraphRoleRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = require_user(user_opt)?;
    let dataset = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    if !db
        .can_write_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Write access required".to_string()));
    }

    // Only a graph registered to this dataset has a role or a privacy flag
    // here. The role update below adopts a shapes graph into the SHACL Studio
    // Library, owned by the dataset's owner, so naming any other graph would
    // hand the dataset's members the Studio's hold on someone else's graph.
    if !db
        .dataset_has_graph(&dataset_id, &req.graph_iri)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((
            StatusCode::NOT_FOUND,
            format!(
                "Graph <{}> is not registered to dataset '{dataset_id}'",
                req.graph_iri
            ),
        ));
    }

    // A request carrying `private` is a privacy toggle and leaves the role
    // untouched; otherwise it is a role update (where a null role clears it).
    if let Some(private) = req.private {
        // The private statement-provenance graph holds the annotations of the
        // dataset's private graphs, which are those graphs' statements: it
        // is private for as long as it exists.
        if !private
            && req.graph_iri == crate::provenance::private_statement_provenance_graph(&dataset_id)
        {
            return Err((
                StatusCode::FORBIDDEN,
                format!(
                    "Graph <{}> holds the statement provenance of the dataset's private graphs \
                     and stays private.",
                    req.graph_iri
                ),
            ));
        }
        db.set_dataset_graph_private(&dataset_id, &req.graph_iri, private)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        if private {
            // A validation report on the graph goes with it.
            crate::server::routes::report_graphs_follow_private_graph(&state, &req.graph_iri)
                .map_err(|e| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!(
                            "The graph is private now, but the validation reports on it could \
                             not all follow: {e}"
                        ),
                    )
                })?;
            // So does its statement provenance: an annotation is the
            // statement. Before the response, so a caller told the graph is
            // private finds nothing of it left where the dataset's readers
            // read; the change-log consumer repeats the move on its next
            // tick should this one fail.
            let st = state.clone();
            let (ds, graph) = (dataset_id.clone(), req.graph_iri.clone());
            let followed = match tokio::task::spawn_blocking(move || {
                crate::statement_provenance::follow_private_graph(&st, &ds, &graph)
            })
            .await
            {
                Ok(moved) => moved,
                Err(e) => Err(anyhow::anyhow!("{e}")),
            };
            if let Err(e) = followed {
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!(
                        "The graph is private now, but its statement provenance could not all \
                         follow: {e}"
                    ),
                ));
            }
        }
    } else {
        let graph_role = parse_graph_role(req.graph_role.as_deref())?;
        db.set_dataset_graph_role(&dataset_id, &req.graph_iri, graph_role)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

        // "Set role: Shapes" — adopt the graph into the SHACL Studio Library
        // and bind it to the dataset so the shapes become visible and effective
        // (idempotent; best-effort, never fails the role update).
        if graph_role == Some(GraphKind::Shapes) {
            if let Err(e) = crate::shacl_studio::registration::auto_register_dataset_shapes_graph(
                &state,
                &dataset,
                &req.graph_iri,
                Some(&current_user.user_id),
            ) {
                tracing::warn!(
                    "failed to auto-register shapes graph <{}> for dataset {dataset_id}: {e}",
                    req.graph_iri
                );
            }
        }

        // Rewrite DCAT metadata graph to reflect updated ots:graphRole triples.
        refresh_dataset_metadata(&state, &dataset_id);
    }

    Ok(StatusCode::NO_CONTENT)
}

// ─── SPARQL Service handlers ──────────────────────────────────────────────────

/// The SPARQL service `service_id`, provided it belongs to `dataset_id`.
///
/// Every `/api/datasets/:dataset_id/services/:service_id` handler authorizes
/// the caller against the dataset in the path, so a service of any other
/// dataset must be as absent as one that does not exist (404). Otherwise a
/// writer of one dataset could read, rename, delete or re-scope another
/// dataset's service through their own.
fn dataset_service(
    db: &AuthDb,
    dataset_id: &str,
    service_id: &str,
) -> Result<SparqlService, (StatusCode, String)> {
    db.get_sparql_service(service_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .filter(|s| s.dataset_id == dataset_id)
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Service not found".to_string()))
}

/// POST /api/datasets/:dataset_id/services
pub async fn create_service(
    user_opt: Option<Extension<AuthenticatedUser>>,
    State(db): State<Arc<AuthDb>>,
    Path(dataset_id): Path<String>,
    Json(req): Json<CreateServiceRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = require_user(user_opt)?;
    let dataset = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    if !db
        .can_write_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Write access required".to_string()));
    }

    // Idempotent: the default `sparql` service is auto-created with the dataset,
    // and clients may also request it — return the existing one instead of a
    // UNIQUE-constraint 500.
    if let Ok(Some(existing)) = db.get_sparql_service_by_slug(&dataset_id, &req.slug) {
        return Ok((StatusCode::OK, Json(existing)));
    }

    let id = uuid::Uuid::new_v4().to_string();
    let service = db
        .create_sparql_service(
            &id,
            &dataset_id,
            &req.name,
            &req.slug,
            req.description.as_deref(),
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok((StatusCode::CREATED, Json(service)))
}

/// GET /api/datasets/:dataset_id/services
pub async fn list_services(
    user: Option<Extension<AuthenticatedUser>>,
    State(db): State<Arc<AuthDb>>,
    Path(dataset_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    let user_id = user.as_ref().map(|u| u.user_id.as_str());
    if !db
        .can_access_dataset(user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Access denied".to_string()));
    }

    let services = db
        .list_dataset_services(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(services))
}

/// GET /api/datasets/:dataset_id/services/:service_id
pub async fn get_service(
    user: Option<Extension<AuthenticatedUser>>,
    State(db): State<Arc<AuthDb>>,
    Path((dataset_id, service_id)): Path<(String, String)>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    let user_id = user.as_ref().map(|u| u.user_id.as_str());
    if !db
        .can_access_dataset(user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Access denied".to_string()));
    }

    let service = dataset_service(&db, &dataset_id, &service_id)?;

    Ok(Json(service))
}

/// PUT /api/datasets/:dataset_id/services/:service_id
pub async fn update_service(
    user_opt: Option<Extension<AuthenticatedUser>>,
    State(db): State<Arc<AuthDb>>,
    Path((dataset_id, service_id)): Path<(String, String)>,
    Json(req): Json<UpdateServiceRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = require_user(user_opt)?;
    let dataset = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    if !db
        .can_write_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Write access required".to_string()));
    }
    dataset_service(&db, &dataset_id, &service_id)?;

    db.update_sparql_service(
        &service_id,
        &req.name,
        req.description.as_deref(),
        req.is_active,
    )
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let service = dataset_service(&db, &dataset_id, &service_id)?;

    Ok(Json(service))
}

/// DELETE /api/datasets/:dataset_id/services/:service_id
pub async fn delete_service(
    user_opt: Option<Extension<AuthenticatedUser>>,
    State(db): State<Arc<AuthDb>>,
    Path((dataset_id, service_id)): Path<(String, String)>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = require_user(user_opt)?;
    let dataset = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    if !db
        .can_write_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Write access required".to_string()));
    }
    dataset_service(&db, &dataset_id, &service_id)?;

    db.delete_sparql_service(&service_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(StatusCode::NO_CONTENT)
}

/// POST /api/datasets/:dataset_id/services/:service_id/graphs
///
/// A service serves its graphs to everyone who may read the dataset, so a
/// writer may add only a graph the dataset holds
/// ([`dataset_graph::dataset_holds_graph`]): otherwise any writer could scope
/// a service of their own dataset to another tenant's private graph or a
/// `urn:system:` graph and read it through the service. An admin may name
/// any graph, but the service serves it only while the dataset holds it
/// (the query path drops the rest), so exposing a foreign graph still takes
/// registering it to the dataset.
pub async fn add_service_graph(
    user_opt: Option<Extension<AuthenticatedUser>>,
    State(db): State<Arc<AuthDb>>,
    State(state): State<AppState>,
    Path((dataset_id, service_id)): Path<(String, String)>,
    Json(req): Json<GraphIriRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = require_user(user_opt)?;
    let dataset = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    if !db
        .can_write_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Write access required".to_string()));
    }
    dataset_service(&db, &dataset_id, &service_id)?;

    if !current_user.is_admin()
        && !dataset_graph::dataset_holds_graph(&db, &state.base_url, &dataset_id, &req.graph_iri)
    {
        state.audit.log_denied(
            Some(current_user.user_id.clone()),
            None,
            "sparql_service",
            &service_id,
            "add_service_graph",
            None,
        );
        return Err((
            StatusCode::FORBIDDEN,
            format!(
                "Graph <{}> is not a graph of dataset '{dataset_id}'. A service may serve only \
                 the dataset's own graphs: inside its namespace, its metadata, report and asset \
                 graphs, and the graphs registered to it.",
                req.graph_iri
            ),
        ));
    }

    db.add_service_graph(&service_id, &req.graph_iri)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(StatusCode::CREATED)
}

/// DELETE /api/datasets/:dataset_id/services/:service_id/graphs
pub async fn remove_service_graph(
    user_opt: Option<Extension<AuthenticatedUser>>,
    State(db): State<Arc<AuthDb>>,
    Path((dataset_id, service_id)): Path<(String, String)>,
    Json(req): Json<GraphIriRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = require_user(user_opt)?;
    let dataset = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    if !db
        .can_write_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Write access required".to_string()));
    }
    // Removing narrows the service, so any graph may go, including one the
    // dataset no longer holds; only the service must be this dataset's.
    dataset_service(&db, &dataset_id, &service_id)?;

    db.remove_service_graph(&service_id, &req.graph_iri)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(StatusCode::NO_CONTENT)
}

/// GET /api/datasets/:dataset_id/services/:service_id/graphs
pub async fn list_service_graphs(
    user: Option<Extension<AuthenticatedUser>>,
    State(db): State<Arc<AuthDb>>,
    Path((dataset_id, service_id)): Path<(String, String)>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    let user_id = user.as_ref().map(|u| u.user_id.as_str());
    if !db
        .can_access_dataset(user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Access denied".to_string()));
    }
    dataset_service(&db, &dataset_id, &service_id)?;

    let graphs = db
        .list_service_graphs(&service_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(graphs))
}

// ─── User admin handlers (legacy, kept for backward compat) ──────────────────

/// GET /api/users/public — returns minimal public info (id, username, avatar_key).
/// No authentication required.
///
/// The endpoint exists so the UI can put a name and an avatar on the owner chip
/// of something the caller is already looking at. It used to answer with every
/// active account on the instance, to anybody, which turned that label lookup
/// into an account-enumeration surface: a stranger could read off the whole
/// roster of a private deployment. The list is therefore scoped to the users the
/// caller could already infer — the owners of the datasets it may read (for an
/// anonymous caller, the public ones), the members of the organisations it
/// belongs to (which it may already read through
/// `/api/organisations/:org_id/members`), and itself. Only an admin still sees
/// everyone, matching the admin directory at `GET /api/users`. The JSON shape
/// and the status codes are unchanged; only the membership of the list is.
pub async fn list_public_users(
    user: Option<Extension<AuthenticatedUser>>,
    State(db): State<Arc<AuthDb>>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let caller = user.as_ref().map(|Extension(u)| u);

    // `None` means "no scoping": an admin has an effective role on every
    // resource, so computing the visible set would only ever return everybody.
    //
    // For every other caller the set is assembled from prefetched bulk reads and
    // then intersected in memory. `list_accessible_datasets` resolves the whole
    // dataset table in one pass plus a fixed number of per-caller authorization
    // queries, and each organisation the caller belongs to costs one more query
    // — a handful, not one per user. The endpoint stays O(users + datasets),
    // never O(users × datasets).
    let visible_ids: Option<std::collections::HashSet<String>> =
        if caller.is_some_and(|u| u.is_admin()) {
            None
        } else {
            let caller_id = caller.map(|u| u.user_id.as_str());
            let mut ids: std::collections::HashSet<String> = std::collections::HashSet::new();

            // A signed-in caller can already read its own account back from
            // `GET /api/users/:user_id`, so it never disappears from its own list.
            if let Some(id) = caller_id {
                ids.insert(id.to_string());
            }

            for dataset in db
                .list_accessible_datasets(caller_id)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
            {
                // An organisation-owned dataset names an organisation, not a
                // person, so it discloses no account on its own. Its members are
                // added below, and only to a caller that belongs to it.
                if matches!(dataset.owner_type, OwnerType::User) {
                    ids.insert(dataset.owner_id);
                }
            }

            if let Some(id) = caller_id {
                for org in db
                    .list_user_organisations(id)
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
                {
                    for (member, _role) in db
                        .list_org_members(&org.id)
                        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
                    {
                        ids.insert(member.id);
                    }
                }
            }

            Some(ids)
        };

    let users = db
        .list_users()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    #[derive(Serialize)]
    struct PublicUser {
        id: String,
        username: String,
        avatar_key: Option<String>,
    }

    let response: Vec<PublicUser> = users
        .into_iter()
        .filter(|u| u.is_active)
        .filter(|u| {
            visible_ids
                .as_ref()
                .is_none_or(|ids| ids.contains(u.id.as_str()))
        })
        .map(|u| PublicUser {
            id: u.id,
            username: u.username,
            avatar_key: u.avatar_key,
        })
        .collect();

    Ok(Json(response))
}

/// GET /api/users (admin only)
pub async fn list_users(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    authz::require_admin(&current_user)?;

    let users = db
        .list_users()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let response: Vec<UserResponse> = users.into_iter().map(UserResponse::from).collect();
    Ok(Json(response))
}

/// GET /api/users/:user_id
pub async fn get_user(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Path(user_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if user_id != current_user.user_id && !current_user.is_admin() {
        return Err((StatusCode::FORBIDDEN, "Access denied".to_string()));
    }

    let user = db
        .get_user_by_id(&user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "User not found".to_string()))?;

    Ok(Json(UserResponse::from(user)))
}

/// DELETE /api/users/:user_id (admin only)
///
/// Hard-deletes an account. Previously this only checked `require_admin` and then
/// deleted unconditionally, which let an admin delete a super_admin (privilege-
/// hierarchy bypass), delete themselves, or remove the last super_admin and leave
/// the install unadministrable. It now enforces the same guards as the maintained
/// purge path plus a last-super-admin lockout check, and erases the same data:
/// the account row (with its chat history, feedback, LLM request-log and usage
/// rows), the FOAF/vCard profile graph `urn:system:user:{id}`, the avatar and
/// the files the account uploaded.
///
/// The purge routes act on an account that was deactivated first; this route
/// takes an active one. It therefore applies the effects of a deactivation
/// itself (`apply_deactivation_effects`), so the account's personal datasets
/// do not stay published under an owner that no longer exists, and records
/// the delete in the audit log as `admin_purge_user` does.
pub async fn delete_user(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    State(audit_log): State<Arc<AuditLogger>>,
    State(state): State<AppState>,
    client_ip: ClientIp,
    headers: HeaderMap,
    Path(user_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    authz::require_admin(&current_user)?;

    if user_id == current_user.user_id {
        return Err((
            StatusCode::BAD_REQUEST,
            "Cannot delete your own account here".to_string(),
        ));
    }

    let target = db
        .get_user_by_id(&user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "User not found".to_string()))?;

    // Hierarchy: may only act on accounts strictly below your own tier.
    if !authz::can_administer_user(&current_user, &user_id, target.role) {
        return Err((
            StatusCode::FORBIDDEN,
            "Cannot delete user with equal or higher role".to_string(),
        ));
    }

    // Never allow the system to be left with zero super admins.
    if target.role == SystemRole::SuperAdmin
        && target.is_active
        && db.count_active_super_admins().unwrap_or(0) <= 1
    {
        return Err((
            StatusCode::CONFLICT,
            "Cannot delete the last active super admin".to_string(),
        ));
    }

    // The account's stored files, before any other effect: the object store
    // is the step most likely to fail, and a store that cannot delete one
    // refuses the delete with nothing else changed.
    let objects = erase_account_objects(&state, &target).await?;

    // What the store's history keeps of the account (`OTS_PURGE_ATTRIBUTION`),
    // as on the purge routes. The last step that can refuse the delete, and
    // before any side-effect on the account.
    let replaced = replace_history_attribution(&state, &db, &user_id)?;

    // What a deactivation does, which the purge routes rely on having
    // happened: personal datasets go private, as do the datasets of an
    // organisation left without an active member.
    apply_deactivation_effects(&db, &user_id);

    // Revoke tokens before removing the row so no session outlives the account.
    let _ = db.revoke_all_user_refresh_tokens(&user_id);
    let _ = db.revoke_all_user_api_tokens(&user_id);

    // Erase the profile graph before the row, as the purge routes do. It holds
    // the person's name and username and, for a public profile, their email,
    // phone, organisation, bio and website; without this it outlived the
    // account in the RDF store.
    let profile_graph = user_graph::user_profile_graph_iri(&user_id);
    let _ = state.store.graph_store_delete(Some(&profile_graph));

    let files = db
        .delete_user(&user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    erase_account_files(&state, &user_id, &files, &objects).await;
    let replaced = sweep_history_attribution(&state, &user_id, replaced);

    audit_account_erased(
        &audit_log,
        &current_user.user_id,
        &user_id,
        "delete_user",
        replaced,
        &client_ip,
        &headers,
    );

    Ok(StatusCode::NO_CONTENT)
}

// ─── Dataset SHACL config handler ─────────────────────────────────────────────

/// The gate for linking `graph_iri` as `dataset_id`'s shapes graph
/// (`PUT /api/datasets/:id/shacl`). A link is a read: validation reads the
/// shapes, and `GET /api/datasets/:id/shapes` serves them to the dataset's
/// readers. So the graph must be one the caller may read, and the link never
/// makes it the dataset's to write or delete (`PUT /shapes` and a dataset
/// delete check that separately).
///
/// * Everyone, admins included: a valid IRI that is not a model-registry
///   graph (bind a model's shapes through the SHACL Studio instead).
/// * Non-admins, in addition:
///   - the dataset's own namespace is always fine;
///   - a SHACL Studio Library graph (`urn:shapes:`) only when the caller may
///     see its Library entry;
///   - never a graph in another reserved namespace, or one registered to
///     another dataset;
///   - a graph that already holds data only when the caller may read it: a
///     graph-ACL read grant, a Library entry they may see, or the shapes
///     graph of a dataset they may read (sharing one dataset's shapes with
///     another);
///   - never a graph some dataset holds as private that they may not read
///     by the `/sparql` rule, however else they may see it.
fn gate_shapes_graph_link(
    state: &AppState,
    dataset_id: &str,
    graph_iri: &str,
    user: &AuthenticatedUser,
) -> Result<(), String> {
    if oxigraph::model::NamedNode::new(graph_iri).is_err() {
        return Err(format!(
            "Shapes graph <{graph_iri}> is not a valid IRI, so it cannot be linked to dataset \
             '{dataset_id}'."
        ));
    }
    dataset_graph::refuse_reserved_write_target(
        &state.store,
        &state.base_url,
        dataset_id,
        graph_iri,
    )?;
    if user.is_admin() {
        return Ok(());
    }
    let db = &state.auth_db;
    let refused = || {
        format!(
            "Graph <{graph_iri}> cannot be linked as the shapes graph of dataset '{dataset_id}': \
             you may not read it, or it belongs to another dataset, the system or a server \
             feature."
        )
    };
    // A private graph is read by its dataset's writers (and graph-ACL
    // readers) only. Seeing that dataset, or a Library entry of the graph,
    // does not make it the caller's to read. A lookup error refuses.
    if crate::auth::acl::private_graph_withheld(db, Some(user), graph_iri).unwrap_or(true) {
        return Err(refused());
    }
    if dataset_graph::dataset_owns_graph(&state.base_url, dataset_id, graph_iri) {
        return Ok(());
    }
    let orgs = db.get_user_org_ids(&user.user_id).unwrap_or_default();
    let library_entry_visible = || {
        crate::shacl_studio::store::ShaclStudioStore::new(db.pool())
            .get_shape_graph_by_iri(graph_iri)
            .ok()
            .flatten()
            .is_some_and(|set| {
                crate::shacl_studio::access::can_access_set(&set, Some(&user.user_id), &orgs)
            })
    };
    if graph_iri.starts_with("urn:shapes:") {
        return if library_entry_visible() {
            Ok(())
        } else {
            Err(refused())
        };
    }
    // Whether `d` uses the graph as its shapes (its shapes graph setting, or
    // registered with the shapes role) and the caller may read `d`: sharing
    // one dataset's shapes with another.
    let readable_shapes_of = |d: &crate::auth::models::Dataset| {
        let as_shapes = d.shapes_graph_iri.as_deref() == Some(graph_iri)
            || db
                .list_dataset_graph_entries(&d.id)
                .unwrap_or_default()
                .iter()
                .any(|e| e.graph_iri == graph_iri && e.graph_role == Some(GraphKind::Shapes));
        as_shapes
            && db
                .can_access_dataset(Some(&user.user_id), d)
                .unwrap_or(false)
    };
    // Another dataset's own shapes graph (its default `urn:dataset:{id}:shapes`,
    // say) is shared the same way; any other graph in a reserved namespace is
    // refused.
    if dataset_graph::graph_in_foreign_reserved_namespace(&state.base_url, dataset_id, graph_iri) {
        let shared = dataset_graph::namespace_dataset_id(&state.base_url, graph_iri)
            .filter(|owner| *owner != dataset_id)
            .is_some_and(
                |owner| matches!(db.get_dataset(owner), Ok(Some(ref d)) if readable_shapes_of(d)),
            );
        return if shared { Ok(()) } else { Err(refused()) };
    }
    // A graph other datasets hold is linked only as their shapes, and only
    // when the caller may read every one of them.
    let Ok(holders) = db.datasets_with_graph(graph_iri) else {
        return Err(refused());
    };
    let others: Vec<String> = holders.into_iter().filter(|id| id != dataset_id).collect();
    if !others.is_empty() {
        let all_readable_shapes = others
            .iter()
            .all(|id| matches!(db.get_dataset(id), Ok(Some(ref d)) if readable_shapes_of(d)));
        return if all_readable_shapes {
            Ok(())
        } else {
            Err(refused())
        };
    }
    let shapes_of_readable_dataset = || {
        db.list_datasets()
            .unwrap_or_default()
            .iter()
            .any(|d| d.id != dataset_id && readable_shapes_of(d))
    };
    let registered_here = db.dataset_has_graph(dataset_id, graph_iri).unwrap_or(false);
    let empty = !dataset_graph::graph_holds_data(&state.store, graph_iri);
    // An empty graph another dataset links is that dataset's pending shapes
    // graph: a second link now would stop it from writing them (a graph
    // another dataset uses is not claimed for a write). Link it once the
    // shapes exist.
    let linked_elsewhere = || {
        db.list_datasets().map_or(true, |all| {
            all.iter()
                .any(|d| d.id != dataset_id && d.shapes_graph_iri.as_deref() == Some(graph_iri))
        })
    };
    if empty && !registered_here && linked_elsewhere() {
        return Err(format!(
            "Graph <{graph_iri}> is the shapes graph another dataset links, and it holds no shapes \
             yet. Link it once they have been written."
        ));
    }
    // A graph with no data yet is fine to link, unless the graph ACL already
    // hands it to someone: then, as for a graph that holds data, the caller
    // must be able to read it.
    let unclaimed_and_empty = empty && !dataset_graph::graph_named_in_acl(db, graph_iri);
    if registered_here
        || unclaimed_and_empty
        || db
            .check_graph_permission(&user.user_id, user.role.as_str(), graph_iri, "read")
            .unwrap_or(false)
        || library_entry_visible()
        || shapes_of_readable_dataset()
    {
        return Ok(());
    }
    Err(refused())
}

/// PUT /api/datasets/:dataset_id/shacl
pub async fn update_dataset_shacl(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
    Json(req): Json<DatasetShaclRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    if !db
        .can_write_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Write access required".to_string()));
    }

    // The caller-supplied shapes graph IRI is persisted verbatim and later dumped by
    // GET /shapes, so it is a read target on this dataset just like a registered
    // graph. `can_write_dataset` only proves the caller may write *into this
    // dataset*; without this gate a writer could point shapes_graph_iri at another
    // tenant's private graph and exfiltrate it via get_shapes (see
    // `gate_shapes_graph_link`). A model-registry graph is refused for everyone,
    // admins included: as the shapes graph it would be dumped by GET /shapes,
    // adopted in place into the SHACL Studio Library and dropped by a dataset
    // delete. Linking is read-only: `PUT /shapes` writes the graph only if the
    // dataset holds it or the caller may write it. A blank IRI clears the
    // setting and names no graph.
    // Resending the link the dataset already has (toggling `shacl_on_write`)
    // changes no one's access, so it is not gated again.
    if let Some(shapes_iri) = req
        .shapes_graph_iri
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .filter(|s| dataset.shapes_graph_iri.as_deref() != Some(*s))
    {
        if let Err(msg) = gate_shapes_graph_link(&state, &dataset_id, shapes_iri, &current_user) {
            state.audit.log_denied(
                Some(current_user.user_id.clone()),
                None,
                "dataset_shacl",
                &dataset_id,
                "set_shapes_graph",
                None,
            );
            return Err((StatusCode::FORBIDDEN, msg));
        }
    }

    // A writer the linked graph is withheld from reads no `shapes_graph_iri`
    // in the dataset record (`record_for_reader`), and a client saving the
    // on-write setting sends back the one it read. Taken as "no shapes
    // graph", that would unlink a graph the writer was never shown and leave
    // `shacl_on_write` with nothing to validate against. So from such a
    // caller a request that names no graph leaves the link as it is; an
    // empty string still clears it, which is a write of this dataset.
    let linked = dataset
        .shapes_graph_iri
        .as_deref()
        .filter(|s| !s.trim().is_empty());
    let shapes_graph_iri = match (req.shapes_graph_iri.as_deref(), linked) {
        (None, Some(linked)) if shapes_link_withheld(&db, Some(&current_user), linked) => {
            Some(linked)
        }
        (requested, _) => requested,
    };
    db.update_dataset_shacl(&dataset_id, req.shacl_on_write, shapes_graph_iri)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Newly-linked shapes: adopt the graph into the SHACL Studio Library and
    // bind it to the dataset (idempotent; best-effort, never fails the update).
    if let Some(iri) = req
        .shapes_graph_iri
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        let mut ds_after = dataset.clone();
        ds_after.shapes_graph_iri = Some(iri.to_string());
        if let Err(e) = crate::shacl_studio::registration::auto_register_dataset_shapes_graph(
            &state,
            &ds_after,
            iri,
            Some(&current_user.user_id),
        ) {
            tracing::warn!(
                "failed to auto-register shapes graph <{iri}> for dataset {dataset_id}: {e}"
            );
        }
    }

    Ok(StatusCode::NO_CONTENT)
}

// ─── Dataset private access handlers ──────────────────────────────────────────

/// PUT /api/datasets/:dataset_id/role
///
/// Retags both the dataset row and every one of its `dataset_graphs` rows with
/// the new role. When the role is `model` or `vocabulary`, also creates the
/// matching record in the model / vocabulary registry (if one does not already
/// exist for that dataset id) so the dataset surfaces in those listings.
pub async fn update_dataset_role(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
    Json(req): Json<serde_json::Value>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let db = &state.auth_db;
    let dataset = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    if !db
        .can_write_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Write access required".to_string()));
    }

    let graph_role = parse_graph_role(req["graph_role"].as_str())?;

    db.update_dataset_role(&dataset_id, graph_role)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    db.update_dataset_graphs_role(&dataset_id, graph_role)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // Shapes role: every dataset graph now carries SHACL — adopt each into the
    // SHACL Studio Library and bind it to the dataset so the shapes become
    // visible and effective (idempotent; best-effort, never fails the update).
    if graph_role == Some(GraphKind::Shapes) {
        let graphs = db.list_dataset_graphs(&dataset_id).unwrap_or_default();
        for iri in graphs {
            if let Err(e) = crate::shacl_studio::registration::auto_register_dataset_shapes_graph(
                &state,
                &dataset,
                &iri,
                Some(&current_user.user_id),
            ) {
                tracing::warn!(
                    "failed to auto-register shapes graph <{iri}> for dataset {dataset_id}: {e}"
                );
            }
        }
    }

    // Promote the dataset into the model / vocabulary registry so it shows up in
    // those listings *with its data* — a published 1.0.0 version whose graphs hold
    // a copy of the dataset's graphs, not just an empty metadata tag. Idempotent;
    // best-effort (logged, never fails the role update).
    if let Some(role) = graph_role {
        let role_str = role.as_str();
        if role_str == "model" || role_str == "vocabulary" {
            let registry_id = slugify(&dataset.name);
            if !registry_id.is_empty() {
                if let Err(e) = promote_dataset_to_registry(
                    &state,
                    &dataset,
                    &dataset_id,
                    &registry_id,
                    role_str,
                    &current_user.user_id,
                ) {
                    tracing::warn!(
                        "failed to promote dataset {dataset_id} into the {role_str} registry: {e}"
                    );
                } else {
                    // The registry changed outside the data-model write router,
                    // so the vocabulary service must refresh its overlays.
                    state.mark_vocab_registry_dirty();
                }
            }
        }
    }

    // Rewrite DCAT metadata graph to reflect the new ots:graphRole classification.
    refresh_dataset_metadata(&state, &dataset_id);

    Ok(StatusCode::NO_CONTENT)
}

/// Promote a dataset whose graph role was set to `model`/`vocabulary` into the
/// model registry: ensure a registry entry exists and a published `1.0.0` version
/// holds a COPY of the dataset's graphs. Idempotent — only creates what's missing,
/// and never clobbers an existing version's data.
fn promote_dataset_to_registry(
    state: &AppState,
    dataset: &crate::auth::models::Dataset,
    dataset_id: &str,
    registry_id: &str,
    role_str: &str,
    user_id: &str,
) -> anyhow::Result<()> {
    use crate::data_models::models::{DataModelVersion, VersionStatus};
    use crate::data_models::{registry, upload};

    let now = chrono::Utc::now().to_rfc3339();
    let owner_type = match dataset.owner_type {
        OwnerType::User => "user",
        OwnerType::Organisation => "organisation",
        OwnerType::Group => "group",
    };
    let creator = format!("{}/users/{}", state.base_url, user_id);
    let title = if dataset.name.is_empty() {
        dataset_id
    } else {
        dataset.name.as_str()
    };
    let kind = if role_str == "vocabulary" {
        crate::kind_detector::RegistryKind::Vocabulary
    } else {
        crate::kind_detector::RegistryKind::DataModel
    };

    // 1. Ensure the registry entry exists (kept private until the user opts in).
    //    The registry id is derived from the dataset's free-form, non-unique name,
    //    so a same-slug entry may already belong to another account. If one exists,
    //    the caller must be allowed to WRITE it — the same `can_write_ontology` gate
    //    every other registry write path enforces. Without this check a user with
    //    write access to *their own* dataset could inject a published version into
    //    a different owner's same-named model.
    match registry::get_data_model(&state.store, &state.base_url, registry_id) {
        Some(existing) => {
            if !state.auth_db.can_write_ontology(
                user_id,
                existing.owner_type.as_deref(),
                existing.owner_id.as_deref(),
            )? {
                anyhow::bail!(
                    "registry entry '{registry_id}' already exists and is owned by \
                     another account; refusing to promote dataset {dataset_id} into it"
                );
            }
            // An entry whose licence allows no altered copies (IMBOR) holds only
            // the checked bundled file: a promoted dataset would be a new,
            // different version of it.
            if let Some(a) =
                registry::no_derivatives_attribution(&state.store, &state.base_url, registry_id)
            {
                anyhow::bail!(
                    "registry entry '{registry_id}' holds {}, whose licence allows no altered \
                     copies; refusing to promote dataset {dataset_id} into it",
                    a.file
                );
            }
        }
        None => {
            registry::insert_data_model(
                &state.store,
                &state.base_url,
                registry_id,
                title,
                "", // namespace unknown — user can edit later
                dataset.description.as_deref(),
                false,
                Some(owner_type),
                Some(dataset.owner_id.as_str()),
                Some(&creator),
                &now,
            )?;
            registry::set_data_model_kind(&state.store, &state.base_url, registry_id, kind)?;
        }
    }

    // 2. Ensure a published 1.0.0 version with the dataset's data exists — the
    //    actual "move" the role assignment was missing.
    if !registry::version_exists(&state.store, &state.base_url, registry_id, "1.0.0") {
        let src_graphs: Vec<String> = state
            .auth_db
            .list_dataset_graph_entries(dataset_id)
            .unwrap_or_default()
            .into_iter()
            .map(|e| e.graph_iri)
            .collect();
        let sub_graphs = upload::copy_graphs_into_version(
            &state.store,
            &state.base_url,
            registry_id,
            "1.0.0",
            &src_graphs,
        )?;
        let graph_iri = format!(
            "{}/data-model/{}/version/1.0.0",
            state.base_url, registry_id
        );
        let record = DataModelVersion {
            data_model_id: registry_id.to_string(),
            version: "1.0.0".to_string(),
            status: VersionStatus::Published,
            graph_iri,
            sub_graphs,
            created_at: now,
            created_by: Some(creator),
            derived_from: None,
            notes: Some(format!("Imported from dataset {dataset_id}")),
            branch: None,
            sub_graph_status: Vec::new(),
        };
        registry::insert_version(&state.store, &state.base_url, &record)?;
        registry::set_data_model_kind(&state.store, &state.base_url, registry_id, kind)?;
        registry::update_latest_published(&state.store, &state.base_url, registry_id, "1.0.0")?;
    }
    Ok(())
}

/// URL-safe slug derived from a free-form title — same shape that
/// `create_data_model` mints when the user creates an entry from scratch, so
/// the auto-registered id collides with an existing one
/// rather than producing a duplicate when the user already created it manually.
fn slugify(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

/// Mint a human-readable, **globally unique** id for a new dataset from its name.
///
/// The dataset id is both the SQLite primary key and the local name of the
/// dataset's IRI (`{base}/dataset/{id}`, see the IRI scheme in
/// `docs/linked-data-modelling-styleguide.md` §3.3). Using a slug instead of a
/// UUID makes that IRI semantically understandable — the same slug scheme the
/// data-model and vocabulary registries already use. Empty slugs (a name with
/// no alphanumerics) fall back to `"dataset"`, and `-2`, `-3`, … suffixes are
/// appended on collision so the id stays unique without leaking owner/year/etc.
/// into the local name.
pub(crate) fn unique_dataset_slug(db: &AuthDb, name: &str) -> String {
    let base = {
        let s = slugify(name);
        if s.is_empty() {
            "dataset".to_string()
        } else {
            s
        }
    };
    if db.get_dataset(&base).ok().flatten().is_none() {
        return base;
    }
    for n in 2..10_000 {
        let candidate = format!("{base}-{n}");
        if db.get_dataset(&candidate).ok().flatten().is_none() {
            return candidate;
        }
    }
    // Pathological fallback (10k same-named datasets): keep it unique and human-ish.
    format!("{base}-{}", uuid::Uuid::new_v4())
}

/// POST /api/datasets/:dataset_id/access
pub async fn grant_access(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Path(dataset_id): Path<String>,
    Json(req): Json<serde_json::Value>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    // Managing who may access a dataset is an owner/admin capability, not an
    // editor one — a mere editor (write grant) must not be able to grant access
    // to arbitrary users. Mirrors the role-based grant endpoints below.
    if !db
        .can_manage_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Manage access required".to_string()));
    }

    let user_id = req["user_id"]
        .as_str()
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "Missing user_id".to_string()))?;

    db.grant_dataset_access(&dataset_id, user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(StatusCode::CREATED)
}

/// DELETE /api/datasets/:dataset_id/access/:user_id
pub async fn revoke_access(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Path((dataset_id, user_id)): Path<(String, String)>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    // Revoking access is an owner/admin (manage) capability, not an editor one.
    if !db
        .can_manage_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Manage access required".to_string()));
    }

    db.revoke_dataset_access(&dataset_id, &user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(StatusCode::NO_CONTENT)
}

/// GET /api/datasets/:dataset_id/access
pub async fn list_access(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Path(dataset_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;

    // Enumerating who has access is an owner/admin (manage) capability — an
    // editor must not be able to read the access list.
    if !db
        .can_manage_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Manage access required".to_string()));
    }

    let users = db
        .list_dataset_access_users(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let response: Vec<UserResponse> = users.into_iter().map(UserResponse::from).collect();
    Ok(Json(response))
}

// ─── Role-based per-resource grants ───────────────────────────────────────────

#[derive(Debug, Deserialize, ToSchema)]
pub struct SetResourceGrantRequest {
    /// "user" | "group" | "organisation"
    pub principal_type: String,
    pub principal_id: String,
    /// "viewer" | "editor" | "admin"
    pub role: String,
}

/// Validate the principal type / role and confirm the principal exists.
fn validate_grant_principal(
    db: &AuthDb,
    principal_type: &str,
    principal_id: &str,
    role: &str,
) -> Result<ResourceRole, (StatusCode, String)> {
    let role = ResourceRole::from_str(role).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "Invalid role (expected viewer | editor | admin)".to_string(),
        )
    })?;
    match principal_type {
        "user" => {
            let exists = db
                .get_user_by_id(principal_id)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
                .is_some();
            if !exists {
                return Err((StatusCode::BAD_REQUEST, "Unknown user".to_string()));
            }
        }
        "group" => {
            let exists = db
                .get_group(principal_id)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
                .is_some();
            if !exists {
                return Err((StatusCode::BAD_REQUEST, "Unknown group".to_string()));
            }
        }
        "organisation" => {
            let exists = db
                .get_organisation(principal_id)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
                .is_some();
            if !exists {
                return Err((StatusCode::BAD_REQUEST, "Unknown organisation".to_string()));
            }
        }
        _ => {
            return Err((
                StatusCode::BAD_REQUEST,
                "principal_type must be 'user', 'group', or 'organisation'".to_string(),
            ))
        }
    }
    Ok(role)
}

/// GET /api/datasets/:dataset_id/grants — list role grants (manage required)
pub async fn list_dataset_grants(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Path(dataset_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;
    if !db
        .can_manage_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Manage access required".to_string()));
    }
    let grants = db
        .list_resource_grants("dataset", &dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(grants))
}

/// PUT /api/datasets/:dataset_id/grants — create or update a role grant
pub async fn set_dataset_grant(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Path(dataset_id): Path<String>,
    Json(req): Json<SetResourceGrantRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;
    if !db
        .can_manage_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Manage access required".to_string()));
    }
    let role = validate_grant_principal(&db, &req.principal_type, &req.principal_id, &req.role)?;
    let grant = db
        .set_resource_grant(
            "dataset",
            &dataset_id,
            &req.principal_type,
            &req.principal_id,
            role,
            &current_user.user_id,
        )
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok((StatusCode::OK, Json(grant)))
}

/// DELETE /api/datasets/:dataset_id/grants/:principal_type/:principal_id
pub async fn revoke_dataset_grant(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(db): State<Arc<AuthDb>>,
    Path((dataset_id, principal_type, principal_id)): Path<(String, String, String)>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let dataset = db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;
    if !db
        .can_manage_dataset(&current_user.user_id, &dataset)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    {
        return Err((StatusCode::FORBIDDEN, "Manage access required".to_string()));
    }
    db.revoke_resource_grant("dataset", &dataset_id, &principal_type, &principal_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

// ─── Image upload/download handlers ──────────────────────────────────────────

/// PUT /api/users/me/avatar — upload avatar for the authenticated user
/// Allowed image MIME types for avatars / profile / banner images. Deliberately a
/// raster allow-list: `image/svg+xml` (and text/html, *+xml) are rejected because
/// SVG can carry active `<script>` and these images are served back — some
/// publicly (e.g. `/api/users/:id/avatar`) — so an inline-rendered SVG would be
/// stored XSS in the viewer's origin. With the global `X-Content-Type-Options:
/// nosniff` header this closes the vector.
fn is_allowed_image_type(content_type: &str) -> bool {
    let ct = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        ct.as_str(),
        "image/png" | "image/jpeg" | "image/jpg" | "image/gif" | "image/webp"
    )
}

pub async fn upload_user_avatar(
    Extension(current_user): Extension<AuthenticatedUser>,
    State(state): State<AppState>,
    mut multipart: Multipart,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    if let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
    {
        let content_type = field.content_type().unwrap_or("image/jpeg").to_string();
        if !is_allowed_image_type(&content_type) {
            return Err((
                StatusCode::BAD_REQUEST,
                "Only PNG, JPEG, GIF, or WebP images are allowed".to_string(),
            ));
        }
        let data = field
            .bytes()
            .await
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
        if data.len() > 5 * 1024 * 1024 {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                "Image must be under 5 MB".to_string(),
            ));
        }
        let ext = content_type.split('/').nth(1).unwrap_or("jpg");
        let key = format!("avatars/{}.{}", current_user.user_id, ext);
        state
            .object_store
            .upload(&key, data, &content_type)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        state
            .auth_db
            .update_user_avatar(&current_user.user_id, Some(&key))
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        return Ok(Json(serde_json::json!({ "avatar_key": key })));
    }
    Err((StatusCode::BAD_REQUEST, "No file provided".to_string()))
}

/// GET /api/users/:user_id/avatar — download user avatar
pub async fn get_user_avatar(
    State(state): State<AppState>,
    Path(user_id): Path<String>,
) -> Result<Response, (StatusCode, String)> {
    let user = state
        .auth_db
        .get_user_by_id(&user_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "User not found".to_string()))?;
    let key = user
        .avatar_key
        .ok_or_else(|| (StatusCode::NOT_FOUND, "No avatar set".to_string()))?;
    let (data, content_type) = state
        .object_store
        .download(&key)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "Avatar not found".to_string()))?;
    Ok((StatusCode::OK, [(CONTENT_TYPE, content_type)], data).into_response())
}

/// PUT /api/organisations/:org_id/image — upload org image
pub async fn upload_org_image(
    user_opt: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path(org_id): Path<String>,
    mut multipart: Multipart,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = require_user(user_opt)?;
    // Must be system admin or org admin
    if !current_user.is_admin() {
        match state
            .auth_db
            .get_org_membership(&current_user.user_id, &org_id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        {
            Some(Role::Admin) => {}
            _ => return Err((StatusCode::FORBIDDEN, "Admin access required".to_string())),
        }
    }
    if let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
    {
        let content_type = field.content_type().unwrap_or("image/jpeg").to_string();
        if !is_allowed_image_type(&content_type) {
            return Err((
                StatusCode::BAD_REQUEST,
                "Only PNG, JPEG, GIF, or WebP images are allowed".to_string(),
            ));
        }
        let data = field
            .bytes()
            .await
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
        if data.len() > 5 * 1024 * 1024 {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                "Image must be under 5 MB".to_string(),
            ));
        }
        let ext = content_type.split('/').nth(1).unwrap_or("jpg");
        let key = format!("org-images/{}.{}", org_id, ext);
        state
            .object_store
            .upload(&key, data, &content_type)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        state
            .auth_db
            .update_org_image(&org_id, Some(&key))
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        return Ok(Json(serde_json::json!({ "image_key": key })));
    }
    Err((StatusCode::BAD_REQUEST, "No file provided".to_string()))
}

/// GET /api/organisations/:org_id/image — download org image
pub async fn get_org_image(
    State(state): State<AppState>,
    Path(org_id): Path<String>,
) -> Result<Response, (StatusCode, String)> {
    let org = state
        .auth_db
        .get_organisation(&org_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Organisation not found".to_string()))?;
    let key = org
        .image_key
        .ok_or_else(|| (StatusCode::NOT_FOUND, "No image set".to_string()))?;
    let (data, content_type) = state
        .object_store
        .download(&key)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "Image not found".to_string()))?;
    Ok((StatusCode::OK, [(CONTENT_TYPE, content_type)], data).into_response())
}

/// PUT /api/datasets/:dataset_id/image — upload dataset cover image
pub async fn upload_dataset_image(
    user_opt: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
    mut multipart: Multipart,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = require_user(user_opt)?;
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
    if let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
    {
        let content_type = field.content_type().unwrap_or("image/jpeg").to_string();
        if !is_allowed_image_type(&content_type) {
            return Err((
                StatusCode::BAD_REQUEST,
                "Only PNG, JPEG, GIF, or WebP images are allowed".to_string(),
            ));
        }
        let data = field
            .bytes()
            .await
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
        if data.len() > 5 * 1024 * 1024 {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                "Image must be under 5 MB".to_string(),
            ));
        }
        let ext = content_type.split('/').nth(1).unwrap_or("jpg");
        let key = format!("dataset-images/{}.{}", dataset_id, ext);
        state
            .object_store
            .upload(&key, data, &content_type)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        state
            .auth_db
            .update_dataset_image(&dataset_id, Some(&key))
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        return Ok(Json(serde_json::json!({ "image_key": key })));
    }
    Err((StatusCode::BAD_REQUEST, "No file provided".to_string()))
}

/// GET /api/datasets/:dataset_id/image — download dataset cover image
pub async fn get_dataset_image(
    user: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
) -> Result<Response, (StatusCode, String)> {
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
    let key = dataset
        .image_key
        .ok_or_else(|| (StatusCode::NOT_FOUND, "No image set".to_string()))?;
    let (data, content_type) = state
        .object_store
        .download(&key)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "Image not found".to_string()))?;
    Ok((StatusCode::OK, [(CONTENT_TYPE, content_type)], data).into_response())
}

/// PUT /api/organisations/:org_id/banner — upload org banner image
pub async fn upload_org_banner(
    user_opt: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path(org_id): Path<String>,
    mut multipart: Multipart,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = require_user(user_opt)?;
    // Must be system admin or org admin
    if !current_user.is_admin() {
        match state
            .auth_db
            .get_org_membership(&current_user.user_id, &org_id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        {
            Some(Role::Admin) => {}
            _ => return Err((StatusCode::FORBIDDEN, "Admin access required".to_string())),
        }
    }
    if let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
    {
        let content_type = field.content_type().unwrap_or("image/jpeg").to_string();
        if !is_allowed_image_type(&content_type) {
            return Err((
                StatusCode::BAD_REQUEST,
                "Only PNG, JPEG, GIF, or WebP images are allowed".to_string(),
            ));
        }
        let data = field
            .bytes()
            .await
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
        if data.len() > 5 * 1024 * 1024 {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                "Image must be under 5 MB".to_string(),
            ));
        }
        let ext = content_type.split('/').nth(1).unwrap_or("jpg");
        let key = format!("org-banners/{}.{}", org_id, ext);
        state
            .object_store
            .upload(&key, data, &content_type)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        state
            .auth_db
            .update_org_banner(&org_id, Some(&key))
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        return Ok(Json(serde_json::json!({ "banner_key": key })));
    }
    Err((StatusCode::BAD_REQUEST, "No file provided".to_string()))
}

/// GET /api/organisations/:org_id/banner — download org banner image
pub async fn get_org_banner(
    State(state): State<AppState>,
    Path(org_id): Path<String>,
) -> Result<Response, (StatusCode, String)> {
    let org = state
        .auth_db
        .get_organisation(&org_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Organisation not found".to_string()))?;
    let key = org
        .banner_key
        .ok_or_else(|| (StatusCode::NOT_FOUND, "No banner set".to_string()))?;
    let (data, content_type) = state
        .object_store
        .download(&key)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "Banner not found".to_string()))?;
    Ok((StatusCode::OK, [(CONTENT_TYPE, content_type)], data).into_response())
}

/// PUT /api/datasets/:dataset_id/banner — upload dataset banner image
pub async fn upload_dataset_banner(
    user_opt: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
    mut multipart: Multipart,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = require_user(user_opt)?;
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
    if let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
    {
        let content_type = field.content_type().unwrap_or("image/jpeg").to_string();
        if !is_allowed_image_type(&content_type) {
            return Err((
                StatusCode::BAD_REQUEST,
                "Only PNG, JPEG, GIF, or WebP images are allowed".to_string(),
            ));
        }
        let data = field
            .bytes()
            .await
            .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
        if data.len() > 5 * 1024 * 1024 {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                "Image must be under 5 MB".to_string(),
            ));
        }
        let ext = content_type.split('/').nth(1).unwrap_or("jpg");
        let key = format!("dataset-banners/{}.{}", dataset_id, ext);
        state
            .object_store
            .upload(&key, data, &content_type)
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        state
            .auth_db
            .update_dataset_banner(&dataset_id, Some(&key))
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        return Ok(Json(serde_json::json!({ "banner_key": key })));
    }
    Err((StatusCode::BAD_REQUEST, "No file provided".to_string()))
}

/// GET /api/datasets/:dataset_id/banner — download dataset banner image
pub async fn get_dataset_banner(
    user: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
) -> Result<Response, (StatusCode, String)> {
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
    let key = dataset
        .banner_key
        .ok_or_else(|| (StatusCode::NOT_FOUND, "No banner set".to_string()))?;
    let (data, content_type) = state
        .object_store
        .download(&key)
        .await
        .map_err(|_| (StatusCode::NOT_FOUND, "Banner not found".to_string()))?;
    Ok((StatusCode::OK, [(CONTENT_TYPE, content_type)], data).into_response())
}

/// Request body for the banner-preset endpoints: a preset id to apply, or
/// null/empty to clear the banner.
#[derive(Deserialize)]
pub struct BannerPresetBody {
    #[serde(default)]
    pub preset: Option<String>,
}

/// Banner preset ids are short url-safe slugs (`[a-z0-9-]`). The frontend
/// `banners.ts` registry is the source of truth for which ids actually render;
/// here we only guard the shape so the stored `preset:<id>` sentinel can never
/// carry arbitrary text.
fn is_valid_banner_preset_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 40
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Resolve a request body into the `banner_key` to store: `Some("preset:<id>")`
/// for a valid id, or `None` to clear. Rejects malformed ids.
fn resolve_banner_preset_key(
    body: &BannerPresetBody,
) -> Result<Option<String>, (StatusCode, String)> {
    match body
        .preset
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => {
            if !is_valid_banner_preset_id(id) {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "Invalid banner preset id".to_string(),
                ));
            }
            Ok(Some(format!("preset:{id}")))
        }
        None => Ok(None),
    }
}

/// PUT /api/datasets/:dataset_id/banner-preset — select a built-in animated
/// banner preset (stored as `banner_key = "preset:<id>"`) or clear it. Mirrors
/// the write-access check of `upload_dataset_banner`.
pub async fn set_dataset_banner_preset(
    user_opt: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path(dataset_id): Path<String>,
    Json(body): Json<BannerPresetBody>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = require_user(user_opt)?;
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
    let new_key = resolve_banner_preset_key(&body)?;
    state
        .auth_db
        .update_dataset_banner(&dataset_id, new_key.as_deref())
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({ "banner_key": new_key })))
}

/// PUT /api/organisations/:org_id/banner-preset — same as above for an
/// organisation. Mirrors the admin/org-admin check of `upload_org_banner`.
pub async fn set_org_banner_preset(
    user_opt: Option<Extension<AuthenticatedUser>>,
    State(state): State<AppState>,
    Path(org_id): Path<String>,
    Json(body): Json<BannerPresetBody>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let current_user = require_user(user_opt)?;
    if !current_user.is_admin() {
        match state
            .auth_db
            .get_org_membership(&current_user.user_id, &org_id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        {
            Some(Role::Admin) => {}
            _ => return Err((StatusCode::FORBIDDEN, "Admin access required".to_string())),
        }
    }
    let new_key = resolve_banner_preset_key(&body)?;
    state
        .auth_db
        .update_org_banner(&org_id, new_key.as_deref())
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({ "banner_key": new_key })))
}

#[cfg(test)]
mod banner_preset_tests {
    use super::{is_valid_banner_preset_id, resolve_banner_preset_key, BannerPresetBody};

    #[test]
    fn accepts_slug_ids_and_rejects_junk() {
        for ok in ["aurora-teal", "gradient-dusk", "a", "x0123456789"] {
            assert!(is_valid_banner_preset_id(ok), "{ok} should be valid");
        }
        let too_long = "z".repeat(41);
        for bad in [
            "",
            "Aurora",
            "has space",
            "semi;colon",
            "preset:teal",
            "../x",
            too_long.as_str(),
        ] {
            assert!(!is_valid_banner_preset_id(bad), "{bad:?} should be invalid");
        }
    }

    #[test]
    fn resolve_maps_to_sentinel_or_clears() {
        let apply = BannerPresetBody {
            preset: Some("aurora-rose".into()),
        };
        assert_eq!(
            resolve_banner_preset_key(&apply).unwrap(),
            Some("preset:aurora-rose".to_string())
        );
        // trims whitespace
        let padded = BannerPresetBody {
            preset: Some("  aurora-teal  ".into()),
        };
        assert_eq!(
            resolve_banner_preset_key(&padded).unwrap(),
            Some("preset:aurora-teal".to_string())
        );
        // null / empty clears
        for clear in [None, Some(String::new()), Some("   ".into())] {
            let body = BannerPresetBody { preset: clear };
            assert_eq!(resolve_banner_preset_key(&body).unwrap(), None);
        }
        // malformed → 400
        let bad = BannerPresetBody {
            preset: Some("Bad Id".into()),
        };
        assert!(resolve_banner_preset_key(&bad).is_err());
    }
}

#[cfg(test)]
mod metadata_url_security_tests {
    use super::{validate_metadata_url, StatusCode};

    #[test]
    fn allows_safe_or_empty_urls() {
        for v in [
            None,
            Some(""),
            Some("   "),
            Some("https://example.org/landing"),
            Some("http://example.org"),
            Some("mailto:admin@example.org"),
        ] {
            assert!(
                validate_metadata_url("field", v).is_ok(),
                "should allow {v:?}"
            );
        }
    }

    #[test]
    fn rejects_dangerous_schemes_stored_xss() {
        // Each of these would otherwise round-trip into an <a href> on a public page.
        for v in [
            "javascript:alert(document.cookie)",
            "JavaScript:alert(1)", // scheme is case-insensitive
            "data:text/html,<script>alert(1)</script>",
            "file:///etc/passwd",
            "vbscript:msgbox(1)",
        ] {
            let err = validate_metadata_url("homepage", Some(v))
                .expect_err(&format!("should reject {v}"));
            assert_eq!(err.0, StatusCode::BAD_REQUEST);
        }
    }
}

#[cfg(test)]
mod forwarded_prefix_tests {
    use super::{cookie_path, forwarded_prefix};
    use axum::http::{HeaderMap, HeaderValue};

    fn with(prefix: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-prefix", HeaderValue::from_str(prefix).unwrap());
        h
    }

    #[test]
    fn plain_prefixes_are_taken_without_a_trailing_slash() {
        assert_eq!(forwarded_prefix(&HeaderMap::new()), "");
        assert_eq!(forwarded_prefix(&with("/ots")), "/ots");
        assert_eq!(forwarded_prefix(&with("/ots/")), "/ots");
        assert_eq!(forwarded_prefix(&with(" /tools/ots ")), "/tools/ots");
        assert_eq!(forwarded_prefix(&with("/a-b_c.d~e")), "/a-b_c.d~e");
        // A proxy chain appends; the first value is the outermost one.
        assert_eq!(forwarded_prefix(&with("/ots, /inner")), "/ots");
    }

    #[test]
    fn anything_but_a_plain_path_counts_as_no_prefix() {
        for bad in [
            "",
            "/",
            "ots",
            "//evil.example",
            "/ots; Domain=evil.example",
            "/ots;Path=/",
            "/a//b",
            "/a/../b",
            "/./a",
            "/a b",
            "/a%2Fb",
            "https://evil.example/ots",
        ] {
            assert_eq!(forwarded_prefix(&with(bad)), "", "{bad:?}");
        }
        assert_eq!(
            forwarded_prefix(&with(&format!("/{}", "a".repeat(300)))),
            ""
        );
    }

    #[test]
    fn cookie_paths_move_below_the_prefix() {
        assert_eq!(cookie_path("", "/"), "/");
        assert_eq!(cookie_path("", "/api/auth"), "/api/auth");
        // `Path=/ots` matches `/ots` and everything under `/ots/` (RFC 6265 §5.1.4).
        assert_eq!(cookie_path("/ots", "/"), "/ots");
        assert_eq!(cookie_path("/ots", "/api/auth"), "/ots/api/auth");
        assert_eq!(
            cookie_path("/ots", "/api/auth/oauth"),
            "/ots/api/auth/oauth"
        );
    }
}
