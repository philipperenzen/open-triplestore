//! Requirement profiles are validated together with their base — through the
//! real router.
//!
//! A requirement profile is a small shapes graph on top of a base shapes
//! graph: it restates node shapes of the base by the same IRI and gives them
//! property shapes with a path and a cardinality. It names no target, so
//! validated by itself it selects no node and reads as conforming. So:
//!
//! * `POST /api/datasets/{id}/validate` validates a profile as one shapes
//!   graph with its base, and says per unit (`report.units`) what was read as
//!   one and how it came out. A unit that selected no node is
//!   `nothing_checked`, not `conforms`.
//! * Every result names the shapes graph that states its constraint
//!   (`shapes_graph`): the profile, or its base. A constraint of the base is
//!   reported once, however many profiles sit on it.
//! * `sh:minCount 0` in a profile says "relevant here" and is no violation.
//! * A profile whose base the caller may not read is not validated at all,
//!   and nothing of the base reaches them.
//! * A write gate validates base and profile together.
//! * A dataset without a profile validates as it always did.

mod common;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use common::*;
use open_triplestore::auth::models::{GraphKind, OwnerType, SystemRole, Visibility};
use open_triplestore::server::AppState;
use open_triplestore::store::TripleStore;
use serde_json::{json, Value};
use tower::ServiceExt as _;

const BASE: &str = "http://example.org/shapes/base";
const ASSET_LIST: &str = "http://example.org/shapes/profile/asset-list";
const INSPECTION: &str = "http://example.org/shapes/profile/inspection";
const SELF_CONTAINED: &str = "http://example.org/shapes/profile/self-contained";
const DATA: &str = "http://example.org/data/bridges";

const PREFIXES: &str = "@prefix sh: <http://www.w3.org/ns/shacl#> .\n\
    @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
    @prefix dct: <http://purl.org/dc/terms/> .\n\
    @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\
    @prefix ex: <http://example.org/def/> .\n\
    @prefix shape: <http://example.org/shapes/base#> .\n";

// A result's `path` is a SPARQL property path.
const NAME: &str = "<http://example.org/def/name>";
const LENGTH: &str = "<http://example.org/def/length>";
const INSPECTED: &str = "<http://example.org/def/inspected>";
const MIN_COUNT: &str = "http://www.w3.org/ns/shacl#MinCountConstraintComponent";
const MAX_COUNT: &str = "http://www.w3.org/ns/shacl#MaxCountConstraintComponent";

const ASSET_LIST_MESSAGE: &str = "The asset list needs the name of every bridge.";

/// The base: what a bridge and a sensor may look like, whatever they are
/// used for. A bridge has at most one name.
fn base_ttl() -> String {
    format!(
        "{PREFIXES}\
         shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;\n\
           sh:property shape:Bridge-name .\n\
         shape:Bridge-name a sh:PropertyShape ; sh:path ex:name ;\n\
           sh:datatype xsd:string ; sh:maxCount 1 .\n\
         shape:Sensor a sh:NodeShape ; sh:targetClass ex:Sensor ;\n\
           sh:property [ sh:path ex:unit ; sh:maxCount 1 ] .\n"
    )
}

/// A profile that names its base: the asset list needs every bridge's name,
/// and its length when known (`sh:minCount 0`: relevant, not required).
fn asset_list_ttl(base: &str) -> String {
    format!(
        "{PREFIXES}\
         <{ASSET_LIST}> a owl:Ontology ; owl:imports <{base}> ;\n\
           dct:title \"Asset list\"@en .\n\
         shape:Bridge a sh:NodeShape ;\n\
           sh:property [ sh:path ex:name ; sh:minCount 1 ;\n\
                         sh:message \"{ASSET_LIST_MESSAGE}\" ] ,\n\
                       [ sh:path ex:length ; sh:minCount 0 ] .\n"
    )
}

/// A profile that names nothing: it only restates a shape of the base and
/// says an inspection needs the date a bridge was last inspected.
fn inspection_ttl() -> String {
    format!(
        "{PREFIXES}\
         shape:Bridge a sh:NodeShape ;\n\
           sh:property [ sh:path ex:inspected ; sh:minCount 1 ] .\n"
    )
}

/// The self-contained form of the asset list: it repeats the target and
/// restates the base's named property shape.
fn self_contained_ttl() -> String {
    format!(
        "{PREFIXES}\
         <{SELF_CONTAINED}> a owl:Ontology ; owl:imports <{BASE}> .\n\
         shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;\n\
           sh:property shape:Bridge-name .\n\
         shape:Bridge-name a sh:PropertyShape ; sh:path ex:name ; sh:minCount 1 .\n"
    )
}

/// Three bridges: `north` is complete but for its inspection, `south` has no
/// name, `east` has two.
const BRIDGES: &str = "@prefix ex: <http://example.org/def/> .\n\
    <http://example.org/id/north> a ex:Bridge ; ex:name \"North bridge\" .\n\
    <http://example.org/id/south> a ex:Bridge .\n\
    <http://example.org/id/east> a ex:Bridge ; ex:name \"East bridge\" , \"Eastern bridge\" ;\n\
      ex:inspected \"2026-03-01\" .\n";

const SOUTH: &str = "http://example.org/id/south";
const EAST: &str = "http://example.org/id/east";

/// The dataset's stored validation runs, newest first.
const HISTORY: &str = "/api/datasets/bridges/validation/history";

async fn send(
    state: &AppState,
    method: Method,
    uri: &str,
    token: &str,
    body: Value,
) -> (StatusCode, String) {
    let resp = test_app(state.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    (status, body_text(resp.into_body()).await)
}

async fn put_data(state: &AppState, token: &str, graph: &str, ttl: &str) -> (StatusCode, String) {
    write_data(state, Method::PUT, token, graph, ttl).await
}

/// A Graph Store write: `PUT` replaces the graph, `POST` adds to it.
async fn write_data(
    state: &AppState,
    method: Method,
    token: &str,
    graph: &str,
    ttl: &str,
) -> (StatusCode, String) {
    let resp = test_app(state.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(format!("/store?graph={}", url_encode(graph)))
                .header(header::CONTENT_TYPE, "text/turtle")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::from(ttl.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    (status, body_text(resp.into_body()).await)
}

fn make_user(state: &AppState, id: &str) -> String {
    state
        .auth_db
        .create_user(id, id, &format!("{id}@t.com"), "hash", SystemRole::User)
        .unwrap();
    mint_token(id, id, "user")
}

fn load(store: &TripleStore, graph: &str, ttl: &str) {
    store
        .load_str(ttl, oxigraph::io::RdfFormat::Turtle, Some(graph))
        .unwrap();
}

fn make_dataset(state: &AppState, id: &str, owner: &str, visibility: Visibility) {
    state
        .auth_db
        .create_dataset(id, id, None, OwnerType::User, owner, visibility, None)
        .unwrap();
}

/// Load `ttl` into `graph` and hold it in `dataset` as a shapes graph.
fn add_shapes(state: &AppState, dataset: &str, graph: &str, ttl: &str) {
    load(&state.store, graph, ttl);
    state.auth_db.add_dataset_graph(dataset, graph).unwrap();
    state
        .auth_db
        .set_dataset_graph_role(dataset, graph, Some(GraphKind::Shapes))
        .unwrap();
}

/// Alice's public dataset `bridges` holding the three bridges, and the
/// shapes graphs named. Returns `(state, alice, bob)`; bob is a plain
/// signed-in user, so a viewer of it.
fn fixture(shapes: &[(&str, String)]) -> (AppState, String, String) {
    let (state, _admin) = admin_state();
    let alice = make_user(&state, "alice");
    let bob = make_user(&state, "bob");
    make_dataset(&state, "bridges", "alice", Visibility::Public);
    load(&state.store, DATA, BRIDGES);
    state.auth_db.add_dataset_graph("bridges", DATA).unwrap();
    state
        .auth_db
        .grant_graph_permission("w-alice", DATA, "user", "alice", "write", "adm")
        .unwrap();
    for (graph, ttl) in shapes {
        add_shapes(&state, "bridges", graph, ttl);
    }
    (state, alice, bob)
}

async fn validate(state: &AppState, token: &str, test: bool, body: Value) -> Value {
    let uri = if test {
        "/api/datasets/bridges/validate?test=true"
    } else {
        "/api/datasets/bridges/validate"
    };
    let (st, text) = send(state, Method::POST, uri, token, body).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    serde_json::from_str(&text).unwrap_or_else(|_| panic!("a JSON answer: {text}"))
}

fn results(j: &Value) -> &Vec<Value> {
    j["report"]["results"].as_array().expect("report.results")
}

fn units(j: &Value) -> &Vec<Value> {
    j["report"]["units"].as_array().expect("report.units")
}

/// The unit of the report that is for `graph`.
fn unit<'a>(j: &'a Value, graph: &str) -> &'a Value {
    units(j)
        .iter()
        .find(|u| u["shapes_graph"] == json!(graph))
        .unwrap_or_else(|| panic!("a unit for <{graph}>: {j}"))
}

/// The results whose constraint `graph` states, as `(focus node, path,
/// component)`, sorted.
fn stated_by(j: &Value, graph: &str) -> Vec<(String, String, String)> {
    let mut out: Vec<(String, String, String)> = results(j)
        .iter()
        .filter(|r| r["shapes_graph"] == json!(graph))
        .map(|r| {
            (
                r["focus_node"].as_str().unwrap_or_default().to_string(),
                r["path"].as_str().unwrap_or_default().to_string(),
                r["source_constraint_component"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            )
        })
        .collect();
    out.sort();
    out
}

fn row(focus: &str, path: &str, component: &str) -> (String, String, String) {
    (focus.to_string(), path.to_string(), component.to_string())
}

/// A profile whose base is nowhere to be found selects no node. The report
/// still has no result, as it always had, and now says that nothing was
/// checked instead of leaving "conforms" to stand for it.
#[tokio::test]
async fn a_profile_alone_is_not_a_silent_pass() {
    let (state, alice, _bob) = fixture(&[(ASSET_LIST, asset_list_ttl(BASE))]);

    let j = validate(&state, &alice, true, Value::Null).await;
    assert_eq!(j["report"]["conforms"], json!(true), "{j}");
    assert_eq!(j["report"]["results_count"], json!(0), "{j}");
    assert_eq!(units(&j).len(), 1, "{j}");
    let u = unit(&j, ASSET_LIST);
    assert_eq!(u["outcome"], json!("nothing_checked"), "{j}");
    assert_eq!(u["focus_nodes"], json!(0), "{j}");
    assert!(
        u["note"]
            .as_str()
            .is_some_and(|n| n.contains("no target matched")),
        "{j}"
    );

    // Stored, the run says the same in the dataset's history: its `conforms`
    // is not a pass.
    validate(&state, &alice, false, Value::Null).await;
    let (st, text) = send(&state, Method::GET, HISTORY, &alice, Value::Null).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    let history: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(history[0]["conforms"], json!(true), "{text}");
    assert_eq!(history[0]["nothing_checked"], json!(true), "{text}");
}

/// With its base in the dataset, the profile finds the bridge without a
/// name, and the result says the profile asks for it. The base's own finding
/// is the base's. `sh:minCount 0` asks for nothing.
#[tokio::test]
async fn a_profile_is_validated_with_its_base_and_its_results_name_it() {
    let (state, alice, _bob) = fixture(&[(BASE, base_ttl()), (ASSET_LIST, asset_list_ttl(BASE))]);

    let j = validate(&state, &alice, true, Value::Null).await;
    assert_eq!(j["report"]["conforms"], json!(false), "{j}");
    assert_eq!(
        stated_by(&j, ASSET_LIST),
        vec![row(SOUTH, NAME, MIN_COUNT)],
        "{j}"
    );
    assert_eq!(
        stated_by(&j, BASE),
        vec![row(EAST, NAME, MAX_COUNT)],
        "the base's constraint is reported once, as the base's: {j}"
    );
    assert_eq!(results(&j).len(), 2, "{j}");
    assert!(
        j.to_string().contains(ASSET_LIST_MESSAGE),
        "the profile's own message: {j}"
    );
    assert!(
        !results(&j).iter().any(|r| r["path"] == json!(LENGTH)),
        "sh:minCount 0 is no violation: {j}"
    );

    assert_eq!(units(&j).len(), 2, "{j}");
    let base = unit(&j, BASE);
    assert_eq!(base["role"], json!("base"), "{j}");
    assert_eq!(base["shapes_graphs"], json!([BASE]), "{j}");
    assert_eq!(base["results_count"], json!(1), "{j}");
    assert_eq!(base["focus_nodes"], json!(3), "{j}");
    let profile = unit(&j, ASSET_LIST);
    assert_eq!(profile["role"], json!("profile"), "{j}");
    assert_eq!(profile["shapes_graphs"], json!([ASSET_LIST, BASE]), "{j}");
    assert_eq!(profile["title"], json!("Asset list"), "{j}");
    assert_eq!(profile["focus_nodes"], json!(3), "{j}");
    assert_eq!(profile["results_count"], json!(1), "{j}");
    assert_eq!(profile["conforms"], json!(false), "{j}");
    assert_eq!(profile["outcome"], json!("does_not_conform"), "{j}");

    // An official run stores the same report, units included.
    let j = validate(&state, &alice, false, Value::Null).await;
    assert!(j["run_id"].is_string(), "{j}");
    let (st, text) = send(
        &state,
        Method::GET,
        "/api/datasets/bridges/validation/latest",
        &alice,
        Value::Null,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{text}");
    let latest: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(latest["results_count"], json!(2), "{latest}");
    assert_eq!(
        unit(&latest, ASSET_LIST)["outcome"],
        json!("does_not_conform"),
        "{latest}"
    );
}

/// Two profiles on one base: each reports what it asks for, neither reports
/// the other's, and the base's finding is there once. The second profile
/// names no base: it is recognised by what it holds.
#[tokio::test]
async fn two_profiles_on_one_base_are_reported_apart() {
    let (state, alice, _bob) = fixture(&[
        (BASE, base_ttl()),
        (ASSET_LIST, asset_list_ttl(BASE)),
        (INSPECTION, inspection_ttl()),
    ]);

    let j = validate(&state, &alice, true, Value::Null).await;
    assert_eq!(stated_by(&j, BASE), vec![row(EAST, NAME, MAX_COUNT)], "{j}");
    assert_eq!(
        stated_by(&j, ASSET_LIST),
        vec![row(SOUTH, NAME, MIN_COUNT)],
        "{j}"
    );
    assert_eq!(
        stated_by(&j, INSPECTION),
        vec![
            row("http://example.org/id/north", INSPECTED, MIN_COUNT),
            row(SOUTH, INSPECTED, MIN_COUNT),
        ],
        "{j}"
    );
    assert_eq!(results(&j).len(), 4, "{j}");
    assert_eq!(j["report"]["results_count"], json!(4), "{j}");

    assert_eq!(units(&j).len(), 3, "{j}");
    assert_eq!(unit(&j, BASE)["results_count"], json!(1), "{j}");
    assert_eq!(unit(&j, ASSET_LIST)["results_count"], json!(1), "{j}");
    let inspection = unit(&j, INSPECTION);
    assert_eq!(inspection["role"], json!("profile"), "{j}");
    assert_eq!(
        inspection["shapes_graphs"],
        json!([INSPECTION, BASE]),
        "{j}"
    );
    assert_eq!(inspection["results_count"], json!(2), "{j}");
}

/// A profile that repeats the target and restates the base's named property
/// shape finds the same missing name: by itself, and together with its base.
#[tokio::test]
async fn the_self_contained_form_gives_the_same_result() {
    let expected = vec![row(SOUTH, NAME, MIN_COUNT)];

    // By itself: it has a target of its own.
    let (state, alice, _bob) = fixture(&[(SELF_CONTAINED, self_contained_ttl())]);
    let j = validate(&state, &alice, true, Value::Null).await;
    assert_eq!(stated_by(&j, SELF_CONTAINED), expected, "{j}");
    assert_eq!(results(&j).len(), 1, "{j}");
    assert_eq!(
        unit(&j, SELF_CONTAINED)["outcome"],
        json!("does_not_conform"),
        "{j}"
    );
    assert_eq!(unit(&j, SELF_CONTAINED)["focus_nodes"], json!(3), "{j}");

    // With its base: the same finding, the profile's, and the base's own.
    let (state, alice, _bob) =
        fixture(&[(BASE, base_ttl()), (SELF_CONTAINED, self_contained_ttl())]);
    let j = validate(&state, &alice, true, Value::Null).await;
    assert_eq!(stated_by(&j, SELF_CONTAINED), expected, "{j}");
    assert_eq!(stated_by(&j, BASE), vec![row(EAST, NAME, MAX_COUNT)], "{j}");
    assert_eq!(results(&j).len(), 2, "{j}");
    assert_eq!(
        unit(&j, SELF_CONTAINED)["shapes_graphs"],
        json!([SELF_CONTAINED, BASE]),
        "{j}"
    );

    // And it is what the profile that restates nothing but the shape finds.
    let (state, alice, _bob) = fixture(&[(BASE, base_ttl()), (ASSET_LIST, asset_list_ttl(BASE))]);
    let j = validate(&state, &alice, true, Value::Null).await;
    assert_eq!(stated_by(&j, ASSET_LIST), expected, "{j}");
}

/// An explicit `shapes_graph` that is a profile gets its base the same way:
/// here both are graphs of another dataset the caller may read.
#[tokio::test]
async fn an_explicit_profile_is_validated_with_its_base() {
    let (state, alice, bob) = fixture(&[]);
    make_dataset(&state, "library", "alice", Visibility::Public);
    add_shapes(&state, "library", BASE, &base_ttl());
    add_shapes(&state, "library", ASSET_LIST, &asset_list_ttl(BASE));

    for token in [&alice, &bob] {
        let j = validate(&state, token, true, json!({ "shapes_graph": ASSET_LIST })).await;
        assert_eq!(units(&j).len(), 1, "one unit, for the graph named: {j}");
        let u = unit(&j, ASSET_LIST);
        assert_eq!(u["role"], json!("profile"), "{j}");
        assert_eq!(u["shapes_graphs"], json!([ASSET_LIST, BASE]), "{j}");
        assert_eq!(
            stated_by(&j, ASSET_LIST),
            vec![row(SOUTH, NAME, MIN_COUNT)],
            "{j}"
        );
        // The base is no unit of its own here, so its finding comes with the
        // profile's unit, still as the base's.
        assert_eq!(stated_by(&j, BASE), vec![row(EAST, NAME, MAX_COUNT)], "{j}");
        assert_eq!(u["results_count"], json!(2), "{j}");
    }

    // The base by itself is as it was.
    let j = validate(&state, &alice, true, json!({ "shapes_graph": BASE })).await;
    assert_eq!(units(&j).len(), 1, "{j}");
    assert_eq!(unit(&j, BASE)["role"], json!("base"), "{j}");
    assert_eq!(results(&j).len(), 1, "{j}");
}

const VAULT_BASE: &str = "http://example.org/vault/shapes";
const VAULT_SECRET: &str = "VAULT-RULE-7";

/// A base in a dataset only alice may read: its one rule carries a message
/// nobody else is to see.
fn vault_base_ttl() -> String {
    format!(
        "{PREFIXES}\
         shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;\n\
           sh:property [ sh:path ex:name ; sh:maxCount 1 ; sh:message \"{VAULT_SECRET}\" ] .\n"
    )
}

/// The profile is in a public dataset, its base in a private one. A caller
/// who may not read the base gets no run of the profile at all: not without
/// its base, not with it. The base's name, shapes and messages do not reach
/// them, in their own run or in one its reader recorded.
#[tokio::test]
async fn a_base_the_caller_may_not_read_stays_closed() {
    let (state, alice, bob) = fixture(&[(ASSET_LIST, asset_list_ttl(VAULT_BASE))]);
    make_dataset(&state, "vault", "alice", Visibility::Private);
    load(&state.store, VAULT_BASE, &vault_base_ttl());
    state
        .auth_db
        .add_dataset_graph("vault", VAULT_BASE)
        .unwrap();
    let leaks = |text: &str| text.contains(VAULT_BASE) || text.contains(VAULT_SECRET);

    // bob: the unit is withheld, the run is partial, nothing is recorded.
    for test in [true, false] {
        let j = validate(&state, &bob, test, Value::Null).await;
        assert!(!leaks(&j.to_string()), "{j}");
        assert_eq!(j["test"], json!(true), "{j}");
        assert_eq!(j["partial"], json!(true), "{j}");
        assert!(j["run_id"].is_null(), "{j}");
        assert_eq!(results(&j).len(), 0, "{j}");
        assert_eq!(units(&j).len(), 1, "{j}");
        let u = unit(&j, ASSET_LIST);
        assert_eq!(u["outcome"], json!("withheld"), "{j}");
        assert_eq!(u["conforms"], json!(false), "{j}");
        assert_eq!(u["shapes_graphs"], json!([ASSET_LIST]), "{j}");
    }

    // As the dataset's write gate, the profile cannot be evaluated without a
    // base outside the dataset's reach: the write is refused, and the refusal
    // does not name the base.
    state
        .auth_db
        .update_dataset_shacl("bridges", true, Some(ASSET_LIST))
        .unwrap();
    assert!(bound(&state).is_empty(), "nothing is bound yet");
    let (st, text) = put_data(&state, &alice, DATA, BRIDGES).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{text}");
    assert!(!leaks(&text), "{text}");
    assert!(text.contains("without its base"), "{text}");
    state
        .auth_db
        .update_dataset_shacl("bridges", false, None)
        .unwrap();
    let (st, text) = put_data(&state, &alice, DATA, BRIDGES).await;
    assert!(st.is_success(), "no gate: {st}: {text}");

    // alice reads the base: her run validates the two as one, officially.
    let j = validate(&state, &alice, false, Value::Null).await;
    assert!(j["run_id"].is_string(), "{j}");
    assert_eq!(
        unit(&j, ASSET_LIST)["shapes_graphs"],
        json!([ASSET_LIST, VAULT_BASE]),
        "{j}"
    );
    assert_eq!(
        stated_by(&j, ASSET_LIST),
        vec![row(SOUTH, NAME, MIN_COUNT)],
        "{j}"
    );
    assert_eq!(
        stated_by(&j, VAULT_BASE),
        vec![row(EAST, NAME, MAX_COUNT)],
        "{j}"
    );
    assert!(j.to_string().contains(VAULT_SECRET), "{j}");

    // Her stored run goes to bob as a summary only.
    let latest = "/api/datasets/bridges/validation/latest";
    let (st, text) = send(&state, Method::GET, latest, &bob, Value::Null).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    assert!(!leaks(&text), "{text}");
    let view: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(view["report_withheld"], json!(true), "{view}");
    assert!(view["report"].is_null(), "{view}");
    let (st, text) = send(&state, Method::GET, latest, &alice, Value::Null).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    assert!(text.contains(VAULT_SECRET), "alice reads her run: {text}");

    // And no report graph of it is left for the dataset's readers to query.
    let q = "SELECT ?m WHERE { GRAPH ?g { ?r <http://www.w3.org/ns/shacl#resultMessage> ?m } }";
    let uri = format!("/sparql?query={}", url_encode(q));
    let (st, text) = send(&state, Method::GET, &uri, &bob, Value::Null).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    assert!(!leaks(&text), "{text}");

    // Her run adopted and bound the profile. As a binding it cannot be
    // evaluated either: holding the profile does not put a base in another
    // dataset within the gate's reach, even for a writer who reads it. The
    // write is refused, and the refusal names the profile, not the base.
    assert_eq!(bound(&state), vec![ASSET_LIST]);
    let (st, text) = put_data(&state, &alice, DATA, BRIDGES).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{text}");
    assert!(!leaks(&text), "{text}");
    assert!(text.contains("without its base"), "{text}");
    assert!(text.contains(ASSET_LIST), "{text}");

    // Linking the base to the dataset puts it within reach: the gate reads
    // the two as one, and refuses what the profile refuses.
    state
        .auth_db
        .add_dataset_graph("bridges", VAULT_BASE)
        .unwrap();
    let (st, text) = put_data(&state, &alice, DATA, BRIDGES).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{text}");
    assert!(text.contains(ASSET_LIST_MESSAGE), "{text}");
}

/// A write gate reads a profile with its base: as the dataset's
/// `shacl_on_write` shapes graph, and as a validation-layer binding, which is
/// how a graph with role `shapes` gates writes, whether the base is bound too
/// or only held by the dataset.
#[tokio::test]
async fn a_write_gate_checks_base_and_profile_together() {
    let named = "@prefix ex: <http://example.org/def/> .\n\
        <http://example.org/id/west> a ex:Bridge ; ex:name \"West bridge\" .\n";
    let unnamed = "@prefix ex: <http://example.org/def/> .\n\
        <http://example.org/id/west> a ex:Bridge .\n";
    let refusals = |gate: &'static str, state: AppState, alice: String| async move {
        let (st, text) = put_data(&state, &alice, DATA, unnamed).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{gate}: {text}");
        assert!(
            text.contains(ASSET_LIST_MESSAGE),
            "{gate}: the profile's rule refuses: {text}"
        );
        let (st, text) = put_data(&state, &alice, DATA, named).await;
        assert!(st.is_success(), "{gate}: {st}: {text}");
        // A write that adds to the graph is checked for the nodes it
        // touches, against the same two graphs read as one.
        let more = "@prefix ex: <http://example.org/def/> .\n\
            <http://example.org/id/extra> a ex:Bridge .\n";
        let (st, text) = write_data(&state, Method::POST, &alice, DATA, more).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{gate}: {text}");
        assert!(text.contains(ASSET_LIST_MESSAGE), "{gate}: {text}");
        let more = "@prefix ex: <http://example.org/def/> .\n\
            <http://example.org/id/extra> a ex:Bridge ; ex:name \"Extra bridge\" .\n";
        let (st, text) = write_data(&state, Method::POST, &alice, DATA, more).await;
        assert!(st.is_success(), "{gate}: {st}: {text}");
    };

    // The dataset's own gate: the profile is its shapes graph, the base a
    // graph of the dataset.
    let (state, alice, _bob) = fixture(&[(BASE, base_ttl()), (ASSET_LIST, asset_list_ttl(BASE))]);
    state
        .auth_db
        .update_dataset_shacl("bridges", true, Some(ASSET_LIST))
        .unwrap();
    refusals("shacl_on_write", state, alice).await;

    // Bindings: alice's validation run adopts and binds both shapes graphs.
    let (state, alice, _bob) = fixture(&[(BASE, base_ttl()), (ASSET_LIST, asset_list_ttl(BASE))]);
    let (st, text) = put_data(&state, &alice, DATA, unnamed).await;
    assert!(st.is_success(), "no gate yet: {st}: {text}");
    validate(&state, &alice, false, Value::Null).await;
    assert_eq!(bound(&state), vec![BASE, ASSET_LIST]);
    refusals("bindings", state, alice).await;

    // Bindings, with only the profile bound: the base is a graph of the
    // dataset that is no shapes graph of it, so nothing binds it. The gate
    // reads the two as one all the same, as the validation run does.
    let (state, alice, _bob) = fixture(&[(ASSET_LIST, asset_list_ttl(BASE))]);
    load(&state.store, BASE, &base_ttl());
    state.auth_db.add_dataset_graph("bridges", BASE).unwrap();
    let (st, text) = put_data(&state, &alice, DATA, unnamed).await;
    assert!(st.is_success(), "no gate yet: {st}: {text}");
    let j = validate(&state, &alice, false, Value::Null).await;
    assert_eq!(
        unit(&j, ASSET_LIST)["shapes_graphs"],
        json!([ASSET_LIST, BASE]),
        "{j}"
    );
    assert_eq!(bound(&state), vec![ASSET_LIST]);
    refusals("a bound profile, its base not bound", state, alice).await;
}

/// The shape graphs bound to the dataset `bridges`, sorted.
fn bound(state: &AppState) -> Vec<String> {
    use open_triplestore::shacl_studio::bindings;
    let mut graphs = bindings::bindings_for_target(
        &state.store,
        &bindings::dataset_target_iri(&state.base_url, "bridges"),
    );
    graphs.sort();
    graphs
}

/// A dataset without a profile validates as it always did: the same results,
/// the same verdict. What is new is additive: each result names its shapes
/// graph, and the report says how each one came out.
#[tokio::test]
async fn a_dataset_without_profiles_validates_as_before() {
    const SENSORS: &str = "http://example.org/shapes/sensors";
    let sensors = format!(
        "{PREFIXES}\
         <http://example.org/shapes/sensors#Sensor> a sh:NodeShape ;\n\
           sh:targetClass ex:Sensor ; sh:property [ sh:path ex:unit ; sh:minCount 1 ] .\n"
    );
    let (state, alice, _bob) = fixture(&[(BASE, base_ttl()), (SENSORS, sensors)]);

    let j = validate(&state, &alice, true, Value::Null).await;
    assert_eq!(j["report"]["conforms"], json!(false), "{j}");
    assert_eq!(j["report"]["results_count"], json!(1), "{j}");
    assert_eq!(results(&j).len(), 1, "{j}");
    let r = &results(&j)[0];
    assert_eq!(r["focus_node"], json!(EAST), "{j}");
    assert_eq!(r["path"], json!(NAME), "{j}");
    assert_eq!(r["source_constraint_component"], json!(MAX_COUNT), "{j}");
    assert_eq!(r["shapes_graph"], json!(BASE), "{j}");

    assert_eq!(units(&j).len(), 2, "{j}");
    let base = unit(&j, BASE);
    assert_eq!(base["role"], json!("base"), "{j}");
    assert_eq!(base["outcome"], json!("does_not_conform"), "{j}");
    assert!(base.get("title").is_none(), "{j}");
    // No sensor in the data: that shapes graph checked nothing.
    let sensors = unit(&j, SENSORS);
    assert_eq!(sensors["role"], json!("base"), "{j}");
    assert_eq!(sensors["shapes_graphs"], json!([SENSORS]), "{j}");
    assert_eq!(sensors["conforms"], json!(true), "{j}");
    assert_eq!(sensors["outcome"], json!("nothing_checked"), "{j}");

    // Clean data conforms, and says so.
    let (st, text) = put_data(
        &state,
        &alice,
        DATA,
        "@prefix ex: <http://example.org/def/> .\n\
         <http://example.org/id/north> a ex:Bridge ; ex:name \"North bridge\" .\n",
    )
    .await;
    assert!(st.is_success(), "{st}: {text}");
    let j = validate(&state, &alice, true, json!({ "shapes_graph": BASE })).await;
    assert_eq!(j["report"]["conforms"], json!(true), "{j}");
    assert_eq!(unit(&j, BASE)["outcome"], json!("conforms"), "{j}");
    assert_eq!(unit(&j, BASE)["focus_nodes"], json!(1), "{j}");

    // Its history row is the row it always was.
    validate(&state, &alice, false, json!({ "shapes_graph": BASE })).await;
    let (st, text) = send(&state, Method::GET, HISTORY, &alice, Value::Null).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    let history: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(history[0]["conforms"], json!(true), "{text}");
    assert!(history[0].get("nothing_checked").is_none(), "{text}");
}
