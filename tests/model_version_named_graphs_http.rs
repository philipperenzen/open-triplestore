//! `GET /api/models/{id}/versions/{ver}/data?graphs=named` — a version's
//! sub-graphs kept apart, through the real router.
//!
//! By default the download merges the sub-graphs of a version into one
//! graph. A base shapes graph and a requirement profile on it state the same
//! shape IRIs, so merged they can no longer be told apart. With
//! `graphs=named` and a format that holds named graphs (`trig`, `nquads`),
//! each sub-graph is written as its own named graph, under the IRI the
//! version lists it by. Without the parameter the answer is what it was.

mod common;
#[path = "common/profile_fixture.rs"]
mod profile_fixture;

use std::collections::BTreeSet;

use axum::http::StatusCode;
use open_triplestore::server::AppState;
use oxigraph::io::{RdfFormat, RdfParser};
use oxigraph::model::{GraphName, GraphNameRef, NamedNodeRef, Quad, Term};
use profile_fixture::*;

const SH_TARGET_CLASS: &str = "http://www.w3.org/ns/shacl#targetClass";
const SH_MIN_COUNT: &str = "http://www.w3.org/ns/shacl#minCount";
const SH_NODE_SHAPE: &str = "http://www.w3.org/ns/shacl#NodeShape";
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";

const DATA_URI: &str = "/api/models/m1/versions/1.0/data";

fn parse(body: &str, format: RdfFormat) -> Vec<Quad> {
    RdfParser::from_format(format)
        .for_reader(body.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .unwrap_or_else(|e| panic!("the answer parses: {e}\n{body}"))
}

/// The graphs the quads are in. The default graph is the empty name.
fn graph_names(quads: &[Quad]) -> BTreeSet<String> {
    quads
        .iter()
        .map(|q| match &q.graph_name {
            GraphName::NamedNode(n) => n.as_str().to_string(),
            GraphName::BlankNode(b) => format!("_:{}", b.as_str()),
            GraphName::DefaultGraph => String::new(),
        })
        .collect()
}

/// The quads of `graph`.
fn in_graph<'a>(quads: &'a [Quad], graph: &str) -> Vec<&'a Quad> {
    quads
        .iter()
        .filter(|q| matches!(&q.graph_name, GraphName::NamedNode(n) if n.as_str() == graph))
        .collect()
}

/// Whether `quads` state `<subject> <predicate> <object>`.
fn states(quads: &[&Quad], subject: &str, predicate: &str, object: &str) -> bool {
    quads.iter().any(|q| {
        q.subject.to_string() == format!("<{subject}>")
            && q.predicate.as_str() == predicate
            && matches!(&q.object, Term::NamedNode(o) if o.as_str() == object)
    })
}

/// The `sh:minCount` values `quads` state, sorted.
fn min_counts(quads: &[&Quad]) -> Vec<String> {
    let mut out: Vec<String> = quads
        .iter()
        .filter(|q| q.predicate.as_str() == SH_MIN_COUNT)
        .filter_map(|q| match &q.object {
            Term::Literal(l) => Some(l.value().to_string()),
            _ => None,
        })
        .collect();
    out.sort();
    out
}

/// How many statements the store holds in `graph`.
fn stored(state: &AppState, graph: &str) -> usize {
    state
        .store
        .quads_for_graph(GraphNameRef::NamedNode(NamedNodeRef::new(graph).unwrap()))
        .unwrap()
        .len()
}

/// The model `m1` with version `1.0`: a base, a profile on it, an ontology.
fn fixture_version() -> (AppState, String, (String, String, String)) {
    let (state, _alice, bob) = bare_fixture();
    model(&state, true);
    let graphs = profiled_version(&state);
    (state, bob, graphs)
}

/// A base and a profile that share a shape IRI come back as two graphs, each
/// with its own statements.
#[tokio::test]
async fn named_graphs_keep_a_base_and_its_profile_apart() {
    let (state, bob, (shapes, profile, ontology)) = fixture_version();

    for (query, format, content_type) in [
        ("?graphs=named", RdfFormat::TriG, "application/trig"),
        (
            "?graphs=named&format=trig",
            RdfFormat::TriG,
            "application/trig",
        ),
        (
            "?graphs=named&format=nquads",
            RdfFormat::NQuads,
            "application/n-quads",
        ),
    ] {
        let uri = format!("{DATA_URI}{query}");
        let (st, ct, body) = get_with_headers(&state, &uri, Some(&bob)).await;
        assert_eq!(st, StatusCode::OK, "{uri}: {body}");
        assert!(ct.starts_with(content_type), "{uri}: {ct}");
        let quads = parse(&body, format);

        // One graph per sub-graph, under the IRI the version lists it by.
        assert_eq!(
            graph_names(&quads),
            [&shapes, &profile, &ontology]
                .into_iter()
                .cloned()
                .collect::<BTreeSet<_>>(),
            "{uri}: {body}"
        );
        for graph in [&shapes, &profile, &ontology] {
            assert_eq!(
                in_graph(&quads, graph).len(),
                stored(&state, graph),
                "{uri}: every statement of <{graph}>"
            );
        }

        // Both state the shape. The base gives it its target and asks for one
        // name; the profile gives it no target, requires the name and says
        // the length is relevant.
        let base = in_graph(&quads, &shapes);
        let prof = in_graph(&quads, &profile);
        for graph in [&base, &prof] {
            assert!(
                states(graph, BRIDGE_SHAPE, RDF_TYPE, SH_NODE_SHAPE),
                "{uri}: {body}"
            );
        }
        assert!(
            states(&base, BRIDGE_SHAPE, SH_TARGET_CLASS, BRIDGE),
            "{uri}: {body}"
        );
        assert!(
            !states(&prof, BRIDGE_SHAPE, SH_TARGET_CLASS, BRIDGE),
            "{uri}: {body}"
        );
        assert_eq!(min_counts(&base), vec!["1"], "{uri}: {body}");
        assert_eq!(min_counts(&prof), vec!["0", "1"], "{uri}: {body}");
    }
}

/// Without the parameter the answer is the merged one it always was, and
/// `graphs=merged` says the same in words.
#[tokio::test]
async fn the_default_stays_one_merged_graph() {
    let (state, bob, (shapes, profile, ontology)) = fixture_version();
    let (st, ct, merged) = get_with_headers(&state, DATA_URI, Some(&bob)).await;
    assert_eq!(st, StatusCode::OK, "{merged}");
    assert!(ct.starts_with("application/trig"), "{ct}");
    let quads = parse(&merged, RdfFormat::TriG);
    assert_eq!(
        graph_names(&quads),
        BTreeSet::from([String::new()]),
        "{merged}"
    );
    // Merged, the two sides of the shape are one set of statements.
    let all: Vec<&Quad> = quads.iter().collect();
    assert!(states(&all, BRIDGE_SHAPE, SH_TARGET_CLASS, BRIDGE));
    assert_eq!(min_counts(&all), vec!["0", "1", "1"]);
    assert_eq!(
        quads.len(),
        stored(&state, &shapes) + stored(&state, &profile) + stored(&state, &ontology)
    );

    for uri in [
        format!("{DATA_URI}?graphs=merged"),
        format!("{DATA_URI}?format=trig"),
        format!("{DATA_URI}?graphs="),
    ] {
        let (st, body) = get(&state, &uri, Some(&bob)).await;
        assert_eq!(st, StatusCode::OK, "{uri}: {body}");
        assert_eq!(
            parse(&body, RdfFormat::TriG).len(),
            quads.len(),
            "{uri}: {body}"
        );
        assert_eq!(
            graph_names(&parse(&body, RdfFormat::TriG)),
            BTreeSet::from([String::new()]),
            "{uri}"
        );
    }
}

#[tokio::test]
async fn named_graphs_need_a_format_that_holds_them() {
    let (state, bob, _graphs) = fixture_version();
    for query in [
        "?graphs=named&format=turtle",
        "?graphs=named&format=ntriples",
        "?graphs=apart",
        "?graphs=apart&format=trig",
    ] {
        let uri = format!("{DATA_URI}{query}");
        let (st, body) = get(&state, &uri, Some(&bob)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{uri}: {body}");
    }
}

/// `graph=` still selects sub-graphs; the ones selected are named.
#[tokio::test]
async fn one_sub_graph_can_be_asked_for_by_name() {
    let (state, bob, (shapes, profile, _ontology)) = fixture_version();
    for (wanted, graph) in [("shapes", &shapes), ("profiles/asset-list", &profile)] {
        let uri = format!("{DATA_URI}?graphs=named&graph={wanted}");
        let (st, body) = get(&state, &uri, Some(&bob)).await;
        assert_eq!(st, StatusCode::OK, "{uri}: {body}");
        let quads = parse(&body, RdfFormat::TriG);
        assert_eq!(
            graph_names(&quads),
            BTreeSet::from([graph.clone()]),
            "{uri}: {body}"
        );
        assert_eq!(quads.len(), stored(&state, graph), "{uri}");
    }
}

/// A version without sub-graphs has one graph, its own; the shortcut to the
/// latest published version takes the parameter too.
#[tokio::test]
async fn a_version_without_sub_graphs_is_one_named_graph() {
    let (state, bob, _graphs) = fixture_version();
    version(&state, "2.0", &[]);
    let graph = version_graph(&state, "2.0");
    load(&state.store, &graph, &base_ttl());

    for uri in [
        "/api/models/m1/versions/2.0/data?graphs=named&format=nquads",
        "/api/models/m1/latest/data?graphs=named&format=nquads",
    ] {
        let (st, ct, body) = get_with_headers(&state, uri, Some(&bob)).await;
        assert_eq!(st, StatusCode::OK, "{uri}: {body}");
        assert!(ct.starts_with("application/n-quads"), "{uri}: {ct}");
        let quads = parse(&body, RdfFormat::NQuads);
        assert_eq!(
            graph_names(&quads),
            BTreeSet::from([graph.clone()]),
            "{uri}: {body}"
        );
        assert_eq!(quads.len(), stored(&state, &graph), "{uri}");
    }
}

/// The parameter opens nothing: a model the caller may not see is not found.
#[tokio::test]
async fn a_private_model_stays_closed() {
    let (state, alice, bob) = bare_fixture();
    model(&state, false);
    profiled_version(&state);
    let uri = format!("{DATA_URI}?graphs=named");
    for token in [Some(bob.as_str()), None] {
        let (st, body) = get(&state, &uri, token).await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{body}");
    }
    let (st, body) = get(&state, &uri, Some(&alice)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
}
