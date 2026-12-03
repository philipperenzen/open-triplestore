use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

// ─── System-level role (user account role) ───────────────────────────────────

/// System-wide role for a user account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SystemRole {
    SuperAdmin,
    Admin,
    User,
    /// Self-registered low-privilege tier (guest self-registration toggle):
    /// may sign in and fill things client apps open to guests, but never
    /// publishes, designs, or administers anything.
    Guest,
}

impl SystemRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            SystemRole::SuperAdmin => "super_admin",
            SystemRole::Admin => "admin",
            SystemRole::User => "user",
            SystemRole::Guest => "guest",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "super_admin" => Some(SystemRole::SuperAdmin),
            "admin" => Some(SystemRole::Admin),
            // "publisher" was a legacy role; migrated to can_publish flag on User
            "user" | "publisher" => Some(SystemRole::User),
            "guest" => Some(SystemRole::Guest),
            _ => None,
        }
    }

    /// Returns true if this role is admin-level or above.
    pub fn is_admin(&self) -> bool {
        matches!(self, SystemRole::SuperAdmin | SystemRole::Admin)
    }

    /// Returns the privilege level (higher = more privileged).
    pub fn level(&self) -> u8 {
        match self {
            SystemRole::Guest => 0,
            SystemRole::User => 1,
            SystemRole::Admin => 2,
            SystemRole::SuperAdmin => 3,
        }
    }
}

// ─── IdP claim → role / capability mapping ────────────────────────────────────

/// Outcome of mapping external IdP claim/group values through a provider's
/// `role_claim_map`. Produced during SSO provisioning.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MappedClaims {
    /// Highest-privilege system role matched by a claim value, or `None` when
    /// no claim mapped to a role. Callers fall back to the provider default and
    /// must never *downgrade* an existing user just because claims were absent.
    pub role: Option<SystemRole>,
    /// True when a claim value mapped to the `"publisher"` grant, which is a
    /// capability (`can_publish`) rather than a role. Applied non-destructively:
    /// SSO only ever *sets* it, never clears it.
    pub grant_publish: bool,
}

/// Map external IdP claim/group values to a [`SystemRole`] and capability flags
/// using a `role_claim_map` — a JSON object of
/// `{ "claim_or_group_value": "super_admin" | "admin" | "user" | "publisher" }`.
///
/// The strongest matched role wins. The literal grant `"publisher"` sets
/// [`MappedClaims::grant_publish`] *without* contributing a role (publisher
/// became a capability, not a role). Returns an empty result when the map is
/// missing/empty or nothing matched.
pub fn map_claims_to_role(claim_values: &[String], role_claim_map: Option<&str>) -> MappedClaims {
    let map: std::collections::HashMap<String, String> = role_claim_map
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    let mut out = MappedClaims::default();
    if map.is_empty() {
        return out;
    }
    for value in claim_values {
        let Some(mapped) = map.get(value) else {
            continue;
        };
        if mapped == "publisher" {
            out.grant_publish = true;
            continue;
        }
        if let Some(role) = SystemRole::from_str(mapped) {
            out.role = Some(match out.role {
                Some(best) if best.level() >= role.level() => best,
                _ => role,
            });
        }
    }
    out
}

// ─── Canonical access-capability ladder ───────────────────────────────────────

/// The single capability ladder shared across the system. Per-resource grants,
/// API-token scopes, and named-graph ACLs all express the same idea —
/// *read → write → manage*. Ordered (`Read < Write < Manage`) so `max()` of
/// several grants yields the strongest.
///
/// [`ResourceRole`] (`viewer`/`editor`/`admin`) and [`ApiScope`]
/// (`read`/`write`/`admin`) are wire-format *presentations* of this ladder and
/// convert into it via [`From`]. Make capability decisions and comparisons on
/// `AccessLevel`; keep the presentation types only at the API/storage boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum AccessLevel {
    Read,
    Write,
    Manage,
}

impl AccessLevel {
    /// Parse any equivalent spelling used across the system:
    /// `read`/`viewer`, `write`/`editor`, `manage`/`admin`/`owner`.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "read" | "viewer" => Some(AccessLevel::Read),
            "write" | "editor" => Some(AccessLevel::Write),
            "manage" | "admin" | "owner" => Some(AccessLevel::Manage),
            _ => None,
        }
    }

    /// Always true — every level includes read.
    pub fn can_read(&self) -> bool {
        true
    }

    /// May modify content (write or manage).
    pub fn can_write(&self) -> bool {
        *self >= AccessLevel::Write
    }

    /// May manage settings, metadata and access grants (manage only).
    pub fn can_manage(&self) -> bool {
        *self >= AccessLevel::Manage
    }

    /// Every stored permission spelling (across resource grants, token scopes
    /// and graph ACLs) that satisfies a requirement of at least `self`. Used to
    /// build ACL `IN (…)` filters without hardcoding the hierarchy.
    pub fn satisfying_spellings(&self) -> &'static [&'static str] {
        match self {
            AccessLevel::Read => &[
                "read", "viewer", "write", "editor", "manage", "admin", "owner",
            ],
            AccessLevel::Write => &["write", "editor", "manage", "admin", "owner"],
            AccessLevel::Manage => &["manage", "admin", "owner"],
        }
    }
}

impl From<ResourceRole> for AccessLevel {
    fn from(r: ResourceRole) -> Self {
        match r {
            ResourceRole::Viewer => AccessLevel::Read,
            ResourceRole::Editor => AccessLevel::Write,
            ResourceRole::Admin => AccessLevel::Manage,
        }
    }
}

impl From<ApiScope> for AccessLevel {
    fn from(s: ApiScope) -> Self {
        match s {
            ApiScope::Read => AccessLevel::Read,
            ApiScope::Write => AccessLevel::Write,
            ApiScope::Admin => AccessLevel::Manage,
            // A resource scope is not a rung of the ladder: what it may write
            // is decided by the routes it names, never by a general grant.
            ApiScope::SourcesRead | ApiScope::MappingsPropose => AccessLevel::Read,
        }
    }
}

// ─── API token scopes ────────────────────────────────────────────────────────

/// Scope for an API token.
///
/// `read` / `write` / `admin` are the capability ladder. The two
/// resource-scoped ones exist for the mapping proposer — a service that runs
/// against the store and nothing else: `sources:read` reads the datasource
/// registry, profiles, mappings, runs and the mapping gates (never a
/// datasource's location, credential reference or raw rows), and
/// `mappings:propose` writes a mapping in the `proposed` state and dry-runs
/// it. Neither confers any other write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ApiScope {
    Read,
    Write,
    Admin,
    #[serde(rename = "sources:read")]
    SourcesRead,
    #[serde(rename = "mappings:propose")]
    MappingsPropose,
}

impl ApiScope {
    pub fn as_str(&self) -> &'static str {
        match self {
            ApiScope::Read => "read",
            ApiScope::Write => "write",
            ApiScope::Admin => "admin",
            ApiScope::SourcesRead => "sources:read",
            ApiScope::MappingsPropose => "mappings:propose",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "read" => Some(ApiScope::Read),
            "write" => Some(ApiScope::Write),
            "admin" => Some(ApiScope::Admin),
            "sources:read" => Some(ApiScope::SourcesRead),
            "mappings:propose" => Some(ApiScope::MappingsPropose),
            _ => None,
        }
    }

    /// Parse a comma-separated scopes string.
    pub fn parse_scopes(s: &str) -> Vec<Self> {
        s.split(',')
            .filter_map(|part| Self::from_str(part.trim()))
            .collect()
    }

    /// Convert scopes to a comma-separated string.
    pub fn scopes_to_string(scopes: &[Self]) -> String {
        scopes
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join(",")
    }
}

// ─── User ────────────────────────────────────────────────────────────────────

/// A user account.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct User {
    pub id: String,
    pub username: String,
    pub email: String,
    /// Whether ownership of `email` was proven (confirmation link, or asserted
    /// by a trusted IdP / admin). Accounts predating verification are
    /// grandfathered as verified by the one-time migration.
    pub email_verified: bool,
    /// Whether TOTP two-factor login is active. The encrypted shared secret
    /// itself never leaves the DB layer (see `AuthDb::get_totp_secret`).
    pub totp_enabled: bool,
    #[serde(skip_serializing)]
    pub password_hash: String,
    pub role: SystemRole,
    pub is_active: bool,
    pub is_public: bool,
    /// Addon permission: user may create/edit/upload/publish model and vocabulary versions.
    /// Admins and super-admins always have this implicitly.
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

impl User {
    pub fn is_admin(&self) -> bool {
        self.role.is_admin()
    }

    /// Returns true if this user can create/edit/upload/publish model and vocabulary versions.
    pub fn is_publisher(&self) -> bool {
        self.role.is_admin() || self.can_publish
    }
}

// ─── Email action tokens ─────────────────────────────────────────────────────

/// A single-use, expiring token mailed to a user to prove mailbox control:
/// email verification, password reset, or an email-address change.
/// Only the SHA-256 hash of the token is stored.
#[derive(Debug, Clone)]
pub struct EmailToken {
    pub id: String,
    pub user_id: String,
    /// `verify_email` | `reset_password` | `change_email`
    pub kind: String,
    pub token_hash: String,
    /// For `change_email`: the new address taking effect on confirmation.
    pub new_email: Option<String>,
    pub expires_at: String,
    pub created_at: String,
    pub used_at: Option<String>,
}

impl EmailToken {
    pub fn is_expired(&self) -> bool {
        chrono::DateTime::parse_from_rfc3339(&self.expires_at)
            .map(|t| t.with_timezone(&chrono::Utc) < chrono::Utc::now())
            .unwrap_or(true)
    }
}

// ─── WebAuthn passkeys ───────────────────────────────────────────────────────

/// A registered WebAuthn/FIDO2 passkey credential.
/// `public_key` is the serialized `webauthn_rs::prelude::Passkey` JSON.
#[derive(Debug, Clone)]
pub struct WebauthnCredential {
    pub id: String,
    pub user_id: String,
    /// Credential ID, base64url (no padding) — unique across all users.
    pub credential_id: String,
    pub public_key: String,
    /// Authenticator signature counter at last use (clone detection).
    pub counter: i64,
    /// JSON array of authenticator transports reported at registration.
    pub transports: Option<String>,
    /// User-chosen label ("MacBook Touch ID", "YubiKey 5"…).
    pub name: String,
    pub created_at: String,
    pub last_used_at: Option<String>,
}

// ─── API Token ───────────────────────────────────────────────────────────────

/// A long-lived API token for programmatic access.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ApiToken {
    pub id: String,
    pub user_id: String,
    pub name: String,
    #[serde(skip_serializing)]
    pub token_hash: String,
    pub token_prefix: String,
    pub scopes: Vec<ApiScope>,
    pub expires_at: Option<String>,
    pub last_used_at: Option<String>,
    pub created_at: String,
    pub revoked: bool,
}

// ─── Refresh Token ───────────────────────────────────────────────────────────

/// A refresh token for obtaining new access tokens.
#[derive(Debug, Clone)]
pub struct RefreshToken {
    pub id: String,
    pub user_id: String,
    pub token_hash: String,
    pub expires_at: String,
    pub created_at: String,
    pub revoked: bool,
    /// Session/"family" id shared by every token in one rotation chain (one login →
    /// one family). Reuse-detection revokes only the offending family, so a rotation
    /// race in one browser/tab can't log the user out of their other sessions.
    /// `None` for legacy rows created before this column existed.
    pub family_id: Option<String>,
}

// ─── Organisation ────────────────────────────────────────────────────────────

/// An organisation.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Organisation {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub description: Option<String>,
    pub image_key: Option<String>,
    /// Wide banner/header image object-store key. Distinct from `image_key` (the icon/logo).
    pub banner_key: Option<String>,
    pub created_at: String,
    /// `foaf:homepage` — the organisation's primary web page IRI/URL.
    pub homepage: Option<String>,
    /// `dct:identifier` — an official identifier (e.g., KVK, LEI, company registration).
    pub identifier: Option<String>,
    /// Contact person/team name → `vcard:fn`.
    pub contact_name: Option<String>,
    /// Contact e-mail address → `vcard:hasEmail`.
    pub contact_email: Option<String>,
    /// Contact web page → `vcard:hasURL`.
    pub contact_url: Option<String>,
    /// RDF type extension: `"Organization"` | `"FormalOrganization"` | `"OrganizationalUnit"`.
    /// Always combined with `foaf:Organization`; defaults to `"FormalOrganization"`.
    pub org_type: Option<String>,
    /// Parent organisation in the org hierarchy (`org:subOrganizationOf`).
    /// `None` for a top-level organisation.
    pub parent_org_id: Option<String>,
}

/// A group within an organisation (can be nested).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Group {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub parent_group_id: Option<String>,
    pub created_at: String,
}

/// Membership role (within an org or group).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Admin,
    Member,
    Viewer,
}

impl Role {
    pub fn as_str(&self) -> &'static str {
        match self {
            Role::Admin => "admin",
            Role::Member => "member",
            Role::Viewer => "viewer",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "admin" => Some(Role::Admin),
            "member" => Some(Role::Member),
            "viewer" => Some(Role::Viewer),
            _ => None,
        }
    }
}

// ─── Per-resource permission level ─────────────────────────────────────────────

/// Effective permission level a principal holds on a single resource
/// (dataset, model, or vocabulary). Ordered: `Viewer < Editor < Admin`, so
/// `max()` of several grants yields the strongest one.
///
/// * `Viewer` — read only; cannot modify data.
/// * `Editor` — read + modify the resource's data/content.
/// * `Admin`  — everything an editor can do, plus manage the resource's
///   settings, metadata and access grants (owner-equivalent).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ResourceRole {
    Viewer,
    Editor,
    Admin,
}

impl ResourceRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            ResourceRole::Viewer => "viewer",
            ResourceRole::Editor => "editor",
            ResourceRole::Admin => "admin",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "viewer" => Some(ResourceRole::Viewer),
            "editor" => Some(ResourceRole::Editor),
            "admin" | "owner" => Some(ResourceRole::Admin),
            _ => None,
        }
    }

    /// The default resource role implied by an org/group membership role.
    /// A plain member can edit data; a viewer is read-only; an org/group
    /// admin manages the resource.
    pub fn from_membership(role: Role) -> Self {
        match role {
            Role::Admin => ResourceRole::Admin,
            Role::Member => ResourceRole::Editor,
            Role::Viewer => ResourceRole::Viewer,
        }
    }

    /// May read the resource (always true — every level includes read).
    pub fn can_read(&self) -> bool {
        AccessLevel::from(*self).can_read()
    }

    /// May modify the resource's data/content (editor or admin).
    pub fn can_write(&self) -> bool {
        AccessLevel::from(*self).can_write()
    }

    /// May manage the resource's settings, metadata and access grants (admin).
    pub fn can_manage(&self) -> bool {
        AccessLevel::from(*self).can_manage()
    }
}

/// A single per-resource access grant row.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ResourceGrant {
    pub id: String,
    pub resource_type: String,
    pub resource_id: String,
    /// "user" | "group"
    pub principal_type: String,
    pub principal_id: String,
    /// "viewer" | "editor" | "admin"
    pub role: String,
    pub created_at: String,
    pub created_by: String,
}

// ─── Dataset ─────────────────────────────────────────────────────────────────

/// Dataset visibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    Public,
    Members,
    Private,
}

impl Visibility {
    pub fn as_str(&self) -> &'static str {
        match self {
            Visibility::Public => "public",
            Visibility::Members => "members",
            Visibility::Private => "private",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "public" => Some(Visibility::Public),
            "members" => Some(Visibility::Members),
            "private" => Some(Visibility::Private),
            _ => None,
        }
    }
}

/// Owner type for a dataset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum OwnerType {
    User,
    Organisation,
    Group,
}

impl OwnerType {
    pub fn as_str(&self) -> &'static str {
        match self {
            OwnerType::User => "user",
            OwnerType::Organisation => "organisation",
            OwnerType::Group => "group",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "user" => Some(OwnerType::User),
            "organisation" => Some(OwnerType::Organisation),
            "group" => Some(OwnerType::Group),
            _ => None,
        }
    }
}

/// The logical *kind* / box classification of a dataset or named graph.
///
/// This is a content classification, **not** an access-control role — it is
/// unrelated to [`SystemRole`], [`ResourceRole`], or [`AccessLevel`]. The
/// owning field and DB column remain named `graph_role` for backward compat.
///
/// The three logical layers map to the Description-Logic boxes:
///
/// * `Model`      — **T-Box**: class definitions and class axioms (`owl:Class`,
///   `rdfs:subClassOf`, restrictions).
/// * `Vocabulary` — **R-Box**: object/datatype/annotation properties and
///   relations, plus SKOS concept schemes / controlled vocabularies — the terms
///   that describe how things relate.
/// * `Instances`  — **A-Box**: instance data / assertions (default for
///   user-created datasets).
///
/// plus two orthogonal roles:
///
/// * `Shapes`    — SHACL shape graphs used to validate instance data.
/// * `Entailment` — materialised inference results (written by the reasoner).
/// * `System`    — internal system graphs (registry metadata, etc.).
///
/// and the remaining roles of the layered-graph convention (one graph per
/// role; NEN 2660-2 / linked-data-BIM practice, but domain-neutral):
///
/// * `DomainValues` — enumerations and code lists (SKOS collections of values
///   an instance property may take), as opposed to the concept vocabulary.
/// * `Linkset`   — alignments between datasets or vocabularies: `owl:sameAs`,
///   `skos:exactMatch` and the other SKOS mapping relations.
/// * `Provenance` — PROV-O activity/entity/agent records about the data.
/// * `Catalog`   — DCAT / VoID descriptions of datasets and distributions.
///
/// `model` is the canonical name for the class layer; `ontology` (the
/// convention's own word for it) is accepted as an alias everywhere a role is
/// read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum GraphKind {
    Instances,
    Model,
    Vocabulary,
    Shapes,
    Entailment,
    System,
    #[serde(rename = "domain-values")]
    DomainValues,
    Linkset,
    Provenance,
    Catalog,
}

impl GraphKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            GraphKind::Instances => "instances",
            GraphKind::Model => "model",
            GraphKind::Vocabulary => "vocabulary",
            GraphKind::Shapes => "shapes",
            GraphKind::Entailment => "entailment",
            GraphKind::System => "system",
            GraphKind::DomainValues => "domain-values",
            GraphKind::Linkset => "linkset",
            GraphKind::Provenance => "provenance",
            GraphKind::Catalog => "catalog",
        }
    }

    /// Every role, in display order. The frontend's role lists are checked
    /// against this in CI.
    pub const ALL: [GraphKind; 10] = [
        GraphKind::Instances,
        GraphKind::Model,
        GraphKind::Vocabulary,
        GraphKind::Shapes,
        GraphKind::DomainValues,
        GraphKind::Linkset,
        GraphKind::Provenance,
        GraphKind::Catalog,
        GraphKind::Entailment,
        GraphKind::System,
    ];

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "instances" | "instance" | "abox" => Some(GraphKind::Instances),
            "model" | "data-model" | "ontology" | "tbox" => Some(GraphKind::Model),
            "vocabulary" | "vocab" | "rbox" => Some(GraphKind::Vocabulary),
            "shapes" => Some(GraphKind::Shapes),
            "entailment" => Some(GraphKind::Entailment),
            "system" => Some(GraphKind::System),
            "domain-values" | "domain_values" | "domainvalues" | "values" | "codelist"
            | "code-list" => Some(GraphKind::DomainValues),
            "linkset" | "alignment" | "mappings" => Some(GraphKind::Linkset),
            "provenance" | "prov" => Some(GraphKind::Provenance),
            "catalog" | "catalogue" | "dcat" => Some(GraphKind::Catalog),
            _ => None,
        }
    }
}

/// A named graph registered to a dataset, with its optional role.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DatasetGraphEntry {
    pub graph_iri: String,
    pub graph_role: Option<GraphKind>,
    /// When true, the graph is hidden from dataset viewers and the public; only
    /// principals who can write the owning dataset can see or query it.
    pub private: bool,
}

/// A dataset with access control.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Dataset {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub owner_type: OwnerType,
    pub owner_id: String,
    pub visibility: Visibility,
    pub shacl_on_write: bool,
    /// The shapes graph the dataset is configured with. Served as `null` to a
    /// caller who may not read it: a graph some dataset holds as private is
    /// named only to who may read it by the `/sparql` rule.
    pub shapes_graph_iri: Option<String>,
    /// Model registry ID this dataset's instance data conforms to.
    pub conforms_to_model: Option<String>,
    /// Specific model version (semver) the dataset conforms to.
    pub conforms_to_version: Option<String>,
    pub image_key: Option<String>,
    /// Wide banner/header image object-store key. Distinct from `image_key` (the cover/icon).
    pub banner_key: Option<String>,
    /// Logical classification: instances, model, vocabulary, shapes, entailment, system.
    /// None means unclassified.
    pub graph_role: Option<GraphKind>,
    pub created_at: String,
    pub updated_at: String,
    // DCAT / ADMS / VoID metadata
    pub license: Option<String>,
    pub themes: Option<String>,
    pub keywords: Option<String>,
    pub contact_name: Option<String>,
    pub contact_email: Option<String>,
    pub contact_url: Option<String>,
    pub adms_status: Option<String>,
    pub version_notes: Option<String>,
    pub spatial: Option<String>,
    pub landing_page: Option<String>,
    /// Start of the period the data covers (`dct:temporal`): an `xsd:date`
    /// (`2020-01-01`) or `xsd:dateTime`.
    #[serde(default)]
    pub temporal_start: Option<String>,
    /// End of the period the data covers; same forms as `temporal_start`.
    #[serde(default)]
    pub temporal_end: Option<String>,
    /// How often the dataset is updated (`dct:accrualPeriodicity`): an IRI of
    /// the EU frequency table, e.g.
    /// `http://publications.europa.eu/resource/authority/frequency/ANNUAL`.
    #[serde(default)]
    pub accrual_periodicity: Option<String>,
}

/// A persisted SHACL validation run, including the full report.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ShaclValidationRun {
    pub id: String,
    pub dataset_id: String,
    pub run_timestamp: String,
    pub conforms: bool,
    pub results_count: i64,
    pub violation_count: i64,
    pub warning_count: i64,
    pub info_count: i64,
    /// The full SHACL validation report (deserialized from stored JSON).
    pub report: crate::shacl::report::ValidationReport,
    pub triggered_by: Option<String>,
    pub created_at: String,
}

/// Lightweight summary of a validation run, without the full report payload.
/// Used for dataset-list status and history listings.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ShaclRunSummary {
    pub id: String,
    pub dataset_id: String,
    pub run_timestamp: String,
    pub conforms: bool,
    pub results_count: i64,
    pub violation_count: i64,
    pub warning_count: i64,
    pub info_count: i64,
    pub triggered_by: Option<String>,
    /// The run checked nothing: no shape of its shapes graphs selected a
    /// node (a requirement profile validated without its base, shapes whose
    /// target classes the data does not use). `conforms` is true then and is
    /// not a pass. Omitted when false, and on runs stored before runs
    /// recorded it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub nothing_checked: bool,
}

/// Aggregated dataset usage telemetry: how many times and how recently a
/// dataset was touched. `user_id` is `None` in a single-user (own-footprint)
/// view and populated in the super_admin cross-user view.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DatasetUsageStat {
    pub dataset_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    pub use_count: i64,
    pub last_used: String,
}

/// A SPARQL service within a dataset, exposing selected graphs.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SparqlService {
    pub id: String,
    pub dataset_id: String,
    pub name: String,
    pub slug: String,
    pub sparql_endpoint: String,
    pub description: Option<String>,
    /// Whether the service's SPARQL endpoint answers. An inactive service
    /// answers 404 "Service not found" to every caller, writers included.
    pub is_active: bool,
    pub created_at: String,
}

// ─── Endpoint ACL ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EndpointAclRule {
    pub id: String,
    /// "user" | "organisation" | "group" | "role"
    pub principal_type: String,
    /// user_id, org_id, group_id, or role name (e.g. "admin", "user")
    pub principal_id: String,
    /// Glob-style path pattern, e.g. "/api/datasets/*/sparql"
    pub path_pattern: String,
    /// Comma-separated HTTP methods or "*"
    pub http_methods: String,
    /// "allow" | "deny"
    pub effect: String,
    /// Higher = evaluated first
    pub priority: i64,
    pub created_at: String,
    pub created_by: String,
}

// ─── Graph ACL ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GraphAclRule {
    pub id: String,
    pub graph_iri: String,
    /// "user" | "organisation" | "group" | "role" | "public"
    pub principal_type: String,
    /// principal identifier, or "*" for wildcards
    pub principal_id: String,
    /// "read" | "write" | "admin"
    pub permission: String,
    pub created_at: String,
    pub created_by: String,
}

// ─── Triple Security Labels ───────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TripleSecurityLabel {
    pub id: String,
    pub subject_iri: String,
    pub predicate_iri: String,
    /// Serialised RDF term (IRI as "<iri>" or literal as "\"value\"@lang" etc.)
    pub object_value: String,
    pub graph_iri: String,
    /// Named graph IRI whose graph_acl entries govern visibility of this triple
    pub label_graph_iri: String,
    pub created_at: String,
}

// ─── OAuth / SSO Provider ─────────────────────────────────────────────────────

/// A relying-party client of THIS store's OIDC provider (the client apps that
/// sign users in against the store). Distinct from [`OauthProvider`] — the
/// upstream IdPs this store can sign users in WITH.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OidcClient {
    pub client_id: String,
    pub name: String,
    /// Exact-match redirect allowlist.
    pub redirect_uris: Vec<String>,
    /// true = public SPA (PKCE only, no secret); false = confidential.
    pub public: bool,
    /// Whether a client secret is configured (the secret itself never leaves
    /// the server).
    pub has_secret: bool,
    /// AES-GCM blob of the confidential client's secret (never serialized).
    #[serde(skip)]
    pub secret_enc: Option<String>,
    pub created_at: String,
}

/// A consumed authorization-code row (the exchangeable state of one sign-in).
#[derive(Debug, Clone)]
pub struct OidcAuthCode {
    pub client_id: String,
    pub user_id: String,
    pub redirect_uri: String,
    pub scope: String,
    pub nonce: Option<String>,
    pub code_challenge: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OauthProvider {
    pub id: String,
    pub name: String,
    pub slug: String,
    /// "oidc" | "saml"
    pub provider_type: String,
    pub client_id: Option<String>,
    /// AES-256-GCM encrypted client secret; None when reading (redacted in API responses)
    #[serde(skip_serializing)]
    pub client_secret_enc: Option<String>,
    /// OIDC discovery URL
    pub discovery_url: Option<String>,
    /// Azure AD tenant ID (None = multi-tenant "common")
    pub tenant_id: Option<String>,
    /// SAML entity ID
    pub entity_id: Option<String>,
    /// SAML SSO redirect URL
    pub sso_url: Option<String>,
    /// SAML IdP signing certificate (PEM)
    #[serde(skip_serializing)]
    pub idp_certificate: Option<String>,
    pub scopes: String,
    /// JSON map of IdP group/claim value → grant, e.g.
    /// `{ "team-admins": "admin", "team-pub": "publisher", "staff": "user" }`.
    /// Role values (`super_admin`/`admin`/`user`) set the account role; the
    /// special grant `"publisher"` instead sets the `can_publish` capability.
    pub role_claim_map: Option<String>,
    pub auto_provision: bool,
    pub default_role: String,
    pub is_active: bool,
    /// SAML settings beyond the IdP's entity ID, SSO URL and certificates
    /// (unused for OIDC). Stored as JSON in `oauth_providers.saml_config`.
    #[serde(default)]
    pub saml_config: SamlConfig,
    pub created_at: String,
    pub updated_at: String,
}

/// Input struct for creating/updating an OAuth provider (client secret in plaintext here).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OauthProviderCreate {
    pub name: String,
    pub slug: String,
    pub provider_type: String,
    pub client_id: Option<String>,
    /// Plaintext secret — will be encrypted before storage. Absent on an
    /// update keeps the stored secret.
    pub client_secret: Option<String>,
    /// Pre-encrypted secret — used internally when updating without changing the secret
    #[serde(skip)]
    pub client_secret_enc: Option<String>,
    pub discovery_url: Option<String>,
    pub tenant_id: Option<String>,
    pub entity_id: Option<String>,
    pub sso_url: Option<String>,
    /// SAML IdP signing certificate(s): one or more PEM blocks (or bare
    /// base64 DER, one per line), so a certificate rollover can trust the old
    /// and the new key at once. Never returned by a read; absent on an update
    /// keeps the stored certificates.
    pub idp_certificate: Option<String>,
    /// Space-separated, e.g. `openid email profile`.
    pub scopes: Option<String>,
    /// JSON object as a string, claim value → grant (see [`OauthProvider`]).
    pub role_claim_map: Option<String>,
    pub auto_provision: bool,
    pub default_role: Option<String>,
    pub is_active: bool,
    /// SAML settings (see [`SamlConfig`]). Absent on an update keeps the
    /// stored settings.
    #[serde(default)]
    pub saml_config: Option<SamlConfig>,
}

/// One of the store's own SAML key pairs for a provider (SP side): signs
/// AuthnRequests and logout messages, and decrypts encrypted assertions.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SamlSpKey {
    pub kid: String,
    pub provider_id: String,
    /// The private key (PKCS#8 PEM) as stored: a secret reference, or
    /// encrypted. Never serialised.
    #[serde(skip_serializing, default)]
    pub private_key_enc: String,
    /// The X.509 certificate published in the SP metadata, base64 DER.
    pub certificate: String,
    /// The key that signs; the others are published and decrypt.
    pub is_current: bool,
    pub created_at: String,
}

/// The IdP session behind a refresh-token family that a SAML sign-in issued.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SamlSession {
    pub family_id: String,
    pub provider_id: String,
    pub user_id: String,
    pub name_id: String,
    pub name_id_format: Option<String>,
    pub name_qualifier: Option<String>,
    pub sp_name_qualifier: Option<String>,
    pub session_index: Option<String>,
    pub created_at: String,
}

/// NameID formats a SAML provider may ask for.
pub const SAML_NAMEID_PERSISTENT: &str = "urn:oasis:names:tc:SAML:2.0:nameid-format:persistent";
pub const SAML_NAMEID_TRANSIENT: &str = "urn:oasis:names:tc:SAML:2.0:nameid-format:transient";
pub const SAML_NAMEID_EMAIL: &str = "urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress";
pub const SAML_NAMEID_UNSPECIFIED: &str = "urn:oasis:names:tc:SAML:1.1:nameid-format:unspecified";

/// Largest clock difference to the IdP a SAML provider may tolerate.
pub const SAML_MAX_CLOCK_SKEW_SECONDS: u32 = 600;

/// Per-provider SAML settings, beyond the IdP's entity ID (`entity_id`), SSO
/// URL (`sso_url`) and signing certificates (`idp_certificate`), which keep
/// their own columns. Every field is optional; the defaults are the
/// recommended policy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct SamlConfig {
    /// The store's entity ID towards this IdP. Default: the provider's SP
    /// metadata URL, `{OTS_BASE_URL}/api/auth/saml/{slug}/metadata`.
    pub sp_entity_id: Option<String>,
    /// Where the IdP metadata was imported from (https), kept for re-import.
    pub idp_metadata_url: Option<String>,
    /// The IdP's Single Logout endpoint (HTTP-Redirect binding). Without it,
    /// signing out here ends only the local session.
    pub idp_slo_url: Option<String>,
    /// Where LogoutResponses go when the IdP names a separate
    /// `ResponseLocation`. Default: `idp_slo_url`.
    pub idp_slo_response_url: Option<String>,
    /// NameID format the AuthnRequest asks for. Default: persistent. A
    /// transient NameID changes on every sign-in, so it is accepted only with
    /// `subject_attribute` set.
    pub name_id_format: Option<String>,
    /// An attribute whose value identifies the account instead of the NameID
    /// (for example `urn:oid:1.3.6.1.4.1.5923.1.1.1.6`, eduPersonPrincipalName).
    pub subject_attribute: Option<String>,
    /// Attribute names (`Name` or `FriendlyName`) read as the email address,
    /// display name and groups. Empty: the built-in list, which covers the
    /// `urn:oid:` names, the Microsoft claim URIs and the plain names.
    pub email_attributes: Vec<String>,
    pub name_attributes: Vec<String>,
    pub group_attributes: Vec<String>,
    /// Accept sign-ins the IdP starts (unsolicited responses). Off by
    /// default: such a response is not bound to a browser, so it permits login
    /// CSRF. When on, each assertion is accepted once (replay cache).
    pub allow_idp_initiated: bool,
    /// Tolerated clock difference to the IdP, in seconds (default 180, at
    /// most 600).
    pub clock_skew_seconds: Option<u32>,
    /// Sign AuthnRequests (HTTP-Redirect binding, RSA-SHA256) with the
    /// provider's SP key. LogoutRequests and LogoutResponses are always signed.
    pub sign_authn_requests: bool,
    /// Refuse responses whose assertion is not encrypted to our SP key.
    pub require_encrypted_assertions: bool,
    /// Technical contact published in the SP metadata.
    pub contact_email: Option<String>,
}

impl SamlConfig {
    /// The NameID format to request.
    pub fn name_id_format_or_default(&self) -> &str {
        self.name_id_format
            .as_deref()
            .map(str::trim)
            .filter(|f| !f.is_empty())
            .unwrap_or(SAML_NAMEID_PERSISTENT)
    }

    /// The tolerated clock skew.
    pub fn clock_skew(&self) -> u32 {
        self.clock_skew_seconds
            .unwrap_or(180)
            .min(SAML_MAX_CLOCK_SKEW_SECONDS)
    }

    /// Check the settings an admin supplied. The message names the field.
    pub fn validate(&self) -> Result<(), String> {
        fn https_or_loopback(field: &str, v: &Option<String>) -> Result<(), String> {
            match v.as_deref().map(str::trim) {
                None | Some("") => Ok(()),
                Some(u) if u.len() > 2048 => Err(format!("saml_config.{field} is too long")),
                Some(u) if crate::auth::oidc_rs::is_secure_idp_url(u) => Ok(()),
                Some(_) => Err(format!(
                    "saml_config.{field} must be an https URL (http only for localhost)"
                )),
            }
        }
        https_or_loopback("idp_metadata_url", &self.idp_metadata_url)?;
        https_or_loopback("idp_slo_url", &self.idp_slo_url)?;
        https_or_loopback("idp_slo_response_url", &self.idp_slo_response_url)?;
        if let Some(id) = self.sp_entity_id.as_deref().map(str::trim) {
            if !id.is_empty() && (id.len() > 1024 || url::Url::parse(id).is_err()) {
                return Err("saml_config.sp_entity_id must be an absolute URI".into());
            }
        }
        let format = self.name_id_format_or_default();
        match format {
            SAML_NAMEID_PERSISTENT | SAML_NAMEID_EMAIL | SAML_NAMEID_UNSPECIFIED => {}
            SAML_NAMEID_TRANSIENT => {
                if self
                    .subject_attribute
                    .as_deref()
                    .is_none_or(|a| a.trim().is_empty())
                {
                    return Err("a transient NameID changes on every sign-in; set \
                                saml_config.subject_attribute to identify accounts"
                        .into());
                }
            }
            other => {
                return Err(format!(
                    "saml_config.name_id_format `{other}` is not supported"
                ))
            }
        }
        if let Some(skew) = self.clock_skew_seconds {
            if skew > SAML_MAX_CLOCK_SKEW_SECONDS {
                return Err(format!(
                    "saml_config.clock_skew_seconds must be at most {SAML_MAX_CLOCK_SKEW_SECONDS}"
                ));
            }
        }
        for (field, list) in [
            ("email_attributes", &self.email_attributes),
            ("name_attributes", &self.name_attributes),
            ("group_attributes", &self.group_attributes),
        ] {
            if list.len() > 32 || list.iter().any(|a| a.trim().is_empty() || a.len() > 512) {
                return Err(format!(
                    "saml_config.{field} takes up to 32 non-empty attribute names"
                ));
            }
        }
        if let Some(mail) = self.contact_email.as_deref().map(str::trim) {
            if !mail.is_empty()
                && (mail.len() > 254 || !mail.contains('@') || mail.contains(char::is_whitespace))
            {
                return Err("saml_config.contact_email is not an email address".into());
            }
        }
        if self
            .subject_attribute
            .as_deref()
            .is_some_and(|a| a.len() > 512)
        {
            return Err("saml_config.subject_attribute is too long".into());
        }
        Ok(())
    }
}

impl OauthProvider {
    /// Whether a browser sign-in can start from this provider, i.e. whether the
    /// login page should offer it. An OIDC entry needs a client ID: the
    /// `env-oidc` entry that `OTS_OIDC_ISSUER` creates has none (it only anchors
    /// resource-server accounts), nor does an OIDC entry saved without one. A
    /// SAML entry needs an SSO URL to send the AuthnRequest to, and a build with
    /// the `saml` feature.
    pub fn offers_login(&self) -> bool {
        let filled = |v: &Option<String>| v.as_deref().is_some_and(|v| !v.trim().is_empty());
        self.is_active
            && match self.provider_type.as_str() {
                "saml" => cfg!(feature = "saml") && filled(&self.sso_url),
                _ => filled(&self.client_id),
            }
    }
}

impl OauthProviderCreate {
    pub fn scopes_or_default(&self) -> String {
        self.scopes
            .clone()
            .unwrap_or_else(|| "openid email profile".to_string())
    }
    pub fn default_role_or_user(&self) -> String {
        self.default_role
            .clone()
            .unwrap_or_else(|| "user".to_string())
    }
}

// ─── Validation reports (Unified Accounts plan, Phase 5) ──────────────────────

/// A stored SHACL validation report with provenance. `report_ttl` is the
/// `sh:ValidationReport` as Turtle (omitted from list responses for size).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationReportRecord {
    pub id: String,
    pub dataset_id: String,
    /// Dataset version this report is associated with (when committed).
    pub version: Option<String>,
    pub conforms: bool,
    #[serde(default)]
    pub report_ttl: String,
    /// Provenance: where the validated data/shapes came from.
    pub data_ref: Option<String>,
    pub shapes_ref: Option<String>,
    /// "platform" (validate-and-commit) | "on-write" (continuous).
    pub source: String,
    pub created_by: Option<String>,
    pub created_at: String,
}

/// An OTS-minted, scoped, expiring share link (Phase 6) — replaces ad-hoc
/// client-side form "login codes" with a server-verified, revocable token.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareLink {
    pub id: String,
    /// SHA-256 of the opaque token; never serialized.
    #[serde(skip_serializing)]
    pub token_hash: String,
    pub dataset_id: String,
    pub graph: Option<String>,
    /// "read" | "submit".
    pub permission: String,
    pub label: Option<String>,
    pub created_by: Option<String>,
    pub expires_at: Option<String>,
    pub revoked: bool,
    pub created_at: String,
}

// ─── OAuth Identity ───────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OauthIdentity {
    pub id: String,
    pub user_id: String,
    pub provider_id: String,
    /// OIDC `sub` claim or SAML NameID
    pub external_subject: String,
    pub external_email: Option<String>,
    pub last_login_at: Option<String>,
    pub created_at: String,
}

/// What a prefix means on this deployment, as set by an administrator.
///
/// The label is the primary key of its table, so two overrides can never share
/// a shorthand. Two labels *may* share a namespace — `dct` and `dcterms` are
/// both right — so the constraint is on the label alone.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PrefixOverride {
    pub label: String,
    pub namespace: String,
    /// The administrator who set it; null for one restored from elsewhere.
    pub created_by: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// One entry of a dataset's prefix table: part of the dataset's own data,
/// changed by an applied RDF Patch's `PA` / `PD` rows and declared by the
/// dataset's Turtle and TriG exports. The label may be empty (`:`).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DatasetPrefix {
    pub label: String,
    pub namespace: String,
    /// Who set it last; null when a version restore or the system did.
    pub updated_by: Option<String>,
    pub updated_at: String,
}

/// An asset (non-RDF file) stored in S3.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Asset {
    pub id: String,
    pub dataset_id: String,
    pub filename: String,
    pub content_type: String,
    pub s3_key: String,
    pub size_bytes: i64,
    pub uploaded_by: String,
    pub created_at: String,
    pub updated_at: Option<String>,
    /// User-supplied display title (falls back to filename when absent).
    pub title: Option<String>,
    /// User-supplied description for this distribution.
    pub description: Option<String>,
    /// Whether this asset is publicly accessible without authentication (only effective when dataset is also public).
    pub public: bool,
    /// Folder path within the dataset's file manager, `/`-separated and
    /// normalized (no leading/trailing slash); empty string = root.
    #[serde(default)]
    pub folder: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vals(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn map_claims_empty_or_absent_map_yields_nothing() {
        assert_eq!(
            map_claims_to_role(&vals(&["any"]), None),
            MappedClaims::default()
        );
        assert_eq!(
            map_claims_to_role(&vals(&["any"]), Some("{}")),
            MappedClaims::default()
        );
        // Map present, but no claim value matched.
        let m = map_claims_to_role(&vals(&["nope"]), Some(r#"{"admins":"admin"}"#));
        assert_eq!(m, MappedClaims::default());
    }

    #[test]
    fn map_claims_picks_strongest_role() {
        let map = r#"{"a":"user","b":"admin","c":"super_admin"}"#;
        let m = map_claims_to_role(&vals(&["a", "b"]), Some(map));
        assert_eq!(m.role, Some(SystemRole::Admin));
        assert!(!m.grant_publish);
        let m = map_claims_to_role(&vals(&["b", "c"]), Some(map));
        assert_eq!(m.role, Some(SystemRole::SuperAdmin));
    }

    #[test]
    fn map_claims_publisher_is_capability_not_role() {
        // "publisher" sets grant_publish without contributing a role.
        let m = map_claims_to_role(&vals(&["pub"]), Some(r#"{"pub":"publisher"}"#));
        assert_eq!(m.role, None, "publisher must not set a role");
        assert!(m.grant_publish);

        // Combined with a real role: role wins, publish still granted.
        let map = r#"{"pub":"publisher","admins":"admin"}"#;
        let m = map_claims_to_role(&vals(&["pub", "admins"]), Some(map));
        assert_eq!(m.role, Some(SystemRole::Admin));
        assert!(m.grant_publish);
    }

    #[test]
    fn access_level_is_ordered_and_capability_consistent() {
        assert!(AccessLevel::Read < AccessLevel::Write);
        assert!(AccessLevel::Write < AccessLevel::Manage);
        // max() yields the strongest grant.
        assert_eq!(
            AccessLevel::Read.max(AccessLevel::Manage),
            AccessLevel::Manage
        );

        assert!(AccessLevel::Read.can_read() && !AccessLevel::Read.can_write());
        assert!(AccessLevel::Write.can_write() && !AccessLevel::Write.can_manage());
        assert!(AccessLevel::Manage.can_manage());
    }

    #[test]
    fn access_level_parses_all_spellings() {
        for s in ["read", "viewer"] {
            assert_eq!(AccessLevel::from_str(s), Some(AccessLevel::Read));
        }
        for s in ["write", "editor"] {
            assert_eq!(AccessLevel::from_str(s), Some(AccessLevel::Write));
        }
        for s in ["manage", "admin", "owner"] {
            assert_eq!(AccessLevel::from_str(s), Some(AccessLevel::Manage));
        }
        assert_eq!(AccessLevel::from_str("nope"), None);
    }

    #[test]
    fn access_level_satisfying_spellings_are_monotonic() {
        // A stronger requirement is satisfied by a subset of the spellings that
        // satisfy a weaker one (manage ⊆ write ⊆ read).
        let read: std::collections::HashSet<_> =
            AccessLevel::Read.satisfying_spellings().iter().collect();
        let write: std::collections::HashSet<_> =
            AccessLevel::Write.satisfying_spellings().iter().collect();
        let manage: std::collections::HashSet<_> =
            AccessLevel::Manage.satisfying_spellings().iter().collect();
        assert!(manage.is_subset(&write));
        assert!(write.is_subset(&read));
        // The canonical stored spellings are all recognised.
        for s in ["read", "write", "admin"] {
            assert!(read.contains(&s));
        }
    }

    #[test]
    fn presentation_types_convert_into_access_level() {
        assert_eq!(AccessLevel::from(ResourceRole::Viewer), AccessLevel::Read);
        assert_eq!(AccessLevel::from(ResourceRole::Editor), AccessLevel::Write);
        assert_eq!(AccessLevel::from(ResourceRole::Admin), AccessLevel::Manage);
        assert_eq!(AccessLevel::from(ApiScope::Read), AccessLevel::Read);
        assert_eq!(AccessLevel::from(ApiScope::Write), AccessLevel::Write);
        assert_eq!(AccessLevel::from(ApiScope::Admin), AccessLevel::Manage);

        // ResourceRole capability checks delegate to AccessLevel.
        assert!(ResourceRole::Editor.can_write() && !ResourceRole::Editor.can_manage());
        assert!(ResourceRole::Admin.can_manage());
    }
}

#[cfg(test)]
mod graph_kind_tests {
    use super::GraphKind;

    #[test]
    fn every_role_round_trips_through_its_string() {
        for k in GraphKind::ALL {
            assert_eq!(GraphKind::from_str(k.as_str()), Some(k), "{}", k.as_str());
            // serde uses the same token (`domain-values`, not `domainvalues`)
            let json = serde_json::to_string(&k).unwrap();
            assert_eq!(json, format!("\"{}\"", k.as_str()));
            assert_eq!(serde_json::from_str::<GraphKind>(&json).unwrap(), k);
        }
    }

    #[test]
    fn layered_convention_aliases_fold_onto_canonical_roles() {
        assert_eq!(GraphKind::from_str("ontology"), Some(GraphKind::Model));
        assert_eq!(GraphKind::from_str("Ontology"), Some(GraphKind::Model));
        assert_eq!(GraphKind::from_str("tbox"), Some(GraphKind::Model));
        assert_eq!(
            GraphKind::from_str("domain_values"),
            Some(GraphKind::DomainValues)
        );
        assert_eq!(
            GraphKind::from_str("codelist"),
            Some(GraphKind::DomainValues)
        );
        assert_eq!(GraphKind::from_str("alignment"), Some(GraphKind::Linkset));
        assert_eq!(GraphKind::from_str("prov"), Some(GraphKind::Provenance));
        assert_eq!(GraphKind::from_str("catalogue"), Some(GraphKind::Catalog));
        assert_eq!(GraphKind::from_str("bogus"), None);
    }
}
