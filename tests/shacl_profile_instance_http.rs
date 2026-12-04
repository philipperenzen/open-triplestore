//! `GET /api/datasets/{id}/profiles/instance` — how one instance stands
//! against every requirement profile of a dataset, through the real router.
//!
//! Per profile: the classes of it the instance belongs to (subclasses
//! included), per path whether the instance has it filled, and whether it
//! misses no required value. The answer is the one the completeness counts
//! give for that instance, read from the instance's own statements.
//!
//! It is a read by the rule of every other read: the instance is read in the
//! graphs the caller may read (`partial` says when that is not all of the
//! dataset), a profile they may not read is not listed, and one whose base
//! they may not read is listed as withheld, with nothing of the base.

mod common;
#[path = "common/profile_fixture.rs"]
mod profile_fixture;

use axum::http::StatusCode;
use common::url_encode;
use open_triplestore::auth::models::{GraphKind, Visibility};
use open_triplestore::server::AppState;
use profile_fixture::*;
use serde_json::{json, Value};

fn uri(instance: &str, more: &str) -> String {
    format!(
        "/api/datasets/bridges/profiles/instance?instance={}{more}",
        url_encode(instance)
    )
}

async fn standing(state: &AppState, token: Option<&str>, instance: &str, more: &str) -> Value {
    get_json(state, &uri(instance, more), token).await
}

/// The answer's entry for `profile`.
fn profile<'a>(j: &'a Value, profile: &str) -> &'a Value {
    entry(&j["profiles"], "profile", profile)
}

/// The required paths the instance misses under one profile entry.
fn missed(profile: &Value) -> Vec<String> {
    profile["classes"]
        .as_array()
        .expect("classes")
        .iter()
        .flat_map(|c| c["properties"].as_array().expect("properties").iter())
        .filter(|p| p["required"] == json!(true) && p["filled"] == json!(false))
        .map(|p| p["path"].as_str().unwrap_or_default().to_string())
        .collect()
}

// ─── The answer ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn an_instance_is_read_against_every_profile() {
    let (state, _alice, bob) = fixture();

    // `north` has everything both profiles ask for.
    let j = standing(&state, Some(&bob), NORTH, "").await;
    assert_eq!(j["dataset"], json!("bridges"), "{j}");
    assert_eq!(j["instance"], json!(NORTH), "{j}");
    assert_eq!(j["partial"], json!(false), "{j}");
    assert_eq!(j["profiles"].as_array().map(Vec::len), Some(2), "{j}");
    let asset_list = profile(&j, ASSET_LIST);
    assert_eq!(asset_list["title"], json!("Asset list"), "{j}");
    assert_eq!(asset_list["profile_of"], json!([BASE]), "{j}");
    assert_eq!(asset_list["withheld"], json!(false), "{j}");
    assert_eq!(asset_list["complete"], json!(true), "{j}");
    assert_eq!(
        asset_list["classes"].as_array().map(Vec::len),
        Some(1),
        "{j}"
    );
    let bridge = &asset_list["classes"][0];
    assert_eq!(bridge["class"], json!(BRIDGE), "{j}");
    assert_eq!(bridge["shape"], json!(BRIDGE_SHAPE), "{j}");
    assert_eq!(bridge["label"], json!("Bridge"), "{j}");
    assert_eq!(bridge["complete"], json!(true), "{j}");
    assert_eq!(
        bridge["properties"].as_array().map(Vec::len),
        Some(2),
        "{j}"
    );
    assert_eq!(
        entry(&bridge["properties"], "path", NAME),
        &json!({ "path": NAME, "label": "name", "min": 1, "required": true, "filled": true }),
        "{j}"
    );
    assert_eq!(
        entry(&bridge["properties"], "path", LENGTH),
        &json!({ "path": LENGTH, "label": null, "min": 0, "required": false, "filled": true }),
        "{j}"
    );
    assert_eq!(profile(&j, INSPECTION)["complete"], json!(true), "{j}");

    // `east` has a name and an inspection date, no length and no owner:
    // complete for both, because neither is required.
    let j = standing(&state, Some(&bob), EAST, "").await;
    let asset_list = profile(&j, ASSET_LIST);
    assert_eq!(asset_list["complete"], json!(true), "{j}");
    let length = entry(&asset_list["classes"][0]["properties"], "path", LENGTH);
    assert_eq!(length["required"], json!(false), "{j}");
    assert_eq!(length["filled"], json!(false), "{j}");
    assert_eq!(profile(&j, INSPECTION)["complete"], json!(true), "{j}");

    // `south` has nothing: each profile names what it misses.
    let j = standing(&state, Some(&bob), SOUTH, "").await;
    assert_eq!(profile(&j, ASSET_LIST)["complete"], json!(false), "{j}");
    assert_eq!(missed(profile(&j, ASSET_LIST)), vec![NAME], "{j}");
    assert_eq!(missed(profile(&j, INSPECTION)), vec![INSPECTED], "{j}");
}

#[tokio::test]
async fn a_subclass_instance_belongs_and_another_class_does_not() {
    let (state, _alice, bob) = fixture();

    // A footbridge is a bridge, by the class hierarchy in the data.
    let j = standing(&state, Some(&bob), WEST, "").await;
    let asset_list = profile(&j, ASSET_LIST);
    assert_eq!(asset_list["classes"][0]["class"], json!(BRIDGE), "{j}");
    assert_eq!(missed(asset_list), vec![NAME], "{j}");

    // The asset list says nothing of a sensor: no class, and `complete` is
    // not a verdict. The inspection profile does.
    let j = standing(&state, Some(&bob), SENSOR_2, "").await;
    let asset_list = profile(&j, ASSET_LIST);
    assert_eq!(asset_list["classes"], json!([]), "{j}");
    assert_eq!(asset_list["complete"], Value::Null, "{j}");
    let inspection = profile(&j, INSPECTION);
    assert_eq!(inspection["classes"][0]["class"], json!(SENSOR), "{j}");
    assert_eq!(inspection["complete"], json!(false), "{j}");
    assert_eq!(missed(inspection), vec![UNIT], "{j}");

    // An instance the data says nothing of belongs to no class.
    let j = standing(&state, Some(&bob), "http://example.org/id/nowhere", "").await;
    for p in j["profiles"].as_array().expect("profiles") {
        assert_eq!(p["classes"], json!([]), "{j}");
        assert_eq!(p["complete"], Value::Null, "{j}");
    }
}

/// The two routes read "missing" alike: every instance the completeness list
/// names is incomplete here, and every other bridge is complete.
#[tokio::test]
async fn the_answer_agrees_with_the_completeness_counts() {
    let (state, _alice, bob) = fixture();
    let counts = get_json(
        &state,
        &format!(
            "/api/datasets/bridges/profiles/completeness?profile={}",
            url_encode(ASSET_LIST)
        ),
        Some(&bob),
    )
    .await;
    let listed: Vec<&str> = counts["missing"]["items"]
        .as_array()
        .expect("missing.items")
        .iter()
        .map(|m| m["instance"].as_str().unwrap_or_default())
        .collect();
    for bridge in [NORTH, SOUTH, EAST, WEST] {
        let j = standing(&state, Some(&bob), bridge, "").await;
        assert_eq!(
            profile(&j, ASSET_LIST)["complete"],
            json!(!listed.contains(&bridge)),
            "{bridge}: {j}"
        );
    }
}

#[tokio::test]
async fn a_dataset_without_profiles_answers_with_none() {
    let (state, _alice, bob) = bare_fixture();
    add_shapes(&state, "bridges", BASE, &base_ttl());
    let j = standing(&state, Some(&bob), NORTH, "").await;
    assert_eq!(j["profiles"], json!([]), "{j}");
}

// ─── Term alignment ──────────────────────────────────────────────────────────

#[tokio::test]
async fn data_in_other_terms_counts_when_alignment_is_asked_for() {
    let (state, _alice, bob) = fixture();
    add_graph(
        &state,
        "bridges",
        TERMS,
        GraphKind::Model,
        &format!(
            "{PREFIXES}\
             local:Brug owl:equivalentClass ex:Bridge .\n\
             local:naam skos:closeMatch ex:name .\n"
        ),
    );
    let far = "http://example.org/id/far";
    load(
        &state.store,
        DATA,
        &format!("{PREFIXES}id:far a local:Brug ; local:naam \"Verre brug\" .\n"),
    );

    // Not asked for: the profile's own terms say nothing of this node.
    let j = standing(&state, Some(&bob), far, "").await;
    assert_eq!(profile(&j, ASSET_LIST)["classes"], json!([]), "{j}");

    let j = standing(&state, Some(&bob), far, "&align=skos").await;
    let asset_list = profile(&j, ASSET_LIST);
    assert_eq!(asset_list["classes"][0]["class"], json!(BRIDGE), "{j}");
    assert_eq!(asset_list["complete"], json!(true), "{j}");
}

// ─── Who reads what ──────────────────────────────────────────────────────────

#[tokio::test]
async fn a_dataset_the_caller_may_not_see_is_not_found() {
    let (state, alice, bob) = fixture();
    make_dataset(&state, "vault", "alice", Visibility::Private);
    add_shapes(&state, "vault", BASE, &base_ttl());
    add_shapes(&state, "vault", ASSET_LIST, &asset_list_ttl(BASE));
    let vault = format!(
        "/api/datasets/vault/profiles/instance?instance={}",
        url_encode(NORTH)
    );
    for token in [Some(bob.as_str()), None] {
        let (st, text) = get(&state, &vault, token).await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{text}");
    }
    let (st, text) = get(&state, &vault, Some(&alice)).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    let (st, text) = get(
        &state,
        &format!(
            "/api/datasets/nowhere/profiles/instance?instance={}",
            url_encode(NORTH)
        ),
        Some(&alice),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{text}");

    // A public dataset answers without signing in.
    let j = standing(&state, None, SOUTH, "").await;
    assert_eq!(missed(profile(&j, ASSET_LIST)), vec![NAME], "{j}");

    // A profile held as a private graph is its readers' only.
    state
        .auth_db
        .set_dataset_graph_private("bridges", ASSET_LIST, true)
        .unwrap();
    for token in [Some(bob.as_str()), None] {
        let j = standing(&state, token, SOUTH, "").await;
        assert!(!has_entry(&j["profiles"], "profile", ASSET_LIST), "{j}");
        assert!(has_entry(&j["profiles"], "profile", INSPECTION), "{j}");
    }
    let j = standing(&state, Some(&alice), SOUTH, "").await;
    assert!(has_entry(&j["profiles"], "profile", ASSET_LIST), "{j}");
}

#[tokio::test]
async fn a_request_names_an_instance() {
    let (state, _alice, bob) = fixture();
    for uri in [
        "/api/datasets/bridges/profiles/instance".to_string(),
        "/api/datasets/bridges/profiles/instance?instance=".to_string(),
        "/api/datasets/bridges/profiles/instance?instance=north".to_string(),
        uri(NORTH, "&align=broader"),
    ] {
        let (st, text) = get(&state, &uri, Some(&bob)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{uri}: {text}");
    }
    // A blank node is named as the completeness list names one.
    let (st, text) = get(&state, &uri("_:b0", ""), Some(&bob)).await;
    assert_eq!(st, StatusCode::OK, "{text}");
}

const VAULT_BASE: &str = "http://example.org/shapes/vault/base";

/// The profile is in a public dataset, its base in a private one. The
/// profile is listed as withheld and not read against the instance; nothing
/// of the base reaches the caller.
#[tokio::test]
async fn a_profile_whose_base_the_caller_may_not_read_is_withheld() {
    let (state, alice, bob) = bare_fixture();
    add_shapes(&state, "bridges", ASSET_LIST, &asset_list_ttl(VAULT_BASE));
    make_dataset(&state, "vault", "alice", Visibility::Private);
    load(&state.store, VAULT_BASE, &base_ttl());
    state
        .auth_db
        .add_dataset_graph("vault", VAULT_BASE)
        .unwrap();

    for token in [Some(bob.as_str()), None] {
        let (st, text) = get(&state, &uri(SOUTH, ""), token).await;
        assert_eq!(st, StatusCode::OK, "{text}");
        assert!(!text.contains(VAULT_BASE), "{text}");
        assert!(!text.contains(BRIDGE), "{text}");
        let j: Value = serde_json::from_str(&text).unwrap();
        let asset_list = profile(&j, ASSET_LIST);
        assert_eq!(asset_list["withheld"], json!(true), "{j}");
        assert_eq!(asset_list["profile_of"], json!([]), "{j}");
        assert_eq!(asset_list["classes"], json!([]), "{j}");
        assert_eq!(asset_list["complete"], Value::Null, "{j}");
    }
    let j = standing(&state, Some(&alice), SOUTH, "").await;
    let asset_list = profile(&j, ASSET_LIST);
    assert_eq!(asset_list["withheld"], json!(false), "{j}");
    assert_eq!(missed(asset_list), vec![NAME], "{j}");
}

const PRIVATE_DATA: &str = "http://example.org/data/bridges/private";

/// The instance is read in the graphs the caller may read. A value held in
/// a private graph fills the path for its readers only; for anyone else the
/// answer is marked partial and names nothing of that graph.
#[tokio::test]
async fn a_private_data_graph_is_read_for_its_readers_only() {
    let (state, alice, bob) = fixture();
    load(
        &state.store,
        PRIVATE_DATA,
        "@prefix ex: <http://example.org/def/> .\n\
         <http://example.org/id/hidden> a ex:Bridge .\n\
         <http://example.org/id/south> ex:name \"South bridge\" .\n",
    );
    state
        .auth_db
        .add_dataset_graph("bridges", PRIVATE_DATA)
        .unwrap();
    state
        .auth_db
        .set_dataset_graph_private("bridges", PRIVATE_DATA, true)
        .unwrap();

    for token in [Some(bob.as_str()), None] {
        let (st, text) = get(&state, &uri(SOUTH, ""), token).await;
        assert_eq!(st, StatusCode::OK, "{text}");
        assert!(!text.contains(PRIVATE_DATA), "{text}");
        let j: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(j["partial"], json!(true), "{j}");
        assert_eq!(missed(profile(&j, ASSET_LIST)), vec![NAME], "{j}");

        // A node only the private graph types is no bridge to them.
        let j = standing(&state, token, "http://example.org/id/hidden", "").await;
        assert_eq!(profile(&j, ASSET_LIST)["classes"], json!([]), "{j}");
    }

    // alice reads it all: `south` has its name, and `hidden` is a bridge.
    let j = standing(&state, Some(&alice), SOUTH, "").await;
    assert_eq!(j["partial"], json!(false), "{j}");
    assert_eq!(profile(&j, ASSET_LIST)["complete"], json!(true), "{j}");
    let j = standing(&state, Some(&alice), "http://example.org/id/hidden", "").await;
    assert_eq!(missed(profile(&j, ASSET_LIST)), vec![NAME], "{j}");
}
