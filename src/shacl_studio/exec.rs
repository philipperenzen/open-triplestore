//! Execute a pipeline against the live store and persist a `PipelineRun`.
//! Shared by the manual-run handler and the scheduler so both produce
//! identical, recorded runs.

use oxigraph::io::RdfFormat;
use oxigraph::model::{GraphName, NamedNode, Quad};

use crate::auth::db::AuthDb;
use crate::auth::models::GraphKind;
use crate::store::TripleStore;

use super::bindings;
use super::models::{PipelineRun, ResultsTarget, TargetKind, ValidationPipeline, WriteTarget};
use super::store::ShaclStudioStore;

/// Resolve a pipeline's data scope to a concrete list of graph IRIs. Additive
/// over the legacy `graph_iris`/`dataset_ids` fields:
/// * explicit `graph_iris` (legacy) — as-is;
/// * each legacy `dataset_ids` dataset's graphs — only when no explicit graphs
///   are set, preserving the historical "empty graph_iris = all dataset graphs";
/// * each `targets` entry — a Dataset's graphs, a Graph IRI directly, or a
///   ShapeGraph's data graph (meta-validation validates the shapes *as data*).
pub fn resolve_data_graphs(
    auth_db: &AuthDb,
    studio: &ShaclStudioStore,
    pipeline: &ValidationPipeline,
) -> Vec<String> {
    let mut graphs: Vec<String> = pipeline.graph_iris.clone();
    // A dataset's graphs, without its statement-provenance graph: the
    // annotations are not data to validate, and the extra graph would turn a
    // single-graph dataset's in-place inference into a multi-graph one.
    let dataset_graphs = |id: &str| {
        auth_db
            .list_dataset_graphs(id)
            .unwrap_or_default()
            .into_iter()
            .filter(|g| !crate::provenance::is_any_statement_provenance_graph(g))
    };

    if pipeline.graph_iris.is_empty() {
        for ds in &pipeline.dataset_ids {
            graphs.extend(dataset_graphs(ds));
        }
    }

    for t in &pipeline.targets {
        match t.kind {
            TargetKind::Dataset => graphs.extend(dataset_graphs(&t.id)),
            TargetKind::Graph => graphs.push(t.id.clone()),
            TargetKind::ShapeGraph => {
                if let Ok(Some(set)) = studio.get_shape_graph(&t.id) {
                    graphs.push(set.graph_iri);
                }
            }
        }
    }

    graphs.sort();
    graphs.dedup();
    graphs
}

/// The graphs a pipeline run READS: [`resolve_data_graphs`] without the
/// persisted-report graphs, plus the model version each dataset in scope
/// declares `dct:conformsTo` — so a Studio run resolves `sh:class` and
/// `sh:targetClass` against the model exactly as `POST …/validate` does.
///
/// Deliberately separate from [`resolve_data_graphs`], which is the pipeline's
/// WRITE surface: it authorises the targets, gates inference, and decides where
/// derived graphs are attached. Widening that one would do more than change
/// what a run reads — `shacl::infer` materialises into a named graph only when
/// it is handed exactly one data graph, so an extra model graph would silently
/// relocate a single-graph pipeline's in-place inference into the store's
/// default graph, which the run cannot even read back.
///
/// The principal is the pipeline's owner: the scheduler runs with no actor, so
/// `created_by` is the only one available, and it is what the write
/// authorisation already assumes.
pub fn resolve_read_graphs(
    store: &TripleStore,
    auth_db: &AuthDb,
    studio: &ShaclStudioStore,
    base_url: &str,
    pipeline: &ValidationPipeline,
) -> Vec<String> {
    let mut graphs: Vec<String> = resolve_data_graphs(auth_db, studio, pipeline)
        .into_iter()
        .filter(|g| !g.starts_with("urn:system:reports:"))
        .collect();

    let mut dataset_ids: Vec<&str> = pipeline.dataset_ids.iter().map(String::as_str).collect();
    dataset_ids.extend(
        pipeline
            .targets
            .iter()
            .filter(|t| t.kind == TargetKind::Dataset)
            .map(|t| t.id.as_str()),
    );
    for id in dataset_ids {
        if let Ok(Some(ds)) = auth_db.get_dataset(id) {
            graphs.extend(crate::conformance::model_graphs_for_dataset(
                store,
                auth_db,
                base_url,
                &ds,
                pipeline.created_by.as_deref(),
            ));
        }
    }

    graphs.sort();
    graphs.dedup();
    graphs
}

/// Resolve a pipeline's shapes to backing graph IRIs. Additive:
/// * each composed `shape_graph_ids` set — its data graph;
/// * for every dataset in scope (legacy `dataset_ids` + Dataset `targets`), the
///   *effective* shape graphs bound to it in the validation layer — including
///   shapes inherited from the dataset's graphs (dynamic inheritance);
/// * for every Graph target, the shapes bound directly to that graph;
/// * for any ShapeGraph target, the built-in SHACL-SHACL meta-shapes (the set's
///   own data graph is added as *data* by `resolve_data_graphs`, so the pair
///   performs SHACL-of-SHACL meta-validation).
pub fn resolve_shape_graphs(
    store: &TripleStore,
    auth_db: &AuthDb,
    studio: &ShaclStudioStore,
    base_url: &str,
    pipeline: &ValidationPipeline,
) -> Vec<String> {
    let mut graphs: Vec<String> = pipeline
        .shape_graph_ids
        .iter()
        .filter_map(|id| {
            studio
                .get_shape_graph(id)
                .ok()
                .flatten()
                .map(|s| s.graph_iri)
        })
        .collect();

    // Datasets in scope → their effective (bound + inherited) shape graphs.
    let mut dataset_ids: Vec<&str> = pipeline.dataset_ids.iter().map(String::as_str).collect();
    for t in &pipeline.targets {
        if t.kind == TargetKind::Dataset {
            dataset_ids.push(&t.id);
        }
    }
    for ds_id in dataset_ids {
        if let Ok(Some(ds)) = auth_db.get_dataset(ds_id) {
            for set in
                bindings::effective_shape_graphs_for_dataset(store, auth_db, studio, base_url, &ds)
            {
                graphs.push(set.graph_iri);
            }
        }
    }

    // Graph targets → shapes bound directly to those graphs.
    for t in &pipeline.targets {
        if t.kind == TargetKind::Graph {
            graphs.extend(bindings::bindings_for_target(store, &t.id));
        }
    }

    // ShapeGraph targets → the built-in SHACL-SHACL meta-shapes (meta-validation).
    if pipeline
        .targets
        .iter()
        .any(|t| t.kind == TargetKind::ShapeGraph)
    {
        graphs.push(super::seed::SHACL_SHACL_GRAPH.to_string());
    }

    graphs.sort();
    graphs.dedup();
    graphs
}

/// Does the pipeline's owning principal (`created_by`) currently have write access to `graph`?
///
/// Every derived write and in-place inference is gated on this so a pipeline can never write (or
/// materialise inference into) a graph its owner couldn't write directly. It is re-evaluated on
/// each run — manual **and** scheduled — so the scheduler runs with the creator's authority rather
/// than ambient authority, and a later loss of grants takes effect immediately. Admins (the
/// pipeline owner being an admin) bypass, mirroring `acl::check_graph_permission`.
fn owner_can_write(auth_db: &AuthDb, created_by: &Option<String>, graph: &str) -> bool {
    let Some(uid) = created_by.as_deref() else {
        return false;
    };
    match auth_db.get_user_by_id(uid) {
        Ok(Some(u)) if u.is_admin() => true,
        Ok(Some(u)) => auth_db
            .check_graph_permission(uid, u.role.as_str(), graph, "write")
            .unwrap_or(false),
        _ => false,
    }
}

/// The model registry's guard on a pipeline's write into `graphs` (see
/// `crate::data_models::write_guard`): `false` when any of them holds a
/// registered model version whose licence allows no altered copies (IMBOR, a
/// no-derivatives LOV install or seed-bundle model), for every owner, admins
/// included. Otherwise the licence records of the attributed versions among
/// them stop calling their content unchanged before the write runs, and
/// `true` (`false` when that fails: nothing is written then).
fn registry_permits_write(
    store: &TripleStore,
    base_url: &str,
    pipeline_id: &str,
    graphs: &[String],
) -> bool {
    let mut versions = Vec::new();
    for g in graphs {
        match crate::data_models::write_guard::check(store, base_url, g) {
            Ok(Some(v)) => versions.push(v),
            Ok(None) => {}
            Err(refusal) => {
                tracing::warn!("shacl pipeline {pipeline_id}: {refusal}");
                return false;
            }
        }
    }
    match crate::data_models::write_guard::mark(store, &versions) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(
                "shacl pipeline {pipeline_id}: the licence records of the graphs it would write \
                 could not be marked ({e}); nothing is written"
            );
            false
        }
    }
}

/// Whether this run may materialise SHACL-AF inference in place into
/// `data_graphs`: the pipeline asks for it, its owner may write every one of
/// them, and the registry's guard allows (and has marked) them.
fn in_place_inference_allowed(
    main_store: &TripleStore,
    auth_db: &AuthDb,
    base_url: &str,
    pipeline: &ValidationPipeline,
    data_graphs: &[String],
) -> bool {
    if !pipeline.run_inference {
        return false;
    }
    if !data_graphs
        .iter()
        .all(|g| owner_can_write(auth_db, &pipeline.created_by, g))
    {
        tracing::warn!(
            "shacl pipeline {}: inference disabled this run — owner lacks write on all data graphs",
            pipeline.id
        );
        return false;
    }
    if !registry_permits_write(main_store, base_url, &pipeline.id, data_graphs) {
        tracing::warn!(
            "shacl pipeline {}: inference disabled this run — a data graph holds a model version \
             whose licence allows no altered copies",
            pipeline.id
        );
        return false;
    }
    true
}

/// Run the pipeline now against `main_store`, store the run + report, and update
/// the pipeline's last-run bookkeeping. `triggered_by` is "manual" | "schedule".
///
/// The caller first checks that the principal may read the pipeline's scope
/// ([`super::read_scope::pipeline_unreadable`]): the caller of a manual run,
/// the creator of a scheduled one. The report carries the data it validated.
pub fn execute_pipeline(
    main_store: &TripleStore,
    auth_db: &AuthDb,
    studio: &ShaclStudioStore,
    base_url: &str,
    pipeline: &ValidationPipeline,
    triggered_by: &str,
    actor: Option<&str>,
) -> anyhow::Result<PipelineRun> {
    let started = std::time::Instant::now();
    let data_graphs = resolve_data_graphs(auth_db, studio, pipeline);
    let shape_graphs = resolve_shape_graphs(main_store, auth_db, studio, base_url, pipeline);

    // In-place SHACL-AF inference mutates the data graphs themselves; only allow it when the
    // pipeline's owner may write every data graph in scope, otherwise validate read-only. This
    // stops a pipeline (manual or scheduled) from materialising triples into graphs its owner
    // cannot write — the cross-tenant in-place-tamper path — or into a registered model
    // version whose licence allows no altered copies.
    let infer_ok =
        in_place_inference_allowed(main_store, auth_db, base_url, pipeline, &data_graphs);

    let read_graphs = resolve_read_graphs(main_store, auth_db, studio, base_url, pipeline);
    let _path = crate::store::telemetry::ValidationPathGuard::set("pipeline");
    let (outcome, inferred_quads) = super::run::run_validation_capturing(
        main_store,
        &shape_graphs,
        &read_graphs,
        &data_graphs,
        pipeline.severity_threshold,
        infer_ok,
    )
    .map_err(|e| anyhow::anyhow!(e))?;

    let duration_ms = started.elapsed().as_millis() as i64;
    let report_json = serde_json::to_string(&outcome.report).unwrap_or_else(|_| "{}".to_string());

    let run = studio.insert_pipeline_run(
        &pipeline.id,
        triggered_by,
        actor,
        outcome.passes,
        outcome.report.results_count as i64,
        outcome.violation_count,
        outcome.warning_count,
        outcome.info_count,
        duration_ms,
        outcome.report.nothing_checked(),
        &report_json,
        pipeline.retention,
    )?;
    studio.touch_pipeline_run(&pipeline.id, &run.ran_at, outcome.passes)?;

    // Route any derived data (inferred triples + the report-as-RDF) to the
    // pipeline's configured destinations. Best-effort: the run is already
    // recorded, so a persistence hiccup here must not fail the whole run.
    persist_derived(
        main_store,
        auth_db,
        base_url,
        pipeline,
        &data_graphs,
        &inferred_quads,
        &outcome.report,
        &run.id,
    );

    Ok(PipelineRun {
        report: Some(outcome.report),
        ..run
    })
}

/// A write-triggered run over only the focus nodes a write touched, merged
/// into the pipeline's last full report: every result of `previous` about a
/// node in `focus` is replaced by what validating that node now says; every
/// other result stands (delta note §8.3: only the focus nodes touched since
/// the last run need re-checking). Recorded like any run, as
/// `triggered_by = "write"`. No inference: a pipeline that infers runs in
/// full.
pub fn execute_pipeline_incremental(
    main_store: &TripleStore,
    auth_db: &AuthDb,
    studio: &ShaclStudioStore,
    base_url: &str,
    pipeline: &ValidationPipeline,
    previous: &crate::shacl::report::ValidationReport,
    focus: &std::collections::HashSet<oxigraph::model::Term>,
) -> anyhow::Result<PipelineRun> {
    let started = std::time::Instant::now();
    let data_graphs = resolve_data_graphs(auth_db, studio, pipeline);
    let shape_graphs = resolve_shape_graphs(main_store, auth_db, studio, base_url, pipeline);
    let read_graphs = resolve_read_graphs(main_store, auth_db, studio, base_url, pipeline);
    let _path = crate::store::telemetry::ValidationPathGuard::set("pipeline");
    let touched: std::collections::HashSet<String> = focus
        .iter()
        .map(crate::shacl::constraints::display_term)
        .collect();
    let mut results: Vec<crate::shacl::report::ValidationResult> = previous
        .results
        .iter()
        .filter(|r| !touched.contains(&r.focus_node))
        .cloned()
        .collect();
    // By the units a full run validates (a requirement profile together with
    // its base), so what a touched node is re-checked against is what it was
    // checked against. The merged report carries no unit summaries: they
    // would count the touched nodes only.
    let units = crate::shacl::profiles::units_among(main_store, &shape_graphs);
    let report =
        crate::shacl::profiles::validate_units(main_store, &units, &read_graphs, Some(focus))
            .map_err(|e| anyhow::anyhow!(e))?;
    results.extend(report.results);
    let outcome = super::run::summarise(results, pipeline.severity_threshold);
    let duration_ms = started.elapsed().as_millis() as i64;
    let report_json = serde_json::to_string(&outcome.report).unwrap_or_else(|_| "{}".to_string());
    let run = studio.insert_pipeline_run(
        &pipeline.id,
        "write",
        None,
        outcome.passes,
        outcome.report.results_count as i64,
        outcome.violation_count,
        outcome.warning_count,
        outcome.info_count,
        duration_ms,
        outcome.report.nothing_checked(),
        &report_json,
        pipeline.retention,
    )?;
    studio.touch_pipeline_run(&pipeline.id, &run.ran_at, outcome.passes)?;
    persist_derived(
        main_store,
        auth_db,
        base_url,
        pipeline,
        &data_graphs,
        &[],
        &outcome.report,
        &run.id,
    );
    Ok(PipelineRun {
        report: Some(outcome.report),
        ..run
    })
}

/// Persist a run's derived outputs according to the pipeline's write-target
/// options. Inferred triples (already materialised in place by the engine) are
/// additionally copied to a dedicated graph and/or captured in a new version;
/// the validation report is serialised to standard `sh:ValidationReport` RDF and
/// written to its configured destination. All steps are best-effort.
#[allow(clippy::too_many_arguments)] // cohesive persist inputs; a struct adds churn
fn persist_derived(
    store: &TripleStore,
    auth_db: &AuthDb,
    base_url: &str,
    pipeline: &ValidationPipeline,
    data_graphs: &[String],
    inferred: &[Quad],
    report: &crate::shacl::report::ValidationReport,
    run_id: &str,
) {
    // 1. Inferred triples → dedicated graph (in-place is already done by infer).
    //    A caller-supplied (explicit) target graph must be writable by the pipeline owner; the
    //    auto-namespaced default `urn:system:inferred:{id}` is server-owned and pipeline-scoped.
    if pipeline.run_inference
        && !inferred.is_empty()
        && pipeline.inferred_target == WriteTarget::NewGraph
    {
        let explicit = pipeline
            .inferred_target_graph
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let target = pipeline
            .inferred_target_graph
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("urn:system:inferred:{}", pipeline.id));
        if !explicit || owner_can_write(auth_db, &pipeline.created_by, &target) {
            if registry_permits_write(store, base_url, &pipeline.id, std::slice::from_ref(&target))
            {
                match place_derived_graph(
                    store,
                    auth_db,
                    data_graphs,
                    &target,
                    !explicit,
                    Some(GraphKind::Entailment),
                ) {
                    Ok(()) => write_quads_to_graph(store, inferred, &target),
                    Err(e) => tracing::warn!(
                        "shacl pipeline {}: skipped inferred write to <{}>: who may read it \
                         could not be settled: {e}",
                        pipeline.id,
                        target
                    ),
                }
            }
        } else {
            tracing::warn!(
                "shacl pipeline {}: skipped inferred write to <{}> (owner lacks write access)",
                pipeline.id,
                target
            );
        }
    }

    // 2. Validation report → RDF, written to its destination. Same rule: an explicit results
    //    graph must be writable by the owner; the default per-pipeline report graph is exempt.
    if pipeline.results_target.is_enabled() {
        let explicit = matches!(pipeline.results_target, ResultsTarget::NewGraph)
            && pipeline
                .results_target_graph
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
        let target = match pipeline.results_target {
            ResultsTarget::NewGraph => pipeline
                .results_target_graph
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("urn:system:reports:{}", pipeline.id)),
            // in_place / new_version both accumulate into the per-pipeline report graph
            _ => format!("urn:system:reports:{}", pipeline.id),
        };
        if explicit && !owner_can_write(auth_db, &pipeline.created_by, &target) {
            tracing::warn!(
                "shacl pipeline {}: skipped report write to <{}> (owner lacks write access)",
                pipeline.id,
                target
            );
        } else if registry_permits_write(
            store,
            base_url,
            &pipeline.id,
            std::slice::from_ref(&target),
        ) {
            let attach_as = matches!(
                pipeline.results_target,
                ResultsTarget::InPlace | ResultsTarget::NewGraph
            )
            .then_some(GraphKind::System);
            match place_derived_graph(store, auth_db, data_graphs, &target, !explicit, attach_as) {
                Ok(()) => {
                    let report_iri = format!("{target}#run-{run_id}");
                    let ttl = super::report_rdf::report_to_turtle(report, &report_iri);
                    // POST (append) so successive runs accumulate rather than overwrite.
                    let _ = store.graph_store_post(Some(&target), &ttl, RdfFormat::Turtle);
                }
                Err(e) => tracing::warn!(
                    "shacl pipeline {}: skipped report write to <{}>: who may read it could \
                     not be settled: {e}",
                    pipeline.id,
                    target
                ),
            }
        }
    }

    // 3. New version — snapshot the affected datasets when either target asks.
    if pipeline.inferred_target == WriteTarget::NewVersion
        || pipeline.results_target == ResultsTarget::NewVersion
    {
        snapshot_affected_versions(store, auth_db, base_url, pipeline, data_graphs);
    }
}

/// Re-home `quads` into `target` (they still carry their source graph name) and
/// bulk-insert them.
fn write_quads_to_graph(store: &TripleStore, quads: &[Quad], target: &str) {
    let Ok(nn) = NamedNode::new(target) else {
        return;
    };
    let gn = GraphName::NamedNode(nn);
    let rehomed: Vec<Quad> = quads
        .iter()
        .map(|q| {
            Quad::new(
                q.subject.clone(),
                q.predicate.clone(),
                q.object.clone(),
                gn.clone(),
            )
        })
        .collect();
    let _ = store.bulk_insert_quads(rehomed, &[target.to_string()]);
}

/// The dataset a run's derived graph (its report, its inferred triples) may be
/// read through, and whether it must be private there. A derived graph
/// carries data from every graph the run validated, so its home is a dataset
/// that holds every one of them — its readers could read them all — and it is
/// private there when any of them is. `None` when no dataset holds them all
/// (the scope spans datasets, or takes in a graph of none): the graph then
/// stays with admins and the run endpoints, which check their caller.
fn derived_graph_home(
    auth_db: &AuthDb,
    data_graphs: &[String],
) -> anyhow::Result<Option<(String, bool)>> {
    let Some(first) = data_graphs.first() else {
        return Ok(None);
    };
    for ds in auth_db.datasets_with_graph(first)? {
        let private: std::collections::HashMap<String, bool> = auth_db
            .list_dataset_graph_entries(&ds)?
            .into_iter()
            .map(|e| (e.graph_iri, e.private))
            .collect();
        let held: Option<Vec<bool>> = data_graphs
            .iter()
            .map(|g| private.get(g).copied())
            .collect();
        if let Some(held) = held {
            return Ok(Some((ds, held.contains(&true))));
        }
    }
    Ok(None)
}

/// Settle who may read `target` before a run writes derived data into it
/// ([`derived_graph_home`]); on `Err` nothing is written.
///
/// A graph the pipeline owns (`owned`: `urn:system:reports:{id}`,
/// `urn:system:inferred:{id}`) accumulates every run, so each run: detaches it
/// from any dataset other than this run's home, makes it private at home when
/// this run's data requires it (never public again), and attaches it
/// (`attach_as`) only while it is still empty, since earlier runs may have
/// covered other data. A caller-supplied graph is the pipeline owner's own:
/// its registrations are left alone, and it is attached to the home only when
/// not already there and nothing in the scope is private.
fn place_derived_graph(
    store: &TripleStore,
    auth_db: &AuthDb,
    data_graphs: &[String],
    target: &str,
    owned: bool,
    attach_as: Option<GraphKind>,
) -> anyhow::Result<()> {
    let home = derived_graph_home(auth_db, data_graphs)?;
    let home_id = home.as_ref().map(|(id, _)| id.as_str());
    let mut at_home = false;
    for ds in auth_db.datasets_with_graph(target)? {
        if Some(ds.as_str()) == home_id {
            at_home = true;
        } else if owned {
            auth_db.remove_dataset_graph(&ds, target)?;
        }
    }
    let Some((ds, private)) = home else {
        return Ok(());
    };
    if at_home {
        if owned && private {
            auth_db.set_dataset_graph_private(&ds, target, true)?;
        }
        return Ok(());
    }
    let Some(role) = attach_as else {
        return Ok(());
    };
    let attachable = if owned {
        graph_is_empty(store, target)?
    } else {
        !private
    };
    if !attachable {
        return Ok(());
    }
    // The registration is new (the graph is not at home), so it is public
    // unless the graph was on record as private: it left a dataset, or a
    // deleted dataset held it, as a private one (`AuthDb::add_dataset_graph`
    // gives the flag back). The run's scope may add the flag, never clear it.
    auth_db.add_dataset_graph(&ds, target)?;
    if private {
        auth_db.set_dataset_graph_private(&ds, target, true)?;
    }
    auth_db.set_dataset_graph_role(&ds, target, Some(role))?;
    Ok(())
}

fn graph_is_empty(store: &TripleStore, graph: &str) -> anyhow::Result<bool> {
    NamedNode::new(graph)?;
    match store.query(&format!("ASK {{ GRAPH <{graph}> {{ ?s ?p ?o }} }}")) {
        Ok(oxigraph::sparql::QueryResults::Boolean(any)) => Ok(!any),
        Ok(_) => Err(anyhow::anyhow!("ASK returned no boolean")),
        Err(e) => Err(anyhow::anyhow!("{e}")),
    }
}

/// Snapshot a new draft version for every dataset whose graphs are in scope,
/// capturing the freshly-materialised derived triples alongside the source data.
fn snapshot_affected_versions(
    store: &TripleStore,
    auth_db: &AuthDb,
    base_url: &str,
    pipeline: &ValidationPipeline,
    data_graphs: &[String],
) {
    use std::collections::BTreeMap;
    let mut by_ds: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for g in data_graphs {
        if let Ok(Some(ds)) = auth_db.find_dataset_by_graph_iri(g) {
            by_ds.entry(ds.id).or_default().push(g.clone());
        }
    }
    let version = chrono::Utc::now().format("%Y%m%d%H%M%S").to_string();
    for (ds_id, source_graphs) in by_ds {
        // Under the dataset's version lock, so a concurrent cut cannot take
        // the label between the check and the record.
        let version_lock = crate::dataset_versions::lock::dataset(&ds_id);
        let _held = version_lock.blocking_lock();
        // One label per run, shared by every dataset in it; a second run
        // within the same second used to overwrite the first one's snapshot
        // and leave two records under one IRI.
        let mut label = version.clone();
        let mut n = 1;
        while crate::dataset_versions::registry::version_exists(store, base_url, &ds_id, &label) {
            label = format!("{version}-{n}");
            n += 1;
        }
        let req = crate::dataset_versions::cut::CutRequest {
            dataset_id: ds_id.clone(),
            version: label,
            source_graphs: source_graphs.clone(),
            status: crate::dataset_versions::models::VersionStatus::Draft,
            created_by: Some(format!("pipeline:{}", pipeline.id)),
            notes: Some(format!(
                "Auto-versioned by validation pipeline '{}'",
                pipeline.name
            )),
            branch: None,
            derived_from: None,
            force_checkpoint: false,
            shared: crate::dataset_versions::cut::shared_graphs(auth_db, &ds_id, &source_graphs),
            conforms_to_model: None,
            conforms_to_version: None,
        };
        match crate::dataset_versions::cut::cut(store, base_url, &req) {
            Ok(made) => {
                crate::dataset_versions::after_cut(store, base_url, &made.record, &source_graphs);
                crate::rdf_patch_log::on_version_cut(auth_db, base_url, &made.record, None);
            }
            Err(e) => tracing::warn!("pipeline {} version of {ds_id} failed: {e}", pipeline.id),
        }
    }
}

/// Run the pipeline now but **do not persist** anything: no run row is written
/// and the pipeline's last-run bookkeeping is left untouched. Used by the
/// "test run" mode so users can check what a pipeline would report without it
/// counting officially. Returns a transient `PipelineRun` (id `"test"`). The
/// caller checks the read scope first, as for [`execute_pipeline`].
pub fn execute_pipeline_dry(
    main_store: &TripleStore,
    auth_db: &AuthDb,
    studio: &ShaclStudioStore,
    base_url: &str,
    pipeline: &ValidationPipeline,
    actor: Option<&str>,
) -> anyhow::Result<PipelineRun> {
    let started = std::time::Instant::now();
    let data_graphs = resolve_data_graphs(auth_db, studio, pipeline);
    let shape_graphs = resolve_shape_graphs(main_store, auth_db, studio, base_url, pipeline);

    // Even a "test" run materialises inference in place against the live store, so apply the same
    // owner-write and registry gates as a real run before letting it mutate any data graph.
    let infer_ok =
        in_place_inference_allowed(main_store, auth_db, base_url, pipeline, &data_graphs);

    let read_graphs = resolve_read_graphs(main_store, auth_db, studio, base_url, pipeline);
    let _path = crate::store::telemetry::ValidationPathGuard::set("pipeline");
    let outcome = super::run::run_validation_scoped(
        main_store,
        &shape_graphs,
        &read_graphs,
        &data_graphs,
        pipeline.severity_threshold,
        infer_ok,
    )
    .map_err(|e| anyhow::anyhow!(e))?;

    let duration_ms = started.elapsed().as_millis() as i64;
    Ok(PipelineRun {
        id: "test".to_string(),
        pipeline_id: pipeline.id.clone(),
        triggered_by: "test".to_string(),
        actor: actor.map(|s| s.to_string()),
        ran_at: chrono::Utc::now().to_rfc3339(),
        conforms: outcome.passes,
        results_count: outcome.report.results_count as i64,
        violation_count: outcome.violation_count,
        warning_count: outcome.warning_count,
        info_count: outcome.info_count,
        duration_ms,
        nothing_checked: outcome.report.nothing_checked(),
        report: Some(outcome.report),
    })
}
