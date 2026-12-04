//! SHACL Studio over HTTP: the shape-graph lifecycle, pipelines and bindings.
//!
//! `src/shacl_studio/{handlers,store,exec}` (~120 KB) shipped with no test that
//! drove a request through them — only the cross-tenant *denials* in
//! `security_shacl_studio.rs` were covered, so a pipeline run that validated
//! nothing, or a revision history that recorded nothing, would have gone
//! unnoticed. These tests assert the positive path end to end: what a run
//! reports must follow from the data it was pointed at.
mod common;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use common::*;
use open_triplestore::server::AppState;
use oxigraph::io::RdfFormat;
use serde_json::{json, Value};
use tower::ServiceExt as _;

const DATA_GRAPH: &str = "urn:studio:data";

const SHAPES: &str = r#"
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix ex: <http://example.org/> .
ex:PersonShape a sh:NodeShape ;
    sh:targetClass ex:Person ;
    sh:property [ sh:path ex:name ; sh:minCount 1 ] .
"#;

async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    token: &str,
    content_type: &str,
    body: &str,
) -> (StatusCode, Value, String) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let text = body_text(resp.into_body()).await;
    let json = serde_json::from_str(&text).unwrap_or(Value::Null);
    (status, json, text)
}

async fn json_req(
    app: &Router,
    method: Method,
    uri: &str,
    token: &str,
    body: Value,
) -> (StatusCode, Value, String) {
    send(
        app,
        method,
        uri,
        token,
        "application/json",
        &body.to_string(),
    )
    .await
}

fn load(state: &AppState, turtle: &str) {
    state
        .store
        .load_str(turtle, RdfFormat::Turtle, Some(DATA_GRAPH))
        .unwrap();
}

async fn create_shape_graph(app: &Router, token: &str, turtle: &str) -> String {
    let (st, v, txt) = json_req(
        app,
        Method::POST,
        "/api/shacl/shape-graphs",
        token,
        json!({ "name": "people", "visibility": "private", "turtle": turtle }),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create shape graph: {txt}");
    v["id"].as_str().expect("shape graph id").to_string()
}

/// Either a bare array or an object wrapping one under a conventional key.
fn items(v: &Value) -> Vec<Value> {
    if let Some(a) = v.as_array() {
        return a.clone();
    }
    for key in [
        "items",
        "runs",
        "revisions",
        "bindings",
        "pipelines",
        "shape_graphs",
        "targets",
    ] {
        if let Some(a) = v[key].as_array() {
            return a.clone();
        }
    }
    vec![]
}

// ─── Shape graph lifecycle ───────────────────────────────────────────────────

#[tokio::test]
async fn shape_graph_create_read_update_delete_round_trip() {
    let (state, token) = admin_state();
    let app = test_app(state);

    let id = create_shape_graph(&app, &token, SHAPES).await;

    let (st, v, txt) = json_req(
        &app,
        Method::GET,
        &format!("/api/shacl/shape-graphs/{id}"),
        &token,
        Value::Null,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert_eq!(v["name"], "people");

    // The Turtle we posted is what comes back.
    let req = Request::builder()
        .method(Method::GET)
        .uri(format!("/api/shacl/shape-graphs/{id}/turtle"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::ACCEPT, "text/turtle")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let ttl = body_text(resp.into_body()).await;
    assert!(
        ttl.contains("PersonShape") && ttl.contains("minCount"),
        "{ttl}"
    );

    // Replace the content; a revision is recorded.
    let v2 = SHAPES.replace("sh:minCount 1", "sh:minCount 1 ; sh:maxCount 1");
    let (st, _, txt) = send(
        &app,
        Method::PUT,
        &format!("/api/shacl/shape-graphs/{id}/turtle"),
        &token,
        "text/turtle",
        &v2,
    )
    .await;
    assert!(st.is_success(), "PUT turtle: {st} {txt}");
    let (st, v, txt) = json_req(
        &app,
        Method::GET,
        &format!("/api/shacl/shape-graphs/{id}/revisions"),
        &token,
        Value::Null,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert!(
        !items(&v).is_empty(),
        "an update must leave a revision behind: {txt}"
    );

    let req = Request::builder()
        .method(Method::GET)
        .uri(format!("/api/shacl/shape-graphs/{id}/turtle"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let ttl = body_text(app.clone().oneshot(req).await.unwrap().into_body()).await;
    assert!(ttl.contains("maxCount"), "the update is live: {ttl}");

    // Delete, then it is gone.
    let (st, _, txt) = json_req(
        &app,
        Method::DELETE,
        &format!("/api/shacl/shape-graphs/{id}"),
        &token,
        Value::Null,
    )
    .await;
    assert!(st.is_success(), "delete: {st} {txt}");
    let (st, _, _) = json_req(
        &app,
        Method::GET,
        &format!("/api/shacl/shape-graphs/{id}"),
        &token,
        Value::Null,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

// ─── Pipelines ───────────────────────────────────────────────────────────────

/// A pipeline run's verdict must follow from the data: violating data yields a
/// non-conforming run with a counted violation; fixing the data flips it.
#[tokio::test]
async fn pipeline_run_reports_what_the_data_warrants() {
    let (state, token) = admin_state();
    load(
        &state,
        "<http://example.org/bob> a <http://example.org/Person> .",
    );
    let app = test_app(state.clone());
    let sg = create_shape_graph(&app, &token, SHAPES).await;

    let (st, v, txt) = json_req(
        &app,
        Method::POST,
        "/api/shacl/pipelines",
        &token,
        json!({
            "name": "people-check",
            "targets": [{ "kind": "graph", "id": DATA_GRAPH }],
            "shape_graph_ids": [sg],
        }),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create pipeline: {txt}");
    let pid = v["id"].as_str().expect("pipeline id").to_string();

    let (st, run, txt) = json_req(
        &app,
        Method::POST,
        &format!("/api/shacl/pipelines/{pid}/run"),
        &token,
        Value::Null,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "run: {txt}");
    assert_eq!(run["conforms"], false, "bob has no name: {txt}");
    assert!(
        run["violation_count"].as_i64().unwrap_or(0) >= 1,
        "the missing name is a counted violation: {txt}"
    );

    load(
        &state,
        "<http://example.org/bob> <http://example.org/name> \"Bob\" .",
    );
    let (st, run2, txt) = json_req(
        &app,
        Method::POST,
        &format!("/api/shacl/pipelines/{pid}/run"),
        &token,
        Value::Null,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert_eq!(run2["conforms"], true, "with a name bob conforms: {txt}");

    // Both runs are in the history.
    let (st, v, txt) = json_req(
        &app,
        Method::GET,
        &format!("/api/shacl/pipelines/{pid}/runs"),
        &token,
        Value::Null,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert!(items(&v).len() >= 2, "two runs recorded: {txt}");
}

/// A run in which no shape selected a node conforms and is not a pass: the
/// run says `nothing_checked`, in the answer to the run, in the run summaries
/// (which carry no report to read it from) and on a test run. A run that
/// checked something does not carry the key.
#[tokio::test]
async fn a_pipeline_run_that_checked_nothing_says_so() {
    // A requirement profile restates a node shape of its base and names no
    // target: composed without the base it selects no node.
    const PROFILE: &str = r#"
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix ex: <http://example.org/> .
<http://example.org/profiles/inspection> a owl:Ontology ;
    owl:imports <http://example.org/shapes> .
ex:BridgeShape a sh:NodeShape ;
    sh:property [ sh:path ex:name ; sh:minCount 1 ] .
"#;
    const BASE: &str = r#"
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix ex: <http://example.org/> .
ex:BridgeShape a sh:NodeShape ;
    sh:targetClass ex:Bridge ;
    sh:property [ sh:path ex:name ; sh:minCount 1 ] .
"#;
    let (state, token) = admin_state();
    load(
        &state,
        "<http://example.org/b1> a <http://example.org/Bridge> .",
    );
    let app = test_app(state.clone());

    let mut pipelines = Vec::new();
    for (name, turtle) in [("inspection profile", PROFILE), ("bridge shapes", BASE)] {
        let (st, v, txt) = json_req(
            &app,
            Method::POST,
            "/api/shacl/shape-graphs",
            &token,
            json!({ "name": name, "visibility": "private", "turtle": turtle }),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "create shape graph: {txt}");
        let (st, v, txt) = json_req(
            &app,
            Method::POST,
            "/api/shacl/pipelines",
            &token,
            json!({
                "name": name,
                "targets": [{ "kind": "graph", "id": DATA_GRAPH }],
                "shape_graph_ids": [v["id"]],
            }),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "create pipeline: {txt}");
        pipelines.push(v["id"].as_str().expect("pipeline id").to_string());
    }
    let (profile_only, base_only) = (&pipelines[0], &pipelines[1]);

    // The profile alone: a test run and a stored run both say it.
    for uri in [
        format!("/api/shacl/pipelines/{profile_only}/run?test=true"),
        format!("/api/shacl/pipelines/{profile_only}/run"),
    ] {
        let (st, run, txt) = json_req(&app, Method::POST, &uri, &token, Value::Null).await;
        assert_eq!(st, StatusCode::OK, "{uri}: {txt}");
        assert_eq!(run["conforms"], true, "no result was reported: {txt}");
        assert_eq!(run["results_count"], 0, "{txt}");
        assert_eq!(run["nothing_checked"], true, "{uri}: {txt}");
        assert_eq!(
            run["report"]["units"][0]["outcome"], "nothing_checked",
            "{uri}: {txt}"
        );
    }
    // The base alone checks the bridge, which has no name.
    let (st, run, txt) = json_req(
        &app,
        Method::POST,
        &format!("/api/shacl/pipelines/{base_only}/run"),
        &token,
        Value::Null,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert_eq!(run["conforms"], false, "{txt}");
    assert!(run.get("nothing_checked").is_none(), "{txt}");

    // The summaries carry counts only, so the row itself says it.
    let (st, v, txt) = json_req(
        &app,
        Method::GET,
        &format!("/api/shacl/pipelines/{profile_only}/runs"),
        &token,
        Value::Null,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    let history = items(&v);
    assert_eq!(history.len(), 1, "the test run was not stored: {txt}");
    assert_eq!(history[0]["nothing_checked"], true, "{txt}");
    assert!(history[0].get("report").is_none(), "{txt}");
    let run_id = history[0]["id"].as_str().expect("run id");

    let (st, v, txt) = json_req(
        &app,
        Method::GET,
        &format!("/api/shacl/pipelines/{profile_only}/runs/{run_id}"),
        &token,
        Value::Null,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert_eq!(v["nothing_checked"], true, "{txt}");

    let (st, v, txt) = json_req(
        &app,
        Method::POST,
        "/api/shacl/pipelines/latest",
        &token,
        json!({ "pipeline_ids": [profile_only, base_only] }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    let latest = items(&v);
    assert_eq!(latest.len(), 2, "{txt}");
    for run in &latest {
        let unchecked = run["pipeline_id"] == json!(profile_only);
        assert_eq!(
            run.get("nothing_checked").and_then(Value::as_bool),
            unchecked.then_some(true),
            "{txt}"
        );
    }
}

// ─── Bindings ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn binding_a_shape_graph_to_a_graph_is_listed_for_that_target() {
    let (state, token) = admin_state();
    let app = test_app(state);
    let sg = create_shape_graph(&app, &token, SHAPES).await;

    let (st, _, txt) = json_req(
        &app,
        Method::POST,
        "/api/shacl/bindings",
        &token,
        json!({ "target": { "kind": "graph", "id": DATA_GRAPH }, "shape_graph_id": sg }),
    )
    .await;
    assert!(st.is_success(), "bind: {st} {txt}");

    let (st, v, txt) = json_req(
        &app,
        Method::GET,
        &format!(
            "/api/shacl/bindings?target_kind=graph&target_id={}",
            url_encode(DATA_GRAPH)
        ),
        &token,
        Value::Null,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    let bound: Vec<String> = items(&v)
        .iter()
        .filter_map(|b| {
            b["shape_graph_id"]
                .as_str()
                .or_else(|| b["shape_graph"]["id"].as_str())
                .or_else(|| b["id"].as_str())
                .map(str::to_string)
        })
        .collect();
    assert!(
        bound.contains(&sg),
        "the binding lists the shape graph: {txt}"
    );

    // Reverse lookup works too.
    let (st, v, txt) = json_req(
        &app,
        Method::GET,
        &format!("/api/shacl/bindings?shape_graph_id={sg}"),
        &token,
        Value::Null,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert!(
        txt.contains(DATA_GRAPH),
        "the shape graph's bindings name the target: {}",
        items(&v).len()
    );
}

// ─── Write gates fail closed ─────────────────────────────────────────────────

/// A gating pipeline whose shape graph record has gone (deleted, or the
/// lookup failed) must refuse the write, not wave it through.
///
/// `needed_shape_graphs` used `if let Ok(Some(set)) = studio.get_shape_graph(..)`
/// and `check_write_gates` returned `Ok(())` when the resolved set came back
/// empty, so a pipeline that was *discovered* as gating the graph stopped
/// gating the moment its shape graph could not be resolved — the one outcome
/// the module's own fail-closed handling (copy failure, engine error) exists
/// to prevent.
#[tokio::test]
async fn a_gating_pipeline_whose_shape_graph_is_missing_refuses_the_write() {
    let (state, token) = admin_state();
    let app = test_app(state.clone());
    let sg = create_shape_graph(&app, &token, SHAPES).await;

    let (st, _, txt) = json_req(
        &app,
        Method::POST,
        "/api/shacl/pipelines",
        &token,
        json!({
            "name": "people-gate",
            "targets": [{ "kind": "graph", "id": DATA_GRAPH }],
            "shape_graph_ids": [sg],
            "gate_writes": true,
        }),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create gating pipeline: {txt}");

    let gsp_uri = format!("/store?graph={}", url_encode(DATA_GRAPH));
    let put =
        |turtle: &'static str| send(&app, Method::PUT, &gsp_uri, &token, "text/turtle", turtle);
    const CONFORMING: &str =
        "<http://example.org/bob> a <http://example.org/Person> ; <http://example.org/name> \"Bob\" .";
    const VIOLATING: &str = "<http://example.org/bob> a <http://example.org/Person> .";
    // Conforming too, but three triples to bob's two: had it landed, the
    // graph's size would have changed.
    const CONFORMING_ALICE: &str = "<http://example.org/alice> a <http://example.org/Person> ; \
         <http://example.org/name> \"Alice\" ; <http://example.org/age> 42 .";

    // Sanity: the gate is live — a violation is refused, conforming data lands.
    let (st, _, txt) = put(VIOLATING).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "gate rejects: {txt}");
    let (st, _, txt) = put(CONFORMING).await;
    assert!(st.is_success(), "gate admits conforming data: {st} {txt}");
    let before = state.store.count_graph(Some(DATA_GRAPH)).unwrap();
    assert_eq!(before, 2, "bob's two triples are in the graph");

    // The shape graph record disappears; the pipeline still references it.
    let (st, _, txt) = send(
        &app,
        Method::DELETE,
        &format!("/api/shacl/shape-graphs/{}", sg),
        &token,
        "application/json",
        "",
    )
    .await;
    assert!(st.is_success(), "delete shape graph: {st} {txt}");

    // Even data that would have conformed is refused: the gate cannot be
    // evaluated, and an unevaluable gate blocks the write.
    let (st, body, txt) = put(CONFORMING_ALICE).await;
    assert_eq!(
        st,
        StatusCode::UNPROCESSABLE_ENTITY,
        "a gate that cannot be evaluated must refuse the write: {txt}"
    );
    assert!(
        txt.contains("not found") && txt.contains("gate-evaluation-failure"),
        "the refusal names the missing shape graph, not a data problem: {txt}"
    );
    assert_eq!(body["conforms"], false, "{txt}");
    assert_eq!(
        state.store.count_graph(Some(DATA_GRAPH)).unwrap(),
        before,
        "a refused PUT must leave the graph unchanged"
    );
}

/// A gating pipeline whose shape graph carries a `sh:sparql` constraint that
/// cannot be evaluated (the `sh:select` does not parse) must refuse the write
/// as a gate-evaluation failure — never wave it through because the broken
/// constraint produced no violations.
#[tokio::test]
async fn a_gating_pipeline_with_a_malformed_sparql_constraint_refuses_the_write() {
    let (state, token) = admin_state();
    let app = test_app(state.clone());
    let sg = create_shape_graph(
        &app,
        &token,
        r#"
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix ex: <http://example.org/> .
ex:PersonShape a sh:NodeShape ;
  sh:targetClass ex:Person ;
  sh:sparql [ sh:message "unbalanced" ;
              sh:select """SELECT $this WHERE { $this ex:name ?n FILTER( """ ] .
"#,
    )
    .await;
    let (st, _, txt) = json_req(
        &app,
        Method::POST,
        "/api/shacl/pipelines",
        &token,
        json!({
            "name": "broken-gate",
            "targets": [{ "kind": "graph", "id": DATA_GRAPH }],
            "shape_graph_ids": [sg],
            "gate_writes": true,
        }),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create gating pipeline: {txt}");

    let gsp_uri = format!("/store?graph={}", url_encode(DATA_GRAPH));
    let (st, body, txt) = send(
        &app,
        Method::PUT,
        &gsp_uri,
        &token,
        "text/turtle",
        "<http://example.org/bob> a <http://example.org/Person> ; <http://example.org/name> \"Bob\" .",
    )
    .await;
    assert_eq!(
        st,
        StatusCode::UNPROCESSABLE_ENTITY,
        "a gate whose constraint cannot be evaluated must refuse the write: {txt}"
    );
    assert_eq!(body["conforms"], false, "{txt}");
    assert_eq!(
        state.store.count_graph(Some(DATA_GRAPH)).unwrap(),
        0,
        "a refused PUT must not land in the graph"
    );
}

/// A database error while finding a write's gates refuses the write. Listing
/// the gating pipelines fell back to "none" on an error, so every
/// `gate_writes` pipeline stopped gating and the write landed unvalidated.
#[tokio::test]
async fn a_database_error_finding_the_gates_refuses_the_write() {
    let (state, token) = admin_state();
    let app = test_app(state.clone());
    let sg = create_shape_graph(&app, &token, SHAPES).await;
    let (st, _, txt) = json_req(
        &app,
        Method::POST,
        "/api/shacl/pipelines",
        &token,
        json!({
            "name": "people-gate",
            "targets": [{ "kind": "graph", "id": DATA_GRAPH }],
            "shape_graph_ids": [sg],
            "gate_writes": true,
        }),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create gating pipeline: {txt}");

    // Every query on the pipelines table now fails, as a database error
    // would: the in-memory pool holds one connection.
    state
        .auth_db
        .pool()
        .get()
        .unwrap()
        .execute_batch("DROP TABLE validation_pipelines")
        .unwrap();

    // Data the gate would admit is refused: the gate cannot be found.
    let gsp_uri = format!("/store?graph={}", url_encode(DATA_GRAPH));
    let (st, body, txt) = send(
        &app,
        Method::PUT,
        &gsp_uri,
        &token,
        "text/turtle",
        "<http://example.org/bob> a <http://example.org/Person> ; <http://example.org/name> \"Bob\" .",
    )
    .await;
    assert_eq!(
        st,
        StatusCode::UNPROCESSABLE_ENTITY,
        "a gate that cannot be discovered must refuse the write: {txt}"
    );
    assert!(
        txt.contains("gate-evaluation-failure") && txt.contains("listing the gating pipelines"),
        "the refusal names the failed lookup, not a data problem: {txt}"
    );
    assert_eq!(body["conforms"], false, "{txt}");
    assert_eq!(
        state.store.count_graph(Some(DATA_GRAPH)).unwrap(),
        0,
        "a refused PUT must not land in the graph"
    );
}

// ─── Non-canonical booleans on activation flags ──────────────────────────────

/// SHACL activates `sh:uniqueLang`, `sh:closed`, `sh:deactivated` … only for
/// the literal `true` (W3C core/property/uniqueLang-002). The store keeps
/// `"1"^^xsd:boolean` as written, so the engine sees the difference and the
/// shapes uploads accept the form (they used to refuse it with 422, when the
/// store read it back as `true`): Studio create and PUT, and the dataset's
/// `PUT /shapes`. The stored Turtle keeps it.
#[tokio::test]
async fn a_non_canonical_boolean_on_an_activation_flag_is_stored_as_written() {
    use open_triplestore::auth::models::{OwnerType, Visibility};
    let (state, token) = admin_state();
    let app = test_app(state.clone());
    let one = SHAPES.replace(
        "sh:targetClass ex:Person ;",
        "sh:targetClass ex:Person ; sh:closed \"1\"^^<http://www.w3.org/2001/XMLSchema#boolean> ;",
    );

    // Studio create.
    let (st, _, txt) = json_req(
        &app,
        Method::POST,
        "/api/shacl/shape-graphs",
        &token,
        json!({ "name": "people", "visibility": "private", "turtle": one }),
    )
    .await;
    assert!(st.is_success(), "create: {st} {txt}");

    // Studio PUT, then GET: the literal comes back as written.
    let id = create_shape_graph(&app, &token, SHAPES).await;
    let uri = format!("/api/shacl/shape-graphs/{id}/turtle");
    let (st, _, txt) = send(&app, Method::PUT, &uri, &token, "text/turtle", &one).await;
    assert!(st.is_success(), "PUT: {st} {txt}");
    let (st, _, txt) = send(&app, Method::GET, &uri, &token, "text/turtle", "").await;
    assert!(st.is_success(), "GET: {st} {txt}");
    assert!(txt.contains("\"1\"^^"), "{txt}");

    // The dataset's own shapes graph.
    state
        .auth_db
        .create_organisation("o1", "Acme", "acme", None, None)
        .unwrap();
    state
        .auth_db
        .create_dataset(
            "d1",
            "DS",
            None,
            OwnerType::Organisation,
            "o1",
            Visibility::Private,
            None,
        )
        .unwrap();
    let (st, _, txt) = send(
        &app,
        Method::PUT,
        "/api/datasets/d1/shapes",
        &token,
        "text/turtle",
        &one,
    )
    .await;
    assert!(st.is_success(), "dataset PUT: {st} {txt}");
}
