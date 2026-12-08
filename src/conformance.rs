//! A dataset's *conformance layer*: which of its graphs play which role, which
//! model version and shape graphs it declares conformance to
//! (`dct:conformsTo` in the DCAT catalogue), and — derived from that — which
//! graphs reasoning should read and which shapes validation should apply.
//!
//! This is the TBox/ABox separation made explicit and domain-neutral: an
//! instance dataset points at the model layer it conforms to, and the
//! reasoners and validators work on *that* layer instead of the whole store.
//! Nothing here knows about any particular domain profile.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::{Extension, Json};
use serde::Serialize;

use crate::auth::middleware::AuthenticatedUser;
use crate::auth::models::{Dataset, GraphKind};
use crate::server::AppState;

#[derive(Debug, Clone, Serialize)]
pub struct GraphLayer {
    pub graph_iri: String,
    pub role: Option<GraphKind>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelLayer {
    pub id: String,
    pub version: String,
    pub status: String,
    pub graph_iri: String,
    pub sub_graphs: Vec<String>,
    /// The model's latest published version, so a reader can see at once whether
    /// the dataset's declared version is current.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_published: Option<String>,
    /// Whether the dataset pins an explicit version (`conforms_to_version`), as
    /// opposed to floating with the latest published one.
    pub pinned: bool,
    /// A newer version of the model has been published than the one this dataset
    /// is pinned to: the data owner should run the update procedure (re-validate
    /// against the new version, correct or collect what it asks for, re-pin).
    pub update_available: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ShapeLayer {
    pub id: String,
    pub name: String,
    pub graph_iri: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConformanceLayer {
    pub dataset_id: String,
    pub dataset_role: Option<GraphKind>,
    pub graphs: Vec<GraphLayer>,
    /// The model version this dataset declares conformance to, resolved from
    /// `conforms_to_model` / `conforms_to_version` (the model's latest
    /// published version when no version is declared).
    pub conforms_to_model: Option<ModelLayer>,
    /// Declared but unresolvable (unknown model, unknown version, or no
    /// published version yet) — surfaced rather than silently dropped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unresolved_model: Option<String>,
    /// The shape graphs bound to the dataset (dataset-level and inherited
    /// per-graph bindings).
    pub shape_graphs: Vec<ShapeLayer>,
    /// What a reasoner should read for this dataset: its data-bearing graphs
    /// (instances, model, vocabulary, domain values, linksets, unclassified)
    /// plus the conformed model version's graphs. Shapes, entailment, system,
    /// catalog and provenance graphs are not premises.
    pub reasoning_sources: Vec<String>,
    /// Standard vocabularies added to `reasoning_sources` because the data
    /// uses their terms: the GeoSPARQL ontology and the Simple Features and
    /// GML geometry hierarchies when any layer graph uses a GeoSPARQL term
    /// (the RDFS Entailment Extension, [`crate::geo::premises`]).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub vocabulary_premises: Vec<String>,
    /// What validation should apply: the bound shape graphs' IRIs.
    pub validation_shapes: Vec<String>,
}

impl ConformanceLayer {
    /// The layer as served to a reader who may not read the `withheld` graphs
    /// ([`crate::auth::acl::withheld_private_graphs`]): it names none of them,
    /// as a graph of the dataset, a shape graph bound to it or a premise.
    /// The model version is the model registry's to show or hide.
    fn without(mut self, withheld: &std::collections::HashSet<String>) -> Self {
        self.graphs.retain(|g| !withheld.contains(&g.graph_iri));
        self.shape_graphs
            .retain(|s| !withheld.contains(&s.graph_iri));
        self.reasoning_sources.retain(|g| !withheld.contains(g));
        self.validation_shapes.retain(|g| !withheld.contains(g));
        self
    }
}

/// Graph roles that carry premises for reasoning. Unclassified graphs count:
/// most datasets never set a role.
fn is_reasoning_source(role: Option<GraphKind>) -> bool {
    matches!(
        role,
        None | Some(
            GraphKind::Instances
                | GraphKind::Model
                | GraphKind::Vocabulary
                | GraphKind::DomainValues
                | GraphKind::Linkset
        )
    )
}

/// Resolve the conformance layer of `ds`. Never fails: an unreadable registry
/// yields an empty layer, an unresolvable model is reported in
/// `unresolved_model`.
pub fn resolve(state: &AppState, ds: &Dataset) -> ConformanceLayer {
    let base = state.base_url.as_str();
    let entries = state
        .auth_db
        .list_dataset_graph_entries(&ds.id)
        .unwrap_or_default();
    let graphs: Vec<GraphLayer> = entries
        .iter()
        .map(|e| GraphLayer {
            graph_iri: e.graph_iri.clone(),
            role: e.graph_role,
        })
        .collect();
    let mut sources: Vec<String> = entries
        .iter()
        .filter(|e| is_reasoning_source(e.graph_role))
        .map(|e| e.graph_iri.clone())
        .collect();

    let mut model = None;
    let mut unresolved = None;
    if let Some(mid) = ds.conforms_to_model.as_deref().filter(|s| !s.is_empty()) {
        let record = crate::data_models::registry::get_data_model(&state.store, base, mid);
        let pinned_version = ds.conforms_to_version.clone().filter(|v| !v.is_empty());
        let latest_published = record.as_ref().and_then(|r| r.latest_published.clone());
        let version = pinned_version.clone().or_else(|| latest_published.clone());
        let resolved = version
            .as_deref()
            .and_then(|v| crate::data_models::registry::get_version(&state.store, base, mid, v));
        match resolved {
            Some(v) => {
                sources.push(v.graph_iri.clone());
                sources.extend(v.sub_graphs.iter().cloned());
                let status = serde_json::to_value(v.status)
                    .ok()
                    .and_then(|x| x.as_str().map(str::to_string))
                    .unwrap_or_default();
                let update_available = matches!(
                    (&pinned_version, &latest_published),
                    (Some(p), Some(l)) if p != l
                );
                model = Some(ModelLayer {
                    id: mid.to_string(),
                    version: v.version.clone(),
                    status,
                    graph_iri: v.graph_iri.clone(),
                    sub_graphs: v.sub_graphs.clone(),
                    latest_published,
                    pinned: pinned_version.is_some(),
                    update_available,
                });
            }
            None => {
                unresolved = Some(match version {
                    Some(v) => format!("{mid}@{v}"),
                    None => format!("{mid} (no published version)"),
                });
            }
        }
    }

    let studio = crate::shacl_studio::store::ShaclStudioStore::new(state.auth_db.pool());
    let shapes = crate::shacl_studio::bindings::effective_shape_graphs_for_dataset(
        &state.store,
        &state.auth_db,
        &studio,
        base,
        ds,
    );

    let vocabulary_premises = crate::geo::premises::rdfs_premises(&state.store, base, &sources);
    sources.extend(vocabulary_premises.iter().cloned());
    sources.sort();
    sources.dedup();
    ConformanceLayer {
        dataset_id: ds.id.clone(),
        dataset_role: ds.graph_role,
        graphs,
        conforms_to_model: model,
        unresolved_model: unresolved,
        shape_graphs: shapes
            .iter()
            .map(|s| ShapeLayer {
                id: s.id.clone(),
                name: s.name.clone(),
                graph_iri: s.graph_iri.clone(),
            })
            .collect(),
        validation_shapes: shapes.iter().map(|s| s.graph_iri.clone()).collect(),
        reasoning_sources: sources,
        vocabulary_premises,
    }
}

/// The graphs of the data-model version `ds` declares `dct:conformsTo`, as
/// far as `user_id` may read them.
///
/// SHACL reads the class hierarchy out of the data graph it is handed — "all
/// the `rdfs:subClassOf` declarations needed to walk the class hierarchy need
/// to exist in the data graph" (SHACL §2.1.3.2) — but model graphs live in the
/// model registry and never in `dataset_graphs`, so a validation run that is
/// given only a dataset's own graphs cannot resolve `sh:class` or
/// `sh:targetClass` against a model term.
///
/// Takes the three handles it actually needs rather than `&AppState`, so the
/// SHACL Studio scheduler — which has no `AppState` — can call it too. Both
/// validation entry points go through this, so their scopes cannot drift.
pub fn model_graphs_for_dataset(
    store: &crate::store::TripleStore,
    auth_db: &crate::auth::db::AuthDb,
    base_url: &str,
    ds: &Dataset,
    user_id: Option<&str>,
) -> Vec<String> {
    let base = base_url.trim_end_matches('/');
    let Some(mid) = ds.conforms_to_model.as_deref().filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    let record = crate::data_models::registry::get_data_model(store, base, mid);
    let Some(version) = ds
        .conforms_to_version
        .clone()
        .filter(|v| !v.is_empty())
        .or_else(|| record.as_ref().and_then(|r| r.latest_published.clone()))
    else {
        return Vec::new();
    };
    let Some(v) = crate::data_models::registry::get_version(store, base, mid, &version) else {
        return Vec::new();
    };
    let readable = record
        .as_ref()
        .map(|m| {
            auth_db
                .can_access_ontology(
                    user_id,
                    m.is_public,
                    m.owner_type.as_deref(),
                    m.owner_id.as_deref(),
                )
                .unwrap_or(false)
        })
        .unwrap_or(false);
    if !readable {
        return Vec::new();
    }
    std::iter::once(v.graph_iri).chain(v.sub_graphs).collect()
}

/// Whether `iri` is a graph of a data-model version the user may read: the
/// version graph `{base}/data-model/{id}/version/{ver}` or one of its
/// sub-graphs. Model graphs live in the model registry, not in a dataset, so
/// the dataset-graph read set never contains them; this is the registry's own
/// visibility rule (public, or owned by the caller / their organisation).
pub fn model_graph_readable(state: &AppState, user_id: Option<&str>, iri: &str) -> bool {
    model_graph_readable_in(&state.store, &state.auth_db, &state.base_url, user_id, iri)
}

/// [`model_graph_readable`], for a caller that holds no `AppState`: a
/// datasource run.
pub fn model_graph_readable_in(
    store: &crate::store::TripleStore,
    auth_db: &crate::auth::db::AuthDb,
    base_url: &str,
    user_id: Option<&str>,
    iri: &str,
) -> bool {
    let base = base_url.trim_end_matches('/');
    let Some(rest) = iri.strip_prefix(&format!("{base}/data-model/")) else {
        return false;
    };
    let Some(model_id) = rest.split('/').next().filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(model) = crate::data_models::registry::get_data_model(store, base, model_id) else {
        return false;
    };
    auth_db
        .can_access_ontology(
            user_id,
            model.is_public,
            model.owner_type.as_deref(),
            model.owner_id.as_deref(),
        )
        .unwrap_or(false)
}

/// GET /api/datasets/:dataset_id/conformance
///
/// The layer names the dataset's graphs and the shape graphs bound to it. A
/// graph some dataset holds as private is named only to who may read it, by
/// the rule a `/sparql` query is scoped to (admins read every graph): the
/// dataset's own private graphs to its writers and graph-ACL readers, and
/// another dataset's private graph bound here as shapes to that one's.
pub async fn get_dataset_conformance(
    State(state): State<AppState>,
    user: Option<Extension<AuthenticatedUser>>,
    Path(dataset_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let ds = state
        .auth_db
        .get_dataset(&dataset_id)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Dataset not found".to_string()))?;
    let uid = user.as_ref().map(|Extension(u)| u.user_id.as_str());
    let visible = state
        .auth_db
        .can_access_dataset(uid, &ds)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !visible {
        // Same answer as for a dataset that does not exist: no existence leak.
        return Err((StatusCode::NOT_FOUND, "Dataset not found".to_string()));
    }
    let withheld = crate::auth::acl::withheld_private_graphs(&state.auth_db, user.as_deref())
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(resolve(&state, &ds).without(&withheld)))
}
