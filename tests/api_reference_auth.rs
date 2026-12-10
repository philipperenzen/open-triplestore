//! The API reference's per-endpoint auth level, checked against the router.
//!
//! `docs/api-reference.md` states, per endpoint, whether it answers **none**
//! (anonymously, public data only), **token** (any valid session or API token)
//! or **admin**. A reader — a deployer deciding what to expose, an integrator
//! deciding what to send a token with — takes that table at its word, so it must
//! not be able to drift away from `build_router`.
//!
//! The document is embedded with `include_str!` exactly as `src/docs` embeds the
//! same file for the in-app docs, the table is parsed back out of it, and every
//! row is fired at the real router as an anonymous request: a **none** row must
//! not be refused for want of credentials, a **token** or **admin** row must
//! answer `401`. A handful of **admin** rows are additionally probed with an
//! ordinary user's token, which must be `403` — otherwise "admin" would be
//! indistinguishable from "token" here.
//!
//! A row's `{param}`s are filled before it is probed. The dataset of a path
//! under `/api/datasets/` (`{dataset_id}`, or `{id}` there) is a public dataset
//! the test seeds: its handlers look the dataset up before they ask for a
//! sign-in, so an id that names nothing would only ever be `404`. Every other
//! parameter is filled with an id that names nothing. **token** and **admin**
//! rows must still answer `401`. A **none** row on the seeded dataset alone
//! must not be refused; one with a parameter that names nothing may find
//! nothing there, so only a server error fails it. The count of rows actually
//! exercised is asserted: a table that stopped parsing — renamed heading,
//! reformatted column — must fail loudly rather than pass by checking nothing.
//!
//! The table names the endpoints a reader is likely to ask about, not all of
//! them, so every operation of the OpenAPI spec is additionally fired at the
//! router anonymously: none may answer `500`.

mod common;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use common::*;
use open_triplestore::auth::models::{OwnerType, SystemRole, Visibility};
use tower::ServiceExt as _;

/// The shipped reference, embedded the way `src/docs/mod.rs` embeds it, so this
/// test reads the same bytes the instance serves at `/api/docs`.
const API_REFERENCE: &str = include_str!("../docs/api-reference.md");

/// The heading the auth table lives under. Renaming it in the document without
/// renaming it here fails the row-count assertion rather than passing silently.
const AUTH_SECTION_HEADING: &str = "## Authentication — the level every endpoint needs";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    /// Answers without a token; the row says what it discloses.
    None,
    /// Any valid session or API token.
    Token,
    /// An admin or super-admin.
    Admin,
}

#[derive(Debug)]
struct Row {
    method: Method,
    path: String,
    level: Level,
}

/// Strips the Markdown emphasis a cell is written with (`` `GET` ``, `**none**`).
fn unwrap_cell(cell: &str) -> &str {
    cell.trim().trim_matches(|c| c == '`' || c == '*').trim()
}

/// Every row of the auth table, in document order.
///
/// Only the section under [`AUTH_SECTION_HEADING`] is read — the document holds
/// other Method/Path tables (the change log, replication) whose third column is
/// prose, and silently treating one of those as an unparseable auth row is
/// exactly the failure this test exists to prevent.
fn documented_rows() -> Vec<Row> {
    let section = API_REFERENCE
        .split_once(AUTH_SECTION_HEADING)
        .unwrap_or_else(|| {
            panic!("docs/api-reference.md has no \"{AUTH_SECTION_HEADING}\" section")
        })
        .1;
    let section = section
        .split_once("\n## ")
        .map(|(s, _)| s)
        .unwrap_or(section);

    let mut rows = Vec::new();
    for line in section.lines() {
        let line = line.trim();
        if !line.starts_with('|') {
            continue;
        }
        let cells: Vec<&str> = line.trim_matches('|').split('|').collect();
        if cells.len() < 3 {
            continue;
        }
        let level = match unwrap_cell(cells[2]) {
            "none" => Level::None,
            "token" => Level::Token,
            "admin" => Level::Admin,
            // The header row and its `|---|` separator land here, and so would a
            // row with an invented level; the row count below catches the case
            // where that swallows the whole table.
            _ => continue,
        };
        let method = Method::from_bytes(unwrap_cell(cells[0]).as_bytes())
            .unwrap_or_else(|_| panic!("row names no HTTP method: {line}"));
        let path = unwrap_cell(cells[1]).to_string();
        assert!(path.starts_with('/'), "row names no absolute path: {line}");
        rows.push(Row {
            method,
            path,
            level,
        });
    }
    rows
}

/// A request body with its content type.
type TypedBody = (&'static str, &'static str);

/// The public dataset the documented rows under `/api/datasets/` are probed on.
const PUBLIC_DATASET: &str = "public-probe";

/// A body that gets the request past extraction so the auth decision is what the
/// status reports, by the row's documented path (before it is filled).
///
/// Most gates are middleware and run before any extractor, so an empty body is
/// enough. The rows below are the exceptions: their handlers gate themselves
/// *after* axum has extracted the body, so without a well-formed one the answer
/// would be a `400` or `415` from the extractor and the row would prove nothing
/// about auth.
fn probe_body(method: &Method, path: &str) -> Option<TypedBody> {
    const JSON: &str = "application/json";
    match (method.as_str(), path) {
        ("POST", "/api/datasets") => Some((
            JSON,
            r#"{"name":"probe","owner_type":"user","owner_id":"probe","visibility":"private"}"#,
        )),
        ("POST", "/api/organisations") => Some((JSON, r#"{"name":"Probe","slug":"probe"}"#)),
        ("POST", "/api/datasets/{dataset_id}/assets") => Some((
            "multipart/form-data; boundary=probe",
            "--probe\r\nContent-Disposition: form-data; name=\"file\"; filename=\"probe.txt\"\r\n\
             Content-Type: text/plain\r\n\r\nprobe\r\n--probe--\r\n",
        )),
        ("PUT", "/api/datasets/{dataset_id}/prefixes") => Some((JSON, "{}")),
        ("POST", "/api/datasets/{dataset_id}/rules") => Some((JSON, r#"{"rules":""}"#)),
        ("PUT", "/api/admin/changes/cursors/{name}") => Some((JSON, r#"{"seq":0}"#)),
        _ => None,
    }
}

/// What a path parameter is filled with: an id that names nothing in a fresh
/// instance. Parameters a route parses as a number get a number, so the answer
/// is about the missing resource rather than a rejected path.
fn placeholder_value(name: &str) -> &'static str {
    match name {
        "seq" | "n" => "999999",
        "graph_iri" => "urn%3Aexample%3Ano-such-graph",
        _ => "no-such-id",
    }
}

/// `path` with every parameter filled by [`placeholder_value`]. Both spellings
/// are understood: `{name}` (anywhere, the `?graph={graph_iri}` query included,
/// `{*rest}` too) and a `:name` segment.
fn fill_placeholders(path: &str) -> String {
    path.split('/')
        .map(|segment| {
            if let Some(name) = segment.strip_prefix(':') {
                return placeholder_value(name).to_string();
            }
            let mut filled = String::new();
            let mut rest = segment;
            while let Some(open) = rest.find('{') {
                let close = rest[open..]
                    .find('}')
                    .unwrap_or_else(|| panic!("unclosed parameter in {path}"))
                    + open;
                filled.push_str(&rest[..open]);
                filled.push_str(placeholder_value(
                    rest[open + 1..close].trim_start_matches('*'),
                ));
                rest = &rest[close + 1..];
            }
            filled.push_str(rest);
            filled
        })
        .collect::<Vec<_>>()
        .join("/")
}

async fn probe(
    app: &Router,
    method: &Method,
    path: &str,
    body: Option<TypedBody>,
    token: Option<&str>,
) -> StatusCode {
    let mut builder = Request::builder().method(method.clone()).uri(path);
    if let Some(t) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let request = match body {
        Some((content_type, body)) => builder
            .header(header::CONTENT_TYPE, content_type)
            .body(Body::from(body))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    app.clone().oneshot(request).await.unwrap().status()
}

/// An instance with an admin (created by the harness), one ordinary account, so
/// an **admin** row can be probed with a token that is valid but not admin, and
/// the admin's public [`PUBLIC_DATASET`].
fn documented_state() -> (open_triplestore::server::AppState, String) {
    let (state, _admin_token) = admin_state();
    state
        .auth_db
        .create_dataset(
            PUBLIC_DATASET,
            "Public probe",
            None,
            OwnerType::User,
            "adm",
            Visibility::Public,
            None,
        )
        .unwrap();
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
    let token = mint_token("reader", "reader", "user");
    (state, token)
}

#[tokio::test]
async fn every_documented_endpoint_enforces_the_level_it_documents() {
    // The SPARQL-tier limiter buckets every request of this harness under one
    // key (no ConnectInfo, so the extractor's unidentified-client fallback
    // applies), and the table is longer than its burst. A 429 would say nothing
    // about auth, so the limiter is taken out of the picture rather than worked
    // around with sleeps.
    std::env::set_var("OTS_RATE_LIMIT_ENABLED", "false");

    let (state, _reader_token) = documented_state();
    let app = test_app(state);

    let rows = documented_rows();
    let mut checked = 0usize;
    for row in &rows {
        let on_dataset = if row.path.starts_with("/api/datasets/") {
            row.path
                .replace("{dataset_id}", PUBLIC_DATASET)
                .replace("{id}", PUBLIC_DATASET)
        } else {
            row.path.clone()
        };
        let path = fill_placeholders(&on_dataset);
        let body = probe_body(&row.method, &row.path);
        let status = probe(&app, &row.method, &path, body, None).await;
        match row.level {
            // A parameter filled with an id that names nothing: `404` — or
            // `401` where a missing resource is not told apart from a private
            // one — is a legitimate answer; a server error never is.
            Level::None if path != on_dataset => assert!(
                !status.is_server_error(),
                "{} {} is documented **none** but answers an anonymous caller {status}",
                row.method,
                path,
            ),
            Level::None => assert!(
                status != StatusCode::UNAUTHORIZED && status != StatusCode::FORBIDDEN,
                "{} {} is documented **none** but refuses an anonymous caller with {status}",
                row.method,
                path,
            ),
            Level::Token | Level::Admin => assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "{} {} is documented **{}** but answers an anonymous caller {status}",
                row.method,
                row.path,
                if row.level == Level::Token {
                    "token"
                } else {
                    "admin"
                },
            ),
        }
        checked += 1;
    }

    assert!(
        checked >= 119,
        "only {checked} of {} rows were exercised — the auth table under \
         \"{AUTH_SECTION_HEADING}\" no longer parses, so this test proves nothing",
        rows.len(),
    );
}

/// The model-registry rows carry `{id}` and `{ver}`, which the sweep above
/// fills with an id that names nothing. They are filled here with a bundled
/// vocabulary the server seeds as a public entry, so the **none** level of a
/// published model's data and profile is probed for real: the profile answered
/// `401` anonymously while `/data` answered `200`, because it sat behind the
/// admin-gated sources router.
#[tokio::test]
async fn public_model_rows_answer_anonymously_for_a_seeded_vocabulary() {
    std::env::set_var("OTS_RATE_LIMIT_ENABLED", "false");

    let (state, _reader_token) = documented_state();
    open_triplestore::data_models::seed_vocab::seed_standard_vocabularies(&state);
    let app = test_app(state);

    let rows = documented_rows();
    let mut checked = 0usize;
    for row in rows
        .iter()
        .filter(|r| r.method == Method::GET && r.path.starts_with("/api/models/{id}/"))
    {
        assert_eq!(
            row.level,
            Level::None,
            "{} is documented as something other than **none**",
            row.path
        );
        let path = row
            .path
            .replace("{id}", "skos")
            .replace("{ver}", "2009-08-18");
        let status = probe(&app, &row.method, &path, None, None).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{} {} is documented **none** but answers an anonymous caller {status} for a \
             seeded public vocabulary",
            row.method,
            path,
        );
        checked += 1;
    }
    assert!(
        checked >= 2,
        "only {checked} model rows were exercised — the `/api/models/{{id}}/…` rows are no \
         longer in the auth table"
    );
}

#[tokio::test]
async fn admin_rows_refuse_an_ordinary_token() {
    std::env::set_var("OTS_RATE_LIMIT_ENABLED", "false");

    let (state, reader_token) = documented_state();
    let app = test_app(state);

    // Representatives of each admin-gated group: the legacy directory (handler
    // gate), the `/api/admin/*` router (require_admin middleware), the change log
    // and telemetry (management routes, self-gated behind optional_auth) and the
    // replication manifest. Anonymous 401 alone cannot tell **admin** from
    // **token**; this is what makes the distinction observable.
    let representatives = [
        "/api/users",
        "/api/admin/users",
        "/api/admin/telemetry",
        "/api/admin/changes",
        "/api/replication/manifest",
        "/api/admin/feedback",
    ];

    let rows = documented_rows();
    for path in representatives {
        let row = rows
            .iter()
            .find(|r| r.path == path && r.method == Method::GET)
            .unwrap_or_else(|| panic!("GET {path} is no longer in the auth table"));
        assert_eq!(
            row.level,
            Level::Admin,
            "GET {path} is documented as something other than **admin**",
        );
        let status = probe(&app, &Method::GET, path, None, Some(&reader_token)).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "GET {path} is documented **admin** but answers an ordinary token {status}",
        );
    }
}

/// Every operation of the OpenAPI spec, anonymously, against the real router:
/// whatever the operation needs, a caller without a token is answered with a
/// refusal or an error of its own making, never with `500`. Write handlers
/// behind `optional_auth` that declared a user they were not guaranteed failed
/// axum's extractor with `500 Missing request extension` instead of `401`.
/// (A `503` from a backend this harness does not configure is an answer, not
/// a failure.)
#[tokio::test]
async fn no_operation_in_the_openapi_spec_answers_an_anonymous_caller_500() {
    std::env::set_var("OTS_RATE_LIMIT_ENABLED", "false");

    let (state, _reader_token) = documented_state();
    let app = test_app(state);

    let spec = serde_json::to_value(open_triplestore::server::openapi::openapi_spec()).unwrap();
    let paths = spec["paths"]
        .as_object()
        .expect("the OpenAPI spec has no `paths` object");

    let mut probed = 0usize;
    let mut failures = Vec::new();
    for (path, item) in paths {
        let uri = fill_placeholders(path);
        for key in item.as_object().into_iter().flat_map(|ops| ops.keys()) {
            // A path item also carries `parameters`, `summary` and the like.
            let method = match key.as_str() {
                "get" => Method::GET,
                "put" => Method::PUT,
                "post" => Method::POST,
                "delete" => Method::DELETE,
                "patch" => Method::PATCH,
                "head" => Method::HEAD,
                "options" => Method::OPTIONS,
                "trace" => Method::TRACE,
                _ => continue,
            };
            let request = Request::builder()
                .method(method.clone())
                .uri(&uri)
                .body(Body::empty())
                .unwrap();
            // Only the status is needed, so a streaming body is never read; the
            // timeout keeps a handler that waits on something from hanging
            // the sweep.
            let response = tokio::time::timeout(PROBE_TIMEOUT, app.clone().oneshot(request))
                .await
                .unwrap_or_else(|_| {
                    panic!("{method} {uri} gave no answer within {PROBE_TIMEOUT:?}")
                })
                .unwrap();
            let status = response.status();
            if status == StatusCode::INTERNAL_SERVER_ERROR {
                let body = tokio::time::timeout(PROBE_TIMEOUT, body_text(response.into_body()))
                    .await
                    .unwrap_or_else(|_| "<body not read within the timeout>".to_string());
                failures.push(format!("{method} {uri} -> {status}: {body}"));
            }
            probed += 1;
        }
    }

    assert!(
        failures.is_empty(),
        "{} of {probed} operations answer an anonymous caller 500:\n{}",
        failures.len(),
        failures.join("\n"),
    );
    assert!(
        probed >= 500,
        "only {probed} operations were probed — the OpenAPI spec no longer lists its paths \
         the way this test reads them, so it proves nothing",
    );
}

/// How long one probe of the OpenAPI sweep may take.
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// The write operations behind `optional_auth` that declared a user they were
/// not guaranteed (their public `GET` siblings keep them out of the
/// require-auth router). Each comes with a body its extractors accept, so the
/// status is the handler's own auth decision.
const OPTIONAL_AUTH_WRITES: &[(Method, &str, Option<TypedBody>)] = &[
    (
        Method::POST,
        "/api/ldes/sync",
        Some((
            "application/json",
            r#"{"url":"https://example.org/ldes","dataset_id":"no-such-id","graph_iri":"urn:example:g"}"#,
        )),
    ),
    (
        Method::PUT,
        "/api/datasets/no-such-id/ldes",
        Some(("application/json", r#"{"enabled":true}"#)),
    ),
    (
        Method::PUT,
        "/api/datasets/no-such-id/entailment",
        Some(("application/json", r#"{"regime":"rdfs"}"#)),
    ),
    (
        Method::POST,
        "/api/datasets/no-such-id/properties/state",
        Some((
            "application/json",
            r#"{"entity":"urn:example:e","property":"urn:example:p","value":"1"}"#,
        )),
    ),
    (
        Method::POST,
        "/api/datasets/no-such-id/properties/delete",
        Some((
            "application/json",
            r#"{"entity":"urn:example:e","property":"urn:example:p"}"#,
        )),
    ),
    (
        Method::POST,
        "/api/datasets/no-such-id/properties/restore",
        Some((
            "application/json",
            r#"{"entity":"urn:example:e","property":"urn:example:p"}"#,
        )),
    ),
    (
        Method::POST,
        "/api/datasets/no-such-id/properties/import",
        Some(("text/turtle", "")),
    ),
    (
        Method::POST,
        "/api/datasets/no-such-id/properties/calculations",
        Some((
            "application/json",
            r#"{"inferred_property":"urn:example:p","argument_paths":[],"expression":"1"}"#,
        )),
    ),
    (
        Method::POST,
        "/api/datasets/no-such-id/properties/calculations/no-such-id",
        None,
    ),
    (
        Method::PUT,
        "/api/datasets/no-such-id/properties/calculations/no-such-id",
        None,
    ),
    (
        Method::DELETE,
        "/api/datasets/no-such-id/properties/calculations/no-such-id",
        None,
    ),
];

#[tokio::test]
async fn optional_auth_writes_answer_an_anonymous_caller_401() {
    std::env::set_var("OTS_RATE_LIMIT_ENABLED", "false");

    let (state, _reader_token) = documented_state();
    let app = test_app(state);

    for (method, path, body) in OPTIONAL_AUTH_WRITES {
        let builder = Request::builder().method(method.clone()).uri(*path);
        let request = match body {
            Some((content_type, body)) => builder
                .header(header::CONTENT_TYPE, *content_type)
                .body(Body::from(*body))
                .unwrap(),
            None => builder.body(Body::empty()).unwrap(),
        };
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let body = body_text(response.into_body()).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{method} {path} answers an anonymous caller {status}: {body}",
        );
    }
}
