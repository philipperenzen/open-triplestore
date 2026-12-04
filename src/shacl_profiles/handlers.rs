//! `GET /api/shacl/profiles`,
//! `GET /api/datasets/{dataset_id}/profiles/completeness` and
//! `GET /api/datasets/{dataset_id}/profiles/instance`.

use axum::extract::{Path, Query, State};
use axum::{Extension, Json};
use oxigraph::model::{BlankNode, NamedNode, NamedOrBlankNode};
use serde::{Deserialize, Serialize};

use super::completeness::{self, Completeness, InstanceClass};
use super::content::{self, ClassEntry, Finding, View};
use super::{dataset_scope, listed, reads, version_scope, InScope, Listed};
use crate::auth::middleware::AuthenticatedUser;
use crate::auth::models::Dataset;
use crate::data_models::registry;
use crate::server::error::AppError;
use crate::server::AppState;
use crate::shacl_studio::read_scope::ReadScope;

/// The page of missing instances a request gets when it names no `limit`.
const DEFAULT_LIMIT: usize = 50;
/// The largest page.
const MAX_LIMIT: usize = 500;

#[derive(Debug, Deserialize)]
pub struct ProfilesQuery {
    pub dataset: Option<String>,
    pub model: Option<String>,
    pub version: Option<String>,
    pub align: Option<String>,
    pub lang: Option<String>,
    /// `true`: each class also lists the paths its base shape states that
    /// the profile does not ask for.
    pub unasked: Option<String>,
}

/// A requirement profile, read against its base.
#[derive(Debug, Serialize)]
pub struct ProfileEntry {
    pub graph_iri: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub version: Option<String>,
    /// `dataset`: a shapes graph of the dataset. `model`: a graph of the
    /// model version.
    pub source: &'static str,
    /// The graphs of its base.
    pub profile_of: Vec<String>,
    /// A base of the profile is not the caller's to read: nothing of it is
    /// given, so `classes` and `findings` are empty.
    pub withheld: bool,
    pub classes: Vec<ClassEntry>,
    pub findings: Vec<Finding>,
}

#[derive(Debug, Serialize)]
pub struct ProfilesResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dataset: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub profiles: Vec<ProfileEntry>,
}

/// GET /api/shacl/profiles?dataset=<id> | ?model=<id>&version=<v>
///
/// The requirement profiles in scope, each with what it asks for resolved
/// against its base and what does not line up as `findings`.
///
/// For a dataset: the profiles among its shapes graphs (configured, bound,
/// or held with role `shapes`) and among the graphs of the model version it
/// conforms to. For a model version: the profiles among its graphs;
/// `version` defaults to the latest published one.
///
/// A read like any other: a dataset or model the caller may not see answers
/// 404, a graph they may not read is not listed, and a profile whose base
/// they may not read is listed as `withheld` with nothing of the base.
pub async fn list_profiles(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Query(q): Query<ProfilesQuery>,
) -> Result<Json<ProfilesResponse>, AppError> {
    let user = user.map(|Extension(u)| u);
    let lang = language(q.lang.as_deref());
    let align = alignment_asked(q.align.as_deref())?;
    let unasked = flag(q.unasked.as_deref(), "unasked")?;
    let reader = read_scope(&state, user.as_ref())?;

    let dataset_id = q.dataset.filter(|s| !s.is_empty());
    let model_id = q.model.filter(|s| !s.is_empty());
    let (scope, dataset, model, version) = match (dataset_id, model_id) {
        (Some(id), None) => {
            let dataset = visible_dataset(&state, &id, user.as_ref())?;
            let scope = dataset_scope(
                &state,
                &dataset,
                &reader,
                user.as_ref().map(|u| u.user_id.as_str()),
            );
            (scope, Some(id), None, None)
        }
        (None, Some(id)) => {
            let record = registry::get_data_model(&state.store, &state.base_url, &id)
                .ok_or_else(|| AppError::NotFound(format!("Data model '{id}' not found")))?;
            if !state
                .auth_db
                .can_access_ontology(
                    user.as_ref().map(|u| u.user_id.as_str()),
                    record.is_public,
                    record.owner_type.as_deref(),
                    record.owner_id.as_deref(),
                )
                .map_err(|e| AppError::Internal(e.to_string()))?
            {
                return Err(AppError::NotFound(format!("Data model '{id}' not found")));
            }
            let wanted = match q.version.filter(|v| !v.is_empty()) {
                Some(v) => v,
                None => record
                    .latest_published
                    .clone()
                    .ok_or_else(|| AppError::NotFound("No published version exists".to_string()))?,
            };
            let version = registry::get_version(&state.store, &state.base_url, &id, &wanted)
                .ok_or_else(|| AppError::NotFound(format!("Version '{wanted}' not found")))?;
            crate::data_models::handlers::ensure_servable(
                &state,
                &id,
                &record,
                &version.version,
                user.as_ref(),
            )?;
            (
                version_scope(&version),
                None,
                Some(id),
                Some(version.version),
            )
        }
        _ => {
            return Err(AppError::BadRequest(
                "Name one scope: `dataset=<id>`, or `model=<id>` with an optional `version`."
                    .to_string(),
            ))
        }
    };

    let alignment = align.then(|| completeness::alignment_graphs(&state.store, &scope.term_graphs));
    let profiles = listed(&state, &scope, &reads(&state, &reader), None)
        .iter()
        .map(|l| entry(&state, l, &scope, &lang, alignment.as_deref(), unasked))
        .collect();
    Ok(Json(ProfilesResponse {
        dataset,
        model,
        version,
        profiles,
    }))
}

fn entry(
    state: &AppState,
    listed: &Listed,
    scope: &InScope,
    lang: &str,
    alignment: Option<&[String]>,
    unasked: bool,
) -> ProfileEntry {
    let meta = content::metadata(&state.store, &listed.graph, lang);
    let (classes, findings) = if listed.withheld {
        (Vec::new(), Vec::new())
    } else {
        let resolved = content::resolve(&state.store, &listed.graph, &listed.bases);
        let label_graphs = label_graphs(listed, scope);
        let view = View {
            store: &state.store,
            label_graphs: &label_graphs,
            lang,
            alignment,
        };
        (
            content::class_entries(&resolved, &view, unasked),
            resolved.findings,
        )
    };
    ProfileEntry {
        graph_iri: listed.graph.clone(),
        title: meta.title,
        description: meta.description,
        version: meta.version,
        source: listed.source.as_str(),
        profile_of: listed.profile_of.clone(),
        withheld: listed.withheld,
        classes,
        findings,
    }
}

/// Where the label of a class or a path is looked for: the profile, its
/// base, then the model graphs in scope.
fn label_graphs(listed: &Listed, scope: &InScope) -> Vec<String> {
    let mut graphs = vec![listed.graph.clone()];
    for g in listed.bases.iter().chain(&scope.term_graphs) {
        if !graphs.contains(g) {
            graphs.push(g.clone());
        }
    }
    graphs
}

#[derive(Debug, Deserialize)]
pub struct CompletenessQuery {
    pub profile: Option<String>,
    pub class: Option<String>,
    pub path: Option<String>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    pub align: Option<String>,
    pub lang: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct CompletenessResponse {
    pub dataset: String,
    pub profile: String,
    pub title: Option<String>,
    pub profile_of: Vec<String>,
    /// The dataset holds graphs the caller may not read: the counts cover
    /// the graphs they may.
    pub partial: bool,
    #[serde(flatten)]
    pub counts: Completeness,
}

/// GET /api/datasets/{dataset_id}/profiles/completeness?profile=<graph iri>
///
/// How complete the dataset is for one requirement profile: per class the
/// number of instances, per path how many have it filled, and a page of the
/// instances that miss a required value. A count, not a validation run: it
/// records nothing and changes no status.
///
/// The profile is one `GET /api/shacl/profiles?dataset=` lists for this
/// caller; any other graph answers 404. A profile whose base the caller may
/// not read answers 403, naming nothing of the base. The counts cover the
/// dataset graphs the caller may read (`partial` says when that is not all
/// of them) and the graphs of the model version it conforms to.
pub async fn completeness(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Path(dataset_id): Path<String>,
    Query(q): Query<CompletenessQuery>,
) -> Result<Json<CompletenessResponse>, AppError> {
    let user = user.map(|Extension(u)| u);
    let lang = language(q.lang.as_deref());
    let align = alignment_asked(q.align.as_deref())?;
    let dataset = visible_dataset(&state, &dataset_id, user.as_ref())?;

    let profile = q
        .profile
        .filter(|p| !p.trim().is_empty())
        .ok_or_else(|| AppError::BadRequest("`profile=<graph iri>` is required.".to_string()))?;
    if NamedNode::new(profile.as_str()).is_err() {
        return Err(AppError::BadRequest(
            "`profile` is not an absolute IRI.".to_string(),
        ));
    }

    let reader = read_scope(&state, user.as_ref())?;
    let uid = user.as_ref().map(|u| u.user_id.as_str());
    let scope = dataset_scope(&state, &dataset, &reader, uid);
    let wanted = [profile.clone()];
    let found = listed(&state, &scope, &reads(&state, &reader), Some(&wanted))
        .into_iter()
        .next()
        // The same answer for a graph that is no profile, is not of this
        // dataset, or is not the caller's to read: none can be told apart.
        .ok_or_else(|| {
            AppError::NotFound(format!(
                "<{profile}> is not a requirement profile of this dataset"
            ))
        })?;
    if found.withheld {
        return Err(AppError::Forbidden(
            "A base of this profile is not yours to read, and a profile is not counted \
             without its base."
                .to_string(),
        ));
    }

    let (data_graphs, partial) = data_graphs(&state, &dataset, &reader, uid)?;

    let meta = content::metadata(&state.store, &found.graph, &lang);
    let label_graphs = label_graphs(&found, &scope);
    let alignment = align.then(|| completeness::alignment_graphs(&state.store, &scope.term_graphs));
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT);
    let offset = q.offset.unwrap_or(0);

    // Counting reads every statement of the paths asked for: bounded like
    // the other expensive reads, and off the async workers.
    let _permit = state
        .expensive_semaphore
        .acquire()
        .await
        .map_err(|_| AppError::ServiceUnavailable("Server overloaded".to_string()))?;
    let worker = state.clone();
    let graph = found.graph.clone();
    let bases = found.bases.clone();
    let (class, path) = (q.class, q.path);
    let counts = tokio::task::spawn_blocking(move || {
        let store = &worker.store;
        let resolved = content::resolve(store, &graph, &bases);
        let view = View {
            store,
            label_graphs: &label_graphs,
            lang: &lang,
            alignment: alignment.as_deref(),
        };
        completeness::count(
            store,
            &resolved,
            &view,
            &completeness::Request {
                data_graphs: &data_graphs,
                class: class.as_deref().filter(|c| !c.is_empty()),
                path: path.as_deref().filter(|p| !p.is_empty()),
                limit,
                offset,
            },
        )
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
    .map_err(AppError::Internal)?;

    Ok(Json(CompletenessResponse {
        dataset: dataset_id,
        profile: found.graph,
        title: meta.title,
        profile_of: found.profile_of,
        partial,
        counts,
    }))
}

#[derive(Debug, Deserialize)]
pub struct InstanceQuery {
    pub instance: Option<String>,
    pub align: Option<String>,
    pub lang: Option<String>,
}

/// How one instance stands against one requirement profile.
#[derive(Debug, Serialize)]
pub struct InstanceProfile {
    pub profile: String,
    pub title: Option<String>,
    pub profile_of: Vec<String>,
    /// A base of the profile is not the caller's to read: it was not read
    /// against the instance.
    pub withheld: bool,
    /// The instance misses no required value of the profile. `null`: the
    /// profile is not about this instance, or is withheld.
    pub complete: Option<bool>,
    /// The classes of the profile the instance belongs to, each with its
    /// paths. Empty: the profile is not about this instance.
    pub classes: Vec<InstanceClass>,
}

#[derive(Debug, Serialize)]
pub struct InstanceResponse {
    pub dataset: String,
    pub instance: String,
    /// The dataset holds graphs the caller may not read: the instance was
    /// read in the graphs they may.
    pub partial: bool,
    pub profiles: Vec<InstanceProfile>,
}

/// GET /api/datasets/{dataset_id}/profiles/instance?instance=<iri>
///
/// How one instance stands against every requirement profile of the
/// dataset: per profile, the classes of it the instance belongs to and, per
/// path, whether the instance has it filled. The answer the completeness
/// counts give for that instance, read from its own statements: its cost
/// follows the instance and not the size of the dataset. Like the counts it
/// is no validation run and records nothing.
///
/// `instance` is an IRI, or `_:label` for a blank node as the completeness
/// list names one. An instance the readable graphs say nothing of belongs to
/// no class, so every profile answers with no classes. A profile whose base
/// the caller may not read is listed as `withheld`.
pub async fn instance_profiles(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Path(dataset_id): Path<String>,
    Query(q): Query<InstanceQuery>,
) -> Result<Json<InstanceResponse>, AppError> {
    let user = user.map(|Extension(u)| u);
    let lang = language(q.lang.as_deref());
    let align = alignment_asked(q.align.as_deref())?;
    let dataset = visible_dataset(&state, &dataset_id, user.as_ref())?;

    let named = q
        .instance
        .filter(|i| !i.trim().is_empty())
        .ok_or_else(|| AppError::BadRequest("`instance=<iri>` is required.".to_string()))?;
    let node: NamedOrBlankNode = match named.strip_prefix("_:") {
        Some(label) => BlankNode::new(label).map(NamedOrBlankNode::from).ok(),
        None => NamedNode::new(named.as_str())
            .map(NamedOrBlankNode::from)
            .ok(),
    }
    .ok_or_else(|| {
        AppError::BadRequest(
            "`instance` is not an absolute IRI, nor a blank node as `_:label`.".to_string(),
        )
    })?;

    let reader = read_scope(&state, user.as_ref())?;
    let uid = user.as_ref().map(|u| u.user_id.as_str());
    let scope = dataset_scope(&state, &dataset, &reader, uid);
    let found = listed(&state, &scope, &reads(&state, &reader), None);
    let (data_graphs, partial) = data_graphs(&state, &dataset, &reader, uid)?;
    let alignment = align.then(|| completeness::alignment_graphs(&state.store, &scope.term_graphs));

    // What is read per profile, settled before leaving the async worker.
    struct Asked {
        listed: Listed,
        title: Option<String>,
        label_graphs: Vec<String>,
    }
    let asked: Vec<Asked> = found
        .into_iter()
        .map(|l| Asked {
            title: content::metadata(&state.store, &l.graph, &lang).title,
            label_graphs: label_graphs(&l, &scope),
            listed: l,
        })
        .collect();

    let worker = state.clone();
    let profiles = tokio::task::spawn_blocking(move || {
        let store = &worker.store;
        asked
            .into_iter()
            .map(|a| {
                let classes = if a.listed.withheld {
                    Vec::new()
                } else {
                    let resolved = content::resolve(store, &a.listed.graph, &a.listed.bases);
                    let view = View {
                        store,
                        label_graphs: &a.label_graphs,
                        lang: &lang,
                        alignment: alignment.as_deref(),
                    };
                    completeness::for_instance(store, &resolved, &view, &data_graphs, &node)?
                };
                Ok(InstanceProfile {
                    complete: (!classes.is_empty()).then(|| classes.iter().all(|c| c.complete)),
                    profile: a.listed.graph,
                    title: a.title,
                    profile_of: a.listed.profile_of,
                    withheld: a.listed.withheld,
                    classes,
                })
            })
            .collect::<Result<Vec<InstanceProfile>, String>>()
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
    .map_err(AppError::Internal)?;

    Ok(Json(InstanceResponse {
        dataset: dataset_id,
        instance: named,
        partial,
        profiles,
    }))
}

// ── Shared ───────────────────────────────────────────────────────────────────

/// The data a profile is counted over: the dataset's graphs the caller may
/// read, less the stored validation reports and statement-provenance
/// annotations, as a validation run reads them, and the model version it
/// conforms to, for the class hierarchy. With them: whether the dataset
/// holds a graph the caller may not read.
fn data_graphs(
    state: &AppState,
    dataset: &Dataset,
    reader: &ReadScope,
    user_id: Option<&str>,
) -> Result<(Vec<String>, bool), AppError> {
    let entries = state
        .auth_db
        .list_dataset_graph_entries(&dataset.id)
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let mut graphs: Vec<String> = Vec::new();
    let mut partial = false;
    for e in entries {
        if e.graph_iri.starts_with("urn:system:reports:")
            || crate::provenance::is_any_statement_provenance_graph(&e.graph_iri)
        {
            continue;
        }
        if reader.may_read_graph(&e.graph_iri) {
            graphs.push(e.graph_iri);
        } else {
            partial = true;
        }
    }
    for g in crate::conformance::model_graphs_for_dataset(
        &state.store,
        &state.auth_db,
        &state.base_url,
        dataset,
        user_id,
    ) {
        if !graphs.contains(&g) {
            graphs.push(g);
        }
    }
    Ok((graphs, partial))
}

/// The dataset `id`, when the caller may see it. A dataset they may not see
/// answers as one that does not exist.
fn visible_dataset(
    state: &AppState,
    id: &str,
    user: Option<&AuthenticatedUser>,
) -> Result<Dataset, AppError> {
    let not_found = || AppError::NotFound("Dataset not found".to_string());
    let dataset = state
        .auth_db
        .get_dataset(id)
        .map_err(|e| AppError::Internal(e.to_string()))?
        .ok_or_else(not_found)?;
    let visible = state
        .auth_db
        .can_access_dataset(user.map(|u| u.user_id.as_str()), &dataset)
        .map_err(|e| AppError::Internal(e.to_string()))?;
    if visible {
        Ok(dataset)
    } else {
        Err(not_found())
    }
}

fn read_scope(state: &AppState, user: Option<&AuthenticatedUser>) -> Result<ReadScope, AppError> {
    ReadScope::for_caller(&state.auth_db, user).map_err(|e| AppError::Internal(e.to_string()))
}

/// The language labels are wanted in: `lang`, as a lower-case language tag.
/// English when none, or none that reads as a tag, is given.
fn language(lang: Option<&str>) -> String {
    let lang = lang.unwrap_or_default().trim().to_ascii_lowercase();
    let is_tag = !lang.is_empty()
        && lang.len() <= 35
        && lang.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if is_tag {
        lang
    } else {
        "en".to_string()
    }
}

/// Whether term alignment was asked for. `align=skos` is the one value.
fn alignment_asked(align: Option<&str>) -> Result<bool, AppError> {
    match align.map(str::trim) {
        None | Some("") => Ok(false),
        Some("skos") => Ok(true),
        Some(other) => Err(AppError::BadRequest(format!(
            "Unknown `align` value '{other}': the one supported is `skos`."
        ))),
    }
}

/// A yes-or-no parameter: absent or `false` is no, `true` is yes.
fn flag(value: Option<&str>, name: &str) -> Result<bool, AppError> {
    match value.map(str::trim) {
        None | Some("") | Some("false") => Ok(false),
        Some("true") => Ok(true),
        Some(other) => Err(AppError::BadRequest(format!(
            "Unknown `{name}` value '{other}': `true` or `false`."
        ))),
    }
}
