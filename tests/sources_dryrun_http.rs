//! Dry-run and mapping gates over HTTP, against the SQLite connector in core.
//!
//! Acceptance checks (written before the implementation):
//! * a dry-run on one row of a child table pulls in the referenced parent row
//!   and reports zero systematic defects for a sound mapping;
//! * a deliberately wrong datatype in the mapping is reported as a systematic
//!   defect (≥ 90 % of the type's subjects) and not as data issues;
//! * a violation on one row is a data issue, and the split follows the gates
//!   config graph an administrator edits;
//! * an unregistered mapping — RML or YARRRML in the request — dry-runs
//!   without leaving anything behind;
//! * the scratch graph is readable while it lives, and the endpoints are
//!   admin-gated like the rest of `/api/sources`.

mod common;
#[path = "common/profile_fixture.rs"]
mod profile_fixture;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use common::*;
use open_triplestore::auth::models::SystemRole;
use profile_fixture as pf;
use serde_json::{json, Value};
use tower::ServiceExt as _;

const SHAPES_GRAPH: &str = "urn:shapes:dryrun-products";

fn sources_dir() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("ots-dryrun-http-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("OTS_SOURCES_DIR", &dir);
        dir
    })
}

/// Two suppliers, three priced products. `broken` points product 2 at a
/// supplier that does not exist.
fn fresh_sqlite(name: &str, broken: bool) -> PathBuf {
    let path = sources_dir().join(format!("{name}-{}.db", uuid::Uuid::new_v4()));
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(&format!(
        "CREATE TABLE suppliers (supplier_id INTEGER PRIMARY KEY, name TEXT NOT NULL);
         CREATE TABLE products (
             product_id INTEGER PRIMARY KEY,
             name TEXT NOT NULL,
             price DECIMAL(10,2) NOT NULL,
             supplier_id INTEGER
         );
         INSERT INTO suppliers VALUES (10, 'Acme'), (20, 'Globex');
         INSERT INTO products VALUES
           (1, 'Bolt', 0.25, 10),
           (2, 'Nut', 0.10, {}),
           (3, 'Washer', 0.05, 20);",
        if broken { 99 } else { 10 }
    ))
    .unwrap();
    path
}

async fn req(
    app: &Router,
    method: Method,
    uri: &str,
    token: &str,
    body: Value,
) -> (StatusCode, Value, String) {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    let body = if body.is_null() {
        Body::empty()
    } else {
        b = b.header(header::CONTENT_TYPE, "application/json");
        Body::from(body.to_string())
    };
    let resp = app.clone().oneshot(b.body(body).unwrap()).await.unwrap();
    let status = resp.status();
    let text = body_text(resp.into_body()).await;
    let json = serde_json::from_str(&text).unwrap_or(Value::Null);
    (status, json, text)
}

async fn put_turtle(app: &Router, token: &str, graph: &str, turtle: &str) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri(format!("/store?graph={}", url_encode(graph)))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "text/turtle")
                .body(Body::from(turtle.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(resp.status().is_success(), "PUT {graph}: {}", resp.status());
}

async fn get_graph(app: &Router, token: &str, graph: &str) -> (StatusCode, String) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/store?graph={}", url_encode(graph)))
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::ACCEPT, "text/turtle")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    (status, body_text(resp.into_body()).await)
}

const SHAPES: &str = r#"
@prefix sh:  <http://www.w3.org/ns/shacl#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
@prefix ex:  <http://example.org/products/ontology#> .

ex:ProductShape a sh:NodeShape ;
  sh:targetClass ex:Product ;
  sh:property [ sh:path ex:hasPrice ; sh:datatype xsd:decimal ; sh:minCount 1 ] ;
  sh:property [ sh:path ex:suppliedBy ; sh:class ex:Supplier ; sh:minCount 1 ] .
"#;

/// `PRICE_DATATYPE` is `xsd:decimal` for the sound mapping and `xsd:string`
/// for the deliberately wrong one.
const MAPPING: &str = r#"
@prefix rr:  <http://www.w3.org/ns/r2rml#> .
@prefix rml: <http://semweb.mmlab.be/ns/rml#> .
@prefix ql:  <http://semweb.mmlab.be/ns/ql#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
@prefix ex:  <http://example.org/products/ontology#> .

ex:ProductsMap a rr:TriplesMap ;
  rml:logicalSource [ rml:source <urn:source:SOURCE> ; rml:referenceFormulation ql:SQL2008 ; rr:tableName "products" ] ;
  rr:subjectMap [ rr:template "http://example.org/products/product_{product_id}" ; rr:class ex:Product ] ;
  rr:predicateObjectMap [ rr:predicate ex:name ; rr:objectMap [ rr:column "name" ] ] ;
  rr:predicateObjectMap [ rr:predicate ex:hasPrice ; rr:objectMap [ rr:column "price" ; rr:datatype PRICE_DATATYPE ] ] ;
  rr:predicateObjectMap [ rr:predicate ex:suppliedBy ;
    rr:objectMap [ rr:parentTriplesMap ex:SuppliersMap ; rr:joinCondition [ rr:child "supplier_id" ; rr:parent "supplier_id" ] ] ] .

ex:SuppliersMap a rr:TriplesMap ;
  rml:logicalSource [ rml:source <urn:source:SOURCE> ; rml:referenceFormulation ql:SQL2008 ; rr:tableName "suppliers" ] ;
  rr:subjectMap [ rr:template "http://example.org/products/supplier_{supplier_id}" ; rr:class ex:Supplier ] ;
  rr:predicateObjectMap [ rr:predicate ex:name ; rr:objectMap [ rr:column "name" ] ] .
"#;

fn mapping_for(source_id: &str, price_datatype: &str) -> String {
    MAPPING
        .replace("SOURCE", source_id)
        .replace("PRICE_DATATYPE", price_datatype)
}

async fn register_source(app: &Router, token: &str, id: &str, db: &Path) {
    let (st, _, txt) = req(
        app,
        Method::POST,
        "/api/sources",
        token,
        json!({
            "id": id, "name": id, "dialect": "sqlite",
            "database": db.to_string_lossy(), "read_only": true, "statement_timeout_ms": 5000,
        }),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "register {id}: {txt}");
}

async fn register_mapping(app: &Router, token: &str, id: &str, _source_id: &str, rml: &str) {
    let (st, _, txt) = req(
        app,
        Method::POST,
        "/api/mappings",
        token,
        json!({ "id": id, "title": id, "rml": rml, "shapes_graph": SHAPES_GRAPH }),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "register mapping {id}: {txt}");
}

async fn dry_run(
    app: &Router,
    token: &str,
    source: &str,
    body: Value,
) -> (StatusCode, Value, String) {
    req(
        app,
        Method::POST,
        &format!("/api/sources/{source}/dry-run"),
        token,
        body,
    )
    .await
}

fn map_entry<'a>(v: &'a Value, local: &str) -> &'a Value {
    v["maps"]
        .as_array()
        .expect("maps")
        .iter()
        .find(|m| m["triples_map"] == format!("http://example.org/products/ontology#{local}"))
        .unwrap_or_else(|| panic!("no entry for {local}: {v}"))
}

// ───────────────────────── The acceptance checks ─────────────────────────

#[tokio::test]
async fn one_row_of_a_child_table_pulls_in_its_parent_and_a_sound_mapping_has_no_defects() {
    sources_dir();
    let (state, token) = admin_state();
    let app = test_app(state);
    let db = fresh_sqlite("sound", false);
    register_source(&app, &token, "sound", &db).await;
    put_turtle(&app, &token, SHAPES_GRAPH, SHAPES).await;
    register_mapping(
        &app,
        &token,
        "sound-map",
        "sound",
        &mapping_for("sound", "xsd:decimal"),
    )
    .await;

    let (st, v, txt) = dry_run(
        &app,
        &token,
        "sound",
        json!({ "mapping": "sound-map", "table": "products", "sample_size": 1 }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{txt}");

    // One product row was sampled; the supplier it references came with it,
    // even though the supplier table was not sampled at all.
    assert_eq!(v["sample_size"], 1, "{txt}");
    assert_eq!(map_entry(&v, "ProductsMap")["sampled_rows"], 1, "{txt}");
    assert_eq!(map_entry(&v, "SuppliersMap")["sampled_rows"], 0, "{txt}");
    assert_eq!(map_entry(&v, "SuppliersMap")["pulled_in_rows"], 1, "{txt}");
    assert_eq!(v["rows"], 2, "{txt}");
    assert!(v["triples"].as_u64().unwrap() >= 6, "{txt}");

    // Validated against the mapping's shapes graph: the `sh:class ex:Supplier`
    // on the reference holds because the parent is there.
    assert_eq!(v["shapes_graphs"], json!([SHAPES_GRAPH]), "{txt}");
    assert_eq!(v["report"]["conforms"], true, "{txt}");
    assert_eq!(v["report"]["results_count"], 0, "{txt}");
    assert!(
        v["classification"]["mapping_defects"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{txt}"
    );
    assert!(
        v["classification"]["data_issues"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{txt}"
    );
    assert_eq!(
        v["classification"]["systematic_share"], 0.9,
        "the rule applied: {txt}"
    );
    assert_eq!(v["classification"]["systematic_min_subjects"], 2, "{txt}");

    // Per-entity Turtle, with the entity's types and its (absent) violations.
    let entities = v["entities"].as_array().expect("entities");
    let product = entities
        .iter()
        .find(|e| e["subject"] == "http://example.org/products/product_1")
        .unwrap_or_else(|| panic!("product_1 described: {txt}"));
    assert_eq!(
        product["types"],
        json!(["http://example.org/products/ontology#Product"])
    );
    assert!(
        product["turtle"].as_str().unwrap().contains("Bolt"),
        "{txt}"
    );
    assert!(product["violations"].as_array().unwrap().is_empty());
    assert!(
        entities
            .iter()
            .any(|e| e["subject"] == "http://example.org/products/supplier_10"),
        "the pulled-in supplier is an entity too: {txt}"
    );
    assert_eq!(entities.len(), 2, "{txt}");

    // The scratch graph is a real graph while it lives, and the response says
    // for how long.
    let graph = v["graph"].as_str().unwrap();
    assert!(graph.starts_with("urn:dryrun:"), "{txt}");
    assert!(
        v["expires_at"].as_str().is_some_and(|s| s.contains('T')),
        "{txt}"
    );
    let (st, ttl) = get_graph(&app, &token, graph).await;
    assert_eq!(st, StatusCode::OK, "{ttl}");
    assert!(
        ttl.contains("product_1") && ttl.contains("supplier_10"),
        "{ttl}"
    );
    assert_eq!(v["mapping"]["id"], "sound-map");
    assert_eq!(v["mapping"]["version"], 1);
}

#[tokio::test]
async fn a_wrong_datatype_is_a_mapping_defect_not_a_set_of_data_issues() {
    sources_dir();
    let (state, token) = admin_state();
    let app = test_app(state);
    let db = fresh_sqlite("wrong", false);
    register_source(&app, &token, "wrong", &db).await;
    put_turtle(&app, &token, SHAPES_GRAPH, SHAPES).await;
    // The mapping types every price as a string; the shape wants a decimal.
    register_mapping(
        &app,
        &token,
        "wrong-map",
        "wrong",
        &mapping_for("wrong", "xsd:string"),
    )
    .await;

    let (st, v, txt) = dry_run(
        &app,
        &token,
        "wrong",
        json!({ "mapping": "wrong-map", "sample_size": 3 }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert_eq!(v["report"]["conforms"], false, "{txt}");

    let defects = v["classification"]["mapping_defects"].as_array().unwrap();
    assert_eq!(defects.len(), 1, "one kind of defect: {txt}");
    let d = &defects[0];
    assert!(
        d["path"].as_str().unwrap().contains("hasPrice"),
        "the defect names the property: {txt}"
    );
    assert_eq!(d["affected"], 3, "{txt}");
    assert_eq!(d["population"], 3, "{txt}");
    assert_eq!(d["share"], 1.0, "{txt}");
    assert!(
        d["constraint"].as_str().unwrap().starts_with("sh:datatype"),
        "{txt}"
    );
    assert_eq!(d["focus_nodes"].as_array().unwrap().len(), 3, "{txt}");
    assert!(
        v["classification"]["data_issues"]
            .as_array()
            .unwrap()
            .is_empty(),
        "a systematic violation is not three data issues: {txt}"
    );
    // …and every product entity carries its own violation.
    let violated = v["entities"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| !e["violations"].as_array().unwrap().is_empty())
        .count();
    assert_eq!(violated, 3, "{txt}");
}

#[tokio::test]
async fn a_violation_on_one_row_is_a_data_issue_and_the_split_follows_the_gates() {
    sources_dir();
    let (state, token) = admin_state();
    let app = test_app(state);
    let db = fresh_sqlite("sparse", true);
    register_source(&app, &token, "sparse", &db).await;
    put_turtle(&app, &token, SHAPES_GRAPH, SHAPES).await;
    register_mapping(
        &app,
        &token,
        "sparse-map",
        "sparse",
        &mapping_for("sparse", "xsd:decimal"),
    )
    .await;

    // Product 2 points at a supplier that does not exist: no reference is
    // produced, so `sh:minCount 1` fails for that one product.
    let body = json!({ "mapping": "sparse-map", "sample_size": 3 });
    let (st, v, txt) = dry_run(&app, &token, "sparse", body.clone()).await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert_eq!(v["report"]["conforms"], false, "{txt}");
    assert!(
        v["classification"]["mapping_defects"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{txt}"
    );
    let issues = v["classification"]["data_issues"].as_array().unwrap();
    assert_eq!(issues.len(), 1, "{txt}");
    assert_eq!(issues[0]["affected"], 1, "{txt}");
    assert_eq!(issues[0]["population"], 3, "{txt}");
    assert_eq!(
        issues[0]["focus_nodes"],
        json!(["http://example.org/products/product_2"]),
        "{txt}"
    );

    // Lower the bar in the gates graph and the same violation is systematic.
    let (st, g, txt) = req(
        &app,
        Method::PUT,
        "/api/sources/gates",
        &token,
        json!({ "systematic_share": 0.3, "systematic_min_subjects": 1 }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert_eq!(g["source"], "configured", "{txt}");
    assert_eq!(g["systematic_share"], 0.3, "{txt}");
    assert_eq!(
        g["auto_threshold"], 0.9,
        "the rest keeps its default: {txt}"
    );

    let (st, v, txt) = dry_run(&app, &token, "sparse", body).await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert_eq!(v["classification"]["systematic_share"], 0.3, "{txt}");
    assert_eq!(
        v["classification"]["mapping_defects"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "{txt}"
    );
    assert!(
        v["classification"]["data_issues"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{txt}"
    );
}

#[tokio::test]
async fn an_unregistered_mapping_dry_runs_without_leaving_anything_behind() {
    sources_dir();
    let (state, token) = admin_state();
    let app = test_app(state);
    let db = fresh_sqlite("inline", false);
    register_source(&app, &token, "inline", &db).await;
    put_turtle(&app, &token, SHAPES_GRAPH, SHAPES).await;

    let yarrrml = r#"
prefixes:
  ex: http://example.org/products/ontology#
  prod: http://example.org/products/
mappings:
  product:
    table: products
    s: prod:product_$(product_id)
    po:
      - [a, ex:Product]
      - [ex:name, $(name)]
      - [ex:hasPrice, $(price), xsd:decimal]
"#;
    let (st, v, txt) = dry_run(
        &app,
        &token,
        "inline",
        json!({ "yarrrml": yarrrml, "shapes_graph": SHAPES_GRAPH, "sample_size": 2 }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert!(v["mapping"].is_null(), "nothing was registered: {txt}");
    assert_eq!(v["rows"], 2, "{txt}");
    // No supplier reference in this mapping, so the shape's sh:minCount on it
    // fails for both rows — systematic, and correctly so: the mapping lacks
    // the property.
    assert_eq!(
        v["classification"]["mapping_defects"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "{txt}"
    );
    let (st, list, _) = req(&app, Method::GET, "/api/mappings", &token, Value::Null).await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        list.as_array().unwrap().is_empty(),
        "a dry-run registers nothing"
    );

    // The same, as RML in the body.
    let (st, v, txt) = dry_run(
        &app,
        &token,
        "inline",
        json!({ "rml": mapping_for("inline", "xsd:decimal"), "shapes_graph": SHAPES_GRAPH }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert_eq!(v["report"]["conforms"], true, "{txt}");
}

#[tokio::test]
async fn the_request_is_checked_and_the_endpoint_is_admin_only() {
    sources_dir();
    let (state, token) = admin_state();
    state
        .auth_db
        .create_user(
            "reader",
            "reader",
            "reader@test.com",
            "hash",
            SystemRole::User,
        )
        .unwrap();
    let reader = mint_token("reader", "reader", "user");
    let app = test_app(state);
    let db = fresh_sqlite("checked", false);
    register_source(&app, &token, "checked", &db).await;
    put_turtle(&app, &token, SHAPES_GRAPH, SHAPES).await;
    register_mapping(
        &app,
        &token,
        "checked-map",
        "checked",
        &mapping_for("checked", "xsd:decimal"),
    )
    .await;

    // Two forms at once.
    let (st, _, txt) = dry_run(
        &app,
        &token,
        "checked",
        json!({ "mapping": "checked-map", "rml": "x" }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{txt}");
    assert!(txt.contains("exactly one"), "{txt}");

    // A table nothing reads.
    let (st, _, txt) = dry_run(
        &app,
        &token,
        "checked",
        json!({ "mapping": "checked-map", "table": "nothing" }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{txt}");
    assert!(txt.contains("no triples map reads"), "{txt}");

    // A field the request does not have is refused (axum's JSON rejection),
    // never ignored: a misspelled `sample_size` silently meaning the default
    // is the kind of surprise this exists to prevent.
    let (st, _, txt) = dry_run(
        &app,
        &token,
        "checked",
        json!({ "mapping": "checked-map", "sampelSize": 3 }),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{txt}");
    assert!(txt.contains("sampelSize"), "{txt}");

    // A mapping registered against another datasource.
    let other = fresh_sqlite("other", false);
    register_source(&app, &token, "other", &other).await;
    let (st, _, txt) = dry_run(&app, &token, "other", json!({ "mapping": "checked-map" })).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{txt}");
    assert!(txt.contains("registered against"), "{txt}");

    // The version-graph form.
    let (st, v, txt) = dry_run(
        &app,
        &token,
        "checked",
        json!({ "mapping_graph": "urn:mapping:checked-map:version:1", "sample_size": 1 }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert_eq!(v["mapping"]["version"], 1, "{txt}");

    // Not an admin: refused before anything is read.
    let (st, _, _) = dry_run(
        &app,
        &reader,
        "checked",
        json!({ "mapping": "checked-map" }),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, _) = req(
        &app,
        Method::GET,
        "/api/sources/gates",
        &reader,
        Value::Null,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _, _) = dry_run(&app, &token, "missing", json!({ "mapping": "checked-map" })).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_gates_default_until_configured_and_are_served_as_a_graph() {
    let (state, token) = admin_state();
    let app = test_app(state);

    let (st, g, txt) = req(&app, Method::GET, "/api/sources/gates", &token, Value::Null).await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert_eq!(g["source"], "default", "{txt}");
    assert_eq!(g["graph"], "urn:config:mapping-gates", "{txt}");
    assert_eq!(g["auto_threshold"], 0.9, "{txt}");
    assert_eq!(g["review_threshold"], 0.7, "{txt}");
    assert_eq!(g["lexical"]["name_weight"], 0.6, "{txt}");

    // A misspelled gate is refused (axum's JSON rejection) rather than ignored.
    let (st, _, txt) = req(
        &app,
        Method::PUT,
        "/api/sources/gates",
        &token,
        json!({ "autoTreshold": 0.5 }),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{txt}");
    assert!(txt.contains("autoTreshold"), "{txt}");
    // …and so are bands that cross.
    let (st, _, txt) = req(
        &app,
        Method::PUT,
        "/api/sources/gates",
        &token,
        json!({ "review_threshold": 0.95 }),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{txt}");
    assert!(txt.contains("review_threshold"), "{txt}");

    let (st, g, txt) = req(
        &app,
        Method::PUT,
        "/api/sources/gates",
        &token,
        json!({ "auto_threshold": 0.85, "lexical": { "minimum_score": 0.5 } }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert_eq!(g["source"], "configured", "{txt}");
    assert_eq!(g["auto_threshold"], 0.85, "{txt}");
    assert_eq!(g["lexical"]["minimum_score"], 0.5, "{txt}");
    assert_eq!(g["lexical"]["name_weight"], 0.6, "untouched: {txt}");

    // The graph itself, for a reader that wants RDF.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/sources/gates")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::ACCEPT, "text/turtle")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let ttl = body_text(resp.into_body()).await;
    assert!(
        ttl.contains("ds:autoThreshold \"0.8500\"^^xsd:decimal"),
        "{ttl}"
    );
    assert!(
        ttl.contains("<urn:config:mapping-gates> a ds:MappingGates"),
        "{ttl}"
    );
}

#[tokio::test]
async fn the_mapping_list_filters_by_datasource_in_either_spelling() {
    // The Studio asks with the IRI, a script with the id. Both must find the
    // mapping; the IRI form found nothing, so the workspace listed none.
    sources_dir();
    let (state, token) = admin_state();
    let app = test_app(state);
    let db = fresh_sqlite("listed", false);
    register_source(&app, &token, "listed", &db).await;
    put_turtle(&app, &token, SHAPES_GRAPH, SHAPES).await;
    register_mapping(
        &app,
        &token,
        "listed-map",
        "listed",
        &mapping_for("listed", "xsd:decimal"),
    )
    .await;

    for query in ["listed", "urn:source:listed", "urn%3Asource%3Alisted"] {
        let (st, list, txt) = req(
            &app,
            Method::GET,
            &format!("/api/mappings?source={query}"),
            &token,
            Value::Null,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{txt}");
        assert_eq!(list.as_array().unwrap().len(), 1, "?source={query}: {txt}");
        assert_eq!(list[0]["id"], "listed-map", "{txt}");
    }
    let (_, other, _) = req(
        &app,
        Method::GET,
        "/api/mappings?source=urn:source:other",
        &token,
        Value::Null,
    )
    .await;
    assert!(other.as_array().unwrap().is_empty());
}

/// A plain user's service token with the proposer's scopes: any user may mint
/// one.
async fn proposer_token(
    app: &Router,
    state: &open_triplestore::server::AppState,
    id: &str,
) -> String {
    state
        .auth_db
        .create_user(id, id, &format!("{id}@test.com"), "hash", SystemRole::User)
        .unwrap();
    let (st, v, txt) = req(
        app,
        Method::POST,
        "/api/auth/tokens",
        &mint_token(id, id, "user"),
        json!({ "name": "proposer", "scopes": ["sources:read", "mappings:propose"] }),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{txt}");
    v["token"].as_str().unwrap().to_string()
}

/// A report names its shapes, their paths and messages, so a dry run is shaped
/// only by graphs its caller may read: a graph some dataset holds as private
/// is left out, with a warning, for a proposer who may not read it, whoever
/// named it. Any user may mint the `mappings:propose` token.
#[tokio::test]
async fn a_private_dataset_graph_shapes_no_dry_run_of_who_may_not_read_it() {
    use open_triplestore::auth::models::{OwnerType, Visibility};
    const PRIVATE_SHAPES_GRAPH: &str = "http://pub.example/private-shapes";
    const SECRET_SHAPES: &str = "@prefix sh: <http://www.w3.org/ns/shacl#> .\n\
        @prefix ex: <http://example.org/products/ontology#> .\n\
        ex:SecretShape a sh:NodeShape ; sh:targetClass ex:Product ;\n\
          sh:property [ sh:path ex:secretCode ; sh:minCount 1 ;\n\
                        sh:message \"SECRET-RULE-7\" ] .\n";
    sources_dir();
    let (state, admin) = admin_state();
    let app = test_app(state.clone());
    let db = fresh_sqlite("private-shapes", false);
    register_source(&app, &admin, "private-shapes", &db).await;
    put_turtle(&app, &admin, PRIVATE_SHAPES_GRAPH, SECRET_SHAPES).await;
    state
        .auth_db
        .create_dataset(
            "pub-ds",
            "pub-ds",
            None,
            OwnerType::User,
            "adm",
            Visibility::Public,
            None,
        )
        .unwrap();
    state
        .auth_db
        .add_dataset_graph("pub-ds", PRIVATE_SHAPES_GRAPH)
        .unwrap();
    state
        .auth_db
        .set_dataset_graph_private("pub-ds", PRIVATE_SHAPES_GRAPH, true)
        .unwrap();

    let proposer = proposer_token(&app, &state, "prop").await;

    let body = json!({
        "rml": mapping_for("private-shapes", "xsd:decimal"),
        "shapes_graph": PRIVATE_SHAPES_GRAPH, "table": "products", "sample_size": 1,
    });
    let (st, v, txt) = dry_run(&app, &proposer, "private-shapes", body.clone()).await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert!(
        !txt.contains("SECRET-RULE-7") && !txt.contains("secretCode"),
        "{txt}"
    );
    assert_eq!(v["shapes_graphs"], json!([]), "{txt}");
    assert!(
        txt.contains("not one you may read"),
        "a warning says so: {txt}"
    );

    let (st, _, txt) = dry_run(&app, &admin, "private-shapes", body).await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert!(txt.contains("SECRET-RULE-7"), "the admin's dry run: {txt}");
}

/// Shapes that find fault with every sampled product, with a message of their
/// own: the report carries it exactly when the graph shaped the dry run.
fn rule_shapes(rule: &str) -> String {
    format!(
        "@prefix sh: <http://www.w3.org/ns/shacl#> .\n\
         @prefix ex: <http://example.org/products/ontology#> .\n\
         ex:Shape{rule} a sh:NodeShape ; sh:targetClass ex:Product ;\n\
           sh:property [ sh:path ex:code{rule} ; sh:minCount 1 ; sh:message \"{rule}\" ] .\n"
    )
}

/// A dry run is shaped only by graphs its caller may read, whoever named them
/// (the request, a mapping a proposer wrote, a model): by the rule `/sparql`
/// scopes a query to, a graph of a dataset they can access or a graph-ACL
/// grant; or through the endpoint that already serves the graph to them, a
/// SHACL Studio Library entry they are shown or a model they may read. A
/// graph of a private dataset, one registered nowhere, or a private model's
/// shapes validate an admin's dry run, not a proposer's.
#[tokio::test]
async fn a_dry_run_is_shaped_only_by_graphs_its_caller_may_read() {
    use open_triplestore::auth::models::{OwnerType, Visibility};
    use open_triplestore::data_models::models::{DataModelVersion, VersionStatus};
    use open_triplestore::data_models::registry as dmr;
    sources_dir();
    let (state, admin) = admin_state();
    let app = test_app(state.clone());
    let db = fresh_sqlite("read-rule", false);
    register_source(&app, &admin, "read-rule", &db).await;
    let proposer = proposer_token(&app, &state, "prop").await;

    // Graphs of a private and a public dataset, a graph-ACL grant, a graph
    // registered nowhere.
    let graphs = [
        (
            "http://priv.example/shapes",
            "RULE-PRIVATE-DS",
            Some("priv-ds"),
        ),
        (
            "http://pub.example/shapes",
            "RULE-PUBLIC-DS",
            Some("pub-ds"),
        ),
        ("urn:test:granted-shapes", "RULE-GRANTED", None),
        ("urn:test:unregistered-shapes", "RULE-UNREGISTERED", None),
    ];
    for (id, vis) in [
        ("priv-ds", Visibility::Private),
        ("pub-ds", Visibility::Public),
    ] {
        state
            .auth_db
            .create_dataset(id, id, None, OwnerType::User, "adm", vis, None)
            .unwrap();
    }
    for (g, rule, ds) in graphs {
        put_turtle(&app, &admin, g, &rule_shapes(rule)).await;
        if let Some(ds) = ds {
            state.auth_db.add_dataset_graph(ds, g).unwrap();
        }
    }
    state
        .auth_db
        .grant_graph_permission(
            "r-1",
            "urn:test:granted-shapes",
            "user",
            "prop",
            "read",
            "adm",
        )
        .unwrap();
    state.auth_db.invalidate_accessible_graphs_cache();

    // A public Library entry.
    let (st, v, txt) = req(
        &app,
        Method::POST,
        "/api/shacl/shape-graphs",
        &admin,
        json!({ "name": "public shapes", "visibility": "public", "turtle": rule_shapes("RULE-LIBRARY") }),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{txt}");
    let library_graph = v["graph_iri"].as_str().unwrap().to_string();

    let sample = |shapes: Value| {
        let mut b = json!({ "rml": mapping_for("read-rule", "xsd:decimal"), "table": "products",
                            "sample_size": 1 });
        b.as_object_mut()
            .unwrap()
            .extend(shapes.as_object().unwrap().clone());
        b
    };
    let cases = [
        ("http://priv.example/shapes", "RULE-PRIVATE-DS", false),
        ("urn:test:unregistered-shapes", "RULE-UNREGISTERED", false),
        ("http://pub.example/shapes", "RULE-PUBLIC-DS", true),
        ("urn:test:granted-shapes", "RULE-GRANTED", true),
        (library_graph.as_str(), "RULE-LIBRARY", true),
    ];
    for (g, rule, readable) in cases {
        let body = sample(json!({ "shapes_graph": g }));
        let (st, v, txt) = dry_run(&app, &proposer, "read-rule", body.clone()).await;
        assert_eq!(st, StatusCode::OK, "{g}: {txt}");
        assert_eq!(txt.contains(rule), readable, "<{g}> to the proposer: {txt}");
        let applied = v["shapes_graphs"] == json!([g]);
        assert_eq!(applied, readable, "<{g}>: {txt}");
        if !readable {
            assert!(txt.contains("not one you may read"), "<{g}>: {txt}");
        }
        let (_, _, txt) = dry_run(&app, &admin, "read-rule", body).await;
        assert!(
            txt.contains(rule),
            "<{g}> shapes the admin's dry run: {txt}"
        );
    }

    // A mapping the proposer wrote names the shapes graph the same way.
    let (st, _, txt) = req(
        &app,
        Method::POST,
        "/api/mappings",
        &proposer,
        json!({ "id": "proposal", "title": "proposal", "rml": mapping_for("read-rule", "xsd:decimal"),
                "shapes_graph": "http://priv.example/shapes", "state": "proposed" }),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{txt}");
    let (st, _, txt) = dry_run(
        &app,
        &proposer,
        "read-rule",
        json!({ "mapping": "proposal", "table": "products", "sample_size": 1 }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert!(!txt.contains("RULE-PRIVATE-DS"), "through a mapping: {txt}");

    // A private model's shapes.
    let base = state.base_url.to_string();
    dmr::insert_data_model(
        &state.store,
        &base,
        "m-priv",
        "Private model",
        "http://example.org/m-priv#",
        None,
        false,
        Some("user"),
        Some("adm"),
        None,
        "2026-01-01T00:00:00Z",
    )
    .unwrap();
    let version_graph = format!("{base}/data-model/m-priv/version/1.0.0");
    let model_shapes = format!("{version_graph}/shapes");
    dmr::insert_version(
        &state.store,
        &base,
        &DataModelVersion {
            data_model_id: "m-priv".to_string(),
            version: "1.0.0".to_string(),
            status: VersionStatus::Published,
            graph_iri: version_graph.clone(),
            sub_graphs: vec![version_graph.clone(), model_shapes.clone()],
            created_at: "2026-01-01T00:00:00Z".to_string(),
            created_by: None,
            derived_from: None,
            notes: None,
            branch: None,
            sub_graph_status: vec![],
        },
    )
    .unwrap();
    state
        .store
        .load_str(
            &rule_shapes("RULE-MODEL"),
            oxigraph::io::RdfFormat::Turtle,
            Some(&model_shapes),
        )
        .unwrap();
    let body = sample(json!({ "model": "m-priv", "model_version": "1.0.0" }));
    let (st, _, txt) = dry_run(&app, &proposer, "read-rule", body.clone()).await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert!(
        !txt.contains("RULE-MODEL"),
        "a private model's shapes: {txt}"
    );
    let (_, _, txt) = dry_run(&app, &admin, "read-rule", body).await;
    assert!(txt.contains("RULE-MODEL"), "the admin's dry run: {txt}");
}

// ───────────────────────── Requirement profiles ─────────────────────────

const CALIBRATION: &str = "http://example.org/shapes/profile/calibration";

/// The fixture's bridges as a SQLite datasource.
fn bridges_sqlite(name: &str) -> PathBuf {
    let path = sources_dir().join(format!("{name}-{}.db", uuid::Uuid::new_v4()));
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(pf::BRIDGES_SQL)
        .unwrap();
    path
}

/// A dry run validates a requirement profile together with its base, as one
/// shapes graph. The profile restates the base's shape and names no target:
/// validated by itself it selected no node of the sample and the dry run
/// reported a conforming sample whatever the mapping left out.
#[tokio::test]
async fn a_profile_is_dry_run_together_with_its_base() {
    sources_dir();
    let (state, token) = admin_state();
    let app = test_app(state);
    let db = bridges_sqlite("profile");
    register_source(&app, &token, "profile", &db).await;
    put_turtle(&app, &token, pf::BASE, &pf::base_ttl()).await;
    put_turtle(&app, &token, pf::ASSET_LIST, &pf::asset_list_ttl(pf::BASE)).await;
    let sample = |named: bool, shapes: &str| {
        json!({ "rml": pf::bridges_rml("profile", named), "shapes_graph": shapes,
                "sample_size": 3 })
    };

    // The mapping emits no name; the base and the asset list both need one
    // of every bridge.
    let (st, v, txt) = dry_run(&app, &token, "profile", sample(false, pf::ASSET_LIST)).await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert_eq!(
        v["shapes_graphs"],
        json!([pf::ASSET_LIST, pf::BASE]),
        "the base is read with the profile: {txt}"
    );
    assert_eq!(v["report"]["conforms"], false, "{txt}");
    let results = v["report"]["results"].as_array().expect("results");
    assert_eq!(results.len(), 6, "{txt}");
    let stated_by = |graph: &str| {
        results
            .iter()
            .filter(|r| r["shapes_graph"] == graph)
            .count()
    };
    assert_eq!(stated_by(pf::ASSET_LIST), 3, "what the profile adds: {txt}");
    assert_eq!(stated_by(pf::BASE), 3, "what the base asks: {txt}");
    let units = v["report"]["units"].as_array().expect("units");
    assert_eq!(units.len(), 1, "{txt}");
    assert_eq!(units[0]["shapes_graph"], pf::ASSET_LIST, "{txt}");
    assert_eq!(units[0]["role"], "profile", "{txt}");
    assert_eq!(
        units[0]["shapes_graphs"],
        json!([pf::ASSET_LIST, pf::BASE]),
        "{txt}"
    );
    assert_eq!(units[0]["title"], "Asset list", "{txt}");
    assert_eq!(units[0]["focus_nodes"], 3, "{txt}");
    assert_eq!(units[0]["outcome"], "does_not_conform", "{txt}");
    assert!(v.get("nothing_checked").is_none(), "{txt}");
    // Every bridge of the sample misses its name: the mapping's fault.
    assert!(
        !v["classification"]["mapping_defects"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{txt}"
    );
    assert!(
        v["classification"]["data_issues"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{txt}"
    );

    // With the name mapped the sample conforms, and it was looked at.
    let (st, v, txt) = dry_run(&app, &token, "profile", sample(true, pf::ASSET_LIST)).await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert_eq!(v["report"]["conforms"], true, "{txt}");
    assert_eq!(v["report"]["units"][0]["outcome"], "conforms", "{txt}");
    assert_eq!(v["report"]["units"][0]["focus_nodes"], 3, "{txt}");
    assert!(!txt.contains("select no node"), "{txt}");
    assert!(
        v.get("nothing_checked").is_none(),
        "the key is absent from a dry run that checked something: {txt}"
    );

    // A profile that restates the sensor's shape only: the sample holds no
    // sensor, so it checked nothing, and the dry run says so rather than
    // calling the sample conforming to it.
    put_turtle(
        &app,
        &token,
        CALIBRATION,
        &pf::calibration_ttl(CALIBRATION, pf::BASE),
    )
    .await;
    let (st, v, txt) = dry_run(&app, &token, "profile", sample(true, CALIBRATION)).await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert_eq!(v["shapes_graphs"], json!([CALIBRATION, pf::BASE]), "{txt}");
    assert_eq!(v["report"]["results_count"], 0, "{txt}");
    let unit = &v["report"]["units"][0];
    assert_eq!(unit["role"], "profile", "{txt}");
    assert_eq!(unit["focus_nodes"], 0, "{txt}");
    assert_eq!(unit["outcome"], "nothing_checked", "{txt}");
    assert_eq!(
        v["nothing_checked"], true,
        "the answer says it as a whole: {txt}"
    );
    let warnings = v["warnings"].as_array().expect("warnings");
    assert!(
        warnings.iter().any(|w| {
            let w = w.as_str().unwrap_or_default();
            w.contains(CALIBRATION) && w.contains("select no node of the sample")
        }),
        "{txt}"
    );
}

/// The base of a profile is read with the caller's rights, by the rule that
/// decides which shapes graphs may shape their dry run at all. A profile
/// whose base they may not read is not validated, never without its base,
/// and nothing of the base is in the answer.
#[tokio::test]
async fn a_profile_whose_base_the_caller_may_not_read_shapes_no_dry_run() {
    use open_triplestore::auth::models::{OwnerType, Visibility};
    sources_dir();
    let (state, admin) = admin_state();
    let app = test_app(state.clone());
    let db = bridges_sqlite("withheld-base");
    register_source(&app, &admin, "withheld-base", &db).await;
    put_turtle(&app, &admin, pf::BASE, &pf::base_ttl()).await;
    put_turtle(&app, &admin, pf::ASSET_LIST, &pf::asset_list_ttl(pf::BASE)).await;
    // A public dataset holds the profile for anyone to read, and its base
    // as a private graph.
    state
        .auth_db
        .create_dataset(
            "pub-ds",
            "pub-ds",
            None,
            OwnerType::User,
            "adm",
            Visibility::Public,
            None,
        )
        .unwrap();
    for g in [pf::ASSET_LIST, pf::BASE] {
        state.auth_db.add_dataset_graph("pub-ds", g).unwrap();
    }
    state
        .auth_db
        .set_dataset_graph_private("pub-ds", pf::BASE, true)
        .unwrap();
    state.auth_db.invalidate_accessible_graphs_cache();
    let proposer = proposer_token(&app, &state, "prop").await;

    let body = json!({
        "rml": pf::bridges_rml("withheld-base", false),
        "shapes_graph": pf::ASSET_LIST, "sample_size": 3,
    });
    let (st, v, txt) = dry_run(&app, &proposer, "withheld-base", body.clone()).await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert_eq!(v["shapes_graphs"], json!([]), "{txt}");
    assert!(v["report"].is_null(), "nothing was validated: {txt}");
    assert!(
        txt.contains("is a profile of a shapes graph you may not read"),
        "a warning says so: {txt}"
    );
    assert!(
        !txt.contains(pf::BASE) && !txt.contains("Bridge-name"),
        "nothing of the base: {txt}"
    );

    let (st, v, txt) = dry_run(&app, &admin, "withheld-base", body).await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert_eq!(
        v["shapes_graphs"],
        json!([pf::ASSET_LIST, pf::BASE]),
        "the admin's dry run: {txt}"
    );
    assert_eq!(v["report"]["results_count"], 6, "{txt}");
}

/// Shapes of which no target matches a node of the sample report nothing,
/// profile or not. The dry run says so at the top of the answer
/// (`nothing_checked`) as well as per unit, instead of reading as a sample
/// that conforms. A dry run whose shapes selected something carries no such
/// key, and neither does one that validated against no shapes graph.
#[tokio::test]
async fn a_dry_run_whose_shapes_select_no_node_says_nothing_was_checked() {
    sources_dir();
    let (state, token) = admin_state();
    let app = test_app(state);
    let db = fresh_sqlite("unchecked", false);
    register_source(&app, &token, "unchecked", &db).await;
    put_turtle(&app, &token, SHAPES_GRAPH, SHAPES).await;
    // Shapes for a class the mapping never produces.
    const BRIDGE_SHAPES_GRAPH: &str = "urn:shapes:dryrun-bridges";
    put_turtle(
        &app,
        &token,
        BRIDGE_SHAPES_GRAPH,
        r#"@prefix sh: <http://www.w3.org/ns/shacl#> .
           @prefix ex: <http://example.org/products/ontology#> .
           ex:BridgeShape a sh:NodeShape ; sh:targetClass ex:Bridge ;
             sh:property [ sh:path ex:name ; sh:minCount 1 ] ."#,
    )
    .await;
    let sound = mapping_for("unchecked", "xsd:decimal");

    // ── Shapes that select nothing ──
    let (st, v, txt) = dry_run(
        &app,
        &token,
        "unchecked",
        json!({ "rml": sound, "shapes_graph": BRIDGE_SHAPES_GRAPH }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert_eq!(v["shapes_graphs"], json!([BRIDGE_SHAPES_GRAPH]), "{txt}");
    assert!(
        v["triples"].as_u64().unwrap() > 0,
        "a sample was made: {txt}"
    );
    assert_eq!(v["report"]["conforms"], true, "{txt}");
    assert_eq!(v["report"]["results_count"], 0, "{txt}");
    assert_eq!(
        v["nothing_checked"], true,
        "no shape selected a node of the sample: {txt}"
    );
    let units = v["report"]["units"].as_array().expect("units");
    assert_eq!(units.len(), 1, "{txt}");
    assert_eq!(units[0]["shapes_graph"], BRIDGE_SHAPES_GRAPH, "{txt}");
    assert_eq!(units[0]["role"], "base", "{txt}");
    assert_eq!(units[0]["focus_nodes"], 0, "{txt}");
    assert_eq!(units[0]["outcome"], "nothing_checked", "{txt}");
    assert!(
        units[0]["note"]
            .as_str()
            .is_some_and(|n| n.contains("nothing was checked")),
        "{txt}"
    );

    // ── Shapes that select the sample's products, which conform ──
    let (st, v, txt) = dry_run(
        &app,
        &token,
        "unchecked",
        json!({ "rml": sound, "shapes_graph": SHAPES_GRAPH }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert_eq!(v["report"]["conforms"], true, "{txt}");
    assert!(
        v.get("nothing_checked").is_none(),
        "the key is absent from a dry run that checked something: {txt}"
    );
    let units = v["report"]["units"].as_array().expect("units");
    assert_eq!(units.len(), 1, "{txt}");
    assert_eq!(units[0]["focus_nodes"], 3, "three products: {txt}");
    assert_eq!(units[0]["outcome"], "conforms", "{txt}");
    assert!(units[0].get("note").is_none(), "{txt}");

    // ── A sample that does not conform was checked ──
    let (st, v, txt) = dry_run(
        &app,
        &token,
        "unchecked",
        json!({
            "rml": mapping_for("unchecked", "xsd:string"),
            "shapes_graph": SHAPES_GRAPH,
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert_eq!(v["report"]["conforms"], false, "{txt}");
    assert!(v.get("nothing_checked").is_none(), "{txt}");
    let units = v["report"]["units"].as_array().expect("units");
    assert_eq!(units[0]["outcome"], "does_not_conform", "{txt}");
    assert_eq!(
        units[0]["results_count"], v["report"]["results_count"],
        "{txt}"
    );
    assert!(
        v["report"]["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["shapes_graph"] == SHAPES_GRAPH),
        "each result names the shapes graph that states its constraint: {txt}"
    );

    // ── No shapes graph at all: nothing was validated, which the absent
    //    report says; the flag is about a validation that ran ──
    let (st, v, txt) = dry_run(&app, &token, "unchecked", json!({ "rml": sound })).await;
    assert_eq!(st, StatusCode::OK, "{txt}");
    assert!(v.get("report").is_none(), "{txt}");
    assert!(v.get("nothing_checked").is_none(), "{txt}");
}
