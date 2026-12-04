//! What a requirement profile asks for, read against its base.
//!
//! [`resolve`] reads the node shapes a profile graph states and looks each of
//! them up in the graphs of its base: where the shape's target is, so which
//! class it is about, which of its paths the base shape lists, and with what
//! cardinality, datatype and node kind. What does not line up comes back as
//! [`Finding`]s. Nothing here validates and nothing is guessed: a shape whose
//! target is not a class is reported with `class: null`.

use oxigraph::model::{GraphNameRef, NamedNodeRef, NamedOrBlankNode, Term};
use serde::Serialize;

use super::align;
use crate::shacl::shapes::{parse_property_path_with, PropertyPath};
use crate::store::TripleStore;

const SH: &str = "http://www.w3.org/ns/shacl#";
pub(crate) const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const RDFS_CLASS: &str = "http://www.w3.org/2000/01/rdf-schema#Class";
pub(crate) const RDFS_SUBCLASS_OF: &str = "http://www.w3.org/2000/01/rdf-schema#subClassOf";
const RDFS_LABEL: &str = "http://www.w3.org/2000/01/rdf-schema#label";
const RDFS_COMMENT: &str = "http://www.w3.org/2000/01/rdf-schema#comment";
const OWL_CLASS: &str = "http://www.w3.org/2002/07/owl#Class";
const OWL_ONTOLOGY: &str = "http://www.w3.org/2002/07/owl#Ontology";
const OWL_VERSION_INFO: &str = "http://www.w3.org/2002/07/owl#versionInfo";
const PROF_PROFILE: &str = "http://www.w3.org/ns/dx/prof/Profile";
const DCT_TITLE: &str = "http://purl.org/dc/terms/title";
const DCT_DESCRIPTION: &str = "http://purl.org/dc/terms/description";
const SKOS_PREF_LABEL: &str = "http://www.w3.org/2004/02/skos/core#prefLabel";

fn sh(local: &str) -> String {
    format!("{SH}{local}")
}

// ── What a profile holds ─────────────────────────────────────────────────────

/// How the instances a shape is about are found in the data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClassTarget {
    pub class: String,
    /// `None`: `rdf:type`, subclasses included, as `sh:targetClass` and an
    /// implicit class shape select. `Some(p)`: the nodes with `p <class>`
    /// and no others, as a SPARQL target of that form selects.
    pub predicate: Option<String>,
}

/// The cardinality, datatype and node kind the base shape gives a path.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct BaseProperty {
    pub min: Option<u64>,
    pub max: Option<u64>,
    pub datatype: Option<String>,
    pub node_kind: Option<String>,
}

/// One path a profile asks for on a shape.
#[derive(Debug, Clone)]
pub(crate) struct ProfileProperty {
    pub path: PropertyPath,
    /// `sh:name` of the profile's property shape, then of the base's.
    pub names: Vec<Term>,
    pub min: Option<u64>,
    pub max: Option<u64>,
    /// What the base shape says of the path. `None`: it does not list it.
    pub base: Option<BaseProperty>,
}

impl ProfileProperty {
    /// `sh:minCount 1` or more: required. `sh:minCount 0`, or none: relevant
    /// for the purpose, optional.
    pub fn required(&self) -> bool {
        self.min.is_some_and(|m| m >= 1)
    }
}

/// One node shape a profile states.
#[derive(Debug, Clone)]
pub(crate) struct ProfileShape {
    pub shape: String,
    /// `sh:name` of the shape in the profile, then in the base.
    pub names: Vec<Term>,
    /// The classes its targets name. Empty: no target that names a class.
    pub targets: Vec<ClassTarget>,
    pub properties: Vec<ProfileProperty>,
    /// The paths the base shape lists and the profile does not ask for, each
    /// with the base's side and no cardinality of the profile's.
    pub unasked: Vec<ProfileProperty>,
}

/// A profile read against its base.
#[derive(Debug, Clone, Default)]
pub(crate) struct Resolved {
    pub shapes: Vec<ProfileShape>,
    pub findings: Vec<Finding>,
}

/// What a finding is about.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FindingCode {
    /// The profile states a node shape the base does not, and gives it no
    /// target of its own: it selects no node.
    ShapeNotInBase,
    /// The base shape does not list the path.
    PathNotInBase,
    /// The profile's `sh:minCount` is lower than the base's, which still
    /// holds.
    MinCountBelowBase,
    /// The profile's `sh:maxCount` is higher than the base's, which still
    /// holds.
    MaxCountAboveBase,
    /// No target of the shape names a class.
    NoResolvableTarget,
}

/// Something in a profile that does not line up with its base.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Finding {
    pub code: FindingCode,
    pub shape: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub message: String,
    /// The profile's value, for the two cardinality findings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<u64>,
    /// The base's value, for the two cardinality findings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<u64>,
}

/// A path as the API names it: the predicate IRI, or, for a path that is not
/// a single predicate, the path in SPARQL syntax (it then starts with `<`,
/// `^` or `(`, which no IRI does).
pub(crate) fn path_key(path: &PropertyPath) -> String {
    match path {
        PropertyPath::Predicate(iri) => iri.clone(),
        other => other.to_sparql(),
    }
}

/// Read the profile in graph `profile` against the graphs of its base.
///
/// The shapes are the named node shapes the profile graph states: typed
/// `sh:NodeShape` or given a `sh:property`. A target is looked for on the
/// shape in the profile and in every base graph; the base's side of a path
/// is read from the base graphs only.
pub(crate) fn resolve(store: &TripleStore, profile: &str, bases: &[String]) -> Resolved {
    let base_graphs: Vec<&str> = bases.iter().map(String::as_str).collect();
    let mut unit: Vec<&str> = vec![profile];
    unit.extend(&base_graphs);

    let mut out = Resolved::default();
    for shape in node_shapes(store, profile) {
        let in_base = base_graphs
            .iter()
            .any(|b| states_node_shape(store, &shape, b));
        let targets = targets_of(store, &shape, &unit);
        let own_target = targets_of(store, &shape, &[profile]).any;

        // What the base says of each path of the shape.
        let mut base_properties: Vec<(String, Raw)> = Vec::new();
        for b in &base_graphs {
            for ps in objects(store, &shape, &sh("property"), b) {
                let Some(ps) = node(&ps) else { continue };
                let raw = read_property(store, &ps, &base_graphs, &base_graphs);
                let Some(key) = raw.path.as_ref().map(path_key) else {
                    continue;
                };
                merge(&mut base_properties, key, raw);
            }
        }

        // What the profile asks for.
        let mut asked: Vec<(String, Raw)> = Vec::new();
        for ps in objects(store, &shape, &sh("property"), profile) {
            let Some(ps) = node(&ps) else { continue };
            // A named property shape of the base may be restated with a
            // cardinality only: its path is then the base's.
            let raw = read_property(store, &ps, &[profile], &unit);
            let Some(key) = raw.path.as_ref().map(path_key) else {
                continue;
            };
            merge(&mut asked, key, raw);
        }
        asked.sort_by(in_order);

        // What the base lists and the profile leaves alone.
        let mut left: Vec<(String, Raw)> = base_properties
            .iter()
            .filter(|(k, _)| !asked.iter().any(|(a, _)| a == k))
            .cloned()
            .collect();
        left.sort_by(in_order);
        let unasked = left
            .into_iter()
            .filter_map(|(_, raw)| {
                Some(ProfileProperty {
                    path: raw.path?,
                    names: raw.names,
                    min: None,
                    max: None,
                    base: Some(BaseProperty {
                        min: raw.min,
                        max: raw.max,
                        datatype: raw.datatype,
                        node_kind: raw.node_kind,
                    }),
                })
            })
            .collect();

        if !in_base && !own_target {
            out.findings.push(Finding {
                code: FindingCode::ShapeNotInBase,
                shape: shape.clone(),
                path: None,
                message: "The base does not state this shape, and the profile gives it no \
                          target: it selects no node."
                    .to_string(),
                profile: None,
                base: None,
            });
        } else if targets.classes.is_empty() {
            out.findings.push(Finding {
                code: FindingCode::NoResolvableTarget,
                shape: shape.clone(),
                path: None,
                message: if targets.any {
                    "No target of this shape names a class.".to_string()
                } else {
                    "This shape has no target: it selects no node.".to_string()
                },
                profile: None,
                base: None,
            });
        }

        let mut properties = Vec::with_capacity(asked.len());
        for (key, raw) in asked {
            let Some(path) = raw.path else { continue };
            let base = base_properties.iter().find(|(k, _)| *k == key);
            if in_base {
                match base {
                    None => out.findings.push(Finding {
                        code: FindingCode::PathNotInBase,
                        shape: shape.clone(),
                        path: Some(key.clone()),
                        message: "The base shape does not list this path.".to_string(),
                        profile: None,
                        base: None,
                    }),
                    Some((_, b)) => {
                        if let (Some(p), Some(bm)) = (raw.min, b.min) {
                            if p < bm {
                                out.findings.push(Finding {
                                    code: FindingCode::MinCountBelowBase,
                                    shape: shape.clone(),
                                    path: Some(key.clone()),
                                    message: format!(
                                        "sh:minCount {p} is lower than the base's {bm}, \
                                         which still holds."
                                    ),
                                    profile: Some(p),
                                    base: Some(bm),
                                });
                            }
                        }
                        if let (Some(p), Some(bm)) = (raw.max, b.max) {
                            if p > bm {
                                out.findings.push(Finding {
                                    code: FindingCode::MaxCountAboveBase,
                                    shape: shape.clone(),
                                    path: Some(key.clone()),
                                    message: format!(
                                        "sh:maxCount {p} is higher than the base's {bm}, \
                                         which still holds."
                                    ),
                                    profile: Some(p),
                                    base: Some(bm),
                                });
                            }
                        }
                    }
                }
            }
            let mut names = raw.names;
            if let Some((_, b)) = base {
                names.extend(b.names.iter().cloned());
            }
            properties.push(ProfileProperty {
                path,
                names,
                min: raw.min,
                max: raw.max,
                base: base.map(|(_, b)| BaseProperty {
                    min: b.min,
                    max: b.max,
                    datatype: b.datatype.clone(),
                    node_kind: b.node_kind.clone(),
                }),
            });
        }

        let mut names = objects(store, &shape, &sh("name"), profile);
        for b in &base_graphs {
            names.extend(objects(store, &shape, &sh("name"), b));
        }
        out.shapes.push(ProfileShape {
            shape,
            names,
            targets: targets.classes,
            properties,
            unasked,
        });
    }
    out
}

/// Property shapes in the order their graphs give them (`sh:order`), then by
/// path.
fn in_order(a: &(String, Raw), b: &(String, Raw)) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let by_order = match (a.1.order, b.1.order) {
        (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    };
    by_order.then_with(|| a.0.cmp(&b.0))
}

/// A property shape as its graphs state it.
#[derive(Debug, Clone, Default)]
struct Raw {
    path: Option<PropertyPath>,
    min: Option<u64>,
    max: Option<u64>,
    datatype: Option<String>,
    node_kind: Option<String>,
    names: Vec<Term>,
    order: Option<f64>,
}

/// Several property shapes for one path are held to all at once: the
/// highest `sh:minCount`, the lowest `sh:maxCount`.
fn merge(into: &mut Vec<(String, Raw)>, key: String, raw: Raw) {
    match into.iter_mut().find(|(k, _)| *k == key) {
        None => into.push((key, raw)),
        Some((_, have)) => {
            have.min = strictest(have.min, raw.min, u64::max);
            have.max = strictest(have.max, raw.max, u64::min);
            have.datatype = have.datatype.take().or(raw.datatype);
            have.node_kind = have.node_kind.take().or(raw.node_kind);
            for n in raw.names {
                if !have.names.contains(&n) {
                    have.names.push(n);
                }
            }
            have.order = have.order.or(raw.order);
        }
    }
}

fn strictest(a: Option<u64>, b: Option<u64>, pick: fn(u64, u64) -> u64) -> Option<u64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(pick(a, b)),
        (a, b) => a.or(b),
    }
}

/// The property shape `ps`: its values as `own` states them, its path from
/// the first of `path_graphs` that gives it one.
fn read_property(store: &TripleStore, ps: &str, own: &[&str], path_graphs: &[&str]) -> Raw {
    let counts = |local: &str| -> Vec<u64> {
        own.iter()
            .flat_map(|g| objects(store, ps, &sh(local), g))
            .filter_map(|t| match t {
                Term::Literal(l) => l.value().trim().parse::<u64>().ok(),
                _ => None,
            })
            .collect()
    };
    let iri = |local: &str| -> Option<String> {
        own.iter()
            .flat_map(|g| objects(store, ps, &sh(local), g))
            .find_map(|t| match t {
                Term::NamedNode(n) => Some(n.into_string()),
                _ => None,
            })
    };
    Raw {
        path: path_of(store, ps, path_graphs),
        min: counts("minCount").into_iter().max(),
        max: counts("maxCount").into_iter().min(),
        datatype: iri("datatype"),
        node_kind: iri("nodeKind"),
        names: own
            .iter()
            .flat_map(|g| objects(store, ps, &sh("name"), g))
            .collect(),
        order: own
            .iter()
            .flat_map(|g| objects(store, ps, &sh("order"), g))
            .find_map(|t| match t {
                Term::Literal(l) => l.value().trim().parse::<f64>().ok(),
                _ => None,
            }),
    }
}

/// The `sh:path` of `ps`, from the first graph that states one.
fn path_of(store: &TripleStore, ps: &str, graphs: &[&str]) -> Option<PropertyPath> {
    for g in graphs {
        let lookup = |subject: &str, predicate: &str| -> Vec<String> {
            objects(store, subject, predicate, g)
                .iter()
                .map(lexical)
                .collect()
        };
        for head in objects(store, ps, &sh("path"), g) {
            let Some(head) = node(&head) else { continue };
            if let Some(path) = parse_property_path_with(&head, &lookup) {
                return Some(path);
            }
        }
    }
    None
}

/// The named node shapes `graph` states, sorted.
fn node_shapes(store: &TripleStore, graph: &str) -> Vec<String> {
    let mut out: Vec<String> = subjects(store, &sh("property"), None, graph)
        .into_iter()
        .chain(subjects(store, RDF_TYPE, Some(&sh("NodeShape")), graph))
        .filter_map(|s| match s {
            NamedOrBlankNode::NamedNode(n) => Some(n.into_string()),
            NamedOrBlankNode::BlankNode(_) => None,
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Whether `graph` states `shape` as a node shape: types it one, gives it a
/// property shape or a target. Being referred to is not enough.
fn states_node_shape(store: &TripleStore, shape: &str, graph: &str) -> bool {
    holds(store, shape, RDF_TYPE, &sh("NodeShape"), graph)
        || !objects(store, shape, &sh("property"), graph).is_empty()
        || targets_of(store, shape, &[graph]).any
}

#[derive(Debug, Default)]
struct Targets {
    /// The classes the targets name.
    classes: Vec<ClassTarget>,
    /// Whether the shape has a target at all.
    any: bool,
}

/// The targets of `shape` in `graphs`: `sh:targetClass`, an implicit class
/// target, and a SPARQL target of the form `?this <predicate> <Class>`.
/// Every other target counts as one ([`Targets::any`]) and names no class.
fn targets_of(store: &TripleStore, shape: &str, graphs: &[&str]) -> Targets {
    fn push(t: &mut Targets, target: ClassTarget) {
        if !t.classes.contains(&target) {
            t.classes.push(target);
        }
    }
    let mut t = Targets::default();
    for g in graphs {
        for o in objects(store, shape, &sh("targetClass"), g) {
            if let Term::NamedNode(c) = o {
                t.any = true;
                push(
                    &mut t,
                    ClassTarget {
                        class: c.into_string(),
                        predicate: None,
                    },
                );
            }
        }
        if holds(store, shape, RDF_TYPE, RDFS_CLASS, g)
            || holds(store, shape, RDF_TYPE, OWL_CLASS, g)
        {
            t.any = true;
            push(
                &mut t,
                ClassTarget {
                    class: shape.to_string(),
                    predicate: None,
                },
            );
        }
        for o in objects(store, shape, &sh("target"), g) {
            t.any = true;
            let Some(target) = node(&o) else { continue };
            let select = objects(store, &target, &sh("select"), g)
                .into_iter()
                .find_map(|t| match t {
                    Term::Literal(l) => Some(l.value().to_string()),
                    _ => None,
                });
            let Some(select) = select else { continue };
            let prologue = crate::shacl::engine::sparql_prefixes(store, g, &target);
            if let Some(found) = sparql_target_class(&format!("{prologue}{select}")) {
                push(&mut t, found);
            }
        }
        for local in ["targetNode", "targetSubjectsOf", "targetObjectsOf"] {
            if !objects(store, shape, &sh(local), g).is_empty() {
                t.any = true;
            }
        }
    }
    t
}

/// The class a SPARQL target selects the instances of, when its query is one
/// triple pattern `?this <predicate> <Class>`, or the path
/// `?this rdf:type/rdfs:subClassOf* <Class>` that `sh:targetClass` stands
/// for. `None` for every other query: the class is not guessed.
fn sparql_target_class(query: &str) -> Option<ClassTarget> {
    use spargebra::algebra::{GraphPattern, PropertyPathExpression};
    use spargebra::term::{NamedNodePattern, TermPattern};

    let spargebra::Query::Select { pattern, .. } =
        crate::sparql::parser().parse_query(query).ok()?
    else {
        return None;
    };
    let mut p = &pattern;
    while let GraphPattern::Distinct { inner }
    | GraphPattern::Reduced { inner }
    | GraphPattern::Project { inner, .. } = p
    {
        p = inner;
    }
    let is_this = |t: &TermPattern| matches!(t, TermPattern::Variable(v) if v.as_str() == "this");
    match p {
        GraphPattern::Bgp { patterns } => {
            let [triple] = patterns.as_slice() else {
                return None;
            };
            if !is_this(&triple.subject) {
                return None;
            }
            let NamedNodePattern::NamedNode(predicate) = &triple.predicate else {
                return None;
            };
            let TermPattern::NamedNode(class) = &triple.object else {
                return None;
            };
            Some(ClassTarget {
                class: class.as_str().to_string(),
                predicate: Some(predicate.as_str().to_string()),
            })
        }
        // `?this rdf:type/rdfs:subClassOf* <Class>`: the parser splits the
        // sequence at a node of its own, as a query that spells the two steps
        // out splits it at a variable.
        GraphPattern::Join { left, right } => {
            let (patterns, path) = match (left.as_ref(), right.as_ref()) {
                (GraphPattern::Bgp { patterns }, path @ GraphPattern::Path { .. })
                | (path @ GraphPattern::Path { .. }, GraphPattern::Bgp { patterns }) => {
                    (patterns, path)
                }
                _ => return None,
            };
            let [typed] = patterns.as_slice() else {
                return None;
            };
            let GraphPattern::Path {
                subject: from,
                path: PropertyPathExpression::ZeroOrMore(step),
                object: TermPattern::NamedNode(class),
            } = path
            else {
                return None;
            };
            let is_type = matches!(&typed.predicate,
                NamedNodePattern::NamedNode(n) if n.as_str() == RDF_TYPE);
            let is_subclass = matches!(step.as_ref(),
                PropertyPathExpression::NamedNode(n) if n.as_str() == RDFS_SUBCLASS_OF);
            let joined = matches!(
                &typed.object,
                TermPattern::BlankNode(_) | TermPattern::Variable(_)
            ) && typed.object == *from
                && !is_this(&typed.object);
            (is_this(&typed.subject) && is_type && is_subclass && joined).then(|| ClassTarget {
                class: class.as_str().to_string(),
                predicate: None,
            })
        }
        _ => None,
    }
}

// ── Titles and labels ────────────────────────────────────────────────────────

/// What a profile graph says of itself.
#[derive(Debug, Clone, Default)]
pub(crate) struct Meta {
    pub title: Option<String>,
    pub description: Option<String>,
    pub version: Option<String>,
}

/// The title (`dct:title`, `rdfs:label`), description (`dct:description`,
/// `rdfs:comment`) and version (`owl:versionInfo`) of `graph`: of the graph
/// itself, or of the ontology or profile it declares.
pub(crate) fn metadata(store: &TripleStore, graph: &str, lang: &str) -> Meta {
    let mut about: Vec<String> = vec![graph.to_string()];
    for class in [OWL_ONTOLOGY, PROF_PROFILE] {
        for s in subjects(store, RDF_TYPE, Some(class), graph) {
            let s = match s {
                NamedOrBlankNode::NamedNode(n) => n.into_string(),
                NamedOrBlankNode::BlankNode(b) => format!("_:{}", b.as_str()),
            };
            if !about.contains(&s) {
                about.push(s);
            }
        }
    }
    let first = |predicates: &[&str]| -> Option<String> {
        about.iter().find_map(|s| {
            pick(
                predicates
                    .iter()
                    .flat_map(|p| objects(store, s, p, graph))
                    .collect::<Vec<_>>(),
                lang,
            )
        })
    };
    Meta {
        title: first(&[DCT_TITLE, RDFS_LABEL]),
        description: first(&[DCT_DESCRIPTION, RDFS_COMMENT]),
        version: first(&[OWL_VERSION_INFO]),
    }
}

/// The literal to show out of `terms`: one in `lang` first, then an untagged
/// one, then an English one, then any.
pub(crate) fn pick(terms: impl IntoIterator<Item = Term>, lang: &str) -> Option<String> {
    let mut best: Option<(u8, String)> = None;
    for term in terms {
        let Term::Literal(l) = term else { continue };
        let rank = match l.language().map(str::to_ascii_lowercase) {
            Some(tag) if in_language(&tag, lang) => 0,
            None => 1,
            Some(tag) if in_language(&tag, "en") => 2,
            Some(_) => 3,
        };
        if best.as_ref().is_none_or(|(r, _)| rank < *r) {
            best = Some((rank, l.value().to_string()));
        }
    }
    best.map(|(_, value)| value)
}

fn in_language(tag: &str, lang: &str) -> bool {
    tag == lang
        || tag
            .strip_prefix(lang)
            .is_some_and(|rest| rest.starts_with('-'))
}

/// The `rdfs:label` or `skos:prefLabel` of `iri` in `graphs`.
pub(crate) fn label_of(
    store: &TripleStore,
    iri: &str,
    graphs: &[String],
    lang: &str,
) -> Option<String> {
    let mut found: Vec<Term> = Vec::new();
    for g in graphs {
        for predicate in [RDFS_LABEL, SKOS_PREF_LABEL] {
            found.extend(objects(store, iri, predicate, g));
        }
    }
    pick(found, lang)
}

// ── The answer ───────────────────────────────────────────────────────────────

/// A data property or class linked to a profile's term.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AlignedTerm {
    pub term: String,
    /// The link, as a prefixed name: `skos:closeMatch`.
    pub via: &'static str,
}

/// One path of a class entry.
#[derive(Debug, Clone, Serialize)]
pub struct PropertyEntry {
    pub path: String,
    pub label: Option<String>,
    pub min: Option<u64>,
    pub max: Option<u64>,
    pub required: bool,
    pub in_base: bool,
    pub base: Option<BaseProperty>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub aligned: Vec<AlignedTerm>,
}

/// A path the base shape lists and the profile does not ask for.
#[derive(Debug, Clone, Serialize)]
pub struct UnaskedEntry {
    pub path: String,
    pub label: Option<String>,
    pub base: BaseProperty,
}

/// One shape of a profile, for one class its target names.
#[derive(Debug, Clone, Serialize)]
pub struct ClassEntry {
    /// The class the shape is about. `null`: its target names none.
    pub class: Option<String>,
    pub shape: String,
    pub label: Option<String>,
    /// The predicate that links an instance to the class, when a SPARQL
    /// target names another one than `rdf:type` with its subclasses.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub class_predicate: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub aligned: Vec<AlignedTerm>,
    pub properties: Vec<PropertyEntry>,
    /// The rest of the base shape: the paths it lists that the profile does
    /// not ask for. Only when asked for (`unasked=true`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unasked: Option<Vec<UnaskedEntry>>,
}

/// How a resolved profile is shown.
pub(crate) struct View<'a> {
    pub store: &'a TripleStore,
    /// Where the label of a class or property is looked for.
    pub label_graphs: &'a [String],
    pub lang: &'a str,
    /// The graphs term alignment reads its links from. `None`: not asked for.
    pub alignment: Option<&'a [String]>,
}

impl View<'_> {
    pub(crate) fn class_label(&self, shape: &ProfileShape, class: Option<&str>) -> Option<String> {
        pick(shape.names.iter().cloned(), self.lang)
            .or_else(|| class.and_then(|c| label_of(self.store, c, self.label_graphs, self.lang)))
    }

    pub(crate) fn property_label(&self, property: &ProfileProperty) -> Option<String> {
        pick(property.names.iter().cloned(), self.lang).or_else(|| match &property.path {
            PropertyPath::Predicate(p) => label_of(self.store, p, self.label_graphs, self.lang),
            _ => None,
        })
    }

    pub(crate) fn aligned_classes(&self, class: &str) -> Vec<AlignedTerm> {
        self.alignment
            .map(|graphs| align::aligned(self.store, class, &align::CLASS_LINKS, graphs))
            .unwrap_or_default()
    }

    pub(crate) fn aligned_properties(&self, path: &PropertyPath) -> Vec<AlignedTerm> {
        match (self.alignment, path) {
            (Some(graphs), PropertyPath::Predicate(p)) => {
                align::aligned(self.store, p, &align::PROPERTY_LINKS, graphs)
            }
            _ => Vec::new(),
        }
    }
}

/// The class entries of a resolved profile: one per shape and class its
/// target names, and one with `class: null` for a shape whose target names
/// none. `unasked` adds the paths of the base shape the profile leaves alone.
pub(crate) fn class_entries(
    resolved: &Resolved,
    view: &View<'_>,
    unasked: bool,
) -> Vec<ClassEntry> {
    let mut out = Vec::new();
    for shape in &resolved.shapes {
        let rest: Option<Vec<UnaskedEntry>> = unasked.then(|| {
            shape
                .unasked
                .iter()
                .filter_map(|p| {
                    Some(UnaskedEntry {
                        path: path_key(&p.path),
                        label: view.property_label(p),
                        base: p.base.clone()?,
                    })
                })
                .collect()
        });
        let properties: Vec<PropertyEntry> = shape
            .properties
            .iter()
            .map(|p| PropertyEntry {
                path: path_key(&p.path),
                label: view.property_label(p),
                min: p.min,
                max: p.max,
                required: p.required(),
                in_base: p.base.is_some(),
                base: p.base.clone(),
                aligned: view.aligned_properties(&p.path),
            })
            .collect();
        if shape.targets.is_empty() {
            out.push(ClassEntry {
                class: None,
                shape: shape.shape.clone(),
                label: view.class_label(shape, None),
                class_predicate: None,
                aligned: Vec::new(),
                properties,
                unasked: rest,
            });
            continue;
        }
        for target in &shape.targets {
            out.push(ClassEntry {
                class: Some(target.class.clone()),
                shape: shape.shape.clone(),
                label: view.class_label(shape, Some(&target.class)),
                class_predicate: target.predicate.clone(),
                aligned: view.aligned_classes(&target.class),
                properties: properties.clone(),
                unasked: rest.clone(),
            });
        }
    }
    out
}

// ── Probes ───────────────────────────────────────────────────────────────────

/// A term as the store's probes take a subject: an IRI, or `_:label`.
fn node(term: &Term) -> Option<String> {
    match term {
        Term::NamedNode(n) => Some(n.as_str().to_string()),
        Term::BlankNode(b) => Some(format!("_:{}", b.as_str())),
        _ => None,
    }
}

fn lexical(term: &Term) -> String {
    match term {
        Term::NamedNode(n) => n.as_str().to_string(),
        Term::BlankNode(b) => format!("_:{}", b.as_str()),
        Term::Literal(l) => l.value().to_string(),
        #[cfg(feature = "rdf-12")]
        Term::Triple(t) => t.to_string(),
    }
}

pub(crate) fn objects(
    store: &TripleStore,
    subject: &str,
    predicate: &str,
    graph: &str,
) -> Vec<Term> {
    store.objects_for_subject_in_graph(subject, predicate, Some(graph))
}

fn holds(store: &TripleStore, subject: &str, predicate: &str, object: &str, graph: &str) -> bool {
    objects(store, subject, predicate, graph)
        .iter()
        .any(|o| matches!(o, Term::NamedNode(n) if n.as_str() == object))
}

/// The subjects of `predicate` (with `object`, when given) in `graph`.
pub(crate) fn subjects(
    store: &TripleStore,
    predicate: &str,
    object: Option<&str>,
    graph: &str,
) -> Vec<NamedOrBlankNode> {
    let (Ok(p), Ok(g)) = (NamedNodeRef::new(predicate), NamedNodeRef::new(graph)) else {
        return Vec::new();
    };
    let o = match object.map(NamedNodeRef::new) {
        Some(Ok(o)) => Some(o),
        Some(Err(_)) => return Vec::new(),
        None => None,
    };
    store
        .store()
        .quads_for_pattern(
            None,
            Some(p),
            o.map(Into::into),
            Some(GraphNameRef::NamedNode(g)),
        )
        .filter_map(|q| q.ok().map(|q| q.subject))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "http://example.org/shapes/base";
    const PROFILE: &str = "http://example.org/shapes/profile/asset-list";

    const PREFIXES: &str = "@prefix sh: <http://www.w3.org/ns/shacl#> .\n\
        @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
        @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
        @prefix dct: <http://purl.org/dc/terms/> .\n\
        @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\
        @prefix ex: <http://example.org/def/> .\n\
        @prefix shape: <http://example.org/shapes/base#> .\n";

    const BRIDGE: &str = "http://example.org/shapes/base#Bridge";
    const NAME: &str = "http://example.org/def/name";
    const OWNER: &str = "http://example.org/def/owner";

    fn store(graphs: &[(&str, &str)]) -> TripleStore {
        let s = TripleStore::in_memory().unwrap();
        for (graph, ttl) in graphs {
            s.load_str(
                &format!("{PREFIXES}{ttl}"),
                oxigraph::io::RdfFormat::Turtle,
                Some(graph),
            )
            .unwrap();
        }
        s
    }

    const BASE_TTL: &str = "shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;\n\
          sh:property [ sh:path ex:name ; sh:datatype xsd:string ; sh:minCount 1 ; sh:maxCount 1 ] ,\n\
                      [ sh:path ex:owner ; sh:nodeKind sh:IRI ; sh:name \"Owner\"@en ] .\n";

    fn resolved(profile: &str) -> Resolved {
        let s = store(&[(BASE, BASE_TTL), (PROFILE, profile)]);
        resolve(&s, PROFILE, &[BASE.to_string()])
    }

    fn codes(r: &Resolved) -> Vec<(FindingCode, Option<String>)> {
        r.findings
            .iter()
            .map(|f| (f.code, f.path.clone()))
            .collect()
    }

    #[test]
    fn a_restated_shape_gets_the_bases_class_and_the_bases_side_of_each_path() {
        let r = resolved(
            "shape:Bridge a sh:NodeShape ; sh:name \"Bridge\"@en ;\n\
               sh:property [ sh:path ex:name ; sh:minCount 1 ] ,\n\
                           [ sh:path ex:owner ; sh:minCount 0 ] .\n",
        );
        assert!(r.findings.is_empty(), "{:?}", r.findings);
        let [shape] = r.shapes.as_slice() else {
            panic!("one shape: {:?}", r.shapes);
        };
        assert_eq!(shape.shape, BRIDGE);
        assert_eq!(
            shape.targets,
            vec![ClassTarget {
                class: "http://example.org/def/Bridge".to_string(),
                predicate: None
            }]
        );
        let name = &shape.properties[0];
        assert_eq!(path_key(&name.path), NAME);
        assert!(name.required());
        assert_eq!(
            name.base,
            Some(BaseProperty {
                min: Some(1),
                max: Some(1),
                datatype: Some("http://www.w3.org/2001/XMLSchema#string".to_string()),
                node_kind: None,
            })
        );
        let owner = &shape.properties[1];
        assert_eq!(path_key(&owner.path), OWNER);
        // `sh:minCount 0`: relevant for the purpose, not required.
        assert_eq!(owner.min, Some(0));
        assert!(!owner.required());
        assert_eq!(
            owner.base.as_ref().and_then(|b| b.node_kind.as_deref()),
            Some("http://www.w3.org/ns/shacl#IRI")
        );
    }

    #[test]
    fn labels_come_from_the_profile_then_the_base_then_the_term() {
        let s = store(&[
            (
                BASE,
                &format!("{BASE_TTL}ex:name rdfs:label \"name\"@en , \"naam\"@nl .\n"),
            ),
            (
                PROFILE,
                "shape:Bridge a sh:NodeShape ; sh:name \"Bridge\"@en , \"Brug\"@nl ;\n\
                   sh:property [ sh:path ex:name ; sh:minCount 1 ] ,\n\
                               [ sh:path ex:owner ; sh:minCount 0 ] .\n",
            ),
        ]);
        let r = resolve(&s, PROFILE, &[BASE.to_string()]);
        let graphs = vec![PROFILE.to_string(), BASE.to_string()];
        let entries = |lang: &'static str| {
            class_entries(
                &r,
                &View {
                    store: &s,
                    label_graphs: &graphs,
                    lang,
                    alignment: None,
                },
                false,
            )
        };
        let en = entries("en");
        assert_eq!(en[0].label.as_deref(), Some("Bridge"));
        assert_eq!(en[0].properties[0].label.as_deref(), Some("name"));
        // The base's property shape names the path.
        assert_eq!(en[0].properties[1].label.as_deref(), Some("Owner"));
        let nl = entries("nl");
        assert_eq!(nl[0].label.as_deref(), Some("Brug"));
        assert_eq!(nl[0].properties[0].label.as_deref(), Some("naam"));
        // No Dutch name: the English one stands in.
        assert_eq!(nl[0].properties[1].label.as_deref(), Some("Owner"));
    }

    #[test]
    fn the_rest_of_the_base_shape_is_listed_when_asked_for() {
        let s = store(&[
            (BASE, BASE_TTL),
            (
                PROFILE,
                "shape:Bridge a sh:NodeShape ;\n\
                   sh:property [ sh:path ex:name ; sh:minCount 1 ] ,\n\
                               [ sh:path ex:inspected ; sh:minCount 0 ] .\n",
            ),
        ]);
        let r = resolve(&s, PROFILE, &[BASE.to_string()]);
        let graphs = vec![PROFILE.to_string(), BASE.to_string()];
        let entries = |unasked: bool| {
            class_entries(
                &r,
                &View {
                    store: &s,
                    label_graphs: &graphs,
                    lang: "en",
                    alignment: None,
                },
                unasked,
            )
        };
        // Not asked for: the key is not there at all.
        assert!(entries(false)[0].unasked.is_none());

        let with = entries(true);
        let rest = with[0].unasked.as_ref().expect("asked for");
        // The base lists name and owner; the profile asks for name (and for a
        // path the base does not list, which is no part of the base's rest).
        assert_eq!(rest.len(), 1, "{rest:?}");
        assert_eq!(rest[0].path, OWNER);
        assert_eq!(rest[0].label.as_deref(), Some("Owner"));
        assert_eq!(
            rest[0].base.node_kind.as_deref(),
            Some("http://www.w3.org/ns/shacl#IRI")
        );
        // What the profile asks for is unchanged by it.
        assert_eq!(with[0].properties.len(), 2);
    }

    #[test]
    fn a_shape_the_base_does_not_state_is_a_finding() {
        let r = resolved(
            "shape:Brigde a sh:NodeShape ;\n\
               sh:property [ sh:path ex:name ; sh:minCount 1 ] .\n",
        );
        assert_eq!(codes(&r), vec![(FindingCode::ShapeNotInBase, None)]);
        assert!(r.shapes[0].targets.is_empty());
        // Its paths are not reported one by one on top of that.
        assert!(r.shapes[0].properties[0].base.is_none());
    }

    #[test]
    fn a_path_the_base_shape_does_not_list_is_a_finding() {
        let r = resolved(
            "shape:Bridge a sh:NodeShape ;\n\
               sh:property [ sh:path ex:inspected ; sh:minCount 1 ] .\n",
        );
        assert_eq!(
            codes(&r),
            vec![(
                FindingCode::PathNotInBase,
                Some("http://example.org/def/inspected".to_string())
            )]
        );
        assert!(r.shapes[0].properties[0].base.is_none());
    }

    #[test]
    fn a_cardinality_looser_than_the_bases_is_a_finding() {
        let r = resolved(
            "shape:Bridge a sh:NodeShape ;\n\
               sh:property [ sh:path ex:name ; sh:minCount 0 ; sh:maxCount 3 ] .\n",
        );
        assert_eq!(
            codes(&r),
            vec![
                (FindingCode::MinCountBelowBase, Some(NAME.to_string())),
                (FindingCode::MaxCountAboveBase, Some(NAME.to_string())),
            ]
        );
        let min = &r.findings[0];
        assert_eq!((min.profile, min.base), (Some(0), Some(1)));
        let max = &r.findings[1];
        assert_eq!((max.profile, max.base), (Some(3), Some(1)));
    }

    #[test]
    fn a_target_that_names_no_class_is_class_null_and_a_finding() {
        let s = store(&[
            (
                BASE,
                "shape:Bridge a sh:NodeShape ; sh:targetNode ex:b1 ;\n\
                   sh:property [ sh:path ex:name ] .\n\
                 shape:Part a sh:NodeShape ;\n\
                   sh:property [ sh:path ex:name ] .\n",
            ),
            (
                PROFILE,
                "shape:Bridge a sh:NodeShape ; sh:property [ sh:path ex:name ; sh:minCount 1 ] .\n\
                 shape:Part a sh:NodeShape ; sh:property [ sh:path ex:name ; sh:minCount 1 ] .\n",
            ),
        ]);
        let r = resolve(&s, PROFILE, &[BASE.to_string()]);
        assert_eq!(
            codes(&r),
            vec![
                (FindingCode::NoResolvableTarget, None),
                (FindingCode::NoResolvableTarget, None)
            ]
        );
        assert!(r.findings[0].message.contains("names a class"));
        assert!(r.findings[1].message.contains("no target"));
        assert!(r.shapes.iter().all(|sh| sh.targets.is_empty()));
    }

    #[test]
    fn an_implicit_class_shape_is_its_own_class() {
        let s = store(&[
            (
                BASE,
                "ex:Bridge a rdfs:Class , sh:NodeShape ;\n\
                   sh:property [ sh:path ex:name ] .\n",
            ),
            (
                PROFILE,
                "ex:Bridge a sh:NodeShape ; sh:property [ sh:path ex:name ; sh:minCount 1 ] .\n",
            ),
        ]);
        let r = resolve(&s, PROFILE, &[BASE.to_string()]);
        assert!(r.findings.is_empty(), "{:?}", r.findings);
        assert_eq!(
            r.shapes[0].targets,
            vec![ClassTarget {
                class: "http://example.org/def/Bridge".to_string(),
                predicate: None
            }]
        );
    }

    fn sparql_target(select: &str) -> Vec<ClassTarget> {
        let s = store(&[
            (
                BASE,
                &format!(
                    "shape:Bridge a sh:NodeShape ;\n\
                       sh:target [ a sh:SPARQLTarget ; sh:select \"\"\"{select}\"\"\" ] ;\n\
                       sh:property [ sh:path ex:name ] .\n"
                ),
            ),
            (
                PROFILE,
                "shape:Bridge a sh:NodeShape ; sh:property [ sh:path ex:name ; sh:minCount 1 ] .\n",
            ),
        ]);
        let r = resolve(&s, PROFILE, &[BASE.to_string()]);
        r.shapes[0].targets.clone()
    }

    #[test]
    fn a_sparql_target_of_the_simple_form_names_its_class() {
        assert_eq!(
            sparql_target(
                "SELECT ?this WHERE { ?this <http://example.org/def/kind> \
                 <http://example.org/def/Bridge> }"
            ),
            vec![ClassTarget {
                class: "http://example.org/def/Bridge".to_string(),
                predicate: Some("http://example.org/def/kind".to_string()),
            }]
        );
        // `$this`, DISTINCT, and the path `sh:targetClass` stands for: as a
        // path, and with its two steps spelled out.
        for select in [
            "SELECT DISTINCT $this WHERE { $this \
             <http://www.w3.org/1999/02/22-rdf-syntax-ns#type>/\
             <http://www.w3.org/2000/01/rdf-schema#subClassOf>* \
             <http://example.org/def/Bridge> }",
            "SELECT ?this WHERE { ?this a ?class . \
             ?class <http://www.w3.org/2000/01/rdf-schema#subClassOf>* \
             <http://example.org/def/Bridge> }",
        ] {
            assert_eq!(
                sparql_target(select),
                vec![ClassTarget {
                    class: "http://example.org/def/Bridge".to_string(),
                    predicate: None,
                }],
                "{select}"
            );
        }
    }

    #[test]
    fn any_other_sparql_target_names_no_class() {
        for select in [
            // Two patterns.
            "SELECT ?this WHERE { ?this a <http://example.org/def/Bridge> . \
             ?this <http://example.org/def/open> true }",
            // The class is a variable.
            "SELECT ?this WHERE { ?this a ?c }",
            // A filter.
            "SELECT ?this WHERE { ?this a <http://example.org/def/Bridge> \
             FILTER(isIRI(?this)) }",
            // Another subject.
            "SELECT ?this WHERE { ?x a <http://example.org/def/Bridge> . BIND(?x AS ?this) }",
        ] {
            assert!(sparql_target(select).is_empty(), "{select}");
        }
    }

    #[test]
    fn a_named_property_shape_restated_with_a_cardinality_keeps_the_bases_path() {
        let s = store(&[
            (
                BASE,
                "shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;\n\
                   sh:property shape:Bridge-name .\n\
                 shape:Bridge-name sh:path ex:name ; sh:maxCount 1 .\n",
            ),
            (
                PROFILE,
                "shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;\n\
                   sh:property shape:Bridge-name .\n\
                 shape:Bridge-name sh:minCount 1 .\n",
            ),
        ]);
        let r = resolve(&s, PROFILE, &[BASE.to_string()]);
        assert!(r.findings.is_empty(), "{:?}", r.findings);
        let p = &r.shapes[0].properties[0];
        assert_eq!(path_key(&p.path), NAME);
        assert_eq!((p.min, p.max), (Some(1), None));
        assert_eq!(p.base.as_ref().map(|b| b.max), Some(Some(1)));
    }

    #[test]
    fn a_path_that_is_no_single_predicate_is_given_in_sparql_syntax() {
        let r = resolved(
            "shape:Bridge a sh:NodeShape ;\n\
               sh:property [ sh:path ( ex:part ex:name ) ; sh:minCount 1 ] .\n",
        );
        assert_eq!(
            path_key(&r.shapes[0].properties[0].path),
            "<http://example.org/def/part>/<http://example.org/def/name>"
        );
    }

    #[test]
    fn the_graph_says_its_title_description_and_version() {
        let s = store(&[(
            PROFILE,
            &format!(
                "<{PROFILE}> a owl:Ontology ; dct:title \"Asset list\"@en , \"Objectenlijst\"@nl ;\n\
                   dct:description \"What the asset list needs.\"@en ; owl:versionInfo \"1.2\" .\n"
            ),
        )]);
        let en = metadata(&s, PROFILE, "en");
        assert_eq!(en.title.as_deref(), Some("Asset list"));
        assert_eq!(
            en.description.as_deref(),
            Some("What the asset list needs.")
        );
        assert_eq!(en.version.as_deref(), Some("1.2"));
        assert_eq!(
            metadata(&s, PROFILE, "nl").title.as_deref(),
            Some("Objectenlijst")
        );
    }
}
