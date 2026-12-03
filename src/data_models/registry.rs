//! data-model and version metadata.
//!
//! All metadata is stored as RDF triples in the named graph
//! `<urn:system:data-model-registry>` inside Oxigraph.

use super::models::{
    ContentAttribution, DataModelRecord, DataModelVersion, SubGraphStatus, VersionStatus,
};
use crate::kind_detector::RegistryKind;
use crate::store::TripleStore;
use oxigraph::model::*;
use oxigraph::sparql::QueryResults;

// ─── Vocabulary constants ─────────────────────────────────────────────────────

pub const REGISTRY_GRAPH: &str = "urn:system:data-model-registry";
const VER: &str = "urn:system:vocab/";
const DCT: &str = "http://purl.org/dc/terms/";
const OWL: &str = "http://www.w3.org/2002/07/owl#";
const ADMS: &str = "http://www.w3.org/ns/adms#";
const PROV: &str = "http://www.w3.org/ns/prov#";
const XSD: &str = "http://www.w3.org/2001/XMLSchema#";

// ─── SPARQL helper ────────────────────────────────────────────────────────────

fn var_str(row: &[Option<Term>], idx: usize) -> Option<String> {
    row.get(idx)?.as_ref().map(|t| match t {
        Term::NamedNode(nn) => nn.as_str().to_string(),
        Term::Literal(lit) => lit.value().to_string(),
        Term::BlankNode(bn) => bn.as_str().to_string(),
        #[cfg(feature = "rdf-12")]
        Term::Triple(_) => String::new(),
    })
}

// ─── Data Model CRUD ──────────────────────────────────────────────────────────

/// List all data model records from the registry.
pub fn list_data_models(store: &TripleStore) -> Vec<DataModelRecord> {
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        PREFIX dct: <{DCT}>
        PREFIX owl: <{OWL}>
        SELECT ?id ?title ?ns ?latestPub ?latestDraft ?createdAt ?createdBy ?description ?isPublic ?ownerType ?ownerId ?kind WHERE {{
          GRAPH <{REGISTRY_GRAPH}> {{
            ?id a ver:DataModel ;
                dct:title ?title ;
                ver:namespace ?ns .
            OPTIONAL {{ ?id ver:latestPublished ?latestPub }}
            OPTIONAL {{ ?id ver:latestDraft ?latestDraft }}
            OPTIONAL {{ ?id dct:created ?createdAt }}
            OPTIONAL {{ ?id dct:creator ?createdBy }}
            OPTIONAL {{ ?id dct:description ?description }}
            OPTIONAL {{ ?id ver:isPublic ?isPublic }}
            OPTIONAL {{ ?id ver:ownerType ?ownerType }}
            OPTIONAL {{ ?id ver:ownerId ?ownerId }}
            OPTIONAL {{ ?id ver:kind ?kind }}
          }}
        }}
        "#
    );
    let mut records = Vec::new();
    // One record per model, whatever the registry graph holds. Every property
    // above except `a`, title and namespace is OPTIONAL, so a subject carrying
    // two values for any of them (a stray second `dct:created` from an
    // interrupted re-register, a description in two languages, …) makes this
    // SELECT fan out into one row per combination — and `data_model_id` is the
    // IRI's last path segment, so distinct IRIs can collide onto one id too.
    // Both hand the API duplicate ids. The registry page keys its list by id,
    // where a duplicate key is a hard render abort: the list never paints and
    // the page sits on its loading spinner forever, with only a console error
    // to show for it. Deduplicating here also skips the redundant
    // `count_versions` query each surplus row would otherwise run.
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    if let Ok(QueryResults::Solutions(solutions)) = store.query(&q) {
        for row in solutions.flatten() {
            let vals: Vec<Option<Term>> = row.values().to_vec();
            let id = match var_str(&vals, 0) {
                Some(v) => v,
                None => continue,
            };
            // Extract data_model_id from the IRI (last path segment after /data-model/)
            let data_model_id = id.rsplit('/').next().unwrap_or(&id).to_string();
            if !seen.insert(data_model_id.clone()) {
                tracing::debug!(
                    id = %data_model_id,
                    iri = %id,
                    "registry list: dropping a duplicate row for this model"
                );
                continue;
            }

            // Count versions
            let version_count = count_versions(store, &id);

            // Resolve latest published version label
            let latest_pub_iri = var_str(&vals, 3);
            let latest_published = latest_pub_iri
                .as_deref()
                .and_then(|iri| iri.rsplit('/').next().map(str::to_string));
            let latest_draft_iri = var_str(&vals, 4);
            let latest_draft = latest_draft_iri
                .as_deref()
                .and_then(|iri| iri.rsplit('/').next().map(str::to_string));
            let is_public = var_str(&vals, 8)
                .map(|v| v == "true" || v == "1")
                .unwrap_or(false);

            records.push(DataModelRecord {
                id: data_model_id,
                title: var_str(&vals, 1).unwrap_or_default(),
                namespace: var_str(&vals, 2).unwrap_or_default(),
                description: var_str(&vals, 7),
                is_public,
                owner_type: var_str(&vals, 9),
                owner_id: var_str(&vals, 10),
                latest_published,
                latest_draft,
                version_count,
                created_at: var_str(&vals, 5).unwrap_or_default(),
                created_by: var_str(&vals, 6),
                kind: var_str(&vals, 11)
                    .map(|s| RegistryKind::from_persisted(&s))
                    .unwrap_or_default(),
            });
        }
    }
    records
}

/// One registry entry prepared for the Spark chat's platform context: the
/// model's human identity plus the named graph holding its current *published*
/// content, resolved in the same query. Distinct from [`DataModelRecord`] on
/// purpose — the prompt needs the graph IRI (which `list_data_models` discards)
/// and none of the per-model version counting that listing pays for.
pub struct ModelContextEntry {
    pub title: String,
    pub namespace: String,
    pub kind: RegistryKind,
    pub is_public: bool,
    pub owner_type: Option<String>,
    pub owner_id: Option<String>,
    /// Named graph holding the latest published version's content, when one exists.
    pub graph_iri: Option<String>,
    /// That version's semver label ("2.1.0"), for prose.
    pub version: Option<String>,
    /// Named graph of the latest DRAFT version, when one exists — unreviewed
    /// content, surfaced so an assistant can offer it as an explicit choice
    /// rather than silently mixing it with published definitions.
    pub draft_graph_iri: Option<String>,
    /// The draft's semver label.
    pub draft_version: Option<String>,
}

/// List every registered model/vocabulary with the graph of its latest
/// published version, sorted by title so a prompt built from it is stable
/// across turns. Visibility is NOT applied here — callers filter with
/// `can_access_ontology`, exactly like the `/api/models` handler.
pub fn list_models_for_context(store: &TripleStore) -> Vec<ModelContextEntry> {
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        PREFIX dct: <{DCT}>
        PREFIX owl: <{OWL}>
        SELECT ?m ?title ?ns ?kind ?isPublic ?ownerType ?ownerId ?graphIri ?semver ?draftIri ?draftVer WHERE {{
          GRAPH <{REGISTRY_GRAPH}> {{
            ?m a ver:DataModel ;
               dct:title ?title ;
               ver:namespace ?ns .
            OPTIONAL {{ ?m ver:kind ?kind }}
            OPTIONAL {{ ?m ver:isPublic ?isPublic }}
            OPTIONAL {{ ?m ver:ownerType ?ownerType }}
            OPTIONAL {{ ?m ver:ownerId ?ownerId }}
            OPTIONAL {{
              ?m ver:latestPublished ?v .
              ?v ver:graphIri ?graphIri .
              OPTIONAL {{ ?v owl:versionInfo ?semver }}
            }}
            OPTIONAL {{
              ?m ver:latestDraft ?d .
              ?d ver:graphIri ?draftIri .
              OPTIONAL {{ ?d owl:versionInfo ?draftVer }}
            }}
          }}
        }}
        "#
    );
    let mut out: Vec<ModelContextEntry> = Vec::new();
    // Same fanout guard as `list_data_models`: any doubled OPTIONAL value would
    // otherwise list the model once per combination.
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    if let Ok(QueryResults::Solutions(solutions)) = store.query(&q) {
        for row in solutions.flatten() {
            let vals: Vec<Option<Term>> = row.values().to_vec();
            let Some(m) = var_str(&vals, 0) else { continue };
            if !seen.insert(m) {
                continue;
            }
            out.push(ModelContextEntry {
                title: var_str(&vals, 1).unwrap_or_default(),
                namespace: var_str(&vals, 2).unwrap_or_default(),
                kind: var_str(&vals, 3)
                    .map(|s| RegistryKind::from_persisted(&s))
                    .unwrap_or_default(),
                is_public: var_str(&vals, 4)
                    .map(|v| v == "true" || v == "1")
                    .unwrap_or(false),
                owner_type: var_str(&vals, 5),
                owner_id: var_str(&vals, 6),
                graph_iri: var_str(&vals, 7),
                version: var_str(&vals, 8),
                draft_graph_iri: var_str(&vals, 9),
                draft_version: var_str(&vals, 10),
            });
        }
    }
    out.sort_by(|a, b| a.title.cmp(&b.title).then(a.namespace.cmp(&b.namespace)));
    out
}

fn count_versions(store: &TripleStore, data_model_iri_str: &str) -> usize {
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        SELECT (COUNT(?v) AS ?cnt) WHERE {{
          GRAPH <{REGISTRY_GRAPH}> {{
            ?v ver:dataModel <{data_model_iri_str}> .
          }}
        }}
        "#
    );
    if let Ok(QueryResults::Solutions(sols)) = store.query(&q) {
        for row in sols.flatten() {
            let vals: Vec<Option<Term>> = row.values().to_vec();
            if let Some(s) = var_str(&vals, 0) {
                return s.parse().unwrap_or(0);
            }
        }
    }
    0
}

/// Get a single data model record by id.
pub fn get_data_model(
    store: &TripleStore,
    base_url: &str,
    data_model_id: &str,
) -> Option<DataModelRecord> {
    let ont_iri = format!("{}/data-model/{}", base_url, data_model_id);
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        PREFIX dct: <{DCT}>
        SELECT ?title ?ns ?latestPub ?latestDraft ?createdAt ?createdBy ?description ?isPublic ?ownerType ?ownerId ?kind WHERE {{
          GRAPH <{REGISTRY_GRAPH}> {{
            <{ont_iri}> a ver:DataModel ;
                dct:title ?title ;
                ver:namespace ?ns .
            OPTIONAL {{ <{ont_iri}> ver:latestPublished ?latestPub }}
            OPTIONAL {{ <{ont_iri}> ver:latestDraft ?latestDraft }}
            OPTIONAL {{ <{ont_iri}> dct:created ?createdAt }}
            OPTIONAL {{ <{ont_iri}> dct:creator ?createdBy }}
            OPTIONAL {{ <{ont_iri}> dct:description ?description }}
            OPTIONAL {{ <{ont_iri}> ver:isPublic ?isPublic }}
            OPTIONAL {{ <{ont_iri}> ver:ownerType ?ownerType }}
            OPTIONAL {{ <{ont_iri}> ver:ownerId ?ownerId }}
            OPTIONAL {{ <{ont_iri}> ver:kind ?kind }}
          }}
        }}
        "#
    );
    if let Ok(QueryResults::Solutions(solutions)) = store.query(&q) {
        if let Some(row) = solutions.flatten().next() {
            let vals: Vec<Option<Term>> = row.values().to_vec();
            let version_count = count_versions(store, &ont_iri);
            let latest_pub_iri = var_str(&vals, 2);
            let latest_published = latest_pub_iri
                .as_deref()
                .and_then(|iri| iri.rsplit('/').next().map(str::to_string));
            let latest_draft_iri = var_str(&vals, 3);
            let latest_draft = latest_draft_iri
                .as_deref()
                .and_then(|iri| iri.rsplit('/').next().map(str::to_string));
            let is_public = var_str(&vals, 7)
                .map(|v| v == "true" || v == "1")
                .unwrap_or(false);
            return Some(DataModelRecord {
                id: data_model_id.to_string(),
                title: var_str(&vals, 0).unwrap_or_default(),
                namespace: var_str(&vals, 1).unwrap_or_default(),
                description: var_str(&vals, 6),
                is_public,
                owner_type: var_str(&vals, 8),
                owner_id: var_str(&vals, 9),
                latest_published,
                latest_draft,
                version_count,
                created_at: var_str(&vals, 4).unwrap_or_default(),
                created_by: var_str(&vals, 5),
                kind: var_str(&vals, 10)
                    .map(|s| RegistryKind::from_persisted(&s))
                    .unwrap_or_default(),
            });
        }
    }
    None
}

/// Insert a new data model record into the registry.
#[allow(clippy::too_many_arguments)]
pub fn insert_data_model(
    store: &TripleStore,
    base_url: &str,
    data_model_id: &str,
    title: &str,
    namespace: &str,
    description: Option<&str>,
    is_public: bool,
    owner_type: Option<&str>,
    owner_id: Option<&str>,
    created_by: Option<&str>,
    created_at: &str,
) -> Result<(), crate::store::engine::StoreError> {
    let ont_iri = format!("{}/data-model/{}", base_url, data_model_id);
    let creator_triple = created_by
        .map(|u| format!("  dct:creator <{u}> ;\n"))
        .unwrap_or_default();
    let description_triple = description
        .filter(|d| !d.is_empty())
        .map(|d| {
            let escaped = crate::store::escape_sparql_literal(d);
            format!("  dct:description \"{escaped}\"@en ;\n")
        })
        .unwrap_or_default();
    let owner_triples = match (owner_type, owner_id) {
        (Some(ot), Some(oid)) if !ot.is_empty() && !oid.is_empty() => {
            let ot_e = crate::store::escape_sparql_literal(ot);
            let oid_e = crate::store::escape_sparql_literal(oid);
            format!("  ver:ownerType \"{ot_e}\" ;\n  ver:ownerId \"{oid_e}\" ;\n")
        }
        _ => String::new(),
    };
    let is_public_str = if is_public { "true" } else { "false" };
    // Escape user-supplied literals before interpolating them into the SPARQL
    // string (mirrors the description/owner escaping above).
    let title_e = crate::store::escape_sparql_literal(title);
    let namespace_e = crate::store::escape_sparql_literal(namespace);
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        PREFIX dct: <{DCT}>
        INSERT DATA {{
          GRAPH <{REGISTRY_GRAPH}> {{
            <{ont_iri}> a ver:DataModel ;
              dct:title "{title_e}"@en ;
              ver:namespace "{namespace_e}" ;
              ver:isPublic "{is_public_str}" ;
              {owner_triples}{description_triple}
              {creator_triple}
              dct:created "{created_at}"^^<{XSD}dateTime> .
          }}
        }}
        "#
    );
    store.update(&q)
}

/// Upsert the logical `kind` (`data-model` | `vocabulary` | …) of a registry
/// entry. Called on every version upload so the type badge/filter reflects the
/// latest detected content.
pub fn set_data_model_kind(
    store: &TripleStore,
    base_url: &str,
    data_model_id: &str,
    kind: RegistryKind,
) -> Result<(), crate::store::engine::StoreError> {
    let ont_iri = format!("{}/data-model/{}", base_url, data_model_id);
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        DELETE {{ GRAPH <{REGISTRY_GRAPH}> {{ <{ont_iri}> ver:kind ?old }} }}
        INSERT {{ GRAPH <{REGISTRY_GRAPH}> {{ <{ont_iri}> ver:kind "{kind}" }} }}
        WHERE  {{ GRAPH <{REGISTRY_GRAPH}> {{ OPTIONAL {{ <{ont_iri}> ver:kind ?old }} }} }}
        "#,
        kind = kind.as_str()
    );
    store.update(&q)
}

/// Update editable metadata fields on a data model.
#[allow(clippy::too_many_arguments)]
pub fn update_data_model(
    store: &TripleStore,
    base_url: &str,
    data_model_id: &str,
    title: Option<&str>,
    namespace: Option<&str>,
    description: Option<&str>,
    is_public: Option<bool>,
    owner_type: Option<&str>,
    owner_id: Option<&str>,
) -> Result<(), crate::store::engine::StoreError> {
    let ont_iri = format!("{}/data-model/{}", base_url, data_model_id);

    if let Some(t) = title {
        let escaped = crate::store::escape_sparql_literal(t);
        let q = format!(
            r#"
            PREFIX dct: <{DCT}>
            DELETE {{ GRAPH <{REGISTRY_GRAPH}> {{ <{ont_iri}> dct:title ?old }} }}
            INSERT {{ GRAPH <{REGISTRY_GRAPH}> {{ <{ont_iri}> dct:title "{escaped}"@en }} }}
            WHERE  {{ GRAPH <{REGISTRY_GRAPH}> {{ OPTIONAL {{ <{ont_iri}> dct:title ?old }} }} }}
            "#
        );
        store.update(&q)?;
    }

    if let Some(ns) = namespace {
        let escaped = crate::store::escape_sparql_literal(ns);
        let q = format!(
            r#"
            PREFIX ver: <{VER}>
            DELETE {{ GRAPH <{REGISTRY_GRAPH}> {{ <{ont_iri}> ver:namespace ?old }} }}
            INSERT {{ GRAPH <{REGISTRY_GRAPH}> {{ <{ont_iri}> ver:namespace "{escaped}" }} }}
            WHERE  {{ GRAPH <{REGISTRY_GRAPH}> {{ OPTIONAL {{ <{ont_iri}> ver:namespace ?old }} }} }}
            "#
        );
        store.update(&q)?;
    }

    // description: allow clearing by passing empty string
    if let Some(desc) = description {
        let value = (!desc.is_empty())
            .then(|| format!("\"{}\"@en", crate::store::escape_sparql_literal(desc)));
        store.update(&replace_registry_value(
            &ont_iri,
            &format!("<{DCT}description>"),
            value.as_deref(),
        ))?;
    }

    if let Some(pub_flag) = is_public {
        let val = if pub_flag { "true" } else { "false" };
        let q = format!(
            r#"
            PREFIX ver: <{VER}>
            DELETE {{ GRAPH <{REGISTRY_GRAPH}> {{ <{ont_iri}> ver:isPublic ?old }} }}
            INSERT {{ GRAPH <{REGISTRY_GRAPH}> {{ <{ont_iri}> ver:isPublic "{val}" }} }}
            WHERE  {{ GRAPH <{REGISTRY_GRAPH}> {{ OPTIONAL {{ <{ont_iri}> ver:isPublic ?old }} }} }}
            "#
        );
        store.update(&q)?;
    }

    if let Some(ot) = owner_type {
        let escaped = crate::store::escape_sparql_literal(ot);
        let q = format!(
            r#"
            PREFIX ver: <{VER}>
            DELETE {{ GRAPH <{REGISTRY_GRAPH}> {{ <{ont_iri}> ver:ownerType ?old }} }}
            INSERT {{ GRAPH <{REGISTRY_GRAPH}> {{ <{ont_iri}> ver:ownerType "{escaped}" }} }}
            WHERE  {{ GRAPH <{REGISTRY_GRAPH}> {{ OPTIONAL {{ <{ont_iri}> ver:ownerType ?old }} }} }}
            "#
        );
        store.update(&q)?;
    }

    if let Some(oid) = owner_id {
        let escaped = crate::store::escape_sparql_literal(oid);
        let q = format!(
            r#"
            PREFIX ver: <{VER}>
            DELETE {{ GRAPH <{REGISTRY_GRAPH}> {{ <{ont_iri}> ver:ownerId ?old }} }}
            INSERT {{ GRAPH <{REGISTRY_GRAPH}> {{ <{ont_iri}> ver:ownerId "{escaped}" }} }}
            WHERE  {{ GRAPH <{REGISTRY_GRAPH}> {{ OPTIONAL {{ <{ont_iri}> ver:ownerId ?old }} }} }}
            "#
        );
        store.update(&q)?;
    }

    Ok(())
}

/// Update the notes on a version record.
pub fn update_version_notes(
    store: &TripleStore,
    base_url: &str,
    data_model_id: &str,
    version: &str,
    notes: Option<&str>,
) -> Result<(), crate::store::engine::StoreError> {
    let ver_iri = format!(
        "{}/data-model/{}/version/{}",
        base_url, data_model_id, version
    );
    let value = notes
        .filter(|n| !n.is_empty())
        .map(|n| format!("\"{}\"@en", crate::store::escape_sparql_literal(n)));
    store.update(&replace_registry_value(
        &ver_iri,
        &format!("<{ADMS}versionNotes>"),
        value.as_deref(),
    ))
}

/// One SPARQL update that replaces every value of `predicate` on `subject` in
/// the registry graph with `value` (a SPARQL term, already escaped), or
/// removes them for `None`. A single DELETE/INSERT: when the update is
/// refused, the old value is still there.
fn replace_registry_value(subject: &str, predicate: &str, value: Option<&str>) -> String {
    let insert = value
        .map(|v| format!("INSERT {{ GRAPH <{REGISTRY_GRAPH}> {{ <{subject}> {predicate} {v} }} }}"))
        .unwrap_or_default();
    format!(
        "DELETE {{ GRAPH <{REGISTRY_GRAPH}> {{ <{subject}> {predicate} ?old }} }}\n\
         {insert}\n\
         WHERE {{ OPTIONAL {{ GRAPH <{REGISTRY_GRAPH}> {{ <{subject}> {predicate} ?old }} }} }}"
    )
}

/// Delete a data model record and all its version records from the registry.
/// Does NOT delete the actual named graph data: the caller drops the version
/// graphs first (`DELETE /api/models/:id` does, with
/// `TripleStore::bulk_delete_graphs`). One version, graphs and records
/// together, is [`delete_version`].
pub fn delete_data_model(
    store: &TripleStore,
    base_url: &str,
    data_model_id: &str,
) -> Result<(), crate::store::engine::StoreError> {
    let ont_iri = format!("{}/data-model/{}", base_url, data_model_id);

    // Collect the version-record subjects for this model, then delete their triples
    // in bounded batches. A single `DELETE WHERE { ?v ver:dataModel <ont> . ?v ?vp ?vo }`
    // is unbounded: a model with thousands of versions produces one giant transaction
    // that can pin RocksDB under write pressure and stall unrelated writes. Batching by
    // a fixed number of subjects caps each transaction's size.
    let select_versions = format!(
        r#"
        PREFIX ver: <{VER}>
        SELECT ?v WHERE {{
          GRAPH <{REGISTRY_GRAPH}> {{ ?v ver:dataModel <{ont_iri}> }}
        }}
        "#
    );
    let mut version_iris: Vec<String> = Vec::new();
    if let Ok(QueryResults::Solutions(solutions)) = store.query(&select_versions) {
        for row in solutions.flatten() {
            let vals: Vec<Option<Term>> = row.values().to_vec();
            if let Some(iri) = var_str(&vals, 0) {
                version_iris.push(iri);
            }
        }
    }

    // Subjects per delete transaction. Each version record is a handful of triples, so
    // this bounds a batch to a few thousand quads while keeping the query small.
    const DELETE_BATCH_SUBJECTS: usize = 256;
    for chunk in version_iris.chunks(DELETE_BATCH_SUBJECTS) {
        let values = chunk
            .iter()
            .map(|v| format!("<{v}>"))
            .collect::<Vec<_>>()
            .join(" ");
        let q = format!(
            r#"
            DELETE {{
              GRAPH <{REGISTRY_GRAPH}> {{ ?v ?vp ?vo }}
            }}
            WHERE {{
              VALUES ?v {{ {values} }}
              GRAPH <{REGISTRY_GRAPH}> {{ ?v ?vp ?vo }}
            }}
            "#
        );
        store.update(&q)?;
    }

    // Delete the model record itself — a single subject, inherently bounded.
    let q_record = format!(
        r#"
        DELETE WHERE {{
          GRAPH <{REGISTRY_GRAPH}> {{
            <{ont_iri}> ?p ?o .
          }}
        }}
        "#
    );
    store.update(&q_record)
}

// ─── Version CRUD ─────────────────────────────────────────────────────────────

/// The graphs of `graphs` that a version record other than `ver_iri` also
/// names (`ver:graphIri` / `ver:subGraph`), of any entry: deleting `ver_iri`
/// must leave those in place. `None` when the registry query fails, so the
/// caller deletes nothing.
pub fn graphs_held_by_other_versions(
    store: &TripleStore,
    ver_iri: &str,
    graphs: &[String],
) -> Option<std::collections::HashSet<String>> {
    let mut out = std::collections::HashSet::new();
    if graphs.is_empty() {
        return Some(out);
    }
    NamedNode::new(ver_iri).ok()?;
    let mut values = String::new();
    for g in graphs {
        NamedNode::new(g.as_str()).ok()?;
        values.push_str(&format!("<{g}> "));
    }
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        SELECT DISTINCT ?g WHERE {{
          VALUES ?g {{ {values} }}
          GRAPH <{REGISTRY_GRAPH}> {{
            {{ ?v ver:graphIri ?g }} UNION {{ ?v ver:subGraph ?g }}
          }}
          FILTER(?v != <{ver_iri}>)
        }}
        "#
    );
    let QueryResults::Solutions(solutions) = store.query(&q).ok()? else {
        return None;
    };
    for row in solutions {
        let vals: Vec<Option<Term>> = row.ok()?.values().to_vec();
        if let Some(g) = var_str(&vals, 0) {
            out.insert(g);
        }
    }
    Some(out)
}

/// Delete one version: drop `graphs` (its content) and remove its registry
/// rows in one transaction. The rows are the version record itself (status,
/// graphs, notes, licence record, seed checks), its per-subgraph state
/// entries, and the entry's links to it (`ver:hasVersion`, and the
/// `ver:latestPublished` / `ver:latestDraft` pointers when they name it).
/// Other versions' `prov:wasDerivedFrom` and the commit log keep naming it:
/// they are history.
pub fn delete_version(
    store: &TripleStore,
    base_url: &str,
    data_model_id: &str,
    version: &str,
    graphs: &[String],
) -> Result<(), crate::store::engine::StoreError> {
    use crate::store::engine::StoreError;
    let ont_iri = data_model_iri(base_url, data_model_id);
    let ver_iri = version_record_iri(base_url, data_model_id, version);
    for iri in [&ont_iri, &ver_iri] {
        NamedNode::new(iri.as_str())
            .map_err(|e| StoreError::Parse(format!("invalid registry IRI {iri}: {e}")))?;
    }
    let update = format!(
        r#"
        PREFIX ver: <{VER}>
        DELETE {{ GRAPH <{REGISTRY_GRAPH}> {{ ?e ?ep ?eo }} }}
        WHERE {{ GRAPH <{REGISTRY_GRAPH}> {{ <{ver_iri}> ver:subGraphState ?e . ?e ?ep ?eo }} }} ;
        DELETE WHERE {{ GRAPH <{REGISTRY_GRAPH}> {{ <{ver_iri}> ?p ?o }} }} ;
        DELETE WHERE {{ GRAPH <{REGISTRY_GRAPH}> {{ <{ont_iri}> ?p <{ver_iri}> }} }}
        "#
    );
    let drops: Vec<&str> = graphs.iter().map(String::as_str).collect();
    store.drop_graphs_with_update(&drops, &update, &[REGISTRY_GRAPH])
}

/// List all versions for a data model, ordered newest first.
pub fn list_versions(
    store: &TripleStore,
    base_url: &str,
    data_model_id: &str,
) -> Vec<DataModelVersion> {
    let ont_iri = format!("{}/data-model/{}", base_url, data_model_id);
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        PREFIX dct: <{DCT}>
        PREFIX owl: <{OWL}>
        PREFIX adms: <{ADMS}>
        PREFIX prov: <{PROV}>
        SELECT ?v ?semver ?status ?graphIri ?createdAt ?createdBy ?derivedFrom ?notes ?branch WHERE {{
          GRAPH <{REGISTRY_GRAPH}> {{
            ?v ver:dataModel <{ont_iri}> ;
               owl:versionInfo ?semver ;
               ver:status ?status ;
               ver:graphIri ?graphIri .
            OPTIONAL {{ ?v dct:created ?createdAt }}
            OPTIONAL {{ ?v dct:creator ?createdBy }}
            OPTIONAL {{ ?v prov:wasDerivedFrom ?derivedFrom }}
            OPTIONAL {{ ?v adms:versionNotes ?notes }}
            OPTIONAL {{ ?v ver:branch ?branch }}
          }}
        }}
        ORDER BY DESC(?createdAt)
        "#
    );
    let mut records = Vec::new();
    if let Ok(QueryResults::Solutions(solutions)) = store.query(&q) {
        for row in solutions.flatten() {
            let vals: Vec<Option<Term>> = row.values().to_vec();
            let ver_iri = match var_str(&vals, 0) {
                Some(v) => v,
                None => continue,
            };
            let semver = match var_str(&vals, 1) {
                Some(v) => v,
                None => continue,
            };
            let status_str = var_str(&vals, 2).unwrap_or_default();
            let status = VersionStatus::from_str(&status_str).unwrap_or(VersionStatus::Draft);
            let graph_iri = match var_str(&vals, 3) {
                Some(v) => v,
                None => continue,
            };
            let sub_graphs = get_sub_graphs(store, &ver_iri);
            let sub_graph_status = get_sub_graph_statuses(store, &ver_iri);
            let derived_from =
                var_str(&vals, 6).and_then(|iri| iri.rsplit('/').next().map(str::to_string));
            records.push(DataModelVersion {
                data_model_id: data_model_id.to_string(),
                version: semver,
                status,
                graph_iri,
                sub_graphs,
                created_at: var_str(&vals, 4).unwrap_or_default(),
                created_by: var_str(&vals, 5),
                derived_from,
                notes: var_str(&vals, 7),
                branch: var_str(&vals, 8),
                sub_graph_status,
            });
        }
    }
    records
}

fn get_sub_graphs(store: &TripleStore, ver_iri: &str) -> Vec<String> {
    // We store sub_graphs as individual ver:subGraph triples
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        SELECT ?g WHERE {{
          GRAPH <{REGISTRY_GRAPH}> {{
            <{ver_iri}> ver:subGraph ?g .
          }}
        }}
        "#
    );
    let mut graphs = Vec::new();
    if let Ok(QueryResults::Solutions(sols)) = store.query(&q) {
        for row in sols.flatten() {
            let vals: Vec<Option<Term>> = row.values().to_vec();
            if let Some(g) = var_str(&vals, 0) {
                graphs.push(g);
            }
        }
    }
    graphs
}

/// Deterministic state-entry IRI for a (version, subgraph) pair.
fn sub_graph_state_iri(ver_iri: &str, sub_graph_iri: &str) -> String {
    let slug: String = sub_graph_iri
        .rsplit('/')
        .next()
        .unwrap_or("graph")
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("{ver_iri}/subgraph-state/{slug}")
}

/// Read per-subgraph status overrides for a version (Phase 6).
pub fn get_sub_graph_statuses(store: &TripleStore, ver_iri: &str) -> Vec<SubGraphStatus> {
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        SELECT ?g ?status WHERE {{
          GRAPH <{REGISTRY_GRAPH}> {{
            <{ver_iri}> ver:subGraphState ?entry .
            ?entry ver:subGraph ?g ;
                   ver:status ?status .
          }}
        }}
        "#
    );
    let mut out = Vec::new();
    if let Ok(QueryResults::Solutions(sols)) = store.query(&q) {
        for row in sols.flatten() {
            let vals: Vec<Option<Term>> = row.values().to_vec();
            if let (Some(g), Some(s)) = (var_str(&vals, 0), var_str(&vals, 1)) {
                if let Some(status) = VersionStatus::from_str(&s) {
                    out.push(SubGraphStatus {
                        graph_iri: g,
                        status,
                    });
                }
            }
        }
    }
    out
}

/// Set (or clear) the lifecycle status of a single subgraph within a version.
/// Passing `None` removes the override so the subgraph inherits the version status.
pub fn set_sub_graph_status(
    store: &TripleStore,
    base_url: &str,
    data_model_id: &str,
    version: &str,
    sub_graph_iri: &str,
    new_status: Option<VersionStatus>,
) -> Result<(), crate::store::engine::StoreError> {
    let ver_iri = format!(
        "{}/data-model/{}/version/{}",
        base_url, data_model_id, version
    );
    let entry_iri = sub_graph_state_iri(&ver_iri, sub_graph_iri);
    // Always remove any prior entry first.
    let q_del = format!(
        r#"
        PREFIX ver: <{VER}>
        DELETE WHERE {{
          GRAPH <{REGISTRY_GRAPH}> {{
            <{ver_iri}> ver:subGraphState <{entry_iri}> .
            <{entry_iri}> ?p ?o .
          }}
        }}
        "#
    );
    store.update(&q_del)?;
    if let Some(status) = new_status {
        let q_ins = format!(
            r#"
            PREFIX ver: <{VER}>
            INSERT DATA {{
              GRAPH <{REGISTRY_GRAPH}> {{
                <{ver_iri}> ver:subGraphState <{entry_iri}> .
                <{entry_iri}> a ver:SubGraphState ;
                  ver:subGraph <{sub_graph_iri}> ;
                  ver:status "{status}" .
              }}
            }}
            "#,
            status = status.as_str()
        );
        store.update(&q_ins)?;
    }
    Ok(())
}

/// List `graph_iri` among the sub-graphs of an existing version record. A
/// graph the record already lists stays listed once, so a repeat is a no-op.
/// The graph's content is not touched.
pub fn add_version_sub_graph(
    store: &TripleStore,
    base_url: &str,
    data_model_id: &str,
    version: &str,
    graph_iri: &str,
) -> Result<(), crate::store::engine::StoreError> {
    use crate::store::engine::StoreError;
    NamedNode::new(graph_iri)
        .map_err(|e| StoreError::Parse(format!("invalid graph IRI {graph_iri}: {e}")))?;
    let ver_iri = version_record_iri(base_url, data_model_id, version);
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        INSERT DATA {{
          GRAPH <{REGISTRY_GRAPH}> {{ <{ver_iri}> ver:subGraph <{graph_iri}> }}
        }}
        "#
    );
    store.update(&q)
}

/// Record the content facets of a version (replacing any earlier record), as
/// one JSON value on the version record. See [`super::facets`].
pub fn set_version_facets(
    store: &TripleStore,
    version_iri: &str,
    facets: &super::facets::ContentFacets,
) -> Result<(), crate::store::engine::StoreError> {
    use crate::store::engine::StoreError;
    NamedNode::new(version_iri)
        .map_err(|e| StoreError::Parse(format!("invalid registry IRI {version_iri}: {e}")))?;
    let json = serde_json::to_string(facets)
        .map_err(|e| StoreError::Parse(format!("facets JSON: {e}")))?;
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        DELETE {{ GRAPH <{REGISTRY_GRAPH}> {{ <{version_iri}> ver:facets ?f }} }}
        INSERT {{ GRAPH <{REGISTRY_GRAPH}> {{ <{version_iri}> ver:facets "{json}" }} }}
        WHERE {{ OPTIONAL {{ GRAPH <{REGISTRY_GRAPH}> {{ <{version_iri}> ver:facets ?f }} }} }}
        "#,
        json = crate::store::escape_sparql_literal(&json),
    );
    store.update(&q)
}

/// The content facets recorded for a version, if any.
pub fn get_version_facets(
    store: &TripleStore,
    version_iri: &str,
) -> Option<super::facets::ContentFacets> {
    NamedNode::new(version_iri).ok()?;
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        SELECT ?f WHERE {{ GRAPH <{REGISTRY_GRAPH}> {{ <{version_iri}> ver:facets ?f }} }}
        LIMIT 1
        "#
    );
    if let Ok(QueryResults::Solutions(solutions)) = store.query(&q) {
        if let Some(row) = solutions.flatten().next() {
            let vals: Vec<Option<Term>> = row.values().to_vec();
            return var_str(&vals, 0).and_then(|j| serde_json::from_str(&j).ok());
        }
    }
    None
}

/// The facets of every entry's latest published version (its latest draft when
/// none is published), keyed by model id: one query for the whole list view.
/// What is stored is served as it is; the list does not check it against the
/// content.
pub fn latest_facets(
    store: &TripleStore,
) -> std::collections::HashMap<String, super::facets::ContentFacets> {
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        SELECT ?m ?f WHERE {{ GRAPH <{REGISTRY_GRAPH}> {{
          ?m a ver:DataModel .
          OPTIONAL {{ ?m ver:latestPublished ?p }}
          OPTIONAL {{ ?m ver:latestDraft ?d }}
          BIND(COALESCE(?p, ?d) AS ?v)
          ?v ver:facets ?f .
        }} }}
        "#
    );
    let mut out = std::collections::HashMap::new();
    if let Ok(QueryResults::Solutions(solutions)) = store.query(&q) {
        for row in solutions.flatten() {
            let vals: Vec<Option<Term>> = row.values().to_vec();
            let (Some(m), Some(json)) = (var_str(&vals, 0), var_str(&vals, 1)) else {
                continue;
            };
            let id = m.rsplit('/').next().unwrap_or(&m).to_string();
            if out.contains_key(&id) {
                continue;
            }
            if let Ok(f) = serde_json::from_str(&json) {
                out.insert(id, f);
            }
        }
    }
    out
}

/// Get a single version record.
pub fn get_version(
    store: &TripleStore,
    base_url: &str,
    data_model_id: &str,
    version: &str,
) -> Option<DataModelVersion> {
    // The version becomes part of an IRI inside the SELECT below; an unsafe one
    // could close it and append graph patterns, so treat it as "no such version"
    // rather than querying with it.
    crate::data_models::version_iri::validate_version(version).ok()?;
    let _dm_iri = format!("{}/data-model/{}", base_url, data_model_id);
    let ver_iri = format!(
        "{}/data-model/{}/version/{}",
        base_url, data_model_id, version
    );
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        PREFIX dct: <{DCT}>
        PREFIX owl: <{OWL}>
        PREFIX adms: <{ADMS}>
        PREFIX prov: <{PROV}>
        SELECT ?semver ?status ?graphIri ?createdAt ?createdBy ?derivedFrom ?notes ?branch WHERE {{
          GRAPH <{REGISTRY_GRAPH}> {{
            <{ver_iri}> owl:versionInfo ?semver ;
               ver:status ?status ;
               ver:graphIri ?graphIri .
            OPTIONAL {{ <{ver_iri}> dct:created ?createdAt }}
            OPTIONAL {{ <{ver_iri}> dct:creator ?createdBy }}
            OPTIONAL {{ <{ver_iri}> prov:wasDerivedFrom ?derivedFrom }}
            OPTIONAL {{ <{ver_iri}> adms:versionNotes ?notes }}
            OPTIONAL {{ <{ver_iri}> ver:branch ?branch }}
          }}
        }}
        "#
    );
    if let Ok(QueryResults::Solutions(solutions)) = store.query(&q) {
        if let Some(row) = solutions.flatten().next() {
            let vals: Vec<Option<Term>> = row.values().to_vec();
            let semver = var_str(&vals, 0)?;
            let status_str = var_str(&vals, 1).unwrap_or_default();
            let status = VersionStatus::from_str(&status_str).unwrap_or(VersionStatus::Draft);
            let graph_iri = var_str(&vals, 2)?;
            let sub_graphs = get_sub_graphs(store, &ver_iri);
            let sub_graph_status = get_sub_graph_statuses(store, &ver_iri);
            let derived_from =
                var_str(&vals, 5).and_then(|iri| iri.rsplit('/').next().map(str::to_string));
            return Some(DataModelVersion {
                data_model_id: data_model_id.to_string(),
                version: semver,
                status,
                graph_iri,
                sub_graphs,
                created_at: var_str(&vals, 3).unwrap_or_default(),
                created_by: var_str(&vals, 4),
                derived_from,
                notes: var_str(&vals, 6),
                branch: var_str(&vals, 7),
                sub_graph_status,
            });
        }
    }
    None
}

/// Insert a new version record into the registry.
pub fn insert_version(
    store: &TripleStore,
    base_url: &str,
    record: &DataModelVersion,
) -> Result<(), crate::store::engine::StoreError> {
    // The version lands in both an IRI and an `owl:versionInfo` literal below, and
    // this function is reached from several upload/seed/pipeline paths — validate
    // here so a caller that forgot to check cannot inject SPARQL.
    crate::data_models::version_iri::validate_version(&record.version)
        .map_err(crate::store::engine::StoreError::Parse)?;
    let ont_iri = format!("{}/data-model/{}", base_url, record.data_model_id);
    let ver_iri = format!(
        "{}/data-model/{}/version/{}",
        base_url, record.data_model_id, record.version
    );

    let creator_triple = record
        .created_by
        .as_deref()
        .map(|u| format!("    dct:creator <{}> ;\n", u))
        .unwrap_or_default();

    let derived_triple = record
        .derived_from
        .as_deref()
        .map(|v| {
            format!(
                "    prov:wasDerivedFrom <{}/data-model/{}/version/{}> ;\n",
                base_url, record.data_model_id, v
            )
        })
        .unwrap_or_default();

    let notes_triple = record
        .notes
        .as_deref()
        .map(|n| {
            let escaped = crate::store::escape_sparql_literal(n);
            format!("    adms:versionNotes \"{escaped}\"@en ;\n")
        })
        .unwrap_or_default();

    let branch_triple = record
        .branch
        .as_deref()
        .map(|b| {
            let escaped = crate::store::escape_sparql_literal(b);
            format!("    ver:branch \"{escaped}\" ;\n")
        })
        .unwrap_or_default();

    // Build sub-graph triples
    let sub_graph_triples: String = record
        .sub_graphs
        .iter()
        .map(|g| format!("    ver:subGraph <{g}> ;\n"))
        .collect();

    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        PREFIX dct: <{DCT}>
        PREFIX owl: <{OWL}>
        PREFIX adms: <{ADMS}>
        PREFIX prov: <{PROV}>
        INSERT DATA {{
          GRAPH <{REGISTRY_GRAPH}> {{
            <{ver_iri}> a ver:DataModelVersion ;
              owl:versionInfo "{version}" ;
              ver:dataModel <{ont_iri}> ;
              ver:status "{status}" ;
              ver:graphIri <{graph_iri}> ;
              {sub_graph_triples}
              {creator_triple}
              {derived_triple}
              {notes_triple}
              {branch_triple}
              dct:created "{created_at}"^^<{XSD}dateTime> .
          }}
        }}
        "#,
        version = record.version,
        status = record.status.as_str(),
        graph_iri = record.graph_iri,
        created_at = record.created_at,
    );
    store.update(&q)?;

    // Also add ver:hasVersion link on the ontology
    let q2 = format!(
        r#"
        PREFIX ver: <{VER}>
        INSERT DATA {{
          GRAPH <{REGISTRY_GRAPH}> {{
            <{ont_iri}> ver:hasVersion <{ver_iri}> .
          }}
        }}
        "#
    );
    store.update(&q2)
}

/// Update the status of a version in the registry.
pub fn update_version_status(
    store: &TripleStore,
    base_url: &str,
    data_model_id: &str,
    version: &str,
    new_status: VersionStatus,
) -> Result<(), crate::store::engine::StoreError> {
    let ver_iri = format!(
        "{}/data-model/{}/version/{}",
        base_url, data_model_id, version
    );
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        DELETE {{
          GRAPH <{REGISTRY_GRAPH}> {{ <{ver_iri}> ver:status ?old }}
        }}
        INSERT {{
          GRAPH <{REGISTRY_GRAPH}> {{ <{ver_iri}> ver:status "{new}" }}
        }}
        WHERE {{
          GRAPH <{REGISTRY_GRAPH}> {{ <{ver_iri}> ver:status ?old }}
        }}
        "#,
        new = new_status.as_str()
    );
    store.update(&q)
}

/// Update the ver:latestPublished pointer on a data model.
pub fn update_latest_published(
    store: &TripleStore,
    base_url: &str,
    data_model_id: &str,
    version: &str,
) -> Result<(), crate::store::engine::StoreError> {
    let ont_iri = format!("{}/data-model/{}", base_url, data_model_id);
    let ver_iri = format!(
        "{}/data-model/{}/version/{}",
        base_url, data_model_id, version
    );
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        DELETE {{
          GRAPH <{REGISTRY_GRAPH}> {{ <{ont_iri}> ver:latestPublished ?old }}
        }}
        INSERT {{
          GRAPH <{REGISTRY_GRAPH}> {{ <{ont_iri}> ver:latestPublished <{ver_iri}> }}
        }}
        WHERE {{
          GRAPH <{REGISTRY_GRAPH}> {{
            OPTIONAL {{ <{ont_iri}> ver:latestPublished ?old }}
          }}
        }}
        "#
    );
    store.update(&q)
}

/// Update the ver:latestDraft pointer on a data model.
pub fn update_latest_draft(
    store: &TripleStore,
    base_url: &str,
    data_model_id: &str,
    version: &str,
) -> Result<(), crate::store::engine::StoreError> {
    let ont_iri = format!("{}/data-model/{}", base_url, data_model_id);
    let ver_iri = format!(
        "{}/data-model/{}/version/{}",
        base_url, data_model_id, version
    );
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        DELETE {{
          GRAPH <{REGISTRY_GRAPH}> {{ <{ont_iri}> ver:latestDraft ?old }}
        }}
        INSERT {{
          GRAPH <{REGISTRY_GRAPH}> {{ <{ont_iri}> ver:latestDraft <{ver_iri}> }}
        }}
        WHERE {{
          GRAPH <{REGISTRY_GRAPH}> {{
            OPTIONAL {{ <{ont_iri}> ver:latestDraft ?old }}
          }}
        }}
        "#
    );
    store.update(&q)
}

/// Remove the ver:latestDraft pointer from a data model (when a draft is staged/published).
pub fn clear_latest_draft(
    store: &TripleStore,
    base_url: &str,
    data_model_id: &str,
) -> Result<(), crate::store::engine::StoreError> {
    let ont_iri = format!("{}/data-model/{}", base_url, data_model_id);
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        DELETE WHERE {{
          GRAPH <{REGISTRY_GRAPH}> {{ <{ont_iri}> ver:latestDraft ?old }}
        }}
        "#
    );
    store.update(&q)
}

/// Check whether a version IRI already exists in the registry.
pub fn version_exists(
    store: &TripleStore,
    base_url: &str,
    data_model_id: &str,
    version: &str,
) -> bool {
    get_version(store, base_url, data_model_id, version).is_some()
}

/// Check whether a data model IRI already exists in the registry.
pub fn data_model_exists(store: &TripleStore, base_url: &str, data_model_id: &str) -> bool {
    get_data_model(store, base_url, data_model_id).is_some()
}

// ─── Licence and attribution (registry metadata) ─────────────────────────────
//
// The licence and attribution of the content an entry or version holds (today:
// the bundled vocabularies the server seeds) live here, in the registry graph,
// as the JSON record (`ver:attribution`) plus one `dct:license` per licence.
// Nothing is written into the content's own graph.

/// Registry IRI of a data model entry.
pub fn data_model_iri(base_url: &str, data_model_id: &str) -> String {
    format!("{base_url}/data-model/{data_model_id}")
}

/// Registry IRI of a version record.
pub fn version_record_iri(base_url: &str, data_model_id: &str, version: &str) -> String {
    format!("{base_url}/data-model/{data_model_id}/version/{version}")
}

/// Where `graph_iri` sits in the version whose base graph is `version_graph`:
/// `Some("")` for the base graph itself, `Some("shapes")` for its sub-graph
/// `{version_graph}/shapes`, `None` for a graph of anything else. A prefix
/// test alone does not tell: `…/version/9.1` is also a prefix of the graphs of
/// the versions `9.10` and `9.1-rc1`.
pub fn version_graph_suffix<'a>(version_graph: &str, graph_iri: &'a str) -> Option<&'a str> {
    let rest = graph_iri.strip_prefix(version_graph)?;
    if rest.is_empty() {
        Some(rest)
    } else {
        rest.strip_prefix('/')
    }
}

/// The name a graph goes by in the version whose base graph is
/// `version_graph`: its place there (see [`version_graph_suffix`]) — `""` for
/// the base graph, `shapes` for `{version_graph}/shapes` — and, for a graph
/// the version lists that is not under its base graph, the last path segment
/// of its IRI.
///
/// The last segment of the IRI will not do for every graph: for a base graph
/// it is the version's own name, which no graph of another version shares.
pub fn version_graph_name<'a>(version_graph: &str, graph_iri: &'a str) -> &'a str {
    version_graph_suffix(version_graph, graph_iri)
        .unwrap_or_else(|| graph_iri.rsplit('/').next().unwrap_or(graph_iri))
}

/// Whether the graph called `name` in its version (see [`version_graph_name`])
/// answers to `wanted`, a sub-graph name as a caller gives it. It does by its
/// whole name, and a nested sub-graph also by its trailing segments: `a/b`
/// answers to `a/b` and to `b`. The tail of a name is not one: `core-shapes`
/// does not answer to `shapes`. A leading `/` on `wanted` is ignored, and
/// what is then empty names no sub-graph.
pub fn sub_graph_answers_to(name: &str, wanted: &str) -> bool {
    let wanted = wanted.trim_start_matches('/');
    !wanted.is_empty()
        && name
            .strip_suffix(wanted)
            .is_some_and(|head| head.is_empty() || head.ends_with('/'))
}

/// Record, replace or (with `None`) clear the attribution of a registry entry
/// or version record, in one update.
pub fn set_attribution(
    store: &TripleStore,
    subject_iri: &str,
    attribution: Option<&ContentAttribution>,
) -> Result<(), crate::store::engine::StoreError> {
    use crate::store::engine::StoreError;
    NamedNode::new(subject_iri)
        .map_err(|e| StoreError::Parse(format!("invalid registry IRI {subject_iri}: {e}")))?;
    let mut insert = String::new();
    if let Some(a) = attribution {
        let json = serde_json::to_string(a)
            .map_err(|e| StoreError::Parse(format!("attribution JSON: {e}")))?;
        insert.push_str(&format!(
            "<{subject_iri}> ver:attribution \"{}\" .\n",
            crate::store::escape_sparql_literal(&json)
        ));
        for l in &a.licenses {
            NamedNode::new(l.uri.as_str())
                .map_err(|e| StoreError::Parse(format!("invalid licence URI {}: {e}", l.uri)))?;
            insert.push_str(&format!("<{subject_iri}> dct:license <{}> .\n", l.uri));
        }
    }
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        PREFIX dct: <{DCT}>
        DELETE {{ GRAPH <{REGISTRY_GRAPH}> {{
          <{subject_iri}> ver:attribution ?a .
          <{subject_iri}> dct:license ?l .
        }} }}
        INSERT {{ GRAPH <{REGISTRY_GRAPH}> {{
          {insert}
        }} }}
        WHERE {{
          OPTIONAL {{ GRAPH <{REGISTRY_GRAPH}> {{ <{subject_iri}> ver:attribution ?a }} }}
          OPTIONAL {{ GRAPH <{REGISTRY_GRAPH}> {{ <{subject_iri}> dct:license ?l }} }}
        }}
        "#
    );
    store.update(&q)
}

fn parse_attribution(json: &str) -> Option<ContentAttribution> {
    match serde_json::from_str(json) {
        Ok(a) => Some(a),
        Err(e) => {
            tracing::warn!("registry: unreadable attribution record: {e}");
            None
        }
    }
}

/// The attribution recorded for a registry entry or version record.
pub fn get_attribution(store: &TripleStore, subject_iri: &str) -> Option<ContentAttribution> {
    NamedNode::new(subject_iri).ok()?;
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        SELECT ?a WHERE {{ GRAPH <{REGISTRY_GRAPH}> {{ <{subject_iri}> ver:attribution ?a }} }}
        LIMIT 1
        "#
    );
    if let Ok(QueryResults::Solutions(solutions)) = store.query(&q) {
        if let Some(row) = solutions.flatten().next() {
            let vals: Vec<Option<Term>> = row.values().to_vec();
            return var_str(&vals, 0).and_then(|j| parse_attribution(&j));
        }
    }
    None
}

/// The attribution of every registry entry that has one, keyed by model id —
/// one query for the whole list view.
pub fn model_attributions(
    store: &TripleStore,
) -> std::collections::HashMap<String, ContentAttribution> {
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        SELECT ?m ?a WHERE {{ GRAPH <{REGISTRY_GRAPH}> {{
          ?m a ver:DataModel ; ver:attribution ?a .
        }} }}
        "#
    );
    let mut out = std::collections::HashMap::new();
    if let Ok(QueryResults::Solutions(solutions)) = store.query(&q) {
        for row in solutions.flatten() {
            let vals: Vec<Option<Term>> = row.values().to_vec();
            let (Some(m), Some(json)) = (var_str(&vals, 0), var_str(&vals, 1)) else {
                continue;
            };
            // Same id rule as `list_data_models`: the IRI's last path segment.
            let id = m.rsplit('/').next().unwrap_or(&m).to_string();
            if out.contains_key(&id) {
                continue;
            }
            if let Some(a) = parse_attribution(&json) {
                out.insert(id, a);
            }
        }
    }
    out
}

/// The attribution of each of a model's versions that has one, keyed by
/// version label.
pub fn version_attributions(
    store: &TripleStore,
    base_url: &str,
    data_model_id: &str,
) -> std::collections::HashMap<String, ContentAttribution> {
    let ont_iri = data_model_iri(base_url, data_model_id);
    let mut out = std::collections::HashMap::new();
    if NamedNode::new(ont_iri.as_str()).is_err() {
        return out;
    }
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        PREFIX owl: <{OWL}>
        SELECT ?semver ?a WHERE {{ GRAPH <{REGISTRY_GRAPH}> {{
          ?v ver:dataModel <{ont_iri}> ; owl:versionInfo ?semver ; ver:attribution ?a .
        }} }}
        "#
    );
    if let Ok(QueryResults::Solutions(solutions)) = store.query(&q) {
        for row in solutions.flatten() {
            let vals: Vec<Option<Term>> = row.values().to_vec();
            let (Some(ver), Some(json)) = (var_str(&vals, 0), var_str(&vals, 1)) else {
                continue;
            };
            if out.contains_key(&ver) {
                continue;
            }
            if let Some(a) = parse_attribution(&json) {
                out.insert(ver, a);
            }
        }
    }
    out
}

/// What the vocabulary seeder needs to know about one registry record before
/// it updates it: who created it, its notes, its raw attribution JSON, the
/// marker the seeder writes on its own records ([`set_seeded_by`]) and, for a
/// version, its status, graphs, creation date and the seed check it last
/// recorded ([`set_seed_check`]).
#[derive(Debug, Clone, Default)]
pub struct RecordProvenance {
    pub created_by: Option<String>,
    pub notes: Option<String>,
    pub attribution_json: Option<String>,
    /// The version's status (versions only).
    pub status: Option<VersionStatus>,
    /// SHA-256 of the bundled file the stored copy was last loaded from or
    /// checked against (versions only).
    pub seed_source_sha256: Option<String>,
    /// Digest of the triples the seeder last loaded or found to be exactly
    /// the bundled file's, as stored (versions only).
    pub seed_content_digest: Option<String>,
    /// The `ver:seededBy` marker: which seeder created the record, if one did.
    pub seeded_by: Option<String>,
    /// The version's base graph (versions only).
    pub graph_iri: Option<String>,
    /// The version's sub-graphs (versions only).
    pub sub_graphs: Vec<String>,
    /// The version's `dct:created`, lexical form (versions only).
    pub created_at: Option<String>,
}

/// Provenance of a model entry (`None` when absent) and of each of its
/// versions, keyed by version label. Three queries, whatever the version
/// count.
pub fn record_provenance(
    store: &TripleStore,
    base_url: &str,
    data_model_id: &str,
) -> (
    Option<RecordProvenance>,
    std::collections::HashMap<String, RecordProvenance>,
) {
    let ont_iri = data_model_iri(base_url, data_model_id);
    let mut versions = std::collections::HashMap::new();
    if NamedNode::new(ont_iri.as_str()).is_err() {
        return (None, versions);
    }
    let q_model = format!(
        r#"
        PREFIX ver: <{VER}>
        PREFIX dct: <{DCT}>
        SELECT ?creator ?a ?seeded WHERE {{ GRAPH <{REGISTRY_GRAPH}> {{
          <{ont_iri}> a ver:DataModel .
          OPTIONAL {{ <{ont_iri}> dct:creator ?creator }}
          OPTIONAL {{ <{ont_iri}> ver:attribution ?a }}
          OPTIONAL {{ <{ont_iri}> ver:seededBy ?seeded }}
        }} }}
        "#
    );
    let mut model = None;
    if let Ok(QueryResults::Solutions(solutions)) = store.query(&q_model) {
        if let Some(row) = solutions.flatten().next() {
            let vals: Vec<Option<Term>> = row.values().to_vec();
            model = Some(RecordProvenance {
                created_by: var_str(&vals, 0),
                attribution_json: var_str(&vals, 1),
                seeded_by: var_str(&vals, 2),
                ..RecordProvenance::default()
            });
        }
    }
    let q_versions = format!(
        r#"
        PREFIX ver: <{VER}>
        PREFIX dct: <{DCT}>
        PREFIX owl: <{OWL}>
        PREFIX adms: <{ADMS}>
        SELECT ?semver ?creator ?notes ?a ?status ?sha ?digest ?seeded ?graph ?created
        WHERE {{ GRAPH <{REGISTRY_GRAPH}> {{
          ?v ver:dataModel <{ont_iri}> ; owl:versionInfo ?semver .
          OPTIONAL {{ ?v dct:creator ?creator }}
          OPTIONAL {{ ?v adms:versionNotes ?notes }}
          OPTIONAL {{ ?v ver:attribution ?a }}
          OPTIONAL {{ ?v ver:status ?status }}
          OPTIONAL {{ ?v ver:seedSourceSha256 ?sha }}
          OPTIONAL {{ ?v ver:seedContentDigest ?digest }}
          OPTIONAL {{ ?v ver:seededBy ?seeded }}
          OPTIONAL {{ ?v ver:graphIri ?graph }}
          OPTIONAL {{ ?v dct:created ?created }}
        }} }}
        "#
    );
    if let Ok(QueryResults::Solutions(solutions)) = store.query(&q_versions) {
        for row in solutions.flatten() {
            let vals: Vec<Option<Term>> = row.values().to_vec();
            let Some(ver) = var_str(&vals, 0) else {
                continue;
            };
            versions.entry(ver).or_insert_with(|| RecordProvenance {
                created_by: var_str(&vals, 1),
                notes: var_str(&vals, 2),
                attribution_json: var_str(&vals, 3),
                status: var_str(&vals, 4).and_then(|s| VersionStatus::from_str(&s)),
                seed_source_sha256: var_str(&vals, 5),
                seed_content_digest: var_str(&vals, 6),
                seeded_by: var_str(&vals, 7),
                graph_iri: var_str(&vals, 8),
                created_at: var_str(&vals, 9),
                sub_graphs: Vec::new(),
            });
        }
    }
    let q_sub_graphs = format!(
        r#"
        PREFIX ver: <{VER}>
        PREFIX owl: <{OWL}>
        SELECT ?semver ?g WHERE {{ GRAPH <{REGISTRY_GRAPH}> {{
          ?v ver:dataModel <{ont_iri}> ; owl:versionInfo ?semver ; ver:subGraph ?g .
        }} }}
        "#
    );
    if let Ok(QueryResults::Solutions(solutions)) = store.query(&q_sub_graphs) {
        for row in solutions.flatten() {
            let vals: Vec<Option<Term>> = row.values().to_vec();
            let (Some(ver), Some(g)) = (var_str(&vals, 0), var_str(&vals, 1)) else {
                continue;
            };
            if let Some(p) = versions.get_mut(&ver) {
                if !p.sub_graphs.contains(&g) {
                    p.sub_graphs.push(g);
                }
            }
        }
    }
    (model, versions)
}

/// Record which seeder created a registry entry or version record (the
/// `ver:seededBy` marker), replacing any earlier marker. Only the vocabulary
/// seeder writes it, on records it creates or has proven to be its own; the
/// seeder touches no record without it.
pub fn set_seeded_by(
    store: &TripleStore,
    subject_iri: &str,
    marker: &str,
) -> Result<(), crate::store::engine::StoreError> {
    use crate::store::engine::StoreError;
    NamedNode::new(subject_iri)
        .map_err(|e| StoreError::Parse(format!("invalid registry IRI {subject_iri}: {e}")))?;
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        DELETE {{ GRAPH <{REGISTRY_GRAPH}> {{ <{subject_iri}> ver:seededBy ?m }} }}
        INSERT {{ GRAPH <{REGISTRY_GRAPH}> {{ <{subject_iri}> ver:seededBy "{marker}" }} }}
        WHERE {{ OPTIONAL {{ GRAPH <{REGISTRY_GRAPH}> {{ <{subject_iri}> ver:seededBy ?m }} }} }}
        "#,
        marker = crate::store::escape_sparql_literal(marker),
    );
    store.update(&q)
}

/// The raw JSON of the attribution recorded for a registry entry or version
/// record.
pub fn attribution_json(store: &TripleStore, subject_iri: &str) -> Option<String> {
    NamedNode::new(subject_iri).ok()?;
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        SELECT ?a WHERE {{ GRAPH <{REGISTRY_GRAPH}> {{ <{subject_iri}> ver:attribution ?a }} }}
        LIMIT 1
        "#
    );
    if let Ok(QueryResults::Solutions(solutions)) = store.query(&q) {
        if let Some(row) = solutions.flatten().next() {
            let vals: Vec<Option<Term>> = row.values().to_vec();
            return var_str(&vals, 0);
        }
    }
    None
}

/// Replace the attribution of a registry entry or version record, but only if
/// it still is `expected` (its raw JSON, `None` for no record): a compare and
/// set in one update, so a concurrent writer (a PATCH or a direct write that
/// just marked the record as possibly modified) is never overwritten with an
/// older view. Returns whether the record now holds `attribution`.
pub fn replace_attribution_if(
    store: &TripleStore,
    subject_iri: &str,
    expected: Option<&str>,
    attribution: Option<&ContentAttribution>,
) -> Result<bool, crate::store::engine::StoreError> {
    use crate::store::engine::StoreError;
    NamedNode::new(subject_iri)
        .map_err(|e| StoreError::Parse(format!("invalid registry IRI {subject_iri}: {e}")))?;
    let lit = crate::store::escape_sparql_literal;
    let new_json = match attribution {
        Some(a) => Some(
            serde_json::to_string(a)
                .map_err(|e| StoreError::Parse(format!("attribution JSON: {e}")))?,
        ),
        None => None,
    };
    let mut insert = String::new();
    if let (Some(a), Some(json)) = (attribution, new_json.as_deref()) {
        insert.push_str(&format!(
            "<{subject_iri}> ver:attribution \"{}\" .\n",
            lit(json)
        ));
        for l in &a.licenses {
            NamedNode::new(l.uri.as_str())
                .map_err(|e| StoreError::Parse(format!("invalid licence URI {}: {e}", l.uri)))?;
            insert.push_str(&format!("<{subject_iri}> dct:license <{}> .\n", l.uri));
        }
    }
    let condition = match expected {
        Some(old) => format!(
            "GRAPH <{REGISTRY_GRAPH}> {{ <{subject_iri}> ver:attribution ?a }} \
             FILTER(sameTerm(?a, \"{}\"))",
            lit(old)
        ),
        None => format!(
            "FILTER NOT EXISTS {{ GRAPH <{REGISTRY_GRAPH}> {{ <{subject_iri}> ver:attribution ?any }} }}"
        ),
    };
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        PREFIX dct: <{DCT}>
        DELETE {{ GRAPH <{REGISTRY_GRAPH}> {{
          <{subject_iri}> ver:attribution ?a .
          <{subject_iri}> dct:license ?l .
        }} }}
        INSERT {{ GRAPH <{REGISTRY_GRAPH}> {{
          {insert}
        }} }}
        WHERE {{
          {condition}
          OPTIONAL {{ GRAPH <{REGISTRY_GRAPH}> {{ <{subject_iri}> dct:license ?l }} }}
        }}
        "#
    );
    store.update(&q)?;
    Ok(attribution_json(store, subject_iri) == new_json)
}

/// Mark a version record whose content has just been, or is about to be,
/// changed in place as possibly modified: a record that called its content
/// unchanged now says it is not, with `stored_copy` saying why. Retries its
/// compare and set so a concurrent update of the record is neither lost nor
/// overwritten. A record that already says possibly modified is left alone.
pub fn mark_possibly_modified(
    store: &TripleStore,
    record_iri: &str,
    stored_copy: impl Fn(&ContentAttribution) -> String,
) -> Result<(), crate::store::engine::StoreError> {
    for _ in 0..5 {
        let Some(json) = attribution_json(store, record_iri) else {
            return Ok(());
        };
        let Some(mut a) = parse_attribution(&json) else {
            return Ok(());
        };
        if !a.unchanged {
            return Ok(());
        }
        a.unchanged = false;
        a.stored_copy = stored_copy(&a);
        if replace_attribution_if(store, record_iri, Some(&json), Some(&a))? {
            return Ok(());
        }
    }
    Err(crate::store::engine::StoreError::Parse(format!(
        "the licence record of {record_iri} kept changing; it could not be marked as possibly \
         modified"
    )))
}

/// A registered model version whose content a graph is part of, and the
/// licence record of that version.
#[derive(Debug, Clone)]
pub struct AttributedVersion {
    pub data_model_id: String,
    pub version: String,
    /// The version record's IRI.
    pub record_iri: String,
    pub attribution: ContentAttribution,
}

/// The registered version whose content `graph_iri` is, when that version has
/// a licence record: one registry query. A graph named like a version
/// (`{base}/data-model/{id}/version/{ver}`, or a graph under it) is looked up
/// by that version's record; any other graph by the version records that list
/// it as their base graph or a sub-graph (a seed bundle's graphs). `None` for
/// a graph no attributed version holds.
pub fn attributed_version_of_graph(
    store: &TripleStore,
    base_url: &str,
    graph_iri: &str,
) -> Option<AttributedVersion> {
    NamedNode::new(graph_iri).ok()?;
    let conventional = graph_iri
        .strip_prefix(&format!("{base_url}/data-model/"))
        .and_then(|rest| rest.split_once("/version/"))
        .and_then(|(id, tail)| {
            let version = tail.split('/').next().unwrap_or_default();
            let ok = !id.is_empty()
                && !id.contains('/')
                && crate::data_models::version_iri::validate_version(version).is_ok();
            ok.then(|| (id.to_string(), version.to_string()))
        });
    if let Some((id, version)) = conventional {
        let record_iri = version_record_iri(base_url, &id, &version);
        NamedNode::new(record_iri.as_str()).ok()?;
        let q = format!(
            r#"
            PREFIX ver: <{VER}>
            SELECT ?a WHERE {{ GRAPH <{REGISTRY_GRAPH}> {{
              <{record_iri}> ver:dataModel ?m ; ver:attribution ?a .
            }} }} LIMIT 1
            "#
        );
        if let Ok(QueryResults::Solutions(solutions)) = store.query(&q) {
            if let Some(row) = solutions.flatten().next() {
                let vals: Vec<Option<Term>> = row.values().to_vec();
                let attribution = var_str(&vals, 0).and_then(|j| parse_attribution(&j))?;
                return Some(AttributedVersion {
                    data_model_id: id,
                    version,
                    record_iri,
                    attribution,
                });
            }
        }
        return None;
    }
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        PREFIX owl: <{OWL}>
        SELECT ?v ?m ?semver ?a WHERE {{ GRAPH <{REGISTRY_GRAPH}> {{
          {{ ?v ver:graphIri <{graph_iri}> }} UNION {{ ?v ver:subGraph <{graph_iri}> }}
          ?v ver:attribution ?a ; ver:dataModel ?m ; owl:versionInfo ?semver .
        }} }} LIMIT 1
        "#
    );
    if let Ok(QueryResults::Solutions(solutions)) = store.query(&q) {
        if let Some(row) = solutions.flatten().next() {
            let vals: Vec<Option<Term>> = row.values().to_vec();
            let record_iri = var_str(&vals, 0)?;
            let model = var_str(&vals, 1)?;
            let version = var_str(&vals, 2)?;
            let attribution = var_str(&vals, 3).and_then(|j| parse_attribution(&j))?;
            return Some(AttributedVersion {
                data_model_id: model.rsplit('/').next().unwrap_or(&model).to_string(),
                version,
                record_iri,
                attribution,
            });
        }
    }
    None
}

/// A version record whose licence record calls its content unchanged and
/// which recorded a digest of that content when it was checked
/// ([`set_seed_check`]).
#[derive(Debug, Clone)]
pub struct CheckedCopy {
    pub record_iri: String,
    pub graph_iri: String,
    pub sub_graphs: Vec<String>,
    pub content_digest: String,
}

/// Every version record that calls its content unchanged and has a recorded
/// content digest: the copies whose stored graphs a check vouched for.
pub fn checked_copies(store: &TripleStore) -> Vec<CheckedCopy> {
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        SELECT ?v ?g ?d ?a WHERE {{ GRAPH <{REGISTRY_GRAPH}> {{
          ?v ver:seedContentDigest ?d ; ver:attribution ?a ; ver:graphIri ?g .
        }} }}
        "#
    );
    let mut out: Vec<CheckedCopy> = Vec::new();
    if let Ok(QueryResults::Solutions(solutions)) = store.query(&q) {
        for row in solutions.flatten() {
            let vals: Vec<Option<Term>> = row.values().to_vec();
            let (Some(v), Some(g), Some(d), Some(json)) = (
                var_str(&vals, 0),
                var_str(&vals, 1),
                var_str(&vals, 2),
                var_str(&vals, 3),
            ) else {
                continue;
            };
            if out.iter().any(|c| c.record_iri == v) {
                continue;
            }
            if !parse_attribution(&json).is_some_and(|a| a.unchanged) {
                continue;
            }
            let sub_graphs = get_sub_graphs(store, &v);
            out.push(CheckedCopy {
                record_iri: v,
                graph_iri: g,
                sub_graphs,
                content_digest: d,
            });
        }
    }
    out
}

/// Record the seeder's check of a seeded version's stored copy: the SHA-256 of
/// the bundled file it was checked against and, when the copy was found to be
/// (or was just loaded as) exactly that file's triples, the digest of those
/// triples as stored. With `content_digest` `None` an earlier digest stays:
/// it still describes the seeder's own last content, which is what a later
/// boot needs to tell that content from an edit.
pub fn set_seed_check(
    store: &TripleStore,
    version_iri: &str,
    source_sha256: &str,
    content_digest: Option<&str>,
) -> Result<(), crate::store::engine::StoreError> {
    use crate::store::engine::StoreError;
    NamedNode::new(version_iri)
        .map_err(|e| StoreError::Parse(format!("invalid registry IRI {version_iri}: {e}")))?;
    let lit = crate::store::escape_sparql_literal;
    let (del_digest, ins_digest, where_digest) = match content_digest {
        Some(d) => (
            format!("<{version_iri}> ver:seedContentDigest ?d ."),
            format!("<{version_iri}> ver:seedContentDigest \"{}\" .", lit(d)),
            format!(
                "OPTIONAL {{ GRAPH <{REGISTRY_GRAPH}> {{ <{version_iri}> ver:seedContentDigest ?d }} }}"
            ),
        ),
        None => (String::new(), String::new(), String::new()),
    };
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        DELETE {{ GRAPH <{REGISTRY_GRAPH}> {{
          <{version_iri}> ver:seedSourceSha256 ?s .
          {del_digest}
        }} }}
        INSERT {{ GRAPH <{REGISTRY_GRAPH}> {{
          <{version_iri}> ver:seedSourceSha256 "{sha}" .
          {ins_digest}
        }} }}
        WHERE {{
          OPTIONAL {{ GRAPH <{REGISTRY_GRAPH}> {{ <{version_iri}> ver:seedSourceSha256 ?s }} }}
          {where_digest}
        }}
        "#,
        sha = lit(source_sha256),
    );
    store.update(&q)
}

/// The licence record that makes entry `data_model_id` hold content whose
/// licence allows no altered copies (IMBOR): the entry's own record, or any of
/// its versions'. Every path that would create, change or publish content in
/// such an entry must refuse (see `handlers`).
pub fn no_derivatives_attribution(
    store: &TripleStore,
    base_url: &str,
    data_model_id: &str,
) -> Option<ContentAttribution> {
    get_attribution(store, &data_model_iri(base_url, data_model_id))
        .filter(|a| a.no_derivatives)
        .or_else(|| {
            version_attributions(store, base_url, data_model_id)
                .into_values()
                .find(|a| a.no_derivatives)
        })
}

/// The attribution of each entry's latest published version, keyed by model
/// id: the record of the content an entry serves as its latest. One query.
pub fn latest_published_attributions(
    store: &TripleStore,
) -> std::collections::HashMap<String, ContentAttribution> {
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        SELECT ?m ?a WHERE {{ GRAPH <{REGISTRY_GRAPH}> {{
          ?m a ver:DataModel ; ver:latestPublished ?v .
          ?v ver:attribution ?a .
        }} }}
        "#
    );
    let mut out = std::collections::HashMap::new();
    if let Ok(QueryResults::Solutions(solutions)) = store.query(&q) {
        for row in solutions.flatten() {
            let vals: Vec<Option<Term>> = row.values().to_vec();
            let (Some(m), Some(json)) = (var_str(&vals, 0), var_str(&vals, 1)) else {
                continue;
            };
            let id = m.rsplit('/').next().unwrap_or(&m).to_string();
            if out.contains_key(&id) {
                continue;
            }
            if let Some(a) = parse_attribution(&json) {
                out.insert(id, a);
            }
        }
    }
    out
}

/// A graph of a published registry version, with the visibility of the entry
/// that holds it: what decides who may read the graph
/// ([`crate::auth::db::AuthDb::can_access_ontology`] over `is_public`,
/// `owner_type`, `owner_id`), exactly as `GET /api/models/:id/versions/:v/data`
/// decides who it serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedVersionGraph {
    pub graph_iri: String,
    pub is_public: bool,
    pub owner_type: Option<String>,
    pub owner_id: Option<String>,
}

/// The base graph and sub-graphs of every *published* version in the
/// registry, each with its entry's visibility: one registry query. This is
/// what the accessible-graph set adds for a principal, so a published model
/// reads the same over `/sparql` and the Graph Store as through the
/// data-model API. `None` when the registry query fails: the caller then
/// adds nothing (fail closed), rather than guessing.
pub fn published_version_graphs(store: &TripleStore) -> Option<Vec<PublishedVersionGraph>> {
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        SELECT ?g ?isPublic ?ownerType ?ownerId WHERE {{ GRAPH <{REGISTRY_GRAPH}> {{
          ?m a ver:DataModel .
          OPTIONAL {{ ?m ver:isPublic ?isPublic }}
          OPTIONAL {{ ?m ver:ownerType ?ownerType }}
          OPTIONAL {{ ?m ver:ownerId ?ownerId }}
          ?v ver:dataModel ?m ; ver:status "{published}" .
          {{ ?v ver:graphIri ?g }} UNION {{ ?v ver:subGraph ?g }}
        }} }}
        "#,
        published = VersionStatus::Published.as_str(),
    );
    let QueryResults::Solutions(solutions) = store.query(&q).ok()? else {
        return None;
    };
    let mut out = Vec::new();
    for row in solutions {
        let row = row.ok()?;
        let vals: Vec<Option<Term>> = row.values().to_vec();
        let Some(graph_iri) = var_str(&vals, 0) else {
            continue;
        };
        out.push(PublishedVersionGraph {
            graph_iri,
            is_public: var_str(&vals, 1)
                .map(|v| v == "true" || v == "1")
                .unwrap_or(false),
            owner_type: var_str(&vals, 2),
            owner_id: var_str(&vals, 3),
        });
    }
    Some(out)
}

/// Whether a version record in the registry names `graph_iri` as its base
/// graph (`ver:graphIri`) or as one of its sub-graphs (`ver:subGraph`), with
/// or without a licence record: one registry query. Operations that are not
/// the registry's own (a dataset attaching, detaching or deleting graphs) must
/// leave such a graph alone.
///
/// Fails closed: a graph name that is not a valid IRI, or a registry query
/// that errors, counts as held, so a caller never deletes or claims a graph
/// it could not rule out.
pub fn graph_held_by_version(store: &TripleStore, graph_iri: &str) -> bool {
    graph_held_by_version_checked(store, graph_iri).unwrap_or(true)
}

/// Every graph some version record names as its base graph (`ver:graphIri`)
/// or a sub-graph (`ver:subGraph`), whatever the version's status: one
/// registry query, for a sweep over many graphs where
/// [`graph_held_by_version_checked`] would cost one query each. `None` when
/// the registry query fails, so the caller changes nothing.
pub fn version_held_graphs(store: &TripleStore) -> Option<std::collections::HashSet<String>> {
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        SELECT DISTINCT ?g WHERE {{ GRAPH <{REGISTRY_GRAPH}> {{
          {{ ?v ver:graphIri ?g }} UNION {{ ?v ver:subGraph ?g }}
        }} }}
        "#
    );
    let QueryResults::Solutions(solutions) = store.query(&q).ok()? else {
        return None;
    };
    let mut out = std::collections::HashSet::new();
    for row in solutions {
        let vals: Vec<Option<Term>> = row.ok()?.values().to_vec();
        if let Some(g) = var_str(&vals, 0) {
            out.insert(g);
        }
    }
    Some(out)
}

/// [`graph_held_by_version`] without the fail-closed default: `None` when the
/// name is not a valid IRI or the registry query fails. For a caller that
/// removes something when a graph IS held (a cleanup), where a lookup that
/// could not answer must change nothing.
pub fn graph_held_by_version_checked(store: &TripleStore, graph_iri: &str) -> Option<bool> {
    NamedNode::new(graph_iri).ok()?;
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        ASK {{ GRAPH <{REGISTRY_GRAPH}> {{
          {{ ?v ver:graphIri <{graph_iri}> }} UNION {{ ?v ver:subGraph <{graph_iri}> }}
        }} }}
        "#
    );
    match store.query(&q) {
        Ok(QueryResults::Boolean(held)) => Some(held),
        _ => None,
    }
}

/// The graphs holding the content of the version whose base graph is
/// `graph_iri`, base graph first: `Some` only when that version lists
/// sub-graphs other than the base graph itself.
///
/// A version stored as several graphs keeps its triples in its sub-graphs; the
/// base graph, the one the registry and every link names the version by, may
/// hold none. A reader handed the base graph has to read these instead.
/// `None` for any other graph (a sub-graph, a dataset graph, an unknown IRI)
/// and when the registry query fails: the caller then reads the graph it was
/// given, as before.
pub fn version_content_graphs(store: &TripleStore, graph_iri: &str) -> Option<Vec<String>> {
    NamedNode::new(graph_iri).ok()?;
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        SELECT DISTINCT ?g WHERE {{ GRAPH <{REGISTRY_GRAPH}> {{
          ?v ver:graphIri <{graph_iri}> ; ver:subGraph ?g .
        }} }}
        "#
    );
    let QueryResults::Solutions(solutions) = store.query(&q).ok()? else {
        return None;
    };
    let mut subs = Vec::new();
    for row in solutions {
        let vals: Vec<Option<Term>> = row.ok()?.values().to_vec();
        if let Some(g) = var_str(&vals, 0) {
            if g != graph_iri {
                subs.push(g);
            }
        }
    }
    if subs.is_empty() {
        return None;
    }
    subs.sort();
    Some(super::content_digest::version_graphs(graph_iri, &subs))
}

/// A version of a registry entry, as the place a graph belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphVersion {
    /// The graph asked about: the version's base graph or one of its sub-graphs.
    pub graph: String,
    pub model_id: String,
    pub title: String,
    pub kind: Option<String>,
    pub version: String,
    pub status: String,
    /// Whether this is the entry's latest published version.
    pub latest_published: bool,
}

/// The versions that name any of `graphs` as their base graph or a sub-graph:
/// one registry query for the whole list. Graph names that are not valid IRIs
/// are left out. `None` when the registry query fails.
pub fn versions_of_graphs(store: &TripleStore, graphs: &[String]) -> Option<Vec<GraphVersion>> {
    let values: Vec<String> = graphs
        .iter()
        .filter(|g| NamedNode::new(g.as_str()).is_ok())
        .map(|g| format!("<{g}>"))
        .collect();
    if values.is_empty() {
        return Some(Vec::new());
    }
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        PREFIX dct: <{DCT}>
        PREFIX owl: <{OWL}>
        SELECT ?g ?m ?title ?kind ?semver ?status ?v ?latest WHERE {{ GRAPH <{REGISTRY_GRAPH}> {{
          VALUES ?g {{ {values} }}
          {{ ?v ver:graphIri ?g }} UNION {{ ?v ver:subGraph ?g }}
          ?v ver:dataModel ?m ; owl:versionInfo ?semver ; ver:status ?status .
          ?m dct:title ?title .
          OPTIONAL {{ ?m ver:kind ?kind }}
          OPTIONAL {{ ?m ver:latestPublished ?latest }}
        }} }}
        "#,
        values = values.join(" "),
    );
    let QueryResults::Solutions(solutions) = store.query(&q).ok()? else {
        return None;
    };
    let mut out: Vec<GraphVersion> = Vec::new();
    for row in solutions {
        let vals: Vec<Option<Term>> = row.ok()?.values().to_vec();
        let (Some(graph), Some(model), Some(title), Some(version), Some(status)) = (
            var_str(&vals, 0),
            var_str(&vals, 1),
            var_str(&vals, 2),
            var_str(&vals, 4),
            var_str(&vals, 5),
        ) else {
            continue;
        };
        let model_id = model.rsplit('/').next().unwrap_or(&model).to_string();
        let latest_published = match (var_str(&vals, 6), var_str(&vals, 7)) {
            (Some(v), Some(latest)) => v == latest,
            _ => false,
        };
        let entry = GraphVersion {
            graph,
            model_id,
            title,
            kind: var_str(&vals, 3),
            version,
            status,
            latest_published,
        };
        // A title in two languages fans the rows out; one per graph and version.
        if !out.iter().any(|e| {
            e.graph == entry.graph && e.model_id == entry.model_id && e.version == entry.version
        }) {
            out.push(entry);
        }
    }
    Some(out)
}

/// The id of a registry entry holding `graph_iri`: the entry a version graph
/// `{base}/data-model/{id}/version/{ver}` (or a graph under it) is named
/// after, else the entry of a version record naming it as its base graph or
/// a sub-graph. `None` when no entry holds it or the lookup fails.
pub fn data_model_holding_graph(
    store: &TripleStore,
    base_url: &str,
    graph_iri: &str,
) -> Option<String> {
    NamedNode::new(graph_iri).ok()?;
    let conventional = graph_iri
        .strip_prefix(&format!("{}/data-model/", base_url.trim_end_matches('/')))
        .and_then(|rest| rest.split_once("/version/"))
        .map(|(id, _)| id)
        .filter(|id| !id.is_empty() && !id.contains('/'));
    if let Some(id) = conventional {
        return Some(id.to_string());
    }
    let q = format!(
        r#"
        PREFIX ver: <{VER}>
        SELECT ?m WHERE {{ GRAPH <{REGISTRY_GRAPH}> {{
          {{ ?v ver:graphIri <{graph_iri}> }} UNION {{ ?v ver:subGraph <{graph_iri}> }}
          ?v ver:dataModel ?m .
        }} }} LIMIT 1
        "#
    );
    if let Ok(QueryResults::Solutions(solutions)) = store.query(&q) {
        if let Some(row) = solutions.flatten().next() {
            let vals: Vec<Option<Term>> = row.values().to_vec();
            let model = var_str(&vals, 0)?;
            return Some(model.rsplit('/').next().unwrap_or(&model).to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "http://localhost:7878";

    fn seed_one(store: &TripleStore, id: &str, created: &str) {
        insert_data_model(
            store,
            BASE,
            id,
            "Good Relations",
            "http://purl.org/goodrelations/v1#",
            None,
            true,
            None,
            None,
            None,
            created,
        )
        .unwrap();
    }

    fn version(id: &str, version: &str, notes: Option<&str>) -> DataModelVersion {
        DataModelVersion {
            data_model_id: id.into(),
            version: version.into(),
            status: VersionStatus::Draft,
            graph_iri: format!("{BASE}/data-model/{id}/version/{version}"),
            sub_graphs: Vec::new(),
            created_at: "2026-01-01T00:00:00Z".into(),
            created_by: None,
            derived_from: None,
            notes: notes.map(str::to_string),
            branch: None,
            sub_graph_status: Vec::new(),
        }
    }

    /// Text with line breaks, quotes, backslashes, tabs and other control
    /// characters round-trips through every registry write that takes free
    /// text. A raw line break is not allowed in a SPARQL string literal, and
    /// the registry wrote those unescaped: such a title, description or notes
    /// was refused.
    #[test]
    fn multi_line_text_round_trips_through_the_registry() {
        const TEXT: &str = "First line.\nSecond \"quoted\" line,\r\nwith a\ttab, a \\ and a \u{1}.";
        let store = TripleStore::in_memory().unwrap();
        insert_data_model(
            &store,
            BASE,
            "m",
            TEXT,
            "http://example.org/m#",
            Some(TEXT),
            false,
            Some("user"),
            Some("u\"1"),
            None,
            "2026-01-01T00:00:00Z",
        )
        .unwrap();
        let m = get_data_model(&store, BASE, "m").expect("entry");
        assert_eq!(m.title, TEXT);
        assert_eq!(m.description.as_deref(), Some(TEXT));
        assert_eq!(m.owner_id.as_deref(), Some("u\"1"));

        let other = "Replaced\ntext";
        update_data_model(
            &store,
            BASE,
            "m",
            Some(other),
            None,
            Some(other),
            None,
            None,
            None,
        )
        .unwrap();
        let m = get_data_model(&store, BASE, "m").expect("entry");
        assert_eq!(m.title, other);
        assert_eq!(m.description.as_deref(), Some(other));

        insert_version(&store, BASE, &version("m", "1.0.0", Some(TEXT))).unwrap();
        let notes = |s: &TripleStore| get_version(s, BASE, "m", "1.0.0").unwrap().notes;
        assert_eq!(notes(&store).as_deref(), Some(TEXT));
        update_version_notes(&store, BASE, "m", "1.0.0", Some("New\nnotes")).unwrap();
        assert_eq!(notes(&store).as_deref(), Some("New\nnotes"));
        update_version_notes(&store, BASE, "m", "1.0.0", None).unwrap();
        assert_eq!(notes(&store), None);
    }

    /// The delete and the insert of a replacement are one update: when it is
    /// refused, the old value is still there. (They were two, and a refused
    /// insert left the version without notes.)
    #[test]
    fn a_refused_replacement_keeps_the_old_value() {
        let store = TripleStore::in_memory().unwrap();
        seed_one(&store, "gr", "2026-07-24T13:06:28Z");
        insert_version(&store, BASE, &version("gr", "1.0.0", Some("Old notes"))).unwrap();
        let ver_iri = format!("{BASE}/data-model/gr/version/1.0.0");

        // A value that is no SPARQL term: the whole update is refused.
        let refused = replace_registry_value(
            &ver_iri,
            &format!("<{ADMS}versionNotes>"),
            Some("\"raw\nbreak\"@en"),
        );
        assert!(store.update(&refused).is_err());
        let v = get_version(&store, BASE, "gr", "1.0.0").unwrap();
        assert_eq!(v.notes.as_deref(), Some("Old notes"));
    }

    /// A registry entry carrying a second value for one of the OPTIONAL
    /// properties must still list as exactly one model. Without the guard the
    /// SELECT fans out into a row per combination, the API hands the registry
    /// page two records with the same `id`, and its keyed list aborts mid-render
    /// — the symptom being a page stuck on "Loading models…" forever.
    #[test]
    fn a_second_created_date_does_not_duplicate_the_model() {
        let store = TripleStore::in_memory().unwrap();
        seed_one(&store, "gr", "2026-07-24T13:06:28Z");

        // Exactly what an interrupted re-register leaves behind: every other
        // triple is identical (RDF set semantics collapse them), only the fresh
        // timestamp survives alongside the original.
        store
            .update(&format!(
                r#"INSERT DATA {{ GRAPH <{REGISTRY_GRAPH}> {{
                     <{BASE}/data-model/gr> <{DCT}created> "2026-07-29T12:39:19Z"^^<{XSD}dateTime> .
                   }} }}"#
            ))
            .unwrap();

        let records = list_data_models(&store);
        assert_eq!(
            records.len(),
            1,
            "one registry entry must list once, got {:?}",
            records.iter().map(|r| &r.id).collect::<Vec<_>>()
        );
        assert_eq!(records[0].id, "gr");
    }

    /// The context listing resolves each model's latest PUBLISHED graph in one
    /// pass — that graph IRI is what lets the chat target the right graph for
    /// "what classes does model X define" instead of guessing an instance graph.
    #[test]
    fn context_listing_carries_the_published_graph() {
        let store = TripleStore::in_memory().unwrap();
        seed_one(&store, "gr", "2026-07-24T13:06:28Z");
        set_data_model_kind(&store, BASE, "gr", RegistryKind::Vocabulary).unwrap();

        // No published version yet: the entry lists with no graph.
        let entries = list_models_for_context(&store);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].title, "Good Relations");
        assert!(entries[0].graph_iri.is_none());
        assert!(entries[0].is_public);

        let ver = DataModelVersion {
            data_model_id: "gr".into(),
            version: "1.2.0".into(),
            status: VersionStatus::Published,
            graph_iri: "http://purl.org/goodrelations/v1".into(),
            sub_graphs: Vec::new(),
            created_at: "2026-07-24T13:06:28Z".into(),
            created_by: None,
            derived_from: None,
            notes: None,
            branch: None,
            sub_graph_status: Vec::new(),
        };
        insert_version(&store, BASE, &ver).unwrap();
        update_latest_published(&store, BASE, "gr", "1.2.0").unwrap();

        let entries = list_models_for_context(&store);
        assert_eq!(entries.len(), 1, "still one entry per model");
        let e = &entries[0];
        assert_eq!(
            e.graph_iri.as_deref(),
            Some("http://purl.org/goodrelations/v1")
        );
        assert_eq!(e.version.as_deref(), Some("1.2.0"));
        assert_eq!(e.kind, RegistryKind::Vocabulary);
        assert_eq!(e.namespace, "http://purl.org/goodrelations/v1#");
        assert!(e.draft_graph_iri.is_none(), "no draft yet");

        // A newer draft rides along without displacing the published graph.
        let draft = DataModelVersion {
            data_model_id: "gr".into(),
            version: "1.3.0".into(),
            status: VersionStatus::Draft,
            graph_iri: "urn:draft:gr-1.3.0".into(),
            sub_graphs: Vec::new(),
            created_at: "2026-07-25T09:00:00Z".into(),
            created_by: None,
            derived_from: None,
            notes: None,
            branch: None,
            sub_graph_status: Vec::new(),
        };
        insert_version(&store, BASE, &draft).unwrap();
        update_latest_draft(&store, BASE, "gr", "1.3.0").unwrap();
        let e = &list_models_for_context(&store)[0];
        assert_eq!(
            e.graph_iri.as_deref(),
            Some("http://purl.org/goodrelations/v1"),
            "published stays"
        );
        assert_eq!(e.draft_graph_iri.as_deref(), Some("urn:draft:gr-1.3.0"));
        assert_eq!(e.draft_version.as_deref(), Some("1.3.0"));
    }

    /// The ordinary case keeps listing every distinct model.
    #[test]
    fn lists_each_distinct_model_once() {
        let store = TripleStore::in_memory().unwrap();
        seed_one(&store, "gr", "2026-07-24T13:06:28Z");
        seed_one(&store, "prov", "2026-07-24T13:06:29Z");

        let mut ids: Vec<String> = list_data_models(&store).into_iter().map(|r| r.id).collect();
        ids.sort();
        assert_eq!(ids, vec!["gr".to_string(), "prov".to_string()]);
    }
}
