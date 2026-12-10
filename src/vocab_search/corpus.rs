//! Term extraction for the vocabulary search index.
//!
//! Two corpora feed the index:
//!
//! * **LOV corpus** — a `lov.nq.gz` N-Quads dump (one named graph per
//!   vocabulary).  Located via `OTS_VOCAB_CORPUS_PATH`, `{data_dir}/vocab/`, or
//!   the image-baked `assets/vocab/` copy; optionally downloaded once at boot
//!   (`OTS_VOCAB_CORPUS_URL`, sha256-verified) when absent.  The image-baked copy
//!   is filtered to the vocabularies this project may redistribute
//!   (`assets/vocab/lov-redistributable.txt`); the full dump an operator
//!   downloads or mounts also holds vocabularies whose licence does not
//!   allow that.  [`corpus_graphs`] tells the catalog which vocabularies the
//!   corpus in use holds (all of them installable, the others privately), but
//!   the term index takes only the redistributable ones: its labels and
//!   definitions are served to anyone.  Only the vocabulary graphs are read —
//!   LOV's metadata graph is not needed at runtime (the catalog is
//!   embedded).  Missing corpus is a supported degraded mode: term search
//!   then covers platform vocabularies only.
//! * **Platform vocabularies** — the latest published version graphs of every
//!   *public* model/vocabulary registry entry, read directly from the store
//!   (version graphs are not visible through `/sparql`; direct reads are the
//!   sanctioned path).
//!
//! Extraction mirrors the LOV indexer ("vocidex"): one document per term
//! defined in the vocabulary's namespace, typed class / property / datatype /
//! instance, with primary labels (rdfs:label, skos:prefLabel, dcterms/dc
//! title) and secondary text (comments, descriptions, altLabels,
//! definitions) kept per document.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use oxigraph::io::{RdfFormat, RdfParser};
use oxigraph::model::{GraphName, NamedNode, Quad, Term};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::data_models::models::DataModelRecord;
use crate::data_models::registry;
use crate::store::TripleStore;

use super::catalog::VocabCatalog;

// ─── Corpus location / download ──────────────────────────────────────────────

/// Pinned source for the optional first-boot corpus download: the Internet
/// Archive snapshot of the official LOV dump (the live host is unreliable —
/// the whole reason this service exists).
pub const DEFAULT_CORPUS_URL: &str =
    "https://web.archive.org/web/20251218081818id_/https://lov.linkeddata.es/lov.nq.gz";
pub const DEFAULT_CORPUS_SHA256: &str =
    "7b5522b4f86d642d7e48df289f3d3330898e9aa021cc4d4ef0ad38f0f039c233";

/// Candidate corpus locations, in order.
pub fn corpus_candidates(data_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(p) = crate::config::VOCAB_CORPUS_PATH.get() {
        out.push(p);
    }
    out.push(data_dir.join("vocab").join("lov.nq.gz"));
    out.push(PathBuf::from("assets/vocab/lov.nq.gz"));
    out
}

/// Find an existing corpus file.
pub fn find_corpus(data_dir: &Path) -> Option<PathBuf> {
    corpus_candidates(data_dir)
        .into_iter()
        .find(|p| p.is_file())
}

/// Download the corpus to `{data_dir}/vocab/lov.nq.gz` if configured.
///
/// Returns the corpus path when available afterwards. `OTS_OFFLINE` (on in
/// production) disables the download; a custom `OTS_VOCAB_CORPUS_URL` skips
/// checksum verification unless `OTS_VOCAB_CORPUS_SHA256` is provided.
pub async fn ensure_corpus(data_dir: &Path) -> Option<PathBuf> {
    if let Some(existing) = find_corpus(data_dir) {
        return Some(existing);
    }
    if crate::config::OFFLINE.get() {
        info!("LOV corpus not present and OTS_OFFLINE is on: not downloading it");
        return None;
    }
    let url = crate::config::VOCAB_CORPUS_URL.get();
    let expected_sha = match crate::config::VOCAB_CORPUS_SHA256.get() {
        Some(s) => Some(s),
        None if url == DEFAULT_CORPUS_URL => Some(DEFAULT_CORPUS_SHA256.to_string()),
        None => None,
    };

    info!("Downloading LOV corpus from {} (one-off, ~18 MB)", url);
    let client = crate::http_client::builder()
        .timeout(std::time::Duration::from_secs(600))
        .user_agent(concat!("open-triplestore/", env!("CARGO_PKG_VERSION")))
        .build()
        .ok()?;
    let bytes = match client
        .get(&url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
    {
        Ok(resp) => match resp.bytes().await {
            Ok(b) => b,
            Err(e) => {
                warn!("LOV corpus download failed while reading body: {e}");
                return None;
            }
        },
        Err(e) => {
            warn!("LOV corpus download failed: {e} — vocabulary term search will cover platform vocabularies only");
            return None;
        }
    };

    if let Some(expected) = expected_sha {
        use sha2::{Digest, Sha256};
        let actual = hex::encode(Sha256::digest(&bytes));
        if actual != expected {
            warn!(
                "LOV corpus checksum mismatch (expected {expected}, got {actual}) — discarding download"
            );
            return None;
        }
    }

    let dest = data_dir.join("vocab").join("lov.nq.gz");
    if let Err(e) = std::fs::create_dir_all(dest.parent().unwrap_or(data_dir)) {
        warn!("Cannot create vocab dir: {e}");
        return None;
    }
    let tmp = dest.with_extension("gz.tmp");
    if let Err(e) = std::fs::write(&tmp, &bytes).and_then(|_| std::fs::rename(&tmp, &dest)) {
        warn!("Cannot persist LOV corpus: {e}");
        return None;
    }
    info!("LOV corpus stored at {:?}", dest);
    Some(dest)
}

// ─── Term documents ──────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TermType {
    Class,
    Property,
    Datatype,
    Instance,
}

impl TermType {
    pub fn as_str(self) -> &'static str {
        match self {
            TermType::Class => "class",
            TermType::Property => "property",
            TermType::Datatype => "datatype",
            TermType::Instance => "instance",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "class" => Some(TermType::Class),
            "property" => Some(TermType::Property),
            "datatype" => Some(TermType::Datatype),
            "instance" => Some(TermType::Instance),
            _ => None,
        }
    }
}

/// One searchable term.
#[derive(Debug, Clone)]
pub struct TermDoc {
    pub iri: String,
    pub local_name: String,
    /// `foaf:Person`-style prefixed name.
    pub prefixed: String,
    pub ttype: TermType,
    pub vocab_prefix: String,
    /// Primary labels (rdfs:label, skos:prefLabel, dcterms/dc:title).
    pub labels: Vec<String>,
    /// Secondary text (comments, descriptions, altLabels, definitions).
    pub secondary: Vec<String>,
    /// Parent vocabulary text (title + description + tags) — LOV's embedded
    /// `vocabulary.*` fields.
    pub vocab_text: String,
    pub tags: Vec<String>,
    /// LOD-corpus term metrics (occurrences, datasets) — 0 when unknown.
    pub occurrences: u64,
    pub reused_by_datasets: u64,
    /// Vocabulary-level fallback metrics.
    pub vocab_occurrences: u64,
    pub vocab_reused: u64,
    /// `lov` or `platform`.
    pub source: &'static str,
    /// Registry model id for platform terms (empty for LOV).
    pub model_id: String,
}

// Predicates
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const PRIMARY_LABELS: &[&str] = &[
    "http://www.w3.org/2000/01/rdf-schema#label",
    "http://www.w3.org/2004/02/skos/core#prefLabel",
    "http://purl.org/dc/terms/title",
    "http://purl.org/dc/elements/1.1/title",
];
const SECONDARY_TEXT: &[&str] = &[
    "http://www.w3.org/2000/01/rdf-schema#comment",
    "http://purl.org/dc/terms/description",
    "http://purl.org/dc/elements/1.1/description",
    "http://www.w3.org/2004/02/skos/core#altLabel",
    "http://www.w3.org/2004/02/skos/core#definition",
];
const CLASS_TYPES: &[&str] = &[
    "http://www.w3.org/2002/07/owl#Class",
    "http://www.w3.org/2000/01/rdf-schema#Class",
];
const PROPERTY_TYPES: &[&str] = &[
    "http://www.w3.org/1999/02/22-rdf-syntax-ns#Property",
    "http://www.w3.org/2002/07/owl#ObjectProperty",
    "http://www.w3.org/2002/07/owl#DatatypeProperty",
    "http://www.w3.org/2002/07/owl#AnnotationProperty",
];
const DATATYPE_TYPE: &str = "http://www.w3.org/2000/01/rdf-schema#Datatype";
const SKOS_CONCEPT: &str = "http://www.w3.org/2004/02/skos/core#Concept";

/// Per-vocabulary cap on `instance` documents so instance-heavy vocabularies
/// don't dominate the index; classes/properties/datatypes — and SKOS concepts,
/// which ARE the terms of a SKOS vocabulary (IMBOR alone defines ~9k) — are
/// never capped.  Drops are reported via
/// [`ExtractionStats::instances_dropped`].
const INSTANCE_CAP_PER_VOCAB: usize = 2_000;

const MAX_TEXT_LEN: usize = 400;
const MAX_LITERALS_PER_BUCKET: usize = 8;

#[derive(Default)]
struct TermAcc {
    types: Vec<String>,
    labels: Vec<String>,
    secondary: Vec<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ExtractionStats {
    pub vocabularies: usize,
    pub terms: usize,
    pub instances_dropped: usize,
    /// LOV vocabularies in the corpus left out of the term index because
    /// this project may not redistribute them (a full dump holds them).
    #[serde(default)]
    pub not_redistributable: usize,
}

fn local_name(iri: &str) -> &str {
    let cut = iri.rfind(['#', '/']).map(|i| i + 1).unwrap_or(0);
    &iri[cut..]
}

/// `s` cut to at most `MAX_TEXT_LEN` bytes, on a char boundary.
fn truncate_text(s: &str) -> &str {
    let mut end = s.len().min(MAX_TEXT_LEN);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn push_text(bucket: &mut Vec<String>, value: &str) {
    if bucket.len() >= MAX_LITERALS_PER_BUCKET || value.trim().is_empty() {
        return;
    }
    let v = truncate_text(value.trim()).to_string();
    if !bucket.contains(&v) {
        bucket.push(v);
    }
}

fn classify(types: &[String]) -> Option<TermType> {
    if types.iter().any(|t| PROPERTY_TYPES.contains(&t.as_str())) {
        return Some(TermType::Property);
    }
    if types.iter().any(|t| CLASS_TYPES.contains(&t.as_str())) {
        return Some(TermType::Class);
    }
    if types.iter().any(|t| t == DATATYPE_TYPE) {
        return Some(TermType::Datatype);
    }
    if types.is_empty() {
        None
    } else {
        Some(TermType::Instance)
    }
}

fn accumulate(acc: &mut TermAcc, predicate: &str, object: &Term) {
    match object {
        Term::NamedNode(nn) if predicate == RDF_TYPE => {
            if acc.types.len() < 16 {
                acc.types.push(nn.as_str().to_string());
            }
        }
        Term::Literal(lit) => {
            if PRIMARY_LABELS.contains(&predicate) {
                push_text(&mut acc.labels, lit.value());
            } else if SECONDARY_TEXT.contains(&predicate) {
                push_text(&mut acc.secondary, lit.value());
            }
        }
        _ => {}
    }
}

fn vocab_text_of(title: &str, description: &str, tags: &[String]) -> String {
    let mut s = String::with_capacity(title.len() + description.len() + 32);
    s.push_str(title);
    if !description.is_empty() {
        s.push('\n');
        s.push_str(truncate_text(description));
    }
    for t in tags {
        s.push('\n');
        s.push_str(t);
    }
    s
}

/// Turn accumulated subjects of one vocabulary into term docs.
#[allow(clippy::too_many_arguments)]
fn finish_vocab(
    subjects: HashMap<String, TermAcc>,
    nsp: &str,
    uri: &str,
    prefix: &str,
    vocab_text: &str,
    tags: &[String],
    vocab_metrics: (u64, u64),
    term_metrics: &dyn Fn(&str) -> Option<[u64; 2]>,
    source: &'static str,
    model_id: &str,
    stats: &mut ExtractionStats,
    out: &mut Vec<TermDoc>,
) {
    let mut instances = 0usize;
    for (iri, acc) in subjects {
        // Only terms defined in the vocabulary's own namespace.
        if !(iri.starts_with(nsp) || iri.starts_with(uri)) || iri == nsp || iri == uri {
            continue;
        }
        let Some(ttype) = classify(&acc.types) else {
            continue;
        };
        let is_concept = acc.types.iter().any(|t| t == SKOS_CONCEPT);
        if ttype == TermType::Instance && !is_concept {
            instances += 1;
            if instances > INSTANCE_CAP_PER_VOCAB {
                stats.instances_dropped += 1;
                continue;
            }
        }
        let local = local_name(&iri).to_string();
        if local.is_empty() {
            continue;
        }
        let metrics = term_metrics(&iri).unwrap_or([0, 0]);
        out.push(TermDoc {
            prefixed: format!("{prefix}:{local}"),
            local_name: local,
            ttype,
            vocab_prefix: prefix.to_string(),
            labels: acc.labels,
            secondary: acc.secondary,
            vocab_text: vocab_text.to_string(),
            tags: tags.to_vec(),
            occurrences: metrics[0],
            reused_by_datasets: metrics[1],
            vocab_occurrences: vocab_metrics.0,
            vocab_reused: vocab_metrics.1,
            source,
            model_id: model_id.to_string(),
            iri,
        });
        stats.terms += 1;
    }
}

// ─── LOV corpus extraction ───────────────────────────────────────────────────

/// Stream-parse the LOV N-Quads dump and produce term docs for every
/// vocabulary the catalog knows and marks redistributable.
///
/// The term index serves each term's labels and definitions on the public
/// `/api/vocab/terms/*` and `/api/vocab/recommend` routes, so a vocabulary
/// whose licence does not let this project redistribute it (NonCommercial,
/// all rights reserved, copyleft, none at all, or withheld — see
/// [`LovVocab::redistributable`](super::catalog::LovVocab)) is left out, even
/// when an operator's full dump holds it.  Such a vocabulary can still be
/// installed, privately (see [`super::install`]).
pub fn extract_lov_terms(
    corpus_path: &Path,
    catalog: &VocabCatalog,
) -> anyhow::Result<(Vec<TermDoc>, ExtractionStats)> {
    let file = std::fs::File::open(corpus_path)?;
    let reader = std::io::BufReader::new(flate2::read::GzDecoder::new(file));
    extract_lov_terms_from_reader(reader, catalog)
}

/// Testable core of [`extract_lov_terms`].
pub fn extract_lov_terms_from_reader<R: Read>(
    reader: R,
    catalog: &VocabCatalog,
) -> anyhow::Result<(Vec<TermDoc>, ExtractionStats)> {
    // graph uri -> subject iri -> accumulator
    let mut graphs: HashMap<String, HashMap<String, TermAcc>> = HashMap::new();
    // Catalogued graphs skipped because they may not be redistributed.
    let mut skipped: HashSet<String> = HashSet::new();

    let parser = RdfParser::from_format(RdfFormat::NQuads).lenient();
    for quad in parser.for_reader(reader) {
        let quad = match quad {
            Ok(q) => q,
            Err(_) => continue, // lenient: skip malformed lines
        };
        let GraphName::NamedNode(g) = &quad.graph_name else {
            continue;
        };
        // Only vocabulary graphs the catalog knows (skips the metadata
        // graph), and of those only the ones that may be redistributed.
        let g_str = g.as_str();
        match catalog.lov_by_uri(g_str) {
            Some(v) if v.redistributable => {}
            Some(_) => {
                if !skipped.contains(g_str) {
                    skipped.insert(g_str.to_string());
                }
                continue;
            }
            None => continue,
        }
        let Quad {
            subject,
            predicate,
            object,
            ..
        } = quad;
        let oxigraph::model::NamedOrBlankNode::NamedNode(s) = subject else {
            continue;
        };
        let acc = graphs
            .entry(g_str.to_string())
            .or_default()
            .entry(s.into_string())
            .or_default();
        accumulate(acc, predicate.as_str(), &object);
    }

    let mut stats = ExtractionStats {
        not_redistributable: skipped.len(),
        ..ExtractionStats::default()
    };
    let mut out = Vec::new();
    for (graph_uri, subjects) in graphs {
        let Some(vocab) = catalog.lov_by_uri(&graph_uri).filter(|v| v.redistributable) else {
            continue;
        };
        stats.vocabularies += 1;
        let title = vocab
            .titles
            .first()
            .map(|t| t.value.as_str())
            .unwrap_or(vocab.prefix.as_str());
        let description = vocab
            .descriptions
            .first()
            .map(|d| d.value.as_str())
            .unwrap_or("");
        let vt = vocab_text_of(title, description, &vocab.tags);
        finish_vocab(
            subjects,
            &vocab.nsp,
            &vocab.uri,
            &vocab.prefix,
            &vt,
            &vocab.tags,
            (
                vocab.metrics.occurrences_in_datasets,
                vocab.metrics.reused_by_datasets,
            ),
            &|iri| catalog.term_metrics(iri),
            "lov",
            "",
            &mut stats,
            &mut out,
        );
    }
    Ok((out, stats))
}

/// The named graphs a corpus holds — which vocabularies can be installed
/// from it (the image's filtered corpus holds fewer than the catalog lists).
pub fn corpus_graphs(corpus_path: &Path) -> anyhow::Result<HashSet<String>> {
    let file = std::fs::File::open(corpus_path)?;
    let reader = std::io::BufReader::new(flate2::read::GzDecoder::new(file));
    Ok(corpus_graphs_from_reader(reader))
}

/// Testable core of [`corpus_graphs`].
pub fn corpus_graphs_from_reader<R: Read>(reader: R) -> HashSet<String> {
    let parser = RdfParser::from_format(RdfFormat::NQuads).lenient();
    let mut graphs = HashSet::new();
    for quad in parser.for_reader(reader) {
        let Ok(quad) = quad else { continue };
        if let GraphName::NamedNode(g) = quad.graph_name {
            if !graphs.contains(g.as_str()) {
                graphs.insert(g.into_string());
            }
        }
    }
    graphs
}

/// Extract the raw quads of one vocabulary graph from the corpus (for the
/// offline install flow).  Returns quads in the default graph so the caller
/// can load them into a registry version graph.
pub fn extract_vocab_quads(corpus_path: &Path, graph_uri: &str) -> anyhow::Result<Vec<Quad>> {
    let file = std::fs::File::open(corpus_path)?;
    let reader = std::io::BufReader::new(flate2::read::GzDecoder::new(file));
    let parser = RdfParser::from_format(RdfFormat::NQuads).lenient();
    let mut out = Vec::new();
    for quad in parser.for_reader(reader) {
        let Ok(quad) = quad else { continue };
        if let GraphName::NamedNode(g) = &quad.graph_name {
            if g.as_str() == graph_uri {
                out.push(Quad {
                    graph_name: GraphName::DefaultGraph,
                    ..quad
                });
            }
        }
    }
    Ok(out)
}

// ─── Platform extraction ─────────────────────────────────────────────────────

/// Term docs from the latest published version graphs of the given **public**
/// registry records (the caller pre-filters).
pub fn extract_platform_terms(
    store: &TripleStore,
    base_url: &str,
    records: &[DataModelRecord],
    catalog: &VocabCatalog,
) -> (Vec<TermDoc>, ExtractionStats) {
    let mut stats = ExtractionStats::default();
    let mut out = Vec::new();
    for record in records {
        if !record.is_public || record.namespace.is_empty() {
            continue;
        }
        let Some(latest) = record.latest_published.as_deref() else {
            continue;
        };
        let versions = registry::list_versions(store, base_url, &record.id);
        let Some(version) = versions.iter().find(|v| v.version == latest) else {
            continue;
        };
        let mut graph_iris = vec![version.graph_iri.clone()];
        graph_iris.extend(version.sub_graphs.iter().cloned());

        let mut subjects: HashMap<String, TermAcc> = HashMap::new();
        for graph_iri in &graph_iris {
            let Ok(graph) = NamedNode::new(graph_iri.clone()) else {
                continue;
            };
            let Ok(quads) = store.quads_for_graph(graph.as_ref().into()) else {
                continue;
            };
            for quad in quads {
                let oxigraph::model::NamedOrBlankNode::NamedNode(s) = quad.subject else {
                    continue;
                };
                let acc = subjects.entry(s.into_string()).or_default();
                accumulate(acc, quad.predicate.as_str(), &quad.object);
            }
        }
        if subjects.is_empty() {
            continue;
        }
        stats.vocabularies += 1;

        // Enrich with LOV vocabulary text/metrics when the namespace matches.
        let lov = catalog.info(&record.namespace, &super::catalog::public_only);
        let tags = lov.as_ref().map(|l| l.tags.clone()).unwrap_or_default();
        let vocab_metrics = lov
            .as_ref()
            .map(|l| {
                (
                    l.metrics.occurrences_in_datasets,
                    l.metrics.reused_by_datasets,
                )
            })
            .unwrap_or((0, 0));
        let vt = vocab_text_of(
            &record.title,
            record.description.as_deref().unwrap_or(""),
            &tags,
        );
        finish_vocab(
            subjects,
            &record.namespace,
            &record.namespace,
            &record.id,
            &vt,
            &tags,
            vocab_metrics,
            &|iri| catalog.term_metrics(iri),
            "platform",
            &record.id,
            &mut stats,
            &mut out,
        );
    }
    (out, stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vocab_text_truncates_a_description_on_a_char_boundary() {
        // `é` is two bytes and straddles byte 400.
        let description = "a".repeat(MAX_TEXT_LEN - 1) + "é";
        let text = vocab_text_of("t", &description, &[]);
        assert_eq!(text, format!("t\n{}", "a".repeat(MAX_TEXT_LEN - 1)));
    }

    #[test]
    fn vocab_text_keeps_a_short_description_whole() {
        let text = vocab_text_of("t", "short é", &["tag".to_string()]);
        assert_eq!(text, "t\nshort é\ntag");
    }

    #[test]
    fn vocab_text_keeps_a_description_of_exactly_the_limit() {
        let description = "a".repeat(MAX_TEXT_LEN);
        let text = vocab_text_of("t", &description, &[]);
        assert_eq!(text, format!("t\n{description}"));
    }

    #[test]
    fn local_name_extraction() {
        assert_eq!(local_name("http://xmlns.com/foaf/0.1/name"), "name");
        assert_eq!(local_name("http://www.w3.org/2002/07/owl#Class"), "Class");
        assert_eq!(local_name("no-separators"), "no-separators");
    }

    #[test]
    fn classify_priorities() {
        let t = |s: &str| vec![s.to_string()];
        assert_eq!(
            classify(&t("http://www.w3.org/2002/07/owl#Class")),
            Some(TermType::Class)
        );
        assert_eq!(
            classify(&t("http://www.w3.org/2002/07/owl#ObjectProperty")),
            Some(TermType::Property)
        );
        assert_eq!(
            classify(&t("http://www.w3.org/2000/01/rdf-schema#Datatype")),
            Some(TermType::Datatype)
        );
        assert_eq!(
            classify(&t("http://example.org/SomeThing")),
            Some(TermType::Instance)
        );
        assert_eq!(classify(&[]), None);
        // Property beats class when both are declared.
        assert_eq!(
            classify(&[
                "http://www.w3.org/2002/07/owl#Class".to_string(),
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#Property".to_string(),
            ]),
            Some(TermType::Property)
        );
    }

    #[test]
    fn lov_extraction_from_fixture() {
        let catalog = VocabCatalog::bundled();
        // Two FOAF terms in the real FOAF graph URI, one alien-namespace term.
        let nq = br#"<http://xmlns.com/foaf/0.1/Person> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://www.w3.org/2002/07/owl#Class> <http://xmlns.com/foaf/0.1/> .
<http://xmlns.com/foaf/0.1/Person> <http://www.w3.org/2000/01/rdf-schema#label> "Person" <http://xmlns.com/foaf/0.1/> .
<http://xmlns.com/foaf/0.1/name> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://www.w3.org/2002/07/owl#DatatypeProperty> <http://xmlns.com/foaf/0.1/> .
<http://example.org/alien> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://www.w3.org/2002/07/owl#Class> <http://xmlns.com/foaf/0.1/> .
"#;
        let (docs, stats) =
            extract_lov_terms_from_reader(std::io::Cursor::new(&nq[..]), &catalog).unwrap();
        assert_eq!(stats.vocabularies, 1);
        assert_eq!(docs.len(), 2, "alien-namespace subject must be excluded");
        let person = docs.iter().find(|d| d.local_name == "Person").unwrap();
        assert_eq!(person.ttype, TermType::Class);
        assert_eq!(person.prefixed, "foaf:Person");
        assert_eq!(person.vocab_prefix, "foaf");
        assert!(person.vocab_occurrences > 0, "vocab metrics attached");
        let name = docs.iter().find(|d| d.local_name == "name").unwrap();
        assert_eq!(name.ttype, TermType::Property);
    }

    #[test]
    fn lov_extraction_skips_vocabularies_that_may_not_be_redistributed() {
        let catalog = VocabCatalog::bundled();
        // A full dump holds vocabularies the image leaves out: REACT (CC
        // BY-NC 4.0), VoID (no licence) and drammar (CC BY-ND, but LOV's copy
        // is not faithful).  Their terms must not reach the public index,
        // while FOAF's in the same corpus do.
        let react = catalog.lov_by_prefix("react").expect("react").clone();
        let void = catalog.lov_by_prefix("void").expect("void").clone();
        let drama = catalog.lov_by_prefix("drama").expect("drama").clone();
        for v in [&react, &void, &drama] {
            assert!(!v.redistributable, "{}", v.prefix);
        }
        let term = |vocab: &super::super::catalog::LovVocab, local: &str| {
            let iri = format!("{}{local}", vocab.nsp);
            format!(
                "<{iri}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://www.w3.org/2002/07/owl#Class> <{g}> .\n\
                 <{iri}> <http://www.w3.org/2000/01/rdf-schema#comment> \"Text under the vocabulary's own licence\" <{g}> .\n",
                g = vocab.uri
            )
        };
        let mut nq = String::from(
            "<http://xmlns.com/foaf/0.1/Person> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://www.w3.org/2002/07/owl#Class> <http://xmlns.com/foaf/0.1/> .\n",
        );
        nq.push_str(&term(&react, "Restricted"));
        nq.push_str(&term(&void, "Unlicensed"));
        nq.push_str(&term(&drama, "Altered"));

        let (docs, stats) =
            extract_lov_terms_from_reader(std::io::Cursor::new(nq.as_bytes()), &catalog).unwrap();
        assert_eq!(stats.vocabularies, 1, "only FOAF is indexed");
        assert_eq!(stats.not_redistributable, 3);
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].prefixed, "foaf:Person");
        assert!(docs
            .iter()
            .all(|d| !["react", "void", "drama"].contains(&d.vocab_prefix.as_str())));
    }

    #[test]
    fn corpus_graphs_lists_named_graphs() {
        // A filtered corpus holds only some vocabularies; default-graph
        // triples and literals that look like IRIs must not count.
        let nq = br#"<http://xmlns.com/foaf/0.1/Person> <http://www.w3.org/2000/01/rdf-schema#label> "Person <http://example.org/not-a-graph>" <http://xmlns.com/foaf/0.1/> .
<http://purl.org/goodrelations/v1#Offering> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://www.w3.org/2002/07/owl#Class> <http://purl.org/goodrelations/v1> .
<http://example.org/s> <http://example.org/p> <http://example.org/default-object> .
"#;
        let graphs = corpus_graphs_from_reader(std::io::Cursor::new(&nq[..]));
        let mut got: Vec<&str> = graphs.iter().map(String::as_str).collect();
        got.sort_unstable();
        assert_eq!(
            got,
            vec![
                "http://purl.org/goodrelations/v1",
                "http://xmlns.com/foaf/0.1/"
            ]
        );
    }
}
