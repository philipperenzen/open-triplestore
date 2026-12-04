//! `GET /api/shacl/profiles` — the requirement profiles of a dataset or of a
//! model version, through the real router.
//!
//! A requirement profile is a small shapes graph on top of a base: it
//! restates node shapes of the base by the same IRI and says, per path, what
//! one use of the data needs (`sh:minCount 1`: required; `sh:minCount 0`:
//! relevant, not required). The route gives each profile in scope read
//! against its base:
//!
//! * per class the paths asked for, each with the base's side of it;
//! * what does not line up, as findings;
//! * the class from the base shape's target, and `null` where the target
//!   names none: it is never guessed;
//! * on request (`align=skos`) the terms a model graph links to a profile's
//!   terms as meaning the same.
//!
//! It is a read by the rule of every other read: a dataset or model the
//! caller may not see is not found, a graph they may not read is not listed,
//! and a profile whose base they may not read is listed as withheld with
//! nothing of the base.

mod common;
#[path = "common/profile_fixture.rs"]
mod profile_fixture;

use axum::http::StatusCode;
use open_triplestore::auth::models::{GraphKind, Visibility};
use profile_fixture::*;
use serde_json::{json, Value};

const LIST: &str = "/api/shacl/profiles?dataset=bridges";

/// The class entry of `profile` for `class`.
fn class<'a>(profile: &'a Value, class: &str) -> &'a Value {
    entry(&profile["classes"], "class", class)
}

/// The property entry of a class entry for `path`.
fn property<'a>(class: &'a Value, path: &str) -> &'a Value {
    entry(&class["properties"], "path", path)
}

/// A profile's findings as `(code, shape, path)`, sorted.
fn findings(profile: &Value) -> Vec<(String, String, String)> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let mut out: Vec<(String, String, String)> = profile["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .map(|f| (text(&f["code"]), text(&f["shape"]), text(&f["path"])))
        .collect();
    out.sort();
    out
}

// ─── What a profile asks for ─────────────────────────────────────────────────

#[tokio::test]
async fn a_dataset_lists_its_profiles_read_against_the_base() {
    let (state, _alice, bob) = fixture();
    let j = get_json(&state, LIST, Some(&bob)).await;
    assert_eq!(j["dataset"], json!("bridges"), "{j}");
    assert!(j.get("model").is_none(), "{j}");

    // The two profiles, and not the base they sit on.
    let profiles = &j["profiles"];
    assert_eq!(profiles.as_array().map(Vec::len), Some(2), "{j}");
    assert!(!has_entry(profiles, "graph_iri", BASE), "{j}");

    // The asset list says what it is, and names its base.
    let asset_list = entry(profiles, "graph_iri", ASSET_LIST);
    assert_eq!(asset_list["title"], json!("Asset list"), "{j}");
    assert_eq!(
        asset_list["description"],
        json!("What the asset list needs of a bridge."),
        "{j}"
    );
    assert_eq!(asset_list["version"], json!("1.2"), "{j}");
    assert_eq!(asset_list["source"], json!("dataset"), "{j}");
    assert_eq!(asset_list["profile_of"], json!([BASE]), "{j}");
    assert_eq!(asset_list["withheld"], json!(false), "{j}");
    assert_eq!(asset_list["findings"], json!([]), "{j}");

    // One class: the one the base shape targets. The profile names no target.
    assert_eq!(
        asset_list["classes"].as_array().map(Vec::len),
        Some(1),
        "{j}"
    );
    let bridge = class(asset_list, BRIDGE);
    assert_eq!(bridge["shape"], json!(BRIDGE_SHAPE), "{j}");
    assert_eq!(bridge["label"], json!("Bridge"), "{j}");
    assert!(bridge.get("class_predicate").is_none(), "{j}");

    // A required path and a relevant one, each with the base's side of it.
    assert_eq!(
        property(bridge, NAME),
        &json!({
            "path": NAME,
            "label": "name",
            "min": 1,
            "max": null,
            "required": true,
            "in_base": true,
            "base": { "min": 1, "max": 1, "datatype": XSD_STRING, "node_kind": null },
        }),
        "{j}"
    );
    assert_eq!(
        property(bridge, LENGTH),
        &json!({
            "path": LENGTH,
            "label": null,
            "min": 0,
            "max": null,
            "required": false,
            "in_base": true,
            "base": { "min": null, "max": 1, "datatype": XSD_DECIMAL, "node_kind": null },
        }),
        "{j}"
    );

    // The inspection names nothing: it is a profile by what it restates. It
    // is about two classes.
    let inspection = entry(profiles, "graph_iri", INSPECTION);
    assert!(inspection["title"].is_null(), "{j}");
    assert_eq!(inspection["profile_of"], json!([BASE]), "{j}");
    assert_eq!(inspection["findings"], json!([]), "{j}");
    assert_eq!(
        inspection["classes"].as_array().map(Vec::len),
        Some(2),
        "{j}"
    );
    let bridge = class(inspection, BRIDGE);
    assert_eq!(property(bridge, INSPECTED)["required"], json!(true), "{j}");
    let owner = property(bridge, OWNER);
    assert_eq!(owner["required"], json!(false), "{j}");
    assert_eq!(owner["base"]["node_kind"], json!(SH_IRI), "{j}");
    let sensor = class(inspection, SENSOR);
    assert_eq!(sensor["shape"], json!(SENSOR_SHAPE), "{j}");
    assert_eq!(property(sensor, UNIT)["required"], json!(true), "{j}");
}

/// With `unasked=true` each class also lists the rest of its base shape: the
/// paths the base states and the profile leaves alone. A matrix of
/// properties against profiles needs them, to show what no purpose asks for.
#[tokio::test]
async fn the_rest_of_the_base_shape_comes_on_request() {
    let (state, _alice, bob) = fixture();

    // Not asked for: the key is not there, and the listing is as it was.
    let plain = get_json(&state, LIST, Some(&bob)).await;
    let bridge = class(entry(&plain["profiles"], "graph_iri", ASSET_LIST), BRIDGE);
    assert!(bridge.get("unasked").is_none(), "{plain}");

    let j = get_json(&state, &format!("{LIST}&unasked=true"), Some(&bob)).await;
    let asset_list = entry(&j["profiles"], "graph_iri", ASSET_LIST);
    let bridge = class(asset_list, BRIDGE);
    // The base lists name, length, inspected and owner; the asset list asks
    // for the first two.
    let rest = bridge["unasked"].as_array().expect("unasked");
    let mut paths: Vec<&str> = rest.iter().filter_map(|u| u["path"].as_str()).collect();
    paths.sort();
    assert_eq!(paths, vec![INSPECTED, OWNER], "{j}");
    assert_eq!(
        entry(&bridge["unasked"], "path", OWNER),
        &json!({
            "path": OWNER,
            "label": null,
            "base": { "min": null, "max": 1, "datatype": null, "node_kind": SH_IRI },
        }),
        "{j}"
    );
    // What the profile asks for is the same with and without it.
    assert_eq!(
        bridge["properties"],
        class(entry(&plain["profiles"], "graph_iri", ASSET_LIST), BRIDGE)["properties"],
        "{j}"
    );

    // The inspection asks for everything the sensor shape lists.
    let sensor = class(entry(&j["profiles"], "graph_iri", INSPECTION), SENSOR);
    assert_eq!(sensor["unasked"], json!([]), "{j}");

    // Any other value is refused.
    let (st, text) = get(&state, &format!("{LIST}&unasked=yes"), Some(&bob)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{text}");
}

#[tokio::test]
async fn labels_and_titles_come_in_the_language_asked_for() {
    let (state, _alice, bob) = fixture();
    let j = get_json(&state, &format!("{LIST}&lang=nl"), Some(&bob)).await;
    let asset_list = entry(&j["profiles"], "graph_iri", ASSET_LIST);
    assert_eq!(asset_list["title"], json!("Objectenlijst"), "{j}");
    // No Dutch description: the one there is.
    assert_eq!(
        asset_list["description"],
        json!("What the asset list needs of a bridge."),
        "{j}"
    );
    let bridge = class(asset_list, BRIDGE);
    assert_eq!(bridge["label"], json!("Brug"), "{j}");
    assert_eq!(property(bridge, NAME)["label"], json!("naam"), "{j}");
}

/// A dataset without a profile answers an empty list, and one that holds no
/// shapes at all does too.
#[tokio::test]
async fn a_dataset_without_a_profile_lists_none() {
    let (state, _alice, bob) = bare_fixture();
    let j = get_json(&state, LIST, Some(&bob)).await;
    assert_eq!(j, json!({ "dataset": "bridges", "profiles": [] }));

    add_shapes(&state, "bridges", BASE, &base_ttl());
    let j = get_json(&state, LIST, Some(&bob)).await;
    assert_eq!(j["profiles"], json!([]), "{j}");
}

// ─── Findings ────────────────────────────────────────────────────────────────

const LOOSE: &str = "http://example.org/shapes/profile/loose";
const TUNNEL_SHAPE: &str = "http://example.org/shapes/base#Tunnel";
const ODD_SHAPE: &str = "http://example.org/shapes/base#Odd";
const CULVERT_SHAPE: &str = "http://example.org/shapes/base#Culvert";
const COLOUR: &str = "http://example.org/def/colour";

/// The base with two shapes whose target is a SPARQL query: one of the form
/// `?this <predicate> <Class>`, one that selects through a second node.
fn base_with_sparql_targets() -> String {
    format!(
        "{}\
         shape:Culvert a sh:NodeShape ;\n\
           sh:target [ a sh:SPARQLTarget ; sh:select \"SELECT ?this WHERE {{ ?this \
             <http://example.org/def/kind> <http://example.org/def/Culvert> }}\" ] ;\n\
           sh:property [ sh:path ex:name ] .\n\
         shape:Odd a sh:NodeShape ;\n\
           sh:target [ a sh:SPARQLTarget ; sh:select \"SELECT ?this WHERE {{ ?this \
             <http://example.org/def/part> ?p . ?p a <http://example.org/def/Deck> }}\" ] ;\n\
           sh:property [ sh:path ex:name ] .\n",
        base_ttl()
    )
}

/// A profile that does not line up with its base: a looser cardinality than
/// the base's, a path the base shape does not list, a shape the base does
/// not state, and a shape whose target names no class.
fn loose_ttl() -> String {
    format!(
        "{PREFIXES}\
         <{LOOSE}> a owl:Ontology ; owl:imports <{BASE}> .\n\
         shape:Bridge a sh:NodeShape ;\n\
           sh:property [ sh:path ex:name ; sh:minCount 0 ; sh:maxCount 3 ] ,\n\
                       [ sh:path ex:colour ; sh:minCount 1 ] .\n\
         shape:Tunnel a sh:NodeShape ;\n\
           sh:property [ sh:path ex:name ; sh:minCount 1 ] .\n\
         shape:Culvert a sh:NodeShape ;\n\
           sh:property [ sh:path ex:name ; sh:minCount 1 ] .\n\
         shape:Odd a sh:NodeShape ;\n\
           sh:property [ sh:path ex:name ; sh:minCount 1 ] .\n"
    )
}

#[tokio::test]
async fn findings_name_what_does_not_line_up_with_the_base() {
    let (state, _alice, bob) = bare_fixture();
    add_shapes(&state, "bridges", BASE, &base_with_sparql_targets());
    add_shapes(&state, "bridges", LOOSE, &loose_ttl());
    let j = get_json(&state, LIST, Some(&bob)).await;
    let loose = entry(&j["profiles"], "graph_iri", LOOSE);

    let finding = |code: &str, shape: &str, path: &str| {
        (code.to_string(), shape.to_string(), path.to_string())
    };
    assert_eq!(
        findings(loose),
        vec![
            finding("max_count_above_base", BRIDGE_SHAPE, NAME),
            finding("min_count_below_base", BRIDGE_SHAPE, NAME),
            finding("no_resolvable_target", ODD_SHAPE, ""),
            finding("path_not_in_base", BRIDGE_SHAPE, COLOUR),
            finding("shape_not_in_base", TUNNEL_SHAPE, ""),
        ],
        "{j}"
    );
    // A cardinality finding gives both sides, and every finding says what it
    // is in words.
    let lower = entry(&loose["findings"], "code", "min_count_below_base");
    assert_eq!(lower["profile"], json!(0), "{j}");
    assert_eq!(lower["base"], json!(1), "{j}");
    for f in loose["findings"].as_array().unwrap() {
        assert!(!f["message"].as_str().unwrap_or_default().is_empty(), "{f}");
    }

    // A path the base does not list is given, and flagged.
    let colour = property(class(loose, BRIDGE), COLOUR);
    assert_eq!(colour["in_base"], json!(false), "{j}");
    assert!(colour["base"].is_null(), "{j}");
    assert_eq!(colour["required"], json!(true), "{j}");

    // A SPARQL target of the form `?this <predicate> <Class>` names its
    // class, and the predicate that is not `rdf:type`.
    let culvert = class(loose, "http://example.org/def/Culvert");
    assert_eq!(culvert["shape"], json!(CULVERT_SHAPE), "{j}");
    assert_eq!(
        culvert["class_predicate"],
        json!("http://example.org/def/kind"),
        "{j}"
    );

    // Any other target names no class: the shape is listed with `class:
    // null`, and no class is guessed from its name or its query.
    for shape in [ODD_SHAPE, TUNNEL_SHAPE] {
        let e = entry(&loose["classes"], "shape", shape);
        assert!(e["class"].is_null(), "{shape}: {j}");
        assert_eq!(e["properties"][0]["path"], json!(NAME), "{shape}: {j}");
    }
}

// ─── A model version ─────────────────────────────────────────────────────────

#[tokio::test]
async fn a_model_version_lists_its_profiles() {
    let (state, _alice, bob) = bare_fixture();
    model(&state, true);
    let (shapes, profile, _ontology) = profiled_version(&state);

    for uri in [
        "/api/shacl/profiles?model=m1&version=1.0",
        // No version: the latest published one.
        "/api/shacl/profiles?model=m1",
    ] {
        let j = get_json(&state, uri, Some(&bob)).await;
        assert_eq!(j["model"], json!("m1"), "{uri}: {j}");
        assert_eq!(j["version"], json!("1.0"), "{uri}: {j}");
        assert!(j.get("dataset").is_none(), "{uri}: {j}");
        assert_eq!(
            j["profiles"].as_array().map(Vec::len),
            Some(1),
            "{uri}: {j}"
        );
        let p = entry(&j["profiles"], "graph_iri", &profile);
        assert_eq!(p["source"], json!("model"), "{uri}: {j}");
        assert_eq!(p["title"], json!("Asset list"), "{uri}: {j}");
        assert_eq!(p["profile_of"], json!([shapes]), "{uri}: {j}");
        assert_eq!(p["findings"], json!([]), "{uri}: {j}");
        let bridge = class(p, BRIDGE);
        assert_eq!(property(bridge, NAME)["required"], json!(true), "{uri}");
        assert_eq!(property(bridge, LENGTH)["required"], json!(false), "{uri}");
    }
}

/// A dataset that conforms to a model version is validated against that
/// version's shapes, so its profiles are the dataset's too.
#[tokio::test]
async fn a_dataset_lists_the_profiles_of_the_model_version_it_conforms_to() {
    let (state, _alice, bob) = bare_fixture();
    model(&state, true);
    let (shapes, profile, _ontology) = profiled_version(&state);
    add_shapes(&state, "bridges", BASE, &base_ttl());
    add_shapes(&state, "bridges", INSPECTION, &inspection_ttl());
    state
        .auth_db
        .update_dataset_conformance("bridges", Some("m1"), Some("1.0"))
        .unwrap();

    let j = get_json(&state, LIST, Some(&bob)).await;
    let own = entry(&j["profiles"], "graph_iri", INSPECTION);
    assert_eq!(own["source"], json!("dataset"), "{j}");
    let of_model = entry(&j["profiles"], "graph_iri", &profile);
    assert_eq!(of_model["source"], json!("model"), "{j}");
    assert_eq!(of_model["profile_of"], json!([shapes]), "{j}");
    assert_eq!(j["profiles"].as_array().map(Vec::len), Some(2), "{j}");
}

// ─── Term alignment ──────────────────────────────────────────────────────────

/// A local model: its bridge class and name property are linked to the
/// reference terms the profile is written in. A related term is no match.
fn local_terms_ttl() -> String {
    format!(
        "{PREFIXES}\
         local:Brug owl:equivalentClass ex:Bridge .\n\
         local:naam skos:closeMatch ex:name .\n\
         local:lengteklasse skos:relatedMatch ex:length .\n\
         local:afmeting skos:broadMatch ex:length .\n"
    )
}

#[tokio::test]
async fn aligned_terms_are_given_on_request_and_named_as_such() {
    let (state, _alice, bob) = fixture();
    add_graph(
        &state,
        "bridges",
        TERMS,
        GraphKind::Model,
        &local_terms_ttl(),
    );

    // Not asked for: nothing is aligned.
    let j = get_json(&state, LIST, Some(&bob)).await;
    assert!(!j.to_string().contains("aligned"), "{j}");

    let j = get_json(&state, &format!("{LIST}&align=skos"), Some(&bob)).await;
    let bridge = class(entry(&j["profiles"], "graph_iri", ASSET_LIST), BRIDGE);
    assert_eq!(
        bridge["aligned"],
        json!([{ "term": "http://example.org/local/Brug", "via": "owl:equivalentClass" }]),
        "{j}"
    );
    assert_eq!(
        property(bridge, NAME)["aligned"],
        json!([{ "term": "http://example.org/local/naam", "via": "skos:closeMatch" }]),
        "{j}"
    );
    // A related or a broader term is another term.
    assert!(property(bridge, LENGTH).get("aligned").is_none(), "{j}");
}

// ─── Who reads what ──────────────────────────────────────────────────────────

#[tokio::test]
async fn a_scope_the_caller_may_not_see_is_not_found() {
    let (state, alice, bob) = fixture();
    make_dataset(&state, "vault", "alice", Visibility::Private);
    add_shapes(&state, "vault", BASE, &base_ttl());
    model(&state, false);
    profiled_version(&state);

    // A private dataset and a private model answer as ones that do not
    // exist, to a stranger and to nobody.
    for uri in [
        "/api/shacl/profiles?dataset=vault",
        "/api/shacl/profiles?dataset=nowhere",
        "/api/shacl/profiles?model=m1",
        "/api/shacl/profiles?model=m1&version=1.0",
        "/api/shacl/profiles?model=nothing",
    ] {
        for token in [Some(bob.as_str()), None] {
            let (st, text) = get(&state, uri, token).await;
            assert_eq!(st, StatusCode::NOT_FOUND, "{uri}: {text}");
        }
    }
    // Their owner reads them.
    for uri in [
        "/api/shacl/profiles?dataset=vault",
        "/api/shacl/profiles?model=m1",
    ] {
        let (st, text) = get(&state, uri, Some(&alice)).await;
        assert_eq!(st, StatusCode::OK, "{uri}: {text}");
    }
    let (st, text) = get(
        &state,
        "/api/shacl/profiles?model=m1&version=9.9",
        Some(&alice),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{text}");

    // A public dataset is read without signing in.
    let j = get_json(&state, LIST, None).await;
    assert_eq!(j["profiles"].as_array().map(Vec::len), Some(2), "{j}");
}

#[tokio::test]
async fn a_request_names_one_scope() {
    let (state, _alice, bob) = fixture();
    for uri in [
        "/api/shacl/profiles",
        "/api/shacl/profiles?dataset=bridges&model=m1",
        "/api/shacl/profiles?version=1.0",
        "/api/shacl/profiles?dataset=bridges&align=broader",
    ] {
        let (st, text) = get(&state, uri, Some(&bob)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{uri}: {text}");
    }
}

/// A profile held as a private graph of the dataset is listed to those who
/// may read it, and not named to anyone else.
#[tokio::test]
async fn a_private_profile_graph_is_not_listed_to_a_viewer() {
    let (state, alice, bob) = fixture();
    state
        .auth_db
        .set_dataset_graph_private("bridges", ASSET_LIST, true)
        .unwrap();

    for token in [Some(bob.as_str()), None] {
        let (st, text) = get(&state, LIST, token).await;
        assert_eq!(st, StatusCode::OK, "{text}");
        assert!(!text.contains(ASSET_LIST), "{text}");
        assert!(text.contains(INSPECTION), "{text}");
    }
    let j = get_json(&state, LIST, Some(&alice)).await;
    assert!(has_entry(&j["profiles"], "graph_iri", ASSET_LIST), "{j}");
}

const VAULT_BASE: &str = "http://example.org/shapes/vault/base";
const VAULT_SECRET: &str = "vault only";

/// The profile is in a public dataset, its base in a private one. A caller
/// who may not read the base is told the profile is there and that it is
/// withheld; the base's name, shapes and words do not reach them.
#[tokio::test]
async fn a_profile_whose_base_the_caller_may_not_read_is_withheld() {
    let (state, alice, bob) = bare_fixture();
    add_shapes(&state, "bridges", ASSET_LIST, &asset_list_ttl(VAULT_BASE));
    make_dataset(&state, "vault", "alice", Visibility::Private);
    load(
        &state.store,
        VAULT_BASE,
        &format!(
            "{PREFIXES}\
             shape:Bridge a sh:NodeShape ; sh:targetClass ex:Bridge ;\n\
               sh:name \"{VAULT_SECRET}\" ;\n\
               sh:property [ sh:path ex:name ; sh:maxCount 1 ] .\n"
        ),
    );
    state
        .auth_db
        .add_dataset_graph("vault", VAULT_BASE)
        .unwrap();

    for token in [Some(bob.as_str()), None] {
        let (st, text) = get(&state, &format!("{LIST}&align=skos"), token).await;
        assert_eq!(st, StatusCode::OK, "{text}");
        assert!(!text.contains(VAULT_BASE), "{text}");
        assert!(!text.contains(VAULT_SECRET), "{text}");
        let j: Value = serde_json::from_str(&text).unwrap();
        let p = entry(&j["profiles"], "graph_iri", ASSET_LIST);
        assert_eq!(p["withheld"], json!(true), "{j}");
        assert_eq!(p["profile_of"], json!([]), "{j}");
        assert_eq!(p["classes"], json!([]), "{j}");
        assert_eq!(p["findings"], json!([]), "{j}");
        // What the profile graph says of itself is the caller's to read.
        assert_eq!(p["title"], json!("Asset list"), "{j}");
    }

    // alice reads the base: the profile is read against it.
    let j = get_json(&state, LIST, Some(&alice)).await;
    let p = entry(&j["profiles"], "graph_iri", ASSET_LIST);
    assert_eq!(p["withheld"], json!(false), "{j}");
    assert_eq!(p["profile_of"], json!([VAULT_BASE]), "{j}");
    assert_eq!(class(p, BRIDGE)["label"], json!(VAULT_SECRET), "{j}");
}
