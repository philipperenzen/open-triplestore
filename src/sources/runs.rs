//! Materialisation runs: source → RDF, gate, atomic promotion, rollback.
//!
//! A run never writes into a live graph. It materialises into a fresh
//! `urn:run:<id>`, the SHACL write gate validates *that* graph, and only a
//! passing candidate takes the production role — in one update, so a reader
//! sees either the old graph or the new one. A failing gate leaves production
//! exactly as it was and keeps the candidate for inspection.
//!
//! Rollback re-points the source at the graph it served before. It never
//! re-runs the mapping, so it cannot fail on a source that has since changed
//! or gone away.

use std::collections::HashSet;

use crate::auth::db::AuthDb;
use crate::auth::models::{Dataset, GraphKind};
use crate::secrets::Secret;
use crate::shacl::profiles::{self, Unit};
use crate::shacl::report::{UnitOutcome, ValidationReport};
use crate::shacl_studio::gate as write_gate;
use crate::shacl_studio::read_scope::ReadScope;
use crate::shacl_studio::store::ShaclStudioStore;
use crate::store::TripleStore;

use super::model::*;
use super::{connector, mappings, registry};

/// What a run needs from the running instance.
#[derive(Clone, Copy)]
pub struct RunContext<'a> {
    pub store: &'a TripleStore,
    pub auth_db: &'a AuthDb,
    pub base_url: &'a str,
}

#[derive(Debug)]
pub enum RunError {
    /// The request cannot be carried out as asked (400).
    BadRequest(String),
    /// Materialised but refused by the write gate (422). The candidate graph
    /// named by `run.graph` is kept for inspection.
    Gate {
        run: Box<RunRecord>,
        report: Box<ValidationReport>,
    },
    /// Something failed while running (500). Already scrubbed.
    Failed(String),
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunError::BadRequest(m) | RunError::Failed(m) => f.write_str(m),
            RunError::Gate { .. } => f.write_str("the SHACL write gate refused the run"),
        }
    }
}

/// Remove everything about a datasource's location from a message before it
/// reaches a caller: the credential value, the database name or path, the
/// host and the account. A driver's error text is written for an operator
/// reading server logs, not for an API client.
pub fn scrub(message: &str, source: &SqlSource, secret: Option<&Secret>) -> String {
    let mut out = message.to_string();
    if let Some(s) = secret {
        out = crate::secrets::redact(&out, &[s]);
    }
    for part in [
        Some(source.database.as_str()),
        source.host.as_deref(),
        source.username.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        for candidate in location_forms(part) {
            if candidate.len() >= 3 && out.contains(&candidate) {
                out = out.replace(&candidate, "[redacted]");
            }
        }
    }
    out
}

/// A path can appear whole, or only as its file name / stem — SQLite reports
/// "unable to open database file" with the name alone.
fn location_forms(value: &str) -> Vec<String> {
    let mut forms = vec![value.to_string()];
    let path = std::path::Path::new(value);
    for part in [path.file_name(), path.file_stem()].into_iter().flatten() {
        forms.push(part.to_string_lossy().into_owned());
    }
    forms.sort_by_key(|f| std::cmp::Reverse(f.len()));
    forms.dedup();
    forms
}

/// Open a connection to `source`, scrubbing any failure.
pub fn connect(
    source: &SqlSource,
) -> Result<Box<dyn ots_plugin_api::sources::SourceConnection>, String> {
    let params = source
        .connect_params()
        .map_err(|e| format!("the credential could not be resolved: {e}"))?;
    // Kept only to scrub it out of an error the driver may have embedded it in.
    let resolved = source
        .credential
        .as_ref()
        .and_then(|r| crate::secrets::resolve(r).ok());
    connector::connect(&params).map_err(|e| {
        let scrubbed = scrub(&e.to_string(), source, resolved.as_ref());
        format!(
            "could not connect to datasource '{}': {scrubbed}",
            source.id
        )
    })
}

/// Compare two watermark values the way their column orders them.
///
/// Numeric when both parse as numbers — a lexicographic `"9" > "10"` would
/// stall an integer-keyed cursor forever — and lexicographic otherwise, which
/// is correct for ISO-8601 timestamps and for zero-padded identifiers.
fn watermark_max(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => {
            let greater = match (a.parse::<f64>(), b.parse::<f64>()) {
                (Ok(x), Ok(y)) => x >= y,
                _ => a >= b,
            };
            Some(if greater { a } else { b })
        }
        (some, None) | (None, some) => some,
    }
}

/// The tables a mapping reads that actually carry `column`, and the highest
/// value the source currently holds for it.
///
/// One introspection call, so the cursor is read from the catalogue rather than
/// guessed from the mapping.
fn watermark_state(
    mapping: &crate::rml::model::RmlMapping,
    conn: &mut dyn ots_plugin_api::sources::SourceConnection,
    column: &str,
) -> Result<(HashSet<String>, Option<String>), String> {
    // The catalogue names the mapping's tables stand for, by the
    // connection's identifier rules (R2RML §5).
    let rules = conn
        .identifier_rules()
        .map_err(|e| format!("reading the datasource's identifier rules: {e}"))?;
    let wanted: HashSet<String> = mapping
        .triples_maps
        .iter()
        .filter(|tm| tm.logical_source.query.is_none())
        .filter_map(|tm| {
            crate::rml::sqlident::catalogue_table(
                tm.logical_source.table_name.as_deref()?,
                Some(&rules),
            )
        })
        .collect();
    let tables = conn
        .introspect()
        .map_err(|e| format!("reading the schema to locate the watermark column: {e}"))?;

    let mut carrying = HashSet::new();
    let mut high: Option<String> = None;
    for t in tables.iter().filter(|t| wanted.contains(&t.name)) {
        if !t.columns.iter().any(|c| c.name == column) {
            continue;
        }
        carrying.insert(t.name.clone());
        high = watermark_max(high, conn.max_watermark(&t.name, column).ok().flatten());
    }
    if carrying.is_empty() {
        return Err(format!(
            "no table this mapping reads has a column named '{column}', so there is nothing to \
             track incrementally"
        ));
    }
    Ok((carrying, high))
}

/// Replace, per IRI subject, whatever `delta` holds into `target`.
///
/// An incremental run re-maps a changed row in full, so the row's previous
/// triples have to go: merging would leave the old value of every field the
/// update changed sitting beside the new one. Blank-node subjects are not
/// matched across graphs, so an entity identified only by a blank node is
/// appended rather than replaced.
fn apply_delta(store: &TripleStore, target: &str, delta: &str) -> Result<(), String> {
    let t = crate::store::escape_sparql_iri(target);
    let d = crate::store::escape_sparql_iri(delta);
    store
        .update(&format!(
            "DELETE {{ GRAPH <{t}> {{ ?s ?p ?o }} }} \
             WHERE {{ GRAPH <{d}> {{ ?s ?x ?y }} GRAPH <{t}> {{ ?s ?p ?o }} }};\n\
             INSERT {{ GRAPH <{t}> {{ ?s ?p ?o }} }} WHERE {{ GRAPH <{d}> {{ ?s ?p ?o }} }}"
        ))
        .map_err(|e| format!("applying the increment into <{target}>: {e}"))
}

/// Copy every triple of `from` into `to`.
fn copy_graph(store: &TripleStore, from: &str, to: &str) -> Result<(), String> {
    let f = crate::store::escape_sparql_iri(from);
    let t = crate::store::escape_sparql_iri(to);
    store
        .update(&format!(
            "INSERT {{ GRAPH <{t}> {{ ?s ?p ?o }} }} WHERE {{ GRAPH <{f}> {{ ?s ?p ?o }} }}"
        ))
        .map_err(|e| format!("copying <{from}> into <{to}>: {e}"))
}

/// The IRI subjects a graph names.
fn subjects_of(store: &TripleStore, graph: &str) -> Vec<String> {
    use oxigraph::sparql::QueryResults;
    let g = crate::store::escape_sparql_iri(graph);
    let Ok(QueryResults::Solutions(sols)) = store.query(&format!(
        "SELECT DISTINCT ?s WHERE {{ GRAPH <{g}> {{ ?s ?p ?o }} FILTER(isIRI(?s)) }}"
    )) else {
        return Vec::new();
    };
    sols.flatten()
        .filter_map(|b| match b.get("s") {
            Some(oxigraph::model::Term::NamedNode(n)) => Some(n.as_str().to_string()),
            _ => None,
        })
        .collect()
}

/// Publish the entities a run changed to the dataset's LDES stream.
///
/// Gated on the stream being enabled, so a deployment that does not publish
/// pays nothing. Only the changed entities are published: a run graph is new
/// every time, so the store's own before/after capture — which diffs one graph
/// against itself — cannot see what actually moved.
fn publish_members(
    ctx: RunContext<'_>,
    source: &SqlSource,
    graph: &str,
    entities: &[String],
) -> u64 {
    let Some(dataset_id) = source.dataset.as_deref() else {
        return 0;
    };
    match crate::ldes::store::stream(ctx.auth_db, dataset_id) {
        Ok(Some(cfg)) if cfg.enabled => {}
        _ => return 0,
    }
    let now = registry::now();
    let mut published = 0u64;
    for entity in entities {
        let nt = crate::ldes::capture::describe_entity(ctx.store, graph, entity);
        if nt.is_empty() {
            continue;
        }
        if crate::ldes::store::insert_member(
            ctx.auth_db,
            dataset_id,
            entity,
            graph,
            &now,
            false,
            &nt,
        )
        .is_ok()
        {
            published += 1;
        }
    }
    published
}

/// Build an incremental candidate: the graph in production, with the entities
/// whose rows moved past the cursor re-mapped over the top.
///
/// Returns the row/triple counts of the INCREMENT (not of the whole graph), the
/// entities it replaced, and the cursor the next run resumes from.
#[allow(clippy::too_many_arguments)]
fn materialise_increment(
    ctx: RunContext<'_>,
    rml: &crate::rml::model::RmlMapping,
    conn: &mut dyn ots_plugin_api::sources::SourceConnection,
    quote: &dyn Fn(&str) -> String,
    graph: &str,
    previous: &RunPointer,
    column: &str,
    cursor: &str,
    batch_size: usize,
    run_id: &str,
    on_data_error: crate::rml::checks::OnDataError,
) -> Result<(crate::rml::sql::SqlOutcome, Vec<String>, Option<String>), String> {
    let (tables, high) = watermark_state(rml, conn, column)?;
    let scratch = format!("{graph}:delta");
    let filter = crate::rml::sql::RowFilter {
        column: column.to_string(),
        greater_than: cursor.to_string(),
        tables,
    };

    let outcome = crate::rml::sql::execute_relational_filtered(
        rml,
        conn,
        quote,
        ctx.store,
        &scratch,
        batch_size,
        run_id,
        Some(&filter),
        on_data_error,
    );
    let outcome = match outcome {
        Ok(o) => o,
        Err(e) => {
            let _ = ctx.store.bulk_delete_graphs(&[scratch.as_str()]);
            return Err(e);
        }
    };

    let changed = subjects_of(ctx.store, &scratch);
    let result = copy_graph(ctx.store, &previous.graph, graph)
        .and_then(|()| apply_delta(ctx.store, graph, &scratch));
    let _ = ctx.store.bulk_delete_graphs(&[scratch.as_str()]);
    result?;

    // The cursor only advances past rows this run actually consumed.
    Ok((
        outcome,
        changed,
        watermark_max(Some(cursor.to_string()), high),
    ))
}

/// Run `mapping` against `source` and, if the gate passes, promote the result.
#[allow(clippy::too_many_arguments)]
pub fn execute(
    ctx: RunContext<'_>,
    source: &SqlSource,
    mapping: Option<&MappingRecord>,
    mode: RunMode,
    model_version: Option<String>,
    batch_size: usize,
    actor: Option<&str>,
    on_data_error: crate::rml::checks::OnDataError,
) -> Result<RunRecord, RunError> {
    if let Some(mapping) = mapping {
        if mapping.source_id != source.id {
            return Err(RunError::BadRequest(format!(
                "mapping '{}' is registered against datasource '{}', not '{}'",
                mapping.id, mapping.source_id, source.id
            )));
        }
    }
    // A snapshot is a virtual source's own graph, whole; every other mode
    // runs a mapping.
    if mode == RunMode::Snapshot {
        if !super::virtual_source::is_virtual(source) {
            return Err(RunError::BadRequest(format!(
                "datasource '{}' is a {} database; a snapshot run materialises a virtual \
                 (sparql) source's graph — run a mapping instead",
                source.id, source.dialect
            )));
        }
        return snapshot(ctx, source, model_version, actor);
    }
    let mapping = mapping.ok_or_else(|| {
        RunError::BadRequest(
            "a run needs a mapping; only mode 'snapshot' runs without one".to_string(),
        )
    })?;

    // An incremental run builds on the graph currently in production and needs
    // a cursor to resume from. Both come from the run log, so the first run of
    // a source is always a full one.
    let increment = if mode == RunMode::Watermark {
        let column = source.watermark_column.clone().ok_or_else(|| {
            RunError::BadRequest(format!(
                "datasource '{}' declares no watermark_column, so there is nothing to read \
                 incrementally",
                source.id
            ))
        })?;
        let previous = source.production.clone().ok_or_else(|| {
            RunError::BadRequest(
                "an incremental run builds on the graph in production, and this datasource has \
                 none yet; run mode 'full' first"
                    .to_string(),
            )
        })?;
        let cursor = registry::last_watermark(ctx.store, &source.id).ok_or_else(|| {
            RunError::BadRequest(
                "no previous run recorded a watermark to resume from; run mode 'full' first"
                    .to_string(),
            )
        })?;
        Some((column, previous, cursor))
    } else {
        None
    };

    let rml = mappings::load(ctx.store, &mapping.id, mapping.version)
        .map_err(|e| RunError::BadRequest(e.to_string()))?;
    let connector = connector::get(&source.dialect).ok_or_else(|| {
        RunError::BadRequest(format!(
            "no connector for dialect '{}'; this build supports: {}",
            source.dialect,
            connector::dialects().join(", ")
        ))
    })?;
    let mut conn = connect(source).map_err(RunError::Failed)?;

    let run_id = uuid::Uuid::new_v4().to_string();
    let graph = run_graph_iri(&run_id);
    let started_at = registry::now();
    let clock = std::time::Instant::now();

    let quote = |ident: &str| connector.quote_identifier(ident);
    // A full run materialises everything into the fresh graph. An incremental
    // one copies the graph in production and replaces only the entities whose
    // rows moved — so the candidate is still a complete graph, and the gate,
    // the swap and rollback all keep working exactly as they do for a full run.
    let materialised = match &increment {
        None => {
            let watermark = source.watermark_column.as_deref().and_then(|c| {
                watermark_state(&rml, conn.as_mut(), c)
                    .map(|(_, high)| high)
                    .unwrap_or(None)
            });
            crate::rml::execute_relational(
                &rml,
                conn.as_mut(),
                &quote,
                ctx.store,
                &graph,
                batch_size,
                &run_id,
                on_data_error,
            )
            .map(|o| (o, Vec::new(), watermark))
        }
        Some((column, previous, cursor)) => materialise_increment(
            ctx,
            &rml,
            conn.as_mut(),
            &quote,
            &graph,
            previous,
            column,
            cursor,
            batch_size,
            &run_id,
            on_data_error,
        ),
    };

    let mut record = RunRecord {
        id: run_id.clone(),
        source_id: source.id.clone(),
        mapping_id: mapping.id.clone(),
        mapping_version: mapping.version,
        model_version: model_version.or_else(|| mapping.model_version.clone()),
        mode: mode.as_str().to_string(),
        graph: graph.clone(),
        previous_graph: source.production.as_ref().map(|p| p.graph.clone()),
        started_at,
        actor: actor.map(str::to_string),
        ..Default::default()
    };

    let (outcome, changed, watermark) = match materialised {
        Ok(o) => o,
        Err(e) => {
            // A partial candidate graph is not evidence of anything; drop it.
            let _ = ctx.store.bulk_delete_graphs(&[graph.as_str()]);
            let message = scrub(&e, source, None);
            record.status = Some(RunStatus::Failed);
            record.ended_at = registry::now();
            record.duration_ms = clock.elapsed().as_millis() as u64;
            record.error = Some(message.clone());
            let _ = registry::put_run(ctx.store, &record);
            return Err(RunError::Failed(message));
        }
    };
    record.rows_extracted = outcome.rows;
    record.triples_produced = outcome.triples;
    record.data_errors = outcome.data_errors;
    record.watermark = watermark;

    // ── The write gate applies to the candidate graph, not to every batch ──
    let gated = gate(ctx, source, Some(mapping), &graph, actor).map_err(RunError::Failed)?;
    if let Some(gated) = &gated {
        record.conforms = Some(gated.report.conforms);
        record.violations = gated.report.results_count as u64;
        record.nothing_checked = gated.nothing_checked;
    }
    record.ended_at = registry::now();
    record.duration_ms = clock.elapsed().as_millis() as u64;

    if let Some(Gated { report, .. }) = gated {
        if !report.conforms {
            record.status = Some(RunStatus::Rejected);
            registry::put_run(ctx.store, &record).map_err(RunError::Failed)?;
            commit(ctx, source, &record, "rejected by the SHACL write gate");
            // The refusal becomes work: one review item per subject. A queue
            // that cannot be written does not turn the refusal into a failure.
            match super::review::open_items(ctx.store, source, &record, &report) {
                Ok(n) => tracing::info!(run = %record.id, items = n, "review items opened"),
                Err(e) => tracing::warn!(run = %record.id, "review items not opened: {e}"),
            }
            return Err(RunError::Gate {
                run: Box::new(record),
                report: Box::new(report),
            });
        }
    }

    record.status = Some(RunStatus::Succeeded);
    promote(ctx, source, &record).map_err(RunError::Failed)?;
    // Published after the swap, so a member never points at a graph that is not
    // yet the one being served. A full run publishes every entity it wrote; an
    // incremental one publishes only what moved.
    let entities = if increment.is_some() {
        changed
    } else {
        subjects_of(ctx.store, &graph)
    };
    record.ldes_members = publish_members(ctx, source, &graph, &entities);
    registry::put_run(ctx.store, &record).map_err(RunError::Failed)?;
    commit(ctx, source, &record, "materialised and promoted");
    Ok(record)
}

/// Materialise a virtual source's whole graph as a run: the endpoint's
/// `CONSTRUCT`, then the same gate, swap and record as a mapped run.
fn snapshot(
    ctx: RunContext<'_>,
    source: &SqlSource,
    model_version: Option<String>,
    actor: Option<&str>,
) -> Result<RunRecord, RunError> {
    let run_id = uuid::Uuid::new_v4().to_string();
    let graph = run_graph_iri(&run_id);
    let started_at = registry::now();
    let clock = std::time::Instant::now();
    let mut record = RunRecord {
        id: run_id.clone(),
        source_id: source.id.clone(),
        mapping_id: String::new(),
        mapping_version: 0,
        model_version,
        mode: RunMode::Snapshot.as_str().to_string(),
        graph: graph.clone(),
        previous_graph: source.production.as_ref().map(|p| p.graph.clone()),
        started_at,
        actor: actor.map(str::to_string),
        ..Default::default()
    };
    let triples = match super::virtual_source::snapshot(source, ctx.store, &graph) {
        Ok(n) => n,
        Err(e) => {
            let _ = ctx.store.bulk_delete_graphs(&[graph.as_str()]);
            let message = scrub(&e, source, None);
            record.status = Some(RunStatus::Failed);
            record.ended_at = registry::now();
            record.duration_ms = clock.elapsed().as_millis() as u64;
            record.error = Some(message.clone());
            let _ = registry::put_run(ctx.store, &record);
            return Err(RunError::Failed(message));
        }
    };
    record.triples_produced = triples;
    let gated = gate(ctx, source, None, &graph, actor).map_err(RunError::Failed)?;
    if let Some(gated) = &gated {
        record.conforms = Some(gated.report.conforms);
        record.violations = gated.report.results_count as u64;
        record.nothing_checked = gated.nothing_checked;
    }
    record.ended_at = registry::now();
    record.duration_ms = clock.elapsed().as_millis() as u64;
    if let Some(Gated { report, .. }) = gated {
        if !report.conforms {
            record.status = Some(RunStatus::Rejected);
            registry::put_run(ctx.store, &record).map_err(RunError::Failed)?;
            commit(ctx, source, &record, "rejected by the SHACL write gate");
            match super::review::open_items(ctx.store, source, &record, &report) {
                Ok(n) => tracing::info!(run = %record.id, items = n, "review items opened"),
                Err(e) => tracing::warn!(run = %record.id, "review items not opened: {e}"),
            }
            return Err(RunError::Gate {
                run: Box::new(record),
                report: Box::new(report),
            });
        }
    }
    record.status = Some(RunStatus::Succeeded);
    promote(ctx, source, &record).map_err(RunError::Failed)?;
    let entities = subjects_of(ctx.store, &graph);
    record.ldes_members = publish_members(ctx, source, &graph, &entities);
    registry::put_run(ctx.store, &record).map_err(RunError::Failed)?;
    commit(ctx, source, &record, "snapshot taken and promoted");
    Ok(record)
}

/// What the gates of a run found.
#[derive(Debug)]
struct Gated {
    /// What each refusing gate found, folded into one report.
    report: ValidationReport,
    /// Every gate that applied came out as having checked nothing
    /// ([`selected_nodes`]): the report has no result because no shape
    /// selected a node of the candidate, which says nothing about the data.
    nothing_checked: bool,
}

/// Whether a gate's run checked anything: a unit of it came out as
/// conforming or not, rather than as having selected no node
/// ([`UnitOutcome::NothingChecked`]; for a requirement profile that is about
/// the shapes the profile restates). A report without units is judged by
/// its results and focus-node count, and one that does not say (no metrics)
/// is taken to have checked: nothing is called unchecked on a guess.
fn selected_nodes(report: &ValidationReport) -> bool {
    if report.units.is_empty() {
        return !report.results.is_empty()
            || report.metrics.as_ref().is_none_or(|m| m.focus_nodes > 0);
    }
    report.units.iter().any(|u| {
        matches!(
            u.outcome,
            UnitOutcome::Conforms | UnitOutcome::DoesNotConform
        )
    })
}

/// Validate the candidate graph against every gate that applies and fold
/// what each refusing gate found into one report: first the shapes graph the
/// mapping declares it conforms to, then every SHACL write gate of the bound
/// dataset, through the shared gate module and in its order — `gate_writes`
/// pipelines (each at its own severity threshold), validation-layer
/// bindings, the dataset's `shacl_on_write` shapes. So a run promotes only
/// what a Graph Store write into the dataset could write. A write stops at
/// the first gate that refuses it; a run hears from every one, so a refusal
/// opens review items for all of them at once. `None` means no gate applied.
///
/// The mapping's shapes graph is validated as a unit
/// ([`crate::shacl::profiles`]): by itself, or, when it is a requirement
/// profile, together with its base ([`own_units`]), read with the rights of
/// `actor`, who started the run.
fn gate(
    ctx: RunContext<'_>,
    source: &SqlSource,
    mapping: Option<&MappingRecord>,
    candidate: &str,
    actor: Option<&str>,
) -> Result<Option<Gated>, String> {
    let studio = ShaclStudioStore::new(ctx.auth_db.pool());
    // The candidate joins the dataset only when it is promoted, so its gates
    // are those of the dataset it is about to join. A dataset that is gone
    // gates nothing (`attach` says so); a lookup that fails must not lift the
    // dataset's gates.
    let dataset = match source.dataset.as_deref() {
        None => None,
        Some(id) => ctx.auth_db.get_dataset(id).map_err(|e| {
            format!("the write gate could not be evaluated: looking up dataset '{id}': {e}")
        })?,
    };
    let dataset_gates = match &dataset {
        Some(ds) => Some(
            write_gate::discover_gates_joining(
                ctx.store,
                ctx.auth_db,
                &studio,
                ctx.base_url,
                candidate,
                ds,
            )
            .map_err(unevaluable)?,
        ),
        None => None,
    }
    .filter(|gates| !gates.is_empty());
    // The mapping's shapes, unless they are the dataset's `shacl_on_write`
    // shapes, which the dataset's own gate validates by the same rule.
    let own = mapping.and_then(|m| m.shapes_graph.clone()).filter(|g| {
        dataset_gates
            .as_ref()
            .and_then(|d| d.dataset_shapes_graph())
            != Some(g.as_str())
    });
    if own.is_none() && dataset_gates.is_none() {
        return Ok(None);
    }

    let mut combined = ValidationReport {
        conforms: true,
        results: Vec::new(),
        results_count: 0,
        metrics: None,
        units: Vec::new(),
    };
    let mut seen = HashSet::new();
    let mut checked = false;
    if let Some(shapes) = &own {
        // A gate that cannot be evaluated must refuse the promotion, not wave
        // it through: the same rule the Graph Store write gate follows.
        let units = own_units(ctx, dataset.as_ref(), &studio, shapes, actor)?;
        let report = profiles::validate_units(ctx.store, &units, &[candidate.to_string()], None)
            .map_err(|e| {
                format!("the write gate could not be evaluated against <{shapes}>: {e}")
            })?;
        checked |= selected_nodes(&report);
        let refuses = !report.conforms;
        fold(&mut combined, &mut seen, report, refuses);
    }
    if let Some(gates) = &dataset_gates {
        let verdicts = write_gate::evaluate_every_gate(ctx.store, &studio, gates, candidate)
            .map_err(unevaluable)?;
        for verdict in verdicts {
            checked |= selected_nodes(&verdict.report);
            // A gate that passes adds nothing: what it found is below its
            // threshold and refuses nothing.
            if !verdict.refuses {
                continue;
            }
            tracing::info!(
                candidate,
                gate = ?verdict.gate,
                results = verdict.report.results_count,
                "a write gate of the dataset refused the candidate"
            );
            fold(&mut combined, &mut seen, verdict.report, true);
        }
    }
    Ok(Some(Gated {
        report: combined,
        nothing_checked: !checked,
    }))
}

/// What the mapping's own shapes graph is validated as: the graph by itself,
/// or, when it is a requirement profile, together with its base, as one
/// shapes graph ([`crate::shacl::profiles`]). A profile restates shapes of
/// its base and names no target, so by itself it selects no node and every
/// candidate would pass.
///
/// The base is looked for the way dataset validation looks for it: among the
/// graphs and shapes graphs of the dataset the run feeds and the graphs of
/// the model version that dataset conforms to, as far as `actor` may read
/// them, or a graph the profile names that `actor` may read
/// ([`ReadScope::may_read_shapes_graph_in`]). A base they may not read is
/// not read on their behalf: the gate then cannot be evaluated, and a gate
/// that cannot refuses the run rather than validate a profile without its
/// base.
fn own_units(
    ctx: RunContext<'_>,
    dataset: Option<&Dataset>,
    studio: &ShaclStudioStore,
    shapes: &str,
    actor: Option<&str>,
) -> Result<Vec<Unit>, String> {
    let named = [shapes.to_string()];
    // The common case, settled by a few index probes: no profile.
    if !profiles::may_be_profile(ctx.store, shapes) {
        return Ok(profiles::units_among(ctx.store, &named));
    }
    let unevaluable =
        |why: String| format!("the write gate could not be evaluated against <{shapes}>: {why}");
    let user_id = actor_id(actor);
    let reader = ReadScope::for_creator(ctx.auth_db, user_id.as_deref())
        .map_err(|e| unevaluable(format!("settling what the run may read: {e}")))?;
    let mut at_hand: Vec<String> = named.to_vec();
    let mut add = |g: String| {
        if !at_hand.contains(&g) {
            at_hand.push(g);
        }
    };
    if let Some(ds) = dataset {
        ctx.auth_db
            .list_dataset_graphs(&ds.id)
            .map_err(|e| unevaluable(format!("listing the graphs of dataset '{}': {e}", ds.id)))?
            .into_iter()
            .chain(ds.shapes_graph_iri.clone().filter(|g| !g.is_empty()))
            .filter(|g| reader.may_read_graph(g))
            .for_each(&mut add);
        crate::shacl_studio::bindings::effective_shape_graphs_for_dataset(
            ctx.store,
            ctx.auth_db,
            studio,
            ctx.base_url,
            ds,
        )
        .into_iter()
        .filter(|set| reader.may_read_set(set))
        .map(|set| set.graph_iri)
        .for_each(&mut add);
        crate::conformance::model_graphs_for_dataset(
            ctx.store,
            ctx.auth_db,
            ctx.base_url,
            ds,
            user_id.as_deref(),
        )
        .into_iter()
        .for_each(&mut add);
    }
    let may_read =
        |g: &str| reader.may_read_shapes_graph_in(ctx.store, ctx.auth_db, ctx.base_url, g);
    let units = profiles::units(
        ctx.store,
        &named,
        &profiles::Scope {
            graphs: &at_hand,
            may_read: Some(&may_read),
        },
    );
    if units.iter().any(|u| u.withheld) {
        return Err(unevaluable(
            "it is a profile of a shapes graph that whoever started the run may not read, and a \
             profile is not validated without its base"
                .to_string(),
        ));
    }
    Ok(units)
}

/// Fold one gate's report into the run's: its refusal into `conforms`, its
/// results once each — two gates can share a shapes graph, and a review item
/// lists a violation once — its metrics, the way the validate route folds
/// one shapes graph at a time, and its units, each once.
fn fold(
    combined: &mut ValidationReport,
    seen: &mut HashSet<String>,
    report: ValidationReport,
    refuses: bool,
) {
    combined.conforms &= !refuses;
    for unit in report.units {
        let known = combined
            .units
            .iter()
            .any(|u| u.shapes_graph == unit.shapes_graph && u.shapes_graphs == unit.shapes_graphs);
        if !known {
            combined.units.push(unit);
        }
    }
    for r in report.results {
        let key = format!(
            "{}\0{}\0{:?}\0{:?}\0{}\0{}\0{}",
            r.severity.iri(),
            r.focus_node,
            r.path,
            r.value,
            r.source_shape,
            r.source_constraint,
            r.message
        );
        if seen.insert(key) {
            combined.results.push(r);
        }
    }
    combined.results_count = combined.results.len();
    combined.metrics = match (combined.metrics.take(), report.metrics) {
        (Some(a), Some(b)) => Some(Box::new(a.merge(*b))),
        (a, b) => a.or(b),
    };
}

/// A gate the shared module could not evaluate, as the run's error. The
/// module reports one as a non-conforming report whose one result says why.
fn unevaluable(report: ValidationReport) -> String {
    report
        .results
        .into_iter()
        .next()
        .map(|r| r.message)
        .unwrap_or_else(|| "the SHACL write gate could not be evaluated".to_string())
}

/// Give the run's graph the production role for its source, demoting the
/// previous one. The pointer swap is a single update; the dataset
/// registration follows it, so the store is never without a production graph.
fn promote(ctx: RunContext<'_>, source: &SqlSource, run: &RunRecord) -> Result<(), String> {
    let new = RunPointer {
        graph: run.graph.clone(),
        run: run.id.clone(),
    };
    let previous = source.production.clone();
    registry::set_production(ctx.store, &source.id, Some(&new), previous.as_ref())?;
    if let Some(dataset_id) = &source.dataset {
        attach(ctx, dataset_id, &new.graph);
        if let Some(old) = &previous {
            detach(ctx, dataset_id, &old.graph);
        }
    }
    Ok(())
}

/// Why a kept candidate could not be promoted.
#[derive(Debug)]
pub enum PromoteError {
    /// The run is in production already, or has no graph to promote (409).
    Conflict(String),
    /// The gate still refuses the graph as it now stands (422).
    Gate(Box<ValidationReport>),
    /// Something failed while promoting (500).
    Failed(String),
}

/// What a promotion after review produced.
#[derive(Debug, Clone)]
pub struct Promotion {
    pub id: String,
    pub run: RunRecord,
    pub source: SqlSource,
    pub actor: Option<String>,
    pub at: String,
}

/// Promote a kept candidate — a run the gate refused, since corrected — after
/// gating it again as it now stands. The same swap a passing run makes, with
/// its own `ds:Promotion` activity naming who released it.
pub fn promote_candidate(
    ctx: RunContext<'_>,
    source: &SqlSource,
    run: &RunRecord,
    actor: Option<&str>,
) -> Result<Promotion, PromoteError> {
    if source.production.as_ref().is_some_and(|p| p.run == run.id) {
        return Err(PromoteError::Conflict(format!(
            "run '{}' is in production for datasource '{}' already",
            run.id, source.id
        )));
    }
    if run.status == Some(RunStatus::Failed)
        || ctx.store.count_graph(Some(&run.graph)).unwrap_or(0) == 0
    {
        return Err(PromoteError::Conflict(format!(
            "run '{}' has no candidate graph to promote; trigger a new run instead",
            run.id
        )));
    }
    // A snapshot has no mapping; a mapped run's mapping must still exist for
    // its shapes graph to be found.
    let mapping = match run.mapping() {
        Some((id, _)) => Some(registry::get_mapping(ctx.store, id).ok_or_else(|| {
            PromoteError::Conflict(format!(
                "mapping '{id}' no longer exists, so the candidate cannot be gated"
            ))
        })?),
        None => None,
    };

    // The gate, over the graph as it stands after correction. Refused stays
    // refused: production is untouched, the candidate is kept.
    let gated =
        gate(ctx, source, mapping.as_ref(), &run.graph, actor).map_err(PromoteError::Failed)?;
    if let Some(gated) = &gated {
        if !gated.report.conforms {
            return Err(PromoteError::Gate(Box::new(gated.report.clone())));
        }
    }

    let mut record = run.clone();
    record.status = Some(RunStatus::Succeeded);
    record.conforms = gated.as_ref().map(|g| g.report.conforms);
    record.nothing_checked = gated.as_ref().is_some_and(|g| g.nothing_checked);
    record.violations = 0;
    record.error = None;
    record.previous_graph = source.production.as_ref().map(|p| p.graph.clone());
    promote(ctx, source, &record).map_err(PromoteError::Failed)?;
    let entities = subjects_of(ctx.store, &record.graph);
    record.ldes_members = publish_members(ctx, source, &record.graph, &entities);
    registry::put_run(ctx.store, &record).map_err(PromoteError::Failed)?;
    let at = registry::now();
    let id = registry::record_promotion(ctx.store, &source.id, &record, actor, &at)
        .map_err(PromoteError::Failed)?;
    crate::commit_log::record(
        ctx.store,
        ctx.base_url,
        crate::commit_log::CommitKind::Source,
        format!(
            "run {} of mapping '{}' v{} against datasource '{}' promoted after review ({} triples)",
            record.id,
            record.mapping_id,
            record.mapping_version,
            source.id,
            record.triples_produced
        ),
        actor_id(actor).as_deref(),
        Some(source.iri()),
        vec![record.graph.clone()],
        record.triples_produced as usize,
        0,
        None,
    );
    let source = registry::get_source(ctx.store, &source.id).ok_or_else(|| {
        PromoteError::Failed("the datasource disappeared during promotion".to_string())
    })?;
    Ok(Promotion {
        id,
        run: record,
        source,
        actor: actor.map(str::to_string),
        at,
    })
}

/// Re-point a source at the graph it served before `run`.
pub fn rollback(
    ctx: RunContext<'_>,
    source: &SqlSource,
    run: &RunRecord,
    actor: Option<&str>,
) -> Result<SqlSource, RunError> {
    let current = source.production.as_ref().ok_or_else(|| {
        RunError::BadRequest(format!(
            "datasource '{}' has no production graph",
            source.id
        ))
    })?;
    if current.run != run.id {
        return Err(RunError::BadRequest(format!(
            "run '{}' is not the one in production; roll back the current run '{}' instead",
            run.id, current.run
        )));
    }
    let target = source.previous.clone().ok_or_else(|| {
        RunError::BadRequest(format!(
            "run '{}' is the first for this datasource; there is nothing to roll back to",
            run.id
        ))
    })?;
    if ctx.store.count_graph(Some(&target.graph)).unwrap_or(0) == 0 {
        return Err(RunError::BadRequest(format!(
            "the previous graph <{}> is empty or was deleted; rollback re-points, it does not \
             re-run — trigger a new run instead",
            target.graph
        )));
    }

    // The swap, then the dataset registration, then the provenance.
    registry::set_production(ctx.store, &source.id, Some(&target), Some(current))
        .map_err(RunError::Failed)?;
    if let Some(dataset_id) = &source.dataset {
        attach(ctx, dataset_id, &target.graph);
        detach(ctx, dataset_id, &current.graph);
    }
    registry::record_rollback(ctx.store, &source.id, current, &target, actor)
        .map_err(RunError::Failed)?;
    crate::commit_log::record(
        ctx.store,
        ctx.base_url,
        crate::commit_log::CommitKind::Source,
        format!(
            "rolled datasource '{}' back from run {} to run {}",
            source.id, current.run, target.run
        ),
        actor_id(actor).as_deref(),
        Some(source.iri()),
        vec![target.graph.clone(), current.graph.clone()],
        0,
        0,
        None,
    );

    registry::get_source(ctx.store, &source.id)
        .ok_or_else(|| RunError::Failed("the datasource disappeared during rollback".to_string()))
}

/// Delete a run's graph and record. Refuses the graph a source is currently
/// serving from.
pub fn delete(ctx: RunContext<'_>, run: &RunRecord) -> Result<(), RunError> {
    let source = registry::get_source(ctx.store, &run.source_id);
    if let Some(s) = &source {
        if s.production.as_ref().is_some_and(|p| p.run == run.id) {
            return Err(RunError::BadRequest(format!(
                "run '{}' is in production for datasource '{}'; roll back first",
                run.id, s.id
            )));
        }
        // Deleting the graph a rollback would return to must not leave a
        // pointer at nothing.
        if s.previous.as_ref().is_some_and(|p| p.run == run.id) {
            registry::set_production(ctx.store, &s.id, s.production.as_ref(), None)
                .map_err(RunError::Failed)?;
        }
        if let Some(dataset_id) = &s.dataset {
            detach(ctx, dataset_id, &run.graph);
        }
    }
    // Its review items point at a graph that is about to go.
    super::review::delete_for_run(ctx.store, &run.source_id, &run.id).map_err(RunError::Failed)?;
    registry::delete_run(ctx.store, run).map_err(RunError::Failed)
}

fn attach(ctx: RunContext<'_>, dataset_id: &str, graph: &str) {
    if let Err(e) = ctx.auth_db.add_dataset_graph(dataset_id, graph) {
        tracing::warn!(
            dataset = dataset_id,
            graph,
            "could not register run graph: {e}"
        );
        return;
    }
    if let Err(e) =
        ctx.auth_db
            .set_dataset_graph_role(dataset_id, graph, Some(GraphKind::Instances))
    {
        tracing::warn!(
            dataset = dataset_id,
            graph,
            "could not tag run graph role: {e}"
        );
    }
}

fn detach(ctx: RunContext<'_>, dataset_id: &str, graph: &str) {
    if let Err(e) = ctx.auth_db.remove_dataset_graph(dataset_id, graph) {
        tracing::warn!(
            dataset = dataset_id,
            graph,
            "could not unregister run graph: {e}"
        );
    }
}

/// The user id inside an actor IRI (`{base}/users/{id}`), which the commit log
/// re-derives the IRI from.
fn actor_id(actor: Option<&str>) -> Option<String> {
    actor?.rsplit('/').next().map(str::to_string)
}

fn commit(ctx: RunContext<'_>, source: &SqlSource, run: &RunRecord, what: &str) {
    crate::commit_log::record(
        ctx.store,
        ctx.base_url,
        crate::commit_log::CommitKind::Source,
        match run.mapping() {
            Some((id, version)) => format!(
                "run {} of mapping '{id}' v{version} against datasource '{}' {what} ({} rows, {} triples)",
                run.id, source.id, run.rows_extracted, run.triples_produced
            ),
            None => format!(
                "snapshot run {} of datasource '{}' {what} ({} triples)",
                run.id, source.id, run.triples_produced
            ),
        },
        actor_id(run.actor.as_deref()).as_deref(),
        Some(source.iri()),
        vec![run.graph.clone()],
        run.triples_produced as usize,
        0,
        None,
    );
}

/// A run's PROV-O trail as Turtle: the activity, the graph it generated, the
/// datasource and the mapping version it used, and the agent.
///
/// The records live in `urn:system:sources`, which the SPARQL endpoint scopes
/// out of a caller's dataset (a system graph belongs to no dataset), so this
/// is how a client follows a run's provenance — the same arrangement
/// `GET /api/datasets/:id/provenance` uses for the commit log.
pub fn provenance_turtle(store: &TripleStore, run: &RunRecord) -> String {
    let mut subjects = vec![
        run_activity_iri(&run.id),
        run.graph.clone(),
        source_iri(&run.source_id),
    ];
    if let Some((id, version)) = run.mapping() {
        subjects.push(mapping_version_iri(id, version));
        subjects.push(mapping_iri(id));
    }
    let subjects = subjects
        .iter()
        .map(|s| format!("<{}>", crate::store::escape_sparql_iri(s)))
        .collect::<Vec<_>>()
        .join(" ");

    // Whatever later used the run's graph — a promotion after review, a
    // rollback to it — is part of the run's story too.
    let query = format!(
        "PREFIX prov: <http://www.w3.org/ns/prov#>\n\
         CONSTRUCT {{ ?s ?p ?o }} WHERE {{ GRAPH <{graph}> {{\n\
           {{ VALUES ?s {{ {subjects} }} ?s ?p ?o }}\n\
           UNION {{ ?s prov:used <{run_graph}> ; ?p ?o }}\n\
         }} }}",
        graph = SOURCES_GRAPH,
        run_graph = crate::store::escape_sparql_iri(&run.graph),
    );
    prov_turtle(store, &query)
}

/// The vocabularies a served PROV trail is written against.
const PROV_PREFIXES: [(&str, &str); 6] = [
    ("prov", "http://www.w3.org/ns/prov#"),
    ("dct", "http://purl.org/dc/terms/"),
    ("ds", crate::sources::model::DS),
    (
        crate::sources::profile::PROF_LABEL,
        crate::sources::profile::PROF,
    ),
    ("rdf", "http://www.w3.org/1999/02/22-rdf-syntax-ns#"),
    ("xsd", "http://www.w3.org/2001/XMLSchema#"),
];

/// Run a CONSTRUCT over the system graph and serialise it as prefixed Turtle.
pub(crate) fn prov_turtle(store: &TripleStore, construct: &str) -> String {
    use oxigraph::sparql::QueryResults;
    let triples: Vec<oxigraph::model::Triple> = match store.query(construct) {
        Ok(QueryResults::Graph(triples)) => triples.flatten().collect(),
        _ => Vec::new(),
    };
    crate::sources::turtle::turtle_of(&triples, crate::sources::turtle::fixed(&PROV_PREFIXES))
}

/// A datasource's whole PROV-O trail as Turtle: every run activity and every
/// rollback that names it, plus the graphs those runs generated.
///
/// The counterpart of [`provenance_turtle`] for a single run, and the reason
/// both exist: these records live in `urn:system:sources`, which belongs to no
/// dataset and is therefore outside a caller's SPARQL scope.
pub fn source_provenance_turtle(store: &TripleStore, source_id: &str) -> String {
    let source = format!(
        "<{}>",
        crate::store::escape_sparql_iri(&source_iri(source_id))
    );
    let ds = crate::sources::model::DS;
    let query = format!(
        "PREFIX ds: <{ds}>\n\
         PREFIX prov: <http://www.w3.org/ns/prov#>\n\
         CONSTRUCT {{ ?s ?p ?o }} WHERE {{ GRAPH <{graph}> {{\n\
           {{ ?s ds:source {source} ; ?p ?o }}\n\
           UNION {{ ?a ds:source {source} ; prov:generated ?s . ?s ?p ?o }}\n\
         }} }}",
        graph = SOURCES_GRAPH,
    );
    prov_turtle(store, &query)
}

/// Operational counters for the metrics endpoint.
pub fn metrics(store: &TripleStore) -> serde_json::Value {
    let sources = registry::list_sources(store);
    let runs = registry::list_runs(store, None);
    let mut succeeded = 0u64;
    let mut rejected = 0u64;
    let mut failed = 0u64;
    let mut rows = 0u64;
    let mut triples = 0u64;
    let mut duration = 0u64;
    for r in &runs {
        match r.status {
            Some(RunStatus::Succeeded) => succeeded += 1,
            Some(RunStatus::Rejected) => rejected += 1,
            _ => failed += 1,
        }
        rows += r.rows_extracted;
        triples += r.triples_produced;
        duration += r.duration_ms;
    }
    let gated: Vec<&RunRecord> = runs.iter().filter(|r| r.conforms.is_some()).collect();
    let pass_rate = if gated.is_empty() {
        None
    } else {
        Some(gated.iter().filter(|r| r.conforms == Some(true)).count() as f64 / gated.len() as f64)
    };
    serde_json::json!({
        "sources": sources.len(),
        "sources_in_production": sources.iter().filter(|s| s.production.is_some()).count(),
        "mappings": registry::list_mappings(store, None).len(),
        "runs": {
            "total": runs.len(),
            "succeeded": succeeded,
            "rejected": rejected,
            "failed": failed,
        },
        "rows_extracted": rows,
        "triples_produced": triples,
        "total_duration_ms": duration,
        "shacl_pass_rate": pass_rate,
        "review_queue_depth": super::review::queue_depth(store),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubbing_removes_the_credential_and_the_location() {
        let source = SqlSource {
            id: "legacy".into(),
            dialect: "postgresql".into(),
            host: Some("db.internal".into()),
            database: "assets_production".into(),
            username: Some("reader_account".into()),
            ..Default::default()
        };
        let secret = Secret::new("hunter2-the-password");
        let raw = "FATAL: password authentication failed for user \"reader_account\" \
                   connecting to assets_production at db.internal with hunter2-the-password";
        let out = scrub(raw, &source, Some(&secret));
        for leak in [
            "hunter2-the-password",
            "db.internal",
            "assets_production",
            "reader_account",
        ] {
            assert!(!out.contains(leak), "{leak} survived: {out}");
        }
        assert!(out.contains("password authentication failed"), "{out}");
    }

    #[test]
    fn scrubbing_catches_a_file_name_on_its_own() {
        let source = SqlSource {
            dialect: "sqlite".into(),
            database: "/var/lib/ots/sources/legacy-9f1c.db".into(),
            ..Default::default()
        };
        let out = scrub("unable to open database file legacy-9f1c.db", &source, None);
        assert!(!out.contains("9f1c"), "{out}");
    }

    #[test]
    fn an_actor_iri_yields_the_user_id_the_commit_log_wants() {
        assert_eq!(actor_id(Some("http://x/users/adm")).as_deref(), Some("adm"));
        assert_eq!(actor_id(None), None);
    }

    #[test]
    fn provenance_turtle_carries_the_activity_its_inputs_and_its_output() {
        let store = TripleStore::in_memory().unwrap();
        let run = RunRecord {
            id: "r1".into(),
            source_id: "legacy".into(),
            mapping_id: "m".into(),
            mapping_version: 2,
            mode: "full".into(),
            status: Some(RunStatus::Succeeded),
            graph: run_graph_iri("r1"),
            rows_extracted: 3,
            triples_produced: 9,
            started_at: registry::now(),
            ended_at: registry::now(),
            actor: Some("http://x/users/adm".into()),
            ..Default::default()
        };
        registry::put_run(&store, &run).unwrap();
        let ttl = provenance_turtle(&store, &run);
        // Prefixed Turtle: the PROV vocabulary reads as CURIEs, the store's
        // own `urn:` identifiers stay whole.
        for expected in [
            "@prefix prov: <http://www.w3.org/ns/prov#>",
            "<urn:run:r1:activity>",
            "prov:Activity",
            "prov:used",
            "<urn:source:legacy>",
            "<urn:mapping:m:version:2>",
            "prov:generated",
            "<urn:run:r1>",
            "http://x/users/adm",
        ] {
            assert!(ttl.contains(expected), "missing {expected} in:\n{ttl}");
        }
        assert!(!ttl.contains("prov#Activity>"), "written in full: {ttl}");
        // A run nobody recorded produces nothing at all.
        let empty = provenance_turtle(
            &store,
            &RunRecord {
                id: "nope".into(),
                graph: run_graph_iri("nope"),
                ..Default::default()
            },
        );
        assert!(empty.is_empty(), "{empty}");
    }

    #[test]
    fn source_provenance_covers_runs_and_rollbacks() {
        let store = TripleStore::in_memory().unwrap();
        let run = RunRecord {
            id: "r1".into(),
            source_id: "legacy".into(),
            mapping_id: "m".into(),
            mapping_version: 1,
            mode: "full".into(),
            status: Some(RunStatus::Succeeded),
            graph: run_graph_iri("r1"),
            started_at: registry::now(),
            ended_at: registry::now(),
            ..Default::default()
        };
        registry::put_run(&store, &run).unwrap();
        registry::record_rollback(
            &store,
            "legacy",
            &RunPointer {
                graph: run_graph_iri("r2"),
                run: "r2".into(),
            },
            &RunPointer {
                graph: run_graph_iri("r1"),
                run: "r1".into(),
            },
            Some("http://x/users/adm"),
        )
        .unwrap();

        let ttl = source_provenance_turtle(&store, "legacy");
        assert!(ttl.contains("ds:Run"), "{ttl}");
        assert!(ttl.contains("ds:Rollback"), "{ttl}");
        assert!(ttl.contains("<urn:run:r1:activity>"), "{ttl}");
        // The generated graph's own entity triples come along.
        assert!(
            ttl.contains("<urn:run:r1>") && ttl.contains("prov:wasGeneratedBy"),
            "{ttl}"
        );
        // Another source's trail is not mixed in.
        assert!(!source_provenance_turtle(&store, "other").contains("ds:Run"));
    }

    // ─── The gate ────────────────────────────────────────────────────────────

    use crate::auth::models::{OwnerType, SystemRole, Visibility};
    use crate::shacl::report::Severity;
    use crate::shacl_studio::bindings;
    use crate::shacl_studio::models::{
        ResultsTarget, SeverityThreshold, ShapeSource, TargetKind, ValidationPipeline,
        ValidationTarget, WriteTarget,
    };
    use oxigraph::io::RdfFormat;

    const DATASET: &str = "d1";
    const BASE: &str = "http://x";
    const CANDIDATE: &str = "urn:run:r1";
    const NON_NEGATIVE: &str = "urn:shapes:non-negative";
    const CEILING: &str = "urn:shapes:ceiling";
    const ADVICE: &str = "urn:shapes:advice";

    fn gating_pipeline(id: &str, shape_graph_id: &str) -> ValidationPipeline {
        ValidationPipeline {
            id: id.into(),
            name: id.into(),
            description: None,
            owner_type: OwnerType::User,
            owner_id: "adm".into(),
            visibility: Visibility::Private,
            targets: vec![ValidationTarget {
                kind: TargetKind::Dataset,
                id: DATASET.into(),
            }],
            dataset_ids: vec![],
            graph_iris: vec![],
            target_classes: vec![],
            shape_graph_ids: vec![shape_graph_id.into()],
            severity_threshold: SeverityThreshold::Violation,
            run_inference: false,
            max_results: None,
            trigger_on_write: false,
            schedule_cron: None,
            gate_writes: true,
            retention: 50,
            inferred_target: WriteTarget::InPlace,
            inferred_target_graph: None,
            results_target: ResultsTarget::None,
            results_target_graph: None,
            last_run_at: None,
            last_conforms: None,
            created_by: Some("adm".into()),
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    /// A dataset whose Studio gates are a pipeline refusing a negative price,
    /// an advisory pipeline that only warns about a missing SKU, and a
    /// binding with a price ceiling; and a candidate run graph with a sound
    /// product, a negative price and one past the ceiling.
    fn gated() -> (TripleStore, AuthDb, ShaclStudioStore) {
        let store = TripleStore::in_memory().unwrap();
        let auth = AuthDb::in_memory().unwrap();
        auth.create_user("adm", "adm", "adm@t.com", "hash", SystemRole::Admin)
            .unwrap();
        auth.create_dataset(
            DATASET,
            DATASET,
            None,
            OwnerType::User,
            "adm",
            Visibility::Private,
            None,
        )
        .unwrap();
        let studio = ShaclStudioStore::new(auth.pool());
        for (graph, path, constraint) in [
            (NON_NEGATIVE, "price", "sh:minInclusive 0"),
            (CEILING, "price", "sh:maxInclusive 1000"),
            (ADVICE, "sku", "sh:minCount 1 ; sh:severity sh:Warning"),
        ] {
            let turtle = format!(
                "@prefix sh: <http://www.w3.org/ns/shacl#> .\n\
                 @prefix ex: <http://example.org/> .\n\
                 <{graph}#shape> a sh:NodeShape ; sh:targetClass ex:Product ;\n\
                   sh:property [ sh:path ex:{path} ; {constraint} ] .\n"
            );
            store
                .load_str(&turtle, RdfFormat::Turtle, Some(graph))
                .unwrap();
            let set = studio
                .create_shape_graph(
                    graph,
                    None,
                    OwnerType::User,
                    "adm",
                    Visibility::Private,
                    graph,
                    &[],
                    ShapeSource::Manual,
                    Some("adm"),
                )
                .unwrap();
            if graph != CEILING {
                studio
                    .insert_pipeline(&gating_pipeline(graph, &set.id))
                    .unwrap();
            }
        }
        bindings::add_binding(
            &store,
            &bindings::dataset_target_iri(BASE, DATASET),
            CEILING,
        )
        .unwrap();
        store
            .load_str(
                "@prefix ex: <http://example.org/> .\n\
                 ex:p1 a ex:Product ; ex:price 0.25 .\n\
                 ex:p2 a ex:Product ; ex:price -0.1 .\n\
                 ex:p3 a ex:Product ; ex:price 5000 .\n",
                RdfFormat::Turtle,
                Some(CANDIDATE),
            )
            .unwrap();
        (store, auth, studio)
    }

    fn bound_source() -> SqlSource {
        SqlSource {
            id: "s".into(),
            dataset: Some(DATASET.into()),
            ..Default::default()
        }
    }

    /// `(subject, constraint)` of every result, sorted.
    fn refused(report: &ValidationReport) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = report
            .results
            .iter()
            .map(|r| (r.focus_node.clone(), r.source_constraint.clone()))
            .collect();
        out.sort();
        out
    }

    /// The gate a snapshot runs (no mapping) is the bound dataset's write
    /// gates: every refusing one is heard at once, and what a passing gate
    /// found below its threshold refuses nothing.
    #[test]
    fn a_run_answers_to_every_refusing_gate_of_its_dataset() {
        let (store, auth, _) = gated();
        let ctx = RunContext {
            store: &store,
            auth_db: &auth,
            base_url: BASE,
        };
        let report = gate(ctx, &bound_source(), None, CANDIDATE, None)
            .unwrap()
            .expect("the dataset's gates apply")
            .report;
        assert!(!report.conforms);
        let found = refused(&report);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(report.results_count, 2);
        assert!(
            found[0].0.ends_with("p2") && found[0].1.starts_with("sh:minInclusive"),
            "the pipeline's refusal: {found:?}"
        );
        assert!(
            found[1].0.ends_with("p3") && found[1].1.starts_with("sh:maxInclusive"),
            "the binding's refusal: {found:?}"
        );
        assert!(report
            .results
            .iter()
            .all(|r| r.severity == Severity::Violation));

        // A conforming candidate passes; the advice's warnings stay out.
        store
            .load_str(
                "<http://example.org/p9> a <http://example.org/Product> ; \
                 <http://example.org/price> 1 .",
                RdfFormat::Turtle,
                Some("urn:run:r2"),
            )
            .unwrap();
        let report = gate(ctx, &bound_source(), None, "urn:run:r2", None)
            .unwrap()
            .unwrap()
            .report;
        assert!(report.conforms, "{:?}", report.results);
        assert_eq!(report.results_count, 0);

        // A source bound to no dataset has nothing to gate a snapshot.
        let unbound = SqlSource {
            dataset: None,
            ..bound_source()
        };
        assert!(gate(ctx, &unbound, None, CANDIDATE, None)
            .unwrap()
            .is_none());
    }

    /// A mapping that conforms to the shapes the dataset's own
    /// `shacl_on_write` gate and one of its pipelines use: the shapes graph
    /// is validated by the dataset's gate rather than twice over, and a
    /// result two gates share is reported once.
    #[test]
    fn a_shapes_graph_two_gates_share_reports_each_result_once() {
        let (store, auth, _) = gated();
        auth.update_dataset_shacl(DATASET, true, Some(NON_NEGATIVE))
            .unwrap();
        let ctx = RunContext {
            store: &store,
            auth_db: &auth,
            base_url: BASE,
        };
        let mapping = MappingRecord {
            id: "m".into(),
            title: "m".into(),
            source_id: "s".into(),
            version: 1,
            state: MappingState::Approved,
            shapes_graph: Some(NON_NEGATIVE.into()),
            model: None,
            model_version: None,
            profile_version: None,
            created_by: None,
            created_at: registry::now(),
            updated_at: registry::now(),
        };
        let report = gate(ctx, &bound_source(), Some(&mapping), CANDIDATE, None)
            .unwrap()
            .unwrap()
            .report;
        assert!(!report.conforms);
        let found = refused(&report);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(report.results_count, 2);
        assert!(found[0].0.ends_with("p2") && found[1].0.ends_with("p3"));

        // Without a dataset, the mapping's shapes still gate.
        let unbound = SqlSource {
            dataset: None,
            ..bound_source()
        };
        let report = gate(ctx, &unbound, Some(&mapping), CANDIDATE, None)
            .unwrap()
            .unwrap()
            .report;
        assert_eq!(refused(&report).len(), 1, "{:?}", refused(&report));
    }

    /// A gate the run cannot evaluate fails the run; it never lets the
    /// candidate through.
    #[test]
    fn a_gate_that_cannot_be_evaluated_fails_the_run() {
        let (store, auth, studio) = gated();
        let ctx = RunContext {
            store: &store,
            auth_db: &auth,
            base_url: BASE,
        };
        // A gating pipeline whose shape graph is gone.
        let set = studio
            .get_shape_graph_by_iri(NON_NEGATIVE)
            .unwrap()
            .unwrap();
        studio.delete_shape_graph(&set.id).unwrap();
        let err = gate(ctx, &bound_source(), None, CANDIDATE, None).unwrap_err();
        assert!(err.contains("not found"), "{err}");

        // A dataset that cannot be looked up does not lift its gates.
        auth.pool()
            .get()
            .unwrap()
            .execute_batch("ALTER TABLE datasets RENAME TO datasets_gone")
            .unwrap();
        let err = gate(ctx, &bound_source(), None, CANDIDATE, None).unwrap_err();
        assert!(err.contains("looking up dataset 'd1'"), "{err}");
    }

    // ─── A requirement profile as the mapping's shapes ──────────────────────

    const BRIDGE_BASE: &str = "http://example.org/shapes/base";
    const BRIDGE_PROFILE: &str = "http://example.org/shapes/profile/asset-list";
    const BRIDGES: &str = "urn:run:bridges";
    const SENSORS: &str = "urn:run:sensors";
    const SHAPE_PREFIXES: &str = "@prefix sh: <http://www.w3.org/ns/shacl#> .\n\
        @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
        @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\
        @prefix ex: <http://example.org/def/> .\n\
        @prefix shape: <http://example.org/shapes/base#> .\n";

    /// A base (a bridge has at most one name, a string), a profile of it
    /// (the asset list needs the name), a candidate with a named and an
    /// unnamed bridge and one that holds a sensor only. With `imports` the
    /// profile names its base; without, it only restates the base's shape.
    fn profiled(store: &TripleStore, imports: bool) {
        let load = |graph: &str, turtle: String| {
            store
                .load_str(&turtle, RdfFormat::Turtle, Some(graph))
                .unwrap()
        };
        load(
            BRIDGE_BASE,
            format!(
                "{SHAPE_PREFIXES}\
                 shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;\n\
                   sh:property [ sh:path ex:name ; sh:datatype xsd:string ; sh:maxCount 1 ] .\n"
            ),
        );
        let ontology = if imports {
            format!("<{BRIDGE_PROFILE}> a owl:Ontology ; owl:imports <{BRIDGE_BASE}> .\n")
        } else {
            String::new()
        };
        load(
            BRIDGE_PROFILE,
            format!(
                "{SHAPE_PREFIXES}{ontology}\
                 shape:Bridge a sh:NodeShape ;\n\
                   sh:property [ sh:path ex:name ; sh:minCount 1 ] .\n"
            ),
        );
        load(
            BRIDGES,
            "@prefix ex: <http://example.org/def/> .\n\
             <http://example.org/id/north> a ex:Bridge ; ex:name \"North bridge\" .\n\
             <http://example.org/id/south> a ex:Bridge .\n"
                .to_string(),
        );
        load(
            SENSORS,
            "<http://example.org/id/sensor-1> a <http://example.org/def/Sensor> .\n".to_string(),
        );
    }

    fn mapping_with(shapes: &str) -> MappingRecord {
        MappingRecord {
            id: "m".into(),
            title: "m".into(),
            source_id: "s".into(),
            version: 1,
            state: MappingState::Approved,
            shapes_graph: Some(shapes.into()),
            model: None,
            model_version: None,
            profile_version: None,
            created_by: None,
            created_at: registry::now(),
            updated_at: registry::now(),
        }
    }

    fn unbound_source() -> SqlSource {
        SqlSource {
            dataset: None,
            ..bound_source()
        }
    }

    /// A mapping whose shapes graph is a requirement profile is validated
    /// together with the profile's base: by itself the profile names no
    /// target, selects no node and lets every candidate through.
    #[test]
    fn a_profile_as_the_mappings_shapes_is_validated_with_its_base() {
        let (store, auth, _) = gated();
        profiled(&store, true);
        let ctx = RunContext {
            store: &store,
            auth_db: &auth,
            base_url: BASE,
        };
        let admin = format!("{BASE}/users/adm");
        let gated = gate(
            ctx,
            &unbound_source(),
            Some(&mapping_with(BRIDGE_PROFILE)),
            BRIDGES,
            Some(&admin),
        )
        .unwrap()
        .expect("the mapping's shapes gate the run");
        assert!(!gated.nothing_checked);
        let report = gated.report;
        assert!(!report.conforms, "the unnamed bridge is refused");
        assert_eq!(report.results_count, 1, "{:?}", report.results);
        let result = &report.results[0];
        assert!(result.focus_node.ends_with("south"), "{result:?}");
        assert_eq!(
            result.shapes_graph.as_deref(),
            Some(BRIDGE_PROFILE),
            "the result names the graph that states its constraint"
        );
        assert_eq!(report.units.len(), 1, "{:?}", report.units);
        let unit = &report.units[0];
        assert_eq!(unit.shapes_graph, BRIDGE_PROFILE);
        assert_eq!(unit.role, crate::shacl::report::UnitRole::Profile);
        assert_eq!(unit.shapes_graphs, [BRIDGE_PROFILE, BRIDGE_BASE]);
        assert_eq!(unit.focus_nodes, 2);

        // The base by itself asks for no name: both bridges pass, and the
        // run checked them.
        let gated = gate(
            ctx,
            &unbound_source(),
            Some(&mapping_with(BRIDGE_BASE)),
            BRIDGES,
            Some(&admin),
        )
        .unwrap()
        .unwrap();
        assert!(gated.report.conforms, "{:?}", gated.report.results);
        assert!(!gated.nothing_checked);
        assert_eq!(
            gated.report.units[0].role,
            crate::shacl::report::UnitRole::Base
        );
    }

    /// The base of a profile is read with the rights of whoever started the
    /// run. A base they may not read is not read on their behalf, and the
    /// gate then cannot be evaluated: the run fails rather than validate the
    /// profile without its base.
    #[test]
    fn a_profile_whose_base_the_actor_may_not_read_fails_the_run() {
        let (store, auth, _) = gated();
        profiled(&store, true);
        auth.create_user("bob", "bob", "bob@t.com", "hash", SystemRole::User)
            .unwrap();
        let ctx = RunContext {
            store: &store,
            auth_db: &auth,
            base_url: BASE,
        };
        let mapping = mapping_with(BRIDGE_PROFILE);
        // The base is a graph of no dataset and of no Library entry: an
        // admin's to read, nobody else's.
        for actor in [None, Some(format!("{BASE}/users/bob"))] {
            let err = gate(
                ctx,
                &unbound_source(),
                Some(&mapping),
                BRIDGES,
                actor.as_deref(),
            )
            .unwrap_err();
            assert!(
                err.contains(BRIDGE_PROFILE) && err.contains("may not read"),
                "{actor:?}: {err}"
            );
            assert!(!err.contains(BRIDGE_BASE), "the base is not named: {err}");
        }

        // In a public dataset the base is anyone's to read.
        auth.create_dataset(
            "shapes",
            "shapes",
            None,
            OwnerType::User,
            "adm",
            Visibility::Public,
            None,
        )
        .unwrap();
        auth.add_dataset_graph("shapes", BRIDGE_BASE).unwrap();
        auth.invalidate_accessible_graphs_cache();
        let bob = format!("{BASE}/users/bob");
        let gated = gate(ctx, &unbound_source(), Some(&mapping), BRIDGES, Some(&bob))
            .unwrap()
            .unwrap();
        assert!(!gated.report.conforms);
        assert_eq!(gated.report.results_count, 1);
    }

    /// A profile that names no base, and only restates shapes of one, finds
    /// it among the graphs of the dataset the run feeds.
    #[test]
    fn a_restating_profile_finds_its_base_in_the_bound_dataset() {
        let (store, auth, _) = gated();
        profiled(&store, false);
        let ctx = RunContext {
            store: &store,
            auth_db: &auth,
            base_url: BASE,
        };
        let admin = format!("{BASE}/users/adm");
        let mapping = mapping_with(BRIDGE_PROFILE);

        // No dataset, or a dataset that does not hold the base: the profile
        // has nothing to sit on, selects no node, and the run says so.
        for source in [unbound_source(), bound_source()] {
            let gated = gate(ctx, &source, Some(&mapping), BRIDGES, Some(&admin))
                .unwrap()
                .unwrap();
            assert!(gated.report.conforms, "{:?}", gated.report.results);
            assert!(
                gated.nothing_checked,
                "no shape of any gate selected a node: {:?}",
                gated.report.units
            );
        }

        auth.add_dataset_graph(DATASET, BRIDGE_BASE).unwrap();
        let gated = gate(ctx, &bound_source(), Some(&mapping), BRIDGES, Some(&admin))
            .unwrap()
            .unwrap();
        assert!(!gated.nothing_checked);
        assert!(!gated.report.conforms);
        assert_eq!(gated.report.results_count, 1, "{:?}", gated.report.results);
        let unit = gated
            .report
            .units
            .iter()
            .find(|u| u.shapes_graph == BRIDGE_PROFILE)
            .expect("the profile's unit");
        assert_eq!(unit.shapes_graphs, [BRIDGE_PROFILE, BRIDGE_BASE]);
    }

    /// A run that passed because no shape selected a node of the candidate
    /// says that nothing was checked, whatever the shapes: a pass is a pass
    /// only of what was looked at.
    #[test]
    fn a_pass_that_checked_nothing_says_so() {
        let (store, auth, _) = gated();
        profiled(&store, true);
        let ctx = RunContext {
            store: &store,
            auth_db: &auth,
            base_url: BASE,
        };
        let admin = format!("{BASE}/users/adm");
        // The candidate holds a sensor; the shapes are about bridges.
        for shapes in [BRIDGE_BASE, BRIDGE_PROFILE] {
            let gated = gate(
                ctx,
                &unbound_source(),
                Some(&mapping_with(shapes)),
                SENSORS,
                Some(&admin),
            )
            .unwrap()
            .unwrap();
            assert!(gated.report.conforms, "<{shapes}>");
            assert!(gated.nothing_checked, "<{shapes}>");
            assert_eq!(
                gated.report.units[0].outcome,
                crate::shacl::report::UnitOutcome::NothingChecked,
                "<{shapes}>"
            );
        }
        // The dataset's gates are about products: they select no node of a
        // candidate of sensors, and do of one of products.
        let gated = gate(ctx, &bound_source(), None, SENSORS, Some(&admin))
            .unwrap()
            .unwrap();
        assert!(gated.report.conforms);
        assert!(gated.nothing_checked);
        let gated = gate(ctx, &bound_source(), None, CANDIDATE, Some(&admin))
            .unwrap()
            .unwrap();
        assert!(!gated.nothing_checked);
    }

    #[test]
    fn metrics_are_zero_on_an_empty_store_and_never_divide_by_zero() {
        let store = TripleStore::in_memory().unwrap();
        let m = metrics(&store);
        assert_eq!(m["sources"], 0);
        assert_eq!(m["runs"]["total"], 0);
        assert_eq!(m["rows_extracted"], 0);
        assert!(
            m["shacl_pass_rate"].is_null(),
            "no gated runs means no rate"
        );
    }

    #[test]
    fn metrics_summarise_run_outcomes() {
        let store = TripleStore::in_memory().unwrap();
        let base = RunRecord {
            source_id: "s".into(),
            mapping_id: "m".into(),
            mapping_version: 1,
            mode: "full".into(),
            started_at: registry::now(),
            ended_at: registry::now(),
            rows_extracted: 10,
            triples_produced: 40,
            duration_ms: 5,
            ..Default::default()
        };
        registry::put_mapping(
            &store,
            &MappingRecord {
                id: "m".into(),
                title: "m".into(),
                source_id: "s".into(),
                version: 1,
                state: MappingState::Approved,
                shapes_graph: None,
                model: None,
                model_version: None,
                profile_version: None,
                created_by: None,
                created_at: registry::now(),
                updated_at: registry::now(),
            },
        )
        .unwrap();
        registry::put_run(
            &store,
            &RunRecord {
                id: "a".into(),
                graph: run_graph_iri("a"),
                status: Some(RunStatus::Succeeded),
                conforms: Some(true),
                ..base.clone()
            },
        )
        .unwrap();
        registry::put_run(
            &store,
            &RunRecord {
                id: "b".into(),
                graph: run_graph_iri("b"),
                status: Some(RunStatus::Rejected),
                conforms: Some(false),
                violations: 3,
                ..base
            },
        )
        .unwrap();
        let m = metrics(&store);
        assert_eq!(m["runs"]["total"], 2);
        assert_eq!(m["runs"]["succeeded"], 1);
        assert_eq!(m["runs"]["rejected"], 1);
        assert_eq!(m["rows_extracted"], 20);
        assert_eq!(m["triples_produced"], 80);
        assert_eq!(m["shacl_pass_rate"], 0.5);
    }
}
