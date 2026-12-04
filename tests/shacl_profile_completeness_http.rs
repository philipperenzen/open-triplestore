//! `GET /api/datasets/{id}/profiles/completeness` — how complete a dataset is
//! for one requirement profile, through the real router.
//!
//! Per class of the profile: the number of instances (subclasses included),
//! per path how many have it filled, and a paged list of the instances that
//! miss a required value. `sh:minCount 1` is required; `sh:minCount 0` is
//! relevant and counted, and never puts an instance on the list.
//!
//! It is a count, not a validation run: it records nothing. It is a read by
//! the rule of every other read: the counts cover the graphs the caller may
//! read (`partial` says when that is not all of the dataset), a profile they
//! may not read is not found, and one whose base they may not read is
//! refused without naming the base.

mod common;
#[path = "common/profile_fixture.rs"]
mod profile_fixture;

use axum::http::StatusCode;
use common::url_encode;
use open_triplestore::auth::models::{GraphKind, Visibility};
use open_triplestore::server::AppState;
use profile_fixture::*;
use serde_json::{json, Value};

fn uri(profile: &str, more: &str) -> String {
    format!(
        "/api/datasets/bridges/profiles/completeness?profile={}{more}",
        url_encode(profile)
    )
}

async fn completeness(state: &AppState, token: Option<&str>, profile: &str, more: &str) -> Value {
    get_json(state, &uri(profile, more), token).await
}

/// The counted class of the answer for `class`.
fn class<'a>(j: &'a Value, class: &str) -> &'a Value {
    entry(&j["classes"], "class", class)
}

/// The counted path of a class for `path`.
fn property<'a>(class: &'a Value, path: &str) -> &'a Value {
    entry(&class["properties"], "path", path)
}

/// The listed instances as `(instance, paths missed)`.
fn missing(j: &Value) -> Vec<(String, Vec<String>)> {
    j["missing"]["items"]
        .as_array()
        .expect("missing.items")
        .iter()
        .map(|m| {
            (
                m["instance"].as_str().unwrap_or_default().to_string(),
                m["paths"]
                    .as_array()
                    .expect("paths")
                    .iter()
                    .map(|p| p.as_str().unwrap_or_default().to_string())
                    .collect(),
            )
        })
        .collect()
}

fn miss(instance: &str, paths: &[&str]) -> (String, Vec<String>) {
    (
        instance.to_string(),
        paths.iter().map(|p| p.to_string()).collect(),
    )
}

// ─── The count ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn instances_and_filled_paths_are_counted_per_class() {
    let (state, _alice, bob) = fixture();
    let j = completeness(&state, Some(&bob), ASSET_LIST, "").await;
    assert_eq!(j["dataset"], json!("bridges"), "{j}");
    assert_eq!(j["profile"], json!(ASSET_LIST), "{j}");
    assert_eq!(j["title"], json!("Asset list"), "{j}");
    assert_eq!(j["profile_of"], json!([BASE]), "{j}");
    assert_eq!(j["partial"], json!(false), "{j}");

    // Four bridges: the footbridge is one, by the class hierarchy. Two have a
    // name, two a length; the two with a name miss nothing that is required.
    assert_eq!(j["classes"].as_array().map(Vec::len), Some(1), "{j}");
    let bridge = class(&j, BRIDGE);
    assert_eq!(bridge["shape"], json!(BRIDGE_SHAPE), "{j}");
    assert_eq!(bridge["label"], json!("Bridge"), "{j}");
    assert_eq!(bridge["instances"], json!(4), "{j}");
    assert_eq!(bridge["complete"], json!(2), "{j}");
    assert_eq!(
        property(bridge, NAME),
        &json!({ "path": NAME, "label": "name", "min": 1, "required": true, "filled": 2 }),
        "{j}"
    );
    // A relevant path is counted like a required one.
    assert_eq!(
        property(bridge, LENGTH),
        &json!({ "path": LENGTH, "label": null, "min": 0, "required": false, "filled": 2 }),
        "{j}"
    );

    // The list holds who misses a required value, and only that: `east` has
    // no length, which the asset list does not require.
    assert_eq!(j["missing"]["total"], json!(2), "{j}");
    assert_eq!(j["missing"]["limit"], json!(50), "{j}");
    assert_eq!(j["missing"]["offset"], json!(0), "{j}");
    assert_eq!(
        missing(&j),
        vec![miss(SOUTH, &[NAME]), miss(WEST, &[NAME])],
        "{j}"
    );
    let first = &j["missing"]["items"][0];
    assert_eq!(first["class"], json!(BRIDGE), "{j}");
    assert_eq!(first["shape"], json!(BRIDGE_SHAPE), "{j}");
}

#[tokio::test]
async fn the_list_is_paged_and_filtered() {
    let (state, _alice, bob) = fixture();

    // The inspection is about two classes; the list runs through both.
    let j = completeness(&state, Some(&bob), INSPECTION, "").await;
    assert_eq!(class(&j, BRIDGE)["complete"], json!(2), "{j}");
    assert_eq!(class(&j, SENSOR)["instances"], json!(2), "{j}");
    assert_eq!(class(&j, SENSOR)["complete"], json!(1), "{j}");
    assert_eq!(j["missing"]["total"], json!(3), "{j}");
    assert_eq!(
        missing(&j),
        vec![
            miss(SOUTH, &[INSPECTED]),
            miss(WEST, &[INSPECTED]),
            miss(SENSOR_2, &[UNIT]),
        ],
        "{j}"
    );

    // A page of it: the total stays, and so do the counts.
    let j = completeness(&state, Some(&bob), INSPECTION, "&limit=1&offset=1").await;
    assert_eq!(j["missing"]["total"], json!(3), "{j}");
    assert_eq!(j["missing"]["limit"], json!(1), "{j}");
    assert_eq!(j["missing"]["offset"], json!(1), "{j}");
    assert_eq!(missing(&j), vec![miss(WEST, &[INSPECTED])], "{j}");
    assert_eq!(class(&j, BRIDGE)["instances"], json!(4), "{j}");

    // By class, and by the path missed.
    let j = completeness(
        &state,
        Some(&bob),
        INSPECTION,
        &format!("&class={}", url_encode(SENSOR)),
    )
    .await;
    assert_eq!(j["missing"]["total"], json!(1), "{j}");
    assert_eq!(missing(&j), vec![miss(SENSOR_2, &[UNIT])], "{j}");
    let j = completeness(
        &state,
        Some(&bob),
        INSPECTION,
        &format!("&path={}", url_encode(INSPECTED)),
    )
    .await;
    assert_eq!(j["missing"]["total"], json!(2), "{j}");
    assert_eq!(
        missing(&j),
        vec![miss(SOUTH, &[INSPECTED]), miss(WEST, &[INSPECTED])],
        "{j}"
    );

    // A page is at most 500 long.
    let j = completeness(&state, Some(&bob), INSPECTION, "&limit=100000").await;
    assert_eq!(j["missing"]["limit"], json!(500), "{j}");
}

/// The class hierarchy of the model version a dataset conforms to counts as
/// the dataset's own does.
#[tokio::test]
async fn the_class_hierarchy_of_the_dataset_s_model_version_is_followed() {
    let (state, _alice, bob) = fixture();
    load(
        &state.store,
        DATA,
        "@prefix ex: <http://example.org/def/> .\n\
         <http://example.org/id/far> a ex:Viaduct ; ex:name \"Far viaduct\" .\n",
    );
    let j = completeness(&state, Some(&bob), ASSET_LIST, "").await;
    assert_eq!(class(&j, BRIDGE)["instances"], json!(4), "{j}");

    // The version's ontology says a viaduct is a bridge.
    model(&state, true);
    profiled_version(&state);
    state
        .auth_db
        .update_dataset_conformance("bridges", Some("m1"), Some("1.0"))
        .unwrap();
    let j = completeness(&state, Some(&bob), ASSET_LIST, "").await;
    assert_eq!(class(&j, BRIDGE)["instances"], json!(5), "{j}");
    assert_eq!(property(class(&j, BRIDGE), NAME)["filled"], json!(3), "{j}");
}

/// A count is no validation run: nothing is recorded, no graph is written.
#[tokio::test]
async fn a_count_records_nothing() {
    let (state, alice, _bob) = fixture();
    let graphs = |state: &AppState| {
        let mut g: Vec<String> = state
            .store
            .named_graphs()
            .unwrap()
            .iter()
            .map(|g| g.as_str().to_string())
            .collect();
        g.sort();
        g
    };
    let before = (graphs(&state), state.store.len().unwrap());
    completeness(&state, Some(&alice), ASSET_LIST, "").await;
    completeness(&state, Some(&alice), INSPECTION, "&align=skos").await;
    assert_eq!((graphs(&state), state.store.len().unwrap()), before);

    let history = get_json(
        &state,
        "/api/datasets/bridges/validation/history",
        Some(&alice),
    )
    .await;
    assert_eq!(history, json!([]), "{history}");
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
             local:naam skos:closeMatch ex:name .\n\
             local:lengteklasse skos:relatedMatch ex:length .\n"
        ),
    );
    // A bridge in the local model's terms: its name counts under alignment,
    // its length class, a related term only, never does.
    load(
        &state.store,
        DATA,
        &format!(
            "{PREFIXES}\
             id:far a local:Brug ; local:naam \"Verre brug\" ; local:lengteklasse \"long\" .\n"
        ),
    );

    // Not asked for: the data is counted in the profile's own terms.
    let j = completeness(&state, Some(&bob), ASSET_LIST, "").await;
    let bridge = class(&j, BRIDGE);
    assert_eq!(bridge["instances"], json!(4), "{j}");
    assert_eq!(property(bridge, NAME)["filled"], json!(2), "{j}");
    assert!(!j.to_string().contains("aligned"), "{j}");

    let j = completeness(&state, Some(&bob), ASSET_LIST, "&align=skos").await;
    let bridge = class(&j, BRIDGE);
    assert_eq!(bridge["instances"], json!(5), "{j}");
    assert_eq!(bridge["complete"], json!(3), "{j}");
    assert_eq!(
        bridge["aligned"],
        json!([{ "term": "http://example.org/local/Brug", "via": "owl:equivalentClass" }]),
        "{j}"
    );
    // Every aligned match is reported as one, with what it filled.
    let name = property(bridge, NAME);
    assert_eq!(name["filled"], json!(3), "{j}");
    assert_eq!(
        name["aligned"],
        json!([{
            "term": "http://example.org/local/naam",
            "via": "skos:closeMatch",
            "filled": 1,
        }]),
        "{j}"
    );
    let length = property(bridge, LENGTH);
    assert_eq!(length["filled"], json!(2), "{j}");
    assert!(length.get("aligned").is_none(), "{j}");
    assert_eq!(
        missing(&j),
        vec![miss(SOUTH, &[NAME]), miss(WEST, &[NAME])],
        "{j}"
    );
}

// ─── Who reads what ──────────────────────────────────────────────────────────

#[tokio::test]
async fn a_dataset_or_profile_the_caller_may_not_see_is_not_found() {
    let (state, alice, bob) = fixture();
    make_dataset(&state, "vault", "alice", Visibility::Private);
    add_shapes(&state, "vault", BASE, &base_ttl());
    add_shapes(&state, "vault", ASSET_LIST, &asset_list_ttl(BASE));
    let vault = format!(
        "/api/datasets/vault/profiles/completeness?profile={}",
        url_encode(ASSET_LIST)
    );

    // A private dataset answers as one that does not exist.
    for token in [Some(bob.as_str()), None] {
        let (st, text) = get(&state, &vault, token).await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{text}");
    }
    let (st, text) = get(&state, &vault, Some(&alice)).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    let (st, text) = get(
        &state,
        &format!(
            "/api/datasets/nowhere/profiles/completeness?profile={}",
            url_encode(ASSET_LIST)
        ),
        Some(&alice),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{text}");

    // A public dataset is counted without signing in.
    let j = completeness(&state, None, ASSET_LIST, "").await;
    assert_eq!(class(&j, BRIDGE)["instances"], json!(4), "{j}");

    // A graph that is no profile, or none of this dataset, is not found.
    for graph in [BASE, DATA, "http://example.org/shapes/profile/unknown"] {
        let (st, text) = get(&state, &uri(graph, ""), Some(&alice)).await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{graph}: {text}");
    }

    // A profile held as a private graph is its readers' only; to anyone else
    // it answers as a graph that is no profile.
    state
        .auth_db
        .set_dataset_graph_private("bridges", ASSET_LIST, true)
        .unwrap();
    for token in [Some(bob.as_str()), None] {
        let (st, text) = get(&state, &uri(ASSET_LIST, ""), token).await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{text}");
    }
    let (st, text) = get(&state, &uri(ASSET_LIST, ""), Some(&alice)).await;
    assert_eq!(st, StatusCode::OK, "{text}");
}

#[tokio::test]
async fn a_request_names_a_profile_by_its_graph_iri() {
    let (state, _alice, bob) = fixture();
    for uri in [
        "/api/datasets/bridges/profiles/completeness".to_string(),
        "/api/datasets/bridges/profiles/completeness?profile=".to_string(),
        "/api/datasets/bridges/profiles/completeness?profile=asset-list".to_string(),
        uri(ASSET_LIST, "&align=broader"),
        uri(ASSET_LIST, "&limit=many"),
    ] {
        let (st, text) = get(&state, &uri, Some(&bob)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{uri}: {text}");
    }
}

const VAULT_BASE: &str = "http://example.org/shapes/vault/base";

/// The profile is in a public dataset, its base in a private one. A profile
/// is not counted without its base, and the refusal does not name the base.
#[tokio::test]
async fn a_profile_whose_base_the_caller_may_not_read_is_refused() {
    let (state, alice, bob) = bare_fixture();
    add_shapes(&state, "bridges", ASSET_LIST, &asset_list_ttl(VAULT_BASE));
    make_dataset(&state, "vault", "alice", Visibility::Private);
    load(&state.store, VAULT_BASE, &base_ttl());
    state
        .auth_db
        .add_dataset_graph("vault", VAULT_BASE)
        .unwrap();

    for token in [Some(bob.as_str()), None] {
        let (st, text) = get(&state, &uri(ASSET_LIST, ""), token).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{text}");
        assert!(!text.contains(VAULT_BASE), "{text}");
        assert!(!text.contains(BRIDGE), "{text}");
    }
    let j = completeness(&state, Some(&alice), ASSET_LIST, "").await;
    assert_eq!(j["profile_of"], json!([VAULT_BASE]), "{j}");
    assert_eq!(class(&j, BRIDGE)["instances"], json!(4), "{j}");
}

const PRIVATE_DATA: &str = "http://example.org/data/bridges/private";

/// The counts cover the graphs the caller may read. A viewer of a dataset
/// with a private graph gets the count of the rest, marked partial; no
/// instance of the private graph is counted or listed for them.
#[tokio::test]
async fn a_private_data_graph_is_counted_for_its_readers_only() {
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
        let (st, text) = get(&state, &uri(ASSET_LIST, ""), token).await;
        assert_eq!(st, StatusCode::OK, "{text}");
        assert!(!text.contains("http://example.org/id/hidden"), "{text}");
        assert!(!text.contains(PRIVATE_DATA), "{text}");
        let j: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(j["partial"], json!(true), "{j}");
        assert_eq!(class(&j, BRIDGE)["instances"], json!(4), "{j}");
        assert_eq!(
            missing(&j),
            vec![miss(SOUTH, &[NAME]), miss(WEST, &[NAME])],
            "{j}"
        );
    }

    // alice reads it all: one bridge more, and `south` has its name.
    let j = completeness(&state, Some(&alice), ASSET_LIST, "").await;
    assert_eq!(j["partial"], json!(false), "{j}");
    assert_eq!(class(&j, BRIDGE)["instances"], json!(5), "{j}");
    assert_eq!(
        missing(&j),
        vec![
            miss("http://example.org/id/hidden", &[NAME]),
            miss(WEST, &[NAME]),
        ],
        "{j}"
    );
}
