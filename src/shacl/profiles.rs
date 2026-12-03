//! Requirement profiles, and the validation units a set of shapes graphs
//! falls into.
//!
//! A **requirement profile** is a small shapes graph that sits on top of a
//! base shapes graph and says, for one purpose (a report, a process, a data
//! delivery), which properties of which classes are required:
//!
//! ```turtle
//! # Base shapes graph <http://example.org/shapes/base>
//! ex-shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;
//!     sh:property [ sh:path ex:name ; sh:datatype xsd:string ; sh:maxCount 1 ] .
//!
//! # Profile graph <http://example.org/shapes/profile/asset-list>
//! <http://example.org/shapes/profile/asset-list> a owl:Ontology ;
//!     owl:imports <http://example.org/shapes/base> .
//! ex-shape:Bridge a sh:NodeShape ;                      # the same shape IRI
//!     sh:property [ sh:path ex:name ; sh:minCount 1 ] . # required here
//! ```
//!
//! The profile restates node shapes of the base by the same IRI and gives
//! them property shapes with a path and a cardinality. It usually names no
//! target: the target lives on the base shape. Validated by itself it selects
//! no focus node, reports nothing and reads as conforming. So a profile is
//! validated **together with its base**, as one shapes graph
//! ([`super::engine::validate_union`]): the restated shape is then one shape
//! with the base's targets, the base's property shapes and the profile's.
//!
//! [`profile_bases`] is the one place that decides whether a graph is a
//! profile, and of what. It goes by what the graph says and holds, never by
//! its name. [`units`] groups a set of shapes graphs into what is validated
//! as one, and [`validate_units`] runs them and merges the reports.

use std::collections::{HashMap, HashSet};

use oxigraph::model::{
    BlankNode, GraphName, GraphNameRef, NamedNode, NamedNodeRef, NamedOrBlankNode,
    NamedOrBlankNodeRef, Term, TermRef,
};

use super::report::{
    RunMetrics, UnitOutcome, UnitRole, ValidationReport, ValidationResult, ValidationUnit,
};
use crate::store::TripleStore;

const SH: &str = "http://www.w3.org/ns/shacl#";
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const RDFS_CLASS: &str = "http://www.w3.org/2000/01/rdf-schema#Class";
const RDFS_LABEL: &str = "http://www.w3.org/2000/01/rdf-schema#label";
const OWL_CLASS: &str = "http://www.w3.org/2002/07/owl#Class";
const OWL_ONTOLOGY: &str = "http://www.w3.org/2002/07/owl#Ontology";
const OWL_IMPORTS: &str = "http://www.w3.org/2002/07/owl#imports";
const OWL_VERSION_IRI: &str = "http://www.w3.org/2002/07/owl#versionIRI";
/// The W3C Profiles Vocabulary.
const PROF_PROFILE: &str = "http://www.w3.org/ns/dx/prof/Profile";
const PROF_IS_PROFILE_OF: &str = "http://www.w3.org/ns/dx/prof/isProfileOf";
const DCT_TITLE: &str = "http://purl.org/dc/terms/title";

/// The predicates that give a shape a target.
const TARGET_PREDICATES: [&str; 5] = [
    "targetClass",
    "targetNode",
    "targetSubjectsOf",
    "targetObjectsOf",
    "target",
];

/// The SHACL predicates a profile's node shape may carry beside
/// `sh:property`, when it is recognised by its content alone: none is a
/// constraint or a target.
const OVERLAY_NODE_PREDICATES: [&str; 8] = [
    "property",
    "name",
    "description",
    "order",
    "group",
    "message",
    "severity",
    "deactivated",
];

/// The SHACL predicates a profile's property shape may carry, when it is
/// recognised by its content alone: a path, a cardinality, and what says how
/// a result reads. No datatype, no value rule.
const OVERLAY_PROPERTY_PREDICATES: [&str; 10] = [
    "path",
    "minCount",
    "maxCount",
    "message",
    "severity",
    "name",
    "description",
    "order",
    "group",
    "deactivated",
];

/// Graphs one unit reads as one, at most: a chain of imports longer than
/// this is cut, and the unit runs with what it reached.
const MAX_UNIT_GRAPHS: usize = 64;

/// Where the bases of a profile are looked for, and what may be read there.
pub struct Scope<'a> {
    /// The shapes graphs at hand, every one readable by whoever runs: a
    /// dataset's shapes graphs and the graphs of the model version it
    /// conforms to, a model version's sub-graphs, the graphs a pipeline
    /// composes. A base a profile names by its ontology IRI, and a base it
    /// only restates, are found among these.
    pub graphs: &'a [String],
    /// Whether a graph outside `graphs` that a profile names as its base may
    /// be read by whoever runs. `None` leaves such a graph alone: the profile
    /// is then no profile of it.
    pub may_read: Option<&'a dyn Fn(&str) -> bool>,
}

/// What a shapes graph is a profile of.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Bases {
    /// The graphs of its base, in the order found. Empty: no profile.
    pub graphs: Vec<String>,
    /// It names a base that holds shapes and may not be read. It must not be
    /// validated without it.
    pub withheld: bool,
}

impl Bases {
    /// Whether the graph is a profile at all.
    pub fn is_profile(&self) -> bool {
        self.withheld || !self.graphs.is_empty()
    }
}

/// The base of `graph`, when it is a requirement profile.
///
/// A shapes graph is a profile of base `B` when:
///
/// 1. it says so in the W3C Profiles Vocabulary: `?p prof:isProfileOf <B>`,
///    where `?p` is the graph itself, a `prof:Profile` or an `owl:Ontology`
///    it declares;
/// 2. it declares `owl:imports <B>` and `B` holds shapes. Reading a shapes
///    graph with what it imports is what SHACL §3.1 asks of a processor;
/// 3. it says neither, but every node shape in it is also a node shape, by
///    the same IRI, of another shapes graph in `scope`, that graph gives at
///    least one of them a target, and the graph itself adds only property
///    shapes with a path and a cardinality: no target, no value rule.
///
/// `<B>` in 1 and 2 is a graph by that name, or a graph in `scope` whose
/// ontology has that IRI (`<B> a owl:Ontology`, or `owl:versionIRI <B>`). A
/// name that resolves to no shapes graph is ignored: an import of a
/// vocabulary is not a base. A named graph outside `scope` is used only when
/// `scope.may_read` allows it, and sets [`Bases::withheld`] when it does not.
///
/// What it deliberately does not read as base and profile:
///
/// * two versions of one base loaded side by side: each names its targets,
///   so neither is recognised by rule 3;
/// * two profiles of one base: neither gives the shapes a target, so neither
///   is the other's base;
/// * a graph of shapes that are only reached through `sh:node` from another
///   graph: that graph refers to them, it does not state them as node shapes.
pub fn profile_bases(store: &TripleStore, graph: &str, scope: &Scope<'_>) -> Bases {
    let mut bases = Bases::default();
    let Ok(graph_node) = NamedNode::new(graph) else {
        return bases;
    };
    let g = GraphNameRef::NamedNode(graph_node.as_ref());

    // Rules 1 and 2: what the graph says of itself.
    for named in named_bases(store, &graph_node) {
        match resolve_named(store, &named, graph, scope) {
            Named::Graphs(found) => {
                for b in found {
                    if !bases.graphs.contains(&b) {
                        bases.graphs.push(b);
                    }
                }
            }
            Named::Withheld => bases.withheld = true,
            Named::Nothing => {}
        }
    }
    if bases.is_profile() {
        return bases;
    }

    // Rule 3: what it holds.
    let Some(restated) = overlay_shapes(store, g) else {
        return bases;
    };
    for candidate in scope.graphs {
        if candidate == graph || bases.graphs.contains(candidate) {
            continue;
        }
        let Ok(c) = NamedNodeRef::new(candidate) else {
            continue;
        };
        let c = GraphNameRef::NamedNode(c);
        let states_all = restated.iter().all(|s| is_node_shape_in(store, s, c));
        let targets_one = restated.iter().any(|s| has_target_in(store, s, c));
        if states_all && targets_one {
            bases.graphs.push(candidate.clone());
        }
    }
    bases
}

/// Whether `graph` could be a profile at all: it names something as its
/// base, or holds nothing but an overlay. A few index probes, for a caller
/// that would otherwise gather a [`Scope`] for every shapes graph.
pub fn may_be_profile(store: &TripleStore, graph: &str) -> bool {
    let Ok(graph_node) = NamedNode::new(graph) else {
        return false;
    };
    let g = GraphNameRef::NamedNode(graph_node.as_ref());
    any_with_predicate(store, OWL_IMPORTS, g)
        || any_with_predicate(store, PROF_IS_PROFILE_OF, g)
        || overlay_shapes(store, g).is_some()
}

/// The IRIs `graph` names as its base: the objects of `prof:isProfileOf` on
/// the graph itself or on a profile or ontology it declares, and of
/// `owl:imports`.
fn named_bases(store: &TripleStore, graph: &NamedNode) -> Vec<String> {
    let g = GraphNameRef::NamedNode(graph.as_ref());
    let mut out: Vec<String> = Vec::new();
    let mut push = |iri: &str| {
        if !out.iter().any(|o| o == iri) {
            out.push(iri.to_string());
        }
    };
    for (subject, object) in pairs(store, PROF_IS_PROFILE_OF, g) {
        let Term::NamedNode(base) = object else {
            continue;
        };
        let about_this_graph = match &subject {
            NamedOrBlankNode::NamedNode(s) if s == graph => true,
            s => {
                has(store, s.as_ref(), RDF_TYPE, Some(PROF_PROFILE), g)
                    || has(store, s.as_ref(), RDF_TYPE, Some(OWL_ONTOLOGY), g)
            }
        };
        if about_this_graph {
            push(base.as_str());
        }
    }
    for (_, object) in pairs(store, OWL_IMPORTS, g) {
        if let Term::NamedNode(base) = object {
            push(base.as_str());
        }
    }
    out
}

/// What a named base resolves to.
enum Named {
    Graphs(Vec<String>),
    Withheld,
    Nothing,
}

/// The shapes graphs `named` stands for, as `graph` names it (see
/// [`profile_bases`]).
fn resolve_named(store: &TripleStore, named: &str, graph: &str, scope: &Scope<'_>) -> Named {
    if named == graph {
        return Named::Nothing;
    }
    // A graph at hand, by its name.
    if scope.graphs.iter().any(|s| s == named) {
        return if holds_shapes(store, named) {
            Named::Graphs(vec![named.to_string()])
        } else {
            Named::Nothing
        };
    }
    // A graph at hand whose ontology has that IRI.
    let declaring = graphs_declaring_ontology(store, named);
    if !declaring.is_empty() {
        let by_ontology: Vec<String> = scope
            .graphs
            .iter()
            .filter(|s| s.as_str() != graph)
            .filter(|s| declaring.contains(s.as_str()) && holds_shapes(store, s))
            .cloned()
            .collect();
        if !by_ontology.is_empty() {
            return Named::Graphs(by_ontology);
        }
    }
    // A graph of the store by that name, outside what is at hand.
    let Some(may_read) = scope.may_read else {
        return Named::Nothing;
    };
    if !holds_shapes(store, named) {
        return Named::Nothing;
    }
    if may_read(named) {
        Named::Graphs(vec![named.to_string()])
    } else {
        Named::Withheld
    }
}

/// The named graphs that declare the ontology `iri`: `<iri> a owl:Ontology`,
/// or `?o owl:versionIRI <iri>`. Two index probes, however many graphs are at
/// hand: a write gate looks among every graph of a dataset, at every write.
fn graphs_declaring_ontology(store: &TripleStore, iri: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    let Ok(ontology) = NamedNodeRef::new(iri) else {
        return out;
    };
    let declared = store.store().quads_for_pattern(
        Some(ontology.into()),
        Some(NamedNodeRef::new_unchecked(RDF_TYPE)),
        Some(NamedNodeRef::new_unchecked(OWL_ONTOLOGY).into()),
        None,
    );
    let versioned = store.store().quads_for_pattern(
        None,
        Some(NamedNodeRef::new_unchecked(OWL_VERSION_IRI)),
        Some(ontology.into()),
        None,
    );
    for quad in declared.chain(versioned).flatten() {
        if let GraphName::NamedNode(g) = quad.graph_name {
            out.insert(g.into_string());
        }
    }
    out
}

/// Whether `graph` holds SHACL shapes: a node shape, a property shape link or
/// a target.
pub fn holds_shapes(store: &TripleStore, graph: &str) -> bool {
    let Ok(g) = NamedNodeRef::new(graph) else {
        return false;
    };
    let g = GraphNameRef::NamedNode(g);
    any_with_object(store, RDF_TYPE, &format!("{SH}NodeShape"), g)
        || any_with_predicate(store, &format!("{SH}property"), g)
        || any_with_object(store, RDF_TYPE, &format!("{SH}PropertyShape"), g)
        || TARGET_PREDICATES
            .iter()
            .any(|p| any_with_predicate(store, &format!("{SH}{p}"), g))
}

/// The node shapes of `g`, when the graph reads as nothing but an overlay:
/// named node shapes without a target, each with only property shapes that
/// carry a path and a cardinality. `None` for anything else.
fn overlay_shapes(store: &TripleStore, g: GraphNameRef<'_>) -> Option<Vec<NamedNode>> {
    // No target anywhere in the graph.
    if TARGET_PREDICATES
        .iter()
        .any(|p| any_with_predicate(store, &format!("{SH}{p}"), g))
    {
        return None;
    }
    let mut shapes: Vec<NamedNode> = Vec::new();
    let mut note = |subject: NamedOrBlankNode| -> bool {
        match subject {
            NamedOrBlankNode::NamedNode(n) => {
                if !shapes.contains(&n) {
                    shapes.push(n);
                }
                true
            }
            // An anonymous node shape is nobody's restatement.
            NamedOrBlankNode::BlankNode(_) => false,
        }
    };
    for (subject, _) in pairs(store, &format!("{SH}property"), g) {
        if !note(subject) {
            return None;
        }
    }
    // By the object, so a graph of typed instances is not read through to
    // find that none of them is a node shape.
    let node_shape = NamedNode::new_unchecked(format!("{SH}NodeShape"));
    for quad in store.store().quads_for_pattern(
        None,
        Some(NamedNodeRef::new_unchecked(RDF_TYPE)),
        Some(TermRef::NamedNode(node_shape.as_ref())),
        Some(g),
    ) {
        let Ok(quad) = quad else { continue };
        if !note(quad.subject) {
            return None;
        }
    }
    if shapes.is_empty() {
        return None;
    }
    for shape in &shapes {
        let s = NamedOrBlankNodeRef::NamedNode(shape.as_ref());
        // An implicit class target is a target.
        if has(store, s, RDF_TYPE, Some(RDFS_CLASS), g)
            || has(store, s, RDF_TYPE, Some(OWL_CLASS), g)
        {
            return None;
        }
        if !only_shacl_predicates(store, s, g, &OVERLAY_NODE_PREDICATES) {
            return None;
        }
        let mut property_shapes = 0;
        for object in objects(store, s, &format!("{SH}property"), g) {
            let ps: NamedOrBlankNode = match object {
                Term::NamedNode(n) => n.into(),
                Term::BlankNode(b) => b.into(),
                _ => return None,
            };
            let ps = ps.as_ref();
            let cardinality = has(store, ps, &format!("{SH}minCount"), None, g)
                || has(store, ps, &format!("{SH}maxCount"), None, g);
            if !cardinality
                || !has(store, ps, &format!("{SH}path"), None, g)
                || !only_shacl_predicates(store, ps, g, &OVERLAY_PROPERTY_PREDICATES)
            {
                return None;
            }
            property_shapes += 1;
        }
        if property_shapes == 0 {
            return None;
        }
    }
    Some(shapes)
}

/// Whether every SHACL predicate on `subject` in `g` is one of `allowed`
/// (local names). Predicates of other vocabularies (labels, comments) are
/// not looked at; `rdf:type` may only say the SHACL kind of shape.
fn only_shacl_predicates(
    store: &TripleStore,
    subject: NamedOrBlankNodeRef<'_>,
    g: GraphNameRef<'_>,
    allowed: &[&str],
) -> bool {
    store
        .store()
        .quads_for_pattern(Some(subject), None, None, Some(g))
        .all(|q| {
            let Ok(q) = q else {
                return false;
            };
            match q.predicate.as_str().strip_prefix(SH) {
                Some(local) => allowed.contains(&local),
                None => true,
            }
        })
}

/// Whether `g` states `shape` as a node shape: types it one, gives it a
/// property shape or a target. Being referred to (`sh:node`) is not enough.
fn is_node_shape_in(store: &TripleStore, shape: &NamedNode, g: GraphNameRef<'_>) -> bool {
    let s = NamedOrBlankNodeRef::NamedNode(shape.as_ref());
    has(store, s, RDF_TYPE, Some(&format!("{SH}NodeShape")), g)
        || has(store, s, &format!("{SH}property"), None, g)
        || has_target_in(store, shape, g)
}

/// Whether `g` gives `shape` a target: a target declaration, or an implicit
/// class target.
fn has_target_in(store: &TripleStore, shape: &NamedNode, g: GraphNameRef<'_>) -> bool {
    let s = NamedOrBlankNodeRef::NamedNode(shape.as_ref());
    TARGET_PREDICATES
        .iter()
        .any(|p| has(store, s, &format!("{SH}{p}"), None, g))
        || has(store, s, RDF_TYPE, Some(RDFS_CLASS), g)
        || has(store, s, RDF_TYPE, Some(OWL_CLASS), g)
}

// ── Quad probes ──────────────────────────────────────────────────────────────

/// Whether `g` holds `subject predicate object` (any object when `None`).
fn has(
    store: &TripleStore,
    subject: NamedOrBlankNodeRef<'_>,
    predicate: &str,
    object: Option<&str>,
    g: GraphNameRef<'_>,
) -> bool {
    let p = NamedNodeRef::new_unchecked(predicate);
    let o = object.map(NamedNodeRef::new_unchecked);
    store
        .store()
        .quads_for_pattern(Some(subject), Some(p), o.map(TermRef::NamedNode), Some(g))
        .next()
        .is_some_and(|q| q.is_ok())
}

fn any_with_predicate(store: &TripleStore, predicate: &str, g: GraphNameRef<'_>) -> bool {
    let p = NamedNodeRef::new_unchecked(predicate);
    store
        .store()
        .quads_for_pattern(None, Some(p), None, Some(g))
        .next()
        .is_some_and(|q| q.is_ok())
}

fn any_with_object(
    store: &TripleStore,
    predicate: &str,
    object: &str,
    g: GraphNameRef<'_>,
) -> bool {
    let p = NamedNodeRef::new_unchecked(predicate);
    let Ok(o) = NamedNodeRef::new(object) else {
        return false;
    };
    store
        .store()
        .quads_for_pattern(None, Some(p), Some(o.into()), Some(g))
        .next()
        .is_some_and(|q| q.is_ok())
}

/// Every `(subject, object)` of `predicate` in `g`.
fn pairs(
    store: &TripleStore,
    predicate: &str,
    g: GraphNameRef<'_>,
) -> Vec<(NamedOrBlankNode, Term)> {
    let p = NamedNodeRef::new_unchecked(predicate);
    store
        .store()
        .quads_for_pattern(None, Some(p), None, Some(g))
        .filter_map(|q| q.ok().map(|q| (q.subject, q.object)))
        .collect()
}

fn objects(
    store: &TripleStore,
    subject: NamedOrBlankNodeRef<'_>,
    predicate: &str,
    g: GraphNameRef<'_>,
) -> Vec<Term> {
    let p = NamedNodeRef::new_unchecked(predicate);
    store
        .store()
        .quads_for_pattern(Some(subject), Some(p), None, Some(g))
        .filter_map(|q| q.ok().map(|q| q.object))
        .collect()
}

// ── Validation units ─────────────────────────────────────────────────────────

/// What is validated as one: a shapes graph by itself, or a profile with
/// its base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    /// The shapes graph the unit is for.
    pub graph: String,
    /// What the run reads as one shapes graph: `graph`, then every graph of
    /// its base, followed through the bases of a base. Only `graph` when the
    /// unit is withheld.
    pub graphs: Vec<String>,
    pub role: UnitRole,
    /// A base of the profile may not be read: the unit is not run, in whole
    /// or in part.
    pub withheld: bool,
}

/// The validation units of `shapes_graphs`, in their order.
///
/// A shapes graph that is no profile is one unit, as it always was. A profile
/// is one unit of the profile plus its base, followed through the bases of
/// its base ([`profile_bases`]); a graph joins a unit once, so graphs that
/// import each other end the walk. A base is a unit of its own only when it
/// is one of `shapes_graphs` itself. Two graphs that resolve to the same set
/// (they import each other) are one unit.
pub fn units(store: &TripleStore, shapes_graphs: &[String], scope: &Scope<'_>) -> Vec<Unit> {
    let mut out: Vec<Unit> = Vec::new();
    let mut seen: Vec<Vec<String>> = Vec::new();
    for graph in shapes_graphs {
        if out.iter().any(|u| &u.graph == graph) {
            continue;
        }
        let mut members = vec![graph.clone()];
        let mut withheld = false;
        let mut next = 0;
        while next < members.len() && members.len() < MAX_UNIT_GRAPHS {
            let bases = profile_bases(store, &members[next], scope);
            withheld |= bases.withheld;
            for b in bases.graphs {
                if !members.contains(&b) && members.len() < MAX_UNIT_GRAPHS {
                    members.push(b);
                }
            }
            next += 1;
        }
        let role = if withheld || members.len() > 1 {
            UnitRole::Profile
        } else {
            UnitRole::Base
        };
        if withheld {
            members.truncate(1);
        } else {
            let mut key = members.clone();
            key.sort();
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
        }
        out.push(Unit {
            graph: graph.clone(),
            graphs: members,
            role,
            withheld,
        });
    }
    out
}

/// The units of `shapes_graphs` among themselves: a profile is validated
/// with its base when the base is one of them, and by itself otherwise.
/// For a run whose shapes graphs someone composed (a pipeline): it reads no
/// graph that was not named.
pub fn units_among(store: &TripleStore, shapes_graphs: &[String]) -> Vec<Unit> {
    units(
        store,
        shapes_graphs,
        &Scope {
            graphs: shapes_graphs,
            may_read: None,
        },
    )
}

/// Every shapes graph `units` read, each once, in unit order: the graphs a
/// report of them is shaped by.
pub fn graphs_read(units: &[Unit]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for g in units.iter().flat_map(|u| u.graphs.iter()) {
        if !out.contains(g) {
            out.push(g.clone());
        }
    }
    out
}

/// A profile's title: the `dct:title` or `rdfs:label` of the graph, or of the
/// ontology or profile it declares. An English or untagged one first.
pub fn title(store: &TripleStore, graph: &str) -> Option<String> {
    let graph_node = NamedNode::new(graph).ok()?;
    let g = GraphNameRef::NamedNode(graph_node.as_ref());
    let mut subjects: Vec<NamedOrBlankNode> = vec![graph_node.clone().into()];
    for class in [OWL_ONTOLOGY, PROF_PROFILE] {
        let c = NamedNodeRef::new_unchecked(class);
        let ty = NamedNodeRef::new_unchecked(RDF_TYPE);
        for q in store
            .store()
            .quads_for_pattern(None, Some(ty), Some(c.into()), Some(g))
            .flatten()
        {
            if !subjects.contains(&q.subject) {
                subjects.push(q.subject);
            }
        }
    }
    let mut best: Option<(u8, String)> = None;
    for subject in &subjects {
        for predicate in [DCT_TITLE, RDFS_LABEL] {
            for object in objects(store, subject.as_ref(), predicate, g) {
                let Term::Literal(l) = object else {
                    continue;
                };
                let rank = match l.language() {
                    None => 1,
                    Some(lang) if lang == "en" || lang.starts_with("en-") => 0,
                    Some(_) => 2,
                };
                if best.as_ref().is_none_or(|(r, _)| rank < *r) {
                    best = Some((rank, l.value().to_string()));
                }
            }
        }
        if best.is_some() {
            break;
        }
    }
    best.map(|(_, t)| t)
}

/// Validate `data_graphs` against every unit and merge the reports into one.
///
/// Each unit is one engine run over the union of its graphs
/// ([`super::engine::validate_union`]), over `focus` only when given. The
/// merged report is what merging per-graph reports always gave (results in
/// unit order, `conforms` when there is none) plus:
///
/// * every result names the shapes graph that states its constraint
///   ([`ValidationResult::shapes_graph`]): the profile, or its base;
/// * a profile's unit leaves out the results another unit of the same run
///   already reports: its base, validated as a unit of its own. A constraint
///   of the base is reported once, not once per profile;
/// * [`ValidationReport::units`] says per unit what was read as one, how
///   many focus nodes its own shapes selected and how it came out. A unit
///   that selected none is `nothing_checked`, not `conforms`.
///
/// A withheld unit is not run and reports nothing but that it was withheld.
pub fn validate_units(
    store: &TripleStore,
    units: &[Unit],
    data_graphs: &[String],
    focus: Option<&HashSet<Term>>,
) -> Result<ValidationReport, String> {
    validate_units_after(store, units, data_graphs, focus, &mut |_| Ok(()))
}

/// [`validate_units`], calling `before` ahead of each unit's run: for a
/// caller that materialises a shapes graph's rules before validating it.
pub fn validate_units_after(
    store: &TripleStore,
    units: &[Unit],
    data_graphs: &[String],
    focus: Option<&HashSet<Term>>,
    before: &mut dyn FnMut(&Unit) -> Result<(), String>,
) -> Result<ValidationReport, String> {
    // Every unit in full first: what a profile's unit leaves out depends on
    // what the units below it found.
    let mut runs: Vec<Option<ValidationReport>> = Vec::with_capacity(units.len());
    for unit in units {
        if unit.withheld {
            runs.push(None);
            continue;
        }
        before(unit)?;
        runs.push(Some(super::engine::validate_union(
            store,
            &unit.graphs,
            data_graphs,
            focus,
        )?));
    }

    // The results of unit `v` are left out of unit `u` when `v` reads a
    // proper part of what `u` reads: `u` is a profile of it.
    let part_of = |v: &Unit, u: &Unit| {
        v.graphs.len() < u.graphs.len() && v.graphs.iter().all(|g| u.graphs.contains(g))
    };
    let mut reported: Vec<Option<HashMap<(u64, u64), usize>>> = vec![None; units.len()];
    for (i, v) in units.iter().enumerate() {
        let needed = units
            .iter()
            .enumerate()
            .any(|(j, u)| i != j && !u.withheld && !v.withheld && part_of(v, u));
        if let (true, Some(report)) = (needed, runs[i].as_ref()) {
            let mut keys: HashMap<(u64, u64), usize> = HashMap::new();
            for r in &report.results {
                *keys.entry(result_key(r)).or_default() += 1;
            }
            reported[i] = Some(keys);
        }
    }

    let mut results: Vec<ValidationResult> = Vec::new();
    let mut metrics: Option<Box<RunMetrics>> = None;
    let mut summaries: Vec<ValidationUnit> = Vec::with_capacity(units.len());
    for (i, unit) in units.iter().enumerate() {
        let Some(mut report) = runs[i].take() else {
            summaries.push(ValidationUnit {
                shapes_graph: unit.graph.clone(),
                shapes_graphs: unit.graphs.clone(),
                role: unit.role,
                title: title(store, &unit.graph),
                focus_nodes: 0,
                results_count: 0,
                conforms: false,
                outcome: UnitOutcome::Withheld,
                note: Some(
                    "not validated: this profile extends a shapes graph you may not read"
                        .to_string(),
                ),
            });
            continue;
        };

        // Less what the units it extends report themselves.
        for (j, other) in units.iter().enumerate() {
            if i == j || !part_of(other, unit) {
                continue;
            }
            if let Some(keys) = reported[j].as_ref() {
                let mut left = keys.clone();
                report
                    .results
                    .retain(|r| match left.get_mut(&result_key(r)) {
                        Some(n) if *n > 0 => {
                            *n -= 1;
                            false
                        }
                        _ => true,
                    });
            }
        }

        // The graph that states each result's constraint.
        let mut stated: HashMap<(String, String), Option<String>> = HashMap::new();
        for r in &mut report.results {
            let key = (
                r.source_shape.clone(),
                r.source_constraint_component.clone(),
            );
            let graph = stated
                .entry(key)
                .or_insert_with(|| stating_graph(store, &unit.graphs, r));
            r.shapes_graph = graph.clone().or_else(|| Some(unit.graph.clone()));
        }

        // The focus nodes of the shapes the unit's own graph states.
        let shape_focus = report
            .metrics
            .as_mut()
            .map(|m| std::mem::take(&mut m.shape_focus))
            .unwrap_or_default();
        let focus_nodes: u64 = if unit.graphs.len() == 1 {
            shape_focus.iter().map(|(_, n)| n).sum()
        } else {
            let own = subjects_of(store, &unit.graph);
            shape_focus
                .iter()
                .filter(|(_, n)| *n > 0)
                .filter(|(shape, _)| states_shape(store, &own, &unit.graphs, shape))
                .map(|(_, n)| n)
                .sum()
        };

        let results_count = report.results.len();
        let outcome = if results_count > 0 {
            UnitOutcome::DoesNotConform
        } else if focus_nodes == 0 {
            UnitOutcome::NothingChecked
        } else {
            UnitOutcome::Conforms
        };
        summaries.push(ValidationUnit {
            shapes_graph: unit.graph.clone(),
            shapes_graphs: unit.graphs.clone(),
            role: unit.role,
            title: match unit.role {
                UnitRole::Profile => title(store, &unit.graph),
                UnitRole::Base => None,
            },
            focus_nodes,
            results_count,
            conforms: results_count == 0,
            outcome,
            note: (outcome == UnitOutcome::NothingChecked).then(|| {
                match unit.role {
                    UnitRole::Base => "no target matched: nothing was checked",
                    UnitRole::Profile => {
                        "no target matched: the shapes this profile restates select no node, \
                         so nothing was checked"
                    }
                }
                .to_string()
            }),
        });
        results.extend(report.results);
        metrics = match (metrics.take(), report.metrics) {
            (Some(a), Some(b)) => Some(Box::new(a.merge(*b))),
            (a, b) => a.or(b),
        };
    }

    let results_count = results.len();
    Ok(ValidationReport {
        conforms: results.is_empty(),
        results,
        results_count,
        metrics,
        units: summaries,
    })
}

/// A result's identity across two runs that loaded the same shapes: two
/// 64-bit hashes of everything it says.
fn result_key(r: &ValidationResult) -> (u64, u64) {
    use std::hash::{Hash, Hasher};
    let hash = |seed: u8| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        seed.hash(&mut h);
        r.focus_node.hash(&mut h);
        r.path.hash(&mut h);
        r.value.hash(&mut h);
        r.source_shape.hash(&mut h);
        r.source_constraint.hash(&mut h);
        r.source_constraint_component.hash(&mut h);
        r.message.hash(&mut h);
        (r.severity.iri()).hash(&mut h);
        h.finish()
    };
    (hash(0), hash(1))
}

/// A report's source shape as a node of the store: an IRI, or a blank node
/// by its `_:label`.
fn shape_node(shape: &str) -> Option<NamedOrBlankNode> {
    match shape.strip_prefix("_:") {
        Some(label) => Some(BlankNode::new_unchecked(label).into()),
        None => NamedNode::new(shape).ok().map(Into::into),
    }
}

/// Every node `graph` states something about.
fn subjects_of(store: &TripleStore, graph: &str) -> HashSet<NamedOrBlankNode> {
    let Ok(g) = NamedNodeRef::new(graph) else {
        return HashSet::new();
    };
    store
        .store()
        .quads_for_pattern(None, None, None, Some(g.into()))
        .filter_map(|q| q.ok().map(|q| q.subject))
        .collect()
}

/// Whether a graph whose subjects are `own` states `shape`, a shape of the
/// unit that reads `graphs` as one: says something about the shape itself, or
/// about one of its property shapes (a named one it repeats).
fn states_shape(
    store: &TripleStore,
    own: &HashSet<NamedOrBlankNode>,
    graphs: &[String],
    shape: &str,
) -> bool {
    let Some(node) = shape_node(shape) else {
        return false;
    };
    if own.contains(&node) {
        return true;
    }
    let property = format!("{SH}property");
    graphs.iter().any(|g| {
        NamedNodeRef::new(g.as_str()).is_ok_and(|g| {
            objects(store, node.as_ref(), &property, g.into())
                .into_iter()
                .any(|ps| match ps {
                    Term::NamedNode(n) => own.contains(&n.into()),
                    Term::BlankNode(b) => own.contains(&b.into()),
                    _ => false,
                })
        })
    })
}

/// The graph of `graphs` (a unit's: the profile first, then its base) that
/// states the constraint `r` reports.
///
/// Its source shape is a node of one graph in the common case: a profile's
/// property shapes are its own blank nodes. A shape both state (a named
/// property shape the profile repeats) is told apart by the constraint's
/// parameter: the graph that gives it. When both give it, the base states the
/// constraint unless the profile gives a value the base does not; a
/// cardinality goes to whoever gives the value in force (the highest
/// `sh:minCount`, the lowest `sh:maxCount`), the base first.
fn stating_graph(store: &TripleStore, graphs: &[String], r: &ValidationResult) -> Option<String> {
    if let [only] = graphs {
        return Some(only.clone());
    }
    let subject = match &r.terms.source_shape {
        Some(Term::NamedNode(n)) => NamedOrBlankNode::from(n.clone()),
        Some(Term::BlankNode(b)) => NamedOrBlankNode::from(b.clone()),
        _ => shape_node(&r.source_shape)?,
    };
    let s = subject.as_ref();
    fn graph_ref(g: &str) -> Option<GraphNameRef<'_>> {
        NamedNodeRef::new(g).ok().map(GraphNameRef::NamedNode)
    }
    let about: Vec<&String> = graphs
        .iter()
        .filter(|g| {
            graph_ref(g).is_some_and(|gr| {
                store
                    .store()
                    .quads_for_pattern(Some(s), None, None, Some(gr))
                    .next()
                    .is_some_and(|q| q.is_ok())
            })
        })
        .collect();
    match about.as_slice() {
        [] => return None,
        [one] => return Some((*one).clone()),
        _ => {}
    }
    // Several graphs describe the shape: who gives the constraint's parameter?
    let Some(parameter) = parameter_predicate(&r.source_constraint_component) else {
        return about.first().map(|g| (*g).clone());
    };
    let values = |g: &String| -> Vec<Term> {
        graph_ref(g)
            .map(|gr| objects(store, s, &parameter, gr))
            .unwrap_or_default()
    };
    let giving: Vec<(&String, Vec<Term>)> = about
        .iter()
        .map(|g| (*g, values(g)))
        .filter(|(_, v)| !v.is_empty())
        .collect();
    match giving.as_slice() {
        [] => return about.first().map(|g| (*g).clone()),
        [(one, _)] => return Some((*one).clone()),
        _ => {}
    }
    let (head, bases): (Vec<_>, Vec<_>) = giving.iter().partition(|(g, _)| *g == &graphs[0]);
    // A cardinality: the value in force, the base first.
    let count = |t: &Term| match t {
        Term::Literal(l) => l.value().parse::<u64>().ok(),
        _ => None,
    };
    let in_force = match parameter.strip_prefix(SH) {
        Some("minCount") => giving
            .iter()
            .flat_map(|(_, v)| v.iter().filter_map(count))
            .max(),
        Some("maxCount") => giving
            .iter()
            .flat_map(|(_, v)| v.iter().filter_map(count))
            .min(),
        _ => None,
    };
    if let Some(n) = in_force {
        return bases
            .iter()
            .chain(head.iter())
            .find(|(_, v)| v.iter().filter_map(count).any(|c| c == n))
            .map(|(g, _)| (*g).clone());
    }
    // Anything else: the profile, when it gives a value the base does not.
    let base_values: Vec<&Term> = bases.iter().flat_map(|(_, v)| v.iter()).collect();
    let profile_adds = head
        .iter()
        .any(|(_, v)| v.iter().any(|t| !base_values.contains(&t)));
    if profile_adds {
        head.first().map(|(g, _)| (*g).clone())
    } else {
        bases.first().map(|(g, _)| (*g).clone())
    }
}

/// The parameter predicate of a core constraint component: for
/// `sh:MinCountConstraintComponent`, `sh:minCount`. `None` for a component
/// that is not SHACL's own.
fn parameter_predicate(component: &str) -> Option<String> {
    let name = component
        .strip_prefix(SH)?
        .strip_suffix("ConstraintComponent")?;
    let local = match name {
        "SPARQL" => "sparql".to_string(),
        "JS" => "js".to_string(),
        other => {
            let mut chars = other.chars();
            let first = chars.next()?;
            first.to_lowercase().chain(chars).collect()
        }
    };
    Some(format!("{SH}{local}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxigraph::io::RdfFormat;

    const BASE: &str = "http://example.org/shapes/base";
    const PROFILE: &str = "http://example.org/shapes/profile/asset-list";
    const OTHER_PROFILE: &str = "http://example.org/shapes/profile/inspection";
    const DATA: &str = "http://example.org/data";

    const PREFIXES: &str = "@prefix sh: <http://www.w3.org/ns/shacl#> .\n\
        @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\
        @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
        @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
        @prefix dct: <http://purl.org/dc/terms/> .\n\
        @prefix prof: <http://www.w3.org/ns/dx/prof/> .\n\
        @prefix ex: <http://example.org/> .\n\
        @prefix ex-shape: <http://example.org/shape/> .\n";

    const BASE_TTL: &str = "ex-shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;\n\
          sh:property [ sh:path ex:name ; sh:datatype xsd:string ; sh:maxCount 1 ] ,\n\
                      [ sh:path ex:status ; sh:in ( \"open\" \"closed\" ) ] ,\n\
                      [ sh:path ex:owner ; sh:datatype xsd:string ] .\n";

    /// The overlay form: the base's shape by the same IRI, no target, two
    /// cardinalities.
    const OVERLAY_TTL: &str = "ex-shape:Bridge a sh:NodeShape ; sh:name \"Bridge\"@en ;\n\
          sh:property [ sh:path ex:name ; sh:minCount 1 ] ,\n\
                      [ sh:path ex:owner ; sh:minCount 0 ] .\n";

    const DATA_TTL: &str = "ex:b1 a ex:Bridge ; ex:name \"Old bridge\" ; ex:status \"open\" .\n\
        ex:b2 a ex:Bridge ; ex:status \"open\" .\n\
        ex:b3 a ex:Bridge ; ex:name \"New bridge\" ; ex:status \"gone\" .\n";

    fn store(graphs: &[(&str, &str)]) -> TripleStore {
        let s = TripleStore::in_memory().unwrap();
        for (graph, ttl) in graphs {
            s.load_str(&format!("{PREFIXES}{ttl}"), RdfFormat::Turtle, Some(graph))
                .unwrap();
        }
        s
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn among(store: &TripleStore, graphs: &[&str], graph: &str) -> Bases {
        let graphs = strings(graphs);
        profile_bases(
            store,
            graph,
            &Scope {
                graphs: &graphs,
                may_read: None,
            },
        )
    }

    fn imports(base: &str) -> String {
        format!("<{PROFILE}> a owl:Ontology ; dct:title \"Asset list\"@en ; owl:imports <{base}> .\n{OVERLAY_TTL}")
    }

    #[test]
    fn a_graph_that_imports_a_shapes_graph_is_its_profile() {
        let s = store(&[(BASE, BASE_TTL), (PROFILE, &imports(BASE))]);
        let bases = among(&s, &[BASE, PROFILE], PROFILE);
        assert_eq!(bases.graphs, strings(&[BASE]));
        assert!(!bases.withheld);
        // The base is nobody's profile.
        assert!(!among(&s, &[BASE, PROFILE], BASE).is_profile());
    }

    #[test]
    fn an_import_of_something_that_holds_no_shapes_is_not_a_base() {
        let vocab = "http://example.org/vocab";
        let s = store(&[
            (vocab, "ex:Bridge a owl:Class ; rdfs:label \"Bridge\" .\n"),
            (
                PROFILE,
                &format!("<{PROFILE}> a owl:Ontology ; owl:imports <{vocab}> , <http://example.org/absent> .\n\
                          ex-shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;\n\
                            sh:property [ sh:path ex:name ; sh:minCount 1 ] .\n"),
            ),
        ]);
        assert!(!among(&s, &[vocab, PROFILE], PROFILE).is_profile());
    }

    #[test]
    fn the_profiles_vocabulary_names_the_base() {
        let s = store(&[
            (BASE, BASE_TTL),
            (
                PROFILE,
                &format!("<{PROFILE}> a prof:Profile ; prof:isProfileOf <{BASE}> .\n{OVERLAY_TTL}"),
            ),
        ]);
        assert_eq!(
            among(&s, &[BASE, PROFILE], PROFILE).graphs,
            strings(&[BASE])
        );
    }

    #[test]
    fn a_profile_described_in_a_graph_is_not_that_graphs_base() {
        // A catalogue entry about some other profile says nothing of the
        // graph it sits in.
        let s = store(&[
            (BASE, BASE_TTL),
            (
                PROFILE,
                &format!("<http://example.org/elsewhere> prof:isProfileOf <{BASE}> .\n\
                          ex-shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;\n\
                            sh:property [ sh:path ex:name ; sh:minCount 1 ; sh:datatype xsd:string ] .\n"),
            ),
        ]);
        assert!(!among(&s, &[BASE, PROFILE], PROFILE).is_profile());
    }

    #[test]
    fn a_base_is_found_by_its_ontology_iri() {
        let ontology = "http://example.org/def/bridges";
        let base =
            format!("<{ontology}> a owl:Ontology ; owl:versionIRI <{ontology}/2.0> .\n{BASE_TTL}");
        for named in [ontology.to_string(), format!("{ontology}/2.0")] {
            let s = store(&[(BASE, &base), (PROFILE, &imports(&named))]);
            assert_eq!(
                among(&s, &[BASE, PROFILE], PROFILE).graphs,
                strings(&[BASE]),
                "imports <{named}>"
            );
        }
    }

    #[test]
    fn restating_the_shapes_of_another_graph_with_cardinalities_is_a_profile() {
        let s = store(&[(BASE, BASE_TTL), (PROFILE, OVERLAY_TTL)]);
        assert_eq!(
            among(&s, &[BASE, PROFILE], PROFILE).graphs,
            strings(&[BASE])
        );
        assert!(!among(&s, &[BASE, PROFILE], BASE).is_profile());
    }

    #[test]
    fn two_profiles_of_one_base_are_not_each_others_base() {
        let s = store(&[
            (BASE, BASE_TTL),
            (PROFILE, OVERLAY_TTL),
            (
                OTHER_PROFILE,
                "ex-shape:Bridge a sh:NodeShape ;\n\
                   sh:property [ sh:path ex:status ; sh:minCount 1 ] .\n",
            ),
        ]);
        let all = [BASE, PROFILE, OTHER_PROFILE];
        assert_eq!(among(&s, &all, PROFILE).graphs, strings(&[BASE]));
        assert_eq!(among(&s, &all, OTHER_PROFILE).graphs, strings(&[BASE]));
    }

    #[test]
    fn two_versions_of_a_base_side_by_side_are_not_base_and_profile() {
        let v2 = "http://example.org/shapes/base/2";
        // Even a version that holds nothing but cardinalities: it names its
        // targets, so it stands by itself.
        let cardinalities = "ex-shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;\n\
              sh:property [ sh:path ex:name ; sh:minCount 1 ] .\n";
        for second in [BASE_TTL, cardinalities] {
            let s = store(&[(BASE, BASE_TTL), (v2, second)]);
            assert!(!among(&s, &[BASE, v2], BASE).is_profile());
            assert!(!among(&s, &[BASE, v2], v2).is_profile());
        }
        let s = store(&[(BASE, cardinalities), (v2, cardinalities)]);
        assert!(!among(&s, &[BASE, v2], BASE).is_profile());
        assert!(!among(&s, &[BASE, v2], v2).is_profile());
    }

    #[test]
    fn shapes_only_reached_through_sh_node_are_not_a_profile() {
        let parts = "http://example.org/shapes/parts";
        let s = store(&[
            (
                BASE,
                "ex-shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;\n\
                   sh:node ex-shape:Named .\n",
            ),
            (
                parts,
                "ex-shape:Named a sh:NodeShape ;\n\
                   sh:property [ sh:path ex:name ; sh:minCount 1 ] .\n",
            ),
        ]);
        assert!(!among(&s, &[BASE, parts], parts).is_profile());
        assert!(!among(&s, &[BASE, parts], BASE).is_profile());
    }

    #[test]
    fn a_graph_with_a_value_rule_or_a_target_is_not_recognised_by_content() {
        for body in [
            // A value rule.
            "ex-shape:Bridge a sh:NodeShape ;\n\
               sh:property [ sh:path ex:name ; sh:minCount 1 ; sh:datatype xsd:string ] .\n",
            // A target of its own.
            "ex-shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;\n\
               sh:property [ sh:path ex:name ; sh:minCount 1 ] .\n",
            // A shape the base does not have.
            "ex-shape:Tunnel a sh:NodeShape ;\n\
               sh:property [ sh:path ex:name ; sh:minCount 1 ] .\n",
            // No cardinality.
            "ex-shape:Bridge a sh:NodeShape ; sh:property [ sh:path ex:name ] .\n",
        ] {
            let s = store(&[(BASE, BASE_TTL), (PROFILE, body)]);
            assert!(!among(&s, &[BASE, PROFILE], PROFILE).is_profile(), "{body}");
        }
    }

    #[test]
    fn a_named_base_outside_the_scope_is_read_only_when_allowed() {
        let s = store(&[(BASE, BASE_TTL), (PROFILE, &imports(BASE))]);
        let only_profile = strings(&[PROFILE]);
        let with = |may_read: Option<&dyn Fn(&str) -> bool>| {
            profile_bases(
                &s,
                PROFILE,
                &Scope {
                    graphs: &only_profile,
                    may_read,
                },
            )
        };
        assert_eq!(with(Some(&|_| true)).graphs, strings(&[BASE]));
        let refused = with(Some(&|_| false));
        assert!(refused.withheld && refused.graphs.is_empty());
        // Left alone: no profile of it.
        assert!(!with(None).is_profile());
    }

    #[test]
    fn units_put_a_profile_with_its_base_and_end_on_a_cycle() {
        let s = store(&[
            (BASE, BASE_TTL),
            (PROFILE, &imports(BASE)),
            (
                OTHER_PROFILE,
                &format!(
                    "<{OTHER_PROFILE}> a owl:Ontology ; owl:imports <{PROFILE}> .\n\
                          ex-shape:Bridge a sh:NodeShape ;\n\
                            sh:property [ sh:path ex:status ; sh:minCount 1 ] .\n"
                ),
            ),
        ]);
        let all = strings(&[BASE, PROFILE, OTHER_PROFILE]);
        let u = units_among(&s, &all);
        assert_eq!(u.len(), 3);
        assert_eq!(
            (u[0].role, u[0].graphs.clone()),
            (UnitRole::Base, strings(&[BASE]))
        );
        assert_eq!(u[1].graphs, strings(&[PROFILE, BASE]));
        // Through the base of its base.
        assert_eq!(u[2].graphs, strings(&[OTHER_PROFILE, PROFILE, BASE]));
        assert_eq!(graphs_read(&u), all);

        // Two graphs that import each other: one unit, and the walk ends.
        let a = "http://example.org/shapes/a";
        let b = "http://example.org/shapes/b";
        let s = store(&[
            (a, &format!("<{a}> owl:imports <{b}> .\n{BASE_TTL}")),
            (b, &format!("<{b}> owl:imports <{a}> .\n{OVERLAY_TTL}")),
        ]);
        let u = units_among(&s, &strings(&[a, b]));
        assert_eq!(u.len(), 1);
        assert_eq!(u[0].graphs, strings(&[a, b]));
    }

    fn run(s: &TripleStore, shapes: &[&str]) -> ValidationReport {
        let shapes = strings(shapes);
        validate_units(s, &units_among(s, &shapes), &strings(&[DATA]), None).unwrap()
    }

    #[test]
    fn a_profile_alone_checks_nothing_and_says_so() {
        let s = store(&[(PROFILE, OVERLAY_TTL), (DATA, DATA_TTL)]);
        let report = run(&s, &[PROFILE]);
        assert!(report.conforms && report.results.is_empty());
        assert_eq!(report.units.len(), 1);
        let unit = &report.units[0];
        assert_eq!(unit.outcome, UnitOutcome::NothingChecked);
        assert_eq!(unit.focus_nodes, 0);
        assert!(unit.note.as_deref().unwrap().contains("no target matched"));
    }

    #[test]
    fn a_profile_with_its_base_finds_the_missing_value_and_names_the_profile() {
        let s = store(&[
            (BASE, BASE_TTL),
            (PROFILE, &imports(BASE)),
            (DATA, DATA_TTL),
        ]);
        let report = run(&s, &[BASE, PROFILE]);
        assert_eq!(report.units.len(), 2);

        // The base's own finding, once: b3's status.
        let base = &report.units[0];
        assert_eq!((base.role, base.results_count), (UnitRole::Base, 1));
        assert_eq!(base.focus_nodes, 3);

        // The profile's: b2 has no name. `sh:minCount 0` on the owner asks
        // nothing.
        let profile = &report.units[1];
        assert_eq!(profile.role, UnitRole::Profile);
        assert_eq!(profile.title.as_deref(), Some("Asset list"));
        assert_eq!(profile.shapes_graphs, strings(&[PROFILE, BASE]));
        assert_eq!(profile.results_count, 1);
        assert_eq!(profile.focus_nodes, 3);
        assert_eq!(profile.outcome, UnitOutcome::DoesNotConform);

        assert_eq!(report.results_count, 2);
        let by_graph = |g: &str| -> Vec<&ValidationResult> {
            report
                .results
                .iter()
                .filter(|r| r.shapes_graph.as_deref() == Some(g))
                .collect()
        };
        let from_profile = by_graph(PROFILE);
        assert_eq!(from_profile.len(), 1);
        assert_eq!(from_profile[0].focus_node, "http://example.org/b2");
        assert!(from_profile[0].source_constraint.contains("minCount"));
        let from_base = by_graph(BASE);
        assert_eq!(from_base.len(), 1);
        assert_eq!(from_base[0].focus_node, "http://example.org/b3");
    }

    #[test]
    fn a_base_that_is_no_unit_of_the_run_is_reported_with_its_profile() {
        let s = store(&[
            (BASE, BASE_TTL),
            (PROFILE, &imports(BASE)),
            (DATA, DATA_TTL),
        ]);
        // Only the profile is named; its base is in scope.
        let scope_graphs = strings(&[PROFILE, BASE]);
        let u = units(
            &s,
            &strings(&[PROFILE]),
            &Scope {
                graphs: &scope_graphs,
                may_read: None,
            },
        );
        let report = validate_units(&s, &u, &strings(&[DATA]), None).unwrap();
        assert_eq!(report.units.len(), 1);
        assert_eq!(report.results_count, 2);
        let graphs: HashSet<&str> = report
            .results
            .iter()
            .filter_map(|r| r.shapes_graph.as_deref())
            .collect();
        assert_eq!(graphs, HashSet::from([BASE, PROFILE]));
    }

    #[test]
    fn two_profiles_of_one_base_are_reported_apart() {
        let s = store(&[
            (BASE, BASE_TTL),
            (PROFILE, OVERLAY_TTL),
            (
                OTHER_PROFILE,
                "ex-shape:Bridge a sh:NodeShape ;\n\
                   sh:property [ sh:path ex:owner ; sh:minCount 1 ] .\n",
            ),
            (DATA, DATA_TTL),
        ]);
        let report = run(&s, &[BASE, PROFILE, OTHER_PROFILE]);
        let counts: Vec<(String, usize)> = report
            .units
            .iter()
            .map(|u| (u.shapes_graph.clone(), u.results_count))
            .collect();
        assert_eq!(
            counts,
            vec![
                (BASE.to_string(), 1),
                (PROFILE.to_string(), 1),
                // No bridge has an owner.
                (OTHER_PROFILE.to_string(), 3),
            ]
        );
        assert_eq!(report.results_count, 5);
    }

    #[test]
    fn the_self_contained_form_gives_the_same_result() {
        // The profile repeats the target and the named property shapes it
        // needs; the base states the same property shapes by name.
        let named_base = "ex-shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;\n\
              sh:property ex-shape:Bridge-name , ex-shape:Bridge-status .\n\
            ex-shape:Bridge-name sh:path ex:name ; sh:datatype xsd:string ; sh:maxCount 1 .\n\
            ex-shape:Bridge-status sh:path ex:status ; sh:in ( \"open\" \"closed\" ) .\n";
        let self_contained = format!(
            "<{PROFILE}> a owl:Ontology ; owl:imports <{BASE}> .\n\
             ex-shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;\n\
               sh:property ex-shape:Bridge-name .\n\
             ex-shape:Bridge-name sh:path ex:name ; sh:minCount 1 .\n"
        );
        let s = store(&[
            (BASE, named_base),
            (PROFILE, &self_contained),
            (DATA, DATA_TTL),
        ]);

        // By itself it validates: it has its own target.
        let alone = run(&s, &[PROFILE]);
        assert_eq!(alone.results_count, 1);
        assert_eq!(alone.results[0].focus_node, "http://example.org/b2");

        // With its base: the same finding, stated by the profile, beside the
        // base's own.
        let both = run(&s, &[BASE, PROFILE]);
        assert_eq!(both.units[0].results_count, 1);
        assert_eq!(both.units[1].results_count, 1);
        let profile_result = both
            .results
            .iter()
            .find(|r| r.shapes_graph.as_deref() == Some(PROFILE))
            .unwrap();
        assert_eq!(profile_result.focus_node, "http://example.org/b2");
        assert_eq!(
            profile_result.source_shape,
            "http://example.org/shape/Bridge-name"
        );
    }

    #[test]
    fn a_restated_cardinality_is_held_to_both_and_goes_to_who_gives_it() {
        // The base asks for at most two names, the profile for at most one
        // and at least one.
        let base = "ex-shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;\n\
              sh:property ex-shape:Bridge-name .\n\
            ex-shape:Bridge-name sh:path ex:name ; sh:minCount 0 ; sh:maxCount 2 .\n";
        let profile = format!(
            "<{PROFILE}> owl:imports <{BASE}> .\n\
             ex-shape:Bridge-name sh:path ex:name ; sh:minCount 1 ; sh:maxCount 1 .\n"
        );
        let data = "ex:b1 a ex:Bridge ; ex:name \"a\" , \"b\" .\n\
                    ex:b2 a ex:Bridge .\n";
        let s = store(&[(BASE, base), (PROFILE, &profile), (DATA, data)]);
        let report = run(&s, &[BASE, PROFILE]);
        assert!(report.units[0].conforms, "the base alone is satisfied");
        assert_eq!(report.units[1].results_count, 2);
        assert!(report
            .results
            .iter()
            .all(|r| r.shapes_graph.as_deref() == Some(PROFILE)));
    }

    #[test]
    fn a_withheld_unit_is_not_run() {
        let s = store(&[
            (BASE, BASE_TTL),
            (PROFILE, &imports(BASE)),
            (DATA, DATA_TTL),
        ]);
        let only_profile = strings(&[PROFILE]);
        let u = units(
            &s,
            &only_profile,
            &Scope {
                graphs: &only_profile,
                may_read: Some(&|_| false),
            },
        );
        assert!(u[0].withheld);
        assert_eq!(u[0].graphs, only_profile);
        let report = validate_units(&s, &u, &strings(&[DATA]), None).unwrap();
        assert!(report.results.is_empty());
        assert_eq!(report.units[0].outcome, UnitOutcome::Withheld);
        assert!(!report.units[0].conforms);
        assert!(!serde_json::to_string(&report).unwrap().contains(BASE));
    }

    #[test]
    fn shapes_graphs_without_a_profile_merge_as_before() {
        let other = "http://example.org/shapes/other";
        let s = store(&[
            (BASE, BASE_TTL),
            (
                other,
                "ex-shape:Named a sh:NodeShape ; sh:targetClass ex:Bridge ;\n\
                   sh:property [ sh:path ex:name ; sh:minCount 1 ] .\n",
            ),
            (DATA, DATA_TTL),
        ]);
        let merged = run(&s, &[BASE, other]);
        let mut expected: Vec<String> = Vec::new();
        for g in [BASE, other] {
            let r = crate::shacl::validate(&s, g, &strings(&[DATA])).unwrap();
            expected.extend(
                r.results
                    .iter()
                    .map(|r| format!("{} {}", r.focus_node, r.source_constraint)),
            );
        }
        let got: Vec<String> = merged
            .results
            .iter()
            .map(|r| format!("{} {}", r.focus_node, r.source_constraint))
            .collect();
        assert_eq!(got, expected);
        assert!(merged.units.iter().all(|u| u.role == UnitRole::Base));
        assert_eq!(merged.results[0].shapes_graph.as_deref(), Some(BASE));
    }
}
