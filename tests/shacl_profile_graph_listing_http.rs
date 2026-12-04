//! Graph listings name the base of a requirement profile, through the real
//! router.
//!
//! * `GET /api/datasets/{id}/graphs`: a shapes graph that is a profile has
//!   `profile_of`, the graphs of its base. Its role stays `shapes`.
//! * `GET /api/models/{id}/versions` and `…/versions/{ver}`: the graphs of a
//!   version that are profiles are listed in `sub_graph_profiles`, each with
//!   its base.
//!
//! Both are additive: a dataset or a version without a profile lists exactly
//! as it did. A base the caller may not read is not named.

mod common;
#[path = "common/profile_fixture.rs"]
mod profile_fixture;

use axum::http::StatusCode;
use open_triplestore::auth::models::Visibility;
use profile_fixture::*;
use serde_json::{json, Value};

const GRAPHS: &str = "/api/datasets/bridges/graphs";

/// The keys of a listing entry, sorted.
fn keys(entry: &Value) -> Vec<&str> {
    let mut keys: Vec<&str> = entry
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    keys
}

const AS_BEFORE: [&str; 4] = ["graph_iri", "graph_role", "private", "triple_count"];

// ─── A dataset's graphs ──────────────────────────────────────────────────────

#[tokio::test]
async fn a_dataset_s_graph_listing_names_the_base_of_a_profile() {
    let (state, alice, bob) = fixture();
    for token in [Some(alice.as_str()), Some(bob.as_str()), None] {
        let j = get_json(&state, GRAPHS, token).await;
        assert_eq!(j.as_array().map(Vec::len), Some(4), "{j}");

        // A profile is a shapes graph that names its base.
        for profile in [ASSET_LIST, INSPECTION] {
            let e = entry(&j, "graph_iri", profile);
            assert_eq!(e["graph_role"], json!("shapes"), "{j}");
            assert_eq!(e["profile_of"], json!([BASE]), "{j}");
        }
        // The base and the data are listed as they always were.
        let base = entry(&j, "graph_iri", BASE);
        assert_eq!(base["graph_role"], json!("shapes"), "{j}");
        assert_eq!(keys(base), AS_BEFORE, "{j}");
        assert_eq!(keys(entry(&j, "graph_iri", DATA)), AS_BEFORE, "{j}");
    }
}

#[tokio::test]
async fn a_dataset_without_a_profile_lists_as_before() {
    let (state, _alice, bob) = bare_fixture();
    add_shapes(&state, "bridges", BASE, &base_ttl());
    let j = get_json(&state, GRAPHS, Some(&bob)).await;
    assert_eq!(j.as_array().map(Vec::len), Some(2), "{j}");
    for e in j.as_array().unwrap() {
        assert_eq!(keys(e), AS_BEFORE, "{j}");
    }
}

const VAULT_BASE: &str = "http://example.org/shapes/vault/base";

/// The profile is in a public dataset, its base in a private one: the
/// listing says the graph is a profile, and names its base to its readers
/// only.
#[tokio::test]
async fn a_base_the_caller_may_not_read_is_not_named() {
    let (state, alice, bob) = bare_fixture();
    add_shapes(&state, "bridges", ASSET_LIST, &asset_list_ttl(VAULT_BASE));
    make_dataset(&state, "vault", "alice", Visibility::Private);
    load(&state.store, VAULT_BASE, &base_ttl());
    state
        .auth_db
        .add_dataset_graph("vault", VAULT_BASE)
        .unwrap();

    for token in [Some(bob.as_str()), None] {
        let (st, text) = get(&state, GRAPHS, token).await;
        assert_eq!(st, StatusCode::OK, "{text}");
        assert!(!text.contains(VAULT_BASE), "{text}");
        let j: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            entry(&j, "graph_iri", ASSET_LIST)["profile_of"],
            json!([]),
            "{j}"
        );
    }
    let j = get_json(&state, GRAPHS, Some(&alice)).await;
    assert_eq!(
        entry(&j, "graph_iri", ASSET_LIST)["profile_of"],
        json!([VAULT_BASE]),
        "{j}"
    );
}

// ─── A model version's graphs ────────────────────────────────────────────────

#[tokio::test]
async fn a_model_version_names_its_profile_graphs() {
    let (state, _alice, bob) = bare_fixture();
    model(&state, true);
    // An earlier version with shapes and no profile.
    version(&state, "0.9", &["shapes"]);
    load(
        &state.store,
        &format!("{}/shapes", version_graph(&state, "0.9")),
        &base_ttl(),
    );
    let (shapes, profile, ontology) = profiled_version(&state);
    let expected = json!([{ "graph_iri": profile, "profile_of": [shapes] }]);

    for token in [Some(bob.as_str()), None] {
        let j = get_json(&state, "/api/models/m1/versions/1.0", token).await;
        assert_eq!(j["sub_graph_profiles"], expected, "{j}");
        // The list of sub-graphs is the list it was.
        assert_eq!(j["sub_graphs"], json!([ontology, profile, shapes]), "{j}");

        // A version without a profile has no such list.
        let j = get_json(&state, "/api/models/m1/versions/0.9", token).await;
        assert!(j.get("sub_graph_profiles").is_none(), "{j}");

        let j = get_json(&state, "/api/models/m1/versions", token).await;
        assert_eq!(
            entry(&j, "version", "1.0")["sub_graph_profiles"],
            expected,
            "{j}"
        );
        assert!(
            entry(&j, "version", "0.9")
                .get("sub_graph_profiles")
                .is_none(),
            "{j}"
        );
    }
}
