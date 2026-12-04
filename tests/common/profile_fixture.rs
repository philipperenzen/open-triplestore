//! The fixture of the requirement-profile route tests
//! (`tests/shacl_profiles_http.rs`, `tests/shacl_profile_completeness_http.rs`,
//! `tests/shacl_profile_instance_http.rs`,
//! `tests/shacl_profile_graph_listing_http.rs`,
//! `tests/model_version_named_graphs_http.rs`) and of the profile tests of
//! the paths that validate outside dataset validation
//! (`tests/sources_dryrun_http.rs`, `tests/sources_http.rs`,
//! `tests/repair_layer.rs`): a base shapes graph, two profiles on it, and
//! bridges and sensors with gaps.
#![allow(dead_code)]

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use open_triplestore::auth::models::{GraphKind, OwnerType, SystemRole, Visibility};
use open_triplestore::data_models::models::{DataModelVersion, VersionStatus};
use open_triplestore::data_models::registry as dmr;
use open_triplestore::server::AppState;
use open_triplestore::store::TripleStore;
use serde_json::Value;
use tower::ServiceExt as _;

use crate::common::*;

pub const BASE: &str = "http://example.org/shapes/base";
pub const ASSET_LIST: &str = "http://example.org/shapes/profile/asset-list";
pub const INSPECTION: &str = "http://example.org/shapes/profile/inspection";
pub const DATA: &str = "http://example.org/data/bridges";
pub const TERMS: &str = "http://example.org/model/local";

pub const BRIDGE: &str = "http://example.org/def/Bridge";
pub const SENSOR: &str = "http://example.org/def/Sensor";
pub const NAME: &str = "http://example.org/def/name";
pub const LENGTH: &str = "http://example.org/def/length";
pub const INSPECTED: &str = "http://example.org/def/inspected";
pub const OWNER: &str = "http://example.org/def/owner";
pub const UNIT: &str = "http://example.org/def/unit";

pub const BRIDGE_SHAPE: &str = "http://example.org/shapes/base#Bridge";
pub const SENSOR_SHAPE: &str = "http://example.org/shapes/base#Sensor";

pub const NORTH: &str = "http://example.org/id/north";
pub const SOUTH: &str = "http://example.org/id/south";
pub const EAST: &str = "http://example.org/id/east";
pub const WEST: &str = "http://example.org/id/west";
pub const SENSOR_2: &str = "http://example.org/id/sensor-2";

pub const XSD_STRING: &str = "http://www.w3.org/2001/XMLSchema#string";
pub const XSD_DECIMAL: &str = "http://www.w3.org/2001/XMLSchema#decimal";
pub const SH_IRI: &str = "http://www.w3.org/ns/shacl#IRI";

pub const PREFIXES: &str = "@prefix sh: <http://www.w3.org/ns/shacl#> .\n\
    @prefix owl: <http://www.w3.org/2002/07/owl#> .\n\
    @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
    @prefix skos: <http://www.w3.org/2004/02/skos/core#> .\n\
    @prefix dct: <http://purl.org/dc/terms/> .\n\
    @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\
    @prefix ex: <http://example.org/def/> .\n\
    @prefix local: <http://example.org/local/> .\n\
    @prefix id: <http://example.org/id/> .\n\
    @prefix shape: <http://example.org/shapes/base#> .\n";

/// The base: what a bridge and a sensor may look like, whatever they are
/// used for. A bridge has exactly one name.
pub fn base_ttl() -> String {
    format!(
        "{PREFIXES}\
         shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;\n\
           sh:name \"Bridge\"@en , \"Brug\"@nl ;\n\
           sh:property shape:Bridge-name , shape:Bridge-length ,\n\
                       shape:Bridge-inspected , shape:Bridge-owner .\n\
         shape:Bridge-name a sh:PropertyShape ; sh:path ex:name ;\n\
           sh:name \"name\"@en , \"naam\"@nl ;\n\
           sh:datatype xsd:string ; sh:minCount 1 ; sh:maxCount 1 .\n\
         shape:Bridge-length a sh:PropertyShape ; sh:path ex:length ;\n\
           sh:datatype xsd:decimal ; sh:maxCount 1 .\n\
         shape:Bridge-inspected a sh:PropertyShape ; sh:path ex:inspected ;\n\
           sh:datatype xsd:date .\n\
         shape:Bridge-owner a sh:PropertyShape ; sh:path ex:owner ;\n\
           sh:nodeKind sh:IRI ; sh:maxCount 1 .\n\
         shape:Sensor a sh:NodeShape ; sh:targetClass ex:Sensor ;\n\
           sh:property [ sh:path ex:unit ; sh:maxCount 1 ] .\n"
    )
}

/// A profile that names its base `base`: the asset list needs every bridge's
/// name, and its length when known (`sh:minCount 0`: relevant, not required).
pub fn asset_list_ttl(base: &str) -> String {
    format!(
        "{PREFIXES}\
         <{ASSET_LIST}> a owl:Ontology ; owl:imports <{base}> ;\n\
           dct:title \"Asset list\"@en , \"Objectenlijst\"@nl ;\n\
           dct:description \"What the asset list needs of a bridge.\"@en ;\n\
           owl:versionInfo \"1.2\" .\n\
         shape:Bridge a sh:NodeShape ;\n\
           sh:property [ sh:path ex:name ; sh:minCount 1 ] ,\n\
                       [ sh:path ex:length ; sh:minCount 0 ] .\n"
    )
}

/// A profile that names nothing: it only restates shapes of the base. An
/// inspection needs the date a bridge was last inspected and the unit of a
/// sensor, and uses a bridge's owner.
pub fn inspection_ttl() -> String {
    format!(
        "{PREFIXES}\
         shape:Bridge a sh:NodeShape ;\n\
           sh:property [ sh:path ex:inspected ; sh:minCount 1 ] ,\n\
                       [ sh:path ex:owner ; sh:minCount 0 ] .\n\
         shape:Sensor a sh:NodeShape ;\n\
           sh:property [ sh:path ex:unit ; sh:minCount 1 ] .\n"
    )
}

/// Four bridges and two sensors. `north` has everything; `south` has
/// nothing; `east` has no length and no owner; `west`, a footbridge, has a
/// length only. `sensor-2` has no unit.
pub const BRIDGES: &str = "@prefix ex: <http://example.org/def/> .\n\
    @prefix id: <http://example.org/id/> .\n\
    @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n\
    @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\
    ex:Footbridge rdfs:subClassOf ex:Bridge .\n\
    id:north a ex:Bridge ; ex:name \"North bridge\" ; ex:length 120.5 ;\n\
      ex:inspected \"2026-03-01\"^^xsd:date ; ex:owner id:city .\n\
    id:south a ex:Bridge .\n\
    id:east a ex:Bridge ; ex:name \"East bridge\" ;\n\
      ex:inspected \"2026-04-01\"^^xsd:date .\n\
    id:west a ex:Footbridge ; ex:length 30.0 .\n\
    id:sensor-1 a ex:Sensor ; ex:unit \"mm\" .\n\
    id:sensor-2 a ex:Sensor .\n";

/// The bridges as a table of a SQL datasource: three, each with a name and
/// a length.
pub const BRIDGES_SQL: &str = "CREATE TABLE bridges (\
       bridge_id INTEGER PRIMARY KEY, name TEXT NOT NULL, length DECIMAL(10,2) NOT NULL);\
     INSERT INTO bridges VALUES \
       (1, 'North bridge', 120.5), (2, 'South bridge', 80.25), (3, 'East bridge', 30.75);";

/// An RML mapping of [`BRIDGES_SQL`] in datasource `source`: every row an
/// `ex:Bridge` with its length and, when `named`, its name.
pub fn bridges_rml(source: &str, named: bool) -> String {
    let name = if named {
        "  rr:predicateObjectMap [ rr:predicate ex:name ; rr:objectMap [ rr:column \"name\" ] ] ;\n"
    } else {
        ""
    };
    format!(
        "@prefix rr: <http://www.w3.org/ns/r2rml#> .\n\
         @prefix rml: <http://semweb.mmlab.be/ns/rml#> .\n\
         @prefix ql: <http://semweb.mmlab.be/ns/ql#> .\n\
         @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\
         @prefix ex: <http://example.org/def/> .\n\
         ex:BridgesMap a rr:TriplesMap ;\n\
           rml:logicalSource [ rml:source <urn:source:{source}> ;\n\
             rml:referenceFormulation ql:SQL2008 ; rr:tableName \"bridges\" ] ;\n\
           rr:subjectMap [ rr:template \"http://example.org/id/bridge_{{bridge_id}}\" ;\n\
             rr:class ex:Bridge ] ;\n\
         {name}\
           rr:predicateObjectMap [ rr:predicate ex:length ;\n\
             rr:objectMap [ rr:column \"length\" ; rr:datatype xsd:decimal ] ] .\n"
    )
}

/// A profile of `base` that restates the sensor's shape only: a calibration
/// round needs every sensor's unit, and says nothing about bridges.
pub fn calibration_ttl(graph: &str, base: &str) -> String {
    format!(
        "{PREFIXES}\
         <{graph}> a owl:Ontology ; owl:imports <{base}> ;\n\
           dct:title \"Calibration\"@en .\n\
         shape:Sensor a sh:NodeShape ;\n\
           sh:property [ sh:path ex:unit ; sh:minCount 1 ] .\n"
    )
}

/// `GET uri`, signed in with `token` or anonymous.
pub async fn get(state: &AppState, uri: &str, token: Option<&str>) -> (StatusCode, String) {
    let (status, _, body) = get_with_headers(state, uri, token).await;
    (status, body)
}

/// As [`get`], with the content type of the answer.
pub async fn get_with_headers(
    state: &AppState,
    uri: &str,
    token: Option<&str>,
) -> (StatusCode, String, String) {
    let mut request = Request::builder().method(Method::GET).uri(uri);
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let resp = test_app(state.clone())
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    (status, content_type, body_text(resp.into_body()).await)
}

/// `GET uri`, expecting 200 and a JSON answer.
pub async fn get_json(state: &AppState, uri: &str, token: Option<&str>) -> Value {
    let (status, text) = get(state, uri, token).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {text}");
    serde_json::from_str(&text).unwrap_or_else(|_| panic!("{uri}: a JSON answer: {text}"))
}

pub fn make_user(state: &AppState, id: &str) -> String {
    state
        .auth_db
        .create_user(id, id, &format!("{id}@t.com"), "hash", SystemRole::User)
        .unwrap();
    mint_token(id, id, "user")
}

pub fn load(store: &TripleStore, graph: &str, ttl: &str) {
    store
        .load_str(ttl, oxigraph::io::RdfFormat::Turtle, Some(graph))
        .unwrap();
}

pub fn make_dataset(state: &AppState, id: &str, owner: &str, visibility: Visibility) {
    state
        .auth_db
        .create_dataset(id, id, None, OwnerType::User, owner, visibility, None)
        .unwrap();
}

/// Load `ttl` into `graph` and hold it in `dataset` under `role`.
pub fn add_graph(state: &AppState, dataset: &str, graph: &str, role: GraphKind, ttl: &str) {
    load(&state.store, graph, ttl);
    state.auth_db.add_dataset_graph(dataset, graph).unwrap();
    state
        .auth_db
        .set_dataset_graph_role(dataset, graph, Some(role))
        .unwrap();
}

/// Load `ttl` into `graph` and hold it in `dataset` as a shapes graph.
pub fn add_shapes(state: &AppState, dataset: &str, graph: &str, ttl: &str) {
    add_graph(state, dataset, graph, GraphKind::Shapes, ttl);
}

/// Alice's public dataset `bridges`: the bridges and sensors, the base, and
/// the two profiles. Returns `(state, alice, bob)`; bob is a plain signed-in
/// user, so a viewer of it.
pub fn fixture() -> (AppState, String, String) {
    let (state, alice, bob) = bare_fixture();
    add_shapes(&state, "bridges", BASE, &base_ttl());
    add_shapes(&state, "bridges", ASSET_LIST, &asset_list_ttl(BASE));
    add_shapes(&state, "bridges", INSPECTION, &inspection_ttl());
    (state, alice, bob)
}

/// As [`fixture`], without a shapes graph.
pub fn bare_fixture() -> (AppState, String, String) {
    let (state, _admin) = admin_state();
    let alice = make_user(&state, "alice");
    let bob = make_user(&state, "bob");
    make_dataset(&state, "bridges", "alice", Visibility::Public);
    load(&state.store, DATA, BRIDGES);
    state.auth_db.add_dataset_graph("bridges", DATA).unwrap();
    (state, alice, bob)
}

/// The entry of `list` (an array of objects) whose `key` is `value`.
pub fn entry<'a>(list: &'a Value, key: &str, value: &str) -> &'a Value {
    list.as_array()
        .unwrap_or_else(|| panic!("an array: {list}"))
        .iter()
        .find(|e| e[key] == Value::String(value.to_string()))
        .unwrap_or_else(|| panic!("an entry with {key} = {value}: {list}"))
}

/// Whether `list` has an entry whose `key` is `value`.
pub fn has_entry(list: &Value, key: &str, value: &str) -> bool {
    list.as_array()
        .is_some_and(|l| l.iter().any(|e| e[key] == Value::String(value.to_string())))
}

// ── A model with a version ───────────────────────────────────────────────────

/// The model `m1`, owned by alice; `public` or private to her.
pub fn model(state: &AppState, public: bool) {
    dmr::insert_data_model(
        &state.store,
        &state.base_url,
        "m1",
        "Bridges",
        "http://example.org/def/",
        None,
        public,
        Some("user"),
        Some("alice"),
        None,
        "2026-01-01T00:00:00Z",
    )
    .unwrap();
}

/// The graph of version `ver` of `m1`.
pub fn version_graph(state: &AppState, ver: &str) -> String {
    dmr::version_record_iri(&state.base_url, "m1", ver)
}

/// Register the published version `ver` of `m1` with the sub-graphs named
/// (none: the version has its own graph only), as the latest published one.
pub fn version(state: &AppState, ver: &str, subs: &[&str]) {
    let graph_iri = version_graph(state, ver);
    dmr::insert_version(
        &state.store,
        &state.base_url,
        &DataModelVersion {
            data_model_id: "m1".to_string(),
            version: ver.to_string(),
            status: VersionStatus::Published,
            sub_graphs: subs.iter().map(|s| format!("{graph_iri}/{s}")).collect(),
            graph_iri,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            created_by: None,
            derived_from: None,
            notes: None,
            branch: None,
            sub_graph_status: vec![],
        },
    )
    .unwrap();
    dmr::update_latest_published(&state.store, &state.base_url, "m1", ver).unwrap();
}

/// Version `1.0` of `m1` with a `shapes` sub-graph (the base), a
/// `profiles/asset-list` sub-graph (a profile that imports it) and an
/// `ontology` sub-graph (the class hierarchy and its labels). Returns the
/// IRIs of the three, in that order.
pub fn profiled_version(state: &AppState) -> (String, String, String) {
    version(state, "1.0", &["shapes", "profiles/asset-list", "ontology"]);
    let graph = version_graph(state, "1.0");
    let shapes = format!("{graph}/shapes");
    let profile = format!("{graph}/profiles/asset-list");
    let ontology = format!("{graph}/ontology");
    load(&state.store, &shapes, &base_ttl());
    load(
        &state.store,
        &profile,
        &format!(
            "{PREFIXES}\
             <{profile}> a owl:Ontology ; owl:imports <{shapes}> ;\n\
               dct:title \"Asset list\"@en .\n\
             shape:Bridge a sh:NodeShape ;\n\
               sh:property [ sh:path ex:name ; sh:minCount 1 ] ,\n\
                           [ sh:path ex:length ; sh:minCount 0 ] .\n"
        ),
    );
    load(
        &state.store,
        &ontology,
        &format!(
            "{PREFIXES}\
             ex:Bridge a owl:Class ; rdfs:label \"Bridge\"@en .\n\
             ex:Viaduct rdfs:subClassOf ex:Bridge .\n"
        ),
    );
    (shapes, profile, ontology)
}
