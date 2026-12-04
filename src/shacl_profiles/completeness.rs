//! How complete a dataset is for one requirement profile.
//!
//! For each class a profile is about: how many instances the data holds, and
//! for each path the profile asks for, how many of them have it filled. This
//! is a count, not a validation run. It reads the data graphs with index
//! scans (the instances of a class, then every statement of a path, once per
//! data graph), so its cost follows the number of statements it counts and
//! not the number of instances times the number of paths; it runs no query
//! per instance and records nothing.
//!
//! "Filled" follows the profile: an instance has a path filled when it has
//! at least `sh:minCount` values for it, or at least one where the profile
//! sets no minimum or `sh:minCount 0`. An instance misses a required value
//! when it has fewer values than a `sh:minCount` of 1 or more asks for.
//!
//! [`for_instance`] gives the same answer for one node: it reads that node's
//! own statements and not every statement of a path, so its cost does not
//! follow the size of the dataset.

use std::collections::{HashMap, HashSet};

use oxigraph::model::{GraphNameRef, NamedNode, NamedNodeRef, NamedOrBlankNode, Term};
use oxigraph::sparql::QueryResults;
use serde::Serialize;

use super::align;
use super::content::{
    path_key, AlignedTerm, ClassTarget, ProfileShape, Resolved, View, RDFS_SUBCLASS_OF, RDF_TYPE,
};
use crate::shacl::shapes::PropertyPath;
use crate::store::TripleStore;

/// Classes one target is followed through, at most: a hierarchy larger than
/// this is cut, and the count covers what was reached.
const MAX_CLASSES: usize = 100_000;

/// What to count, and which part of the list of instances to give.
pub(crate) struct Request<'a> {
    /// The graphs that hold the instances, and the class hierarchy.
    pub data_graphs: &'a [String],
    /// Only instances of this class in the list.
    pub class: Option<&'a str>,
    /// Only instances that miss this path in the list.
    pub path: Option<&'a str>,
    pub limit: usize,
    pub offset: usize,
}

/// A data property that stood in for a profile's path, and what it filled.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AlignedCount {
    pub term: String,
    pub via: &'static str,
    /// Instances with at least one value for this property.
    pub filled: u64,
}

/// One path of a class, counted.
#[derive(Debug, Clone, Serialize)]
pub struct PropertyCount {
    pub path: String,
    pub label: Option<String>,
    pub min: Option<u64>,
    pub required: bool,
    /// Instances with the path filled. `null`: the class is not known, so
    /// nothing was counted.
    pub filled: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub aligned: Vec<AlignedCount>,
}

/// One class of the profile, counted.
#[derive(Debug, Clone, Serialize)]
pub struct ClassCount {
    pub class: Option<String>,
    pub shape: String,
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub class_predicate: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub aligned: Vec<AlignedTerm>,
    /// Instances of the class in the data. `null`: the shape's target names
    /// no class, so nothing was counted.
    pub instances: Option<u64>,
    /// Instances that miss no required value.
    pub complete: Option<u64>,
    pub properties: Vec<PropertyCount>,
}

/// An instance that misses a required value.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct MissingItem {
    pub instance: String,
    pub class: String,
    pub shape: String,
    /// The required paths it has too few values for.
    pub paths: Vec<String>,
}

/// The instances that miss a required value, a page of them.
#[derive(Debug, Clone, Serialize)]
pub struct Missing {
    /// How many there are under the filters given, whatever the page.
    pub total: u64,
    pub limit: usize,
    pub offset: usize,
    pub items: Vec<MissingItem>,
}

/// A profile's classes counted, and the instances that miss a required value.
#[derive(Debug, Clone, Serialize)]
pub struct Completeness {
    pub classes: Vec<ClassCount>,
    pub missing: Missing,
}

/// One path of a class, for one instance.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct InstanceProperty {
    pub path: String,
    pub label: Option<String>,
    pub min: Option<u64>,
    pub required: bool,
    /// The instance has the path filled, as the counts read "filled".
    pub filled: bool,
}

/// One class of a profile the instance belongs to.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct InstanceClass {
    pub class: String,
    pub shape: String,
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub class_predicate: Option<String>,
    /// The instance misses no required value of this class.
    pub complete: bool,
    pub properties: Vec<InstanceProperty>,
}

/// What a class is counted over.
struct Over<'a> {
    /// The graphs that hold the instances.
    graphs: &'a [NamedNode],
    /// Count this node only: its statements are read by subject, and not
    /// every statement of a path.
    only: Option<&'a NamedOrBlankNode>,
}

/// The data graphs that say anything of a class hierarchy at all: the only
/// ones a subclass is looked for in.
fn hierarchy_graphs<'a>(store: &TripleStore, graphs: &'a [NamedNode]) -> Vec<&'a NamedNode> {
    graphs
        .iter()
        .filter(|g| {
            store
                .store()
                .quads_for_pattern(
                    None,
                    Some(NamedNodeRef::new_unchecked(RDFS_SUBCLASS_OF)),
                    None,
                    Some(GraphNameRef::NamedNode(g.as_ref())),
                )
                .next()
                .is_some()
        })
        .collect()
}

/// Count `resolved` over the data graphs of `request`.
pub(crate) fn count(
    store: &TripleStore,
    resolved: &Resolved,
    view: &View<'_>,
    request: &Request<'_>,
) -> Result<Completeness, String> {
    let graphs: Vec<NamedNode> = request
        .data_graphs
        .iter()
        .filter_map(|g| NamedNode::new(g.as_str()).ok())
        .collect();
    let hierarchy = hierarchy_graphs(store, &graphs);

    let mut classes: Vec<ClassCount> = Vec::new();
    let mut missing = Missing {
        total: 0,
        limit: request.limit,
        offset: request.offset,
        items: Vec::new(),
    };
    for shape in &resolved.shapes {
        if shape.targets.is_empty() {
            classes.push(uncounted(shape, view));
            continue;
        }
        for target in &shape.targets {
            let counted = count_class(store, shape, target, view, &graphs, &hierarchy)?;
            let listed = request.class.is_none_or(|c| c == target.class);
            if listed {
                for (instance, paths) in counted.incomplete {
                    if request.path.is_some_and(|p| !paths.iter().any(|m| m == p)) {
                        continue;
                    }
                    missing.total += 1;
                    if missing.total as usize > request.offset
                        && missing.items.len() < request.limit
                    {
                        missing.items.push(MissingItem {
                            instance,
                            class: target.class.clone(),
                            shape: shape.shape.clone(),
                            paths,
                        });
                    }
                }
            }
            classes.push(counted.class);
        }
    }
    Ok(Completeness { classes, missing })
}

/// How `instance` stands against `resolved`: one entry for each class of the
/// profile it belongs to, by the membership [`count`] counts with (its
/// `rdf:type` and every class that is a subclass of, an aligned class, or
/// the predicate a SPARQL target names). Empty: the profile is not about it.
pub(crate) fn for_instance(
    store: &TripleStore,
    resolved: &Resolved,
    view: &View<'_>,
    data_graphs: &[String],
    instance: &NamedOrBlankNode,
) -> Result<Vec<InstanceClass>, String> {
    let graphs: Vec<NamedNode> = data_graphs
        .iter()
        .filter_map(|g| NamedNode::new(g.as_str()).ok())
        .collect();
    let hierarchy = hierarchy_graphs(store, &graphs);
    let own = classes_of(store, instance, &graphs, &hierarchy);
    let over = Over {
        graphs: &graphs,
        only: Some(instance),
    };

    let mut out = Vec::new();
    for shape in &resolved.shapes {
        for target in &shape.targets {
            let aligned = view.aligned_classes(&target.class);
            let named = std::iter::once(target.class.as_str())
                .chain(aligned.iter().map(|a| a.term.as_str()))
                .filter_map(|c| NamedNode::new(c).ok());
            let member = match target.predicate.as_deref() {
                None => named.map(NamedOrBlankNode::from).any(|c| own.contains(&c)),
                Some(p) => match NamedNode::new(p) {
                    Ok(p) => named.into_iter().any(|c| {
                        graphs.iter().any(|g| {
                            store
                                .store()
                                .quads_for_pattern(
                                    Some(instance.as_ref()),
                                    Some(p.as_ref()),
                                    Some(c.as_ref().into()),
                                    Some(GraphNameRef::NamedNode(g.as_ref())),
                                )
                                .next()
                                .is_some()
                        })
                    }),
                    Err(_) => false,
                },
            };
            if !member {
                continue;
            }
            let counted = count_members(
                store,
                shape,
                target,
                view,
                &over,
                vec![instance.clone()],
                aligned,
            )?;
            out.push(InstanceClass {
                class: target.class.clone(),
                shape: shape.shape.clone(),
                label: counted.class.label,
                class_predicate: target.predicate.clone(),
                complete: counted.incomplete.is_empty(),
                properties: counted
                    .class
                    .properties
                    .into_iter()
                    .map(|p| InstanceProperty {
                        path: p.path,
                        label: p.label,
                        min: p.min,
                        required: p.required,
                        filled: p.filled == Some(1),
                    })
                    .collect(),
            });
        }
    }
    Ok(out)
}

/// The classes `instance` is typed with in `graphs`, and everything those
/// are `rdfs:subClassOf` in `hierarchy`, followed all the way up: the same
/// relation [`with_subclasses`] follows down.
fn classes_of(
    store: &TripleStore,
    instance: &NamedOrBlankNode,
    graphs: &[NamedNode],
    hierarchy: &[&NamedNode],
) -> HashSet<NamedOrBlankNode> {
    fn class(term: Term) -> Option<NamedOrBlankNode> {
        match term {
            Term::NamedNode(n) => Some(n.into()),
            Term::BlankNode(b) => Some(b.into()),
            _ => None,
        }
    }
    let mut out: Vec<NamedOrBlankNode> = Vec::new();
    let mut seen: HashSet<NamedOrBlankNode> = HashSet::new();
    for g in graphs {
        for q in store
            .store()
            .quads_for_pattern(
                Some(instance.as_ref()),
                Some(NamedNodeRef::new_unchecked(RDF_TYPE)),
                None,
                Some(GraphNameRef::NamedNode(g.as_ref())),
            )
            .flatten()
        {
            if let Some(c) = class(q.object) {
                if seen.insert(c.clone()) {
                    out.push(c);
                }
            }
        }
    }
    let sub_class_of = NamedNodeRef::new_unchecked(RDFS_SUBCLASS_OF);
    let mut next = 0;
    while next < out.len() && out.len() < MAX_CLASSES {
        let from = out[next].clone();
        next += 1;
        for g in hierarchy {
            for q in store
                .store()
                .quads_for_pattern(
                    Some(from.as_ref()),
                    Some(sub_class_of),
                    None,
                    Some(GraphNameRef::NamedNode(g.as_ref())),
                )
                .flatten()
            {
                if let Some(c) = class(q.object) {
                    if seen.insert(c.clone()) {
                        out.push(c);
                    }
                }
            }
        }
    }
    seen
}

/// A shape whose target names no class: listed, not counted.
fn uncounted(shape: &ProfileShape, view: &View<'_>) -> ClassCount {
    ClassCount {
        class: None,
        shape: shape.shape.clone(),
        label: view.class_label(shape, None),
        class_predicate: None,
        aligned: Vec::new(),
        instances: None,
        complete: None,
        properties: shape
            .properties
            .iter()
            .map(|p| PropertyCount {
                path: path_key(&p.path),
                label: view.property_label(p),
                min: p.min,
                required: p.required(),
                filled: None,
                aligned: Vec::new(),
            })
            .collect(),
    }
}

struct Counted {
    class: ClassCount,
    /// The instances that miss a required value, in instance order, each
    /// with the paths it misses.
    incomplete: Vec<(String, Vec<String>)>,
}

fn count_class(
    store: &TripleStore,
    shape: &ProfileShape,
    target: &ClassTarget,
    view: &View<'_>,
    graphs: &[NamedNode],
    hierarchy: &[&NamedNode],
) -> Result<Counted, String> {
    let aligned_classes = view.aligned_classes(&target.class);
    let mut named: Vec<String> = vec![target.class.clone()];
    named.extend(aligned_classes.iter().map(|a| a.term.clone()));
    let instances = members(
        store,
        target.predicate.as_deref(),
        &named,
        graphs,
        hierarchy,
    );
    let over = Over { graphs, only: None };
    count_members(
        store,
        shape,
        target,
        view,
        &over,
        instances,
        aligned_classes,
    )
}

/// Count the paths of `shape` over `instances`, the members of `target`.
fn count_members(
    store: &TripleStore,
    shape: &ProfileShape,
    target: &ClassTarget,
    view: &View<'_>,
    over: &Over<'_>,
    instances: Vec<NamedOrBlankNode>,
    aligned_classes: Vec<AlignedTerm>,
) -> Result<Counted, String> {
    let index: HashMap<&NamedOrBlankNode, u32> = instances
        .iter()
        .enumerate()
        .map(|(i, n)| (n, i as u32))
        .collect();

    // (instance, property) for every required value that is missing.
    let mut gaps: Vec<(u32, u16)> = Vec::new();
    let mut properties: Vec<PropertyCount> = Vec::with_capacity(shape.properties.len());
    for (pi, property) in shape.properties.iter().enumerate() {
        let min = property.min.unwrap_or(0);
        let need = min.max(1);
        // More than one value is asked for: the same value in two graphs, or
        // under two aligned properties, is one value.
        let mut distinct: Option<HashSet<(u32, Term)>> = (need > 1).then(HashSet::new);
        let mut values = vec![0u32; instances.len()];
        let mut aligned: Vec<AlignedCount> = Vec::new();
        match &property.path {
            PropertyPath::Predicate(p) => {
                add_values(store, p, over, &index, &mut values, &mut distinct);
                for a in view.aligned_properties(&property.path) {
                    let mut own = vec![0u32; instances.len()];
                    add_values(store, &a.term, over, &index, &mut own, &mut None);
                    aligned.push(AlignedCount {
                        filled: own.iter().filter(|&&c| c > 0).count() as u64,
                        term: a.term.clone(),
                        via: a.via,
                    });
                    add_values(store, &a.term, over, &index, &mut values, &mut distinct);
                }
            }
            path => add_path_values(store, path, over, &index, &mut values)?,
        }
        let filled = values.iter().filter(|&&c| u64::from(c) >= need).count() as u64;
        if min >= 1 {
            for (i, &c) in values.iter().enumerate() {
                if u64::from(c) < min {
                    gaps.push((i as u32, pi as u16));
                }
            }
        }
        properties.push(PropertyCount {
            path: path_key(&property.path),
            label: view.property_label(property),
            min: property.min,
            required: property.required(),
            filled: Some(filled),
            aligned,
        });
    }

    gaps.sort_unstable();
    let mut incomplete: Vec<(String, Vec<String>)> = Vec::new();
    let mut last: Option<u32> = None;
    for (i, pi) in gaps {
        let path = path_key(&shape.properties[pi as usize].path);
        if last == Some(i) {
            if let Some((_, paths)) = incomplete.last_mut() {
                paths.push(path);
            }
        } else {
            let instance = match &instances[i as usize] {
                NamedOrBlankNode::NamedNode(n) => n.as_str().to_string(),
                NamedOrBlankNode::BlankNode(b) => format!("_:{}", b.as_str()),
            };
            incomplete.push((instance, vec![path]));
            last = Some(i);
        }
    }

    Ok(Counted {
        class: ClassCount {
            class: Some(target.class.clone()),
            shape: shape.shape.clone(),
            label: view.class_label(shape, Some(&target.class)),
            class_predicate: target.predicate.clone(),
            aligned: aligned_classes,
            instances: Some(instances.len() as u64),
            complete: Some((instances.len() - incomplete.len()) as u64),
            properties,
        },
        incomplete,
    })
}

/// The instances of `classes`, sorted: by `rdf:type`, subclasses included
/// (`predicate` is `None`), or the subjects of `predicate <class>`.
fn members(
    store: &TripleStore,
    predicate: Option<&str>,
    classes: &[String],
    graphs: &[NamedNode],
    hierarchy: &[&NamedNode],
) -> Vec<NamedOrBlankNode> {
    let named: Vec<NamedOrBlankNode> = classes
        .iter()
        .filter_map(|c| NamedNode::new(c.as_str()).ok())
        .map(NamedOrBlankNode::from)
        .collect();
    let (link, of): (NamedNode, Vec<NamedOrBlankNode>) = match predicate {
        None => (
            NamedNode::new_unchecked(RDF_TYPE),
            with_subclasses(store, named, hierarchy),
        ),
        Some(p) => match NamedNode::new(p) {
            Ok(p) => (p, named),
            Err(_) => return Vec::new(),
        },
    };
    let mut found: HashSet<NamedOrBlankNode> = HashSet::new();
    for class in &of {
        for g in graphs {
            for q in store
                .store()
                .quads_for_pattern(
                    None,
                    Some(link.as_ref()),
                    Some(class.as_ref().into()),
                    Some(GraphNameRef::NamedNode(g.as_ref())),
                )
                .flatten()
            {
                found.insert(q.subject);
            }
        }
    }
    let mut out: Vec<NamedOrBlankNode> = found.into_iter().collect();
    out.sort_unstable_by(|a, b| sort_key(a).cmp(&sort_key(b)));
    out
}

/// IRIs first, by IRI; then blank nodes, by label.
fn sort_key(node: &NamedOrBlankNode) -> (bool, &str) {
    match node {
        NamedOrBlankNode::NamedNode(n) => (false, n.as_str()),
        NamedOrBlankNode::BlankNode(b) => (true, b.as_str()),
    }
}

/// `classes` and everything `rdfs:subClassOf` them in `hierarchy`, followed
/// all the way down.
fn with_subclasses(
    store: &TripleStore,
    classes: Vec<NamedOrBlankNode>,
    hierarchy: &[&NamedNode],
) -> Vec<NamedOrBlankNode> {
    let mut out = classes;
    let mut seen: HashSet<NamedOrBlankNode> = out.iter().cloned().collect();
    let sub_class_of = NamedNodeRef::new_unchecked(RDFS_SUBCLASS_OF);
    let mut next = 0;
    while next < out.len() && out.len() < MAX_CLASSES {
        let class = out[next].clone();
        next += 1;
        for g in hierarchy {
            for q in store
                .store()
                .quads_for_pattern(
                    None,
                    Some(sub_class_of),
                    Some(class.as_ref().into()),
                    Some(GraphNameRef::NamedNode(g.as_ref())),
                )
                .flatten()
            {
                if seen.insert(q.subject.clone()) {
                    out.push(q.subject);
                }
            }
        }
    }
    out
}

/// Add one to `values[i]` for every value instance `i` has for `predicate`
/// in the graphs of `over`: every statement, or every distinct value when
/// `distinct` keeps track.
fn add_values(
    store: &TripleStore,
    predicate: &str,
    over: &Over<'_>,
    index: &HashMap<&NamedOrBlankNode, u32>,
    values: &mut [u32],
    distinct: &mut Option<HashSet<(u32, Term)>>,
) {
    let Ok(p) = NamedNodeRef::new(predicate) else {
        return;
    };
    for g in over.graphs {
        for q in store
            .store()
            .quads_for_pattern(
                over.only.map(|n| n.as_ref()),
                Some(p),
                None,
                Some(GraphNameRef::NamedNode(g.as_ref())),
            )
            .flatten()
        {
            let Some(&i) = index.get(&q.subject) else {
                continue;
            };
            if let Some(seen) = distinct {
                if !seen.insert((i, q.object)) {
                    continue;
                }
            }
            values[i as usize] = values[i as usize].saturating_add(1);
        }
    }
}

/// The same for a path that is no single predicate: one aggregate query
/// over the data graphs gives every node's number of distinct values. For
/// one node that has an IRI the query is bound to it; a blank node cannot be
/// named in a query, so it is picked out of the answer for every node.
fn add_path_values(
    store: &TripleStore,
    path: &PropertyPath,
    over: &Over<'_>,
    index: &HashMap<&NamedOrBlankNode, u32>,
    values: &mut [u32],
) -> Result<(), String> {
    let scope: Vec<String> = over.graphs.iter().map(|g| g.as_str().to_string()).collect();
    let bound = match over.only {
        Some(NamedOrBlankNode::NamedNode(n)) => format!("VALUES ?i {{ {n} }} "),
        _ => String::new(),
    };
    let query = format!(
        "SELECT ?i (COUNT(DISTINCT ?v) AS ?n) WHERE {{ {bound}?i {} ?v }} GROUP BY ?i",
        path.to_sparql()
    );
    let QueryResults::Solutions(solutions) = store
        .query_scoped(&query, &scope)
        .map_err(|e| format!("counting the values of {}: {e}", path.to_sparql()))?
    else {
        return Ok(());
    };
    for solution in solutions {
        let solution =
            solution.map_err(|e| format!("counting the values of {}: {e}", path.to_sparql()))?;
        let node: NamedOrBlankNode = match solution.get("i") {
            Some(Term::NamedNode(n)) => n.clone().into(),
            Some(Term::BlankNode(b)) => b.clone().into(),
            _ => continue,
        };
        let Some(&i) = index.get(&node) else {
            continue;
        };
        let n = match solution.get("n") {
            Some(Term::Literal(l)) => l.value().parse::<u32>().unwrap_or(u32::MAX),
            _ => 0,
        };
        values[i as usize] = values[i as usize].saturating_add(n);
    }
    Ok(())
}

/// The graphs of `candidates` that link a term with one of the alignment
/// links at all: asking for alignment costs nothing where none is stated.
pub(crate) fn alignment_graphs(store: &TripleStore, candidates: &[String]) -> Vec<String> {
    candidates
        .iter()
        .filter(|g| {
            let Ok(g) = NamedNodeRef::new(g.as_str()) else {
                return false;
            };
            align::PROPERTY_LINKS
                .iter()
                .chain(align::CLASS_LINKS.iter())
                .any(|(link, _)| {
                    store
                        .store()
                        .quads_for_pattern(
                            None,
                            Some(NamedNodeRef::new_unchecked(link)),
                            None,
                            Some(GraphNameRef::NamedNode(g)),
                        )
                        .next()
                        .is_some()
                })
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::content::resolve;
    use super::*;

    const BASE: &str = "http://example.org/shapes/base";
    const PROFILE: &str = "http://example.org/shapes/profile/asset-list";
    const DATA: &str = "http://example.org/data";
    const MORE: &str = "http://example.org/data/more";
    const MODEL: &str = "http://example.org/model";

    const PREFIXES: &str = "@prefix sh: <http://www.w3.org/ns/shacl#> .\n\
        @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
        @prefix skos: <http://www.w3.org/2004/02/skos/core#> .\n\
        @prefix ex: <http://example.org/def/> .\n\
        @prefix local: <http://example.org/local/> .\n\
        @prefix id: <http://example.org/id/> .\n\
        @prefix shape: <http://example.org/shapes/base#> .\n";

    const NAME: &str = "http://example.org/def/name";
    const OWNER: &str = "http://example.org/def/owner";
    const BRIDGE: &str = "http://example.org/def/Bridge";

    const BASE_TTL: &str = "shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;\n\
          sh:property [ sh:path ex:name ] , [ sh:path ex:owner ] , [ sh:path ex:span ] .\n";

    /// The asset list: a name is required, an owner is wanted.
    const PROFILE_TTL: &str = "shape:Bridge a sh:NodeShape ;\n\
          sh:property [ sh:path ex:name ; sh:minCount 1 ] ,\n\
                      [ sh:path ex:owner ; sh:minCount 0 ] .\n";

    /// Four bridges: `north` has both, `south` neither, `east` a name only,
    /// and `west`, a footbridge, an owner only.
    const DATA_TTL: &str = "id:north a ex:Bridge ; ex:name \"North\" ; ex:owner id:city .\n\
          id:south a ex:Bridge .\n\
          id:east a ex:Bridge ; ex:name \"East\" , \"Eastern\" .\n\
          id:west a ex:Footbridge ; ex:owner id:city .\n\
          ex:Footbridge rdfs:subClassOf ex:Bridge .\n\
          id:lamp a ex:Lamp ; ex:name \"Lamp\" .\n";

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

    struct Run<'a> {
        data: &'a [&'a str],
        alignment: Option<&'a [&'a str]>,
        class: Option<&'a str>,
        path: Option<&'a str>,
        limit: usize,
        offset: usize,
    }

    impl Default for Run<'_> {
        fn default() -> Self {
            Run {
                data: &[DATA],
                alignment: None,
                class: None,
                path: None,
                limit: 50,
                offset: 0,
            }
        }
    }

    fn run(s: &TripleStore, r: Run<'_>) -> Completeness {
        let resolved = resolve(s, PROFILE, &[BASE.to_string()]);
        let data: Vec<String> = r.data.iter().map(|g| g.to_string()).collect();
        let alignment: Option<Vec<String>> = r
            .alignment
            .map(|graphs| graphs.iter().map(|g| g.to_string()).collect());
        count(
            s,
            &resolved,
            &View {
                store: s,
                label_graphs: &[],
                lang: "en",
                alignment: alignment.as_deref(),
            },
            &Request {
                data_graphs: &data,
                class: r.class,
                path: r.path,
                limit: r.limit,
                offset: r.offset,
            },
        )
        .unwrap()
    }

    fn filled(c: &ClassCount, path: &str) -> Option<u64> {
        c.properties
            .iter()
            .find(|p| p.path == path)
            .unwrap_or_else(|| panic!("a count for {path}"))
            .filled
    }

    fn missing(c: &Completeness) -> Vec<(&str, Vec<&str>)> {
        c.missing
            .items
            .iter()
            .map(|m| {
                (
                    m.instance.as_str(),
                    m.paths.iter().map(String::as_str).collect(),
                )
            })
            .collect()
    }

    #[test]
    fn instances_and_filled_paths_are_counted_subclasses_included() {
        let s = store(&[(BASE, BASE_TTL), (PROFILE, PROFILE_TTL), (DATA, DATA_TTL)]);
        let c = run(&s, Run::default());
        let [bridge] = c.classes.as_slice() else {
            panic!("one class: {:?}", c.classes);
        };
        assert_eq!(bridge.class.as_deref(), Some(BRIDGE));
        // The footbridge is a bridge; the lamp is not.
        assert_eq!(bridge.instances, Some(4));
        assert_eq!(filled(bridge, NAME), Some(2));
        // An optional entry is filled by one value.
        assert_eq!(filled(bridge, OWNER), Some(2));
        // Only a required path can be missed.
        assert_eq!(bridge.complete, Some(2));
        assert_eq!(c.missing.total, 2);
        assert_eq!(
            missing(&c),
            vec![
                ("http://example.org/id/south", vec![NAME]),
                ("http://example.org/id/west", vec![NAME]),
            ]
        );
    }

    #[test]
    fn the_list_is_paged_and_keeps_its_total() {
        let s = store(&[(BASE, BASE_TTL), (PROFILE, PROFILE_TTL), (DATA, DATA_TTL)]);
        let first = run(
            &s,
            Run {
                limit: 1,
                ..Run::default()
            },
        );
        assert_eq!(first.missing.total, 2);
        assert_eq!(
            missing(&first),
            vec![("http://example.org/id/south", vec![NAME])]
        );
        let second = run(
            &s,
            Run {
                limit: 1,
                offset: 1,
                ..Run::default()
            },
        );
        assert_eq!(second.missing.total, 2);
        assert_eq!(
            missing(&second),
            vec![("http://example.org/id/west", vec![NAME])]
        );
    }

    #[test]
    fn the_list_is_filtered_by_class_and_by_path() {
        let s = store(&[
            (
                BASE,
                "shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;\n\
                   sh:property [ sh:path ex:name ] , [ sh:path ex:owner ] .\n\
                 shape:Sensor a sh:NodeShape ; sh:targetClass ex:Sensor ;\n\
                   sh:property [ sh:path ex:name ] .\n",
            ),
            (
                PROFILE,
                "shape:Bridge a sh:NodeShape ;\n\
                   sh:property [ sh:path ex:name ; sh:minCount 1 ] ,\n\
                               [ sh:path ex:owner ; sh:minCount 1 ] .\n\
                 shape:Sensor a sh:NodeShape ;\n\
                   sh:property [ sh:path ex:name ; sh:minCount 1 ] .\n",
            ),
            (
                DATA,
                "id:north a ex:Bridge ; ex:name \"North\" .\n\
                 id:south a ex:Bridge .\n\
                 id:s1 a ex:Sensor .\n",
            ),
        ]);
        let all = run(&s, Run::default());
        assert_eq!(all.missing.total, 3);
        assert_eq!(
            missing(&all),
            vec![
                ("http://example.org/id/north", vec![OWNER]),
                ("http://example.org/id/south", vec![NAME, OWNER]),
                ("http://example.org/id/s1", vec![NAME]),
            ]
        );
        let sensors = run(
            &s,
            Run {
                class: Some("http://example.org/def/Sensor"),
                ..Run::default()
            },
        );
        assert_eq!(
            missing(&sensors),
            vec![("http://example.org/id/s1", vec![NAME])]
        );
        // Every instance that misses the name, with everything it misses.
        let nameless = run(
            &s,
            Run {
                path: Some(NAME),
                ..Run::default()
            },
        );
        assert_eq!(nameless.missing.total, 2);
        assert_eq!(
            missing(&nameless),
            vec![
                ("http://example.org/id/south", vec![NAME, OWNER]),
                ("http://example.org/id/s1", vec![NAME]),
            ]
        );
        // The counts are of the whole profile, whatever the list is cut to.
        assert_eq!(sensors.classes.len(), 2);
    }

    #[test]
    fn a_minimum_above_one_counts_distinct_values_across_graphs() {
        let s = store(&[
            (BASE, BASE_TTL),
            (
                PROFILE,
                "shape:Bridge a sh:NodeShape ;\n\
                   sh:property [ sh:path ex:span ; sh:minCount 2 ] .\n",
            ),
            (
                DATA,
                "id:north a ex:Bridge ; ex:span id:a , id:b .\n\
                 id:south a ex:Bridge ; ex:span id:a .\n",
            ),
            // The same statement again, in a second graph: still one value.
            (MORE, "id:south ex:span id:a .\n"),
        ]);
        let c = run(
            &s,
            Run {
                data: &[DATA, MORE],
                ..Run::default()
            },
        );
        let span = "http://example.org/def/span";
        assert_eq!(filled(&c.classes[0], span), Some(1));
        assert_eq!(
            missing(&c),
            vec![("http://example.org/id/south", vec![span])]
        );
    }

    #[test]
    fn a_path_that_is_no_single_predicate_is_counted_too() {
        let s = store(&[
            (
                BASE,
                "shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;\n\
                   sh:property [ sh:path ( ex:part ex:name ) ] .\n",
            ),
            (
                PROFILE,
                "shape:Bridge a sh:NodeShape ;\n\
                   sh:property [ sh:path ( ex:part ex:name ) ; sh:minCount 1 ] .\n",
            ),
            (
                DATA,
                "id:north a ex:Bridge ; ex:part id:deck .\n\
                 id:deck ex:name \"Deck\" .\n\
                 id:south a ex:Bridge ; ex:part id:pier .\n",
            ),
        ]);
        let c = run(&s, Run::default());
        let path = "<http://example.org/def/part>/<http://example.org/def/name>";
        assert_eq!(filled(&c.classes[0], path), Some(1));
        assert_eq!(
            missing(&c),
            vec![("http://example.org/id/south", vec![path])]
        );
    }

    #[test]
    fn a_shape_whose_target_names_no_class_is_listed_and_not_counted() {
        let s = store(&[
            (
                BASE,
                "shape:Bridge a sh:NodeShape ; sh:targetNode id:north ;\n\
                   sh:property [ sh:path ex:name ] .\n",
            ),
            (PROFILE, PROFILE_TTL),
            (DATA, DATA_TTL),
        ]);
        let c = run(&s, Run::default());
        let [bridge] = c.classes.as_slice() else {
            panic!("one class: {:?}", c.classes);
        };
        assert_eq!(bridge.class, None);
        assert_eq!(bridge.instances, None);
        assert_eq!(filled(bridge, NAME), None);
        assert_eq!(c.missing.total, 0);
    }

    #[test]
    fn a_sparql_target_counts_the_nodes_it_names() {
        let s = store(&[
            (
                BASE,
                "shape:Bridge a sh:NodeShape ;\n\
                   sh:target [ a sh:SPARQLTarget ; sh:select \"\"\"SELECT ?this WHERE {\n\
                     ?this <http://example.org/def/kind> <http://example.org/def/Bridge> }\"\"\" ] ;\n\
                   sh:property [ sh:path ex:name ] , [ sh:path ex:owner ] .\n",
            ),
            (PROFILE, PROFILE_TTL),
            (
                DATA,
                "id:north ex:kind ex:Bridge ; ex:name \"North\" .\n\
                 id:south ex:kind ex:Bridge .\n\
                 id:east a ex:Bridge .\n",
            ),
        ]);
        let c = run(&s, Run::default());
        let bridge = &c.classes[0];
        assert_eq!(
            bridge.class_predicate.as_deref(),
            Some("http://example.org/def/kind")
        );
        // `east` is typed a bridge, which is not what the target selects.
        assert_eq!(bridge.instances, Some(2));
        assert_eq!(filled(bridge, NAME), Some(1));
    }

    #[test]
    fn aligned_terms_stand_in_only_when_asked_for_and_are_named() {
        let s = store(&[
            (BASE, BASE_TTL),
            (PROFILE, PROFILE_TTL),
            (
                MODEL,
                "local:naam skos:closeMatch ex:name .\n\
                 local:Brug skos:exactMatch ex:Bridge .\n\
                 local:titel skos:relatedMatch ex:name .\n",
            ),
            (
                DATA,
                "id:north a ex:Bridge ; ex:name \"North\" .\n\
                 id:south a ex:Bridge ; local:naam \"Zuid\" .\n\
                 id:east a local:Brug ; local:naam \"Oost\" .\n\
                 id:west a local:Brug ; local:titel \"West\" .\n",
            ),
        ]);
        let plain = run(&s, Run::default());
        assert_eq!(plain.classes[0].instances, Some(2));
        assert_eq!(filled(&plain.classes[0], NAME), Some(1));
        assert!(plain.classes[0].aligned.is_empty());

        let aligned = run(
            &s,
            Run {
                alignment: Some(&[MODEL]),
                ..Run::default()
            },
        );
        let bridge = &aligned.classes[0];
        assert_eq!(bridge.instances, Some(4));
        assert_eq!(
            bridge.aligned,
            vec![AlignedTerm {
                term: "http://example.org/local/Brug".to_string(),
                via: "skos:exactMatch",
            }]
        );
        assert_eq!(filled(bridge, NAME), Some(3));
        let name = bridge.properties.iter().find(|p| p.path == NAME).unwrap();
        assert_eq!(
            name.aligned,
            vec![AlignedCount {
                term: "http://example.org/local/naam".to_string(),
                via: "skos:closeMatch",
                filled: 2,
            }]
        );
        // A related term is another term: `west` still misses its name.
        assert_eq!(
            missing(&aligned),
            vec![("http://example.org/id/west", vec![NAME])]
        );
    }

    /// `for_instance` for one node of the `id:` namespace, alignment off.
    fn one(s: &TripleStore, local: &str) -> Vec<InstanceClass> {
        one_with(s, local, None)
    }

    fn one_with(s: &TripleStore, local: &str, alignment: Option<&[&str]>) -> Vec<InstanceClass> {
        let resolved = resolve(s, PROFILE, &[BASE.to_string()]);
        let alignment: Option<Vec<String>> =
            alignment.map(|graphs| graphs.iter().map(|g| g.to_string()).collect());
        let node: NamedOrBlankNode = NamedNode::new(format!("http://example.org/id/{local}"))
            .unwrap()
            .into();
        for_instance(
            s,
            &resolved,
            &View {
                store: s,
                label_graphs: &[],
                lang: "en",
                alignment: alignment.as_deref(),
            },
            &[DATA.to_string()],
            &node,
        )
        .unwrap()
    }

    fn missed(classes: &[InstanceClass]) -> Vec<&str> {
        classes
            .iter()
            .flat_map(|c| &c.properties)
            .filter(|p| p.required && !p.filled)
            .map(|p| p.path.as_str())
            .collect()
    }

    #[test]
    fn one_instance_reads_as_the_counts_do() {
        let s = store(&[(BASE, BASE_TTL), (PROFILE, PROFILE_TTL), (DATA, DATA_TTL)]);

        let north = one(&s, "north");
        let [bridge] = north.as_slice() else {
            panic!("one class: {north:?}");
        };
        assert_eq!(bridge.class, BRIDGE);
        assert!(bridge.complete);
        assert!(bridge.properties.iter().all(|p| p.filled));

        // No name: the required path is missed, the wanted one is only empty.
        let south = one(&s, "south");
        assert!(!south[0].complete);
        assert_eq!(missed(&south), vec![NAME]);
        let owner = south[0]
            .properties
            .iter()
            .find(|p| p.path == OWNER)
            .unwrap();
        assert!(!owner.required && !owner.filled);

        // A footbridge is a bridge: the profile is about it too.
        let west = one(&s, "west");
        assert_eq!(west.len(), 1);
        assert_eq!(missed(&west), vec![NAME]);

        // The profile says nothing of a lamp, or of a node the data lacks.
        assert!(one(&s, "lamp").is_empty());
        assert!(one(&s, "nowhere").is_empty());

        // Every instance the counts call incomplete, and no other.
        let counted = run(&s, Run::default());
        for local in ["north", "south", "east", "west"] {
            let iri = format!("http://example.org/id/{local}");
            let listed = counted.missing.items.iter().any(|m| m.instance == iri);
            assert_eq!(!one(&s, local)[0].complete, listed, "{local}");
        }
    }

    #[test]
    fn one_instance_follows_a_path_a_sparql_target_and_alignment() {
        // A path that is no single predicate.
        let s = store(&[
            (
                BASE,
                "shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;\n\
                   sh:property [ sh:path ( ex:part ex:name ) ] .\n",
            ),
            (
                PROFILE,
                "shape:Bridge a sh:NodeShape ;\n\
                   sh:property [ sh:path ( ex:part ex:name ) ; sh:minCount 1 ] .\n",
            ),
            (
                DATA,
                "id:north a ex:Bridge ; ex:part id:deck .\n\
                 id:deck ex:name \"Deck\" .\n\
                 id:south a ex:Bridge ; ex:part id:pier .\n",
            ),
        ]);
        assert!(one(&s, "north")[0].complete);
        assert_eq!(
            missed(&one(&s, "south")),
            vec!["<http://example.org/def/part>/<http://example.org/def/name>"]
        );

        // A SPARQL target: membership is the predicate it names, not the type.
        let s = store(&[
            (
                BASE,
                "shape:Bridge a sh:NodeShape ;\n\
                   sh:target [ a sh:SPARQLTarget ; sh:select \"\"\"SELECT ?this WHERE {\n\
                     ?this <http://example.org/def/kind> <http://example.org/def/Bridge> }\"\"\" ] ;\n\
                   sh:property [ sh:path ex:name ] , [ sh:path ex:owner ] .\n",
            ),
            (PROFILE, PROFILE_TTL),
            (
                DATA,
                "id:north ex:kind ex:Bridge ; ex:name \"North\" .\n\
                 id:south ex:kind ex:Bridge .\n\
                 id:east a ex:Bridge .\n",
            ),
        ]);
        assert!(one(&s, "north")[0].complete);
        assert_eq!(missed(&one(&s, "south")), vec![NAME]);
        assert!(one(&s, "east").is_empty());

        // Alignment: only when asked for.
        let s = store(&[
            (BASE, BASE_TTL),
            (PROFILE, PROFILE_TTL),
            (
                MODEL,
                "local:Brug skos:exactMatch ex:Bridge .\n\
                 local:naam skos:closeMatch ex:name .\n",
            ),
            (DATA, "id:east a local:Brug ; local:naam \"Oost\" .\n"),
        ]);
        assert!(one(&s, "east").is_empty());
        let aligned = one_with(&s, "east", Some(&[MODEL]));
        assert_eq!(aligned.len(), 1);
        assert!(aligned[0].complete);
    }

    #[test]
    fn only_graphs_that_state_a_link_are_read_for_alignment() {
        let s = store(&[
            (MODEL, "local:naam skos:closeMatch ex:name .\n"),
            (DATA, DATA_TTL),
        ]);
        assert_eq!(
            alignment_graphs(&s, &[MODEL.to_string(), DATA.to_string()]),
            vec![MODEL.to_string()]
        );
    }
}
