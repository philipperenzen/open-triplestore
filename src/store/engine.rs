use dashmap::DashMap;
use opengraph::spargebra::algebra::{AggregateExpression, Expression, GraphPattern};
use opengraph::spargebra::term::{NamedNodePattern, TermPattern, TriplePattern};
use opengraph::spargebra::{Query as SpargebraQuery, Update as SpargebraUpdate};
use oxigraph::io::{RdfFormat, RdfParser, RdfSerializer};
use oxigraph::model::*;
use oxigraph::sparql::{QueryResults, QuerySolution, QuerySolutionIter, SparqlEvaluator};
use oxigraph::store::Store;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::sync::Arc;
use thiserror::Error;
use tracing::{debug, info};

use crate::geo::functions as geo_fns;
#[cfg(feature = "geometry3d")]
use crate::geo::index3d::SpatialIndex3D;
use crate::geo::spatial_index::SpatialIndex;
use crate::store::changes::{self, ChangeLog, GraphDelta};
use crate::store::parallel_mirror::ParallelMirror;
use crate::store::query_cache::QueryCache;
use crate::store::replication::{self, Replication, ReplicationConfig};
use crate::store::search_journal::{self, SearchClaim, SearchJournal, Touched};
use crate::store::telemetry::{QueryShape, Served, Telemetry};
use opengraph::parallel::{self, ParClass};

/// Force a prepared query's dataset to read `scope` and nothing else.
///
/// The default graph becomes the union of `scope` — the unnamed default graph
/// when `scope` is empty — and the set of available named graphs becomes
/// *empty*, so a `GRAPH <g>` (or `GRAPH ?g`) block inside the query matches
/// nothing whatever `g` is. Whatever dataset the query declared is replaced,
/// which is the point: a `FROM NAMED <someone-elses-graph>` written into a
/// shape, a rule or any other stored query text must not widen what that query
/// can read.
///
/// This is the read boundary for SPARQL that arrives as data. Queries a *user*
/// sends to `/sparql` are scoped the other way round, by intersecting the
/// dataset they ask for with the graphs they may read
/// (`routes::scope_query_to_authorized`).
pub(crate) fn confine_dataset(
    dataset: &mut oxigraph::sparql::QueryDataset,
    scope: &[String],
) -> Result<(), StoreError> {
    let default: Vec<GraphName> = if scope.is_empty() {
        vec![GraphName::DefaultGraph]
    } else {
        scope
            .iter()
            .map(|g| {
                NamedNode::new(g)
                    .map(GraphName::NamedNode)
                    .map_err(|e| StoreError::Parse(format!("scope graph <{g}>: {e}")))
            })
            .collect::<Result<_, _>>()?
    };
    dataset.set_default_graph(default);
    dataset.set_available_named_graphs(Vec::new());
    Ok(())
}

/// Outcome of one statement of a [`TripleStore::batch_update`] batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchStatement {
    /// The batch committed; this statement is applied.
    Applied,
    /// This statement failed (parse or execution) and the batch was rolled
    /// back — nothing in it is applied.
    Failed(String),
    /// Another statement failed; this one was rolled back (or never ran).
    RolledBack,
}

#[derive(Error, Debug)]
pub enum StoreError {
    #[error("Storage error: {0}")]
    Storage(#[from] oxigraph::store::StorageError),
    #[error("Serializer error: {0}")]
    Serializer(#[from] oxigraph::store::SerializerError),
    #[error("Loader error: {0}")]
    Loader(#[from] oxigraph::store::LoaderError),
    #[error("SPARQL evaluation error: {0}")]
    Evaluation(#[from] oxigraph::sparql::QueryEvaluationError),
    #[error("SPARQL update error: {0}")]
    Update(oxigraph::sparql::UpdateEvaluationError),
    #[error("SPARQL syntax error: {0}")]
    SparqlSyntax(#[from] oxigraph::sparql::SparqlSyntaxError),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Parse error: {0}")]
    Parse(String),
    #[error("Unsupported format: {0}")]
    UnsupportedFormat(String),
    #[error("Graph not found: {0}")]
    GraphNotFound(String),
    #[error("{0}")]
    Other(String),
    #[error("read-only replica: writes go to the leader {0}")]
    ReadOnly(String),
    /// A literal outside its datatype's lexical space, which the store does
    /// not hold ([`super::literals`]).
    #[error("{0}")]
    IllTypedLiteral(String),
}

impl From<oxigraph::sparql::UpdateEvaluationError> for StoreError {
    /// An update that would insert an ill-typed literal is the caller's
    /// error, as it is on every other write path ([`super::literals`]).
    fn from(e: oxigraph::sparql::UpdateEvaluationError) -> Self {
        match e {
            oxigraph::sparql::UpdateEvaluationError::IllTypedLiteral(literal) => {
                match super::literals::ill_typed(literal.as_ref()) {
                    Some(why) => StoreError::IllTypedLiteral(why),
                    None => {
                        StoreError::IllTypedLiteral(format!("the literal {literal} is ill-typed"))
                    }
                }
            }
            other => StoreError::Update(other),
        }
    }
}

/// One step of [`TripleStore::apply_quad_ops`]: add or remove a quad.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuadOp {
    Add(Quad),
    Remove(Quad),
}

impl QuadOp {
    pub fn quad(&self) -> &Quad {
        match self {
            QuadOp::Add(q) | QuadOp::Remove(q) => q,
        }
    }

    /// A net delta as ops: the removals, then the additions.
    pub fn from_delta(added: Vec<Quad>, removed: Vec<Quad>) -> Vec<QuadOp> {
        removed
            .into_iter()
            .map(QuadOp::Remove)
            .chain(added.into_iter().map(QuadOp::Add))
            .collect()
    }
}

/// How blank nodes are treated when data is imported.
///
/// Plain RDF blank nodes are not durable: each parse mints fresh labels, so
/// re-importing or reloading the same data renames every anonymous node (and
/// re-importing *duplicates* it). OpenGraph fixes this on the import path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlankNodeMode {
    /// Keep the parser-assigned labels. Streams directly into the store (fastest,
    /// lowest memory) but blank nodes are **not** durable across re-imports.
    ///
    /// Current default: import behaviour is unchanged unless durability is
    /// explicitly enabled via [`TripleStore::with_blank_node_mode`]. Flipping the
    /// default to `Canonical` is the intended end-state once exercised against the
    /// full backend test suite.
    #[default]
    Preserve,
    /// Relabel blank nodes to deterministic, content-derived labels
    /// (`opengraph::canonical::stable_relabel`). The same structure always gets
    /// the same label, so re-importing is idempotent and reloads are stable.
    /// **Recommended** for durable blank-node identity.
    Canonical,
    /// Replace blank nodes with durable Skolem IRIs in the `/.well-known/genid/`
    /// space. Maximally durable and directly query-able, at the cost of turning
    /// anonymous nodes into IRIs.
    Skolem,
}

thread_local! {
    static IMPORT_SKOLEM_BASE: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// While alive, RDF parsed for import on this thread gets durable Skolem IRIs
/// under `{base}/.well-known/genid/` in place of its blank nodes — for a
/// dataset that opted in (`dataset_settings`, delta note §5.2). Set it inside
/// the blocking closure that parses and loads, as the change log's
/// `WriteContextGuard` is: a thread-local does not follow an `.await`.
pub struct SkolemImportGuard(Option<String>);

impl SkolemImportGuard {
    pub fn set(base: Option<String>) -> Self {
        Self(IMPORT_SKOLEM_BASE.with(|c| c.replace(base)))
    }
}

impl Drop for SkolemImportGuard {
    fn drop(&mut self) {
        let prev = self.0.take();
        IMPORT_SKOLEM_BASE.with(|c| *c.borrow_mut() = prev);
    }
}

/// The base a [`SkolemImportGuard`] set on this thread, if any.
pub fn import_skolem_base() -> Option<String> {
    IMPORT_SKOLEM_BASE.with(|c| c.borrow().clone())
}

/// `quads` with their blank nodes skolemized when this thread imports for a
/// dataset that asked for it; unchanged otherwise.
pub fn apply_import_skolem(quads: Vec<Quad>) -> Vec<Quad> {
    match import_skolem_base() {
        Some(base) => opengraph::skolem::skolemize(&quads, base.trim_end_matches('/')).0,
        None => quads,
    }
}

/// In-memory index of named-graph IRIs and their triple counts.
/// Provides O(1) graph enumeration instead of full index scans.
///
/// Uses `DashMap` for lock-free concurrent reads. Previously this was an
/// `Arc<RwLock<HashMap>>`, which serialized every browse_graphs request even
/// for read-only access — a major source of triple-browser slowness under
/// concurrent panel loads.
#[derive(Clone)]
struct GraphIndex {
    /// `None` key = default graph, `Some(iri)` = named graph.
    counts: Arc<DashMap<Option<String>, usize>>,
    /// Observability/test hook: total number of per-graph triple-count scans
    /// performed (one `quads_for_pattern(..).count()` per graph counted, in either
    /// a full [`Self::rebuild`] or a targeted [`Self::recount_specific_graphs`]).
    /// A targeted write must touch only its own graph; this counter lets a
    /// regression test prove an unrelated multi-million-triple graph (e.g. a
    /// dataset's `…/ifcowl` lift) is *not* rescanned on every `store.update()`.
    scans: Arc<std::sync::atomic::AtomicU64>,
}

impl GraphIndex {
    fn new() -> Self {
        Self {
            counts: Arc::new(DashMap::new()),
            scans: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        }
    }

    /// Count the quads in one graph, recording the scan for observability.
    fn scan_graph(&self, store: &Store, graph: GraphNameRef<'_>) -> usize {
        self.scans
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        store
            .quads_for_pattern(None, None, None, Some(graph))
            .count()
    }

    /// Total per-graph count scans performed since construction (shared across
    /// store clones). Test-only: lets a regression test assert that a targeted
    /// write recounts just its own graph instead of rescanning every graph.
    #[cfg(test)]
    fn scan_count(&self) -> u64 {
        self.scans.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Rebuild the entire index from the store.
    fn rebuild(&self, store: &Store) {
        // Compute new values first, then swap atomically per-key.
        // Default graph count
        let default_count = self.scan_graph(store, GraphNameRef::DefaultGraph);

        let mut fresh: Vec<(Option<String>, usize)> = Vec::new();
        fresh.push((None, default_count));

        for g in store.named_graphs() {
            if let Ok(NamedOrBlankNode::NamedNode(nn)) = g {
                let count = self.scan_graph(store, GraphNameRef::NamedNode(nn.as_ref()));
                fresh.push((Some(nn.as_str().to_string()), count));
            }
        }

        self.counts.clear();
        for (k, v) in fresh {
            self.counts.insert(k, v);
        }
    }

    /// Get count for a specific graph.
    fn get_count(&self, graph_iri: Option<&str>) -> Option<usize> {
        match graph_iri {
            Some(iri) => self.counts.get(&Some(iri.to_string())).map(|v| *v),
            None => self.counts.get(&None).map(|v| *v),
        }
    }

    /// Get all entries: (Option<iri>, count).
    fn all_entries(&self) -> Vec<(Option<String>, usize)> {
        self.counts
            .iter()
            .map(|kv| (kv.key().clone(), *kv.value()))
            .collect()
    }

    /// Remove a specific graph entry.
    fn remove(&self, graph_iri: Option<&str>) {
        match graph_iri {
            Some(iri) => {
                self.counts.remove(&Some(iri.to_string()));
            }
            None => {
                self.counts.remove(&None);
            }
        }
    }

    /// M-5: Re-count only the specified graphs instead of doing a full rebuild.
    /// Pass `None` in the slice to re-count the default graph.
    ///
    /// Stays faithful to [`Self::rebuild`]: a named graph that recounts to 0 and
    /// is no longer present in the store's named-graph set is *removed* from the
    /// index (a full rebuild only enumerates graphs in `named_graphs()`, so an
    /// emptied implicit graph drops out). Otherwise the per-graph counts and
    /// `cached_named_graph_count` would drift after a `DELETE` empties a graph.
    /// Add `delta` new quads to `graph`'s count (a graph-targeted load whose
    /// new-quad count is known exactly), instead of rescanning the graph.
    fn add(&self, graph_iri: Option<&str>, delta: usize) {
        let key = graph_iri.map(str::to_string);
        *self.counts.entry(key).or_insert(0) += delta;
    }

    /// Adjust `graph`'s count by a signed delta (a ground update whose effect
    /// on the graph is known exactly). Never goes below zero.
    fn adjust(&self, graph_iri: Option<&str>, delta: i64) {
        let key = graph_iri.map(str::to_string);
        let mut e = self.counts.entry(key).or_insert(0);
        *e = (*e as i64 + delta).max(0) as usize;
    }

    /// Set `graph`'s count outright (a write that read the graph's after-image).
    fn set(&self, graph_iri: Option<&str>, count: usize) {
        self.counts.insert(graph_iri.map(str::to_string), count);
    }

    fn recount_specific_graphs(&self, store: &Store, graph_iris: &[Option<String>]) {
        for graph_iri in graph_iris {
            match graph_iri {
                None => {
                    // The default graph always conceptually exists (rebuild always
                    // records it), so keep its entry even at 0.
                    let count = self.scan_graph(store, GraphNameRef::DefaultGraph);
                    self.counts.insert(None, count);
                }
                Some(iri) => {
                    if let Ok(nn) = NamedNode::new(iri.as_str()) {
                        let count = self.scan_graph(store, GraphNameRef::NamedNode(nn.as_ref()));
                        // Mirror rebuild: a named graph appears in the index iff it
                        // is in `named_graphs()`. An emptied implicit graph is gone
                        // from that set, so drop its entry rather than leaving a
                        // ghost 0-count. An explicitly-created empty graph stays
                        // (`contains_named_graph` is true), matching rebuild.
                        let keep =
                            count > 0 || store.contains_named_graph(nn.as_ref()).unwrap_or(true);
                        if keep {
                            self.counts.insert(Some(iri.clone()), count);
                        } else {
                            self.counts.remove(&Some(iri.clone()));
                        }
                    }
                }
            }
        }
    }
}

/// The exact effect of a ground write: `(inserted, deleted)` quads.
pub type QuadDelta = (Vec<Quad>, Vec<Quad>);

/// How a write moved one graph's count, when the write knows it: by an exact
/// net delta, or to a count it read off the graph's after-image. A write that
/// knows this adjusts the count index instead of rescanning the graph (delta
/// note §2.6, "exact adjust everywhere").
#[derive(Debug, Clone)]
enum CountChange {
    By(Option<String>, i64),
    To(Option<String>, usize),
}

// Quads a write's transaction applies once the store default is in effect:
// above this a materialisation build commits in several transactions (it
// writes graphs nobody reads until it is done); an apply that must be
// atomic stays one transaction regardless (delta note §3.4). (`OTS_APPLY_DELTA_TX_MAX_QUADS`, default 200 000: about 2.8 KiB a staged quad, measured in docs/performance.md, "Delta versions at scale").

/// `OTS_APPLY_DELTA_TX_MAX_QUADS`, or the default.
pub fn apply_delta_tx_max_quads() -> usize {
    crate::config::APPLY_DELTA_TX_MAX_QUADS.get()
}

/// Per-graph tracking of the quads a streamed load makes new, so its rows can
/// be exact without materialising the input: every quad is probed against the
/// store (and against the fresh quads seen so far, so a repeat in the input
/// counts once) until `budget` probes have been spent; a graph whose quads
/// were not all probed is recorded as unknown, never guessed.
struct FreshTracker {
    graphs: std::collections::BTreeMap<Option<String>, Option<std::collections::HashSet<Quad>>>,
    probes: usize,
    budget: usize,
}

impl FreshTracker {
    fn new(budget: usize) -> Self {
        Self {
            graphs: std::collections::BTreeMap::new(),
            probes: 0,
            budget,
        }
    }

    fn observe(
        &mut self,
        quad: &Quad,
        contains: impl Fn(&Quad) -> Result<bool, StoreError>,
    ) -> Result<(), StoreError> {
        let g = TripleStore::graph_key_of(quad);
        let entry = self
            .graphs
            .entry(g)
            .or_insert_with(|| Some(std::collections::HashSet::new()));
        let Some(fresh) = entry else {
            return Ok(());
        };
        if fresh.contains(quad) {
            return Ok(());
        }
        if self.probes >= self.budget {
            *entry = None;
            return Ok(());
        }
        self.probes += 1;
        if !contains(quad)? {
            fresh.insert(quad.clone());
        }
        Ok(())
    }

    fn into_deltas(self) -> Vec<GraphDelta> {
        self.graphs
            .into_iter()
            .map(|(g, fresh)| match fresh {
                Some(fresh) => GraphDelta::full(g, fresh.into_iter().collect(), Vec::new()),
                None => GraphDelta::unknown(g),
            })
            .collect()
    }
}

/// Whole-store VoID statistics (see [`TripleStore::void_stats`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VoidStats {
    pub triples: usize,
    pub distinct_subjects: usize,
    pub distinct_predicates: usize,
    pub distinct_objects: usize,
    pub named_graphs: usize,
}

/// [`TripleStore::void_stats_over`]'s cache: sorted graph set → (write
/// generation, statistics).
type VoidScopedCache = std::collections::HashMap<Vec<String>, (u64, VoidStats)>;

/// Graph sets whose statistics are kept at once; one more clears them all.
const VOID_SCOPED_CACHE_CAP: usize = 64;

/// The most triples [`TripleStore::merged_count`] reads outside the largest
/// graph (one existence probe each) before it leaves the count to the evaluator.
const MERGED_COUNT_MAX_READS: usize = 100_000;

/// VoID class and property partitions of a set of graphs (see
/// [`TripleStore::void_partitions_over`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VoidPartitions {
    /// `(class IRI, distinct instances)`, most instances first.
    pub classes: Vec<(String, usize)>,
    /// `(property IRI, triples)`, most triples first.
    pub properties: Vec<(String, usize)>,
    /// Distinct classes in all (`void:classes`), not only the listed ones.
    pub class_count: usize,
    /// A few subject IRIs (`void:exampleResource`).
    pub examples: Vec<String>,
    /// True when a list was cut at the limit.
    pub truncated: bool,
}

/// What a linkset graph links (see [`TripleStore::void_linkset`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VoidLinkset {
    /// `(link predicate, triples)`, most triples first: the predicates whose
    /// objects are IRIs.
    pub predicates: Vec<(String, usize)>,
    /// The namespace most link objects share (up to the last `/` or `#`).
    pub object_space: Option<String>,
}

/// [`TripleStore::void_partitions_over`]'s cache: (sorted graph set, limit) →
/// (write generation, partitions).
type VoidPartitionCache =
    std::collections::HashMap<(Vec<String>, usize), (u64, std::sync::Arc<VoidPartitions>)>;

fn next_instance_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// The core triple store engine wrapping Oxigraph with GeoSPARQL extensions.
#[derive(Clone)]
pub struct TripleStore {
    store: Arc<Store>,
    graph_index: GraphIndex,
    spatial_index: SpatialIndex,
    /// 3D R*-tree over volumetric-geometry AABBs — the broad phase for `ots-geof:`
    /// 3D relations and the 3D-Tiles/OGC bbox pre-filter. Lazily rebuilt on dirty,
    /// mirroring [`spatial_index`](Self::spatial_index).
    #[cfg(feature = "geometry3d")]
    spatial_index_3d: SpatialIndex3D,
    /// In-memory subject-sharded read accelerator: a decomposable aggregate/ASK is
    /// answered across cores instead of on one. Derived from `store`, rebuilt
    /// lazily after writes, and bounded by a triple-count cap (see
    /// [`ParallelMirror`]).
    parallel_mirror: ParallelMirror,
    /// Memoises small query results (invalidated on every write); a repeated query
    /// is answered without re-evaluation. See [`QueryCache`].
    query_cache: QueryCache,
    /// Workload telemetry: which exit answered each query and how fast,
    /// validation runs, write spacing. Shared by clones. See [`Telemetry`].
    telemetry: Arc<Telemetry>,
    /// Per-quad change capture with a durable cursor. Shared by clones.
    /// See [`ChangeLog`].
    changes: Arc<ChangeLog>,
    /// Replication role, temperature, scope and — on a follower — its
    /// position. See [`Replication`].
    replication: Arc<Replication>,
    /// Process-unique id of this store instance, shared by its clones.
    /// Caches keyed on a store must not survive the store: a new store
    /// can reuse the old one's address and start at the same write
    /// generation (every test store does).
    instance_id: u64,
    /// VoID statistics for the whole store, keyed by the write generation
    /// they were computed at (see [`TripleStore::void_stats`]).
    void_stats_cache: std::sync::Arc<std::sync::Mutex<Option<(u64, VoidStats)>>>,
    /// VoID statistics over a set of graphs (a caller's readable graphs),
    /// keyed by the sorted set and stamped with the write generation (see
    /// [`TripleStore::void_stats_over`]).
    void_scoped_cache: std::sync::Arc<std::sync::Mutex<VoidScopedCache>>,
    /// VoID partitions over a set of graphs, cached like `void_scoped_cache`
    /// (see [`TripleStore::void_partitions_over`]).
    void_partition_cache: std::sync::Arc<std::sync::Mutex<VoidPartitionCache>>,
    /// Blank-node durability policy applied on import. Defaults to
    /// [`BlankNodeMode::Preserve`] (opt into durability via
    /// [`TripleStore::with_blank_node_mode`]).
    blank_node_mode: BlankNodeMode,
    /// Process-unique identity for cache keying (shared by clones, distinct per
    /// underlying store): one store's derived state is never served for another
    /// (same focus IRI + path, different data).
    cache_id: u64,
    /// `true` for a RocksDB-backed store, `false` for the in-memory backend. The
    /// SHACL engine takes one readable transaction (a RocksDB snapshot, no locks)
    /// per validation run on a persistent store; the memory backend's transaction
    /// holds its exclusive write lock, so there the engine reads live instead.
    persistent: bool,
    /// The `sh:SPARQLFunction`s every query sees: those of the admin-designated
    /// function graphs, discovered once per write generation (every
    /// `query_options()` used to walk the whole store's `rdf:type` index for
    /// them — a RocksDB snapshot plus a prefix scan per SPARQL query, 12% of a
    /// large SHACL run's CPU). Shared by clones. See
    /// [`crate::shacl::sparql_functions`] for why nothing else is registered.
    user_functions: std::sync::Arc<std::sync::Mutex<crate::shacl::sparql_functions::Registry>>,
    /// What each write touched, for the full-text index kept outside the
    /// store. Shared by clones. See [`super::search_journal`].
    search_journal: Arc<SearchJournal>,
    /// The GeoSPARQL Query Rewrite Extension ([`crate::geo::query_rewrite`]):
    /// on unless `OTS_GEOSPARQL_QUERY_REWRITE_ENABLED=off`.
    geo_query_rewrite: bool,
}

/// Brackets one write to the store (see [`TripleStore::begin_write`]). Dropping
/// it records the write's end on every return path, including errors.
pub(crate) struct WriteGuard<'a>(&'a TripleStore, i64, bool);

impl Drop for WriteGuard<'_> {
    fn drop(&mut self) {
        self.0.parallel_mirror.write_finished();
        self.0.query_cache.invalidate();
        changes::leave_write();
        // After the commit: the record reaches the text index's journal only
        // once the data it describes is readable.
        if self.2 {
            search_journal::leave(&self.0.search_journal);
        }
        // The outermost guard of a synchronous leader waits for its
        // followers' acknowledgement of what this write recorded.
        if self.0.parallel_mirror.writes_in_flight() == 0 {
            self.0.replication.after_write(&self.0.changes, self.1);
        }
    }
}

/// The server's own SPARQL extension functions — GeoSPARQL, the `ots-geof:`
/// 3D functions, RDF 1.2 and ADJUST — as `(IRI, handler)` pairs.
fn builtin_functions() -> Vec<(NamedNode, crate::shacl::sparql_functions::FnHandler)> {
    let mut fns = geo_fns::all_functions();
    // The additive ots-geof: 3D functions (spec §3.4). Separate namespace, so
    // GeoSPARQL 1.1 results are unchanged.
    #[cfg(feature = "geometry3d")]
    fns.extend(crate::geo::functions3d::all_functions_3d());
    // RDF 1.2 SPARQL built-in functions (rdf-12 feature).
    #[cfg(feature = "rdf-12")]
    fns.extend(crate::sparql::rdf12_functions::all_functions());
    // SPARQL 1.2 ADJUST (always available).
    fns.push(crate::sparql::rdf12_functions::adjust_function());
    // D-entailment: literal constants matched by value under a regime.
    #[cfg(feature = "rdfs-entailment")]
    fns.push((
        NamedNode::new_unchecked(crate::reasoning::value_match::SAME_VALUE),
        Arc::new(crate::reasoning::value_match::same_value),
    ));
    // OWL 2 QL value test for `∃U.D` in rewritten queries.
    #[cfg(feature = "owl2-ql")]
    fns.push((
        NamedNode::new_unchecked(crate::reasoning::owl2_ql::IN_DATA_RANGE),
        Arc::new(crate::reasoning::owl2_ql::in_data_range),
    ));
    fns
}

/// The IRIs of [`builtin_functions`] and the GeoSPARQL aggregates: no
/// `sh:SPARQLFunction` may take one.
pub(crate) fn builtin_function_iris() -> &'static std::collections::HashSet<String> {
    static IRIS: std::sync::OnceLock<std::collections::HashSet<String>> =
        std::sync::OnceLock::new();
    IRIS.get_or_init(|| {
        builtin_functions()
            .into_iter()
            .map(|(iri, _)| iri.into_string())
            .chain(
                crate::geo::aggregates::all_aggregates()
                    .into_iter()
                    .map(|(iri, _)| iri.into_string()),
            )
            .collect()
    })
}

/// An evaluator with the server's own functions and aggregates and the
/// allowlisted federation handler, and no user-defined function.
fn builtin_options(budget: Arc<crate::sparql::federation::QueryBudget>) -> SparqlEvaluator {
    // SPARQL federation (`SERVICE`) stays disabled: oxigraph is built without the
    // `http-client` feature, so there is no HTTP service handler and `SERVICE`/`LOAD`
    // error rather than fetch — SERVICE-based SSRF/exfiltration stays off. (SSRF-1)
    // (oxigraph 0.5 moved the explicit `without_service_handler` toggle behind the
    // `http-client` feature, so there is nothing to call when it is disabled.)
    let mut opts = SparqlEvaluator::new();
    // SPARQL federation: every `SERVICE` goes through the allowlisted
    // handler (crate::sparql::federation) — no allowlist, no network.
    opts =
        opts.with_default_service_handler(crate::sparql::federation::AllowlistedServiceHandler {
            identity: crate::federation::current_identity(),
            source_caller: crate::sources::virtual_source::current_caller(),
            budget,
        });
    opts = with_functions(opts, &builtin_functions());
    // …and the GeoSPARQL aggregates (`geof:aggUnion`). This declares them to
    // this evaluator's own parser as well; every other parse of a query goes
    // through `crate::sparql::parser`, which knows them too.
    for (iri, factory) in crate::geo::aggregates::all_aggregates() {
        opts = opts.with_custom_aggregate_function(iri, move || factory());
    }
    opts
}

/// `opts` with `functions` registered. A registration replaces an earlier
/// one with the same IRI, which is why user-defined sets are checked against
/// [`builtin_function_iris`] before they get here.
fn with_functions(
    mut opts: SparqlEvaluator,
    functions: &[(NamedNode, crate::shacl::sparql_functions::FnHandler)],
) -> SparqlEvaluator {
    for (iri, handler) in functions {
        let handler = handler.clone();
        opts = opts.with_custom_function(iri.clone(), move |args| handler(args));
    }
    opts
}

/// Write `quads` to `writer` as N-Quads; returns how many.
fn write_nquads<W: Write>(
    quads: oxigraph::store::QuadIter<'_>,
    mut writer: W,
) -> Result<usize, StoreError> {
    let mut ser = RdfSerializer::from_format(RdfFormat::NQuads).for_writer(&mut writer);
    let mut count = 0usize;
    for quad in quads {
        let quad = quad?;
        ser.serialize_quad(quad.as_ref())?;
        count += 1;
    }
    ser.finish()?;
    Ok(count)
}

/// Monotonic source for [`TripleStore::cache_id`].
static NEXT_CACHE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Delete the bulk loader's staging files left in a store's directory.
///
/// Oxigraph's bulk loader writes its sorted runs as `bulk-<random>.sst`
/// beside the database and removes them after the ingest, or when the loader
/// is dropped. A process killed in between (`kill -9`, an OOM kill) runs
/// neither, and the files stay: unreferenced by the database, never
/// reclaimed, as large as the load they staged (the crash series in
/// docs/performance.md, "Delta versions at scale", counted them). Called
/// right after the database is opened, when its lock is held, so no loader of
/// this store can be running and every such file is garbage. Returns the
/// files removed.
fn remove_orphan_bulk_files(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let staging = name.starts_with("bulk-") && name.ends_with(".sst");
        if staging
            && entry.file_type().is_ok_and(|t| t.is_file())
            && std::fs::remove_file(entry.path()).is_ok()
        {
            removed += 1;
        }
    }
    if removed > 0 {
        tracing::warn!(
            "removed {removed} bulk-load staging file(s) an interrupted load left in {}",
            dir.display()
        );
    }
    removed
}

impl TripleStore {
    /// Open or create a persistent store at the given path.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        // Before any query is parsed: the accelerators' planners parse too.
        crate::geo::aggregates::register_with_parser();
        let store = Store::open(path)?;
        info!("Opened store at {}", path.display());
        // The database's lock is ours now: no bulk load of this store runs,
        // so staging files left beside it belong to a load that was killed.
        remove_orphan_bulk_files(path);
        let graph_index = GraphIndex::new();
        graph_index.rebuild(&store);
        let spatial_index = SpatialIndex::new();
        spatial_index.rebuild(&store);
        // The change log beside the store: settle whatever a crash left
        // pending, then check every graph's count against the last one the
        // log recorded, so a write the log never saw closes its chains.
        let changes = ChangeLog::open(Some(path))?;
        let contains = |q: &Quad| store.contains(q.as_ref()).unwrap_or(false);
        match changes.resolve_pending(&contains) {
            Ok((c, a, u)) if c + a + u > 0 => {
                info!("change log: {c} pending row(s) committed, {a} aborted, {u} unknown")
            }
            Err(e) => tracing::warn!("change log: pending rows not resolved: {e}"),
            _ => {}
        }
        let disagreed = changes.reconcile_counts(&graph_index.all_entries());
        if !disagreed.is_empty() {
            tracing::warn!(
                "change log: {} graph(s) changed outside the log; their chains are closed",
                disagreed.len()
            );
        }
        #[cfg(feature = "geometry3d")]
        let spatial_index_3d = {
            // Defer the (potentially large) WKT-Z scan: a persistent store may
            // already hold geometry, but the 3D R*-tree is consumed only by the
            // opt-in 3D-Tiles broad phase. Mark it dirty so the `spatial_index_3d()`
            // accessor builds it lazily on the first 3D request — matching the 2D
            // index's lazy `mark_dirty` write path — instead of paying a full scan
            // + parse on every boot for deployments that never serve a 3D tile.
            let idx = SpatialIndex3D::new();
            idx.mark_dirty();
            idx
        };
        Ok(Self {
            store: Arc::new(store),
            graph_index,
            spatial_index,
            #[cfg(feature = "geometry3d")]
            spatial_index_3d,
            parallel_mirror: ParallelMirror::from_env(),
            query_cache: QueryCache::from_env(),
            telemetry: Arc::new(Telemetry::new()),
            instance_id: next_instance_id(),
            void_stats_cache: std::sync::Arc::new(std::sync::Mutex::new(None)),
            void_scoped_cache: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            void_partition_cache: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            blank_node_mode: BlankNodeMode::default(),
            cache_id: NEXT_CACHE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            changes: Arc::new(changes),
            replication: Arc::new(Replication::from_env(Some(path))),
            persistent: true,
            user_functions: std::sync::Arc::new(std::sync::Mutex::new(
                crate::shacl::sparql_functions::Registry::from_env(),
            )),
            search_journal: Arc::new(SearchJournal::default()),
            geo_query_rewrite: crate::geo::query_rewrite::enabled_from_env(),
        })
        .inspect(replication::spawn_follower_if_configured)
    }

    /// Create an in-memory store (useful for testing).
    pub fn in_memory() -> Result<Self, StoreError> {
        crate::geo::aggregates::register_with_parser();
        let store = Store::new()?;
        let graph_index = GraphIndex::new();
        let spatial_index = SpatialIndex::new();
        #[cfg(feature = "geometry3d")]
        let spatial_index_3d = SpatialIndex3D::new();
        Ok(Self {
            store: Arc::new(store),
            graph_index,
            spatial_index,
            #[cfg(feature = "geometry3d")]
            spatial_index_3d,
            parallel_mirror: ParallelMirror::from_env(),
            query_cache: QueryCache::from_env(),
            telemetry: Arc::new(Telemetry::new()),
            instance_id: next_instance_id(),
            void_stats_cache: std::sync::Arc::new(std::sync::Mutex::new(None)),
            void_scoped_cache: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            void_partition_cache: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            blank_node_mode: BlankNodeMode::default(),
            cache_id: NEXT_CACHE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            changes: Arc::new(ChangeLog::open(None)?),
            replication: Arc::new(Replication::from_env(None)),
            persistent: false,
            user_functions: std::sync::Arc::new(std::sync::Mutex::new(
                crate::shacl::sparql_functions::Registry::from_env(),
            )),
            search_journal: Arc::new(SearchJournal::default()),
            geo_query_rewrite: crate::geo::query_rewrite::enabled_from_env(),
        })
        .inspect(replication::spawn_follower_if_configured)
    }

    /// Turn the GeoSPARQL Query Rewrite Extension on or off for this store
    /// (builder style; the default comes from `OTS_GEOSPARQL_QUERY_REWRITE_ENABLED`).
    pub fn with_geosparql_query_rewrite(mut self, enabled: bool) -> Self {
        self.geo_query_rewrite = enabled;
        self
    }

    /// Set the blank-node durability policy applied on import (builder style).
    pub fn with_blank_node_mode(mut self, mode: BlankNodeMode) -> Self {
        self.blank_node_mode = mode;
        self
    }

    /// Override the parallel-query mirror configuration (builder style) instead of
    /// reading it from the environment. `enabled` toggles the accelerator,
    /// `shards` is the subject-hash shard count (clamped to 1..=16), and
    /// `max_triples` is the memory cap above which it stays disabled.
    pub fn with_parallel_query(mut self, enabled: bool, shards: usize, max_triples: usize) -> Self {
        self.parallel_mirror = ParallelMirror::new(enabled, shards, max_triples);
        self
    }

    /// Override the query-result cache configuration (builder style; tests).
    pub fn with_query_cache(mut self, enabled: bool, max_entries: usize, max_rows: usize) -> Self {
        self.query_cache = QueryCache::new(enabled, max_entries, max_rows);
        self
    }

    /// Change capture on, with these caps (builder style; tests): the
    /// before-image scan cap and the payload cap, in quads. The log becomes
    /// an in-memory one, on regardless of `OTS_CHANGE_CAPTURE_ENABLED`.
    pub fn with_change_capture(mut self, max_scan: usize, max_payload: usize) -> Self {
        self.changes = Arc::new(
            ChangeLog::in_memory()
                .map(|l| l.with_caps(max_scan, max_payload))
                .unwrap_or_else(|_| ChangeLog::disabled()),
        );
        self
    }

    /// Switch change capture off (builder style; tests).
    pub fn with_change_capture_disabled(mut self) -> Self {
        self.changes = Arc::new(ChangeLog::disabled());
        self
    }

    /// Replication role, temperature and scope (builder style; tests). The
    /// follower's bookmark stays in memory and no follower thread starts:
    /// tests drive [`Self::replicate_once`] themselves.
    pub fn with_replication(mut self, config: ReplicationConfig) -> Self {
        self.replication = Arc::new(Replication::with_config(config, None));
        self
    }

    /// Override the parallel mirror's rebuild quiet period (builder style;
    /// tests). `0` rebuilds eagerly on the first query after a write.
    ///
    /// The parity suite needs this: every test loads data and queries within
    /// microseconds, well inside the default 500 ms quiet window, so the mirror
    /// declined to build and BOTH sides of every "parity" assertion were the
    /// persistent store — the suite compared the engine against itself.
    pub fn with_parallel_rebuild_quiet_ms(self, ms: u64) -> Self {
        self.parallel_mirror.set_rebuild_quiet_ms(ms);
        self
    }

    /// Rebuild the in-memory query accelerator if writes have gone quiet and it
    /// is stale (see `ParallelMirror::ensure_fresh`); cheap when nothing changed.
    pub fn accelerator_tick(&self) {
        self.parallel_mirror.ensure_fresh(&self.store);
    }

    /// How many times the parallel mirror has been (re)built. Tests use it to
    /// prove the mirror was consulted rather than silently bypassed.
    pub fn parallel_build_count(&self) -> usize {
        self.parallel_mirror.build_count()
    }

    /// Bracket a write. Called at the top of every mutating path: the in-memory
    /// mirror is marked stale and the write generation bumped *before* the store
    /// mutates, and again when the returned guard drops (after the commit and
    /// the graph-index / text-index work that follows it). The window between
    /// a commit and its notification used to be invisible: a mirror rebuilt in
    /// it published clean while missing the committed quads, and generation
    /// checks could not tell a write was in progress at all.
    pub(crate) fn begin_write(&self) -> Result<WriteGuard<'_>, StoreError> {
        // A follower writes only what it replicates.
        if self.replication.read_only() && !replication::applying() {
            return Err(StoreError::ReadOnly(
                self.replication.leader_url().unwrap_or_default(),
            ));
        }
        // The outermost guard only: a nested primitive is the same write.
        if self.parallel_mirror.writes_in_flight() == 0 {
            self.telemetry.record_write();
        }
        self.parallel_mirror.write_started();
        self.query_cache.invalidate();
        changes::enter_write();
        let tracked = search_journal::enter(&self.search_journal);
        Ok(WriteGuard(self, self.changes.last_seq(), tracked))
    }

    /// What the writes since the text index last looked touched (see
    /// [`super::search_journal`]). Recording starts with
    /// [`SearchJournal::enable`].
    pub fn search_journal(&self) -> &Arc<SearchJournal> {
        &self.search_journal
    }

    /// A claim for a writer that keeps the text index in step with its own
    /// writes (see [`SearchClaim`]).
    pub fn claim_search_index(&self) -> SearchClaim {
        SearchClaim::new(self.search_journal.clone())
    }

    /// Record that the open write may change `graphs` (`None` = default graph).
    fn touch_graphs(&self, graphs: impl IntoIterator<Item = Option<String>>) {
        if !self.search_journal.enabled() {
            return;
        }
        search_journal::record(
            &self.search_journal,
            Touched {
                graphs: graphs.into_iter().collect(),
                ..Touched::default()
            },
        );
    }

    /// Record that the open write may insert or delete `quads`.
    fn touch_quads<'q>(&self, quads: impl IntoIterator<Item = &'q Quad>) {
        if !self.search_journal.enabled() {
            return;
        }
        // Past the per-write cap only the graphs are kept, so a bulk load
        // never copies its quads for this.
        let mut touched = Touched::default();
        for q in quads {
            if touched.quads.len() < search_journal::MAX_WRITE_QUADS {
                touched.quads.push(q.clone());
            } else {
                touched.graphs.insert(search_journal::graph_key(q));
            }
        }
        if !touched.graphs.is_empty() {
            let spilled = std::mem::take(&mut touched.quads);
            touched
                .graphs
                .extend(spilled.iter().map(search_journal::graph_key));
        }
        search_journal::record(&self.search_journal, touched);
    }

    /// Record that the open write cannot bound what it changes.
    fn touch_all(&self) {
        if !self.search_journal.enabled() {
            return;
        }
        search_journal::record(
            &self.search_journal,
            Touched {
                all: true,
                ..Touched::default()
            },
        );
    }

    /// Record an update's effect: its exact quads when known, else its
    /// statically known target graphs (whole-graph operations on named
    /// graphs included), else everything.
    fn touch_update(
        &self,
        sparql: &str,
        exact: Option<(&[Quad], &[Quad])>,
        targets: Option<&[Option<String>]>,
    ) {
        if !self.search_journal.enabled() {
            return;
        }
        match (exact, targets) {
            (Some((ins, del)), _) => self.touch_quads(ins.iter().chain(del)),
            (None, Some(targets)) => self.touch_graphs(targets.iter().cloned()),
            (None, None) => match Self::search_update_targets(sparql) {
                Some(targets) => self.touch_graphs(targets),
                None => self.touch_all(),
            },
        }
    }

    /// The graphs an update may change, as the search journal needs them:
    /// [`Self::static_update_targets`] plus `CLEAR` / `DROP` / `LOAD` of one
    /// graph (an entailment re-run clears its graph every time, which must
    /// not cost a whole-store text rebuild). `None` for `ALL` / `NAMED`
    /// targets, a variable template graph or a parse miss.
    fn search_update_targets(sparql: &str) -> Option<Vec<Option<String>>> {
        use opengraph::spargebra::algebra::GraphTarget;
        use opengraph::spargebra::term::{GraphName, GraphNamePattern};
        use opengraph::spargebra::GraphUpdateOperation;

        let parsed = crate::sparql::parser().parse_update(sparql).ok()?;
        let ground = |g: &GraphName| match g {
            GraphName::NamedNode(nn) => Some(nn.as_str().to_string()),
            GraphName::DefaultGraph => None,
        };
        let mut targets: Vec<Option<String>> = Vec::new();
        for op in &parsed.operations {
            match op {
                GraphUpdateOperation::InsertData { data } => {
                    targets.extend(data.iter().map(|q| ground(&q.graph_name)));
                }
                GraphUpdateOperation::DeleteData { data } => {
                    targets.extend(data.iter().map(|q| ground(&q.graph_name)));
                }
                GraphUpdateOperation::DeleteInsert { delete, insert, .. } => {
                    for g in delete
                        .iter()
                        .map(|q| &q.graph_name)
                        .chain(insert.iter().map(|q| &q.graph_name))
                    {
                        match g {
                            GraphNamePattern::NamedNode(nn) => {
                                targets.push(Some(nn.as_str().to_string()))
                            }
                            GraphNamePattern::DefaultGraph => targets.push(None),
                            GraphNamePattern::Variable(_) => return None,
                        }
                    }
                }
                GraphUpdateOperation::Clear { graph, .. }
                | GraphUpdateOperation::Drop { graph, .. } => match graph {
                    GraphTarget::NamedNode(nn) => targets.push(Some(nn.as_str().to_string())),
                    GraphTarget::DefaultGraph => targets.push(None),
                    GraphTarget::NamedGraphs | GraphTarget::AllGraphs => return None,
                },
                GraphUpdateOperation::Load { destination, .. } => targets.push(ground(destination)),
                // An empty graph has no literals.
                GraphUpdateOperation::Create { .. } => {}
            }
        }
        targets.sort();
        targets.dedup();
        Some(targets)
    }

    /// Writes currently in progress (between `begin_write` and its guard's drop).
    pub fn writes_in_flight(&self) -> usize {
        self.parallel_mirror.writes_in_flight()
    }

    /// The workload telemetry rings (see [`Telemetry`]).
    pub fn telemetry(&self) -> &Telemetry {
        &self.telemetry
    }

    /// The change log: one row per graph per write, sequenced in commit
    /// order (see [`ChangeLog`]).
    pub fn changes(&self) -> &ChangeLog {
        &self.changes
    }

    /// The change log as a handle a background task can keep (the retention
    /// timer, [`crate::store::changes::spawn_retention_sweep`]).
    pub fn changes_shared(&self) -> Arc<ChangeLog> {
        self.changes.clone()
    }

    /// This node's replication role and, on a follower, where it stands
    /// (see [`Replication`]).
    pub fn replication(&self) -> &Replication {
        &self.replication
    }

    /// Whether the store is RocksDB-backed (see the `persistent` field).
    pub fn is_persistent(&self) -> bool {
        self.persistent
    }

    /// The accelerator's clean in-memory copy of the whole store, if one is
    /// published and no write has landed since (a peek — never builds).
    pub fn mirror_full_copy(&self) -> Option<Arc<Store>> {
        self.parallel_mirror.full_copy()
    }

    /// The `sh:SPARQLFunction`s every query of this store sees (see the
    /// `user_functions` field), discovered once per write generation.
    fn registered_functions(&self) -> crate::shacl::sparql_functions::Functions {
        use crate::shacl::sparql_functions as sf;
        let gen = self.write_generation();
        let graphs = match self.user_functions.lock() {
            Ok(registry) => match registry.lookup(gen) {
                Ok(fns) => return fns,
                Err(graphs) => graphs,
            },
            Err(_) => return Arc::default(),
        };
        // Discovered without holding the lock: it reads the store.
        let fns: sf::Functions = Arc::new(if graphs.is_empty() {
            Vec::new()
        } else {
            sf::designated_functions(self, &graphs, builtin_function_iris())
        });
        if let Ok(mut registry) = self.user_functions.lock() {
            registry.store_discovered(gen, fns.clone());
        }
        fns
    }

    /// Designate the graphs whose `sh:SPARQLFunction`s every query sees, in
    /// place of `OTS_SPARQL_FUNCTION_GRAPHS`. Each must be
    /// `urn:system:functions` or lie under `urn:system:functions:` — graphs
    /// only an admin can write; `Err` names the first that does not.
    pub fn set_function_graphs(&self, graphs: &[String]) -> Result<(), String> {
        use crate::shacl::sparql_functions as sf;
        if let Some(bad) = graphs.iter().find(|g| !sf::is_designatable_graph(g)) {
            return Err(format!(
                "<{bad}> cannot be a function graph: it must be <{}> or start with {}:",
                sf::DESIGNATED_GRAPH,
                sf::DESIGNATED_GRAPH
            ));
        }
        self.user_functions
            .lock()
            .map_err(|_| "function registry lock poisoned".to_string())?
            .set_graphs(graphs.to_vec());
        // A cached result may have been computed with the old set.
        self.query_cache.invalidate();
        Ok(())
    }

    /// Whether `graph` is a function graph an admin designated: its
    /// `sh:SPARQLFunction`s are registered for every query already.
    pub(crate) fn designates_function_graph(&self, graph: &str) -> bool {
        self.user_functions
            .lock()
            .map(|r| r.designates(graph))
            .unwrap_or(false)
    }

    /// Make every query of this store — a scratch store a write gate
    /// validates in — see exactly the `sh:SPARQLFunction`s every query of
    /// `main` sees, whatever this store holds. A shapes run in the scratch
    /// store then computes what the same run would compute in `main`.
    pub fn inherit_registered_functions(&self, main: &TripleStore) {
        let fns = main.registered_functions();
        let graphs = main
            .user_functions
            .lock()
            .map(|r| r.designated_graphs())
            .unwrap_or_default();
        if let Ok(mut registry) = self.user_functions.lock() {
            registry.inherit(fns, graphs);
        }
        self.query_cache.invalidate();
    }

    /// The blank-node durability policy currently in effect.
    pub fn blank_node_mode(&self) -> BlankNodeMode {
        self.blank_node_mode
    }

    /// Apply the configured blank-node policy to a freshly-parsed quad batch.
    ///
    /// Canonicalization/Skolemization are whole-batch operations, so callers
    /// must materialise the quads first (see [`Self::load_reader`]).
    fn apply_blank_node_mode(&self, quads: Vec<Quad>) -> Vec<Quad> {
        // A dataset's own opt-in, for this import, wins over the store's mode.
        if import_skolem_base().is_some() {
            return apply_import_skolem(quads);
        }
        match self.blank_node_mode {
            BlankNodeMode::Preserve => quads,
            BlankNodeMode::Canonical => opengraph::canonical::stable_relabel(&quads),
            BlankNodeMode::Skolem => {
                opengraph::skolem::skolemize(&quads, opengraph::DEFAULT_SKOLEM_BASE).0
            }
        }
    }

    /// Access the underlying Oxigraph store for direct index queries.
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Process-unique store identity for cache keying (stable across clones).
    pub fn cache_id(&self) -> u64 {
        self.cache_id
    }

    /// Build query options with all registered custom functions (GeoSPARQL, RDF 1.2, etc.).
    /// The store's write generation: bumped on every mutation. Lets read-side
    /// caches key on "has anything changed" instead of rescanning per request.
    pub fn write_generation(&self) -> u64 {
        self.query_cache.generation()
    }

    /// Process-unique id of this store instance (shared by clones). With
    /// [`write_generation`](Self::write_generation) it identifies a store
    /// state for caches that outlive a single call.
    pub fn instance_id(&self) -> u64 {
        self.instance_id
    }

    /// Whole-store VoID statistics over default *and* named graphs, cached
    /// until the next write. The DCAT catalogue used to run three DISTINCT
    /// scans over the default graph only on every anonymous request — and
    /// report 0 distinct subjects for a store whose data sits in named graphs.
    pub fn void_stats(&self) -> VoidStats {
        let generation = self.write_generation();
        if let Ok(guard) = self.void_stats_cache.lock() {
            if let Some((g, stats)) = guard.as_ref() {
                if *g == generation {
                    return *stats;
                }
            }
        }
        let count = |q: &str| -> usize {
            match self.query(q) {
                Ok(oxigraph::sparql::QueryResults::Solutions(mut sols)) => sols
                    .next()
                    .and_then(|r| r.ok())
                    .and_then(|r| match r.get(0) {
                        Some(oxigraph::model::Term::Literal(l)) => l.value().parse().ok(),
                        _ => None,
                    })
                    .unwrap_or(0),
                _ => 0,
            }
        };
        let stats = VoidStats {
            triples: self.len().unwrap_or(0),
            distinct_subjects: count(
                "SELECT (COUNT(DISTINCT ?s) AS ?c) WHERE { { ?s ?p ?o } UNION { GRAPH ?g { ?s ?p ?o } } }",
            ),
            distinct_predicates: count(
                "SELECT (COUNT(DISTINCT ?p) AS ?c) WHERE { { ?s ?p ?o } UNION { GRAPH ?g { ?s ?p ?o } } }",
            ),
            distinct_objects: count(
                "SELECT (COUNT(DISTINCT ?o) AS ?c) WHERE { { ?s ?p ?o } UNION { GRAPH ?g { ?s ?p ?o } } }",
            ),
            named_graphs: self.named_graphs().map(|g| g.len()).unwrap_or(0),
        };
        if let Ok(mut guard) = self.void_stats_cache.lock() {
            *guard = Some((generation, stats));
        }
        stats
    }

    /// VoID statistics over the named graphs in `graphs` only — what a caller
    /// who reads exactly those graphs may learn about the store, where
    /// [`Self::void_stats`] counts every graph, private and system ones too.
    /// `triples` sums the graphs' sizes; the distinct counts are over their
    /// union; `named_graphs` counts the ones that exist. Cached per graph set
    /// until the next write.
    pub fn void_stats_over(&self, graphs: &std::collections::HashSet<String>) -> VoidStats {
        let mut key: Vec<String> = graphs.iter().cloned().collect();
        key.sort_unstable();
        let generation = self.write_generation();
        if let Ok(guard) = self.void_scoped_cache.lock() {
            if let Some((g, stats)) = guard.get(&key) {
                if *g == generation {
                    return *stats;
                }
            }
        }
        let present: Vec<&String> = match self.named_graphs() {
            Ok(all) => {
                let all: std::collections::HashSet<String> =
                    all.into_iter().map(|g| g.into_string()).collect();
                key.iter().filter(|g| all.contains(*g)).collect()
            }
            Err(_) => Vec::new(),
        };
        let stats = if present.is_empty() {
            VoidStats::default()
        } else {
            let values: String = present
                .iter()
                .map(|g| format!("<{}>", crate::store::escape_sparql_iri(g)))
                .collect::<Vec<_>>()
                .join(" ");
            let count = |var: &str| -> usize {
                let q = format!(
                    "SELECT (COUNT(DISTINCT ?{var}) AS ?c) WHERE {{ VALUES ?g {{ {values} }} GRAPH ?g {{ ?s ?p ?o }} }}"
                );
                match self.query(&q) {
                    Ok(oxigraph::sparql::QueryResults::Solutions(mut sols)) => sols
                        .next()
                        .and_then(|r| r.ok())
                        .and_then(|r| match r.get(0) {
                            Some(oxigraph::model::Term::Literal(l)) => l.value().parse().ok(),
                            _ => None,
                        })
                        .unwrap_or(0),
                    _ => 0,
                }
            };
            VoidStats {
                triples: present
                    .iter()
                    .map(|g| self.count_graph(Some(g.as_str())).unwrap_or(0))
                    .sum(),
                distinct_subjects: count("s"),
                distinct_predicates: count("p"),
                distinct_objects: count("o"),
                named_graphs: present.len(),
            }
        };
        if let Ok(mut guard) = self.void_scoped_cache.lock() {
            if guard.len() >= VOID_SCOPED_CACHE_CAP && !guard.contains_key(&key) {
                guard.clear();
            }
            guard.insert(key, (generation, stats));
        }
        stats
    }

    /// VoID class and property partitions over the named graphs in `graphs`:
    /// each class with its distinct instances, each property with its triples,
    /// at most `limit` of each (most frequent first), the distinct class count
    /// and up to three example subjects. Cached per graph set until the next
    /// write.
    ///
    /// Partitions name the classes and predicates in the data, so callers
    /// compute them over graphs the reader may read — a dataset's readable
    /// graphs — and never over a store-wide aggregate, which would name the
    /// vocabulary of graphs the reader may not see.
    pub fn void_partitions_over(
        &self,
        graphs: &std::collections::HashSet<String>,
        limit: usize,
    ) -> std::sync::Arc<VoidPartitions> {
        let mut key: Vec<String> = graphs.iter().cloned().collect();
        key.sort_unstable();
        let key = (key, limit);
        let generation = self.write_generation();
        if let Ok(guard) = self.void_partition_cache.lock() {
            if let Some((g, parts)) = guard.get(&key) {
                if *g == generation {
                    return std::sync::Arc::clone(parts);
                }
            }
        }
        let values: String = key
            .0
            .iter()
            .filter_map(|g| oxigraph::model::NamedNode::new(g.as_str()).ok())
            .map(|g| g.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        let mut parts = VoidPartitions::default();
        if !values.is_empty() {
            let rows = |q: &str| -> Vec<(String, usize)> {
                match self.query(q) {
                    Ok(oxigraph::sparql::QueryResults::Solutions(sols)) => sols
                        .flatten()
                        .filter_map(|r| {
                            let iri = match r.get(0) {
                                Some(oxigraph::model::Term::NamedNode(n)) => n.as_str().to_string(),
                                _ => return None,
                            };
                            let n = match r.get(1) {
                                Some(oxigraph::model::Term::Literal(l)) => {
                                    l.value().parse().ok()?
                                }
                                _ => 0,
                            };
                            Some((iri, n))
                        })
                        .collect(),
                    _ => Vec::new(),
                }
            };
            let take = limit.saturating_add(1);
            parts.classes = rows(&format!(
                "SELECT ?c (COUNT(DISTINCT ?s) AS ?n) WHERE {{ VALUES ?g {{ {values} }} \
                 GRAPH ?g {{ ?s a ?c }} FILTER(isIRI(?c)) }} GROUP BY ?c ORDER BY DESC(?n) ?c LIMIT {take}"
            ));
            parts.properties = rows(&format!(
                "SELECT ?p (COUNT(*) AS ?n) WHERE {{ VALUES ?g {{ {values} }} \
                 GRAPH ?g {{ ?s ?p ?o }} }} GROUP BY ?p ORDER BY DESC(?n) ?p LIMIT {take}"
            ));
            parts.truncated = parts.classes.len() > limit || parts.properties.len() > limit;
            parts.classes.truncate(limit);
            parts.properties.truncate(limit);
            parts.class_count = match self.query(&format!(
                "SELECT (COUNT(DISTINCT ?c) AS ?n) WHERE {{ VALUES ?g {{ {values} }} \
                 GRAPH ?g {{ ?s a ?c }} FILTER(isIRI(?c)) }}"
            )) {
                Ok(oxigraph::sparql::QueryResults::Solutions(mut sols)) => sols
                    .next()
                    .and_then(|r| r.ok())
                    .and_then(|r| match r.get(0) {
                        Some(oxigraph::model::Term::Literal(l)) => l.value().parse().ok(),
                        _ => None,
                    })
                    .unwrap_or(0),
                _ => 0,
            };
            parts.examples = rows(&format!(
                "SELECT DISTINCT ?s WHERE {{ VALUES ?g {{ {values} }} \
                 GRAPH ?g {{ ?s ?p ?o }} FILTER(isIRI(?s)) }} LIMIT 3"
            ))
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        }
        let parts = std::sync::Arc::new(parts);
        if let Ok(mut guard) = self.void_partition_cache.lock() {
            if guard.len() >= VOID_SCOPED_CACHE_CAP && !guard.contains_key(&key) {
                guard.clear();
            }
            guard.insert(key, (generation, std::sync::Arc::clone(&parts)));
        }
        parts
    }

    /// What the linkset graph `graph` links: its link predicates (those with
    /// IRI objects), at most `limit`, and the namespace most link objects
    /// share. Not cached: a linkset is one graph, and the catalogue asks only
    /// for linksets the reader may read.
    pub fn void_linkset(&self, graph: &str, limit: usize) -> VoidLinkset {
        let Ok(g) = oxigraph::model::NamedNode::new(graph) else {
            return VoidLinkset::default();
        };
        let mut out = VoidLinkset::default();
        if let Ok(oxigraph::sparql::QueryResults::Solutions(sols)) = self.query(&format!(
            "SELECT ?p (COUNT(*) AS ?n) WHERE {{ GRAPH {g} {{ ?s ?p ?o FILTER(isIRI(?o)) }} }} \
             GROUP BY ?p ORDER BY DESC(?n) ?p LIMIT {limit}"
        )) {
            for r in sols.flatten() {
                if let (
                    Some(oxigraph::model::Term::NamedNode(p)),
                    Some(oxigraph::model::Term::Literal(n)),
                ) = (r.get(0), r.get(1))
                {
                    out.predicates
                        .push((p.as_str().to_string(), n.value().parse().unwrap_or(0)));
                }
            }
        }
        if let Ok(oxigraph::sparql::QueryResults::Solutions(mut sols)) = self.query(&format!(
            "SELECT ?ns (COUNT(*) AS ?n) WHERE {{ GRAPH {g} {{ ?s ?p ?o FILTER(isIRI(?o)) }} \
             BIND(REPLACE(STR(?o), \"[^/#]*$\", \"\") AS ?ns) }} GROUP BY ?ns ORDER BY DESC(?n) ?ns LIMIT 1"
        )) {
            out.object_space = sols
                .next()
                .and_then(|r| r.ok())
                .and_then(|r| match r.get(0) {
                    Some(oxigraph::model::Term::Literal(l)) if !l.value().is_empty() => {
                        Some(l.value().to_string())
                    }
                    _ => None,
                });
        }
        out
    }

    /// Query options for every query of this store: the server's own
    /// functions plus the `sh:SPARQLFunction`s of the admin-designated function
    /// graphs. A function a shapes graph declares is not here; it belongs to
    /// that graph's runs ([`Self::query_options_for_shapes`]).
    pub fn query_options(&self) -> SparqlEvaluator {
        self.query_options_with_budget().0
    }

    /// [`Self::query_options`], also returning the budget its `SERVICE` calls
    /// share — whose token the caller may attach to cancel the query at the
    /// federation deadline (see [`Self::query_federated`]).
    fn query_options_with_budget(
        &self,
    ) -> (SparqlEvaluator, Arc<crate::sparql::federation::QueryBudget>) {
        let budget = Arc::new(crate::sparql::federation::QueryBudget::default());
        let opts = with_functions(
            builtin_options(Arc::clone(&budget)),
            &self.registered_functions(),
        );
        (opts, budget)
    }

    /// Query options for a run of `shapes_graph` (SHACL validation and
    /// rules): [`Self::query_options`] plus the `sh:SPARQLFunction`s the
    /// shapes graph declares. `Err` when one of them would redefine an `xsd:`
    /// cast, a function the server registers or a designated graph's
    /// function: the run must fail rather than compute with something else.
    pub(crate) fn query_options_for_shapes(
        &self,
        shapes_graph: &str,
    ) -> Result<SparqlEvaluator, String> {
        let registered = self.registered_functions();
        // A designated function graph used as a shapes graph: its functions
        // are registered already.
        let designated = self
            .user_functions
            .lock()
            .map(|r| r.designates(shapes_graph))
            .unwrap_or(false);
        let declared = if designated {
            Vec::new()
        } else {
            crate::shacl::sparql_functions::shapes_graph_functions(
                self,
                shapes_graph,
                &registered,
                builtin_function_iris(),
            )?
        };
        Ok(with_functions(
            with_functions(
                builtin_options(Arc::new(crate::sparql::federation::QueryBudget::default())),
                &registered,
            ),
            &declared,
        ))
    }

    /// Execute a SPARQL query (SELECT, CONSTRUCT, ASK, DESCRIBE).
    pub fn query(&self, sparql: &str) -> Result<QueryResults<'static>, StoreError> {
        self.query_cancellable(sparql, None)
    }

    /// [`Self::query`] with a cancellation token: once `cancel` is cancelled
    /// the evaluation stops at its next step and the results end in an error.
    ///
    /// The HTTP endpoints cancel at their query timeout. They used to answer
    /// "Query execution timed out" and leave the evaluation running on its
    /// blocking thread to the end: a correlated `NOT EXISTS` that timed out in
    /// the store comparison kept a core busy through every query after it.
    pub fn query_cancellable(
        &self,
        sparql: &str,
        cancel: Option<&oxigraph::sparql::CancellationToken>,
    ) -> Result<QueryResults<'static>, StoreError> {
        // Result cache: a repeated, *deterministic* query is answered from a small
        // LRU keyed by the (already ACL-scoped) query string and invalidated on
        // every write — so a hit is the exact result the engine would compute.
        // A federated (SERVICE) query is never *stored* (`is_cacheable`, on the
        // put path), so it can never be a hit: nothing about the query text is
        // inspected before the lookup — that scan on every call, hits included,
        // tripled the cost of a cached point query.
        // Ask before reading the clock: `Instant::now()` and the ring's lock
        // were 40 % of a cache hit, and only a sampled query needs either.
        // The exit counters are exact regardless.
        let t0 = self.telemetry.should_time().then(std::time::Instant::now);
        if let Some((cached, shape)) = self.query_cache.get(sparql) {
            self.telemetry
                .record_query(Served::CacheHit, t0.map(|t| t.elapsed()), shape);
            return Ok(cached);
        }
        // Snapshot the generation BEFORE evaluating: a write that commits while
        // this query runs must invalidate the result, not be stamped onto it.
        let gen = self.query_cache.generation();
        // A global `COUNT(*)` is answered from the maintained count index in a
        // few microseconds and needs no syntax tree, so it is asked before the
        // classifier — whose verdict costs a parse. Asking first cost such a
        // query 3.0 us -> 6.8 us, which the perf gate caught.
        if let Some(fast) = self.try_fast_count(sparql) {
            let shape = QueryShape {
                analytical: true,
                aggregate_text: true,
            };
            let results = self.query_cache.put(sparql, gen, fast, shape);
            self.telemetry
                .record_query(Served::FastCount, t0.map(|t| t.elapsed()), shape);
            return Ok(results);
        }
        // GeoSPARQL Query Rewrite: relation patterns also match derived
        // relations. The cache stays keyed by the text the caller sent.
        let rewritten = self.geo_rewrite_query_text(sparql);
        let eval = rewritten.as_deref().unwrap_or(sparql);
        // The shape bits, once per uncached evaluation: the classifier reads
        // the syntax tree (the mirror reuses its verdict rather than parsing
        // again), and the bits are stamped on the cache entry so a hit
        // inherits them. The tree is kept for the engine at the end of the
        // pipeline, which used to parse the text a second time.
        let parsed = crate::sparql::parser().parse_query(eval).ok();
        let class = parsed.as_ref().and_then(parallel::classify_query);
        let shape = QueryShape {
            analytical: class == Some(ParClass::Aggregate),
            aggregate_text: QueryShape::mentions_aggregate(eval),
        };
        let (results, served) = self.query_uncached(eval, class, parsed, cancel)?;
        let results = self.query_cache.put(sparql, gen, results, shape);
        self.telemetry
            .record_query(served, t0.map(|t| t.elapsed()), shape);
        Ok(results)
    }

    /// The evaluation pipeline behind [`Self::query`], without the result cache,
    /// naming the exit that answered. `class` is the parallel classifier's
    /// verdict and `parsed` the syntax tree it read (`None` when the text
    /// does not parse), both computed by the caller.
    fn query_uncached(
        &self,
        sparql: &str,
        class: Option<ParClass>,
        parsed: Option<SpargebraQuery>,
        cancel: Option<&oxigraph::sparql::CancellationToken>,
    ) -> Result<(QueryResults<'static>, Served), StoreError> {
        let options = || match cancel {
            Some(token) => self.query_options().with_cancellation_token(token.clone()),
            None => self.query_options(),
        };
        // Use char-boundary-safe slicing to avoid panics on multi-byte UTF-8 input.
        let prefix_end = (0..=sparql.len().min(200))
            .rfind(|&i| sparql.is_char_boundary(i))
            .unwrap_or(0);
        debug!("Executing query: {}", &sparql[..prefix_end]);
        // Fast path: a global `COUNT(*)` over a full triple scan is answered from
        // the maintained per-graph count index instead of materialising and then
        // discarding every solution tuple. Callgrind shows ~30% of COUNT(*) cost is
        // tuple build/copy (`InternalTuple::set`, `EncodedTerm::clone`, memcpy) —
        // pure waste when the projection is only a count. `query` asks this before
        // the classifier and returns; the check stays here for the paths that come
        // straight to `query_uncached`.
        if let Some(fast) = self.try_fast_count(sparql) {
            return Ok((fast, Served::FastCount));
        }
        // A federated query (`SERVICE`) is evaluated here, against the store,
        // never by the copies below: its time goes to the remotes, and this
        // path applies the `SERVICE ?var` rewrite and the deadline.
        if let Some(federated) = self.query_federated(sparql)? {
            return Ok((federated, Served::Engine));
        }
        // Multi-core path: a decomposable aggregate / `ASK` is evaluated across
        // subject-hash shards (the in-memory mirror) and merged, using every core
        // instead of one. Returns `None` — falling through to the single-store
        // evaluator below — for anything not provably safe, an over-cap store, or a
        // shard error, so results are identical to single-store evaluation.
        if let Some(parallel) = self
            .parallel_mirror
            .try_query(&self.store, sparql, class, options)
        {
            return Ok((parallel, Served::Shards));
        }
        // The columnar copy's own evaluator (P5): dictionary ids, sorted
        // permutations of the quads, a binary search per triple pattern. It
        // takes the work the *full copy* would otherwise do — it is consulted
        // after the shards, not before, because a decomposable aggregate is
        // 8–11x faster across the shards' cores than in one evaluator. Every
        // shape it does not implement exactly is declined and falls through.
        if let Some(columnar) = self.parallel_mirror.try_columnar_query(&self.store, sparql) {
            return Ok((columnar, Served::Columnar));
        }
        // In-memory full mirror: everything the shards can't decompose (joins,
        // grouped non-COUNT aggregates, large SELECTs) is served from an unsharded
        // RAM copy within the cap. RocksDB answers a multi-pattern join with one
        // point lookup per row — ~40x slower than the same join in memory — so this
        // is the biggest win for non-aggregate reads. Identical engine + data, so
        // results match; `None` (over cap / error) falls through to RocksDB.
        if let Some(full) = self
            .parallel_mirror
            .try_full_query(&self.store, sparql, options)
        {
            return Ok((full, Served::FullCopy));
        }
        // The shared parser reads a query exactly as the evaluator's own does
        // (`crate::sparql::parser`); a text it refused is parsed again here
        // only to report the error the way the evaluator words it.
        let prepared = match parsed {
            Some(query) => options().for_query(query),
            None => options().parse_query(sparql)?,
        };
        let results = prepared.on_store(&self.store).execute()?;
        Ok((results, Served::Engine))
    }

    /// Evaluate a query that contains a `SERVICE`, or `None` when it has
    /// none (the substring gate is the same as the result cache's; a false
    /// positive costs one parse). The query is parsed once; `SERVICE ?var`
    /// becomes a lateral join (`opengraph::service_var`) so the endpoint is
    /// bound when the call is made; and the evaluator carries the budget's
    /// cancellation token, so the query fails once its SERVICE calls pass the
    /// federation deadline (`OTS_SERVICE_DEADLINE_SECS`), `SILENT` or not.
    fn query_federated(&self, sparql: &str) -> Result<Option<QueryResults<'static>>, StoreError> {
        const NEEDLE: &[u8] = b"service";
        if !sparql
            .as_bytes()
            .windows(NEEDLE.len())
            .any(|w| w.eq_ignore_ascii_case(NEEDLE))
        {
            return Ok(None);
        }
        let mut parsed = crate::sparql::parser().parse_query(sparql)?;
        if !opengraph::service_var::has_service(&parsed) {
            return Ok(None);
        }
        if opengraph::service_var::mentions_service_variable(sparql) {
            opengraph::service_var::rewrite_service_var(&mut parsed);
        }
        let (opts, budget) = self.query_options_with_budget();
        let results = opts
            .with_cancellation_token(budget.token().clone())
            .for_query(parsed)
            .on_store(&self.store)
            .execute()?;
        if matches!(results, QueryResults::Boolean(_)) && budget.cancelled() {
            return Err(budget.deadline_error().into());
        }
        Ok(Some(budget.guard(results)))
    }

    /// Recognise `SELECT (COUNT(*) AS ?v) WHERE { ?s ?p ?o }` (optionally with a
    /// single default-graph `FROM <g>`) and answer it from the O(1) per-graph count
    /// index. Returns `None` for anything else, so the normal evaluator runs and
    /// results never change — this only short-circuits one exact, provably-safe
    /// shape (a single full-scan triple pattern over one graph; the count of a
    /// graph equals its triple count, no RDF-merge dedup involved).
    fn try_fast_count(&self, sparql: &str) -> Option<QueryResults<'static>> {
        // Cheap reject: must mention COUNT(*) (whitespace-insensitive) before parsing.
        if !sparql
            .chars()
            .filter(|c| !c.is_whitespace())
            .map(|c| c.to_ascii_lowercase())
            .collect::<String>()
            .contains("count(*)")
        {
            return None;
        }
        let parsed = crate::sparql::parser().parse_query(sparql).ok()?;
        let (pattern, dataset) = match &parsed {
            SpargebraQuery::Select {
                pattern, dataset, ..
            } => (pattern, dataset),
            _ => return None,
        };
        let (var_name, scope) = count_star_var(pattern)?;
        let named_in_dataset = |g: &str| -> bool {
            match dataset.as_ref().and_then(|ds| ds.named.as_ref()) {
                Some(named) => named.iter().any(|n| n.as_str() == g),
                None => true,
            }
        };
        let count = match scope {
            // `{ ?s ?p ?o }` over several `FROM` graphs — their RDF merge, a
            // triple two of them hold counted once.
            CountScope::Default if dataset.as_ref().is_some_and(|ds| ds.default.len() > 1) => {
                self.merged_count(&dataset.as_ref()?.default)?
            }
            // `{ ?s ?p ?o }` — the query's default graph.
            CountScope::Default => {
                let graph: Option<String> = match dataset {
                    None => None,
                    Some(ds) => match ds.default.as_slice() {
                        [] if ds.named.is_some() => return None,
                        [] => None,
                        [g] => Some(g.as_str().to_string()),
                        _ => return None, // several: the arm above
                    },
                };
                self.graph_count_cached(graph.as_deref())
                    .or_else(|| self.count_graph(graph.as_deref()).ok())?
            }
            // `GRAPH <g> { ?s ?p ?o }` — one named graph, if it is in the dataset.
            CountScope::Named(g) => {
                if named_in_dataset(&g) {
                    self.graph_count_cached(Some(&g))
                        .or_else(|| self.count_graph(Some(&g)).ok())?
                } else {
                    0
                }
            }
            // `GRAPH ?g { ?s ?p ?o }` — every named graph in the dataset.
            CountScope::AnyNamed => self
                .graph_index
                .all_entries()
                .into_iter()
                .filter(|(k, _)| k.as_deref().is_some_and(named_in_dataset))
                .map(|(_, c)| c)
                .sum(),
        };
        let var = oxigraph::sparql::Variable::new(var_name).ok()?;
        let lit = Literal::new_typed_literal(
            count.to_string(),
            NamedNode::new_unchecked("http://www.w3.org/2001/XMLSchema#integer"),
        );
        let vars: Arc<[oxigraph::sparql::Variable]> = Arc::from(vec![var]);
        let sol = QuerySolution::from((vars.clone(), vec![Some(Term::Literal(lit))]));
        let iter = QuerySolutionIter::new(vars, std::iter::once(Ok(sol)));
        Some(QueryResults::Solutions(iter))
    }

    /// The number of triples in the RDF merge of `graphs` — `COUNT(*)` over a
    /// default graph of several `FROM` graphs, such as a dataset service's data
    /// graph and its shapes graph. The largest graph's count comes from the
    /// count index; every triple of the others is read and counted unless a
    /// graph before it in that order holds it too. `None` (the evaluator
    /// answers) when the other graphs hold more than [`MERGED_COUNT_MAX_READS`]
    /// triples together, or on a read error. The evaluator scanned and merged
    /// every graph: 2.8 s for a 3.5M-triple data graph and its shapes graph.
    fn merged_count(&self, graphs: &[NamedNode]) -> Option<usize> {
        let mut sized: Vec<(&NamedNode, usize)> = Vec::with_capacity(graphs.len());
        for graph in graphs {
            // `FROM <g> FROM <g>` merges a graph with itself.
            if sized.iter().any(|(seen, _)| *seen == graph) {
                continue;
            }
            let count = self
                .graph_count_cached(Some(graph.as_str()))
                .or_else(|| self.count_graph(Some(graph.as_str())).ok())?;
            sized.push((graph, count));
        }
        sized.sort_by_key(|g| std::cmp::Reverse(g.1));
        let ((_, largest), others) = sized.split_first()?;
        if others.iter().map(|(_, count)| count).sum::<usize>() > MERGED_COUNT_MAX_READS {
            return None;
        }
        let mut total = *largest;
        for (i, (graph, _)) in others.iter().enumerate() {
            // `others[i]` is `sized[i + 1]`: the graphs before it are `sized[..=i]`.
            let before = &sized[..=i];
            for quad in self.store.quads_for_pattern(
                None,
                None,
                None,
                Some(GraphNameRef::NamedNode(graph.as_ref())),
            ) {
                let quad = quad.ok()?;
                let mut held = false;
                for (earlier, _) in before {
                    let probe = QuadRef::new(
                        quad.subject.as_ref(),
                        quad.predicate.as_ref(),
                        quad.object.as_ref(),
                        GraphNameRef::NamedNode(earlier.as_ref()),
                    );
                    if self.store.contains(probe).ok()? {
                        held = true;
                        break;
                    }
                }
                if !held {
                    total += 1;
                }
            }
        }
        Some(total)
    }

    /// The query text with the GeoSPARQL Query Rewrite applied, or `None`
    /// when it is off or the query has no relation pattern.
    fn geo_rewrite_query_text(&self, sparql: &str) -> Option<String> {
        self.geo_query_rewrite
            .then(|| crate::geo::query_rewrite::rewrite_query_text(sparql))
            .flatten()
    }

    /// As [`Self::geo_rewrite_query_text`], for the `WHERE` clauses of an update.
    fn geo_rewrite_update_text(&self, sparql: &str) -> Option<String> {
        self.geo_query_rewrite
            .then(|| crate::geo::query_rewrite::rewrite_update_text(sparql))
            .flatten()
    }

    /// Execute a SPARQL UPDATE operation.
    pub fn update(&self, sparql: &str) -> Result<(), StoreError> {
        let _w = self.begin_write()?;
        let rewritten = self.geo_rewrite_update_text(sparql);
        let sparql = rewritten.as_deref().unwrap_or(sparql);
        // Use char-boundary-safe slicing to avoid panics on multi-byte UTF-8 input.
        let prefix_end = (0..=sparql.len().min(200))
            .rfind(|&i| sparql.is_char_boundary(i))
            .unwrap_or(0);
        debug!("Executing update: {}", &sparql[..prefix_end]);
        // Statically determine which graphs this UPDATE writes to *before*
        // mutating the store, so the per-graph count index can be surgically
        // recounted instead of fully rebuilt. A full rebuild rescans every named
        // graph — including a dataset's multi-million-triple `…/ifcowl` lift — so
        // doing it after each write turned the ~100 single-graph registry/audit/
        // migration `update()`s on the post-seed boot path into ~100 full-store
        // scans. `None` ⇒ targets can't be bounded (variable graph, CLEAR/DROP/
        // CREATE/LOAD, or a parse miss) ⇒ conservative full rebuild.
        let targets = Self::static_update_targets(sparql);
        // A ground update is simulated first (probes, not a scan), so its
        // row is the exact net delta; anything else is scanned or unknown.
        // The text index wants the same delta for a small update (a commit
        // record, a registry row): reconciling its quads is far cheaper than
        // re-reading the graph it lands in.
        let for_search = self.search_journal.enabled() && sparql.len() <= 64 * 1024;
        let exact = if (self.changes.enabled() || for_search) && targets.is_some() {
            self.ground_update_delta(sparql)
        } else {
            None
        };
        let prepared = self.query_options().parse_update(sparql)?;
        self.touch_update(
            sparql,
            exact
                .as_ref()
                .map(|(_, ins, del)| (ins.as_slice(), del.as_slice())),
            targets.as_deref(),
        );
        let counts = self.execute_update_captured(
            "update",
            prepared,
            targets.as_deref(),
            exact
                .as_ref()
                .map(|(_, ins, del)| (ins.as_slice(), del.as_slice())),
        )?;
        match (targets, counts) {
            // The write knows what it did to each graph: no rescan.
            (Some(_), Some(counts)) => self.apply_count_changes(&counts),
            (Some(targets), None) => self
                .graph_index
                .recount_specific_graphs(&self.store, &targets),
            (None, _) => self.graph_index.rebuild(&self.store),
        }
        Ok(())
    }

    /// Bring the count index up to date with what a write knows it did.
    fn apply_count_changes(&self, changes: &[CountChange]) {
        for change in changes {
            let graph = match change {
                CountChange::By(g, _) | CountChange::To(g, _) => g.clone(),
            };
            match change {
                CountChange::By(g, delta) => {
                    if self.graph_index.get_count(g.as_deref()).is_none() {
                        // A graph the index never saw: count it once.
                        self.graph_index
                            .recount_specific_graphs(&self.store, std::slice::from_ref(g));
                        continue;
                    }
                    self.graph_index.adjust(g.as_deref(), *delta);
                }
                CountChange::To(g, n) => self.graph_index.set(g.as_deref(), *n),
            }
            self.drop_if_emptied(graph.as_deref());
        }
    }

    /// As a recount does (see `GraphIndex::recount_specific_graphs`): a
    /// named graph a write emptied leaves the index unless it still exists
    /// as an explicitly created, empty graph.
    fn drop_if_emptied(&self, graph: Option<&str>) {
        let Some(iri) = graph else { return };
        if self.graph_index.get_count(graph) != Some(0) {
            return;
        }
        if let Ok(nn) = NamedNodeRef::new(iri) {
            if !self.store.contains_named_graph(nn).unwrap_or(true) {
                self.graph_index.remove(graph);
            }
        }
    }

    /// Per graph, `added − removed` of an exact delta.
    fn count_changes_of(added: &[Quad], removed: &[Quad]) -> Vec<CountChange> {
        let mut by: std::collections::BTreeMap<Option<String>, i64> =
            std::collections::BTreeMap::new();
        for q in added {
            *by.entry(Self::graph_key_of(q)).or_default() += 1;
        }
        for q in removed {
            *by.entry(Self::graph_key_of(q)).or_default() -= 1;
        }
        by.into_iter().map(|(g, d)| CountChange::By(g, d)).collect()
    }

    /// The count changes a set of rows describes, or `None` when one of them
    /// does not know its graph's change.
    fn count_changes_of_deltas(deltas: &[GraphDelta]) -> Option<Vec<CountChange>> {
        if deltas.is_empty() || deltas.iter().any(|d| d.extent == changes::Extent::Unknown) {
            return None;
        }
        Some(
            deltas
                .iter()
                .map(|d| match d.post_count {
                    Some(n) => CountChange::To(d.graph.clone(), n),
                    None => CountChange::By(d.graph.clone(), d.added_n as i64 - d.removed_n as i64),
                })
                .collect(),
        )
    }

    // ─── Change capture ───────────────────────────────────────────────────────

    /// Run a prepared update inside one transaction, recording its rows:
    /// exact when the caller simulated a ground update, a before/after scan
    /// of the static targets when they are known and small enough, unknown
    /// otherwise. The commit is the repo's own call, inside the log's
    /// sequence section, so `seq` order is commit order (delta note §4.3).
    ///
    /// Returns what the write did to each graph's count when it knows —
    /// always for a ground update, for a scanned one when it was recorded —
    /// so the caller adjusts the count index instead of rescanning.
    fn execute_update_captured(
        &self,
        origin: &'static str,
        prepared: oxigraph::sparql::PreparedSparqlUpdate,
        targets: Option<&[Option<String>]>,
        exact: Option<(&[Quad], &[Quad])>,
    ) -> Result<Option<Vec<CountChange>>, StoreError> {
        let pre_count = self.pre_count();
        let intent = self.changes.begin(origin, targets, &pre_count);
        let scan = self.scan_targets(intent.is_some(), targets, exact.is_some());
        let before: Vec<(Option<String>, Vec<Quad>)> = scan
            .iter()
            .flatten()
            .map(|g| (g.clone(), self.graph_quads(g.as_deref())))
            .collect();
        let mut tx = self.store.start_transaction()?;
        if let Err(e) = prepared.on_transaction(&mut tx).execute() {
            drop(tx);
            if let Some(intent) = intent {
                self.changes.abort(intent);
            }
            return Err(e.into());
        }
        let deltas = if intent.is_some() {
            self.deltas_for(&tx, exact, scan.as_deref(), before, targets)
        } else {
            Vec::new()
        };
        let counts = match exact {
            Some((added, removed)) => Some(Self::count_changes_of(added, removed)),
            None => Self::count_changes_of_deltas(&deltas),
        };
        self.changes
            .commit_with(intent, deltas, || tx.commit().map_err(StoreError::from))?;
        Ok(counts)
    }

    /// The graphs to scan for a before-image: only when a row will be
    /// written, the targets are known, no exact delta is in hand, and their
    /// summed counts fit the scan cap.
    fn scan_targets(
        &self,
        recording: bool,
        targets: Option<&[Option<String>]>,
        exact: bool,
    ) -> Option<Vec<Option<String>>> {
        if !recording || exact {
            return None;
        }
        let t = targets?;
        let total: usize = t
            .iter()
            .map(|g| self.graph_index.get_count(g.as_deref()).unwrap_or(0))
            .sum();
        (total <= self.changes.max_scan()).then(|| t.to_vec())
    }

    /// The rows of a write, from what is known after it ran and before it
    /// committed: the exact delta, the before/after diff, or unknown.
    fn deltas_for(
        &self,
        tx: &oxigraph::store::Transaction<'_>,
        exact: Option<(&[Quad], &[Quad])>,
        scan: Option<&[Option<String>]>,
        before: Vec<(Option<String>, Vec<Quad>)>,
        targets: Option<&[Option<String>]>,
    ) -> Vec<GraphDelta> {
        if let Some((added, removed)) = exact {
            return Self::deltas_by_graph(added, removed, self.changes.max_payload());
        }
        if scan.is_some() {
            return before
                .into_iter()
                .map(|(g, pre)| {
                    let post = Self::tx_graph_quads(tx, g.as_deref());
                    let (added, removed) = changes::diff_quads(&pre, &post);
                    let n = post.len();
                    GraphDelta::full(g, added, removed).with_post_count(n)
                })
                .collect();
        }
        targets
            .map(|t| t.iter().map(|g| GraphDelta::unknown(g.clone())).collect())
            .unwrap_or_default()
    }

    /// Group an exact delta by graph: full rows when the whole payload fits
    /// the cap, exact counts per graph otherwise.
    fn deltas_by_graph(added: &[Quad], removed: &[Quad], max_payload: usize) -> Vec<GraphDelta> {
        let mut by_graph: std::collections::BTreeMap<Option<String>, (Vec<Quad>, Vec<Quad>)> =
            std::collections::BTreeMap::new();
        let full = added.len() + removed.len() <= max_payload;
        for q in added {
            let e = by_graph.entry(Self::graph_key_of(q)).or_default();
            if full {
                e.0.push(q.clone());
            }
        }
        for q in removed {
            let e = by_graph.entry(Self::graph_key_of(q)).or_default();
            if full {
                e.1.push(q.clone());
            }
        }
        if full {
            by_graph
                .into_iter()
                .map(|(g, (a, r))| GraphDelta::full(g, a, r))
                .collect()
        } else {
            let count = |quads: &[Quad], g: &Option<String>| {
                quads.iter().filter(|q| Self::graph_key_of(q) == *g).count()
            };
            by_graph
                .into_keys()
                .map(|g| {
                    let (a, r) = (count(added, &g), count(removed, &g));
                    GraphDelta::counts(g, a, r, None)
                })
                .collect()
        }
    }

    /// Whether `g` is a version's own graph, whose rows keep counts only.
    fn is_snapshot_key(g: &Option<String>) -> bool {
        g.as_deref().is_some_and(|g| g.contains("/version/"))
    }

    /// The quads that would be new in each graph of `graphs` (duplicates
    /// within the batch and quads already stored do not count; quads of
    /// other graphs are not probed). A version-snapshot graph gets exact
    /// counts and no payload: its copy is not worth storing twice, and the
    /// count lets the count index follow a copy batch by batch instead of
    /// recounting the growing graph after each one (delta note §2.2).
    ///
    /// A named graph that holds nothing yet (one seek) is not probed: every
    /// distinct quad of it is new. That is the common bulk load — a new
    /// graph — where a probe per quad cost a fifth of the load at 9M quads.
    /// A graph's new quads are kept only up to the payload cap; past it the
    /// row has counts only and the copies would be dropped unread.
    fn fresh_by_graph(
        &self,
        quads: &[Quad],
        graphs: &[Option<String>],
    ) -> Result<Vec<GraphDelta>, StoreError> {
        // Keyed by the quad's own graph IRI: no allocation per quad.
        fn key(q: &Quad) -> Option<&str> {
            match &q.graph_name {
                GraphName::NamedNode(n) => Some(n.as_str()),
                _ => None,
            }
        }
        // Per wanted graph: whether its quads must be probed.
        let mut probe: std::collections::HashMap<Option<&str>, bool> =
            std::collections::HashMap::with_capacity(graphs.len());
        for g in graphs {
            let empty = match g.as_deref() {
                Some(iri) => self
                    .store
                    .quads_for_pattern(
                        None,
                        None,
                        None,
                        Some(GraphNameRef::NamedNode(NamedNodeRef::new_unchecked(iri))),
                    )
                    .next()
                    .is_none(),
                // The default graph's key also stands for blank-node graphs.
                None => false,
            };
            probe.insert(g.as_deref(), !empty);
        }
        let max_payload = self.changes.max_payload();
        let mut seen: std::collections::HashSet<&Quad> =
            std::collections::HashSet::with_capacity(quads.len());
        let mut fresh: std::collections::HashMap<Option<&str>, Vec<Quad>> =
            std::collections::HashMap::new();
        let mut fresh_n: std::collections::HashMap<Option<&str>, usize> =
            std::collections::HashMap::new();
        for q in quads {
            let g = key(q);
            let Some(&must_probe) = probe.get(&g) else {
                continue;
            };
            if !seen.insert(q) || (must_probe && self.store.contains(q.as_ref())?) {
                continue;
            }
            let n = fresh_n.entry(g).or_default();
            *n += 1;
            // The quads themselves only while the row can still carry them.
            if *n <= max_payload && !g.is_some_and(|g| g.contains("/version/")) {
                fresh.entry(g).or_default().push(q.clone());
            } else if *n == max_payload + 1 {
                fresh.remove(&g);
            }
        }
        Ok(graphs
            .iter()
            .map(|g| {
                let n = fresh_n.get(&g.as_deref()).copied().unwrap_or(0);
                if Self::is_snapshot_key(g) || n > max_payload {
                    GraphDelta::counts(g.clone(), n, 0, None)
                } else {
                    let quads = fresh.remove(&g.as_deref()).unwrap_or_default();
                    GraphDelta::full(g.clone(), quads, Vec::new())
                }
            })
            .collect())
    }

    /// The count index as the log's pre-write count: complete after the
    /// open-time rebuild, so a graph it does not list has no quads.
    fn pre_count(&self) -> impl Fn(Option<&str>) -> Option<usize> + '_ {
        move |g| Some(self.graph_index.get_count(g).unwrap_or(0))
    }

    fn graph_key_of(q: &Quad) -> Option<String> {
        match &q.graph_name {
            GraphName::NamedNode(n) => Some(n.as_str().to_string()),
            _ => None,
        }
    }

    fn graph_name_ref(graph: Option<&str>) -> Option<GraphNameRef<'_>> {
        match graph {
            None => Some(GraphNameRef::DefaultGraph),
            Some(iri) => NamedNodeRef::new(iri).ok().map(GraphNameRef::NamedNode),
        }
    }

    /// Every quad of a graph, from the store.
    fn graph_quads(&self, graph: Option<&str>) -> Vec<Quad> {
        match Self::graph_name_ref(graph) {
            Some(name) => self
                .store
                .quads_for_pattern(None, None, None, Some(name))
                .flatten()
                .collect(),
            None => Vec::new(),
        }
    }

    /// Every quad of a graph, as an uncommitted transaction sees it.
    fn tx_graph_quads(tx: &oxigraph::store::Transaction<'_>, graph: Option<&str>) -> Vec<Quad> {
        match Self::graph_name_ref(graph) {
            Some(name) => tx
                .quads_for_pattern(None, None, None, Some(name))
                .flatten()
                .collect(),
            None => Vec::new(),
        }
    }

    /// Statically determine the set of graphs a SPARQL UPDATE writes to, so the
    /// per-graph count index can be surgically recounted instead of fully rebuilt.
    ///
    /// Returns `Some(targets)` only when *every* operation writes to graphs whose
    /// IRIs are known at parse time: the ground `GRAPH <iri>` blocks of
    /// `INSERT DATA` / `DELETE DATA`, and the literal `GRAPH <iri>` templates of
    /// `DELETE/INSERT … WHERE`. Each target is `Option<String>` (`None` = default
    /// graph); a write's count delta is confined to the graphs named in its
    /// delete/insert *templates* — the `WHERE`/`USING` clauses only match, they
    /// never write — so recounting exactly those keeps every count correct.
    ///
    /// Returns `None` — "do a full rebuild" — whenever the effect can't be bounded
    /// to statically-known graphs: a variable graph target (`GRAPH ?g`), any
    /// `LOAD`/`CLEAR`/`CREATE`/`DROP` (which add or remove whole graph entries),
    /// or a parse failure. Conservative by construction: when in doubt, rebuild.
    fn static_update_targets(sparql: &str) -> Option<Vec<Option<String>>> {
        use opengraph::spargebra::term::{GraphName, GraphNamePattern};
        use opengraph::spargebra::GraphUpdateOperation;

        let parsed = crate::sparql::parser().parse_update(sparql).ok()?;
        // Ground `GraphName` (DATA blocks): NamedNode or DefaultGraph, never a var.
        let ground = |g: &GraphName| match g {
            GraphName::NamedNode(nn) => Some(nn.as_str().to_string()),
            GraphName::DefaultGraph => None,
        };
        let mut targets: Vec<Option<String>> = Vec::new();
        for op in &parsed.operations {
            match op {
                GraphUpdateOperation::InsertData { data } => {
                    targets.extend(data.iter().map(|q| ground(&q.graph_name)));
                }
                GraphUpdateOperation::DeleteData { data } => {
                    targets.extend(data.iter().map(|q| ground(&q.graph_name)));
                }
                GraphUpdateOperation::DeleteInsert { delete, insert, .. } => {
                    // Both delete and insert templates can write; a variable graph
                    // target can resolve to graphs we can't enumerate → full rebuild.
                    for g in delete
                        .iter()
                        .map(|q| &q.graph_name)
                        .chain(insert.iter().map(|q| &q.graph_name))
                    {
                        match g {
                            GraphNamePattern::NamedNode(nn) => {
                                targets.push(Some(nn.as_str().to_string()))
                            }
                            GraphNamePattern::DefaultGraph => targets.push(None),
                            GraphNamePattern::Variable(_) => return None,
                        }
                    }
                }
                // CLEAR / DROP / CREATE of one named graph (or of the default
                // graph), and LOAD into one, touch exactly that graph — the
                // index recount drops a dropped graph's entry, and the change
                // log scans it like any bounded target. Treating them as
                // unbounded made every `CLEAR GRAPH <g>` a store-scoped
                // unknown row, which closes every chain in the store. Only
                // `ALL` / `NAMED` stay unbounded.
                GraphUpdateOperation::Clear { graph, .. }
                | GraphUpdateOperation::Drop { graph, .. } => {
                    use opengraph::spargebra::algebra::GraphTarget;
                    match graph {
                        GraphTarget::NamedNode(nn) => targets.push(Some(nn.as_str().to_string())),
                        GraphTarget::DefaultGraph => targets.push(None),
                        GraphTarget::NamedGraphs | GraphTarget::AllGraphs => return None,
                    }
                }
                GraphUpdateOperation::Create { graph, .. } => {
                    targets.push(Some(graph.as_str().to_string()));
                }
                GraphUpdateOperation::Load { destination, .. } => {
                    targets.push(ground(destination));
                }
            }
        }
        // Many quads usually share one target graph (e.g. a registry INSERT DATA of
        // a dozen triples all in REGISTRY_GRAPH); dedup so that graph is recounted
        // once, not once per quad.
        targets.sort();
        targets.dedup();
        Some(targets)
    }

    /// M-5: Execute a SPARQL UPDATE using a surgical graph index update.
    ///
    /// Instead of rebuilding the entire graph count index after every write,
    /// only the graphs listed in `affected_iris` are re-counted.  When
    /// `full_rebuild` is true (e.g. CLEAR ALL / DROP ALL) a full rebuild is
    /// still performed.
    /// Run an update whose `WHERE` clauses read ONLY the union of `scope`: a
    /// SPARQL `USING` dataset is set on every DELETE/INSERT operation that does
    /// not declare one (`GRAPH <g>` patterns are unaffected). Without a scope
    /// the rules of the reasoners read the *unnamed default graph* only, which
    /// made every named graph — every dataset — invisible to
    /// `POST /api/reasoning/materialize`; this is how a reasoner materialises
    /// over a selected layer (a dataset's own graphs plus the model version it
    /// conforms to) instead of the whole store.
    pub fn update_scoped(&self, sparql: &str, scope: &[String]) -> Result<(), StoreError> {
        let _w = self.begin_write()?;
        let mut parsed = crate::sparql::parser()
            .parse_update(sparql)
            .map_err(|e| StoreError::Parse(format!("scoped update: {e}")))?;
        if self.geo_query_rewrite && crate::geo::query_rewrite::mentions_relation(sparql) {
            crate::geo::query_rewrite::rewrite_update(&mut parsed);
        }
        let default = Self::scope_graphs(scope)?;
        for op in &mut parsed.operations {
            if let spargebra::GraphUpdateOperation::DeleteInsert { using, .. } = op {
                if using.is_none() {
                    *using = Some(spargebra::algebra::QueryDataset {
                        default: default.clone(),
                        named: None,
                    });
                }
            }
        }
        let targets = Self::static_update_targets(sparql);
        let prepared = self.query_options().for_update(parsed);
        self.touch_update(sparql, None, targets.as_deref());
        let counts =
            self.execute_update_captured("update_scoped", prepared, targets.as_deref(), None)?;
        match (targets, counts) {
            (Some(_), Some(counts)) => self.apply_count_changes(&counts),
            (Some(targets), None) => self
                .graph_index
                .recount_specific_graphs(&self.store, &targets),
            (None, _) => self.graph_index.rebuild(&self.store),
        }
        Ok(())
    }

    /// The read-only counterpart of [`update_scoped`](Self::update_scoped): a
    /// query without its own `FROM` clauses evaluated against the union of
    /// `scope` as its default graph. Uncached.
    pub fn query_scoped(
        &self,
        sparql: &str,
        scope: &[String],
    ) -> Result<QueryResults<'static>, StoreError> {
        let mut parsed = crate::sparql::parser()
            .parse_query(sparql)
            .map_err(|e| StoreError::Parse(format!("scoped query: {e}")))?;
        if self.geo_query_rewrite && crate::geo::query_rewrite::mentions_relation(sparql) {
            crate::geo::query_rewrite::rewrite_query(&mut parsed);
        }
        let ds = spargebra::algebra::QueryDataset {
            default: Self::scope_graphs(scope)?,
            named: None,
        };
        match &mut parsed {
            spargebra::Query::Select { dataset, .. }
            | spargebra::Query::Construct { dataset, .. }
            | spargebra::Query::Describe { dataset, .. }
            | spargebra::Query::Ask { dataset, .. } => {
                if dataset.is_none() {
                    *dataset = Some(ds);
                }
            }
        }
        Ok(self
            .query_options()
            .for_query(parsed)
            .on_store(&self.store)
            .execute()?)
    }

    /// The default graph plus `extra`: the unnamed default graph followed by
    /// each named graph in `extra`.
    fn default_graph_plus(extra: &[String]) -> Result<Vec<GraphName>, StoreError> {
        let mut graphs = vec![GraphName::DefaultGraph];
        for g in Self::scope_graphs(extra)? {
            graphs.push(GraphName::NamedNode(g));
        }
        Ok(graphs)
    }

    /// Run an update whose `WHERE` clauses read the unnamed default graph
    /// *together with* the named graphs in `extra`. Operations that declare
    /// their own `USING` keep it, and named graphs stay reachable through
    /// `GRAPH`.
    ///
    /// This is what an unscoped reasoner uses: its input is the default graph
    /// and its consequences go to a named target graph, so with
    /// [`update`](Self::update) a rule whose premises were both derived never
    /// saw them. A SPARQL `USING` can only name IRIs, so it cannot express
    /// "the unnamed graph plus <g>"; the prepared update's dataset can.
    pub fn update_over(&self, sparql: &str, extra: &[String]) -> Result<(), StoreError> {
        let _w = self.begin_write()?;
        let parsed = crate::sparql::parser()
            .parse_update(sparql)
            .map_err(|e| StoreError::Parse(format!("update over default graph: {e}")))?;
        // One entry per DELETE/INSERT operation, in order — the operations
        // oxigraph keeps a dataset for — saying whether it declared `USING`.
        let declared: Vec<bool> = parsed
            .operations
            .iter()
            .filter_map(|op| match op {
                spargebra::GraphUpdateOperation::DeleteInsert { using, .. } => {
                    Some(using.is_some())
                }
                _ => None,
            })
            .collect();
        let default = Self::default_graph_plus(extra)?;
        let targets = Self::static_update_targets(sparql);
        let mut prepared = self.query_options().for_update(parsed);
        for (dataset, declared) in prepared.using_datasets_mut().zip(declared) {
            if !declared {
                dataset.set_default_graph(default.clone());
            }
        }
        self.touch_update(sparql, None, targets.as_deref());
        self.execute_update_captured("update_over", prepared, targets.as_deref(), None)?;
        match targets {
            Some(targets) => self
                .graph_index
                .recount_specific_graphs(&self.store, &targets),
            None => self.graph_index.rebuild(&self.store),
        }
        Ok(())
    }

    /// The read-only counterpart of [`update_over`](Self::update_over): a
    /// query without its own `FROM` clauses reads the unnamed default graph
    /// together with the named graphs in `extra`. Uncached.
    pub fn query_over(
        &self,
        sparql: &str,
        extra: &[String],
    ) -> Result<QueryResults<'static>, StoreError> {
        let parsed = crate::sparql::parser()
            .parse_query(sparql)
            .map_err(|e| StoreError::Parse(format!("query over default graph: {e}")))?;
        let declared = match &parsed {
            spargebra::Query::Select { dataset, .. }
            | spargebra::Query::Construct { dataset, .. }
            | spargebra::Query::Describe { dataset, .. }
            | spargebra::Query::Ask { dataset, .. } => dataset.is_some(),
        };
        let mut prepared = self.query_options().for_query(parsed);
        if !declared {
            prepared
                .dataset_mut()
                .set_default_graph(Self::default_graph_plus(extra)?);
        }
        Ok(prepared.on_store(&self.store).execute()?)
    }

    /// Evaluate a caller-supplied CONSTRUCT query read-only, confined to `scope`.
    ///
    /// This is the safe way to run SPARQL that came from *data* — a SHACL-AF
    /// rule body, say, which any writer of a dataset can upload. Three things
    /// make it safe, and all three matter:
    ///
    /// * it is a **query**, so the grammar itself rules out writing, dropping
    ///   or naming a destination graph — a CONSTRUCT template cannot carry a
    ///   `GRAPH` clause. The caller decides where the resulting triples go;
    /// * the dataset is [confined](confine_dataset) to `scope`, *replacing*
    ///   whatever `FROM` / `FROM NAMED` the query declared — unlike
    ///   [`query_scoped`](Self::query_scoped), which only fills in a dataset
    ///   the query left unset and leaves every named graph reachable;
    /// * variables are bound as **terms** through `bindings`, never pasted
    ///   into the text, so a focus node whose lexical form is hostile (a
    ///   literal `sh:targetNode`) cannot close a clause and open another; they
    ///   reach every scope of the query, as SHACL pre-binding defines it
    ///   ([`crate::sparql::prebind`]).
    ///
    /// `evaluator` supplies the functions the query may call: for a rule, the
    /// run's own ([`Self::query_options_for_shapes`]).
    pub fn construct_confined(
        &self,
        evaluator: SparqlEvaluator,
        query: &SpargebraQuery,
        scope: &[String],
        bindings: &[(&str, Term)],
    ) -> Result<Vec<Triple>, StoreError> {
        if !matches!(query, SpargebraQuery::Construct { .. }) {
            return Err(StoreError::Parse(
                "only a CONSTRUCT query can be evaluated confined".to_string(),
            ));
        }
        // The bindings reach every scope of the query, as SHACL pre-binding
        // defines it, and seed the evaluation so that triple patterns are
        // looked up by them (crate::sparql::prebind). Seeding alone let the
        // optimizer drop a `FILTER` whose `$this` no triple pattern binds, and
        // the rule never fired; the rewrite alone scanned every pattern in
        // full for each focus node. The rewrite also reaches a `$this` used in
        // an expression alone (`BIND (f($this) AS ?x)`).
        let mut query = query.clone();
        if self.geo_query_rewrite {
            crate::geo::query_rewrite::rewrite_query(&mut query);
        }
        let names: Vec<&str> = bindings.iter().map(|(n, _)| *n).collect();
        crate::sparql::prebind::rewrite(&mut query, &names).map_err(StoreError::Parse)?;
        let terms: Vec<(&str, &Term)> = bindings.iter().map(|(n, t)| (*n, t)).collect();
        let mut prepared = crate::sparql::prebind::prepare(evaluator.clone(), query, &terms)
            .map_err(StoreError::Parse)?;
        confine_dataset(prepared.dataset_mut(), scope)?;
        // A `sh:SPARQLFunction` the rule calls reads what the rule reads.
        let data = crate::shacl::sparql_functions::DataScope {
            source: crate::shacl::sparql_functions::ScopeSource::Store(&self.store),
            data_graphs: scope,
            evaluator: &evaluator,
        };
        match data.execute(prepared)? {
            QueryResults::Graph(triples) => Ok(triples.collect::<Result<Vec<_>, _>>()?),
            // A CONSTRUCT always evaluates to a graph; the other arms cannot
            // happen, and an empty result is the honest answer if they did.
            _ => Ok(Vec::new()),
        }
    }

    /// The SELECT counterpart of [`construct_confined`](Self::construct_confined),
    /// with caps: the query reads only the union of `scope` (its own `FROM` /
    /// `FROM NAMED` are replaced, no named graph stays reachable), variables
    /// in `bindings` are bound as terms, more than `max_rows` solutions is an
    /// error rather than a silent truncation, and the evaluation is cancelled
    /// once `timeout` has passed.
    pub fn select_confined(
        &self,
        query: &SpargebraQuery,
        scope: &[String],
        bindings: &[(&str, Term)],
        max_rows: usize,
        timeout: std::time::Duration,
    ) -> Result<Vec<QuerySolution>, StoreError> {
        if !matches!(query, SpargebraQuery::Select { .. }) {
            return Err(StoreError::Parse(
                "only a SELECT query can be evaluated by select_confined".to_string(),
            ));
        }
        let token = oxigraph::sparql::CancellationToken::new();
        let mut prepared = self
            .query_options()
            .with_cancellation_token(token.clone())
            .for_query(query.clone());
        confine_dataset(prepared.dataset_mut(), scope)?;
        let mut bound = prepared.on_store(&self.store);
        for (name, term) in bindings {
            let var = oxigraph::sparql::Variable::new(*name)
                .map_err(|e| StoreError::Parse(e.to_string()))?;
            bound = bound.substitute_variable(var, term.clone());
        }
        // A watchdog cancels the evaluation at the deadline; it stops as soon
        // as the query is done.
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        {
            let done = done.clone();
            let token = token.clone();
            let deadline = std::time::Instant::now() + timeout;
            std::thread::spawn(move || {
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    if std::time::Instant::now() >= deadline {
                        token.cancel();
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            });
        }
        let result = (|| {
            let QueryResults::Solutions(solutions) = bound.execute()? else {
                return Ok(Vec::new());
            };
            let mut rows = Vec::new();
            for solution in solutions {
                let solution = solution.map_err(|e| match e {
                    oxigraph::sparql::QueryEvaluationError::Cancelled => StoreError::Other(
                        format!("query cancelled after {} s", timeout.as_secs_f32()),
                    ),
                    other => StoreError::Evaluation(other),
                })?;
                if rows.len() >= max_rows {
                    return Err(StoreError::Other(format!(
                        "query matched more than {max_rows} rows"
                    )));
                }
                rows.push(solution);
            }
            Ok(rows)
        })();
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        result
    }

    /// As [`Self::bulk_insert_quads`], with the graphs to re-count taken from
    /// the quads themselves — including the unnamed default graph, which a
    /// caller cannot name in `affected_graphs`.
    pub fn insert_quads(&self, quads: Vec<Quad>) -> Result<(), StoreError> {
        let mut graphs: Vec<Option<String>> = quads.iter().map(Self::graph_key_of).collect();
        graphs.sort();
        graphs.dedup();
        let named: Vec<String> = graphs.iter().flatten().cloned().collect();
        self.bulk_insert_quads(quads, &named)?;
        if graphs.iter().any(Option::is_none) {
            self.graph_index
                .recount_specific_graphs(&self.store, &[None]);
        }
        Ok(())
    }

    fn scope_graphs(scope: &[String]) -> Result<Vec<oxigraph::model::NamedNode>, StoreError> {
        scope
            .iter()
            .map(|g| {
                oxigraph::model::NamedNode::new(g.as_str())
                    .map_err(|e| StoreError::Parse(format!("scope graph <{g}>: {e}")))
            })
            .collect()
    }

    pub fn update_targeted(
        &self,
        sparql: &str,
        affected_iris: &[String],
        full_rebuild: bool,
    ) -> Result<(), StoreError> {
        self.update_targeted_delta(sparql, affected_iris, full_rebuild)
            .map(|_| ())
    }

    /// As [`Self::update_targeted`], returning the exact `(inserted, deleted)`
    /// quads when the update is ground (`INSERT DATA` / `DELETE DATA` only),
    /// so derived indexes can be maintained incrementally; `None` otherwise.
    pub fn update_targeted_delta(
        &self,
        sparql: &str,
        affected_iris: &[String],
        full_rebuild: bool,
    ) -> Result<Option<QuadDelta>, StoreError> {
        let _w = self.begin_write()?;
        let rewritten = self.geo_rewrite_update_text(sparql);
        let sparql = rewritten.as_deref().unwrap_or(sparql);
        let prefix_end = (0..=sparql.len().min(200))
            .rfind(|&i| sparql.is_char_boundary(i))
            .unwrap_or(0);
        debug!("Executing targeted update: {}", &sparql[..prefix_end]);
        // A ground update (INSERT DATA / DELETE DATA only) has an exactly
        // knowable effect per graph: count it before executing and adjust the
        // index afterwards, instead of rescanning every affected graph — that
        // recount made a 500-quad insert into a 900k-quad graph cost a
        // 900k-quad scan (the HTTP write stall the scale benchmark measured).
        let exact = if full_rebuild {
            None
        } else {
            self.ground_update_delta(sparql)
        };
        // The log's targets: the graphs of the exact delta when there is one
        // (no second parse of the text), the statically known targets
        // otherwise, nothing when nothing records.
        let targets: Option<Vec<Option<String>>> = if !self.changes.enabled() {
            None
        } else if let Some((deltas, _, _)) = &exact {
            Some(deltas.iter().map(|(g, _)| g.clone()).collect())
        } else {
            Self::static_update_targets(sparql)
        };
        let prepared = self.query_options().parse_update(sparql)?;
        if self.search_journal.enabled() {
            match &exact {
                Some((_, ins, del)) => self.touch_quads(ins.iter().chain(del)),
                None => match Self::search_update_targets(sparql) {
                    Some(t) => self.touch_graphs(
                        t.into_iter()
                            .chain(affected_iris.iter().map(|g| Some(g.clone()))),
                    ),
                    None if !full_rebuild && !affected_iris.is_empty() => {
                        self.touch_graphs(affected_iris.iter().map(|g| Some(g.clone())))
                    }
                    None => self.touch_all(),
                },
            }
        }
        let counts = self.execute_update_captured(
            "update_targeted",
            prepared,
            targets.as_deref(),
            exact
                .as_ref()
                .map(|(_, ins, del)| (ins.as_slice(), del.as_slice())),
        )?;
        let mut result = None;
        match exact {
            Some((deltas, inserted, deleted)) if !affected_iris.is_empty() => {
                result = Some((inserted, deleted));
                let changes: Vec<CountChange> = deltas
                    .into_iter()
                    .map(|(g, d)| CountChange::By(g, d))
                    .collect();
                self.apply_count_changes(&changes);
            }
            // A recorded update that read its targets' after-images knows
            // their counts; no rescan.
            _ if !full_rebuild && targets.is_some() && counts.is_some() => {
                self.apply_count_changes(counts.as_deref().unwrap_or_default());
            }
            _ => {
                if full_rebuild || affected_iris.is_empty() {
                    self.graph_index.rebuild(&self.store);
                } else {
                    let graphs: Vec<Option<String>> =
                        affected_iris.iter().map(|s| Some(s.clone())).collect();
                    self.graph_index
                        .recount_specific_graphs(&self.store, &graphs);
                }
            }
        }
        Ok(result)
    }

    /// For an update made only of `INSERT DATA` / `DELETE DATA`, the exact
    /// per-graph change it will make (duplicates and no-ops excluded, ground
    /// quads checked against the store). `None` for anything else.
    /// spargebra's graph name → oxrdf's (None for a blank-node graph name,
    /// which a ground update cannot name deterministically).
    fn oxrdf_graph_name(g: &spargebra::term::GraphName) -> Option<GraphName> {
        match g {
            spargebra::term::GraphName::NamedNode(n) => {
                Some(GraphName::NamedNode(NamedNode::new_unchecked(n.as_str())))
            }
            spargebra::term::GraphName::DefaultGraph => Some(GraphName::DefaultGraph),
        }
    }

    #[allow(clippy::type_complexity)]
    fn ground_update_delta(
        &self,
        sparql: &str,
    ) -> Option<(Vec<(Option<String>, i64)>, Vec<Quad>, Vec<Quad>)> {
        use spargebra::GraphUpdateOperation;
        use std::collections::{HashMap, HashSet};

        fn graph_key(quad: &Quad) -> Option<Option<String>> {
            match &quad.graph_name {
                GraphName::NamedNode(n) => Some(Some(n.as_str().to_string())),
                GraphName::DefaultGraph => Some(None),
                GraphName::BlankNode(_) => None,
            }
        }

        /// The simulated state of one ground quad: `(quad, stored now, stored
        /// after the operations so far)`, in first-seen order.
        type Sim = Vec<(Quad, bool, bool)>;

        /// The slot for `quad`, seeded from the store the first time it is seen.
        fn slot(
            store: &Store,
            sim: &mut Sim,
            slots: &mut HashMap<Quad, usize>,
            quad: Quad,
        ) -> Option<usize> {
            if let Some(&i) = slots.get(&quad) {
                return Some(i);
            }
            let present = store.contains(quad.as_ref()).ok()?;
            sim.push((quad.clone(), present, present));
            slots.insert(quad, sim.len() - 1);
            Some(sim.len() - 1)
        }

        let parsed = crate::sparql::parser().parse_update(sparql).ok()?;
        // The operations are simulated in order against the store's current
        // state and the delta is the NET difference: `DELETE DATA {q}; INSERT
        // DATA {q}` with `q` stored changes nothing, and `INSERT DATA {q};
        // DELETE DATA {q}` with `q` absent changes nothing. Checking each
        // operation against the pre-update store instead reported -1 / +1 for
        // those, so the count index drifted and the text index dropped a
        // document for a quad still stored (or kept one for a quad never
        // stored).
        let mut sim: Sim = Vec::new();
        let mut slots: HashMap<Quad, usize> = HashMap::new();
        let mut deltas: HashMap<Option<String>, i64> = HashMap::new();
        let mut inserted: Vec<Quad> = Vec::new();
        for op in &parsed.operations {
            match op {
                GraphUpdateOperation::InsertData { data } => {
                    // A blank node in INSERT DATA is a fresh node, so its quad
                    // is always new; the same label twice in one operation is
                    // one node, hence one quad.
                    let mut op_bnodes: HashSet<Quad> = HashSet::new();
                    for q in data {
                        let quad = Quad::new(
                            q.subject.clone(),
                            q.predicate.clone(),
                            q.object.clone(),
                            Self::oxrdf_graph_name(&q.graph_name)?,
                        );
                        let key = graph_key(&quad)?;
                        let fresh_bnode = matches!(quad.subject, NamedOrBlankNode::BlankNode(_))
                            || matches!(quad.object, Term::BlankNode(_));
                        if fresh_bnode {
                            if op_bnodes.insert(quad.clone()) {
                                *deltas.entry(key).or_insert(0) += 1;
                                inserted.push(quad);
                            }
                            continue;
                        }
                        let i = slot(&self.store, &mut sim, &mut slots, quad)?;
                        sim[i].2 = true;
                    }
                }
                GraphUpdateOperation::DeleteData { data } => {
                    for q in data {
                        let quad = Quad::new(
                            NamedOrBlankNode::NamedNode(q.subject.clone()),
                            q.predicate.clone(),
                            Term::from(q.object.clone()),
                            Self::oxrdf_graph_name(&q.graph_name)?,
                        );
                        graph_key(&quad)?;
                        let i = slot(&self.store, &mut sim, &mut slots, quad)?;
                        sim[i].2 = false;
                    }
                }
                _ => return None,
            }
        }
        let mut deleted: Vec<Quad> = Vec::new();
        for (quad, before, after) in sim {
            if before == after {
                continue;
            }
            let key = graph_key(&quad)?;
            if after {
                *deltas.entry(key).or_insert(0) += 1;
                inserted.push(quad);
            } else {
                *deltas.entry(key).or_insert(0) -= 1;
                deleted.push(quad);
            }
        }
        Some((deltas.into_iter().collect(), inserted, deleted))
    }

    /// Execute multiple SPARQL UPDATE statements as ONE transaction.
    ///
    /// Every statement is parsed up front; the parsed updates then run in
    /// order inside a single oxigraph transaction, so a later statement sees
    /// the effect of an earlier one and the first failure — at parse time or
    /// at execution — aborts the whole batch with nothing applied. The graph
    /// index is rebuilt once at the end, amortising overhead across the batch
    /// (3-7x faster than individual `update()` calls).
    ///
    /// Each statement used to run as its own transaction while the endpoint
    /// documented the batch as atomic: a mid-batch failure left the earlier
    /// statements applied.
    pub fn batch_update(&self, statements: &[String]) -> Result<Vec<BatchStatement>, StoreError> {
        let _w = self.begin_write()?;
        let rolled_back = |failed_at: usize, err: String| -> Vec<BatchStatement> {
            (0..statements.len())
                .map(|i| {
                    if i == failed_at {
                        BatchStatement::Failed(err.clone())
                    } else {
                        BatchStatement::RolledBack
                    }
                })
                .collect()
        };
        // Parse everything first: a syntax error anywhere means nothing runs.
        let mut parsed: Vec<SpargebraUpdate> = Vec::with_capacity(statements.len());
        for (i, s) in statements.iter().enumerate() {
            match crate::sparql::parser().parse_update(s) {
                Ok(mut u) => {
                    if self.geo_query_rewrite && crate::geo::query_rewrite::mentions_relation(s) {
                        crate::geo::query_rewrite::rewrite_update(&mut u);
                    }
                    parsed.push(u)
                }
                Err(e) => return Ok(rolled_back(i, e.to_string())),
            }
        }

        // The batch's rows: exact when every statement is ground (one
        // simulation over the joined text), a before/after scan of the
        // static targets when known and small enough, unknown otherwise.
        let (targets, ground) = if self.changes.enabled() {
            let joined = statements.join(" ;\n");
            let targets = Self::static_update_targets(&joined);
            let ground = if targets.is_some() {
                self.ground_update_delta(&joined)
            } else {
                None
            };
            (targets, ground)
        } else {
            (None, None)
        };
        let exact = ground
            .as_ref()
            .map(|(_, ins, del)| (ins.as_slice(), del.as_slice()));
        if self.search_journal.enabled() {
            let joined = statements.join(" ;\n");
            self.touch_update(&joined, exact, targets.as_deref());
        }
        let pre_count = self.pre_count();
        let intent = self
            .changes
            .begin("batch_update", targets.as_deref(), &pre_count);
        let scan = self.scan_targets(intent.is_some(), targets.as_deref(), exact.is_some());
        let before: Vec<(Option<String>, Vec<Quad>)> = scan
            .iter()
            .flatten()
            .map(|g| (g.clone(), self.graph_quads(g.as_deref())))
            .collect();

        let opts = self.query_options();
        let mut tx = self.store.start_transaction()?;
        for (i, u) in parsed.into_iter().enumerate() {
            if let Err(e) = opts.clone().for_update(u).on_transaction(&mut tx).execute() {
                // Dropping the transaction without `commit` discards every
                // statement that ran before this one.
                drop(tx);
                if let Some(intent) = intent {
                    self.changes.abort(intent);
                }
                return Ok(rolled_back(i, e.to_string()));
            }
        }
        let deltas = if intent.is_some() {
            self.deltas_for(&tx, exact, scan.as_deref(), before, targets.as_deref())
        } else {
            Vec::new()
        };
        let counts = match exact {
            Some((added, removed)) => Some(Self::count_changes_of(added, removed)),
            None => Self::count_changes_of_deltas(&deltas),
        };
        self.changes
            .commit_with(intent, deltas, || tx.commit().map_err(StoreError::from))?;

        // The batch's count changes when it knows them, else one rebuild for
        // the whole batch.
        match counts {
            Some(counts) if targets.is_some() => self.apply_count_changes(&counts),
            _ => self.graph_index.rebuild(&self.store),
        }
        Ok(vec![BatchStatement::Applied; statements.len()])
    }

    /// Load RDF data from a reader with the given format.
    ///
    /// Blank nodes are handled per the store's [`BlankNodeMode`]. In `Preserve`
    /// mode a default-graph load streams straight into the store; otherwise the
    /// batch is materialised so canonical labeling / Skolemization can run before
    /// insertion (those are whole-dataset transforms and need the full set).
    pub fn load_reader(
        &self,
        reader: impl BufRead,
        format: RdfFormat,
        to_graph: Option<&str>,
    ) -> Result<(), StoreError> {
        self.load_reader_with_base(reader, format, None, to_graph)
    }

    /// Like [`Self::load_reader`], but resolves relative IRIs in the input against
    /// `base_iri`. Used by the LDP layer so an idiomatic `<>`-rooted request body
    /// attaches to the target resource IRI instead of being rejected as schemeless.
    pub fn load_reader_with_base(
        &self,
        reader: impl BufRead,
        format: RdfFormat,
        base_iri: Option<&str>,
        to_graph: Option<&str>,
    ) -> Result<(), StoreError> {
        let _w = self.begin_write()?;
        // Fast path: nothing to rewrite and no forced graph → stream directly.
        // JSON-LD takes the parse below: the bulk loader parses by itself and
        // has no document loader for remote contexts. So does a Skolemising
        // import, which rewrites blank nodes on the way in.
        if self.blank_node_mode == BlankNodeMode::Preserve
            && to_graph.is_none()
            && import_skolem_base().is_none()
            && !matches!(format, RdfFormat::JsonLd { .. })
        {
            // oxigraph 0.5: the bulk loader stages batches and only persists them on
            // an explicit `commit()` — dropping it without committing loses the data.
            let parser = Self::parser_for(format, base_iri)?;
            // Streamed: the graphs are only known once the data is in.
            self.touch_all();
            let intent = self.changes.begin("load_reader", None, &|_| None);
            if intent.is_some() {
                return self.load_streamed_recorded(parser, reader, intent);
            }
            // Streamed straight into the store with nothing recording it.
            let mut loader = self.store.bulk_loader();
            // Each quad is checked as it streams past: an ill-typed literal
            // fails the load before the loader commits anything.
            let quads = parser.rename_blank_nodes().for_reader(reader).map(
                |r| -> Result<Quad, StoreError> {
                    let q = r.map_err(|e| StoreError::Parse(e.to_string()))?;
                    super::literals::check_quad(q.as_ref())?;
                    Ok(q)
                },
            );
            loader.load_ok_quads::<StoreError, StoreError>(quads)?;
            loader.commit()?;
            info!("Data loaded successfully (streamed)");
            self.graph_index.rebuild(&self.store);
            self.spatial_index.mark_dirty();
            #[cfg(feature = "geometry3d")]
            self.spatial_index_3d.mark_dirty();
            return Ok(());
        }

        let quads = self.parse_quads(reader, format, base_iri, to_graph)?;
        self.insert_quads_and_reindex(quads, to_graph).map(|_| ())
    }

    /// The streamed load with the change log recording it: still streamed
    /// into one bulk-loader commit, but every quad is probed on its way past
    /// (up to the scan cap), so the rows are exact and per graph. It used to
    /// be one store-scoped unknown row, which closed every chain in the
    /// store — on every boot that seeded a multi-graph payload (delta note
    /// §8.5 Q2). A graph whose quads the budget did not cover is an unknown
    /// row for that graph alone.
    fn load_streamed_recorded(
        &self,
        parser: RdfParser,
        reader: impl BufRead,
        intent: Option<changes::Intent>,
    ) -> Result<(), StoreError> {
        const CHUNK: usize = 10_000;
        let mut tracker = FreshTracker::new(self.changes.max_scan());
        let mut loader = self.store.bulk_loader();
        let mut chunk: Vec<Quad> = Vec::with_capacity(CHUNK);
        let staged = (|| -> Result<(), StoreError> {
            // Blank nodes renamed, as the bulk loader's own parse does, and
            // every literal checked before anything commits.
            for q in parser.rename_blank_nodes().for_reader(reader) {
                let q = q.map_err(|e| StoreError::Parse(e.to_string()))?;
                super::literals::check_quad(q.as_ref())?;
                tracker.observe(&q, |q| Ok(self.store.contains(q.as_ref())?))?;
                chunk.push(q);
                if chunk.len() >= CHUNK {
                    loader.load_quads(std::mem::take(&mut chunk))?;
                }
            }
            loader.load_quads(std::mem::take(&mut chunk))?;
            // The SST files are written here, outside the sequence section,
            // which then holds only their ingestion, shared with other loads.
            loader.prepare()?;
            Ok(())
        })();
        if let Err(e) = staged {
            if let Some(intent) = intent {
                self.changes.abort(intent);
            }
            return Err(e);
        }
        let deltas = tracker.into_deltas();
        if deltas.is_empty() {
            // An empty input changed nothing: no row, not a store-scoped
            // unknown one.
            if let Some(intent) = intent {
                self.changes.abort(intent);
            }
            loader.commit()?;
            return Ok(());
        }
        let counts = Self::count_changes_of_deltas(&deltas);
        let unknown: Vec<Option<String>> = deltas
            .iter()
            .filter(|d| d.extent == changes::Extent::Unknown)
            .map(|d| d.graph.clone())
            .collect();
        let known: Vec<CountChange> = deltas
            .iter()
            .filter(|d| d.extent != changes::Extent::Unknown)
            .map(|d| CountChange::By(d.graph.clone(), d.added_n as i64))
            .collect();
        self.changes
            .commit_additive_with(intent, deltas, || loader.commit().map_err(StoreError::from))?;
        info!("Data loaded successfully (streamed, recorded)");
        match counts {
            Some(counts) => self.apply_count_changes(&counts),
            None => {
                self.apply_count_changes(&known);
                self.graph_index
                    .recount_specific_graphs(&self.store, &unknown);
            }
        }
        self.spatial_index.mark_dirty();
        #[cfg(feature = "geometry3d")]
        self.spatial_index_3d.mark_dirty();
        Ok(())
    }

    /// As [`Self::load_str`] into a named graph, returning the quads that were
    /// actually new (so callers can update derived indexes incrementally).
    pub fn load_str_delta(
        &self,
        data: &str,
        format: RdfFormat,
        to_graph: &str,
    ) -> Result<Vec<Quad>, StoreError> {
        let reader = BufReader::new(data.as_bytes());
        let quads = self.parse_quads(reader, format, None, Some(to_graph))?;
        self.insert_quads_and_reindex(quads, Some(to_graph))
    }

    /// Parse `reader` into quads, retargeting them into `to_graph` when one is
    /// given and applying the durable blank-node policy.
    ///
    /// Split out of [`Self::load_reader_with_base`] so a caller that must not
    /// mutate the store until the input is known-good — Graph Store PUT, which
    /// replaces a graph — can parse first and only then clear.
    fn parse_quads(
        &self,
        reader: impl BufRead,
        format: RdfFormat,
        base_iri: Option<&str>,
        to_graph: Option<&str>,
    ) -> Result<Vec<Quad>, StoreError> {
        // Embedded graph names from NQuads/TriG are preserved; triple formats
        // land in the default graph. Parse errors are propagated.
        let mut quads: Vec<Quad> =
            crate::jsonld::with_loader(Self::parser_for(format, base_iri)?.for_reader(reader))
                .map(|r| r.map_err(|e| StoreError::Parse(e.to_string())))
                .collect::<Result<Vec<_>, _>>()?;
        // Nothing is written from a body that holds an ill-typed literal.
        super::literals::check_quads(&quads)?;

        // Force everything into the target graph if one was requested.
        if let Some(graph_iri) = to_graph {
            let target = GraphName::NamedNode(
                NamedNode::new(graph_iri)
                    .map_err(|e| StoreError::Parse(format!("Invalid graph IRI: {}", e)))?,
            );
            quads = quads
                .into_iter()
                .map(|q| Quad::new(q.subject, q.predicate, q.object, target.clone()))
                .collect();
        }

        Ok(self.apply_blank_node_mode(quads))
    }

    /// Bulk-insert already-parsed quads and run the post-write index bookkeeping.
    fn insert_quads_and_reindex(
        &self,
        quads: Vec<Quad>,
        to_graph: Option<&str>,
    ) -> Result<Vec<Quad>, StoreError> {
        self.insert_quads_and_reindex_into(quads, to_graph, false)
    }

    /// [`Self::insert_quads_and_reindex`] for a caller that knows the target
    /// graph holds nothing (it just emptied it): every distinct quad is new,
    /// so the per-quad `contains` probe is skipped.
    fn insert_quads_and_reindex_into(
        &self,
        quads: Vec<Quad>,
        to_graph: Option<&str>,
        target_is_empty: bool,
    ) -> Result<Vec<Quad>, StoreError> {
        let _w = self.begin_write()?;
        // A graph-targeted load knows exactly how many quads are new (duplicates
        // within the batch and quads already stored do not count), so the graph
        // index is bumped by that number. Recounting the graph after every load
        // made each write O(graph): under the scale benchmark a 500-quad insert
        // into a 900k-quad graph took seconds, and concurrent writers stalled.
        // Which quads are new, as a mask over `quads` rather than a copy of
        // them: a 100 MB Graph Store POST is ~400k quads, and cloning the new
        // ones next to the parsed batch doubled the load's working set in the
        // 4 GiB container of the store comparison (issue #469).
        let fresh_mask: Option<Vec<bool>> = if to_graph.is_some() {
            let mut seen: std::collections::HashSet<&Quad> =
                std::collections::HashSet::with_capacity(quads.len());
            let mut mask = Vec::with_capacity(quads.len());
            for q in &quads {
                mask.push(seen.insert(q) && (target_is_empty || !self.store.contains(q.as_ref())?));
            }
            Some(mask)
        } else {
            None
        };
        fn fresh_of<'q>(quads: &'q [Quad], mask: &[bool]) -> Vec<&'q Quad> {
            quads
                .iter()
                .zip(mask)
                .filter_map(|(q, fresh)| fresh.then_some(q))
                .collect()
        }
        let fresh_len = fresh_mask
            .as_ref()
            .map(|m| m.iter().filter(|f| **f).count());
        // The rows: the fresh quads of a named target; per graph unknown for
        // a default-graph load, whose duplicates were never probed.
        let (targets, deltas): (Vec<Option<String>>, Vec<GraphDelta>) =
            match (to_graph, &fresh_mask) {
                (Some(g), Some(mask)) => {
                    let g = Some(g.to_string());
                    let n = fresh_len.unwrap_or(0);
                    let delta = if n <= self.changes.max_payload() {
                        GraphDelta::full(
                            g.clone(),
                            fresh_of(&quads, mask).into_iter().cloned().collect(),
                            Vec::new(),
                        )
                    } else {
                        GraphDelta::counts(g.clone(), n, 0, None)
                    };
                    (vec![g], vec![delta])
                }
                _ => {
                    let mut graphs: Vec<Option<String>> =
                        quads.iter().map(Self::graph_key_of).collect();
                    graphs.sort();
                    graphs.dedup();
                    // Probed when recording and within the scan cap: exact rows
                    // per graph. Otherwise unknown per graph, never guessed.
                    let deltas = if self.changes.enabled() && quads.len() <= self.changes.max_scan()
                    {
                        self.fresh_by_graph(&quads, &graphs)?
                    } else {
                        graphs.iter().cloned().map(GraphDelta::unknown).collect()
                    };
                    (graphs, deltas)
                }
            };
        let default_counts = if to_graph.is_none() {
            Self::count_changes_of_deltas(&deltas)
        } else {
            None
        };
        match &fresh_mask {
            Some(mask) => self.touch_quads(fresh_of(&quads, mask)),
            None => self.touch_graphs(targets.iter().cloned()),
        }
        let pre_count = self.pre_count();
        let intent = self.changes.begin("load", Some(&targets), &pre_count);
        let mut loader = self.store.bulk_loader();
        if let Err(e) = loader
            .load_quads(quads.iter().cloned())
            .and_then(|()| loader.prepare())
        {
            if let Some(intent) = intent {
                self.changes.abort(intent);
            }
            return Err(e.into());
        }
        // oxigraph 0.5: stage-then-commit (see load_reader_with_base); the
        // ingestion holds the section shared with other loads.
        self.changes
            .commit_additive_with(intent, deltas, || loader.commit().map_err(StoreError::from))?;

        info!("Data loaded successfully");
        let delta = match (to_graph, fresh_mask) {
            (Some(g), Some(mask)) => {
                if self.graph_index.get_count(Some(g)).is_some() {
                    self.graph_index.add(Some(g), fresh_len.unwrap_or(0));
                } else {
                    self.graph_index
                        .recount_specific_graphs(&self.store, &[Some(g.to_string())]);
                }
                // Move the new quads out of the batch; nothing is cloned.
                quads
                    .into_iter()
                    .zip(mask)
                    .filter_map(|(q, fresh)| fresh.then_some(q))
                    .collect()
            }
            _ => {
                match default_counts {
                    Some(counts) => self.apply_count_changes(&counts),
                    None => self.graph_index.rebuild(&self.store),
                }
                Vec::new()
            }
        };
        self.spatial_index.mark_dirty();
        #[cfg(feature = "geometry3d")]
        self.spatial_index_3d.mark_dirty();
        Ok(delta)
    }

    /// Load RDF data from a file, auto-detecting format from extension.
    pub fn load_file(&self, path: &Path) -> Result<(), StoreError> {
        let format = detect_format_from_path(path)?;
        let file = std::fs::File::open(path)?;
        let reader = BufReader::new(file);
        self.load_reader(reader, format, None)
    }

    /// Load RDF data from a string with the given format.
    pub fn load_str(
        &self,
        data: &str,
        format: RdfFormat,
        to_graph: Option<&str>,
    ) -> Result<(), StoreError> {
        let reader = BufReader::new(data.as_bytes());
        self.load_reader(reader, format, to_graph)
    }

    /// Error if any quad names a graph other than the default graph.
    ///
    /// Used on write paths where the caller was authorized for exactly one graph
    /// — an LDP resource, or a default-graph Graph Store write — so a body that
    /// smuggles triples into another named graph (TriG/N-Quads named graphs, a
    /// JSON-LD `@graph` with an `@id`) must be refused rather than written there,
    /// bypassing the per-graph ACL. Callers check this *before* inserting.
    fn reject_named_graphs(quads: &[Quad]) -> Result<(), StoreError> {
        if let Some(q) = quads
            .iter()
            .find(|q| !matches!(q.graph_name, GraphName::DefaultGraph))
        {
            let named = match &q.graph_name {
                GraphName::NamedNode(n) => n.as_str().to_string(),
                _ => "_:blank".to_string(),
            };
            return Err(StoreError::Parse(format!(
                "named graphs are not allowed here: the body writes into graph <{named}>. \
                 Load multi-graph data through the dataset import API."
            )));
        }
        Ok(())
    }

    /// Load `data` into the **default graph only**, rejecting a body that names a
    /// graph of its own (see [`Self::reject_named_graphs`]). Relative IRIs resolve
    /// against `base_iri` when given. Parses the whole body before inserting, so a
    /// rejected body writes nothing.
    pub fn load_str_triples_only(
        &self,
        data: &str,
        format: RdfFormat,
        base_iri: Option<&str>,
    ) -> Result<(), StoreError> {
        let quads = self.parse_quads(BufReader::new(data.as_bytes()), format, base_iri, None)?;
        Self::reject_named_graphs(&quads)?;
        self.insert_quads_and_reindex(quads, None)?;
        Ok(())
    }

    /// Load RDF data from a string, resolving relative IRIs against `base_iri`.
    pub fn load_str_with_base(
        &self,
        data: &str,
        format: RdfFormat,
        base_iri: &str,
        to_graph: Option<&str>,
    ) -> Result<(), StoreError> {
        let reader = BufReader::new(data.as_bytes());
        self.load_reader_with_base(reader, format, Some(base_iri), to_graph)
    }

    /// Build an [`RdfParser`] for `format`, optionally resolving relative IRIs
    /// against `base_iri`.
    fn parser_for(format: RdfFormat, base_iri: Option<&str>) -> Result<RdfParser, StoreError> {
        let parser = RdfParser::from_format(format);
        match base_iri {
            Some(base) => parser
                .with_base_iri(base)
                .map_err(|e| StoreError::Parse(format!("Invalid base IRI '{base}': {e}"))),
            None => Ok(parser),
        }
    }

    /// Resolve `from_graph` to the graph the dump/scan helpers read from.
    fn graph_ref(from_graph: Option<&str>) -> Result<GraphNameRef<'_>, StoreError> {
        match from_graph {
            Some(g) => Ok(GraphNameRef::NamedNode(
                NamedNodeRef::new(g)
                    .map_err(|e| StoreError::Parse(format!("Invalid IRI: {}", e)))?,
            )),
            None => Ok(GraphNameRef::DefaultGraph),
        }
    }

    /// Stream all triples from a graph in the specified format into `writer`.
    ///
    /// This is the primitive used by both the buffered [`Self::dump`] helper and
    /// the streaming HTTP response path — callers that want to avoid buffering
    /// multi-MB results in memory can pass an `axum`-backed writer directly.
    ///
    /// Emits no `@prefix` header: every IRI is written in full. Callers serving
    /// Turtle to a human want [`Self::dump_prefixed`] instead.
    pub fn dump_to_writer<W: Write>(
        &self,
        mut writer: W,
        format: RdfFormat,
        from_graph: Option<&str>,
    ) -> Result<(), StoreError> {
        let graph = Self::graph_ref(from_graph)?;

        let serializer = RdfSerializer::from_format(format);
        let mut ser = serializer.for_writer(&mut writer);
        for quad in self.store.quads_for_pattern(None, None, None, Some(graph)) {
            let quad = quad?;
            ser.serialize_triple(quad.as_ref())?;
        }
        ser.finish()?;
        Ok(())
    }

    /// Stream every quad in the store (default graph + all named graphs)
    /// into `writer` as N-Quads. Preserves graph names so a fresh store can
    /// be reconstructed by re-importing.
    pub fn dump_all_nquads<W: Write>(&self, writer: W) -> Result<usize, StoreError> {
        write_nquads(self.store.iter(), writer)
    }

    /// As [`Self::dump_all_nquads`], with the change-log sequence number the
    /// dump holds exactly: its snapshot is opened inside the log's sequence
    /// section ([`ChangeLog::at_head`]), so it holds every recorded write at
    /// or below that number and none above it. 0 without a change log. The
    /// backup subsystem's dump.
    pub fn dump_all_nquads_at_head<W: Write>(&self, writer: W) -> Result<(usize, i64), StoreError> {
        let (head, quads) = self.changes.at_head(|| self.store.iter());
        Ok((write_nquads(quads, writer)?, head))
    }

    /// Dump all triples from a graph in the specified format into a `Vec<u8>`.
    ///
    /// Convenience wrapper over [`Self::dump_to_writer`] for callers that need
    /// the bytes in memory (e.g. label-filtering re-serialization, in-process
    /// validation). Streaming HTTP paths should call `dump_to_writer` directly.
    pub fn dump(&self, format: RdfFormat, from_graph: Option<&str>) -> Result<Vec<u8>, StoreError> {
        let approx = self.graph_index.get_count(from_graph).unwrap_or(0);
        let mut buffer: Vec<u8> =
            Vec::with_capacity(approx.saturating_mul(80).min(8 * 1024 * 1024));
        self.dump_to_writer(&mut buffer, format, from_graph)?;
        Ok(buffer)
    }

    /// The distinct namespaces the terms of `from_graph` are drawn from.
    ///
    /// Each entry is a namespace some term in the graph can actually be written
    /// against, so a prefix header built from these has no dead lines in it.
    /// The datatypes Turtle writes implicitly — plain strings, language strings,
    /// and the numeric/boolean shorthands (`1`, `1.5`, `true`) — are skipped:
    /// their IRI never reaches the document, so declaring `xsd:` for a graph
    /// whose only typed literal is `sh:minCount 1` would be exactly such a dead
    /// line. A datatype outside that set (`xsd:date`, say) is written out, and
    /// does put its namespace in the header.
    pub fn graph_namespaces(
        &self,
        from_graph: Option<&str>,
    ) -> Result<std::collections::BTreeSet<String>, StoreError> {
        const IMPLICIT_DATATYPES: [&str; 6] = [
            "http://www.w3.org/2001/XMLSchema#string",
            "http://www.w3.org/2001/XMLSchema#integer",
            "http://www.w3.org/2001/XMLSchema#decimal",
            "http://www.w3.org/2001/XMLSchema#double",
            "http://www.w3.org/2001/XMLSchema#boolean",
            "http://www.w3.org/1999/02/22-rdf-syntax-ns#langString",
        ];
        let graph = Self::graph_ref(from_graph)?;
        let mut out = std::collections::BTreeSet::new();
        for quad in self.store.quads_for_pattern(None, None, None, Some(graph)) {
            let quad = quad?;
            if let NamedOrBlankNode::NamedNode(n) = &quad.subject {
                collect_namespace(n.as_str(), &mut out);
            }
            collect_namespace(quad.predicate.as_str(), &mut out);
            match &quad.object {
                Term::NamedNode(n) => collect_namespace(n.as_str(), &mut out),
                Term::Literal(l) => {
                    let dt = l.datatype();
                    if !IMPLICIT_DATATYPES.contains(&dt.as_str()) {
                        collect_namespace(dt.as_str(), &mut out);
                    }
                }
                _ => {}
            }
        }
        Ok(out)
    }

    /// Like [`Self::dump_to_writer`], but prepends an `@prefix` header so the
    /// document reads as CURIEs (`sh:NodeShape`) instead of full IRIs.
    ///
    /// `resolve_ns` maps a namespace IRI to the `(label, namespace)` pair to
    /// declare for it — typically a lookup in the instance's `PrefixRegistry`.
    /// It is called once per *distinct* namespace in the graph, never per
    /// triple, because this runs per request. Namespaces it declines keep their
    /// full IRI form.
    ///
    /// The returned namespace need not be the one passed in: a registry knows
    /// `ex: <http://example.org/>`, while the namespace a Turtle writer splits
    /// `http://example.org/shapes/PersonShape` at is `.../shapes/`. Declaring
    /// the shorter, registered namespace still shortens that IRI, because the
    /// serializer matches declarations by string prefix, longest first. What it
    /// must never do is declare the *derived* namespace under the registry's
    /// label — that would re-point every other `ex:` CURIE in the document.
    ///
    /// Formats with no prefix header (N-Triples, N-Quads, RDF/XML) fall straight
    /// through to [`Self::dump_to_writer`]; they would pay for the namespace scan
    /// and get nothing for it.
    pub fn dump_prefixed_to_writer<W, F>(
        &self,
        writer: W,
        format: RdfFormat,
        from_graph: Option<&str>,
        resolve_ns: F,
    ) -> Result<(), StoreError>
    where
        W: Write,
        F: Fn(&str) -> Option<(String, String)>,
    {
        self.dump_with_prefixes_to_writer(writer, format, from_graph, &[], resolve_ns)
    }

    /// [`Self::dump_prefixed_to_writer`] that declares `fixed` first, as given
    /// and whether the graph uses them or not: a dataset's own prefix table,
    /// which is part of its data (RDF Patch `PA` / `PD`). `resolve_ns` then
    /// fills in the namespaces they leave, under labels they leave free.
    pub fn dump_with_prefixes_to_writer<W, F>(
        &self,
        mut writer: W,
        format: RdfFormat,
        from_graph: Option<&str>,
        fixed: &[(String, String)],
        resolve_ns: F,
    ) -> Result<(), StoreError>
    where
        W: Write,
        F: Fn(&str) -> Option<(String, String)>,
    {
        if !matches!(format, RdfFormat::Turtle | RdfFormat::TriG) {
            return self.dump_to_writer(writer, format, from_graph);
        }
        let serializer = Self::prefixed_serializer(
            format,
            self.graph_namespaces(from_graph)?,
            fixed,
            resolve_ns,
        )?;
        let graph = Self::graph_ref(from_graph)?;
        let mut ser = serializer.for_writer(&mut writer);
        for quad in self.store.quads_for_pattern(None, None, None, Some(graph)) {
            let quad = quad?;
            ser.serialize_triple(quad.as_ref())?;
        }
        ser.finish()?;
        Ok(())
    }

    /// Several graphs as one document: `graphs` is `(stored graph, name to
    /// write it under)`. A dataset format (TriG, N-Quads) writes each graph's
    /// triples in a graph of that name; a graph format writes them all as one
    /// graph. Turtle and TriG declare `fixed` and then what `resolve_ns`
    /// answers, as [`Self::dump_with_prefixes_to_writer`] does.
    pub fn dump_graphs_with_prefixes_to_writer<W, F>(
        &self,
        mut writer: W,
        format: RdfFormat,
        graphs: &[(String, String)],
        fixed: &[(String, String)],
        resolve_ns: F,
    ) -> Result<(), StoreError>
    where
        W: Write,
        F: Fn(&str) -> Option<(String, String)>,
    {
        let serializer = if matches!(format, RdfFormat::Turtle | RdfFormat::TriG) {
            let mut namespaces = std::collections::BTreeSet::new();
            for (stored, _) in graphs {
                namespaces.extend(self.graph_namespaces(Some(stored))?);
            }
            Self::prefixed_serializer(format, namespaces, fixed, resolve_ns)?
        } else {
            RdfSerializer::from_format(format)
        };
        let dataset = format.supports_datasets();
        let mut ser = serializer.for_writer(&mut writer);
        for (stored, name) in graphs {
            let name = NamedNode::new(name.as_str())
                .map_err(|e| StoreError::Parse(format!("Invalid IRI: {e}")))?;
            let graph = Self::graph_ref(Some(stored))?;
            for quad in self.store.quads_for_pattern(None, None, None, Some(graph)) {
                let quad = quad?;
                if dataset {
                    ser.serialize_quad(QuadRef::new(
                        &quad.subject,
                        &quad.predicate,
                        &quad.object,
                        GraphNameRef::NamedNode(name.as_ref()),
                    ))?;
                } else {
                    ser.serialize_triple(quad.as_ref())?;
                }
            }
        }
        ser.finish()?;
        Ok(())
    }

    /// A Turtle / TriG serializer declaring `fixed`, then a label for each of
    /// `namespaces` that `resolve_ns` answers for.
    fn prefixed_serializer<F>(
        format: RdfFormat,
        namespaces: std::collections::BTreeSet<String>,
        fixed: &[(String, String)],
        resolve_ns: F,
    ) -> Result<RdfSerializer, StoreError>
    where
        F: Fn(&str) -> Option<(String, String)>,
    {
        let mut serializer = RdfSerializer::from_format(format);
        let mut taken: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut declared_ns: std::collections::HashSet<String> = std::collections::HashSet::new();
        for (label, ns) in fixed {
            if !taken.insert(label.clone()) {
                continue;
            }
            declared_ns.insert(ns.clone());
            serializer = serializer
                .with_prefix(label, ns)
                .map_err(|e| StoreError::Parse(format!("Invalid namespace '{ns}': {e}")))?;
        }

        // The resolver may answer with a namespace SHORTER than the one derived
        // from the IRI, so a label can be claimed either by the namespace it was
        // registered for or by some longer namespace falling back to it. Those
        // are not equal claims: resolving in namespace-string order would let a
        // derived namespace take `foaf` and leave the real FOAF namespace
        // undeclared. Exact self-declarations are therefore claimed first, and
        // fallbacks only fill what is left.
        let resolved: Vec<(String, String, String)> = namespaces
            .into_iter()
            .filter_map(|ns| resolve_ns(&ns).map(|(label, declared)| (ns, label, declared)))
            .filter(|(_, label, _)| crate::prefixes::is_valid_label(label))
            .collect();
        for exact_first in [true, false] {
            for (ns, label, declared) in &resolved {
                if (declared == ns) != exact_first {
                    continue;
                }
                // A namespace the fixed table declares keeps its label there.
                if declared_ns.contains(declared) {
                    continue;
                }
                // A label names one namespace only: re-declaring it would
                // silently re-point every CURIE written against the first.
                if !taken.insert(label.clone()) {
                    continue;
                }
                serializer = serializer.with_prefix(label, declared).map_err(|e| {
                    StoreError::Parse(format!("Invalid namespace '{declared}': {e}"))
                })?;
            }
        }
        Ok(serializer)
    }

    /// Buffered [`Self::dump_prefixed_to_writer`], for callers that need bytes.
    pub fn dump_prefixed<F>(
        &self,
        format: RdfFormat,
        from_graph: Option<&str>,
        resolve_ns: F,
    ) -> Result<Vec<u8>, StoreError>
    where
        F: Fn(&str) -> Option<(String, String)>,
    {
        let approx = self.graph_index.get_count(from_graph).unwrap_or(0);
        let mut buffer: Vec<u8> =
            Vec::with_capacity(approx.saturating_mul(80).min(8 * 1024 * 1024));
        self.dump_prefixed_to_writer(&mut buffer, format, from_graph, resolve_ns)?;
        Ok(buffer)
    }

    /// Graph Store Protocol: GET a named graph.
    pub fn graph_store_get(
        &self,
        graph_iri: Option<&str>,
        format: RdfFormat,
    ) -> Result<Vec<u8>, StoreError> {
        self.dump(format, graph_iri)
    }

    /// Graph Store Protocol: PUT (replace) a named graph.
    pub fn graph_store_put(
        &self,
        graph_iri: Option<&str>,
        data: &str,
        format: RdfFormat,
    ) -> Result<(), StoreError> {
        // Bracket the whole replace, clear included: the guard nests with the
        // one the load takes, and the mirror must be stale before the graph is
        // emptied, not only before it is refilled.
        let _w = self.begin_write()?;
        let graph_name = match graph_iri {
            Some(iri) => GraphNameRef::NamedNode(
                NamedNodeRef::new(iri)
                    .map_err(|e| StoreError::Parse(format!("Invalid IRI: {}", e)))?,
            ),
            None => GraphNameRef::DefaultGraph,
        };

        // Parse BEFORE clearing. Clearing first meant a malformed body destroyed
        // the graph and then failed to replace it: the caller got a 4xx while the
        // graph was left empty, with no way to recover it. PUT is a replace, so
        // the body is already fully in memory — materialising the quads costs
        // nothing extra and makes the replace all-or-nothing.
        let quads = self.parse_quads(BufReader::new(data.as_bytes()), format, None, graph_iri)?;

        // A default-graph PUT (`graph_iri` is None) does not force a target graph,
        // so a quad body (TriG/N-Quads/JSON-LD `@graph`) would keep its own graph
        // names and write into another tenant's graph, bypassing the per-graph
        // ACL. Refuse it. A named-graph PUT is safe: `parse_quads` forced every
        // quad into `graph_iri` above.
        if graph_iri.is_none() {
            Self::reject_named_graphs(&quads)?;
        }
        self.touch_graphs([graph_iri.map(str::to_string)]);

        // An empty target (a first PUT, the boot-time seed) has nothing a
        // reader could observe half-replaced and nothing a crash could lose,
        // so it keeps the bulk loader — 2.4x faster per quad than
        // `Transaction::insert` (5.3 s vs 12.5 s for 900k quads).
        let target_is_empty = self
            .store
            .quads_for_pattern(None, None, None, Some(graph_name))
            .next()
            .is_none();
        if target_is_empty {
            if graph_iri.is_some() {
                self.graph_index.remove(graph_iri);
                self.graph_index.add(graph_iri, 0);
            }
            return self
                .insert_quads_and_reindex_into(quads, graph_iri, true)
                .map(|_| ());
        }

        // Replace in ONE transaction. Clearing in one transaction and loading
        // in another let a concurrent reader see the graph empty between the
        // two, and a crash between the two left it empty for good. Inside the
        // transaction the target is empty, so every distinct quad is new —
        // that is the count the graph index gets once the commit is visible.
        // The cost is one write batch the size of old + new (see
        // docs/performance.md, "Graph Store PUT replace").
        let distinct = {
            let mut seen: std::collections::HashSet<&Quad> =
                std::collections::HashSet::with_capacity(quads.len());
            quads.iter().filter(|q| seen.insert(q)).count()
        };
        // The row is the net diff against the pre-image, which the clear
        // walks anyway; above the scan cap the row says so.
        let target = graph_iri.map(str::to_string);
        let pre_count = self.pre_count();
        let intent = self.changes.begin(
            "graph_store_put",
            Some(std::slice::from_ref(&target)),
            &pre_count,
        );
        let scan = intent.is_some()
            && self.graph_index.get_count(graph_iri).unwrap_or(usize::MAX)
                <= self.changes.max_scan();
        let pre: Vec<Quad> = if scan {
            self.store
                .quads_for_pattern(None, None, None, Some(graph_name))
                .flatten()
                .collect()
        } else {
            Vec::new()
        };
        let mut tx = self.store.start_transaction()?;
        if let Err(e) = tx.clear_graph(graph_name) {
            drop(tx);
            if let Some(intent) = intent {
                self.changes.abort(intent);
            }
            return Err(e.into());
        }
        for q in &quads {
            tx.insert(q.as_ref());
        }
        let delta = if scan {
            let (added, removed) = changes::diff_quads(&pre, &quads);
            GraphDelta::full(target.clone(), added, removed).with_post_count(distinct)
        } else {
            GraphDelta::unknown(target.clone()).with_post_count(distinct)
        };
        self.changes.commit_with(intent, vec![delta], || {
            tx.commit().map_err(StoreError::from)
        })?;
        info!("Graph replaced ({distinct} quads)");
        if graph_iri.is_some() {
            // The graph now holds exactly the payload's distinct quads.
            // Leaving the pre-replace count in place made every replace report
            // old + new (and boot-time re-PUTs compounded it per restart).
            self.graph_index.remove(graph_iri);
            self.graph_index.add(graph_iri, distinct);
        } else {
            self.graph_index.rebuild(&self.store);
        }
        self.spatial_index.mark_dirty();
        #[cfg(feature = "geometry3d")]
        self.spatial_index_3d.mark_dirty();
        Ok(())
    }

    /// Graph Store Protocol: POST (merge into) a named graph.
    pub fn graph_store_post(
        &self,
        graph_iri: Option<&str>,
        data: &str,
        format: RdfFormat,
    ) -> Result<(), StoreError> {
        self.load_str(data, format, graph_iri)
    }

    /// As [`Self::graph_store_post`], returning the quads that were new when
    /// the target is a named graph (empty for the default graph).
    pub fn graph_store_post_delta(
        &self,
        graph_iri: Option<&str>,
        data: &str,
        format: RdfFormat,
    ) -> Result<Vec<Quad>, StoreError> {
        match graph_iri {
            Some(g) => self.load_str_delta(data, format, g),
            // Default-graph POST: like the default-graph PUT above, refuse a body
            // that names its own graph so it cannot be routed past the per-graph
            // ACL into another graph.
            None => self
                .load_str_triples_only(data, format, None)
                .map(|_| Vec::new()),
        }
    }

    /// Graph Store Protocol: DELETE a named graph.
    /// Empty a graph in chunks of transactions. `Store::clear_graph` walks the
    /// graph and deletes quad by quad inside one transaction; on a 900k-quad
    /// graph that took ~33 s, and collecting the quads first then deleting
    /// them in 50k-quad transactions takes ~22 s — the same work in RocksDB,
    /// but without one write batch the size of the graph.
    fn clear_graph_chunked(&self, quads: &[Quad]) -> Result<(), StoreError> {
        for chunk in quads.chunks(50_000) {
            let mut tx = self.store.start_transaction()?;
            for q in chunk {
                tx.remove(q.as_ref());
            }
            tx.commit()?;
        }
        Ok(())
    }

    pub fn graph_store_delete(&self, graph_iri: Option<&str>) -> Result<(), StoreError> {
        let _w = self.begin_write()?;
        let graph_name = match graph_iri {
            Some(iri) => GraphNameRef::NamedNode(
                NamedNodeRef::new(iri)
                    .map_err(|e| StoreError::Parse(format!("Invalid IRI: {}", e)))?,
            ),
            None => GraphNameRef::DefaultGraph,
        };
        let quads: Vec<Quad> = self
            .store
            .quads_for_pattern(None, None, None, Some(graph_name))
            .collect::<Result<_, _>>()?;
        let target = graph_iri.map(str::to_string);
        self.touch_graphs([target.clone()]);
        let pre_count = self.pre_count();
        let intent = self.changes.begin(
            "graph_store_delete",
            Some(std::slice::from_ref(&target)),
            &pre_count,
        );
        if quads.len() < 100_000 {
            // One transaction: the removed quads are the row.
            let delta = GraphDelta::full(target.clone(), Vec::new(), quads).with_post_count(0);
            self.changes.commit_with(intent, vec![delta], || {
                self.store.clear_graph(graph_name).map_err(StoreError::from)
            })?;
        } else {
            // Chunked in 50k-quad transactions — the one non-atomic primitive
            // (delta note §2.4): exact counts once it is through, unknown if
            // it fails part way.
            let n = quads.len();
            if let Err(e) = self.clear_graph_chunked(&quads) {
                self.changes
                    .commit_unknown(intent, Some(vec![target]), || Ok::<(), StoreError>(()))?;
                return Err(e);
            }
            let delta = GraphDelta::counts(target.clone(), 0, n, Some(0));
            self.changes
                .commit_with(intent, vec![delta], || Ok::<(), StoreError>(()))?;
        }
        if let Some(iri) = graph_iri {
            let nn = NamedNode::new(iri)
                .map_err(|e| StoreError::Parse(format!("Invalid IRI: {}", e)))?;
            self.store.remove_named_graph(&nn)?;
        }
        self.graph_index.remove(graph_iri);
        Ok(())
    }

    /// Delete multiple named graphs in a single SPARQL UPDATE transaction.
    ///
    /// Batches all `DROP SILENT GRAPH` operations into one `Update::parse()` +
    /// `update_opt()` call, avoiding N separate Oxigraph write transactions.
    /// Graph index entries are removed in one pass after the update.
    pub fn bulk_delete_graphs(&self, graph_iris: &[&str]) -> Result<(), StoreError> {
        let _w = self.begin_write()?;
        if graph_iris.is_empty() {
            return Ok(());
        }

        // Validate all IRIs upfront before touching the store.
        for iri in graph_iris {
            NamedNodeRef::new(iri)
                .map_err(|e| StoreError::Parse(format!("Invalid IRI '{}': {}", iri, e)))?;
        }

        self.touch_graphs(graph_iris.iter().map(|g| Some(g.to_string())));

        // Build a single SPARQL UPDATE with all DROP SILENT GRAPH statements.
        let sparql: String = graph_iris
            .iter()
            .map(|iri| format!("DROP SILENT GRAPH <{iri}>"))
            .collect::<Vec<_>>()
            .join(" ; ");

        // The rows: every dropped graph's quads when they fit the scan cap
        // together, exact counts from the index otherwise.
        let targets: Vec<Option<String>> = graph_iris.iter().map(|g| Some(g.to_string())).collect();
        let pre_count = self.pre_count();
        let intent = self
            .changes
            .begin("bulk_delete_graphs", Some(&targets), &pre_count);
        let total: usize = targets
            .iter()
            .map(|g| self.graph_index.get_count(g.as_deref()).unwrap_or(0))
            .sum();
        let deltas: Vec<GraphDelta> = targets
            .iter()
            .map(|g| {
                if intent.is_some() && total <= self.changes.max_scan() {
                    GraphDelta::full(g.clone(), Vec::new(), self.graph_quads(g.as_deref()))
                        .with_post_count(0)
                } else {
                    match self.graph_index.get_count(g.as_deref()) {
                        Some(n) => GraphDelta::counts(g.clone(), 0, n, Some(0)),
                        None => GraphDelta::unknown(g.clone()).with_post_count(0),
                    }
                }
            })
            .collect();
        let prepared = self.query_options().parse_update(&sparql)?;
        let mut tx = self.store.start_transaction()?;
        if let Err(e) = prepared.on_transaction(&mut tx).execute() {
            drop(tx);
            if let Some(intent) = intent {
                self.changes.abort(intent);
            }
            return Err(e.into());
        }
        self.changes
            .commit_with(intent, deltas, || tx.commit().map_err(StoreError::from))?;

        // Remove from in-memory graph index.
        for iri in graph_iris {
            self.graph_index.remove(Some(iri));
        }
        Ok(())
    }

    /// Drop `graph_iris` and run `update` in **one** transaction: either the
    /// graphs are gone and the update applied, or neither happened. For a
    /// delete whose bookkeeping lives in another graph (a registry record),
    /// so a failure cannot leave the record without its data or the data
    /// without its record.
    ///
    /// `update` may write only the graphs in `writes` (checked statically
    /// before anything runs; an update whose targets cannot be bounded is
    /// refused). Unlike a `DROP` sent through [`Self::update`], which forces a
    /// full rebuild of the graph count index, the index is maintained
    /// surgically: the dropped graphs are removed and `writes` recounted.
    pub fn drop_graphs_with_update(
        &self,
        graph_iris: &[&str],
        update: &str,
        writes: &[&str],
    ) -> Result<(), StoreError> {
        let _w = self.begin_write()?;
        for iri in graph_iris.iter().chain(writes) {
            NamedNodeRef::new(iri)
                .map_err(|e| StoreError::Parse(format!("Invalid IRI '{}': {}", iri, e)))?;
        }
        let dropped: Vec<Option<String>> = graph_iris.iter().map(|g| Some(g.to_string())).collect();
        let written: Vec<Option<String>> = writes
            .iter()
            .filter(|w| !graph_iris.contains(w))
            .map(|g| Some(g.to_string()))
            .collect();
        // The update must stay inside the graphs it declared: the index and the
        // change log are only maintained for those.
        match Self::static_update_targets(update) {
            Some(t) if t.iter().all(|g| dropped.contains(g) || written.contains(g)) => {}
            _ => {
                return Err(StoreError::Parse(
                    "drop_graphs_with_update: the update writes graphs it did not declare"
                        .to_string(),
                ))
            }
        }
        // The update first: it may open with a prologue (`PREFIX`), which the
        // parser accepts only at the start of the request, not after a `;`.
        let mut sparql = update.to_string();
        for iri in graph_iris {
            sparql.push_str(&format!(" ;\nDROP SILENT GRAPH <{iri}>"));
        }

        let mut targets = dropped.clone();
        targets.extend(written.iter().cloned());
        // The text index catches up on the dropped and written graphs.
        self.touch_graphs(targets.iter().cloned());
        let pre_count = self.pre_count();
        let intent = self
            .changes
            .begin("drop_graphs_with_update", Some(&targets), &pre_count);
        // Dropped graphs: their quads when everything fits the scan cap, exact
        // counts otherwise (as `bulk_delete_graphs`). Written graphs: a
        // before/after diff when they fit, unknown otherwise.
        let total: usize = targets
            .iter()
            .map(|g| self.graph_index.get_count(g.as_deref()).unwrap_or(0))
            .sum();
        let full = intent.is_some() && total <= self.changes.max_scan();
        let mut deltas: Vec<GraphDelta> = dropped
            .iter()
            .map(|g| {
                if full {
                    GraphDelta::full(g.clone(), Vec::new(), self.graph_quads(g.as_deref()))
                        .with_post_count(0)
                } else {
                    match self.graph_index.get_count(g.as_deref()) {
                        Some(n) => GraphDelta::counts(g.clone(), 0, n, Some(0)),
                        None => GraphDelta::unknown(g.clone()).with_post_count(0),
                    }
                }
            })
            .collect();
        let before: Vec<(Option<String>, Vec<Quad>)> = if full {
            written
                .iter()
                .map(|g| (g.clone(), self.graph_quads(g.as_deref())))
                .collect()
        } else {
            Vec::new()
        };
        let prepared = self.query_options().parse_update(&sparql)?;
        let mut tx = self.store.start_transaction()?;
        if let Err(e) = prepared.on_transaction(&mut tx).execute() {
            drop(tx);
            if let Some(intent) = intent {
                self.changes.abort(intent);
            }
            return Err(e.into());
        }
        if intent.is_some() {
            if full {
                deltas.extend(before.into_iter().map(|(g, pre)| {
                    let post = Self::tx_graph_quads(&tx, g.as_deref());
                    let (added, removed) = changes::diff_quads(&pre, &post);
                    let n = post.len();
                    GraphDelta::full(g, added, removed).with_post_count(n)
                }));
            } else {
                deltas.extend(written.iter().map(|g| GraphDelta::unknown(g.clone())));
            }
        }
        self.changes
            .commit_with(intent, deltas, || tx.commit().map_err(StoreError::from))?;

        for iri in graph_iris {
            self.graph_index.remove(Some(iri));
        }
        self.graph_index
            .recount_specific_graphs(&self.store, &written);
        Ok(())
    }

    /// Insert multiple quads using Oxigraph's bulk loader.
    ///
    /// Significantly faster than individual `store_quad()` calls for large
    /// batches. After insertion, only `affected_graphs` are re-counted in the
    /// graph index (O(affected_graphs) instead of O(all_graphs)).
    pub fn bulk_insert_quads(
        &self,
        quads: Vec<Quad>,
        affected_graphs: &[String],
    ) -> Result<(), StoreError> {
        let _w = self.begin_write()?;
        super::literals::check_quads(&quads)?;
        let mut known: std::collections::HashMap<Option<String>, i64> =
            std::collections::HashMap::new();
        if !quads.is_empty() {
            // The rows: per graph, the quads that were new (probed); counts
            // only for a version-snapshot graph (see `fresh_by_graph`).
            let mut graphs: Vec<Option<String>> = quads.iter().map(Self::graph_key_of).collect();
            graphs.sort();
            graphs.dedup();
            let pre_count = self.pre_count();
            self.touch_quads(&quads);
            let intent = self
                .changes
                .begin("bulk_insert_quads", Some(&graphs), &pre_count);
            // A version copy arrives here batch by batch: its graph is
            // probed with the log off too, so the count index adds each
            // batch rather than recount the growing copy (quadratic).
            let deltas = if intent.is_some() {
                self.fresh_by_graph(&quads, &graphs)?
            } else {
                let snapshots: Vec<Option<String>> = graphs
                    .iter()
                    .filter(|g| Self::is_snapshot_key(g))
                    .cloned()
                    .collect();
                if snapshots.is_empty() {
                    Vec::new()
                } else {
                    self.fresh_by_graph(&quads, &snapshots)?
                }
            };
            // What the rows know about each graph's new count.
            for d in &deltas {
                if d.extent != changes::Extent::Unknown {
                    known.insert(d.graph.clone(), d.added_n as i64);
                }
            }
            let mut loader = self.store.bulk_loader();
            if let Err(e) = loader.load_quads(quads).and_then(|()| loader.prepare()) {
                if let Some(intent) = intent {
                    self.changes.abort(intent);
                }
                return Err(e.into());
            }
            // oxigraph 0.5: stage-then-commit; the ingestion holds the section
            // shared with other loads.
            self.changes.commit_additive_with(intent, deltas, || {
                loader.commit().map_err(StoreError::from)
            })?;
            self.spatial_index.mark_dirty();
            #[cfg(feature = "geometry3d")]
            self.spatial_index_3d.mark_dirty();
        }

        // Register (or recount) only the affected graphs in the index; a
        // graph whose new quads the rows counted is adjusted instead.
        let mut recount: Vec<Option<String>> = Vec::new();
        for g in affected_graphs {
            let key = Some(g.clone());
            match known.get(&key) {
                Some(n) if self.graph_index.get_count(Some(g)).is_some() => {
                    self.apply_count_changes(&[CountChange::By(key, *n)]);
                }
                _ => recount.push(key),
            }
        }
        self.graph_index
            .recount_specific_graphs(&self.store, &recount);
        Ok(())
    }

    /// Get the number of quads in the store.
    pub fn len(&self) -> Result<usize, StoreError> {
        Ok(self.store.len()?)
    }

    /// Check if the store is empty.
    pub fn is_empty(&self) -> Result<bool, StoreError> {
        Ok(self.store.is_empty()?)
    }

    /// List all named graphs.
    pub fn named_graphs(&self) -> Result<Vec<NamedNode>, StoreError> {
        let mut graphs = Vec::new();
        for g in self.store.named_graphs() {
            let g = g?;
            if let NamedOrBlankNode::NamedNode(nn) = g {
                graphs.push(nn);
            }
        }
        Ok(graphs)
    }

    /// O(1) approximate total triple count read from the maintained per-graph
    /// count index (lock-free `DashMap`), summing every graph including the
    /// default graph. Unlike [`Self::len`] this never scans RocksDB, so it is
    /// safe to call from the `/health` probe even while a large import holds the
    /// store under write pressure — the historical cause of the health-check
    /// timing out and flapping the container during a heavy seed. The count may
    /// lag a single-quad write that bypassed index maintenance, which is
    /// acceptable for a health signal.
    pub fn cached_total_triples(&self) -> usize {
        self.graph_index.all_entries().iter().map(|(_, n)| *n).sum()
    }

    /// O(1) count of *named* graphs from the maintained index — the `None`
    /// default-graph entry is excluded so this matches [`Self::named_graphs`]
    /// length semantics without an index scan.
    pub fn cached_named_graph_count(&self) -> usize {
        self.graph_index
            .all_entries()
            .iter()
            .filter(|(g, _)| g.is_some())
            .count()
    }

    /// One full row per graph of `graphs` (a graph the apply did not change
    /// gets an empty row: it was a target). A version-snapshot graph keeps
    /// counts only — its copy is not worth storing twice (delta note §2.2).
    fn deltas_by_graph_full(
        graphs: &[Option<String>],
        inserted: &[Quad],
        deleted: &[Quad],
    ) -> Vec<GraphDelta> {
        graphs
            .iter()
            .map(|g| {
                let a: Vec<Quad> = inserted
                    .iter()
                    .filter(|q| Self::graph_key_of(q) == *g)
                    .cloned()
                    .collect();
                let r: Vec<Quad> = deleted
                    .iter()
                    .filter(|q| Self::graph_key_of(q) == *g)
                    .cloned()
                    .collect();
                if g.as_deref().is_some_and(changes::is_version_snapshot_graph) {
                    GraphDelta::counts(g.clone(), a.len(), r.len(), None)
                } else {
                    GraphDelta::full(g.clone(), a, r)
                }
            })
            .collect()
    }

    /// Apply a replicated delta to one graph — the quads a leader's row says
    /// were added and removed — in one transaction, the count index adjusted
    /// by what actually changed. Passes the follower's read-only check. Does
    /// not record to this node's change log: a follower's log is not a source
    /// (docs/operations.md (Replication)).
    pub(crate) fn apply_delta_replicated(
        &self,
        graph: Option<&str>,
        added: &[Quad],
        removed: &[Quad],
    ) -> Result<(), StoreError> {
        let _apply = replication::ApplyGuard::enter();
        let _w = self.begin_write()?;
        self.touch_quads(added.iter().chain(removed));
        let mut tx = self.store.start_transaction()?;
        let (mut fresh, mut gone) = (0i64, 0i64);
        for q in added {
            if !tx.contains(q.as_ref())? {
                tx.insert(q.as_ref());
                fresh += 1;
            }
        }
        for q in removed {
            if tx.contains(q.as_ref())? {
                tx.remove(q.as_ref());
                gone += 1;
            }
        }
        tx.commit()?;
        if self.graph_index.get_count(graph).is_some() {
            self.graph_index.adjust(graph, fresh - gone);
        } else {
            self.graph_index
                .recount_specific_graphs(&self.store, &[graph.map(str::to_string)]);
        }
        self.spatial_index.mark_dirty();
        #[cfg(feature = "geometry3d")]
        self.spatial_index_3d.mark_dirty();
        Ok(())
    }

    /// Apply quad additions and removals in order, in one transaction: the
    /// one primitive every patch-shaped write goes through — RDF Patch rows
    /// (`POST …/patch`, a patch-log append, a sources review) and the deltas
    /// a version restore applies ([`QuadOp::from_delta`]). Terms are taken as
    /// they are: a blank node is the store's own node with that id, so a
    /// removal can name one and an addition can link to one (nothing is
    /// relabelled, unlike `INSERT DATA`, and `DELETE DATA` cannot name one at
    /// all). Adding a quad that is present or removing one that is absent is
    /// a no-op.
    ///
    /// Returns the net quads `(inserted, deleted)`: a quad added and later
    /// removed in the same apply (or the reverse) is no change. The change
    /// log records one row per graph with exactly that effect (a version
    /// snapshot graph keeps counts only, delta note §2.2), and the count index
    /// is adjusted by it rather than rescanned.
    pub fn apply_quad_ops(&self, ops: &[QuadOp]) -> Result<QuadDelta, StoreError> {
        self.apply_ops(ops, usize::MAX)
    }

    /// [`Self::apply_quad_ops`] in transactions of at most
    /// [`apply_delta_tx_max_quads`] rows, for a build into graphs nobody
    /// reads until it is done (delta note §3.4): a transaction holds all its
    /// changes in memory. Atomicity across transactions is lost — when a later
    /// one fails the earlier ones stay in, and the change log records the
    /// graphs as unknown. Only for a write nobody observes half-done, or one
    /// a retry completes (re-adding what is there is a no-op).
    pub fn apply_quad_ops_chunked(&self, ops: &[QuadOp]) -> Result<QuadDelta, StoreError> {
        self.apply_ops(ops, apply_delta_tx_max_quads())
    }

    fn apply_ops(&self, ops: &[QuadOp], chunk: usize) -> Result<QuadDelta, StoreError> {
        let mut graphs: Vec<Option<String>> =
            ops.iter().map(|op| Self::graph_key_of(op.quad())).collect();
        graphs.sort();
        graphs.dedup();
        if graphs.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        let _w = self.begin_write()?;
        // Every literal an addition writes is checked first (an ill-typed
        // `rdf:JSON`, say): a refusal writes nothing.
        super::literals::check_quads(ops.iter().filter_map(|op| match op {
            QuadOp::Add(q) => Some(q),
            QuadOp::Remove(_) => None,
        }))?;
        self.touch_quads(ops.iter().map(QuadOp::quad));
        let pre_count = self.pre_count();
        let intent = self.changes.begin("patch", Some(&graphs), &pre_count);
        // The net delta against the state before the write: an addition that
        // a later removal undoes (or the reverse) is no change at all.
        let mut added: std::collections::HashSet<Quad> = std::collections::HashSet::new();
        let mut removed: std::collections::HashSet<Quad> = std::collections::HashSet::new();
        let mut committed_any = false;
        let mut failed: Option<StoreError> = None;
        let mut batches = ops.chunks(chunk.max(1)).peekable();
        while let Some(batch) = batches.next() {
            let last = batches.peek().is_none();
            let mut tx = match self.store.start_transaction() {
                Ok(tx) => tx,
                Err(e) => {
                    failed = Some(e.into());
                    break;
                }
            };
            let staged = (|| -> Result<(), StoreError> {
                for op in batch {
                    match op {
                        QuadOp::Add(q) => {
                            if !tx.contains(q.as_ref())? {
                                tx.insert(q.as_ref());
                                if !removed.remove(q) {
                                    added.insert(q.clone());
                                }
                            }
                        }
                        QuadOp::Remove(q) => {
                            if tx.contains(q.as_ref())? {
                                tx.remove(q.as_ref());
                                if !added.remove(q) {
                                    removed.insert(q.clone());
                                }
                            }
                        }
                    }
                }
                Ok(())
            })();
            if let Err(e) = staged {
                failed = Some(e);
                break;
            }
            if !last {
                if let Err(e) = tx.commit() {
                    failed = Some(e.into());
                    break;
                }
                committed_any = true;
                continue;
            }
            // The last (for an atomic apply, the only) transaction commits
            // inside the change log's sequence section.
            let added: Vec<Quad> = added.into_iter().collect();
            let removed: Vec<Quad> = removed.into_iter().collect();
            let deltas = if intent.is_some() {
                Self::deltas_by_graph_full(&graphs, &added, &removed)
            } else {
                Vec::new()
            };
            let counts = Self::count_changes_of(&added, &removed);
            self.changes
                .commit_with(intent, deltas, || tx.commit().map_err(StoreError::from))?;
            self.apply_count_changes(&counts);
            self.spatial_index.mark_dirty();
            #[cfg(feature = "geometry3d")]
            self.spatial_index_3d.mark_dirty();
            return Ok((added, removed));
        }
        // A transaction failed. Earlier ones of a chunked apply are already
        // in: their effect on these graphs is unknown to the log, and the
        // count index is recounted.
        let err =
            failed.unwrap_or_else(|| StoreError::Other("apply_quad_ops: no batch ran".into()));
        if committed_any {
            self.changes
                .commit_unknown(intent, Some(graphs.clone()), || Ok::<(), StoreError>(()))?;
            self.graph_index
                .recount_specific_graphs(&self.store, &graphs);
            self.spatial_index.mark_dirty();
            #[cfg(feature = "geometry3d")]
            self.spatial_index_3d.mark_dirty();
        } else if let Some(intent) = intent {
            self.changes.abort(intent);
        }
        Err(err)
    }

    pub fn store_quad(&self, quad: Quad) -> Result<(), StoreError> {
        let _w = self.begin_write()?;
        super::literals::check_quad(quad.as_ref())?;
        self.touch_quads([&quad]);
        let graph = Self::graph_key_of(&quad);
        let pre_count = self.pre_count();
        let intent =
            self.changes
                .begin("store_quad", Some(std::slice::from_ref(&graph)), &pre_count);
        let fresh = !self.store.contains(quad.as_ref())?;
        let delta = GraphDelta::full(
            graph.clone(),
            if fresh {
                vec![quad.clone()]
            } else {
                Vec::new()
            },
            Vec::new(),
        );
        self.changes.commit_with(intent, vec![delta], || {
            self.store
                .insert(&quad)
                .map(|_| ())
                .map_err(StoreError::from)
        })?;
        // Keep the count index exact for the one-quad path too (it used
        // to lag this write, which /health tolerated and a chain cannot).
        if fresh {
            if self.graph_index.get_count(graph.as_deref()).is_some() {
                self.graph_index.adjust(graph.as_deref(), 1);
            } else {
                self.graph_index
                    .recount_specific_graphs(&self.store, std::slice::from_ref(&graph));
            }
        }
        Ok(())
    }

    /// Return all quads from a specific named graph.
    pub fn quads_for_graph(&self, graph: GraphNameRef<'_>) -> Result<Vec<Quad>, StoreError> {
        let quads = self
            .store
            .quads_for_pattern(None, None, None, Some(graph))
            .collect::<Result<Vec<Quad>, _>>()?;
        Ok(quads)
    }

    /// Count quads `(?s <predicate> <object>)` inside a named graph via a direct
    /// index scan — no SPARQL parse, no query-accelerator involvement. Used by
    /// hot probes (shape detection after an import) that must stay cheap even
    /// while the in-memory mirror is stale and rebuilding.
    pub fn count_pattern_in_graph(
        &self,
        graph_iri: &str,
        predicate: &str,
        object: &str,
    ) -> Result<usize, StoreError> {
        use oxigraph::model::TermRef;
        let g = NamedNodeRef::new(graph_iri)
            .map_err(|e| StoreError::Parse(format!("Invalid IRI: {}", e)))?;
        let p = NamedNodeRef::new(predicate)
            .map_err(|e| StoreError::Parse(format!("Invalid IRI: {}", e)))?;
        let o = NamedNodeRef::new(object)
            .map_err(|e| StoreError::Parse(format!("Invalid IRI: {}", e)))?;
        Ok(self
            .store
            .quads_for_pattern(
                None,
                Some(p),
                Some(TermRef::NamedNode(o)),
                Some(GraphNameRef::NamedNode(g)),
            )
            .count())
    }

    /// Return at most `limit` quads from a named graph.
    ///
    /// For prevalence-based work (content-kind classification) a bounded sample
    /// is as good as the whole graph, and materialising a multi-million-quad
    /// graph just to count type signals held the import request for seconds.
    pub fn quads_for_graph_sample(
        &self,
        graph: GraphNameRef<'_>,
        limit: usize,
    ) -> Result<Vec<Quad>, StoreError> {
        let quads = self
            .store
            .quads_for_pattern(None, None, None, Some(graph))
            .take(limit)
            .collect::<Result<Vec<Quad>, _>>()?;
        Ok(quads)
    }

    // ── Performance optimisations ────────────────────────────────────────

    /// Fast count of quads in a specific graph without SPARQL overhead.
    ///
    /// Uses Oxigraph's `quads_for_pattern()` iterator directly, avoiding
    /// SPARQL parsing and solution materialisation (3-5x faster than
    /// `SELECT (COUNT(*) AS ?c) WHERE { … }`).
    pub fn count_graph(&self, graph_iri: Option<&str>) -> Result<usize, StoreError> {
        let graph = match graph_iri {
            Some(iri) => GraphNameRef::NamedNode(
                NamedNodeRef::new(iri)
                    .map_err(|e| StoreError::Parse(format!("Invalid IRI: {}", e)))?,
            ),
            None => GraphNameRef::DefaultGraph,
        };
        Ok(self
            .store
            .quads_for_pattern(None, None, None, Some(graph))
            .count())
    }

    /// Return cached graph counts from the in-memory graph index.
    ///
    /// Returns `(Option<iri>, count)` pairs. `None` represents the default graph.
    /// O(1) — no index scans required.
    pub fn graph_counts(&self) -> Vec<(Option<String>, usize)> {
        self.graph_index.all_entries()
    }

    /// Get the cached count for a specific graph.
    pub fn graph_count_cached(&self, graph_iri: Option<&str>) -> Option<usize> {
        self.graph_index.get_count(graph_iri)
    }

    /// Entries held by the query-result cache (a test probe, see
    /// [`QueryCache::len`]).
    #[cfg(any(test, feature = "test-utils"))]
    pub fn query_cache_len(&self) -> usize {
        self.query_cache.len()
    }

    /// Rebuild the graph index (e.g. after external writes).
    pub fn rebuild_graph_index(&self) {
        // Not a data write: a follower rebuilds its index like any node.
        let _apply = replication::ApplyGuard::enter();
        let Ok(_w) = self.begin_write() else { return };
        self.graph_index.rebuild(&self.store);
    }

    /// Access the spatial R-tree index for GeoSPARQL pre-filtering.
    ///
    /// Lazily rebuilds the index if marked dirty (after writes to `geo:asWKT` triples).
    pub fn spatial_index(&self) -> &SpatialIndex {
        if self.spatial_index.is_dirty() {
            self.spatial_index.rebuild(&self.store);
        }
        &self.spatial_index
    }

    /// Rebuild the spatial index explicitly.
    pub fn rebuild_spatial_index(&self) {
        self.spatial_index.rebuild(&self.store);
    }

    /// Access the 3D R*-tree index (volumetric broad phase for `ots-geof:` 3D
    /// relations and the 3D-Tiles/OGC bbox pre-filter).
    ///
    /// Lazily rebuilds the index if marked dirty (after writes to `geo:asWKT`
    /// triples), exactly mirroring [`spatial_index`](Self::spatial_index).
    #[cfg(feature = "geometry3d")]
    pub fn spatial_index_3d(&self) -> &SpatialIndex3D {
        if self.spatial_index_3d.is_dirty() {
            self.spatial_index_3d.rebuild(&self.store);
        }
        &self.spatial_index_3d
    }

    /// Rebuild the 3D spatial index explicitly.
    #[cfg(feature = "geometry3d")]
    pub fn rebuild_spatial_index_3d(&self) {
        self.spatial_index_3d.rebuild(&self.store);
    }

    /// Iterate quads matching a specific predicate (P-S-O index).
    ///
    /// Leverages Oxigraph's POS index directly without SPARQL overhead.
    /// Useful for SHACL target resolution and reasoning rules.
    pub fn quads_for_predicate(&self, predicate: &str) -> Result<Vec<Quad>, StoreError> {
        let pred = NamedNodeRef::new(predicate)
            .map_err(|e| StoreError::Parse(format!("Invalid predicate IRI: {}", e)))?;
        let quads = self
            .store
            .quads_for_pattern(None, Some(pred), None, None)
            .collect::<Result<Vec<Quad>, _>>()?;
        Ok(quads)
    }

    /// Objects of `<blank> <predicate> ?o`, where the subject is a *stored* blank
    /// node addressed by its label (the value returned by a prior query, without
    /// the leading `_:`). SPARQL surface syntax cannot reference a specific
    /// stored blank node — `_:x` in a query is a fresh existential — so this goes
    /// straight to the raw quad index. Scoped to `data_graphs` (empty = the
    /// default graph), matching the SHACL engine's `graph_scoped` semantics.
    pub fn blank_subject_objects(
        &self,
        blank_label: &str,
        predicate: &str,
        data_graphs: &[String],
    ) -> Vec<Term> {
        let subject = BlankNode::new_unchecked(blank_label);
        let pred = match NamedNodeRef::new(predicate) {
            Ok(p) => p,
            Err(_) => return Vec::new(),
        };
        let subj_ref = NamedOrBlankNodeRef::BlankNode(subject.as_ref());
        let collect = |graph: GraphNameRef<'_>| -> Vec<Term> {
            self.store
                .quads_for_pattern(Some(subj_ref), Some(pred), None, Some(graph))
                .filter_map(|q| q.ok().map(|q| q.object))
                .collect()
        };
        if data_graphs.is_empty() {
            collect(GraphNameRef::DefaultGraph)
        } else {
            let mut out = Vec::new();
            for g in data_graphs {
                if let Ok(gn) = NamedNodeRef::new(g) {
                    out.extend(collect(GraphNameRef::NamedNode(gn)));
                }
            }
            out
        }
    }

    /// Objects of `subject predicate ?o` within a single graph, where `subject`
    /// may be an IRI or a *stored* blank node (a `_:label` string). Goes through
    /// the raw quad index so blank-node subjects — which SPARQL surface syntax
    /// cannot name — are addressable. Used by the SHACL loader to walk RDF lists
    /// (`( … )` cells are blank nodes) and resolve blank-node shape attributes.
    pub fn objects_for_subject_in_graph(
        &self,
        subject: &str,
        predicate: &str,
        graph: Option<&str>,
    ) -> Vec<Term> {
        let subj: NamedOrBlankNode = match subject.strip_prefix("_:") {
            Some(label) => NamedOrBlankNode::BlankNode(BlankNode::new_unchecked(label)),
            None => match NamedNode::new(subject) {
                Ok(nn) => NamedOrBlankNode::NamedNode(nn),
                Err(_) => return Vec::new(),
            },
        };
        let pred = match NamedNodeRef::new(predicate) {
            Ok(p) => p,
            Err(_) => return Vec::new(),
        };
        let graph_name = match graph {
            Some(g) => match NamedNodeRef::new(g) {
                Ok(gn) => GraphNameRef::NamedNode(gn),
                Err(_) => return Vec::new(),
            },
            None => GraphNameRef::DefaultGraph,
        };
        self.store
            .quads_for_pattern(Some(subj.as_ref()), Some(pred), None, Some(graph_name))
            .filter_map(|q| q.ok().map(|q| q.object))
            .collect()
    }
}

// ── Namespace extraction (see TripleStore::graph_namespaces) ─────────────────

/// The namespace part of `iri`: everything up to and including the last `#`,
/// `/` or `:` that is followed by a local name.
///
/// This is the same split a Turtle writer makes when it shortens an IRI, so a
/// namespace returned here is one the serializer can actually use.
fn namespace_of(iri: &str) -> Option<&str> {
    let cut = iri
        .rfind('#')
        .or_else(|| iri.rfind('/'))
        .or_else(|| iri.rfind(':'))?;
    // A delimiter with nothing after it is the IRI's own end, not a namespace.
    (cut + 1 < iri.len()).then(|| &iri[..=cut])
}

/// Record `iri`'s namespace in `out`, if it has one.
fn collect_namespace(iri: &str, out: &mut std::collections::BTreeSet<String>) {
    if let Some(ns) = namespace_of(iri) {
        // Checked before inserting: `insert` alone would allocate a `String` for
        // every term in the graph, not just the first of each namespace.
        if !out.contains(ns) {
            out.insert(ns.to_string());
        }
    }
}

/// Detect RDF format from file extension.
pub fn detect_format_from_path(path: &Path) -> Result<RdfFormat, StoreError> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("ttl") | Some("turtle") => Ok(RdfFormat::Turtle),
        Some("nt") | Some("ntriples") => Ok(RdfFormat::NTriples),
        Some("rdf") | Some("xml") | Some("rdfxml") => Ok(RdfFormat::RdfXml),
        Some("nq") | Some("nquads") => Ok(RdfFormat::NQuads),
        Some("trig") => Ok(RdfFormat::TriG),
        Some(ext) => Err(StoreError::UnsupportedFormat(ext.to_string())),
        None => Err(StoreError::UnsupportedFormat("no extension".to_string())),
    }
}

// ── Fast-COUNT(*) shape recognition (see TripleStore::try_fast_count) ─────────────

/// If `pattern` is `SELECT (COUNT(*) AS ?v)` over a single full-scan triple
/// pattern, return the projected variable name `v`; otherwise `None`.
/// What a `COUNT(*)` full scan ranges over.
enum CountScope {
    Default,
    Named(String),
    AnyNamed,
}

fn count_star_var(pattern: &GraphPattern) -> Option<(String, CountScope)> {
    let GraphPattern::Project { inner, variables } = pattern else {
        return None;
    };
    let [variable] = variables.as_slice() else {
        return None;
    };
    Some((
        variable.as_str().to_string(),
        count_star_scope(inner, variable)?,
    ))
}

/// The scope of the `COUNT(*)` full scan whose count `p` binds to `variable`:
/// the aggregate itself, `Extend(Group)`, or a sub-select of it,
/// `Extend(Project(Extend(Group)))`. The second is how `Display` prints an
/// aggregate query, so it is what a query scoped by the dataset endpoint
/// (parsed, given its `FROM` clauses and printed again) reads as; only the
/// first was recognised, so a dataset's `COUNT(*)` was always scanned.
fn count_star_scope(
    p: &GraphPattern,
    variable: &opengraph::spargebra::term::Variable,
) -> Option<CountScope> {
    let GraphPattern::Extend {
        inner,
        variable: bound,
        expression: Expression::Variable(source),
    } = p
    else {
        return None;
    };
    if bound != variable {
        return None;
    }
    match inner.as_ref() {
        GraphPattern::Group {
            inner,
            variables,
            aggregates,
        } => {
            let [(counted, AggregateExpression::CountSolutions { distinct: false })] =
                aggregates.as_slice()
            else {
                return None;
            };
            if !variables.is_empty() || counted != source {
                return None;
            }
            full_scan_scope(inner)
        }
        GraphPattern::Project { inner, variables } if variables.as_slice() == [source.clone()] => {
            count_star_scope(inner, source)
        }
        _ => None,
    }
}

/// `{ ?s ?p ?o }`, `GRAPH <g> { ?s ?p ?o }` or `GRAPH ?g { ?s ?p ?o }` — and
/// nothing else in the pattern.
fn full_scan_scope(p: &GraphPattern) -> Option<CountScope> {
    match p {
        GraphPattern::Bgp { .. } if is_full_scan_bgp(p) => Some(CountScope::Default),
        GraphPattern::Graph { name, inner } if is_full_scan_bgp(inner) => match name {
            NamedNodePattern::NamedNode(n) => Some(CountScope::Named(n.as_str().to_string())),
            NamedNodePattern::Variable(v) => {
                // Only when ?g is not one of the triple's own variables.
                if let GraphPattern::Bgp { patterns } = inner.as_ref() {
                    let tp = &patterns[0];
                    let used = |t: &TermPattern| matches!(t, TermPattern::Variable(x) if x == v);
                    if used(&tp.subject)
                        || used(&tp.object)
                        || matches!(&tp.predicate, NamedNodePattern::Variable(x) if x == v)
                    {
                        return None;
                    }
                }
                Some(CountScope::AnyNamed)
            }
        },
        _ => None,
    }
}

fn is_full_scan_bgp(p: &GraphPattern) -> bool {
    matches!(p, GraphPattern::Bgp { patterns } if patterns.len() == 1 && all_distinct_vars(&patterns[0]))
}

fn all_distinct_vars(tp: &TriplePattern) -> bool {
    let s = match &tp.subject {
        TermPattern::Variable(v) => v.as_str(),
        _ => return false,
    };
    let p = match &tp.predicate {
        NamedNodePattern::Variable(v) => v.as_str(),
        _ => return false,
    };
    let o = match &tp.object {
        TermPattern::Variable(v) => v.as_str(),
        _ => return false,
    };
    s != p && p != o && s != o
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn fast_count_matches_normal_eval() {
        let store = TripleStore::in_memory().unwrap();
        // default graph: 3 triples
        store
            .load_str(
                "<http://e/a> <http://e/p> \"1\" . <http://e/b> <http://e/p> \"2\" . <http://e/c> <http://e/p> \"3\" .",
                RdfFormat::Turtle,
                None,
            )
            .unwrap();
        // named graph <http://g>: 2 triples
        store
            .load_str(
                "<http://e/x> <http://e/p> \"1\" . <http://e/y> <http://e/p> \"2\" .",
                RdfFormat::Turtle,
                Some("http://g"),
            )
            .unwrap();

        let count = |q: &str| -> String {
            match store.query(q).unwrap() {
                QueryResults::Solutions(s) => {
                    let sol = s.into_iter().next().unwrap().unwrap();
                    sol.get("c").map(|t| t.to_string()).unwrap_or_default()
                }
                _ => panic!("expected solutions"),
            }
        };

        // Fast path: default-graph count = 3.
        assert!(count("SELECT (COUNT(*) AS ?c) WHERE { ?s ?p ?o }").contains("\"3\""));
        // Fast path: FROM <g> counts only that graph = 2.
        assert!(
            count("SELECT (COUNT(*) AS ?c) FROM <http://g> WHERE { ?s ?p ?o }").contains("\"2\"")
        );
        // A COUNT with a FILTER must NOT be short-circuited — it must reflect the
        // filter (one default-graph triple has object "1"), proving the fast path
        // is skipped for anything but a bare full scan.
        assert!(
            count("SELECT (COUNT(*) AS ?c) WHERE { ?s ?p ?o FILTER(STR(?o) = \"1\") }")
                .contains("\"1\"")
        );
        // A two-pattern BGP COUNT is also not the bare-scan shape → normal eval.
        assert!(count(
            "SELECT (COUNT(*) AS ?c) WHERE { ?s <http://e/p> ?o . ?s <http://e/p> ?o2 }"
        )
        .contains("\"3\""));
    }

    /// `COUNT(*)` over several `FROM` graphs counts their RDF merge — a triple
    /// two of them hold counts once — as the evaluator does, and is answered
    /// without it: a dataset service's default graph merges its data graph
    /// with its shapes graph, and scanning the merge took 2.8 s at 3.5M
    /// triples (issue #468).
    #[test]
    fn fast_count_of_several_from_graphs_is_their_merge() {
        let dir = TempDir::new().unwrap();
        let store = TripleStore::open(dir.path())
            .unwrap()
            .with_query_cache(false, 0, 0)
            .with_parallel_query(false, 1, 0);
        store
            .update(
                "INSERT DATA {
                   GRAPH <http://g/data> { <http://e/a> <http://e/p> 1 . <http://e/b> <http://e/p> 2 .
                                           <http://e/c> <http://e/p> 3 . <http://e/d> <http://e/p> 4 }
                   GRAPH <http://g/shapes> { <http://e/a> <http://e/p> 1 . <http://e/s> <http://e/q> 5 }
                   GRAPH <http://g/vocab> { <http://e/s> <http://e/q> 5 . <http://e/t> <http://e/q> 6 }
                 }",
            )
            .unwrap();
        let count = |q: &str| -> String {
            match store.query(q).unwrap() {
                QueryResults::Solutions(s) => {
                    let sol = s.into_iter().next().unwrap().unwrap();
                    match sol.get("c") {
                        Some(Term::Literal(l)) => l.value().to_string(),
                        other => panic!("expected a count, got {other:?}"),
                    }
                }
                _ => panic!("expected solutions"),
            }
        };
        let fast_counts = || store.telemetry().summary().queries.by_served["fast_count"];
        let before = fast_counts();
        let cases = [
            ("FROM <http://g/data> FROM <http://g/shapes>", "5"),
            (
                "FROM <http://g/shapes> FROM <http://g/data> FROM <http://g/vocab>",
                "6",
            ),
            ("FROM <http://g/data> FROM <http://g/data>", "4"),
            (
                "FROM <http://g/shapes> FROM <http://g/vocab> FROM NAMED <http://g/data>",
                "3",
            ),
            ("FROM <http://g/data> FROM <http://g/missing>", "4"),
        ];
        for (from, expected) in cases {
            assert_eq!(
                count(&format!(
                    "SELECT (COUNT(*) AS ?c) {from} WHERE {{ ?s ?p ?o }}"
                )),
                expected,
                "{from}"
            );
            // The same count through the evaluator (a FILTER is not the
            // bare-scan shape).
            assert_eq!(
                count(&format!(
                    "SELECT (COUNT(*) AS ?c) {from} WHERE {{ ?s ?p ?o FILTER(true) }}"
                )),
                expected,
                "{from}: the evaluator's count"
            );
        }
        assert_eq!(
            fast_counts() - before,
            cases.len() as u64,
            "every merge was counted without the evaluator"
        );
    }

    /// A `COUNT(*)` printed back from its syntax tree — the form the dataset
    /// endpoint hands the store after giving a query its `FROM` clauses — is
    /// counted without the evaluator too, and a sub-select count whose
    /// variable the outer query does not project is not mistaken for one.
    #[test]
    fn fast_count_reads_a_count_printed_back_from_its_syntax_tree() {
        let store = TripleStore::in_memory()
            .unwrap()
            .with_query_cache(false, 0, 0);
        store
            .load_str(
                "<http://e/a> <http://e/p> 1 . <http://e/b> <http://e/p> 2 .",
                RdfFormat::Turtle,
                Some("http://g/data"),
            )
            .unwrap();
        let printed = crate::sparql::parser()
            .parse_query("SELECT (COUNT(*) AS ?c) FROM <http://g/data> WHERE { ?s ?p ?o }")
            .unwrap()
            .to_string();
        assert!(printed.contains("SELECT"), "{printed}");
        let fast_counts = || store.telemetry().summary().queries.by_served["fast_count"];
        let before = fast_counts();
        let QueryResults::Solutions(mut rows) = store.query(&printed).unwrap() else {
            panic!("expected solutions");
        };
        let row = rows.next().unwrap().unwrap();
        assert!(
            matches!(row.get("c"), Some(Term::Literal(l)) if l.value() == "2"),
            "{printed}: {row:?}"
        );
        assert_eq!(fast_counts() - before, 1, "{printed} was scanned");
        // `?x` is never bound: the answer is one row without it.
        let QueryResults::Solutions(mut rows) = store
            .query(
                "SELECT ?x FROM <http://g/data> \
                 WHERE { { SELECT (COUNT(*) AS ?y) WHERE { ?s ?p ?o } } }",
            )
            .unwrap()
        else {
            panic!("expected solutions");
        };
        assert_eq!(rows.next().unwrap().unwrap().get("x"), None);
        assert_eq!(fast_counts() - before, 1);
    }

    fn detect_format_from_mime(mime: &str) -> Result<RdfFormat, StoreError> {
        let mime = mime.split(';').next().unwrap_or(mime).trim();
        match mime {
            "text/turtle" | "application/x-turtle" => Ok(RdfFormat::Turtle),
            "application/n-triples" | "text/plain" => Ok(RdfFormat::NTriples),
            "application/rdf+xml" | "application/xml" => Ok(RdfFormat::RdfXml),
            "application/n-quads" | "text/x-nquads" => Ok(RdfFormat::NQuads),
            "application/trig" => Ok(RdfFormat::TriG),
            _ => Err(StoreError::UnsupportedFormat(mime.to_string())),
        }
    }

    #[test]
    fn test_in_memory_store() {
        let store = TripleStore::in_memory().unwrap();
        assert!(store.is_empty().unwrap());
    }

    // ── Durable blank nodes (opengraph integration) ─────────────────────────

    /// Distinct blank-node labels currently in the store (subject or object).
    fn distinct_bnodes(store: &TripleStore) -> std::collections::BTreeSet<String> {
        let mut set = std::collections::BTreeSet::new();
        for quad in store.store().iter() {
            let quad = quad.unwrap();
            if let NamedOrBlankNode::BlankNode(b) = &quad.subject {
                set.insert(b.as_str().to_string());
            }
            if let Term::BlankNode(b) = &quad.object {
                set.insert(b.as_str().to_string());
            }
        }
        set
    }

    /// The single anonymous node here is the durability test subject.
    const BNODE_TTL: &str = "@prefix ex: <http://example.org/> .\nex:a ex:p [ ex:v \"1\" ] .";

    #[test]
    fn preserve_mode_duplicates_blank_nodes_on_reimport() {
        // Legacy behaviour: each parse mints a fresh label, so re-importing the
        // same anonymous node creates a second, differently-labelled one.
        let store = TripleStore::in_memory()
            .unwrap()
            .with_blank_node_mode(BlankNodeMode::Preserve);
        store.load_str(BNODE_TTL, RdfFormat::Turtle, None).unwrap();
        store.load_str(BNODE_TTL, RdfFormat::Turtle, None).unwrap();
        assert_eq!(
            distinct_bnodes(&store).len(),
            2,
            "preserve mode duplicates the bnode"
        );
    }

    #[test]
    fn canonical_mode_makes_blank_nodes_durable_and_idempotent() {
        // Durable behaviour: the same anonymous structure always gets the same
        // content-derived label, so re-importing is idempotent (no duplicate) and
        // the label is stable across reloads.
        let store = TripleStore::in_memory()
            .unwrap()
            .with_blank_node_mode(BlankNodeMode::Canonical);
        store.load_str(BNODE_TTL, RdfFormat::Turtle, None).unwrap();
        let first = distinct_bnodes(&store);
        store.load_str(BNODE_TTL, RdfFormat::Turtle, None).unwrap();
        let second = distinct_bnodes(&store);
        assert_eq!(first.len(), 1, "one anonymous node");
        assert_eq!(
            first, second,
            "re-import must reproduce the same durable label"
        );
        assert!(
            first
                .iter()
                .next()
                .unwrap()
                .starts_with(opengraph::canonical::STABLE_PREFIX),
            "label should be a stable content hash"
        );
    }

    #[test]
    fn skolem_mode_replaces_blank_nodes_with_genid_iris() {
        let store = TripleStore::in_memory()
            .unwrap()
            .with_blank_node_mode(BlankNodeMode::Skolem);
        store.load_str(BNODE_TTL, RdfFormat::Turtle, None).unwrap();
        // No blank nodes remain; the anonymous node is now a durable genid IRI.
        assert!(
            distinct_bnodes(&store).is_empty(),
            "no blank nodes after Skolemization"
        );
        let has_genid = store.store().iter().any(|q| {
            let q = q.unwrap();
            matches!(&q.object, Term::NamedNode(n) if n.as_str().contains("/.well-known/genid/"))
        });
        assert!(has_genid, "blank node should become a genid IRI");
    }

    #[test]
    fn test_load_and_query() {
        let store = TripleStore::in_memory().unwrap();
        let ttl = r#"
            @prefix ex: <http://example.org/> .
            ex:alice ex:name "Alice" .
            ex:alice ex:age 30 .
            ex:bob ex:name "Bob" .
        "#;
        store.load_str(ttl, RdfFormat::Turtle, None).unwrap();
        assert_eq!(store.len().unwrap(), 3);

        let results = store
            .query("SELECT ?name WHERE { ?s <http://example.org/name> ?name } ORDER BY ?name")
            .unwrap();
        if let QueryResults::Solutions(solutions) = results {
            let names: Vec<String> = solutions
                .map(|s| s.unwrap().get("name").unwrap().to_string())
                .collect();
            assert_eq!(names.len(), 2);
            assert!(names[0].contains("Alice"));
            assert!(names[1].contains("Bob"));
        } else {
            panic!("Expected SELECT results");
        }
    }

    #[test]
    fn test_persistent_store() {
        // Use a unique subdirectory to avoid RocksDB lock conflicts
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("persistent_test");
        std::fs::create_dir_all(&db_path).unwrap();
        {
            let store = TripleStore::open(&db_path).unwrap();
            store
                .update("INSERT DATA { <http://example.org/s> <http://example.org/p> \"hello\" }")
                .unwrap();
            assert_eq!(store.len().unwrap(), 1);
            // Explicitly drop before re-opening
            drop(store);
        }
        // Reopen and verify data persisted
        {
            let store = TripleStore::open(&db_path).unwrap();
            assert_eq!(store.len().unwrap(), 1);
        }
    }

    #[test]
    fn test_sparql_update() {
        let store = TripleStore::in_memory().unwrap();
        store
            .update("INSERT DATA { <http://example.org/s> <http://example.org/p> \"value\" }")
            .unwrap();
        assert_eq!(store.len().unwrap(), 1);

        store
            .update("DELETE DATA { <http://example.org/s> <http://example.org/p> \"value\" }")
            .unwrap();
        assert_eq!(store.len().unwrap(), 0);
    }

    #[test]
    fn test_named_graphs() {
        let store = TripleStore::in_memory().unwrap();
        store
            .load_str(
                "<http://example.org/s> <http://example.org/p> \"v\" .",
                RdfFormat::NTriples,
                Some("http://example.org/graph1"),
            )
            .unwrap();
        let graphs = store.named_graphs().unwrap();
        assert_eq!(graphs.len(), 1);
        assert_eq!(graphs[0].as_str(), "http://example.org/graph1");
    }

    #[test]
    fn test_format_detection() {
        assert!(matches!(
            detect_format_from_path(Path::new("test.ttl")),
            Ok(RdfFormat::Turtle)
        ));
        assert!(matches!(
            detect_format_from_path(Path::new("test.nt")),
            Ok(RdfFormat::NTriples)
        ));
        assert!(matches!(
            detect_format_from_mime("text/turtle"),
            Ok(RdfFormat::Turtle)
        ));
        assert!(matches!(
            detect_format_from_mime("application/n-triples"),
            Ok(RdfFormat::NTriples)
        ));
    }

    // ── Surgical graph-index maintenance on store.update() ──────────────────

    /// Regression guard for the post-seed boot CPU peg: a single-graph
    /// `store.update()` must recount only the graph it writes to, never rescan
    /// every named graph (which on the viewer-3d-demo includes a 2.64M-triple
    /// `…/ifcowl` lift). Asserted via the index's per-graph scan counter.
    #[test]
    fn update_recounts_only_written_graph_not_unrelated_ones() {
        let store = TripleStore::in_memory().unwrap();

        // A "big" graph standing in for a dataset's multi-million-triple ifcOWL
        // lift — a full rebuild would rescan it on every write.
        let big = "http://example.org/big";
        let mut ttl = String::new();
        for i in 0..200 {
            ttl.push_str(&format!(
                "<http://example.org/s{i}> <http://example.org/p> \"{i}\" .\n"
            ));
        }
        store
            .load_str(&ttl, RdfFormat::NTriples, Some(big))
            .unwrap();
        // Two more unrelated named graphs, so a full rebuild scans several graphs.
        store
            .load_str(
                "<http://e/a> <http://e/p> \"1\" .",
                RdfFormat::NTriples,
                Some("http://example.org/other1"),
            )
            .unwrap();
        store
            .load_str(
                "<http://e/b> <http://e/p> \"2\" .",
                RdfFormat::NTriples,
                Some("http://example.org/other2"),
            )
            .unwrap();

        assert_eq!(store.graph_count_cached(Some(big)), Some(200));
        assert!(store.named_graphs().unwrap().len() >= 3);

        // Snapshot the scan counter, then run an UNRELATED targeted write into a
        // brand-new small graph.
        let before = store.graph_index.scan_count();
        store
            .update(
                "INSERT DATA { GRAPH <http://example.org/small> { <http://e/x> <http://e/p> \"v\" } }",
            )
            .unwrap();
        let targeted_scans = store.graph_index.scan_count() - before;

        // Exactly one graph (the small target) was recounted — NOT a full rebuild
        // that would have rescanned the big graph and the two others.
        assert_eq!(
            targeted_scans, 1,
            "a single-graph update must recount only its own graph"
        );

        // Counts stay correct: big graph untouched, small graph registered.
        assert_eq!(store.graph_count_cached(Some(big)), Some(200));
        assert_eq!(
            store.graph_count_cached(Some("http://example.org/small")),
            Some(1)
        );

        // Demonstrate the win explicitly: a full rebuild scans every graph.
        let before_rebuild = store.graph_index.scan_count();
        store.rebuild_graph_index();
        let rebuild_scans = store.graph_index.scan_count() - before_rebuild;
        assert!(
            rebuild_scans >= 4 && rebuild_scans > targeted_scans,
            "full rebuild ({rebuild_scans}) scans far more graphs than the targeted recount ({targeted_scans})"
        );
    }

    /// The targeted recount must leave the graph-count index byte-for-byte
    /// identical to an authoritative full rebuild, across the full mix of update
    /// shapes the fast path handles (named/default INSERT & DELETE DATA,
    /// DELETE/INSERT…WHERE, and a DELETE that empties a graph).
    #[test]
    fn targeted_update_index_matches_full_rebuild() {
        let store = TripleStore::in_memory().unwrap();
        let stmts = [
            "INSERT DATA { GRAPH <http://ex/a> { <http://ex/s> <http://ex/p> \"1\" } }",
            "INSERT DATA { GRAPH <http://ex/a> { <http://ex/s> <http://ex/p> \"2\" } }",
            "INSERT DATA { GRAPH <http://ex/b> { <http://ex/s> <http://ex/p> \"1\" } }",
            "INSERT DATA { <http://ex/s> <http://ex/p> \"default\" }",
            // Empties graph b (the graph stays registered in oxigraph at count 0).
            "DELETE DATA { GRAPH <http://ex/b> { <http://ex/s> <http://ex/p> \"1\" } }",
            // DELETE/INSERT…WHERE rewriting one triple in graph a.
            "DELETE { GRAPH <http://ex/a> { <http://ex/s> <http://ex/p> \"1\" } } \
             INSERT { GRAPH <http://ex/a> { <http://ex/s> <http://ex/p> \"3\" } } \
             WHERE  { GRAPH <http://ex/a> { <http://ex/s> <http://ex/p> \"1\" } }",
            // DELETE DATA on a graph that never existed → must NOT add a ghost entry.
            "DELETE DATA { GRAPH <http://ex/never> { <http://ex/s> <http://ex/p> \"x\" } }",
        ];
        for s in stmts {
            store.update(s).unwrap();
        }

        let mut targeted = store.graph_counts();
        targeted.sort();

        store.rebuild_graph_index();
        let mut rebuilt = store.graph_counts();
        rebuilt.sort();

        assert_eq!(
            targeted, rebuilt,
            "targeted recount must match a full rebuild exactly"
        );
        // Sanity: the never-existed graph is absent in both.
        assert_eq!(store.graph_count_cached(Some("http://ex/never")), None);
    }

    /// Static target analysis: only statically-known write graphs yield a
    /// targeted recount; anything unbounded falls back to a full rebuild (`None`).
    #[test]
    fn static_update_targets_bounds_known_graphs() {
        let t = TripleStore::static_update_targets;

        // INSERT/DELETE DATA into a named graph ⇒ just that graph.
        assert_eq!(
            t("INSERT DATA { GRAPH <http://ex/g> { <http://ex/s> <http://ex/p> <http://ex/o> } }"),
            Some(vec![Some("http://ex/g".to_string())])
        );
        // INSERT DATA into the default graph ⇒ the default-graph target (None).
        assert_eq!(
            t("INSERT DATA { <http://ex/s> <http://ex/p> <http://ex/o> }"),
            Some(vec![None])
        );
        // Several distinct graphs ⇒ all of them, deduped (many quads, one graph each).
        let many = t("INSERT DATA { \
                GRAPH <http://ex/a> { <http://ex/s> <http://ex/p> <http://ex/o> } \
                GRAPH <http://ex/b> { <http://ex/s> <http://ex/p> <http://ex/o> } \
                GRAPH <http://ex/a> { <http://ex/s> <http://ex/p> <http://ex/o2> } }")
        .unwrap();
        assert_eq!(many.len(), 2);
        assert!(many.contains(&Some("http://ex/a".to_string())));
        assert!(many.contains(&Some("http://ex/b".to_string())));
        // DELETE/INSERT…WHERE with literal graph templates ⇒ those graphs.
        assert_eq!(
            t(
                "DELETE { GRAPH <http://ex/g> { <http://ex/s> <http://ex/p> ?o } } \
               INSERT { GRAPH <http://ex/g> { <http://ex/s> <http://ex/p> \"x\" } } \
               WHERE  { GRAPH <http://ex/g> { OPTIONAL { <http://ex/s> <http://ex/p> ?o } } }"
            ),
            Some(vec![Some("http://ex/g".to_string())])
        );

        // Unbounded / whole-graph effects ⇒ full rebuild (None).
        assert_eq!(
            t("DELETE { GRAPH ?g { ?s ?p ?o } } WHERE { GRAPH ?g { ?s ?p ?o } }"),
            None,
            "variable graph target can't be bounded"
        );
        assert_eq!(t("CLEAR ALL"), None);
        assert_eq!(t("DROP NAMED"), None);
        // A whole-graph operation on one named graph is bounded to it, and
        // so is a MOVE (spargebra rewrites it into drops and an insert).
        assert_eq!(
            t("DROP GRAPH <http://ex/g>"),
            Some(vec![Some("http://ex/g".to_string())])
        );
        assert_eq!(
            t("CREATE GRAPH <http://ex/g>"),
            Some(vec![Some("http://ex/g".to_string())])
        );
        assert_eq!(t("CLEAR DEFAULT"), Some(vec![None]));
        assert_eq!(
            t("MOVE SILENT GRAPH <http://ex/a> TO GRAPH <http://ex/b>"),
            Some(vec![
                Some("http://ex/a".to_string()),
                Some("http://ex/b".to_string())
            ])
        );
        assert_eq!(
            t("this is not a valid update"),
            None,
            "parse miss → rebuild"
        );
    }

    // ── Prefixed serialization ───────────────────────────────────────────────

    const SH: &str = "http://www.w3.org/ns/shacl#";
    const EX: &str = "http://example.org/";

    fn shapes_store() -> TripleStore {
        let store = TripleStore::in_memory().unwrap();
        store
            .load_str(
                "@prefix sh: <http://www.w3.org/ns/shacl#> .\n\
                 @prefix ex: <http://example.org/> .\n\
                 ex:PersonShape a sh:NodeShape ; sh:targetClass ex:Person ; \
                 sh:name \"people\" ; sh:minCount 1 .",
                RdfFormat::Turtle,
                Some("urn:g"),
            )
            .unwrap();
        store
    }

    #[test]
    fn namespace_of_splits_on_the_last_delimiter() {
        assert_eq!(
            namespace_of("http://www.w3.org/ns/shacl#NodeShape"),
            Some(SH)
        );
        assert_eq!(namespace_of("http://example.org/Person"), Some(EX));
        assert_eq!(namespace_of("urn:example:thing"), Some("urn:example:"));
        // Nothing follows the delimiter, so there is no local name to shorten.
        assert_eq!(namespace_of("http://example.org/"), None);
        assert_eq!(namespace_of("bare"), None);
    }

    #[test]
    fn graph_namespaces_lists_only_what_the_graph_uses() {
        let store = shapes_store();
        let ns = store.graph_namespaces(Some("urn:g")).unwrap();
        assert!(ns.contains(SH), "{ns:?}");
        assert!(ns.contains(EX), "{ns:?}");
        assert!(
            ns.contains("http://www.w3.org/1999/02/22-rdf-syntax-ns#"),
            "rdf:type is a term of the graph: {ns:?}"
        );
        // Neither the plain string's xsd:string nor the integer's xsd:integer is
        // ever written out, so xsd has no CURIE to shorten here.
        assert!(!ns.contains("http://www.w3.org/2001/XMLSchema#"), "{ns:?}");

        // A datatype Turtle *does* write out puts its namespace back in.
        let dated = TripleStore::in_memory().unwrap();
        dated
            .load_str(
                "<http://e/s> <http://e/p> \
                 \"2024-01-01\"^^<http://www.w3.org/2001/XMLSchema#date> .",
                RdfFormat::Turtle,
                Some("urn:g"),
            )
            .unwrap();
        assert!(dated
            .graph_namespaces(Some("urn:g"))
            .unwrap()
            .contains("http://www.w3.org/2001/XMLSchema#"));
    }

    #[test]
    fn a_registered_namespace_keeps_its_own_label_against_a_fallback() {
        // Both namespaces resolve to the label `foaf`: one because it IS the
        // registered namespace, the other by falling back to it. Claiming in
        // namespace-string order would hand the label to whichever sorts first
        // and leave the real one written out in full.
        let store = TripleStore::in_memory().unwrap();
        let g = "urn:g";
        store
            .load_str(
                "<http://a.example/x/Thing> <http://xmlns.com/foaf/0.1/knows> \
                 <http://xmlns.com/foaf/0.1/Person> .",
                RdfFormat::NTriples,
                Some(g),
            )
            .unwrap();

        let foaf = "http://xmlns.com/foaf/0.1/";
        let out = String::from_utf8(
            store
                .dump_prefixed(RdfFormat::Turtle, Some(g), |ns| {
                    if ns == foaf {
                        Some(("foaf".to_string(), foaf.to_string()))
                    } else if ns.starts_with("http://a.example/") {
                        // A fallback: a shorter, registered namespace under the
                        // same label.
                        Some(("foaf".to_string(), "http://a.example/".to_string()))
                    } else {
                        None
                    }
                })
                .unwrap(),
        )
        .unwrap();

        assert!(
            out.contains(&format!("@prefix foaf: <{foaf}>")),
            "the namespace that owns the label keeps it:\n{out}"
        );
        assert!(out.contains("foaf:knows"), "{out}");
        assert_eq!(
            out.matches("@prefix foaf:").count(),
            1,
            "one label, one namespace:\n{out}"
        );
    }

    #[test]
    fn dump_prefixed_writes_curies_for_resolved_namespaces_only() {
        let store = shapes_store();
        let ttl = String::from_utf8(
            store
                .dump_prefixed(RdfFormat::Turtle, Some("urn:g"), |ns| {
                    (ns == SH).then(|| ("sh".to_string(), SH.to_string()))
                })
                .unwrap(),
        )
        .unwrap();
        assert!(ttl.contains(&format!("@prefix sh: <{SH}>")), "{ttl}");
        assert!(ttl.contains("sh:NodeShape"), "{ttl}");
        // Declined by the resolver, so it must still be written in full.
        assert!(!ttl.contains("@prefix ex:"), "{ttl}");
        assert!(ttl.contains("<http://example.org/PersonShape>"), "{ttl}");
        // The plain dump is unchanged: the prefixed path is opt-in.
        let plain =
            String::from_utf8(store.dump(RdfFormat::Turtle, Some("urn:g")).unwrap()).unwrap();
        assert!(!plain.contains("@prefix"), "{plain}");
    }

    #[test]
    fn dump_prefixed_declares_a_label_once() {
        let store = shapes_store();
        // A resolver that hands every namespace the same label: the second one
        // must be dropped, not re-point the first namespace's CURIEs.
        let ttl = String::from_utf8(
            store
                .dump_prefixed(RdfFormat::Turtle, Some("urn:g"), |ns| {
                    Some(("v".to_string(), ns.to_string()))
                })
                .unwrap(),
        )
        .unwrap();
        assert_eq!(ttl.matches("@prefix v:").count(), 1, "{ttl}");
        // Invalid Turtle labels are refused outright.
        let bad = String::from_utf8(
            store
                .dump_prefixed(RdfFormat::Turtle, Some("urn:g"), |ns| {
                    Some(("1 bad".to_string(), ns.to_string()))
                })
                .unwrap(),
        )
        .unwrap();
        assert!(!bad.contains("@prefix"), "{bad}");
    }

    #[test]
    fn dump_prefixed_declares_the_namespace_the_resolver_returns() {
        let store = TripleStore::in_memory().unwrap();
        store
            .load_str(
                "<http://example.org/shapes/PersonShape> \
                 <http://www.w3.org/ns/shacl#targetClass> \
                 <http://example.org/shapes/Person> .",
                RdfFormat::Turtle,
                Some("urn:g"),
            )
            .unwrap();
        // Both IRIs split at `.../shapes/`, but the resolver only knows the
        // shorter `http://example.org/`; declaring the split namespace under
        // `ex` would misname it.
        let ttl = String::from_utf8(
            store
                .dump_prefixed(RdfFormat::Turtle, Some("urn:g"), |ns| {
                    ns.starts_with("http://example.org/")
                        .then(|| ("ex".to_string(), "http://example.org/".to_string()))
                })
                .unwrap(),
        )
        .unwrap();
        assert!(ttl.contains("@prefix ex: <http://example.org/>"), "{ttl}");
        assert!(!ttl.contains("<http://example.org/shapes/"), "{ttl}");
        // The `/` left in the local name is escaped, not dropped.
        assert!(ttl.contains(r"ex:shapes\/PersonShape"), "{ttl}");
    }

    #[test]
    fn dump_prefixed_round_trips_and_leaves_n_triples_alone() {
        let store = shapes_store();
        let ttl = store
            .dump_prefixed(RdfFormat::Turtle, Some("urn:g"), |ns| {
                (ns == SH).then(|| ("sh".to_string(), SH.to_string()))
            })
            .unwrap();
        let reloaded = TripleStore::in_memory().unwrap();
        reloaded
            .load_str(
                &String::from_utf8(ttl).unwrap(),
                RdfFormat::Turtle,
                Some("urn:g"),
            )
            .unwrap();
        let lines = |s: &TripleStore| {
            let nt =
                String::from_utf8(s.dump(RdfFormat::NTriples, Some("urn:g")).unwrap()).unwrap();
            let mut l: Vec<String> = nt.lines().map(str::to_string).collect();
            l.sort();
            l
        };
        assert_eq!(lines(&reloaded), lines(&store));
        // A format with no prefix header falls through unchanged.
        let nt = store
            .dump_prefixed(RdfFormat::NTriples, Some("urn:g"), |ns| {
                Some(("sh".to_string(), ns.to_string()))
            })
            .unwrap();
        assert_eq!(nt, store.dump(RdfFormat::NTriples, Some("urn:g")).unwrap());
    }

    /// `drop_graphs_with_update`: the drops and the update land together, the
    /// index forgets the dropped graphs and recounts the written one, and an
    /// update that writes an undeclared graph is refused before anything runs.
    #[test]
    fn drop_graphs_with_update_is_one_bounded_write() {
        let store = TripleStore::in_memory().unwrap();
        for (g, n) in [("urn:v1", 3), ("urn:keep", 1), ("urn:reg", 2)] {
            for i in 0..n {
                store
                    .update(&format!(
                        "INSERT DATA {{ GRAPH <{g}> {{ <urn:s{i}> <urn:p> <urn:o> }} }}"
                    ))
                    .unwrap();
            }
        }
        // An update that writes a graph it did not declare: refused, nothing changed.
        let err = store.drop_graphs_with_update(
            &["urn:v1"],
            "DELETE WHERE { GRAPH <urn:keep> { ?s ?p ?o } }",
            &["urn:reg"],
        );
        assert!(err.is_err());
        assert_eq!(store.graph_count_cached(Some("urn:v1")), Some(3));
        assert_eq!(store.graph_count_cached(Some("urn:keep")), Some(1));

        store
            .drop_graphs_with_update(
                &["urn:v1"],
                "PREFIX ex: <urn:> DELETE WHERE { GRAPH <urn:reg> { ex:s0 ?p ?o } }",
                &["urn:reg"],
            )
            .unwrap();
        assert_eq!(store.graph_count_cached(Some("urn:v1")), None);
        assert_eq!(store.graph_count_cached(Some("urn:reg")), Some(1));
        assert_eq!(store.graph_count_cached(Some("urn:keep")), Some(1));
        let names: Vec<String> = store
            .named_graphs()
            .unwrap()
            .into_iter()
            .map(|n| n.as_str().to_string())
            .collect();
        assert!(!names.contains(&"urn:v1".to_string()), "{names:?}");
        assert!(matches!(
            store.query("ASK { GRAPH <urn:reg> { <urn:s1> <urn:p> <urn:o> } }"),
            Ok(QueryResults::Boolean(true))
        ));
    }
}

/// Issue #468 (found profiling it): a query the HTTP layer gave up on kept
/// evaluating on its blocking thread.
#[cfg(test)]
mod cancellation_tests {
    use super::*;
    use oxigraph::sparql::{CancellationToken, QueryResults};

    #[test]
    fn a_cancelled_query_stops_evaluating() {
        // The engine path only: the accelerator's columnar copy has no token.
        let store = TripleStore::in_memory()
            .unwrap()
            .with_query_cache(false, 0, 0)
            .with_parallel_query(false, 1, 0);
        let mut ttl = String::new();
        for i in 0..20_000 {
            ttl.push_str(&format!("<http://e/s{i}> <http://e/p> <http://e/o{i}> .\n"));
        }
        store.load_str(&ttl, RdfFormat::Turtle, None).unwrap();
        // 4e8 combinations: minutes on its own.
        let q = "SELECT (COUNT(*) AS ?n) WHERE { ?a <http://e/p> ?b . ?c <http://e/p> ?d }";
        let token = CancellationToken::new();
        let canceller = {
            let token = token.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(200));
                token.cancel();
            })
        };
        let start = std::time::Instant::now();
        let outcome = store
            .query_cancellable(q, Some(&token))
            .and_then(|r| match r {
                QueryResults::Solutions(mut rows) => match rows.next() {
                    Some(Err(e)) => Err(e.into()),
                    other => Ok(other.is_some()),
                },
                _ => Ok(true),
            });
        canceller.join().unwrap();
        assert!(
            outcome.is_err(),
            "the cancelled evaluation ends in an error"
        );
        assert!(
            start.elapsed() < std::time::Duration::from_secs(20),
            "it stopped soon after the cancel ({:?})",
            start.elapsed()
        );
    }
}

#[cfg(test)]
mod delta_primitive_tests {
    use super::*;
    use crate::store::changes::{Extent, DEFAULT_MAX_PAYLOAD, DEFAULT_MAX_SCAN};

    fn recording() -> TripleStore {
        TripleStore::in_memory()
            .unwrap()
            .with_change_capture(DEFAULT_MAX_SCAN, DEFAULT_MAX_PAYLOAD)
    }

    fn fill(store: &TripleStore, g: &str, n: usize) {
        let nt: String = (0..n)
            .map(|i| format!("<http://e/s{i}> <http://e/p> \"{i}\" .\n"))
            .collect();
        store.load_str(&nt, RdfFormat::NTriples, Some(g)).unwrap();
    }

    fn exact(store: &TripleStore, g: &str) -> usize {
        store
            .store
            .quads_for_pattern(
                None,
                None,
                None,
                Some(GraphNameRef::NamedNode(NamedNodeRef::new(g).unwrap())),
            )
            .count()
    }

    /// Delta note §2.6: with the delta in hand a write adjusts the count
    /// index; it does not rescan the graph. `scan_count` is the regression
    /// test the note names, and the counts must still equal a real recount.
    #[test]
    fn a_recorded_write_adjusts_the_count_index_without_a_rescan() {
        let store = recording();
        let g = "http://e/big";
        fill(&store, g, 300);
        let scans = store.graph_index.scan_count();

        // A ground update: exact by simulation.
        store
            .update(&format!(
                "INSERT DATA {{ GRAPH <{g}> {{ <http://e/new> <http://e/p> 1 }} }} ; \
                 DELETE DATA {{ GRAPH <{g}> {{ <http://e/s0> <http://e/p> \"0\" }} }}"
            ))
            .unwrap();
        // A pattern update within the scan cap: exact by its before/after image.
        store
            .update(&format!(
                "DELETE {{ GRAPH <{g}> {{ ?s <http://e/p> \"1\" }} }} WHERE {{ GRAPH <{g}> {{ ?s <http://e/p> \"1\" }} }}"
            ))
            .unwrap();
        // A batch, and a bulk insert with duplicates and present quads.
        store
            .batch_update(&[format!(
                "INSERT DATA {{ GRAPH <{g}> {{ <http://e/b1> <http://e/p> 2 }} }}"
            )])
            .unwrap();
        let q = |s: &str| {
            Quad::new(
                NamedNode::new(s).unwrap(),
                NamedNode::new("http://e/p").unwrap(),
                Literal::from(7),
                GraphName::NamedNode(NamedNode::new(g).unwrap()),
            )
        };
        store
            .bulk_insert_quads(
                vec![q("http://e/k1"), q("http://e/k1"), q("http://e/k2")],
                &[g.to_string()],
            )
            .unwrap();
        assert_eq!(
            store.graph_index.scan_count(),
            scans,
            "no write rescanned the graph"
        );
        assert_eq!(store.graph_count_cached(Some(g)), Some(exact(&store, g)));
        assert_eq!(exact(&store, g), 300 + 1 - 1 - 1 + 1 + 2);

        // Capture off: the old recount, and the same answer.
        let off = TripleStore::in_memory()
            .unwrap()
            .with_change_capture_disabled();
        fill(&off, g, 5);
        let before = off.graph_index.scan_count();
        off.update(&format!(
            "DELETE {{ GRAPH <{g}> {{ ?s <http://e/p> \"1\" }} }} WHERE {{ GRAPH <{g}> {{ ?s <http://e/p> \"1\" }} }}"
        ))
        .unwrap();
        assert_eq!(off.graph_index.scan_count(), before + 1);
        assert_eq!(off.graph_count_cached(Some(g)), Some(4));
    }

    /// Emptying a graph leaves the index exactly where a recount leaves it —
    /// the adjust path must not keep a ghost entry a recount would drop, nor
    /// drop one a recount keeps.
    #[test]
    fn a_write_that_empties_a_graph_leaves_the_index_as_a_recount_would() {
        let g = "http://e/once";
        let run = |store: &TripleStore| {
            fill(store, g, 2);
            store
                .update(&format!("DELETE WHERE {{ GRAPH <{g}> {{ ?s ?p ?o }} }}"))
                .unwrap();
            store
                .update(
                    "DELETE DATA { GRAPH <http://e/other> { <http://e/a> <http://e/b> <http://e/c> } }",
                )
                .unwrap();
            let mut entries = store.graph_index.all_entries();
            entries.sort();
            entries
        };
        let adjusted = run(&recording());
        let recounted = run(&TripleStore::in_memory()
            .unwrap()
            .with_change_capture_disabled());
        assert_eq!(adjusted, recounted);
    }

    /// Delta note §8.2 item 8: a blank node read back from a row's N-Quads
    /// payload is the same blank node to `Transaction::remove`.
    #[test]
    fn apply_delta_removes_a_blank_node_quad_read_back_from_its_row() {
        let store = recording();
        let g = "http://e/bn";
        store
            .load_str(
                "<http://e/a> <http://e/geom> _:b . _:b <http://e/x> \"1\" .",
                RdfFormat::Turtle,
                Some(g),
            )
            .unwrap();
        let row = store.changes().rows_after(0, 10).pop().unwrap();
        assert_eq!(row.extent, Extent::Full);
        assert!(row.has_bnode);
        // A quad read back from the store, printed as N-Quads and parsed
        // again — what a before-image row holds — names the same blank node.
        for stored in store
            .store
            .quads_for_pattern(None, None, None, None)
            .flatten()
        {
            let mut buf = Vec::new();
            let mut w = RdfSerializer::from_format(RdfFormat::NQuads).for_writer(&mut buf);
            w.serialize_quad(stored.as_ref()).unwrap();
            w.finish().unwrap();
            let back = changes::parse_nquads(std::str::from_utf8(&buf).unwrap());
            assert_eq!(back.len(), 1);
            assert!(store.store.contains(back[0].as_ref()).unwrap(), "{stored}");
        }
        // Round trip through the payload text, as a chain replay would.
        let quads = changes::decode_text(row.added.as_deref());
        assert_eq!(quads.len(), 2);
        let (ins, del) = store
            .apply_quad_ops(&QuadOp::from_delta(Vec::new(), quads))
            .unwrap();
        assert!(ins.is_empty());
        assert_eq!(del.len(), 2, "both blank-node quads matched and went");
        assert_eq!(exact(&store, g), 0);
        let undo = store.changes().rows_after(row.seq.unwrap(), 10);
        assert_eq!(undo.len(), 1);
        assert_eq!(undo[0].origin, "patch");
        assert_eq!(undo[0].removed_n, 2);
        assert_eq!(undo[0].post_count, Some(0));
    }

    #[test]
    fn apply_quad_ops_counts_only_real_changes() {
        let store = recording();
        let g = "http://e/net";
        fill(&store, g, 3);
        let q = |i: usize| {
            Quad::new(
                NamedNode::new(format!("http://e/s{i}")).unwrap(),
                NamedNode::new("http://e/p").unwrap(),
                Literal::from(i.to_string()),
                GraphName::NamedNode(NamedNode::new(g).unwrap()),
            )
        };
        // s0 is present (re-adding it is no change), s9 absent (removing it is
        // no change), s1 goes, s5 comes.
        let (ins, del) = store
            .apply_quad_ops(&QuadOp::from_delta(vec![q(0), q(5)], vec![q(1), q(9)]))
            .unwrap();
        assert_eq!(ins, vec![q(5)]);
        assert_eq!(del, vec![q(1)]);
        assert_eq!(store.graph_count_cached(Some(g)), Some(3));
        let row = store.changes().rows_after(0, 10).pop().unwrap();
        assert_eq!((row.added_n, row.removed_n), (1, 1));
        // Chunked: same result, several transactions. (The chunk size is
        // passed, not set through the environment, which every test in the
        // process shares.)
        let (ins, del) = store
            .apply_ops(&QuadOp::from_delta(vec![q(6), q(7)], vec![q(2)]), 1)
            .unwrap();
        assert_eq!((ins.len(), del.len()), (2, 1));
        assert_eq!(store.graph_count_cached(Some(g)), Some(exact(&store, g)));
    }

    /// A bulk insert into a graph that holds nothing is not probed quad by
    /// quad, and its rows are what probing gave: duplicates within the batch
    /// count once, and over the payload cap the row keeps counts only.
    #[test]
    fn a_bulk_insert_into_a_new_graph_is_counted_without_probes() {
        let quad = |g: &str, i: usize| {
            Quad::new(
                NamedNode::new(format!("http://e/s{i}")).unwrap(),
                NamedNode::new("http://e/p").unwrap(),
                Literal::from(i.to_string()),
                GraphName::NamedNode(NamedNode::new(g).unwrap()),
            )
        };
        let store = TripleStore::in_memory()
            .unwrap()
            .with_change_capture(DEFAULT_MAX_SCAN, 4);
        let (small, big, old) = ("http://e/small", "http://e/big", "http://e/old");
        fill(&store, old, 2);
        let mut quads: Vec<Quad> = (0..3).map(|i| quad(small, i)).collect();
        quads.push(quad(small, 0));
        quads.extend((0..6).map(|i| quad(big, i)));
        // s1 is already in `old`, s5 is not.
        quads.extend([quad(old, 1), quad(old, 5)]);
        let affected = [small.to_string(), big.to_string(), old.to_string()];
        let before = store.changes().last_seq();
        store.bulk_insert_quads(quads, &affected).unwrap();
        let rows = store.changes().rows_after(before, 10);
        let row = |g: &str| {
            rows.iter()
                .find(|r| r.graph_iri.as_deref() == Some(g))
                .unwrap()
        };
        assert_eq!((row(small).extent, row(small).added_n), (Extent::Full, 3));
        assert_eq!((row(big).extent, row(big).added_n), (Extent::Counts, 6));
        assert!(row(big).added.is_none());
        assert_eq!((row(old).extent, row(old).added_n), (Extent::Full, 1));
        for (g, n) in [(small, 3), (big, 6), (old, 3)] {
            assert_eq!(store.graph_count_cached(Some(g)), Some(n), "{g}");
            assert_eq!(exact(&store, g), n);
        }
    }

    /// Delta note §2.2: a version copy goes into its snapshot graph in
    /// batches, and each batch's row is `counts`, not `unknown`, so the count
    /// index adds the batch instead of recounting the growing copy — which
    /// made a 9M-quad checkpoint cut quadratic (48 minutes). With the log off
    /// the copy is counted the same way.
    #[test]
    fn a_version_copy_is_counted_batch_by_batch_without_a_rescan() {
        let snap = "http://localhost/dataset/d1/version/1.0.0/g";
        let batch = |from: usize| -> Vec<Quad> {
            (from..from + 10)
                .map(|i| {
                    Quad::new(
                        NamedNode::new(format!("http://e/s{i}")).unwrap(),
                        NamedNode::new("http://e/p").unwrap(),
                        Literal::from(i.to_string()),
                        GraphName::NamedNode(NamedNode::new(snap).unwrap()),
                    )
                })
                .collect()
        };
        let off = TripleStore::in_memory()
            .unwrap()
            .with_change_capture_disabled();
        for store in [recording(), off] {
            let affected = [snap.to_string()];
            store.bulk_insert_quads(batch(0), &affected).unwrap();
            let scans = store.graph_index.scan_count();
            store.bulk_insert_quads(batch(10), &affected).unwrap();
            // Five fresh, five already copied (a retried batch).
            store.bulk_insert_quads(batch(15), &affected).unwrap();
            assert_eq!(store.graph_index.scan_count(), scans, "no recount");
            assert_eq!(store.graph_count_cached(Some(snap)), Some(25));
            assert_eq!(exact(&store, snap), 25);
            if store.changes().enabled() {
                let rows = store.changes().rows_after(0, 10);
                assert_eq!(rows.len(), 3);
                for (row, n) in rows.iter().zip([10i64, 10, 5]) {
                    assert_eq!(row.extent, Extent::Counts);
                    assert_eq!(row.added_n, n);
                    assert!(row.added.is_none(), "a version's graph keeps no payload");
                }
            }
        }
    }

    /// Delta note §8.5 Q2: a streamed default-graph load used to be one
    /// store-scoped unknown row, closing every chain in the store on every
    /// boot that seeded a multi-graph payload.
    #[test]
    fn a_streamed_load_records_exact_rows_per_graph() {
        let store = recording();
        let a = "http://e/ga";
        store
            .load_str(
                &format!("<http://e/x> <http://e/p> \"old\" <{a}> ."),
                RdfFormat::NQuads,
                None,
            )
            .unwrap();
        let seq0 = store.changes().last_seq();
        let nq = format!(
            "<http://e/x> <http://e/p> \"old\" <{a}> .\n\
             <http://e/y> <http://e/p> \"1\" <{a}> .\n\
             <http://e/y> <http://e/p> \"1\" <{a}> .\n\
             <http://e/z> <http://e/p> \"2\" <http://e/gb> .\n"
        );
        store.load_str(&nq, RdfFormat::NQuads, None).unwrap();
        let rows = store.changes().rows_after(seq0, 10);
        assert!(rows.iter().all(|r| r.scope == "graph"), "{rows:?}");
        let row = |g: &str| {
            rows.iter()
                .find(|r| r.graph_iri.as_deref() == Some(g))
                .unwrap()
        };
        assert_eq!(row(a).extent, Extent::Full);
        assert_eq!(row(a).added_n, 1, "present and repeated quads count once");
        assert_eq!(row("http://e/gb").added_n, 1);
        assert_eq!(store.graph_count_cached(Some(a)), Some(2));
        assert_eq!(store.graph_count_cached(Some("http://e/gb")), Some(1));

        // Over the probe budget a graph is unknown — that graph, not the store.
        let small = TripleStore::in_memory()
            .unwrap()
            .with_change_capture(1, 1000);
        small.load_str(&nq, RdfFormat::NQuads, None).unwrap();
        let rows = small.changes().rows_after(0, 10);
        assert!(rows.iter().all(|r| r.scope == "graph"));
        assert!(rows.iter().any(|r| r.extent == Extent::Unknown));
        assert_eq!(small.graph_count_cached(Some(a)), Some(exact(&small, a)));
    }
}

#[cfg(test)]
mod fast_count_scope_tests {
    use super::*;
    use oxigraph::sparql::QueryResults;

    fn count(store: &TripleStore, q: &str) -> Option<i64> {
        match store.query(q).ok()? {
            QueryResults::Solutions(mut s) => s.next()?.ok()?.get(0).and_then(|t| match t {
                Term::Literal(l) => l.value().parse().ok(),
                _ => None,
            }),
            _ => None,
        }
    }

    /// `COUNT(*)` over `GRAPH <g>` / `GRAPH ?g` is answered from the count
    /// index — exact, and without a scan — and respects `FROM NAMED`.
    #[test]
    fn graph_scoped_counts_come_from_the_index() {
        let store = TripleStore::in_memory().unwrap();
        store
            .update("INSERT DATA { GRAPH <urn:a> { <urn:s> <urn:p> 1, 2, 3 } GRAPH <urn:b> { <urn:s> <urn:p> 4 } <urn:d> <urn:p> 5 }")
            .unwrap();
        let scans = store.graph_index.scan_count();
        assert_eq!(
            count(
                &store,
                "SELECT (COUNT(*) AS ?c) WHERE { GRAPH <urn:a> { ?s ?p ?o } }"
            ),
            Some(3)
        );
        assert_eq!(
            count(
                &store,
                "SELECT (COUNT(*) AS ?c) WHERE { GRAPH <urn:b> { ?s ?p ?o } }"
            ),
            Some(1)
        );
        assert_eq!(
            count(
                &store,
                "SELECT (COUNT(*) AS ?c) WHERE { GRAPH ?g { ?s ?p ?o } }"
            ),
            Some(4)
        );
        assert_eq!(
            count(
                &store,
                "SELECT (COUNT(*) AS ?c) FROM NAMED <urn:b> WHERE { GRAPH ?g { ?s ?p ?o } }"
            ),
            Some(1)
        );
        assert_eq!(
            count(
                &store,
                "SELECT (COUNT(*) AS ?c) FROM NAMED <urn:b> WHERE { GRAPH <urn:a> { ?s ?p ?o } }"
            ),
            Some(0)
        );
        assert_eq!(
            count(
                &store,
                "SELECT (COUNT(*) AS ?c) WHERE { GRAPH <urn:none> { ?s ?p ?o } }"
            ),
            Some(0)
        );
        assert_eq!(
            store.graph_index.scan_count(),
            scans,
            "no graph scan for any of them"
        );
        // A count that binds the graph variable inside the triple is not a full scan.
        assert_eq!(
            count(
                &store,
                "SELECT (COUNT(*) AS ?c) WHERE { GRAPH ?g { ?g ?p ?o } }"
            ),
            Some(0)
        );
    }
}

#[cfg(test)]
mod graph_index_increment_tests {
    use super::*;

    /// Two loads into one graph — with duplicates inside a batch and quads
    /// already stored — leave the index equal to a real recount, without a
    /// graph scan per load.
    #[test]
    fn graph_targeted_loads_bump_the_index_exactly() {
        let store = TripleStore::in_memory().unwrap();
        let g = "urn:inc";
        store
            .load_str(
                "<urn:a> <urn:p> 1 . <urn:b> <urn:p> 2 . <urn:a> <urn:p> 1 .",
                RdfFormat::Turtle,
                Some(g),
            )
            .unwrap();
        assert_eq!(store.graph_count_cached(Some(g)), Some(2));
        let scans_before = store.graph_index.scan_count();
        store
            .load_str(
                "<urn:b> <urn:p> 2 . <urn:c> <urn:p> 3 .",
                RdfFormat::Turtle,
                Some(g),
            )
            .unwrap();
        assert_eq!(
            store.graph_count_cached(Some(g)),
            Some(3),
            "one new quad, one duplicate"
        );
        assert_eq!(
            store.graph_index.scan_count(),
            scans_before,
            "no graph scan for a known graph"
        );
        assert_eq!(
            store.count_graph(Some(g)).unwrap(),
            3,
            "the index agrees with a real count"
        );
    }
}

#[cfg(test)]
mod graph_store_put_index_tests {
    use super::*;
    use oxigraph::sparql::QueryResults;

    fn sparql_count(store: &TripleStore, q: &str) -> i64 {
        match store.query(q).unwrap() {
            QueryResults::Solutions(mut s) => match s.next().unwrap().unwrap().get(0) {
                Some(Term::Literal(l)) => l.value().parse().unwrap(),
                other => panic!("expected a count literal, got {other:?}"),
            },
            _ => panic!("expected solutions"),
        }
    }

    /// A Graph Store PUT replaces the graph, so the cached count must be the
    /// size of the new body — not old + new. The clear never touched the
    /// index, and the load then added its (all fresh) quads on top of the
    /// stale count, so every PUT-replace drifted the cached count upwards and
    /// `SELECT (COUNT(*)) WHERE { GRAPH <g> { … } }` answered from it.
    #[test]
    fn graph_store_put_replace_keeps_the_cached_count_exact() {
        let store = TripleStore::in_memory().unwrap();
        let g = "urn:put";
        store
            .graph_store_put(
                Some(g),
                "<urn:a> <urn:p> 1 . <urn:b> <urn:p> 2 . <urn:c> <urn:p> 3 .",
                RdfFormat::Turtle,
            )
            .unwrap();
        assert_eq!(store.graph_count_cached(Some(g)), Some(3));
        assert_eq!(store.writes_in_flight(), 0);

        store
            .graph_store_put(
                Some(g),
                "<urn:x> <urn:p> 1 . <urn:y> <urn:p> 2 .",
                RdfFormat::Turtle,
            )
            .unwrap();
        assert_eq!(
            store.graph_count_cached(Some(g)),
            Some(2),
            "a replace leaves the index at the new body's size"
        );
        assert_eq!(store.count_graph(Some(g)).unwrap(), 2);
        assert_eq!(
            sparql_count(
                &store,
                "SELECT (COUNT(*) AS ?c) WHERE { GRAPH <urn:put> { ?s ?p ?o } }"
            ),
            2,
            "the fast COUNT(*) path answers from the exact index"
        );
        assert_eq!(
            store.writes_in_flight(),
            0,
            "the write bracket was released"
        );

        // A third replace does not compound either.
        store
            .graph_store_put(Some(g), "<urn:z> <urn:p> 1 .", RdfFormat::Turtle)
            .unwrap();
        assert_eq!(store.graph_count_cached(Some(g)), Some(1));
        assert_eq!(store.count_graph(Some(g)).unwrap(), 1);
    }
}

#[cfg(test)]
mod ground_update_delta_tests {
    use super::*;

    const G: &str = "urn:net";

    fn q(store: &TripleStore, n: u32) -> Quad {
        let _ = store;
        Quad::new(
            NamedNode::new_unchecked("urn:s"),
            NamedNode::new_unchecked("urn:p"),
            Literal::from(n),
            NamedNode::new_unchecked(G),
        )
    }

    fn delta(store: &TripleStore, sparql: &str) -> QuadDelta {
        store
            .update_targeted_delta(sparql, &[G.to_string()], false)
            .unwrap()
            .expect("a ground update has an exact delta")
    }

    /// `DELETE DATA {q}; INSERT DATA {q}` with `q` present leaves the store as
    /// it was: the delta must net to nothing, or the count index drifts down
    /// by one and the text index drops a document for a quad that is still
    /// stored.
    #[test]
    fn delete_then_insert_of_a_present_quad_nets_to_nothing() {
        let store = TripleStore::in_memory().unwrap();
        store
            .update(&format!(
                "INSERT DATA {{ GRAPH <{G}> {{ <urn:s> <urn:p> 1 }} }}"
            ))
            .unwrap();
        assert_eq!(store.graph_count_cached(Some(G)), Some(1));

        let (inserted, deleted) = delta(
            &store,
            &format!(
                "DELETE DATA {{ GRAPH <{G}> {{ <urn:s> <urn:p> 1 }} }} ; \
                 INSERT DATA {{ GRAPH <{G}> {{ <urn:s> <urn:p> 1 }} }}"
            ),
        );
        assert!(inserted.is_empty(), "net insert: {inserted:?}");
        assert!(deleted.is_empty(), "net delete: {deleted:?}");
        assert_eq!(store.graph_count_cached(Some(G)), Some(1));
        assert_eq!(store.count_graph(Some(G)).unwrap(), 1);
        assert!(store.store.contains(q(&store, 1).as_ref()).unwrap());
    }

    /// The mirror image: `INSERT DATA {q}; DELETE DATA {q}` with `q` absent
    /// ends with `q` absent — no +1, no ghost document.
    #[test]
    fn insert_then_delete_of_an_absent_quad_nets_to_nothing() {
        let store = TripleStore::in_memory().unwrap();
        store
            .update(&format!(
                "INSERT DATA {{ GRAPH <{G}> {{ <urn:s> <urn:p> 0 }} }}"
            ))
            .unwrap();
        assert_eq!(store.graph_count_cached(Some(G)), Some(1));

        let (inserted, deleted) = delta(
            &store,
            &format!(
                "INSERT DATA {{ GRAPH <{G}> {{ <urn:s> <urn:p> 1 }} }} ; \
                 DELETE DATA {{ GRAPH <{G}> {{ <urn:s> <urn:p> 1 }} }}"
            ),
        );
        assert!(inserted.is_empty(), "net insert: {inserted:?}");
        assert!(deleted.is_empty(), "net delete: {deleted:?}");
        assert_eq!(store.graph_count_cached(Some(G)), Some(1));
        assert_eq!(store.count_graph(Some(G)).unwrap(), 1);
        assert!(!store.store.contains(q(&store, 1).as_ref()).unwrap());
    }

    /// Distinct quads still produce the exact (-1, +1) effect.
    #[test]
    fn delete_one_insert_another_is_still_exact() {
        let store = TripleStore::in_memory().unwrap();
        store
            .update(&format!(
                "INSERT DATA {{ GRAPH <{G}> {{ <urn:s> <urn:p> 1 }} }}"
            ))
            .unwrap();

        let (inserted, deleted) = delta(
            &store,
            &format!(
                "DELETE DATA {{ GRAPH <{G}> {{ <urn:s> <urn:p> 1 }} }} ; \
                 INSERT DATA {{ GRAPH <{G}> {{ <urn:s> <urn:p> 2 }} }}"
            ),
        );
        assert_eq!(deleted, vec![q(&store, 1)]);
        assert_eq!(inserted, vec![q(&store, 2)]);
        assert_eq!(store.graph_count_cached(Some(G)), Some(1));
        assert_eq!(store.count_graph(Some(G)).unwrap(), 1);
    }

    /// A blank-node quad is always fresh, but the same bnode quad written twice
    /// in one operation is one quad.
    #[test]
    fn blank_node_quads_are_fresh_but_not_double_counted_within_an_operation() {
        let store = TripleStore::in_memory().unwrap();
        store
            .update(&format!(
                "INSERT DATA {{ GRAPH <{G}> {{ <urn:s> <urn:p> 1 }} }}"
            ))
            .unwrap();
        let (inserted, deleted) = delta(
            &store,
            &format!("INSERT DATA {{ GRAPH <{G}> {{ _:b <urn:p> 1 . _:b <urn:p> 1 }} }}"),
        );
        assert_eq!(inserted.len(), 1, "{inserted:?}");
        assert!(deleted.is_empty());
        assert_eq!(store.graph_count_cached(Some(G)), Some(2));
        assert_eq!(store.count_graph(Some(G)).unwrap(), 2);
    }
}

#[cfg(test)]
mod scoped_tests {
    use super::TripleStore;
    use oxigraph::io::RdfFormat;
    use oxigraph::sparql::QueryResults;

    fn ask(store: &TripleStore, q: &str) -> bool {
        matches!(store.query(q), Ok(QueryResults::Boolean(true)))
    }

    /// The rules of the reasoners are `INSERT … WHERE` updates whose WHERE
    /// reads the default graph; scoped, that default graph is the union of the
    /// given graphs and nothing else.
    #[test]
    fn scoped_update_reads_only_the_scope() {
        let store = TripleStore::in_memory().unwrap();
        store
            .load_str(
                "<urn:a> <urn:p> <urn:b> .",
                RdfFormat::Turtle,
                Some("urn:g1"),
            )
            .unwrap();
        store
            .load_str(
                "<urn:c> <urn:p> <urn:d> .",
                RdfFormat::Turtle,
                Some("urn:g2"),
            )
            .unwrap();
        store
            .load_str("<urn:e> <urn:p> <urn:f> .", RdfFormat::Turtle, None)
            .unwrap();
        let rule = "INSERT { GRAPH <urn:t> { ?s <urn:q> ?o } } WHERE { ?s <urn:p> ?o }";
        store.update_scoped(rule, &["urn:g1".to_string()]).unwrap();
        assert!(ask(
            &store,
            "ASK { GRAPH <urn:t> { <urn:a> <urn:q> <urn:b> } }"
        ));
        assert!(
            !ask(&store, "ASK { GRAPH <urn:t> { <urn:c> <urn:q> <urn:d> } }"),
            "a graph outside the scope must not be read"
        );
        assert!(
            !ask(&store, "ASK { GRAPH <urn:t> { <urn:e> <urn:q> <urn:f> } }"),
            "the unnamed default graph is outside an explicit scope"
        );
        // Unscoped: the historical behaviour — the default graph only.
        store.update(rule).unwrap();
        assert!(ask(
            &store,
            "ASK { GRAPH <urn:t> { <urn:e> <urn:q> <urn:f> } }"
        ));
        assert!(!ask(
            &store,
            "ASK { GRAPH <urn:t> { <urn:c> <urn:q> <urn:d> } }"
        ));
    }

    #[test]
    fn scoped_query_sees_the_scope_as_its_default_graph() {
        let store = TripleStore::in_memory().unwrap();
        store
            .load_str(
                "<urn:a> <urn:p> <urn:b> .",
                RdfFormat::Turtle,
                Some("urn:g1"),
            )
            .unwrap();
        store
            .load_str(
                "<urn:c> <urn:p> <urn:d> .",
                RdfFormat::Turtle,
                Some("urn:g2"),
            )
            .unwrap();
        let q = "ASK { <urn:c> <urn:p> <urn:d> }";
        assert!(matches!(
            store.query_scoped(q, &["urn:g2".to_string()]),
            Ok(QueryResults::Boolean(true))
        ));
        assert!(matches!(
            store.query_scoped(q, &["urn:g1".to_string()]),
            Ok(QueryResults::Boolean(false))
        ));
    }
}

#[cfg(test)]
mod orphan_bulk_file_tests {
    use super::TripleStore;
    use oxigraph::io::RdfFormat;

    /// A bulk load killed between writing its staging files and ingesting
    /// them leaves `bulk-*.sst` beside the database (the `kill -9` series in
    /// docs/performance.md, "Delta versions at scale", counts them). Opening
    /// the store removes them and nothing else, and the data is untouched.
    #[test]
    fn opening_a_store_removes_the_staging_files_a_killed_load_left() {
        let dir = tempfile::tempdir().unwrap();
        {
            let s = TripleStore::open(dir.path()).unwrap();
            s.load_str(
                "<urn:a> <urn:p> <urn:b> .",
                RdfFormat::Turtle,
                Some("urn:g"),
            )
            .unwrap();
        }
        let orphan = dir.path().join("bulk-123456789.sst");
        std::fs::write(&orphan, b"the sorted run of a load that never committed").unwrap();
        let other = dir.path().join("bulk-notes.txt");
        std::fs::write(&other, b"not a staging file").unwrap();
        let s = TripleStore::open(dir.path()).unwrap();
        assert!(!orphan.exists(), "the staging file is removed");
        assert!(other.exists(), "nothing else is touched");
        assert_eq!(s.count_graph(Some("urn:g")).unwrap(), 1);
    }
}
