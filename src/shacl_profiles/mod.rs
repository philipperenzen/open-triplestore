//! Requirement profiles through the API.
//!
//! [`crate::shacl::profiles`] decides whether a shapes graph is a
//! requirement profile, and of what, and validates it with its base. This
//! module shows profiles to a client:
//!
//! * `GET /api/shacl/profiles` lists the profiles of a dataset or of a model
//!   version, each read against its base ([`content`]), with what does not
//!   line up as findings;
//! * `GET /api/datasets/{id}/profiles/completeness` counts how complete a
//!   dataset is for one profile ([`completeness`]);
//! * `GET /api/datasets/{id}/profiles/instance` says how one instance
//!   stands against every profile of the dataset;
//! * graph listings name the base of a profile graph (`profile_of`).
//!
//! All of it is a read, by the rule every other read follows: a caller sees
//! the graphs they may read, and a graph they may not read is not named. A
//! profile whose base they may not read is listed as withheld, with nothing
//! of the base.

pub mod align;
pub mod completeness;
pub mod content;
pub mod handlers;

use std::collections::HashMap;

use crate::auth::middleware::AuthenticatedUser;
use crate::auth::models::{Dataset, GraphKind};
use crate::data_models::models::{DataModelVersion, SubGraphProfile};
use crate::server::AppState;
use crate::shacl::profiles;
use crate::shacl_studio::read_scope::ReadScope;

/// Where a profile was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    /// A shapes graph of the dataset: configured, bound, or held with role
    /// `shapes`.
    Dataset,
    /// A graph of a model version: the one asked for, or the one the dataset
    /// conforms to.
    Model,
}

impl Source {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Source::Dataset => "dataset",
            Source::Model => "model",
        }
    }
}

/// The graphs a caller may read in one scope: a dataset, or a model version.
pub(crate) struct InScope {
    /// The graphs a profile is looked for among.
    pub candidates: Vec<(String, Source)>,
    /// Every graph at hand: where a base that is named by its ontology IRI,
    /// or only restated, is found.
    pub graphs: Vec<String>,
    /// The model graphs in scope: where the label of a term is looked for,
    /// and the links term alignment follows.
    pub term_graphs: Vec<String>,
}

/// A profile in scope.
pub(crate) struct Listed {
    pub graph: String,
    pub source: Source,
    /// The graphs it names or restates as its base.
    pub profile_of: Vec<String>,
    /// Every graph of its base, followed through the bases of a base: what
    /// it is read against. Empty when withheld.
    pub bases: Vec<String>,
    /// A base of it may not be read by the caller.
    pub withheld: bool,
}

/// The shapes graphs of `dataset` the caller may read, and the graphs of the
/// model version it conforms to.
pub(crate) fn dataset_scope(
    state: &AppState,
    dataset: &Dataset,
    reader: &ReadScope,
    user_id: Option<&str>,
) -> InScope {
    // A graph some dataset holds as private shapes nothing for a caller who
    // may not read it, whatever names it here: the same rule validation
    // follows.
    let sources: Vec<String> = crate::server::routes::resolve_shapes_graphs(
        crate::server::routes::dataset_shapes_sources(state, dataset),
    )
    .into_iter()
    .filter(|g| !reader.withholds(g))
    .collect();
    let model_graphs = crate::conformance::model_graphs_for_dataset(
        &state.store,
        &state.auth_db,
        &state.base_url,
        dataset,
        user_id,
    );

    let mut candidates: Vec<(String, Source)> = sources
        .iter()
        .map(|g| (g.clone(), Source::Dataset))
        .collect();
    let mut graphs = sources;
    for g in &model_graphs {
        if !graphs.contains(g) {
            graphs.push(g.clone());
            candidates.push((g.clone(), Source::Model));
        }
    }

    // The dataset's own model graphs join the version's for labels and
    // alignment links.
    let mut term_graphs = model_graphs;
    for entry in state
        .auth_db
        .list_dataset_graph_entries(&dataset.id)
        .unwrap_or_default()
    {
        let is_model = matches!(
            entry.graph_role,
            Some(GraphKind::Model | GraphKind::Vocabulary | GraphKind::Linkset)
        );
        if is_model
            && reader.may_read_graph(&entry.graph_iri)
            && !term_graphs.contains(&entry.graph_iri)
        {
            term_graphs.push(entry.graph_iri);
        }
    }
    InScope {
        candidates,
        graphs,
        term_graphs,
    }
}

/// The graphs of one model version.
pub(crate) fn version_scope(version: &DataModelVersion) -> InScope {
    let mut graphs = vec![version.graph_iri.clone()];
    for g in &version.sub_graphs {
        if !graphs.contains(g) {
            graphs.push(g.clone());
        }
    }
    InScope {
        candidates: graphs.iter().map(|g| (g.clone(), Source::Model)).collect(),
        term_graphs: graphs.clone(),
        graphs,
    }
}

/// The profiles among the candidates of `scope` (among `only`, when given),
/// in candidate order.
pub(crate) fn listed(
    state: &AppState,
    scope: &InScope,
    may_read: &dyn Fn(&str) -> bool,
    only: Option<&[String]>,
) -> Vec<Listed> {
    let store = &state.store;
    let among = profiles::Scope {
        graphs: &scope.graphs,
        may_read: Some(may_read),
    };
    let mut out = Vec::new();
    for (graph, source) in &scope.candidates {
        if only.is_some_and(|o| !o.contains(graph)) {
            continue;
        }
        if !could_be_profile(state, graph) {
            continue;
        }
        let direct = profiles::profile_bases(store, graph, &among);
        if !direct.is_profile() {
            continue;
        }
        let unit = profiles::units(store, std::slice::from_ref(graph), &among)
            .into_iter()
            .next();
        let (bases, withheld) = match unit {
            Some(u) => (u.graphs.into_iter().skip(1).collect(), u.withheld),
            None => (direct.graphs.clone(), direct.withheld),
        };
        out.push(Listed {
            graph: graph.clone(),
            source: *source,
            profile_of: direct.graphs,
            bases,
            withheld,
        });
    }
    out
}

/// Whether `graph` could be a profile at all, by a few index probes. A graph
/// that holds no shapes is none, whatever it imports, and that is asked
/// first: it is the cheapest way out for a graph of instances or of terms.
fn could_be_profile(state: &AppState, graph: &str) -> bool {
    profiles::holds_shapes(&state.store, graph) && profiles::may_be_profile(&state.store, graph)
}

/// What [`listed`] may read outside the graphs at hand, for `reader`.
pub(crate) fn reads<'a>(state: &'a AppState, reader: &'a ReadScope) -> impl Fn(&str) -> bool + 'a {
    move |g: &str| reader.may_read_shapes_graph(state, g)
}

/// For a graph listing of `dataset`: the base graphs of each of
/// `shapes_graphs` that is a profile. Empty, and at the cost of a few index
/// probes, for a dataset without one. A listing never fails over this: what
/// cannot be settled is left out.
pub(crate) fn dataset_profile_of(
    state: &AppState,
    dataset: &Dataset,
    user: Option<&AuthenticatedUser>,
    shapes_graphs: &[String],
) -> HashMap<String, Vec<String>> {
    let mut out = HashMap::new();
    if !shapes_graphs.iter().any(|g| could_be_profile(state, g)) {
        return out;
    }
    let reader = match ReadScope::for_caller(&state.auth_db, user) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(
                "dataset {}: the caller's read scope could not be settled: {e}",
                dataset.id
            );
            return out;
        }
    };
    let scope = dataset_scope(state, dataset, &reader, user.map(|u| u.user_id.as_str()));
    for l in listed(state, &scope, &reads(state, &reader), Some(shapes_graphs)) {
        out.insert(l.graph, l.profile_of);
    }
    out
}

/// For a model version: its graphs that are profiles, each with its base.
/// Empty for a version without one.
pub(crate) fn version_profile_of(
    state: &AppState,
    user: Option<&AuthenticatedUser>,
    version: &DataModelVersion,
) -> Vec<SubGraphProfile> {
    let scope = version_scope(version);
    if !scope.graphs.iter().any(|g| could_be_profile(state, g)) {
        return Vec::new();
    }
    // A base outside the version is named only when the caller may read it;
    // their read scope is settled when a profile names one, and not before.
    let reader: std::cell::OnceCell<Option<ReadScope>> = std::cell::OnceCell::new();
    let may_read = |g: &str| -> bool {
        reader
            .get_or_init(|| {
                ReadScope::for_caller(&state.auth_db, user)
                    .map_err(|e| {
                        tracing::warn!(
                            "model {}: the caller's read scope could not be settled: {e}",
                            version.data_model_id
                        )
                    })
                    .ok()
            })
            .as_ref()
            .is_some_and(|r| r.may_read_shapes_graph(state, g))
    };
    listed(state, &scope, &may_read, None)
        .into_iter()
        .map(|l| SubGraphProfile {
            graph_iri: l.graph,
            profile_of: l.profile_of,
        })
        .collect()
}
