//! data-model versioning REST API.

use axum::extract::{Extension, Multipart, Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use chrono::Utc;
use oxigraph::io::RdfFormat;
use serde_json::json;

use crate::auth::middleware::AuthenticatedUser;
use crate::auth::models::SystemRole;
use crate::server::error::AppError;
use crate::server::routes::run_store_write;
use crate::server::AppState;
use crate::store::{escape_sparql_iri, escape_sparql_literal, TripleStore};

use super::blank_nodes;
use super::diff::{collect_triples, compute_diff, triple_delta, version_revision};
use super::facets::{self, ContentFacets};
use super::merge;
use super::models::{
    ContentAttribution, CreateDataModelRequest, CreateDraftRequest, DataModelRecord,
    DataModelResponse, DataModelVersion, DataModelVersionResponse, DiffParams, PatchVersionRequest,
    SubGraphActionRequest, SubGraphProfile, UpdateDataModelRequest, UpdateVersionRequest,
    VersionDataParams, VersionStatus,
};
use super::registry;
use super::upload;
use super::vocab_files;

// ─── Licence and attribution in responses ─────────────────────────────────────

/// An attribution as served: its NOTICE link made absolute against this
/// server's base URL, so API clients can follow it.
fn served_attribution(state: &AppState, mut a: ContentAttribution) -> ContentAttribution {
    if a.notice_url.starts_with('/') {
        a.notice_url = format!("{}{}", state.base_url, a.notice_url);
    }
    a
}

/// A registry entry with the attribution of the content it holds.
fn model_response(state: &AppState, record: DataModelRecord) -> DataModelResponse {
    let stored = registry::get_attribution(
        &state.store,
        &registry::data_model_iri(&state.base_url, &record.id),
    );
    let latest = record.latest_published.as_deref().and_then(|v| {
        registry::get_attribution(
            &state.store,
            &registry::version_record_iri(&state.base_url, &record.id, v),
        )
    });
    let attribution =
        entry_attribution(&record, stored, latest).map(|a| served_attribution(state, a));
    let facets = entry_facets(state, &record);
    DataModelResponse {
        record,
        attribution,
        facets,
    }
}

/// The stored facets of an entry's latest published version (its latest draft
/// when none is published), when they still describe its content.
fn entry_facets(state: &AppState, record: &DataModelRecord) -> Option<ContentFacets> {
    let latest = record
        .latest_published
        .as_deref()
        .or(record.latest_draft.as_deref())?;
    let version = registry::get_version(&state.store, &state.base_url, &record.id, latest)?;
    facets::stored_if_fresh(&state.store, &state.base_url, &version)
}

/// The licence record an entry is served with. It describes the content the
/// entry serves as its latest: the latest published version's own record
/// when it has one (so an edited copy published as latest is not called the
/// bundled file, unchanged). Otherwise the entry's own record; when the
/// latest published version is content added in this registry, that record
/// says it does not describe it.
fn entry_attribution(
    record: &DataModelRecord,
    stored: Option<ContentAttribution>,
    latest: Option<ContentAttribution>,
) -> Option<ContentAttribution> {
    if latest.is_some() {
        return latest;
    }
    let mut a = stored?;
    if let Some(v) = &record.latest_published {
        a.unchanged = false;
        a.stored_copy = format!(
            "The latest published version, {v}, was added in this registry and has no licence \
             record of its own; this record describes {}, which the entry's other versions hold.",
            vocab_files::source_phrase(&a.file)
        );
    }
    Some(a)
}

/// A version record with the attribution of its content and, for `user`, its
/// graphs that are requirement profiles.
fn version_response(
    state: &AppState,
    parent: &DataModelRecord,
    user: Option<&AuthenticatedUser>,
    version: DataModelVersion,
) -> DataModelVersionResponse {
    let attribution = registry::get_attribution(
        &state.store,
        &registry::version_record_iri(&state.base_url, &version.data_model_id, &version.version),
    )
    .map(|a| served_attribution(state, a));
    let facets = facets::stored_if_fresh(&state.store, &state.base_url, &version);
    let sub_graph_profiles = sub_graph_profiles(state, parent, user, &version);
    DataModelVersionResponse {
        version,
        attribution,
        facets,
        sub_graph_profiles,
    }
}

/// The graphs of `version` that are requirement profiles, each with its base.
/// Which graph is a profile is read from the version's content, so a version
/// whose content is withheld from `user` ([`ensure_servable`]) names none.
fn sub_graph_profiles(
    state: &AppState,
    parent: &DataModelRecord,
    user: Option<&AuthenticatedUser>,
    version: &DataModelVersion,
) -> Vec<SubGraphProfile> {
    if ensure_servable(
        state,
        &version.data_model_id,
        parent,
        &version.version,
        user,
    )
    .is_err()
    {
        return Vec::new();
    }
    crate::shacl_profiles::version_profile_of(state, user, version)
}

// ─── Who sees the authors of an entry ─────────────────────────────────────────

/// Whether `uid` (`None`: anonymous), who may read entry `record`, sees who
/// made it, its versions and its commits: `created_by` on the entry and on a
/// version, a branch's `owner`, a commit's actor, the version authors among
/// the collaborators. That is `OTS_ACTOR_VISIBILITY`'s audience, as for a
/// dataset's history; a writer here is an account that may write the entry
/// (`can_write_ontology`). The owner (`owner_type`, `owner_id`) is not an
/// author and stays named.
fn shows_actors(
    state: &AppState,
    record: &DataModelRecord,
    uid: Option<&str>,
) -> Result<bool, AppError> {
    actor_audience_admits(
        state,
        crate::auth::policy::actor_audience(&state.auth_db),
        record,
        uid,
    )
}

/// [`shows_actors`] with the audience already read, for a listing.
fn actor_audience_admits(
    state: &AppState,
    audience: crate::auth::policy::HistoryAudience,
    record: &DataModelRecord,
    uid: Option<&str>,
) -> Result<bool, AppError> {
    audience
        .admits_with(uid, |uid| {
            state.auth_db.can_write_ontology(
                uid,
                record.owner_type.as_deref(),
                record.owner_id.as_deref(),
            )
        })
        .map_err(|e| AppError::Internal(e.to_string()))
}

// ─── Content whose licence allows no altered copies ───────────────────────────

/// The licence record that makes entry `id` hold content whose licence allows
/// no altered copies (IMBOR).
fn no_derivatives_record(state: &AppState, id: &str) -> Option<ContentAttribution> {
    registry::no_derivatives_attribution(&state.store, &state.base_url, id)
}

fn no_derivatives_refusal(id: &str, a: &ContentAttribution, action: &str) -> AppError {
    AppError::Forbidden(format!(
        "{action} is refused: '{id}' holds {}, whose licence allows no altered copies, so this \
         registry creates and publishes no content in it other than that content, unchanged. \
         Build on it in a model of your own instead.",
        vocab_files::source_phrase(&a.file)
    ))
}

/// Refuse (403) an action that would create, change or publish content in an
/// entry whose content allows no altered copies: an upload, an edit, a draft,
/// a branch, a merge, a rebase or a publish there would make or share an
/// altered copy.
fn refuse_in_no_derivatives_entry(
    state: &AppState,
    id: &str,
    action: &str,
) -> Result<(), AppError> {
    match no_derivatives_record(state, id) {
        Some(a) => Err(no_derivatives_refusal(id, &a, action)),
        None => Ok(()),
    }
}

/// In an entry whose content allows no altered copies, only a version whose
/// record says it is the bundled file, unchanged (checked by the seeder), is
/// served to everyone. Any other version there — one an earlier release let
/// an admin make — is kept, but served only to users who may write the entry.
/// Applies to downloads, term look-ups, diffs and merge previews.
pub(crate) fn ensure_servable(
    state: &AppState,
    id: &str,
    parent: &DataModelRecord,
    version: &str,
    user: Option<&AuthenticatedUser>,
) -> Result<(), AppError> {
    let Some(nd) = no_derivatives_record(state, id) else {
        return Ok(());
    };
    let own = registry::get_attribution(
        &state.store,
        &registry::version_record_iri(&state.base_url, id, version),
    );
    if own.is_some_and(|a| a.no_derivatives && a.unchanged) {
        return Ok(());
    }
    let may_write = match user {
        Some(u) => state
            .auth_db
            .can_write_ontology(
                &u.user_id,
                parent.owner_type.as_deref(),
                parent.owner_id.as_deref(),
            )
            .map_err(|e| AppError::Internal(e.to_string()))?,
        None => false,
    };
    if may_write {
        return Ok(());
    }
    Err(AppError::Forbidden(format!(
        "Version '{version}' of '{id}' is withheld: '{id}' holds {}, whose licence allows no \
         altered copies, and this version is not a checked, unchanged copy of it.",
        vocab_files::source_phrase(&nd.file)
    )))
}

/// Append `extra` to `dst` unless `dst` already says it.
fn merge_text(dst: &mut Option<String>, extra: Option<&str>, sep: &str) {
    let Some(extra) = extra.filter(|e| !e.is_empty()) else {
        return;
    };
    match dst {
        Some(d) if d.contains(extra) => {}
        Some(d) => {
            d.push_str(sep);
            d.push_str(extra);
        }
        None => *dst = Some(extra.to_string()),
    }
}

/// The licence record of content this registry makes from other versions of
/// the same entry: a draft or branch (one source), a merge or rebase (every
/// version it draws on, the one it derives from first). `None` when none of
/// them has a record. It keeps every licence, copyright line, notice and
/// header of the sources, and says the content may have been modified, so a
/// download never calls it the bundled file, unchanged. A source whose
/// licence allows no altered copies is refused (403): an editable copy of it
/// would be one.
fn derived_attribution(
    state: &AppState,
    id: &str,
    sources: &[&str],
    how: &str,
    action: &str,
) -> Result<Option<ContentAttribution>, AppError> {
    let mut records: Vec<ContentAttribution> = Vec::new();
    for v in sources {
        let iri = registry::version_record_iri(&state.base_url, id, v);
        if let Some(a) = registry::get_attribution(&state.store, &iri) {
            if a.no_derivatives {
                return Err(no_derivatives_refusal(id, &a, action));
            }
            records.push(a);
        }
    }
    let mut it = records.into_iter();
    let Some(mut out) = it.next() else {
        return Ok(None);
    };
    let mut files = vec![out.file.clone()];
    for a in it {
        if !files.contains(&a.file) {
            files.push(a.file.clone());
        }
        for l in a.licenses {
            if !out.licenses.contains(&l) {
                out.licenses.push(l);
            }
        }
        for c in a.copyright {
            if !out.copyright.contains(&c) {
                out.copyright.push(c);
            }
        }
        merge_text(&mut out.notice, a.notice.as_deref(), " ");
        merge_text(&mut out.status, a.status.as_deref(), " ");
        merge_text(&mut out.changes, a.changes.as_deref(), " ");
        merge_text(&mut out.remarks, a.remarks.as_deref(), " ");
        merge_text(&mut out.header, a.header.as_deref(), "\n\n");
    }
    let all_bundled = files.iter().all(|f| vocab_files::is_bundled_path(f));
    let names = files
        .iter()
        .map(|f| {
            if vocab_files::is_bundled_path(f) {
                format!("vocab/{f}")
            } else {
                f.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" and ");
    out.stored_copy = match (files.len() > 1, all_bundled) {
        (true, true) => format!(
            "{how}. Its content derives from the bundled files {names}; it may have been \
             modified in this registry, so it is none of those files."
        ),
        (false, true) => format!(
            "{how}. Its content derives from the bundled file {names}; it may have been modified \
             in this registry, so it is not that file."
        ),
        (true, false) => format!(
            "{how}. Its content derives from {names}; it may have been modified in this \
             registry, so it is none of those sources."
        ),
        (false, false) => format!(
            "{how}. Its content derives from {names}; it may have been modified in this \
             registry, so it is not that source."
        ),
    };
    out.unchanged = false;
    Ok(Some(out))
}

/// A version's content has just been changed in place (a PATCH, or version
/// metadata stamped on publish): a record that called it the bundled file's
/// triples, unchanged, now says it may have been modified. The seeder keeps
/// that label (see `seed_vocab`).
fn mark_possibly_modified(state: &AppState, id: &str, ver: &str) -> Result<(), AppError> {
    let iri = registry::version_record_iri(&state.base_url, id, ver);
    registry::mark_possibly_modified(&state.store, &iri, vocab_files::edited_stored_copy)
        .map_err(AppError::from)
}

/// Record a derived licence record on a new version.
fn set_version_attribution(
    state: &AppState,
    id: &str,
    ver: &str,
    a: Option<&ContentAttribution>,
) -> Result<(), AppError> {
    if let Some(a) = a {
        registry::set_attribution(
            &state.store,
            &registry::version_record_iri(&state.base_url, id, ver),
            Some(a),
        )
        .map_err(AppError::from)?;
    }
    Ok(())
}

// ─── Data Model CRUD ──────────────────────────────────────────────────────────

/// GET /api/models
pub async fn list_data_models(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
) -> Result<impl IntoResponse, AppError> {
    let records = registry::list_data_models(&state.store);
    let uid = user.as_deref().map(|u| u.user_id.as_str());
    let filtered: Vec<_> = records
        .into_iter()
        .filter(|o| {
            state
                .auth_db
                .can_access_ontology(
                    uid,
                    o.is_public,
                    o.owner_type.as_deref(),
                    o.owner_id.as_deref(),
                )
                .unwrap_or(false)
        })
        .collect();
    let mut attributions = registry::model_attributions(&state.store);
    let mut latest = registry::latest_published_attributions(&state.store);
    let mut entry_facets = registry::latest_facets(&state.store);
    // Who registered an entry is for `OTS_ACTOR_VISIBILITY`'s audience, entry
    // by entry: the caller may write some of them and not others.
    let audience = crate::auth::policy::actor_audience(&state.auth_db);
    let mut body: Vec<DataModelResponse> = Vec::with_capacity(filtered.len());
    for mut record in filtered {
        if record.created_by.is_some() && !actor_audience_admits(&state, audience, &record, uid)? {
            record.created_by = None;
        }
        body.push(DataModelResponse {
            attribution: entry_attribution(
                &record,
                attributions.remove(&record.id),
                latest.remove(&record.id),
            )
            .map(|a| served_attribution(&state, a)),
            facets: entry_facets.remove(&record.id),
            record,
        });
    }
    Ok(Json(body))
}

/// POST /api/models
pub async fn create_data_model(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Json(body): Json<CreateDataModelRequest>,
) -> Result<impl IntoResponse, AppError> {
    // Any signed-in account may register a model it owns — the same rule as
    // datasets. (This was admin-only, which contradicted the rest of the
    // ownership model: `can_write_ontology` already lets users version their
    // own models, and the import wizard suggests registering model files here —
    // advice a non-admin could not follow.)
    if !user.can_create_datasets(&state.auth_db) {
        return Err(AppError::Unauthorized(
            "This account is not permitted to create data models".to_string(),
        ));
    }
    let title = body.title.trim().to_string();
    let namespace = body.namespace.trim().to_string();
    if title.is_empty() {
        return Err(AppError::BadRequest("title is required".to_string()));
    }

    let is_public = body.is_public.unwrap_or(false);
    // Default owner to the current user if none provided.
    let owner_type = body.owner_type.as_deref().unwrap_or("user").to_string();
    let owner_id = body
        .owner_id
        .clone()
        .unwrap_or_else(|| user.user_id.clone());

    // A non-admin may only create models owned by themselves or by an
    // organisation they may act for — otherwise `owner_id` could attribute a
    // model to a foreign principal. Public listing additionally requires
    // publisher rights, mirroring the dataset visibility gate.
    if !user.is_admin() {
        let parsed_owner = crate::auth::models::OwnerType::from_str(&owner_type)
            .ok_or_else(|| AppError::BadRequest("Invalid owner_type".to_string()))?;
        if !state
            .auth_db
            .can_act_as_owner(&user.user_id, parsed_owner, &owner_id)
            .map_err(|e| AppError::Internal(e.to_string()))?
        {
            return Err(AppError::Unauthorized(
                "You may only create data models owned by yourself or an organisation you belong to"
                    .to_string(),
            ));
        }
        if is_public && !user.is_publisher() {
            return Err(AppError::Unauthorized(
                "Publisher access is required to create a public data model".to_string(),
            ));
        }
    }

    // Derive a URL-safe id from the title
    let id: String = title
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");

    if registry::data_model_exists(&state.store, &state.base_url, &id) {
        return Err(AppError::BadRequest(format!(
            "Data model '{id}' already exists"
        )));
    }

    let now = Utc::now().to_rfc3339();
    registry::insert_data_model(
        &state.store,
        &state.base_url,
        &id,
        &title,
        &namespace,
        body.description.as_deref(),
        is_public,
        Some(&owner_type),
        Some(&owner_id),
        Some(&format!("{}/users/{}", state.base_url, user.user_id)),
        &now,
    )
    .map_err(AppError::from)?;

    let record = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::Internal("Failed to retrieve created ontology".to_string()))?;
    Ok((StatusCode::CREATED, Json(model_response(&state, record))))
}

/// GET /api/models/:id
pub async fn get_data_model(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, AppError> {
    let mut record = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;
    let uid = user.as_deref().map(|u| u.user_id.as_str());
    if !state
        .auth_db
        .can_access_ontology(
            uid,
            record.is_public,
            record.owner_type.as_deref(),
            record.owner_id.as_deref(),
        )
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::NotFound(format!("Data model '{id}' not found")));
    }
    if !shows_actors(&state, &record, uid)? {
        record.created_by = None;
    }
    Ok(Json(model_response(&state, record)))
}

/// DELETE /api/models/:id
pub async fn delete_data_model(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, AppError> {
    if user.role != SystemRole::SuperAdmin {
        return Err(AppError::Unauthorized(
            "Super-admin access required to delete an ontology".to_string(),
        ));
    }

    // Enumerate + delete all version data graphs, then the registry records, in one
    // blocking task under the write timeout. Held off the async runtime so this
    // (potentially large) delete can't pin a Tokio worker or block reads/liveness.
    let store = state.store.clone();
    let base = state.base_url.to_string();
    let model_id = id.clone();
    run_store_write(&state, "data model delete", move || {
        let versions = registry::list_versions(&store, &base, &model_id);
        let mut all_iris: Vec<String> = Vec::new();
        for ver in &versions {
            all_iris.extend(ver.content_graphs());
        }
        let iri_refs: Vec<&str> = all_iris.iter().map(|s| s.as_str()).collect();
        store.bulk_delete_graphs(&iri_refs)?;
        registry::delete_data_model(&store, &base, &model_id)
    })
    .await?;
    state.auth_db.invalidate_accessible_graphs_cache();
    Ok(StatusCode::NO_CONTENT)
}

/// PATCH /api/models/:id
pub async fn update_data_model(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(id): Path<String>,
    Json(body): Json<UpdateDataModelRequest>,
) -> Result<impl IntoResponse, AppError> {
    let existing = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;
    if !state
        .auth_db
        .can_write_ontology(
            &user.user_id,
            existing.owner_type.as_deref(),
            existing.owner_id.as_deref(),
        )
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::Unauthorized(
            "Write access to this data model required".to_string(),
        ));
    }
    // Owner reassignment (donating the model to another user/org) is restricted to
    // system admins: the write check above runs against the EXISTING owner, so
    // without this an owner could repoint owner_id at an arbitrary org (handing its
    // admins control) or at a bogus principal that orphans the resource.
    let reassigning_owner = (body.owner_type.is_some()
        && body.owner_type.as_deref() != existing.owner_type.as_deref())
        || (body.owner_id.is_some() && body.owner_id.as_deref() != existing.owner_id.as_deref());
    if reassigning_owner && !user.is_admin() {
        return Err(AppError::Forbidden(
            "Only an administrator may change ontology ownership".to_string(),
        ));
    }
    // Turning a private model public is a publish act — same gate as datasets.
    if body.is_public == Some(true) && !existing.is_public && !user.is_publisher() {
        return Err(AppError::Forbidden(
            "Publisher access is required to make a data model public".to_string(),
        ));
    }
    let store = state.store.clone();
    let base = state.base_url.to_string();
    let model_id = id.clone();
    run_store_write(&state, "data model update", move || {
        registry::update_data_model(
            &store,
            &base,
            &model_id,
            body.title.as_deref(),
            body.namespace.as_deref(),
            body.description.as_deref(),
            body.is_public,
            body.owner_type.as_deref(),
            body.owner_id.as_deref(),
        )
    })
    .await?;
    // Visibility and ownership decide who reads the entry's graphs.
    state.auth_db.invalidate_accessible_graphs_cache();
    let record = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::Internal("Failed to retrieve updated ontology".to_string()))?;
    Ok(Json(model_response(&state, record)))
}

// ─── Version listing and metadata ─────────────────────────────────────────────

/// GET /api/models/:id/versions
pub async fn list_versions(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, AppError> {
    let ontology = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;
    let uid = user.as_deref().map(|u| u.user_id.as_str());
    if !state
        .auth_db
        .can_access_ontology(
            uid,
            ontology.is_public,
            ontology.owner_type.as_deref(),
            ontology.owner_id.as_deref(),
        )
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::NotFound(format!("Data model '{id}' not found")));
    }
    let mut versions = registry::list_versions(&state.store, &state.base_url, &id);
    if !shows_actors(&state, &ontology, uid)? {
        for v in &mut versions {
            v.created_by = None;
        }
    }
    let mut attributions = registry::version_attributions(&state.store, &state.base_url, &id);
    let body: Vec<DataModelVersionResponse> = versions
        .into_iter()
        .map(|version| DataModelVersionResponse {
            attribution: attributions
                .remove(&version.version)
                .map(|a| served_attribution(&state, a)),
            facets: facets::stored_if_fresh(&state.store, &state.base_url, &version),
            sub_graph_profiles: sub_graph_profiles(&state, &ontology, user.as_deref(), &version),
            version,
        })
        .collect();
    Ok(Json(body))
}

/// GET /api/models/:id/versions/:ver
pub async fn get_version(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Path((id, ver)): Path<(String, String)>,
) -> Result<impl IntoResponse, AppError> {
    let ontology = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;
    let uid = user.as_deref().map(|u| u.user_id.as_str());
    if !state
        .auth_db
        .can_access_ontology(
            uid,
            ontology.is_public,
            ontology.owner_type.as_deref(),
            ontology.owner_id.as_deref(),
        )
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::NotFound(format!("Data model '{id}' not found")));
    }
    let mut record = registry::get_version(&state.store, &state.base_url, &id, &ver)
        .ok_or_else(|| AppError::NotFound(format!("Version '{ver}' not found")))?;
    if !shows_actors(&state, &ontology, uid)? {
        record.created_by = None;
    }
    // Opening one version counts its content when that has not been done, or
    // the content has changed since, and it is small enough to scan here.
    let counted = {
        let (store, base, version) = (
            state.store.clone(),
            state.base_url.to_string(),
            record.clone(),
        );
        tokio::task::spawn_blocking(move || facets::ensure_inline(&store, &base, &version))
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?
    };
    let mut response = version_response(&state, &ontology, user.as_deref(), record);
    response.facets = counted.or(response.facets);
    Ok(Json(response))
}

/// GET /api/models/:id/collaborators
///
/// The accounts around this entry: its owner (a user) or the members of the
/// owning organisation, plus any other account that made a version (draft
/// holders). Deduplicated, owner/org first. A list of accounts is not every
/// reader's in full:
///
/// * the members of the owning organisation are listed to its members and to
///   administrators, as `GET /api/organisations/:id/members` lists them;
/// * who made a version is for `OTS_ACTOR_VISIBILITY`'s audience
///   ([`shows_actors`]);
/// * an e-mail address is given only to the owner's side (the owning user,
///   a member of the owning organisation) and to administrators.
///
/// The owning user is named to every reader: the entry's record names them.
pub async fn list_collaborators(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, AppError> {
    let record = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;
    let uid = user.as_deref().map(|u| u.user_id.as_str());
    if !state
        .auth_db
        .can_access_ontology(
            uid,
            record.is_public,
            record.owner_type.as_deref(),
            record.owner_id.as_deref(),
        )
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::NotFound(format!("Data model '{id}' not found")));
    }
    let owners_side = on_owners_side(
        state.auth_db.as_ref(),
        user.as_deref(),
        record.owner_type.as_deref(),
        record.owner_id.as_deref(),
    )
    .map_err(|e| AppError::Internal(e.to_string()))?;
    let created_by: Vec<String> = if shows_actors(&state, &record, uid)? {
        registry::list_versions(&state.store, &state.base_url, &id)
            .into_iter()
            .filter_map(|v| v.created_by)
            .collect()
    } else {
        Vec::new()
    };
    let list = collaborators_for(
        state.auth_db.as_ref(),
        record.owner_type.as_deref(),
        record.owner_id.as_deref(),
        &created_by,
        owners_side,
    );
    Ok(Json(list))
}

/// GET /api/models/:id/commits — provenance trail for this model.
pub async fn list_commits(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Path(id): Path<String>,
    Query(params): Query<crate::commit_log::CommitsParams>,
) -> Result<impl IntoResponse, AppError> {
    let record = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;
    let uid = user.as_deref().map(|u| u.user_id.as_str());
    if !state
        .auth_db
        .can_access_ontology(
            uid,
            record.is_public,
            record.owner_type.as_deref(),
            record.owner_id.as_deref(),
        )
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::NotFound(format!("Data model '{id}' not found")));
    }
    let subject = format!("{}/data-model/{}", state.base_url, id);
    let scope = crate::commit_log::CommitScope::Subject(subject);
    let mut commits = crate::commit_log::list_commits(&state.store, &scope, &params.to_query());
    // Who made a commit is for `OTS_ACTOR_VISIBILITY`'s audience; below it the
    // trail keeps its messages, times and counts and names nobody.
    if shows_actors(&state, &record, uid)? {
        crate::commit_log::resolve_actors(state.auth_db.as_ref(), &mut commits);
    } else {
        crate::commit_log::withhold_actors(&mut commits);
    }
    Ok(Json(commits))
}

/// PATCH /api/models/:id/versions/:ver
pub async fn update_version_notes(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((id, ver)): Path<(String, String)>,
    Json(body): Json<UpdateVersionRequest>,
) -> Result<impl IntoResponse, AppError> {
    let parent = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;
    if !state
        .auth_db
        .can_write_ontology(
            &user.user_id,
            parent.owner_type.as_deref(),
            parent.owner_id.as_deref(),
        )
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::Unauthorized(
            "Write access to this data model required".to_string(),
        ));
    }
    if registry::get_version(&state.store, &state.base_url, &id, &ver).is_none() {
        return Err(AppError::NotFound(format!("Version '{ver}' not found")));
    }
    registry::update_version_notes(
        &state.store,
        &state.base_url,
        &id,
        &ver,
        body.notes.as_deref(),
    )
    .map_err(AppError::from)?;
    let record = registry::get_version(&state.store, &state.base_url, &id, &ver)
        .ok_or_else(|| AppError::Internal("Failed to retrieve updated version".to_string()))?;
    Ok(Json(version_response(&state, &parent, Some(&user), record)))
}

// ─── Version data download ────────────────────────────────────────────────────

/// GET /api/models/:id/versions/:ver/data
pub async fn get_version_data(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Path((id, ver)): Path<(String, String)>,
    Query(params): Query<VersionDataParams>,
) -> Result<impl IntoResponse, AppError> {
    // Enforce visibility: private ontologies require access rights
    let ontology = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;
    let uid = user.as_deref().map(|u| u.user_id.as_str());
    if !state
        .auth_db
        .can_access_ontology(
            uid,
            ontology.is_public,
            ontology.owner_type.as_deref(),
            ontology.owner_id.as_deref(),
        )
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::NotFound(format!("Data model '{id}' not found")));
    }
    let record = registry::get_version(&state.store, &state.base_url, &id, &ver)
        .ok_or_else(|| AppError::NotFound(format!("Version '{ver}' not found")))?;
    ensure_servable(&state, &id, &ontology, &record.version, user.as_deref())?;

    let format = match params.format.as_deref().unwrap_or("trig") {
        "turtle" | "ttl" => RdfFormat::Turtle,
        "ntriples" | "nt" => RdfFormat::NTriples,
        "nquads" | "nq" => RdfFormat::NQuads,
        "jsonld" | "json-ld" => RdfFormat::NQuads, // fallback
        _ => RdfFormat::TriG,
    };

    let content_type = match format {
        RdfFormat::Turtle => "text/turtle",
        RdfFormat::NTriples => "application/n-triples",
        RdfFormat::NQuads => "application/n-quads",
        RdfFormat::TriG => "application/trig",
        _ => "application/octet-stream",
    };

    // `graphs=named` keeps the sub-graphs apart: each is written as its own
    // named graph, under the IRI the version lists it by. The default merges
    // them into one graph, as this route always has.
    let named = match params.graphs.as_deref().map(str::trim) {
        None | Some("") | Some("merged") => false,
        Some("named") => true,
        Some(other) => {
            return Err(AppError::BadRequest(format!(
                "Unknown `graphs` value '{other}': `merged` (the default) or `named`."
            )))
        }
    };
    if named && !matches!(format, RdfFormat::TriG | RdfFormat::NQuads) {
        return Err(AppError::BadRequest(
            "`graphs=named` needs a format that holds named graphs: `format=trig` or \
             `format=nquads`."
                .to_string(),
        ));
    }

    // Determine which graphs to dump: all of them, or the sub-graphs that
    // answer to the name given.
    let graphs_to_dump: Vec<String> = match params.graph.as_deref() {
        None | Some("all") => record.content_graphs(),
        Some(wanted) if wanted.trim_start_matches('/').is_empty() => record.content_graphs(),
        Some(wanted) => sub_graphs_named(&record, wanted)
            .into_iter()
            .cloned()
            .collect(),
    };

    // For a single graph (Turtle/NTriples), dump just that graph.
    // For multiple graphs, dump as TriG/NQuads.
    let dump_format =
        if graphs_to_dump.len() == 1 && matches!(format, RdfFormat::Turtle | RdfFormat::NTriples) {
            format
        } else if graphs_to_dump.len() > 1 {
            RdfFormat::TriG
        } else {
            format
        };

    // Seeded vocabularies carry their licence record: a download starts with
    // the bundled file's header as comments (all four formats take `#`
    // comments), except content that allows no altered copies, and every
    // download names its licences and notice in `Link` headers. The preamble
    // calls the content the bundled file, unchanged, only when the record
    // says the seeder checked it; drafts, branches, merges and edited copies
    // are said to be derived from it and possibly modified.
    let attribution = registry::get_attribution(
        &state.store,
        &registry::version_record_iri(&state.base_url, &id, &record.version),
    );
    let notice_url = format!("{}{}", state.base_url, vocab_files::NOTICE_PATH);

    let mut output = Vec::new();
    if let Some(pre) = attribution
        .as_ref()
        .and_then(|a| vocab_files::download_preamble(a, &notice_url))
    {
        output.extend_from_slice(pre.as_bytes());
    }
    if named {
        // A version without sub-graphs has one graph: its own.
        let graphs: Vec<(String, String)> = if graphs_to_dump.is_empty() {
            vec![(record.graph_iri.clone(), record.graph_iri.clone())]
        } else {
            graphs_to_dump
                .iter()
                .map(|g| (g.clone(), g.clone()))
                .collect()
        };
        let prefixes = state.prefix_registry.clone();
        state
            .store
            .dump_graphs_with_prefixes_to_writer(&mut output, format, &graphs, &[], |ns| {
                prefixes.declaration_for(ns)
            })
            .map_err(AppError::from)?;
    } else if graphs_to_dump.is_empty() {
        // Dump the base graph
        let data = state
            .store
            .graph_store_get(Some(&record.graph_iri), dump_format)
            .map_err(AppError::from)?;
        output.extend_from_slice(&data);
    } else if graphs_to_dump.len() == 1 {
        let data = state
            .store
            .graph_store_get(Some(&graphs_to_dump[0]), dump_format)
            .map_err(AppError::from)?;
        output.extend_from_slice(&data);
    } else {
        // Dump multiple graphs: concatenate their TriG serialization
        for g in &graphs_to_dump {
            let data = state
                .store
                .graph_store_get(Some(g), RdfFormat::TriG)
                .map_err(AppError::from)?;
            output.extend_from_slice(&data);
        }
    }

    let extension = if named && format == RdfFormat::NQuads {
        "nq"
    } else {
        "trig"
    };
    let filename = format!("{id}-{ver}.{extension}");
    let content_disposition = format!("attachment; filename=\"{filename}\"");
    // Opaque content revision over the whole version, used for optimistic concurrency.
    let etag = format!(
        "\"{}\"",
        version_revision(&state.store, &version_graphs(&record))
    );
    use axum::http::HeaderValue;
    use axum::response::Response;
    let mut resp = Response::new(axum::body::Body::from(output));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(content_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    resp.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::try_from(content_disposition)
            .unwrap_or_else(|_| HeaderValue::from_static("attachment")),
    );
    if let Ok(v) = HeaderValue::from_str(&etag) {
        resp.headers_mut().insert(header::ETAG, v);
    }
    if let Some(a) = &attribution {
        for link in vocab_files::link_header_values(a, &state.base_url) {
            if let Ok(v) = HeaderValue::from_str(&link) {
                resp.headers_mut().append(header::LINK, v);
            }
        }
    }
    Ok(resp)
}

// ─── Bundled vocabulary notice ────────────────────────────────────────────────

/// GET /vocab/NOTICE.md — attribution and licence texts of the bundled
/// vocabularies the server seeds as reference models. Every seeded entry's
/// licence record links here; the server serves the compiled-in copy so the
/// link resolves even when it does not serve the web UI. Plain text, so every
/// browser displays it rather than downloading it.
pub async fn vocab_notice() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        vocab_files::NOTICE_MD,
    )
}

// ─── Latest published data shortcut ───────────────────────────────────────────

/// GET /api/models/:id/latest/data
pub async fn get_latest_data(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Path(id): Path<String>,
    Query(params): Query<VersionDataParams>,
) -> Result<impl IntoResponse, AppError> {
    let ontology = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;
    let uid = user.as_deref().map(|u| u.user_id.as_str());
    if !state
        .auth_db
        .can_access_ontology(
            uid,
            ontology.is_public,
            ontology.owner_type.as_deref(),
            ontology.owner_id.as_deref(),
        )
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::NotFound(format!("Data model '{id}' not found")));
    }
    let ver = ontology
        .latest_published
        .ok_or_else(|| AppError::NotFound("No published version exists".to_string()))?;
    get_version_data(State(state), user, Path((id, ver)), Query(params)).await
}

// ─── Upload a new version ─────────────────────────────────────────────────────

/// POST /api/models/:id/versions  (multipart)
pub async fn upload_version(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(id): Path<String>,
    mut multipart: Multipart,
) -> Result<impl IntoResponse, AppError> {
    let parent = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;
    if !state
        .auth_db
        .can_write_ontology(
            &user.user_id,
            parent.owner_type.as_deref(),
            parent.owner_id.as_deref(),
        )
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::Unauthorized(
            "Write access to this data model required".to_string(),
        ));
    }

    refuse_in_no_derivatives_entry(&state, &id, "Uploading a version")?;

    let mut file_bytes: Option<Vec<u8>> = None;
    let mut content_type_field = String::from("application/trig");
    let mut filename_field = String::from("upload.trig");
    let mut version_override: Option<String> = None;
    let mut notes: Option<String> = None;
    let mut message: Option<String> = None;
    let mut kind_override: Option<String> = None;
    let mut merge = false;
    let mut is_public = false;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| AppError::BadRequest(format!("Multipart error: {e}")))?
    {
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "file" => {
                if let Some(ct) = field.content_type() {
                    content_type_field = ct.to_string();
                }
                if let Some(fname) = field.file_name() {
                    filename_field = fname.to_string();
                    // Infer content type from extension if not set explicitly
                    if content_type_field == "application/octet-stream"
                        || content_type_field.is_empty()
                    {
                        content_type_field = infer_mime(&filename_field);
                    }
                }
                let bytes = field
                    .bytes()
                    .await
                    .map_err(|e| AppError::BadRequest(format!("Failed to read file: {e}")))?;
                file_bytes = Some(bytes.to_vec());
            }
            "version" => {
                let v = field
                    .text()
                    .await
                    .map_err(|e| AppError::BadRequest(e.to_string()))?;
                let v = v.trim().to_string();
                if !v.is_empty() {
                    version_override = Some(v);
                }
            }
            "kind" => {
                let k = field
                    .text()
                    .await
                    .map_err(|e| AppError::BadRequest(e.to_string()))?;
                let k = k.trim().to_string();
                if !k.is_empty() {
                    kind_override = Some(k);
                }
            }
            "notes" => {
                let n = field
                    .text()
                    .await
                    .map_err(|e| AppError::BadRequest(e.to_string()))?;
                let n = n.trim().to_string();
                if !n.is_empty() {
                    notes = Some(n);
                }
            }
            "message" => {
                let m = field
                    .text()
                    .await
                    .map_err(|e| AppError::BadRequest(e.to_string()))?;
                let m = m.trim().to_string();
                if !m.is_empty() {
                    message = Some(m);
                }
            }
            "merge" => {
                let val = field.text().await.unwrap_or_default();
                merge = val.trim() == "true" || val.trim() == "1";
            }
            "is_public" => {
                let val = field.text().await.unwrap_or_default();
                is_public = val.trim() == "true" || val.trim() == "1";
            }
            _ => {
                // Drain unknown fields
                let _ = field.bytes().await;
            }
        }
    }

    let bytes = file_bytes.ok_or_else(|| AppError::BadRequest("No file provided".to_string()))?;

    // Parse and load is CPU-intensive and calls synchronous Oxigraph APIs.
    // Run it on the blocking thread pool so we don't stall the Tokio executor.
    let store_clone = state.store.clone();
    let base_url_clone = state.base_url.clone();
    let id_clone = id.clone();
    let (result, detected, effective_kind) = tokio::task::spawn_blocking(move || {
        // Parse RDF first
        let quads = upload::parse_rdf(&bytes, &content_type_field, &filename_field)?;

        // Auto-detect kind from RDF content
        let detected = crate::kind_detector::detect(&quads);

        // Resolve the effective kind: an explicit override wins (validated here),
        // otherwise fall back to the auto-detected primary kind.
        let effective_kind = match kind_override.as_deref() {
            Some(k) => Some(crate::kind_detector::parse_kind_override(k).ok_or_else(|| {
                format!("Invalid kind override: '{k}'. Expected: data-model, vocabulary")
            })?),
            None => detected.primary,
        };

        // Guard BEFORE loading: parse_and_load clears and rewrites the target
        // graphs, so an existing version must be rejected here — otherwise a
        // re-upload of an existing version would destroy its data before the
        // post-load existence check below could reject it.
        //
        // Resolve the version exactly the way the loader does: an explicit
        // override wins, otherwise fall back to the file's owl:versionInfo.
        let resolved_version = version_override.clone().or_else(|| {
            quads.iter().find_map(|q| {
                if q.predicate.as_str() == "http://www.w3.org/2002/07/owl#versionInfo" {
                    if let oxigraph::model::Term::Literal(lit) = &q.object {
                        return Some(lit.value().to_string());
                    }
                }
                None
            })
        });
        if let Some(ref v) = resolved_version {
            if registry::version_exists(&store_clone, &base_url_clone, &id_clone, v) {
                return Err(format!(
                    "Version '{v}' already exists. Delete it first or use a different version string."
                ));
            }
        }

        // Proceed with loading
        let result = upload::parse_and_load(
            &store_clone,
            &base_url_clone,
            &id_clone,
            version_override.as_deref(),
            &bytes,
            &content_type_field,
            &filename_field,
            merge,
        )?;

        Ok::<_, String>((result, detected, effective_kind))
    })
    .await
    .map_err(|e| AppError::Internal(format!("Upload task failed: {e}")))?
    .map_err(AppError::BadRequest)?;

    if registry::version_exists(&state.store, &state.base_url, &id, &result.version) {
        return Err(AppError::BadRequest(format!(
            "Version '{}' already exists. Delete it first or use a different version string.",
            result.version
        )));
    }

    let now = Utc::now().to_rfc3339();
    let graph_iri = format!(
        "{}/data-model/{}/version/{}",
        state.base_url, id, result.version
    );

    use super::models::{DataModelVersion, DataModelVersionWithDetection};
    let record = DataModelVersion {
        data_model_id: id.clone(),
        version: result.version.clone(),
        status: if is_public {
            VersionStatus::Published
        } else {
            VersionStatus::Draft
        },
        graph_iri,
        sub_graphs: result.sub_graphs,
        created_at: now,
        created_by: Some(format!("{}/users/{}", state.base_url, user.user_id)),
        derived_from: None,
        notes,
        branch: None,
        sub_graph_status: Vec::new(),
    };

    registry::insert_version(&state.store, &state.base_url, &record).map_err(AppError::from)?;

    // What the upload holds, from the scan it was just given: no second pass.
    let uploaded_facets = ContentFacets::from_evidence(
        &detected.evidence,
        facets::content_triples(&state.store, &record.content_graphs()),
    );
    if let Err(e) = registry::set_version_facets(
        &state.store,
        &registry::version_record_iri(&state.base_url, &id, &record.version),
        &uploaded_facets,
    ) {
        tracing::warn!(model = %id, version = %record.version, error = %e, "facets: the counts of an upload could not be stored");
    }

    // Persist the detected/declared kind on the entry so the registry can badge
    // and filter ontologies vs SKOS vocabularies.
    if let Some(kind) = effective_kind {
        registry::set_data_model_kind(&state.store, &state.base_url, &id, kind)
            .map_err(AppError::from)?;
    }

    if is_public {
        registry::update_latest_published(&state.store, &state.base_url, &id, &result.version)
            .map_err(AppError::from)?;
    } else {
        // A freshly uploaded draft becomes the model's current main-line draft, so
        // keep the ver:latestDraft pointer in sync — mirroring how `create_draft`
        // (the derived-draft flow) and the `is_public` branch above maintain their
        // pointers. Without this, a raw draft upload left `latest_draft` null even
        // though the version is a draft and shows up in the versions list.
        registry::update_latest_draft(&state.store, &state.base_url, &id, &result.version)
            .map_err(AppError::from)?;
    }

    // Record the upload in the provenance trail.
    let mut affected = vec![record.graph_iri.clone()];
    affected.extend(record.sub_graphs.iter().cloned());
    record_patch_commit(
        &state,
        crate::commit_log::CommitKind::DataModel,
        &format!("{}/data-model/{}", state.base_url, id),
        &user,
        &result.version,
        None,
        affected,
        0,
        0,
        None,
        None,
        message.as_deref().or(record.notes.as_deref()),
        None,
    );

    let response = DataModelVersionWithDetection {
        version: record,
        detected: detected.primary,
        mixed: detected.mixed,
        evidence: detected.evidence,
    };

    Ok((StatusCode::CREATED, Json(response)))
}

fn infer_mime(filename: &str) -> String {
    match filename
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_lowercase()
        .as_str()
    {
        "ttl" | "turtle" => "text/turtle".to_string(),
        "nt" => "application/n-triples".to_string(),
        "nq" => "application/n-quads".to_string(),
        "trig" => "application/trig".to_string(),
        "rdf" | "xml" | "owl" => "application/rdf+xml".to_string(),
        "jsonld" | "json" => "application/ld+json".to_string(),
        _ => "application/octet-stream".to_string(),
    }
}

// ─── Patch (edit draft) ───────────────────────────────────────────────────────

/// PATCH /api/models/:id/versions/:ver/data
pub async fn patch_version_data(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((id, ver)): Path<(String, String)>,
    headers: axum::http::HeaderMap,
    Json(body): Json<PatchVersionRequest>,
) -> Result<impl IntoResponse, AppError> {
    let parent = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;
    if !state
        .auth_db
        .can_write_ontology(
            &user.user_id,
            parent.owner_type.as_deref(),
            parent.owner_id.as_deref(),
        )
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::Unauthorized(
            "Write access to this data model required".to_string(),
        ));
    }

    let record = registry::get_version(&state.store, &state.base_url, &id, &ver)
        .ok_or_else(|| AppError::NotFound(format!("Version '{ver}' not found")))?;
    refuse_in_no_derivatives_entry(&state, &id, "Editing a version")?;

    if record.status != VersionStatus::Draft {
        return Err(AppError::BadRequest(
            "Only Draft versions can be edited".to_string(),
        ));
    }

    // Optimistic concurrency: if the client sent If-Match, reject when the draft
    // has moved on since they last read it (another collaborator edited it).
    let current_revision = version_revision(&state.store, &version_graphs(&record));
    if let Some(if_match) = headers
        .get(axum::http::header::IF_MATCH)
        .and_then(|v| v.to_str().ok())
    {
        let expected = if_match.trim().trim_matches('"');
        if expected != "*" && expected != current_revision {
            return Err(AppError::Conflict(json!({
                "error": "stale_revision",
                "message": "This draft was modified since you loaded it. Reload or start a branch.",
                "current_revision": current_revision,
            })));
        }
    }

    // Determine default target graph (used when a triple has no graph override)
    let default_graph = match body.graph.as_deref().unwrap_or("") {
        "" => record.graph_iri.clone(),
        name => sub_graph_or_new(&record, name)?,
    };

    let mut affected: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let (mut added, mut removed) = (body.add.len(), body.remove.len());

    if blank_nodes::names_existing_nodes(&body) {
        // The request names blank nodes the draft already has. SPARQL cannot
        // (`DELETE DATA` refuses a blank node, `INSERT DATA` makes a new one
        // of every label), so its statements are written as quads, all in
        // one transaction.
        let applied = blank_nodes::apply(&state.store, &record, &default_graph, &body)?;
        affected = applied.graphs;
        (added, removed) = (applied.added, applied.removed);
    } else {
        blank_nodes::refuse_undeclared_removals(&body.remove)?;

        // Group the triples by target graph (per-triple graph overrides the
        // request-level default), all of them before the first write: a graph
        // the request may not name is refused with the draft as it was.
        let removes = group_by_graph(&body.remove, &default_graph, &record)?;
        let adds = group_by_graph(&body.add, &default_graph, &record)?;

        for (graph, triples) in removes {
            let block = sparql_triple_block(&triples)?;
            if !block.is_empty() {
                let q = format!(
                    "DELETE DATA {{ GRAPH <{}> {{ {block} }} }}",
                    escape_sparql_iri(&graph)
                );
                state
                    .store
                    .update(&q)
                    .map_err(|e| AppError::BadRequest(e.to_string()))?;
                affected.insert(graph);
            }
        }

        for (graph, triples) in adds {
            let block = sparql_triple_block(&triples)?;
            if !block.is_empty() {
                let q = format!(
                    "INSERT DATA {{ GRAPH <{}> {{ {block} }} }}",
                    escape_sparql_iri(&graph)
                );
                state
                    .store
                    .update(&q)
                    .map_err(|e| AppError::BadRequest(e.to_string()))?;
                affected.insert(graph);
            }
        }
    }

    // A seeded copy the record called unchanged is no longer known to be.
    if !affected.is_empty() {
        mark_possibly_modified(&state, &id, &ver)?;
    }

    // Return the post-edit revision so the client can advance its If-Match token.
    let new_revision = version_revision(&state.store, &version_graphs(&record));

    // Record a commit in the provenance trail (best-effort: never fail the write).
    record_patch_commit(
        &state,
        crate::commit_log::CommitKind::DataModel,
        &format!("{}/data-model/{}", state.base_url, id),
        &user,
        &ver,
        record.branch.as_deref(),
        affected.into_iter().collect(),
        added,
        removed,
        Some(current_revision),
        Some(new_revision.clone()),
        body.message.as_deref(),
        body.metadata.clone(),
    );
    use axum::http::HeaderValue;
    use axum::response::Response;
    let mut resp = Response::new(axum::body::Body::from(
        json!({ "current_revision": new_revision }).to_string(),
    ));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!("\"{new_revision}\"")) {
        resp.headers_mut().insert(header::ETAG, v);
    }
    Ok(resp)
}

/// JSON view of one collaborator on a model/vocabulary; `email` is `null`
/// unless `with_email`.
fn collaborator_json(
    u: &crate::auth::models::User,
    role: &str,
    source: &str,
    with_email: bool,
) -> serde_json::Value {
    json!({
        "user_id": u.id,
        "username": u.username,
        "display_name": u.display_name,
        "email": with_email.then_some(u.email.as_str()),
        "role": role,
        "source": source,
    })
}

/// Whether `user` is on the owner's side of an entry: the owning user, a
/// member (any role) of the owning organisation, or an administrator. They
/// are who the organisation's member list is served to, and who gets the
/// e-mail addresses on the collaborators route.
fn on_owners_side(
    auth_db: &crate::auth::db::AuthDb,
    user: Option<&AuthenticatedUser>,
    owner_type: Option<&str>,
    owner_id: Option<&str>,
) -> anyhow::Result<bool> {
    let Some(user) = user else {
        return Ok(false);
    };
    if user.is_admin() {
        return Ok(true);
    }
    Ok(match (owner_type, owner_id) {
        (Some("user"), Some(oid)) => oid == user.user_id,
        (Some("organisation"), Some(oid)) => {
            auth_db.get_org_membership(&user.user_id, oid)?.is_some()
        }
        _ => false,
    })
}

/// Build the collaborator list for a model/vocabulary given its owner and the
/// `created_by` IRIs of the versions whose authors the caller may see (none
/// below `OTS_ACTOR_VISIBILITY`'s audience). Deduplicated by user; owner/org
/// members are listed first, then any extra draft authors.
///
/// `owners_side` ([`on_owners_side`]) decides the rest: only then are the
/// members of the owning organisation listed, and only then does an entry
/// carry an e-mail address. The owning user is listed either way.
pub fn collaborators_for(
    auth_db: &crate::auth::db::AuthDb,
    owner_type: Option<&str>,
    owner_id: Option<&str>,
    created_by_iris: &[String],
    owners_side: bool,
) -> Vec<serde_json::Value> {
    use std::collections::HashSet;
    let mut out: Vec<serde_json::Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    match (owner_type, owner_id) {
        (Some("user"), Some(oid)) => {
            if let Ok(Some(u)) = auth_db.get_user_by_id(oid) {
                seen.insert(u.id.clone());
                out.push(collaborator_json(&u, "owner", "owner", owners_side));
            }
        }
        (Some("organisation"), Some(oid)) if owners_side => {
            if let Ok(members) = auth_db.list_org_members(oid) {
                for (u, role) in members {
                    if seen.insert(u.id.clone()) {
                        out.push(collaborator_json(
                            &u,
                            role.as_str(),
                            "organisation",
                            owners_side,
                        ));
                    }
                }
            }
        }
        _ => {}
    }

    for iri in created_by_iris {
        let uid = iri.rsplit('/').next().unwrap_or(iri);
        if uid.is_empty() || seen.contains(uid) {
            continue;
        }
        if let Ok(Some(u)) = auth_db.get_user_by_id(uid) {
            seen.insert(u.id.clone());
            out.push(collaborator_json(&u, "contributor", "draft", owners_side));
        }
    }

    out
}

/// Record a commit in the provenance trail for a registry write. Shared by the
/// data-model and vocabulary handlers. Best-effort: a failure to record the
/// commit is logged but never fails the mutation the user already made.
#[allow(clippy::too_many_arguments)]
pub fn record_patch_commit(
    state: &AppState,
    kind: crate::commit_log::CommitKind,
    subject_iri: &str,
    user: &AuthenticatedUser,
    version: &str,
    branch: Option<&str>,
    affected_graphs: Vec<String>,
    added: usize,
    removed: usize,
    parent_revision: Option<String>,
    revision: Option<String>,
    message: Option<&str>,
    metadata: Option<serde_json::Value>,
) {
    let msg = match message.map(str::trim) {
        Some(m) if !m.is_empty() => m.to_string(),
        _ => format!("Edited {version} (+{added}/-{removed})"),
    };
    let mut rec = crate::commit_log::CommitRecord::new(kind, msg);
    rec.actor_iri = Some(format!("{}/users/{}", state.base_url, user.user_id));
    rec.subject_iri = Some(subject_iri.to_string());
    rec.version = Some(version.to_string());
    rec.branch = branch.map(str::to_string);
    rec.affected_graphs = affected_graphs;
    rec.added = added;
    rec.removed = removed;
    rec.parent_revision = parent_revision;
    rec.revision = revision;
    rec.metadata = metadata;
    if let Err(e) = crate::commit_log::insert_commit(&state.store, &state.base_url, &rec) {
        tracing::warn!("failed to record commit for {subject_iri} v{version}: {e}");
    }
}

/// Registry-agnostic view of a version used to compute branch tips. Shared by
/// the data-model and vocabulary `list_branches` endpoints.
pub struct BranchVersionView {
    pub branch: Option<String>,
    pub version: String,
    pub status: String,
    pub derived_from: Option<String>,
    pub created_by: Option<String>,
    pub created_at: String,
    pub sub_graphs: Vec<String>,
}

/// Group versions by branch (None → "main"), pick each branch's tip (newest),
/// and compute ahead/behind triple counts against the branch's base version.
///
/// `views` must be ordered newest-first (as `list_versions` returns them).
pub fn build_branches(
    store: &TripleStore,
    views: &[BranchVersionView],
) -> Vec<super::models::BranchInfo> {
    use std::collections::BTreeMap;
    let by_version: std::collections::HashMap<&str, &BranchVersionView> =
        views.iter().map(|v| (v.version.as_str(), v)).collect();

    // First view per branch is the tip (input is newest-first).
    let mut tips: BTreeMap<String, &BranchVersionView> = BTreeMap::new();
    for v in views {
        let b = v.branch.clone().unwrap_or_else(|| "main".to_string());
        tips.entry(b).or_insert(v);
    }

    tips.into_iter()
        .map(|(branch, tip)| {
            let (mut ahead, mut behind) = (0usize, 0usize);
            if let Some(base_ver) = tip.derived_from.as_deref() {
                if let Some(base) = by_version.get(base_ver) {
                    let (a, b) = triple_delta(store, &base.sub_graphs, &tip.sub_graphs);
                    ahead = a;
                    behind = b;
                }
            }
            super::models::BranchInfo {
                branch,
                tip_version: tip.version.clone(),
                status: tip.status.clone(),
                base_version: tip.derived_from.clone(),
                owner: tip.created_by.clone(),
                created_at: tip.created_at.clone(),
                ahead,
                behind,
            }
        })
        .collect()
}

/// The named graphs that make up a version's content (sub-graphs, or the base
/// graph when none are recorded; see
/// [`DataModelVersion::content_graphs`](super::models::DataModelVersion::content_graphs)).
/// Used for revision hashing, merges and diffs.
fn version_graphs(record: &super::models::DataModelVersion) -> Vec<String> {
    record.content_graphs()
}

/// The sub-graphs of a version that answer to `wanted`, the `graph` a caller
/// names one by: the recorded sub-graph with that IRI, or else every one whose
/// name in the version is `wanted` or, for a nested sub-graph, ends in it at a
/// path boundary (see [`registry::sub_graph_answers_to`]). The tail of an IRI
/// is no name: `shapes` does not select `…/core-shapes`.
fn sub_graphs_named<'a>(
    record: &'a super::models::DataModelVersion,
    wanted: &str,
) -> Vec<&'a String> {
    if let Some(exact) = record.sub_graphs.iter().find(|g| g.as_str() == wanted) {
        return vec![exact];
    }
    record
        .sub_graphs
        .iter()
        .filter(|g| {
            registry::sub_graph_answers_to(
                registry::version_graph_name(&record.graph_iri, g),
                wanted,
            )
        })
        .collect()
}

/// The one sub-graph of a version that `wanted` names, for a write or a
/// lifecycle change: of those that answer to it (see [`sub_graphs_named`]),
/// the one named exactly so, else the only one. `Ok(None)` when none answers.
/// A name several sub-graphs answer to and none bears is refused: taking one
/// of them would put the change in a graph the caller may not have meant.
fn sub_graph_named(
    record: &super::models::DataModelVersion,
    wanted: &str,
) -> Result<Option<String>, AppError> {
    let answering = sub_graphs_named(record, wanted);
    let name = wanted.trim_start_matches('/');
    let exact: Vec<&String> = answering
        .iter()
        .copied()
        .filter(|g| registry::version_graph_name(&record.graph_iri, g) == name)
        .collect();
    let named = if exact.is_empty() { answering } else { exact };
    match named.as_slice() {
        [] => Ok(None),
        [one] => Ok(Some((*one).clone())),
        several => Err(AppError::BadRequest(format!(
            "Graph '{wanted}' names {} sub-graphs of this version ({}); give one by its whole name or IRI",
            several.len(),
            several
                .iter()
                .map(|g| g.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// The graph a write addressed to the sub-graph `wanted` goes to: the
/// sub-graph of that name (see [`sub_graph_named`]) or, the version having
/// none, the graph of that name under its base graph.
fn sub_graph_or_new(
    record: &super::models::DataModelVersion,
    wanted: &str,
) -> Result<String, AppError> {
    Ok(match sub_graph_named(record, wanted)? {
        Some(graph) => graph,
        None => format!("{}/{}", record.graph_iri, wanted.trim_start_matches('/')),
    })
}

/// Group a slice of `RdfTriple` by their effective target graph.
/// A triple's `graph` field overrides the request-level `default_graph`; a
/// name rather than an IRI is resolved against the version's sub-graphs (see
/// [`sub_graph_or_new`]).
fn group_by_graph<'a>(
    triples: &'a [super::models::RdfTriple],
    default_graph: &str,
    record: &super::models::DataModelVersion,
) -> Result<Vec<(String, Vec<&'a super::models::RdfTriple>)>, AppError> {
    use std::collections::BTreeMap;
    let mut map: BTreeMap<String, Vec<&super::models::RdfTriple>> = BTreeMap::new();
    for t in triples {
        let graph = target_graph(t.graph.as_deref(), default_graph, record)?;
        map.entry(graph).or_default().push(t);
    }
    Ok(map.into_iter().collect())
}

/// The graph a statement of a draft edit is aimed at: the request's
/// `default_graph` unless the statement names one, as an absolute IRI or by
/// the name of a sub-graph in the version (see [`sub_graph_or_new`]).
pub(super) fn target_graph(
    graph: Option<&str>,
    default_graph: &str,
    record: &super::models::DataModelVersion,
) -> Result<String, AppError> {
    // An absolute graph override may only target THIS version's content:
    // the base graph, one of its recorded sub-graphs, or a sub-path beneath the
    // base graph. Anything else would let a writer reach another model/tenant's
    // graph, so it is rejected.
    let sub_prefix = format!("{}/", record.graph_iri);
    let is_authorized_target = |g: &str| -> bool {
        g == record.graph_iri.as_str()
            || g.starts_with(&sub_prefix)
            || record.sub_graphs.iter().any(|sg| sg.as_str() == g)
    };
    match graph {
        None | Some("") => Ok(default_graph.to_string()),
        Some(g) => {
            if g.starts_with("http://") || g.starts_with("https://") || g.starts_with("urn:") {
                if !is_authorized_target(g) {
                    return Err(AppError::BadRequest(format!(
                        "Graph '{g}' is not part of this version"
                    )));
                }
                Ok(g.to_string())
            } else {
                sub_graph_or_new(record, g)
            }
        }
    }
}

fn sparql_triple_block(triples: &[&super::models::RdfTriple]) -> Result<String, AppError> {
    let mut lines = Vec::with_capacity(triples.len());
    for t in triples {
        let s = term_to_sparql(&t.s)?;
        let p = term_to_sparql(&t.p)?;
        let o = rdf_value_to_sparql(&t.o)?;
        lines.push(format!("{s} {p} {o} ."));
    }
    Ok(lines.join("\n"))
}

/// Render a subject/predicate (or object IRI/blank node) term as a SPARQL token.
///
/// User-supplied input is never interpolated verbatim: a `<...>`-wrapped value
/// is unwrapped and the inner IRI validated with `NamedNode::new` then re-emitted
/// through `escape_sparql_iri`; a `_:label` blank node is validated with
/// `BlankNode::new`; anything else is treated as a bare IRI and validated/escaped
/// the same way. Invalid terms are rejected as `400 Bad Request` so a payload
/// cannot break out of the surrounding SPARQL.
fn term_to_sparql(t: &str) -> Result<String, AppError> {
    if let Some(label) = t.strip_prefix("_:") {
        // Validate the blank-node label via the oxigraph model API.
        oxigraph::model::BlankNode::new(label)
            .map_err(|_| AppError::BadRequest(format!("Invalid blank node term: '{t}'")))?;
        return Ok(format!("_:{label}"));
    }
    let iri = if t.starts_with('<') && t.ends_with('>') && t.len() >= 2 {
        &t[1..t.len() - 1]
    } else {
        t
    };
    oxigraph::model::NamedNode::new(iri)
        .map_err(|_| AppError::BadRequest(format!("Invalid IRI term: '{t}'")))?;
    Ok(format!("<{}>", escape_sparql_iri(iri)))
}

/// Render a triple object (string IRI/blank node, or a JSON literal object) as a
/// SPARQL token. Literal text is escaped with `escape_sparql_literal`; language
/// tags are validated against `[A-Za-z0-9-]` and datatype IRIs with
/// `NamedNode::new`. Invalid input is rejected as `400 Bad Request`.
pub(super) fn rdf_value_to_sparql(v: &serde_json::Value) -> Result<String, AppError> {
    match v {
        serde_json::Value::String(s) => term_to_sparql(s),
        serde_json::Value::Object(map) => {
            let value = map.get("value").and_then(|v| v.as_str()).unwrap_or("");
            let escaped = escape_sparql_literal(value);
            if let Some(lang) = map.get("lang").and_then(|v| v.as_str()) {
                crate::store::validate_language_tag(lang).map_err(AppError::BadRequest)?;
                Ok(format!("\"{escaped}\"@{lang}"))
            } else if let Some(dt) = map.get("datatype").and_then(|v| v.as_str()) {
                oxigraph::model::NamedNode::new(dt)
                    .map_err(|_| AppError::BadRequest(format!("Invalid datatype IRI: '{dt}'")))?;
                Ok(format!("\"{escaped}\"^^<{}>", escape_sparql_iri(dt)))
            } else {
                Ok(format!("\"{escaped}\""))
            }
        }
        other => Ok(format!("\"{}\"", escape_sparql_literal(&other.to_string()))),
    }
}

// ─── Draft creation ───────────────────────────────────────────────────────────

/// POST /api/models/:id/versions/:ver/draft
pub async fn create_draft(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((id, source_ver)): Path<(String, String)>,
    Json(body): Json<CreateDraftRequest>,
) -> Result<impl IntoResponse, AppError> {
    let parent = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;
    if !state
        .auth_db
        .can_write_ontology(
            &user.user_id,
            parent.owner_type.as_deref(),
            parent.owner_id.as_deref(),
        )
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::Unauthorized(
            "Write access to this data model required".to_string(),
        ));
    }

    let _source = registry::get_version(&state.store, &state.base_url, &id, &source_ver)
        .ok_or_else(|| AppError::NotFound(format!("Source version '{source_ver}' not found")))?;
    refuse_in_no_derivatives_entry(&state, &id, "Creating a draft")?;
    let attribution = derived_attribution(
        &state,
        &id,
        &[&source_ver],
        &format!("Copied in this registry from version {source_ver}"),
        "Creating a draft",
    )?;

    let target_ver = body.target_version.trim().to_string();
    if target_ver.is_empty() {
        return Err(AppError::BadRequest(
            "targetVersion is required".to_string(),
        ));
    }

    if registry::version_exists(&state.store, &state.base_url, &id, &target_ver) {
        return Err(AppError::BadRequest(format!(
            "Version '{}' already exists",
            target_ver
        )));
    }

    // Clone graphs
    let draft_sub_graphs =
        upload::clone_graphs_as_draft(&state.store, &state.base_url, &id, &source_ver, &target_ver)
            .map_err(AppError::from)?;

    let now = Utc::now().to_rfc3339();
    let graph_iri = format!(
        "{}/data-model/{}/version/{}",
        state.base_url, id, target_ver
    );

    let record = DataModelVersion {
        data_model_id: id.clone(),
        version: target_ver.clone(),
        status: VersionStatus::Draft,
        graph_iri,
        sub_graphs: draft_sub_graphs,
        created_at: now,
        created_by: Some(format!("{}/users/{}", state.base_url, user.user_id)),
        derived_from: Some(source_ver.clone()),
        notes: None,
        branch: None,
        sub_graph_status: Vec::new(),
    };

    registry::insert_version(&state.store, &state.base_url, &record).map_err(AppError::from)?;
    set_version_attribution(&state, &id, &target_ver, attribution.as_ref())?;
    registry::update_latest_draft(&state.store, &state.base_url, &id, &target_ver)
        .map_err(AppError::from)?;

    // Record the draft creation in the commit log (a clone, so no triple delta).
    let mut affected = vec![record.graph_iri.clone()];
    affected.extend(record.sub_graphs.iter().cloned());
    let msg = body
        .message
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Created draft {target_ver} from {source_ver}"));
    record_patch_commit(
        &state,
        crate::commit_log::CommitKind::DataModel,
        &format!("{}/data-model/{}", state.base_url, id),
        &user,
        &target_ver,
        None,
        affected,
        0,
        0,
        Some(source_ver.clone()),
        None,
        Some(&msg),
        None,
    );

    Ok((StatusCode::CREATED, Json(record)))
}

/// POST /api/models/:id/branches — create a named branch as a new draft
/// forked from `from_version`. Unlike a plain draft this carries a `branch`
/// label and does not move the model's `latestDraft` pointer.
pub async fn create_branch(
    State(state): State<AppState>,
    user_ext: Option<Extension<AuthenticatedUser>>,
    Path(id): Path<String>,
    Json(body): Json<super::models::CreateBranchRequest>,
) -> Result<impl IntoResponse, AppError> {
    let user = user_ext
        .ok_or_else(|| AppError::Unauthorized("Authentication required".to_string()))?
        .0;
    if !user.is_publisher() {
        return Err(AppError::Forbidden("Publisher access required".to_string()));
    }
    let parent = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;
    if !state
        .auth_db
        .can_write_ontology(
            &user.user_id,
            parent.owner_type.as_deref(),
            parent.owner_id.as_deref(),
        )
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::Unauthorized(
            "Write access to this data model required".to_string(),
        ));
    }

    let branch = body.branch.trim().to_string();
    if branch.is_empty() || branch == "main" {
        return Err(AppError::BadRequest(
            "branch must be a non-empty name other than 'main'".to_string(),
        ));
    }
    registry::get_version(&state.store, &state.base_url, &id, &body.from_version).ok_or_else(
        || AppError::NotFound(format!("Source version '{}' not found", body.from_version)),
    )?;
    refuse_in_no_derivatives_entry(&state, &id, "Creating a branch")?;
    let attribution = derived_attribution(
        &state,
        &id,
        &[&body.from_version],
        &format!("Copied in this registry from version {}", body.from_version),
        "Creating a branch",
    )?;

    let target_ver = body
        .target_version
        .as_deref()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{}-{}", body.from_version, branch));

    if registry::version_exists(&state.store, &state.base_url, &id, &target_ver) {
        return Err(AppError::BadRequest(format!(
            "Version '{target_ver}' already exists"
        )));
    }

    let draft_sub_graphs = upload::clone_graphs_as_draft(
        &state.store,
        &state.base_url,
        &id,
        &body.from_version,
        &target_ver,
    )
    .map_err(AppError::from)?;

    let now = Utc::now().to_rfc3339();
    let graph_iri = format!(
        "{}/data-model/{}/version/{}",
        state.base_url, id, target_ver
    );
    let record = super::models::DataModelVersion {
        data_model_id: id.clone(),
        version: target_ver.clone(),
        status: VersionStatus::Draft,
        graph_iri,
        sub_graphs: draft_sub_graphs,
        created_at: now,
        created_by: Some(format!("{}/users/{}", state.base_url, user.user_id)),
        derived_from: Some(body.from_version.clone()),
        notes: None,
        branch: Some(branch.clone()),
        sub_graph_status: Vec::new(),
    };
    registry::insert_version(&state.store, &state.base_url, &record).map_err(AppError::from)?;
    set_version_attribution(&state, &id, &target_ver, attribution.as_ref())?;

    let msg = body
        .message
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Created branch '{branch}' from {}", body.from_version));
    let mut affected = vec![record.graph_iri.clone()];
    affected.extend(record.sub_graphs.iter().cloned());
    record_patch_commit(
        &state,
        crate::commit_log::CommitKind::DataModel,
        &format!("{}/data-model/{}", state.base_url, id),
        &user,
        &target_ver,
        Some(&branch),
        affected,
        0,
        0,
        Some(body.from_version.clone()),
        None,
        Some(&msg),
        None,
    );

    Ok((StatusCode::CREATED, Json(record)))
}

/// GET /api/models/:id/branches — list branch tips (one per branch name).
pub async fn list_branches(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, AppError> {
    let record = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;
    let uid = user.as_deref().map(|u| u.user_id.as_str());
    if !state
        .auth_db
        .can_access_ontology(
            uid,
            record.is_public,
            record.owner_type.as_deref(),
            record.owner_id.as_deref(),
        )
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::NotFound(format!("Data model '{id}' not found")));
    }
    // A branch's `owner` is who made its tip: `OTS_ACTOR_VISIBILITY`'s audience.
    let actors = shows_actors(&state, &record, uid)?;
    let views: Vec<BranchVersionView> = registry::list_versions(&state.store, &state.base_url, &id)
        .into_iter()
        .map(|v| BranchVersionView {
            sub_graphs: v.content_graphs(),
            branch: v.branch,
            version: v.version,
            status: v.status.as_str().to_string(),
            derived_from: v.derived_from,
            created_by: v.created_by.filter(|_| actors),
            created_at: v.created_at,
        })
        .collect();
    Ok(Json(build_branches(&state.store, &views)))
}

// ─── Merge ──────────────────────────────────────────────────────────────────

/// Walk `prov:wasDerivedFrom` from `version` upward, returning [self, parent, …].
fn ancestor_chain(store: &TripleStore, base_url: &str, id: &str, version: &str) -> Vec<String> {
    let mut chain = Vec::new();
    let mut cur = Some(version.to_string());
    let mut guard = 0;
    while let Some(v) = cur {
        if chain.contains(&v) || guard > 200 {
            break;
        }
        chain.push(v.clone());
        cur = registry::get_version(store, base_url, id, &v).and_then(|r| r.derived_from);
        guard += 1;
    }
    chain
}

/// GET /api/models/:id/merge/preview?from=X&into=Y
pub async fn merge_preview(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Path(id): Path<String>,
    Query(params): Query<merge::MergeParams>,
) -> Result<impl IntoResponse, AppError> {
    let parent = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;
    let uid = user.as_deref().map(|u| u.user_id.as_str());
    if !state
        .auth_db
        .can_access_ontology(
            uid,
            parent.is_public,
            parent.owner_type.as_deref(),
            parent.owner_id.as_deref(),
        )
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::NotFound(format!("Data model '{id}' not found")));
    }
    ensure_servable(&state, &id, &parent, &params.from, user.as_deref())?;
    ensure_servable(&state, &id, &parent, &params.into, user.as_deref())?;
    let preview = compute_merge_preview(
        &state.store,
        &state.base_url,
        &id,
        &params.from,
        &params.into,
    )?;
    Ok(Json(preview))
}

/// POST /api/models/:id/merge — apply resolutions, write a new draft.
pub async fn merge_apply(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(id): Path<String>,
    Json(body): Json<merge::MergeRequest>,
) -> Result<impl IntoResponse, AppError> {
    let parent = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;
    if !state
        .auth_db
        .can_write_ontology(
            &user.user_id,
            parent.owner_type.as_deref(),
            parent.owner_id.as_deref(),
        )
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::Unauthorized(
            "Write access to this data model required".to_string(),
        ));
    }

    let from_rec = registry::get_version(&state.store, &state.base_url, &id, &body.from)
        .ok_or_else(|| AppError::NotFound(format!("Version '{}' not found", body.from)))?;
    let into_rec = registry::get_version(&state.store, &state.base_url, &id, &body.into)
        .ok_or_else(|| AppError::NotFound(format!("Version '{}' not found", body.into)))?;
    if body.from == body.into {
        return Err(AppError::BadRequest(
            "from and into are the same version".to_string(),
        ));
    }
    refuse_in_no_derivatives_entry(&state, &id, "Merging")?;

    let base_ver = merge::lca(
        &ancestor_chain(&state.store, &state.base_url, &id, &body.from),
        &ancestor_chain(&state.store, &state.base_url, &id, &body.into),
    );
    // The merge draws on both sides and, through "base" resolutions, on their
    // common ancestor: it carries all of their licence records.
    let mut sources: Vec<&str> = vec![&body.into, &body.from];
    if let Some(b) = base_ver.as_deref() {
        sources.push(b);
    }
    let attribution = derived_attribution(
        &state,
        &id,
        &sources,
        &format!(
            "Merged in this registry from version {} into version {}",
            body.from, body.into
        ),
        "Merging",
    )?;
    let base = base_ver
        .as_deref()
        .and_then(|v| registry::get_version(&state.store, &state.base_url, &id, v))
        .map(|r| collect_triples(&state.store, &version_graphs(&r)))
        .unwrap_or_default();
    let ours = collect_triples(&state.store, &version_graphs(&from_rec));
    let theirs = collect_triples(&state.store, &version_graphs(&into_rec));

    let merged = merge::resolve(&base, &ours, &theirs, &body.resolutions);

    // If an explicit branch is provided in the request, use it.
    // Otherwise inherit the branch label from the `into` version so that merging
    // main into a branch keeps the branch alive, while merging a branch into
    // main (into has no branch) correctly produces a main-line draft.
    let branch = body.branch.clone().or_else(|| into_rec.branch.clone());
    let target_ver = body
        .target_version
        .as_deref()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{}-merge-{}", body.into, body.from));
    if registry::version_exists(&state.store, &state.base_url, &id, &target_ver) {
        return Err(AppError::BadRequest(format!(
            "Version '{target_ver}' already exists"
        )));
    }

    let graph_iri = format!(
        "{}/data-model/{}/version/{}",
        state.base_url, id, target_ver
    );
    write_merged_graph(&state.store, &graph_iri, &merged).map_err(AppError::from)?;

    let record = super::models::DataModelVersion {
        data_model_id: id.clone(),
        version: target_ver.clone(),
        status: VersionStatus::Draft,
        graph_iri: graph_iri.clone(),
        sub_graphs: vec![graph_iri],
        created_at: Utc::now().to_rfc3339(),
        created_by: Some(format!("{}/users/{}", state.base_url, user.user_id)),
        derived_from: Some(body.into.clone()),
        notes: Some(format!("Merge of {} into {}", body.from, body.into)),
        branch,
        sub_graph_status: Vec::new(),
    };
    registry::insert_version(&state.store, &state.base_url, &record).map_err(AppError::from)?;
    set_version_attribution(&state, &id, &target_ver, attribution.as_ref())?;

    // Record the merge in the commit log, with the triple delta vs the `into` parent.
    let new_graphs = version_graphs(&record);
    let (added, removed) = triple_delta(&state.store, &version_graphs(&into_rec), &new_graphs);
    let msg = body
        .message
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Merged {} into {}", body.from, body.into));
    record_patch_commit(
        &state,
        crate::commit_log::CommitKind::DataModel,
        &format!("{}/data-model/{}", state.base_url, id),
        &user,
        &target_ver,
        record.branch.as_deref(),
        new_graphs,
        added,
        removed,
        Some(body.into.clone()),
        None,
        Some(&msg),
        None,
    );

    Ok((StatusCode::CREATED, Json(record)))
}

/// Shared: compute a 3-way merge preview for two versions of one model/vocab.
pub fn compute_merge_preview(
    store: &TripleStore,
    base_url: &str,
    id: &str,
    from: &str,
    into: &str,
) -> Result<merge::MergePreview, AppError> {
    let from_rec = registry::get_version(store, base_url, id, from)
        .ok_or_else(|| AppError::NotFound(format!("Version '{from}' not found")))?;
    let into_rec = registry::get_version(store, base_url, id, into)
        .ok_or_else(|| AppError::NotFound(format!("Version '{into}' not found")))?;
    let base_ver = merge::lca(
        &ancestor_chain(store, base_url, id, from),
        &ancestor_chain(store, base_url, id, into),
    );
    let base = base_ver
        .as_deref()
        .and_then(|v| registry::get_version(store, base_url, id, v))
        .map(|r| collect_triples(store, &version_graphs(&r)))
        .unwrap_or_default();
    let ours = collect_triples(store, &version_graphs(&from_rec));
    let theirs = collect_triples(store, &version_graphs(&into_rec));
    Ok(merge::preview(base_ver, &base, &ours, &theirs))
}

/// Shared: write a merged triple set into a fresh named graph (chunked INSERT DATA).
pub fn write_merged_graph(
    store: &TripleStore,
    graph_iri: &str,
    triples: &[(String, String, String)],
) -> Result<(), crate::store::engine::StoreError> {
    // Only the graph IRI is escaped; the s/p/o components are already-serialized
    // N-Triples terms carrying their own delimiters, so they must not be touched.
    let graph_iri = escape_sparql_iri(graph_iri);
    for chunk in triples.chunks(1000) {
        let block: String = chunk
            .iter()
            .map(|(s, p, o)| format!("{s} {p} {o} ."))
            .collect::<Vec<_>>()
            .join("\n");
        if !block.is_empty() {
            store.update(&format!(
                "INSERT DATA {{ GRAPH <{graph_iri}> {{ {block} }} }}"
            ))?;
        }
    }
    Ok(())
}

// ─── Rebase ───────────────────────────────────────────────────────────────────

/// POST /api/models/:id/versions/:ver/rebase
///
/// Rebase a branch version onto a newer base (default: latest published).
/// Performs a three-way merge: (LCA, branch_tip, onto) and creates a new
/// Draft with the same branch label whose `derived_from` is `onto`.
/// Returns the new version record plus a `clean` flag and conflict count.
pub async fn rebase_version(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((id, ver)): Path<(String, String)>,
    Json(body): Json<super::models::RebaseRequest>,
) -> Result<impl IntoResponse, AppError> {
    let parent = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;
    if !state
        .auth_db
        .can_write_ontology(
            &user.user_id,
            parent.owner_type.as_deref(),
            parent.owner_id.as_deref(),
        )
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::Unauthorized(
            "Write access to this data model required".to_string(),
        ));
    }

    let branch_rec = registry::get_version(&state.store, &state.base_url, &id, &ver)
        .ok_or_else(|| AppError::NotFound(format!("Version '{ver}' not found")))?;

    let branch_name = branch_rec.branch.clone().ok_or_else(|| {
        AppError::BadRequest("Version has no branch label; use merge instead".to_string())
    })?;

    // Determine target base: explicit `onto` or latest published.
    let onto_ver = body
        .onto
        .clone()
        .or_else(|| parent.latest_published.clone())
        .ok_or_else(|| {
            AppError::BadRequest(
                "No 'onto' version specified and no published version exists".to_string(),
            )
        })?;

    if onto_ver == ver {
        return Err(AppError::BadRequest(
            "Branch tip and rebase target are the same version".to_string(),
        ));
    }

    let onto_rec = registry::get_version(&state.store, &state.base_url, &id, &onto_ver)
        .ok_or_else(|| AppError::NotFound(format!("Rebase target '{onto_ver}' not found")))?;
    refuse_in_no_derivatives_entry(&state, &id, "Rebasing")?;

    // Compute lowest common ancestor.
    let base_ver = merge::lca(
        &ancestor_chain(&state.store, &state.base_url, &id, &ver),
        &ancestor_chain(&state.store, &state.base_url, &id, &onto_ver),
    );
    // The result derives from the new base and the branch tip (and their
    // common ancestor): it carries all of their licence records.
    let mut sources: Vec<&str> = vec![&onto_ver, &ver];
    if let Some(b) = base_ver.as_deref() {
        sources.push(b);
    }
    let attribution = derived_attribution(
        &state,
        &id,
        &sources,
        &format!("Rebased in this registry: version {ver} onto version {onto_ver}"),
        "Rebasing",
    )?;
    let base = base_ver
        .as_deref()
        .and_then(|v| registry::get_version(&state.store, &state.base_url, &id, v))
        .map(|r| collect_triples(&state.store, &version_graphs(&r)))
        .unwrap_or_default();

    // ours = branch tip, theirs = new base (onto).
    let ours = collect_triples(&state.store, &version_graphs(&branch_rec));
    let theirs = collect_triples(&state.store, &version_graphs(&onto_rec));

    // Compute the preview to expose conflict count and clean flag.
    let preview = merge::preview(base_ver.clone(), &base, &ours, &theirs);

    // Resolve (unresolved conflicts default to "ours" to avoid data loss).
    let merged = merge::resolve(&base, &ours, &theirs, &[]);

    let target_ver = body
        .target_version
        .as_deref()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{}-rebase-{}", ver, onto_ver));

    if registry::version_exists(&state.store, &state.base_url, &id, &target_ver) {
        return Err(AppError::BadRequest(format!(
            "Version '{target_ver}' already exists"
        )));
    }

    let graph_iri = format!(
        "{}/data-model/{}/version/{}",
        state.base_url, id, target_ver
    );
    write_merged_graph(&state.store, &graph_iri, &merged).map_err(AppError::from)?;

    let record = super::models::DataModelVersion {
        data_model_id: id.clone(),
        version: target_ver.clone(),
        status: VersionStatus::Draft,
        graph_iri: graph_iri.clone(),
        sub_graphs: vec![graph_iri],
        created_at: Utc::now().to_rfc3339(),
        created_by: Some(format!("{}/users/{}", state.base_url, user.user_id)),
        derived_from: Some(onto_ver.clone()),
        notes: Some(format!("Rebase of {} onto {}", ver, onto_ver)),
        branch: Some(branch_name),
        sub_graph_status: Vec::new(),
    };
    registry::insert_version(&state.store, &state.base_url, &record).map_err(AppError::from)?;
    set_version_attribution(&state, &id, &target_ver, attribution.as_ref())?;

    // Record the rebase in the commit log, with the triple delta vs the `onto` base.
    let new_graphs = version_graphs(&record);
    let (added, removed) = triple_delta(&state.store, &version_graphs(&onto_rec), &new_graphs);
    let msg = body
        .message
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Rebased {ver} onto {onto_ver}"));
    record_patch_commit(
        &state,
        crate::commit_log::CommitKind::DataModel,
        &format!("{}/data-model/{}", state.base_url, id),
        &user,
        &target_ver,
        record.branch.as_deref(),
        new_graphs,
        added,
        removed,
        Some(onto_ver.clone()),
        None,
        Some(&msg),
        None,
    );

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "version": record,
            "clean": preview.clean,
            "conflicts": preview.conflicts.len(),
            "auto_added": preview.auto_added,
            "auto_removed": preview.auto_removed,
        })),
    ))
}

// ─── Stage ────────────────────────────────────────────────────────────────────

/// POST /api/models/:id/versions/:ver/stage
pub async fn stage_version(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((id, ver)): Path<(String, String)>,
) -> Result<impl IntoResponse, AppError> {
    let parent = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;
    if !state
        .auth_db
        .can_write_ontology(
            &user.user_id,
            parent.owner_type.as_deref(),
            parent.owner_id.as_deref(),
        )
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::Unauthorized(
            "Write access to this data model required".to_string(),
        ));
    }

    let record = registry::get_version(&state.store, &state.base_url, &id, &ver)
        .ok_or_else(|| AppError::NotFound(format!("Version '{ver}' not found")))?;

    if record.status != VersionStatus::Draft {
        return Err(AppError::BadRequest(
            "Only Draft versions can be staged".to_string(),
        ));
    }

    registry::update_version_status(
        &state.store,
        &state.base_url,
        &id,
        &ver,
        VersionStatus::Staged,
    )
    .map_err(AppError::from)?;
    // Only clear the model's latestDraft pointer when staging the main-line draft;
    // branch versions have their own tip and must not disturb the main draft pointer.
    if record.branch.is_none() {
        registry::clear_latest_draft(&state.store, &state.base_url, &id).map_err(AppError::from)?;
    }

    Ok(Json(json!({ "status": "staged", "version": ver })))
}

// ─── Publish ──────────────────────────────────────────────────────────────────

/// POST /api/models/:id/versions/:ver/publish
pub async fn publish_version(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((id, ver)): Path<(String, String)>,
) -> Result<impl IntoResponse, AppError> {
    if !user.is_admin() {
        // 403, not 401: the caller is authenticated and merely lacks the role;
        // a 401 made clients treat "not an admin" as a session expiry.
        return Err(AppError::Forbidden("Admin access required".to_string()));
    }

    let record = registry::get_version(&state.store, &state.base_url, &id, &ver)
        .ok_or_else(|| AppError::NotFound(format!("Version '{ver}' not found")))?;
    refuse_in_no_derivatives_entry(&state, &id, "Publishing a version")?;

    if !matches!(record.status, VersionStatus::Staged | VersionStatus::Draft) {
        return Err(AppError::BadRequest(
            "Only Staged or Draft versions can be published".to_string(),
        ));
    }

    let data_model = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;

    // Deprecate the previous latest published version
    let prior_version_iri = if let Some(old_ver) = &data_model.latest_published {
        if old_ver != &ver {
            registry::update_version_status(
                &state.store,
                &state.base_url,
                &id,
                old_ver,
                VersionStatus::Deprecated,
            )
            .map_err(AppError::from)?;
            Some(super::version_iri::build_version_iri(
                &data_model.namespace,
                old_ver,
            ))
        } else {
            None
        }
    } else {
        None
    };

    registry::update_version_status(
        &state.store,
        &state.base_url,
        &id,
        &ver,
        VersionStatus::Published,
    )
    .map_err(AppError::from)?;
    registry::update_latest_published(&state.store, &state.base_url, &id, &ver)
        .map_err(AppError::from)?;
    // A published version's graphs join the readable set of whoever may see
    // the entry (`/sparql`, the Graph Store): make that so now, not at the
    // cache's next expiry.
    state.auth_db.invalidate_accessible_graphs_cache();
    // Publishing a version that was the main-line draft retires the draft pointer.
    // Staging already clears it, but a Draft can be published directly (see the
    // status guard above), so without this `latest_draft` would keep pointing at a
    // now-published version. Guard on equality so an unrelated pending draft pointer
    // is left untouched.
    if record.branch.is_none() && data_model.latest_draft.as_deref() == Some(ver.as_str()) {
        registry::clear_latest_draft(&state.store, &state.base_url, &id).map_err(AppError::from)?;
    }

    // Stamp version metadata into the published version's named graph: OWL
    // `owl:versionIRI`/`owl:priorVersion` for ontologies, DCAT/PAV/SKOS for
    // vocabularies, both for mixed packages, and by entry kind when the graph
    // declares neither an ontology nor a concept scheme.
    let now = Utc::now().to_rfc3339();
    let version_iri = super::version_iri::stamp_version(
        &state.store,
        &record.graph_iri,
        &data_model.namespace,
        &ver,
        &now,
        prior_version_iri.as_deref(),
        data_model.kind,
    )
    .map_err(AppError::from)?;
    // Stamping added triples: a seeded copy is no longer the bundled file.
    mark_possibly_modified(&state, &id, &ver)?;

    // Publishing is the event dependants watch for (datasets pinned to an older
    // version become out of date), so it is on the model's commit log like every
    // other change to the registry.
    let mut affected = vec![record.graph_iri.clone()];
    affected.extend(record.sub_graphs.iter().cloned());
    affected.sort();
    affected.dedup();
    crate::commit_log::record(
        &state.store,
        &state.base_url,
        match data_model.kind {
            crate::kind_detector::RegistryKind::Vocabulary => {
                crate::commit_log::CommitKind::Vocabulary
            }
            _ => crate::commit_log::CommitKind::DataModel,
        },
        format!("Published version {ver}"),
        Some(&user.user_id),
        Some(format!(
            "{}/data-model/{}",
            state.base_url.trim_end_matches('/'),
            id
        )),
        affected,
        0,
        0,
        Some(ver.clone()),
    );

    Ok(Json(json!({
        "status": "published",
        "version": ver,
        "version_iri": version_iri,
    })))
}

/// GET /api/models/:id/dependents — the datasets that declare conformance to this
/// model (`conforms_to_model`), each with the version it is pinned to and whether a
/// newer version has been published since. Visibility-scoped: only datasets the
/// caller may read are listed, so a private dataset never leaks through its model.
pub async fn list_dependents(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, AppError> {
    let model = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;
    let uid = user.as_deref().map(|u| u.user_id.as_str());
    if !state
        .auth_db
        .can_access_ontology(
            uid,
            model.is_public,
            model.owner_type.as_deref(),
            model.owner_id.as_deref(),
        )
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::NotFound(format!("Data model '{id}' not found")));
    }
    let mut datasets = Vec::new();
    for ds in state
        .auth_db
        .list_datasets()
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        if ds.conforms_to_model.as_deref() != Some(id.as_str()) {
            continue;
        }
        if !state.auth_db.can_access_dataset(uid, &ds).unwrap_or(false) {
            continue;
        }
        let pinned = ds.conforms_to_version.clone().filter(|v| !v.is_empty());
        let effective = pinned.clone().or_else(|| model.latest_published.clone());
        let update_available = matches!(
            (&pinned, &model.latest_published),
            (Some(p), Some(l)) if p != l
        );
        let published =
            crate::dataset_versions::registry::list_versions(&state.store, &state.base_url, &ds.id)
                .into_iter()
                .find(|v| {
                    matches!(
                        v.status,
                        crate::dataset_versions::models::VersionStatus::Published
                    )
                });
        datasets.push(json!({
            "dataset_id": ds.id,
            "name": ds.name,
            "visibility": ds.visibility,
            "pinned_version": pinned,
            "effective_version": effective,
            "update_available": update_available,
            "published_version": published.as_ref().map(|v| &v.version),
            "published_conforms_to_version": published.as_ref().and_then(|v| v.conforms_to_version.clone()),
        }));
    }
    Ok(Json(json!({
        "model_id": id,
        "latest_published": model.latest_published,
        "datasets": datasets,
    })))
}

// ─── Deprecate ────────────────────────────────────────────────────────────────

/// POST /api/models/:id/versions/:ver/deprecate
pub async fn deprecate_version(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((id, ver)): Path<(String, String)>,
) -> Result<impl IntoResponse, AppError> {
    if !user.is_admin() {
        // 403, not 401: the caller is authenticated and merely lacks the role;
        // a 401 made clients treat "not an admin" as a session expiry.
        return Err(AppError::Forbidden("Admin access required".to_string()));
    }

    let record = registry::get_version(&state.store, &state.base_url, &id, &ver)
        .ok_or_else(|| AppError::NotFound(format!("Version '{ver}' not found")))?;

    if record.status == VersionStatus::Deprecated {
        return Err(AppError::BadRequest(
            "Version is already deprecated".to_string(),
        ));
    }

    registry::update_version_status(
        &state.store,
        &state.base_url,
        &id,
        &ver,
        VersionStatus::Deprecated,
    )
    .map_err(AppError::from)?;
    // Its graphs leave the readable set the published version put them in.
    state.auth_db.invalidate_accessible_graphs_cache();

    Ok(Json(json!({ "status": "deprecated", "version": ver })))
}

// ─── Delete a version ─────────────────────────────────────────────────────────

/// A dataset depending on a model version, why (`pinned`, `floating`,
/// `dataset_version`), and the dataset version that records it, if any.
type VersionDependent = (crate::auth::models::Dataset, &'static str, Option<String>);

/// Why a dataset depends on model version `ver`: its current pin names it, it
/// floats on the latest published version and that is `ver`, or one of its
/// dataset versions that is not deprecated records it as the model version it
/// conformed to (`dataset_version`).
fn version_dependents(
    state: &AppState,
    model: &DataModelRecord,
    ver: &str,
) -> Result<Vec<VersionDependent>, AppError> {
    let mut out = Vec::new();
    for ds in state
        .auth_db
        .list_datasets()
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        let mut why: Option<(&'static str, Option<String>)> = None;
        if ds.conforms_to_model.as_deref() == Some(model.id.as_str()) {
            match ds.conforms_to_version.as_deref().filter(|v| !v.is_empty()) {
                Some(p) if p == ver => why = Some(("pinned", None)),
                None if model.latest_published.as_deref() == Some(ver) => {
                    why = Some(("floating", None))
                }
                _ => {}
            }
        }
        if why.is_none() {
            why = crate::dataset_versions::registry::list_versions(
                &state.store,
                &state.base_url,
                &ds.id,
            )
            .into_iter()
            .find(|v| {
                v.status != VersionStatus::Deprecated
                    && v.conforms_to_model.as_deref() == Some(model.id.as_str())
                    && v.conforms_to_version.as_deref() == Some(ver)
            })
            .map(|v| ("dataset_version", Some(v.version)));
        }
        if let Some((reason, dataset_version)) = why {
            out.push((ds, reason, dataset_version));
        }
    }
    Ok(out)
}

/// DELETE /api/models/:id/versions/:ver[?force=true]
///
/// Removes one version: its graphs and its registry rows, in one transaction.
/// Admins, and publishers who may write the entry, may do so. A published
/// version (or one with a published subgraph) answers `409` unless `force`;
/// a version datasets depend on answers `409` listing them, `force` or not.
pub async fn delete_version(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((id, ver)): Path<(String, String)>,
    Query(params): Query<super::models::DeleteVersionParams>,
) -> Result<impl IntoResponse, AppError> {
    let model = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;
    // An entry the caller may not see is not there for them.
    if !state
        .auth_db
        .can_access_ontology(
            Some(user.user_id.as_str()),
            model.is_public,
            model.owner_type.as_deref(),
            model.owner_id.as_deref(),
        )
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::NotFound(format!("Data model '{id}' not found")));
    }
    let may_delete = user.is_admin()
        || (user.is_publisher()
            && state
                .auth_db
                .can_write_ontology(
                    &user.user_id,
                    model.owner_type.as_deref(),
                    model.owner_id.as_deref(),
                )
                .map_err(|e| AppError::Internal(e.to_string()))?);
    if !may_delete {
        return Err(AppError::Forbidden(
            "Deleting a version needs an admin, or a publisher who may write this entry"
                .to_string(),
        ));
    }
    let record = registry::get_version(&state.store, &state.base_url, &id, &ver)
        .ok_or_else(|| AppError::NotFound(format!("Version '{ver}' not found")))?;

    let published = record.status == VersionStatus::Published
        || model.latest_published.as_deref() == Some(ver.as_str())
        || record
            .sub_graph_status
            .iter()
            .any(|s| s.status == VersionStatus::Published);
    let dependents = version_dependents(&state, &model, &ver)?;

    let mut reasons = Vec::new();
    if published && !params.force {
        reasons.push(json!({
            "code": "published",
            "message": format!(
                "Version '{ver}' is published; consumers may rely on it. Repeat with ?force=true to delete it anyway."
            ),
        }));
    }
    if !dependents.is_empty() {
        // Name only the datasets the caller may read; count the rest, so a
        // private dataset is not disclosed through the model it conforms to.
        let mut listed = Vec::new();
        let mut hidden = 0usize;
        for (ds, why, dataset_version) in &dependents {
            if state
                .auth_db
                .can_access_dataset(Some(user.user_id.as_str()), ds)
                .unwrap_or(false)
            {
                listed.push(json!({
                    "dataset_id": ds.id,
                    "name": ds.name,
                    "reason": why,
                    "dataset_version": dataset_version,
                }));
            } else {
                hidden += 1;
            }
        }
        reasons.push(json!({
            "code": "dependents",
            "message": format!(
                "{} dataset(s) depend on version '{ver}'. Re-pin them to another version first; force does not override this.",
                dependents.len()
            ),
            "datasets": listed,
            "hidden_datasets": hidden,
        }));
    }
    if !reasons.is_empty() {
        let message = reasons
            .iter()
            .filter_map(|r| r["message"].as_str())
            .collect::<Vec<_>>()
            .join(" ");
        return Err(AppError::Conflict(json!({
            "error": message,
            "model_id": id,
            "version": ver,
            "status": record.status.as_str(),
            "published": published,
            // Whether repeating with ?force=true would succeed.
            "force_allowed": dependents.is_empty(),
            "reasons": reasons,
        })));
    }

    // The version's content: its base graph and sub-graphs, minus any graph
    // another version record also names (left for that version) and any
    // system graph (never a version's to drop).
    let mut graphs = vec![record.graph_iri.clone()];
    graphs.extend(record.sub_graphs.iter().cloned());
    graphs.sort();
    graphs.dedup();
    graphs.retain(|g| !g.starts_with("urn:system:"));
    let ver_iri = registry::version_record_iri(&state.base_url, &id, &ver);
    let shared = registry::graphs_held_by_other_versions(&state.store, &ver_iri, &graphs)
        .ok_or_else(|| {
            AppError::Internal("could not check which graphs other versions hold".to_string())
        })?;
    let (kept, dropped): (Vec<String>, Vec<String>) =
        graphs.into_iter().partition(|g| shared.contains(g));
    let removed: usize = dropped
        .iter()
        .map(|g| state.store.graph_count_cached(Some(g)).unwrap_or(0))
        .sum();

    let store = state.store.clone();
    let base = state.base_url.to_string();
    let (model_id, version, drop_list) = (id.clone(), ver.clone(), dropped.clone());
    run_store_write(&state, "data model version delete", move || {
        registry::delete_version(&store, &base, &model_id, &version, &drop_list)
    })
    .await?;
    // Its graphs leave every readable set they were in.
    state.auth_db.invalidate_accessible_graphs_cache();

    let forced = published && params.force;
    crate::commit_log::record(
        &state.store,
        &state.base_url,
        match model.kind {
            crate::kind_detector::RegistryKind::Vocabulary => {
                crate::commit_log::CommitKind::Vocabulary
            }
            _ => crate::commit_log::CommitKind::DataModel,
        },
        if forced {
            format!("Deleted published version {ver} (forced)")
        } else {
            format!("Deleted version {ver}")
        },
        Some(&user.user_id),
        Some(registry::data_model_iri(
            state.base_url.trim_end_matches('/'),
            &id,
        )),
        dropped.clone(),
        0,
        removed,
        Some(ver.clone()),
    );
    {
        use crate::auth::audit::{AuditEventBuilder, AuditEventType, AuditOutcome};
        state.audit.log(
            AuditEventBuilder::new(AuditEventType::GraphDeleted, AuditOutcome::Success)
                .actor_id(user.user_id.clone())
                .resource("data_model_version", format!("{id}/{ver}"))
                .action("delete_model_version")
                .details(json!({
                    "model_id": id,
                    "version": ver,
                    "status": record.status.as_str(),
                    "forced": forced,
                    "graphs": dropped,
                    "graphs_kept": kept,
                    "triples_removed": removed,
                })),
        );
    }

    Ok(Json(json!({
        "deleted": true,
        "model_id": id,
        "version": ver,
        "forced": forced,
        "graphs_dropped": dropped,
        "graphs_kept": kept,
        "triples_removed": removed,
    })))
}

// ─── Per-subgraph lifecycle (Phase 6) ──────────────────────────────────────────

/// Shared implementation for subgraph stage/publish/deprecate.
async fn transition_sub_graph(
    state: AppState,
    user: AuthenticatedUser,
    id: String,
    ver: String,
    graph: String,
    new_status: VersionStatus,
    require_admin: bool,
) -> Result<impl IntoResponse, AppError> {
    let parent = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;
    if require_admin {
        if !user.is_admin() {
            // 403, not 401: the caller is authenticated and merely lacks the role;
            // a 401 made clients treat "not an admin" as a session expiry.
            return Err(AppError::Forbidden("Admin access required".to_string()));
        }
    } else if !state
        .auth_db
        .can_write_ontology(
            &user.user_id,
            parent.owner_type.as_deref(),
            parent.owner_id.as_deref(),
        )
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::Unauthorized(
            "Write access to this data model required".to_string(),
        ));
    }

    let record = registry::get_version(&state.store, &state.base_url, &id, &ver)
        .ok_or_else(|| AppError::NotFound(format!("Version '{ver}' not found")))?;
    if new_status == VersionStatus::Published {
        refuse_in_no_derivatives_entry(&state, &id, "Publishing a subgraph")?;
    }
    // The body's `graph`: the sub-graph's full IRI, or its name in the version.
    let sub_graph_iri = sub_graph_named(&record, &graph)?.ok_or_else(|| {
        AppError::BadRequest(format!("Subgraph '{graph}' not found in version '{ver}'"))
    })?;

    registry::set_sub_graph_status(
        &state.store,
        &state.base_url,
        &id,
        &ver,
        &sub_graph_iri,
        Some(new_status),
    )
    .map_err(AppError::from)?;

    Ok(Json(json!({
        "status": new_status.as_str(),
        "version": ver,
        "graph": sub_graph_iri,
    })))
}

/// POST /api/models/:id/versions/:ver/subgraph/stage
pub async fn stage_sub_graph(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((id, ver)): Path<(String, String)>,
    Json(body): Json<SubGraphActionRequest>,
) -> Result<impl IntoResponse, AppError> {
    transition_sub_graph(
        state,
        user,
        id,
        ver,
        body.graph,
        VersionStatus::Staged,
        false,
    )
    .await
}

/// POST /api/models/:id/versions/:ver/subgraph/publish
pub async fn publish_sub_graph(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((id, ver)): Path<(String, String)>,
    Json(body): Json<SubGraphActionRequest>,
) -> Result<impl IntoResponse, AppError> {
    transition_sub_graph(
        state,
        user,
        id,
        ver,
        body.graph,
        VersionStatus::Published,
        true,
    )
    .await
}

/// POST /api/models/:id/versions/:ver/subgraph/deprecate
pub async fn deprecate_sub_graph(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((id, ver)): Path<(String, String)>,
    Json(body): Json<SubGraphActionRequest>,
) -> Result<impl IntoResponse, AppError> {
    transition_sub_graph(
        state,
        user,
        id,
        ver,
        body.graph,
        VersionStatus::Deprecated,
        true,
    )
    .await
}

// ─── Diff ─────────────────────────────────────────────────────────────────────

/// GET /api/models/:id/diff?from=X&to=Y&graph=suffix
pub async fn diff_versions(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Path(id): Path<String>,
    Query(params): Query<DiffParams>,
) -> Result<impl IntoResponse, AppError> {
    let parent = registry::get_data_model(&state.store, &state.base_url, &id)
        .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;
    let uid = user.as_deref().map(|u| u.user_id.as_str());
    if !state
        .auth_db
        .can_access_ontology(
            uid,
            parent.is_public,
            parent.owner_type.as_deref(),
            parent.owner_id.as_deref(),
        )
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::NotFound(format!("Data model '{id}' not found")));
    }
    let from_record = registry::get_version(&state.store, &state.base_url, &id, &params.from)
        .ok_or_else(|| AppError::NotFound(format!("Version '{}' not found", params.from)))?;

    let to_record = registry::get_version(&state.store, &state.base_url, &id, &params.to)
        .ok_or_else(|| AppError::NotFound(format!("Version '{}' not found", params.to)))?;
    ensure_servable(&state, &id, &parent, &params.from, user.as_deref())?;
    ensure_servable(&state, &id, &parent, &params.to, user.as_deref())?;

    let result = compute_diff(
        &state.store,
        &from_record.graph_iri,
        &version_graphs(&from_record),
        &to_record.graph_iri,
        &version_graphs(&to_record),
        params.graph.as_deref(),
    );

    Ok(Json(result))
}
