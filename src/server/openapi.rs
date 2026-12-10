//! OpenAPI 3.0 specification and Swagger UI for the triplestore API.
//!
//! The spec is built in two layers:
//!  * the `#[derive(OpenApi)]` `ApiDoc` registers reusable component **schemas**
//!    (request/response models) and the security scheme;
//!  * [`openapi_spec`] then attaches every HTTP **path** by hand, grouped by tag.
//!
//! It is served as JSON at `/api-docs/openapi.json` and rendered by Swagger UI.
//! Per-owner API-service specs (a scope's published saved queries) are generated
//! separately by [`crate::saved_queries::openapi`] and served at
//! `/api/{datasets|organisations|groups}/{id}/openapi.json`.

use utoipa::OpenApi;

use crate::auth::middleware::AuthenticatedUser;

/// OpenAPI documentation for the Open Triplestore API.
#[derive(OpenApi)]
#[openapi(
    info(
        title = "Open Triplestore API",
        version = "1.0.0",
        description = "A modern, high-performance RDF triple store and Linked Data platform.\n\n\
**Capabilities**\n\
- SPARQL 1.1 / 1.2 query & update, plus a batched-update endpoint\n\
- RDF Graph Store HTTP Protocol\n\
- GeoSPARQL and full-text search\n\
- SHACL & ShEx validation, SHACL-AF inference, SHACL-C compact syntax\n\
- OWL 2 (RL / EL / QL / DL) and RDFS reasoning, plus SWRL rules\n\
- RML mapping from non-RDF sources, and a bulk import pipeline\n\
- Datasets with Git-style versioning, branches, commits and staged publishing\n\
- DCAT catalog, VoID descriptions and content-negotiated IRI dereferencing (Linked Data + LDP)\n\
- A unified model registry (OWL/RDFS ontologies and SKOS vocabularies) with its own versioning\n\
- Organisations, groups and users with role-based access control and per-resource grants\n\
- JWT sessions and `ots_…` API tokens, with OAuth2 / SAML single sign-on\n\
- An LLM-assisted natural-language → SPARQL bridge\n\n\
**API Services.** Datasets, organisations and groups can publish parameterised, \
versioned SPARQL queries as stable HTTP endpoints under `/api/{scope}/{id}/api-services`. \
Create one with `POST …/api-services`, then call it at `…/api-services/{slug}/run` (GET with \
query-string parameters, or POST with a JSON body). Each scope also serves its own OpenAPI \
document at `/api/{scope}/{id}/openapi.json` describing exactly those run endpoints.\n\n\
**Authentication.** Reads of public resources are open. Writes — and any access to private \
resources — need a Bearer token: a JWT from `POST /api/auth/login`, or an `ots_…` API token \
minted at `POST /api/auth/tokens`. Send it as `Authorization: Bearer <token>`.",
        license(name = "MIT"),
    ),
    tags(
        (name = "SPARQL", description = "SPARQL 1.1/1.2 Protocol query, update and batch endpoints"),
        (name = "Graph Store", description = "RDF Graph Store HTTP Protocol"),
        (name = "Management", description = "Service description, health check and the OpenAPI document"),
        (name = "Browse", description = "Triple browsing, resource exploration and autocomplete"),
        (name = "Datasets", description = "Dataset CRUD, graphs, role tagging and imagery"),
        (name = "Access Control", description = "Per-dataset access lists, role grants and share links"),
        (name = "API Services", description = "Saved, parameterised SPARQL queries published as HTTP APIs (dataset / organisation / group scope)"),
        (name = "SPARQL Services", description = "Named SPARQL endpoints scoped to a subset of a dataset's graphs"),
        (name = "Versions", description = "Dataset versioning: snapshots, staging, publish/deprecate/restore"),
        (name = "History", description = "Dataset branches and commit history"),
        (name = "Validation", description = "SHACL & ShEx validation, shapes graphs and validation history"),
        (name = "SHACL-C", description = "SHACL Compact Syntax parsing and serialisation"),
        (name = "Reasoning", description = "OWL 2 / RDFS entailment, SWRL rules and query rewriting"),
        (name = "Mappings", description = "RML mappings from non-RDF sources to RDF"),
        (name = "Sources", description = "SQL datasources, RML mapping registry and materialisation runs — admin only. Credentials are secret REFERENCES (env:/file:/vault:); no endpoint accepts or returns a credential value."),
        (name = "Assets", description = "File asset management (S3 / local storage)"),
        (name = "Import", description = "Source analysis and bulk data import"),
        (name = "Catalog", description = "DCAT catalogue of datasets, models and vocabularies"),
        (name = "Vocabularies", description = "Internal vocabulary search (LOV mirror): catalog, term search, recommender, offline install"),
        (name = "Prefixes", description = "Internal prefix service (bundled prefix.cc + LOV snapshot and platform registry)"),
        (name = "Models", description = "Model registry — OWL/RDFS ontologies and SKOS vocabularies — with versioning, branches and merging"),
        (name = "Search", description = "Full-text search index management"),
        (name = "Auth", description = "Registration, login, tokens, SSO and account management"),
        (name = "Users", description = "User directory and avatars"),
        (name = "Organisations", description = "Organisations, groups and membership"),
        (name = "Admin", description = "Administrative user, ACL, audit, backup and SSO-provider management"),
        (name = "LLM", description = "Natural-language → SPARQL assistance and feedback"),
        (name = "Linked Data", description = "IRI dereferencing and VoID/DCAT discovery"),
        (name = "LDP", description = "Linked Data Platform container and resource interaction"),
        (name = "Property States", description = "Time-evolving properties per the Ontology for Property Management (OPM): states with history, deletion, reliability, canonical OPM exchange and the OPM profile shapes"),
        (name = "Geo", description = "Map and 3D-viewer feeds, geo capability probes and 3D Tiles"),
        (name = "OGC API Features", description = "OGC API – Features Part 1 (Core): each readable dataset with geometry is a collection of GeoJSON features"),
        (name = "OIDC Provider", description = "The built-in OpenID Connect provider for client apps: discovery, keys, token, userinfo and logout"),
        (name = "Docs", description = "In-app documentation pages"),
        (name = "Feedback", description = "Feedback reports from users to this instance's admins"),
    ),
    modifiers(&SecurityAddon),
    components(
        schemas(
            // Auth & access models
            crate::auth::models::SystemRole,
            crate::auth::models::ApiScope,
            crate::auth::models::User,
            crate::auth::models::ApiToken,
            crate::auth::models::Organisation,
            crate::auth::models::Group,
            crate::auth::models::Role,
            crate::auth::models::Visibility,
            crate::auth::models::OwnerType,
            crate::auth::models::GraphKind,
            // SQL datasources, mappings and runs
            crate::sources::model::SourceRequest,
            crate::sources::model::SourceResponse,
            crate::sources::model::MappingRequest,
            crate::sources::model::MappingResponse,
            crate::sources::model::MappingJoin,
            crate::sources::model::MappingState,
            crate::sources::model::RunRequest,
            crate::sources::model::RunResponse,
            crate::sources::model::RunPointer,
            crate::sources::model::RunStatus,
            crate::sources::model::RunMode,
            crate::sources::model::MappingRef,
            crate::sources::model::ShaclSummary,
            crate::sources::decisions::DecisionRequest,
            crate::sources::decisions::Decision,
            crate::sources::decisions::Outcome,
            crate::sources::decisions::CalibrationRequest,
            crate::sources::decisions::CalibrationPoint,
            crate::sources::decisions::Calibration,
            crate::sources::decisions::CurvePoint,
            crate::sources::decisions::BrierScore,
            crate::sources::review::ReviewItem,
            crate::sources::review::Violation,
            crate::sources::review::Fix,
            crate::sources::review::StatusRequest,
            crate::sources::review::AutofixRequest,
            crate::sources::review::AutofixResponse,
            crate::sources::review::Suggestion,
            crate::auth::models::Dataset,
            crate::auth::models::SparqlService,
            crate::auth::models::Asset,
            // Auth handler request/response types
            crate::auth::handlers::RegisterRequest,
            crate::auth::handlers::LoginRequest,
            crate::auth::handlers::AuthResponse,
            crate::auth::handlers::UserResponse,
            crate::auth::handlers::UpdateProfileRequest,
            crate::auth::handlers::ChangePasswordRequest,
            crate::auth::handlers::RefreshRequest,
            crate::auth::handlers::LogoutRequest,
            crate::auth::handlers::ForgotPasswordRequest,
            crate::auth::handlers::ForgotUsernameRequest,
            crate::auth::handlers::ResetPasswordRequest,
            crate::auth::handlers::VerifyEmailRequest,
            crate::auth::handlers::ChangeEmailRequest,
            crate::auth::handlers::TotpEnableRequest,
            crate::auth::handlers::TotpDisableRequest,
            crate::auth::handlers::MfaVerifyRequest,
            crate::auth::handlers::TotpSetupResponse,
            crate::auth::handlers::TotpEnableResponse,
            crate::auth::handlers::MfaRequiredResponse,
            crate::auth::passkey::RegisterStartResponse,
            crate::auth::passkey::RegisterFinishRequest,
            crate::auth::passkey::LoginStartResponse,
            crate::auth::passkey::LoginFinishRequest,
            crate::auth::passkey::DeletePasskeyRequest,
            crate::auth::passkey::PasskeySummary,
            crate::auth::handlers::CreateApiTokenRequest,
            crate::auth::handlers::ApiTokenResponse,
            crate::auth::handlers::ApiTokenCreatedResponse,
            crate::auth::handlers::AdminCreateUserRequest,
            crate::auth::handlers::AdminUpdateUserRequest,
            crate::auth::handlers::AdminResetPasswordRequest,
            crate::auth::handlers::PaginationParams,
            crate::auth::handlers::CreateOrgRequest,
            crate::auth::handlers::UpdateOrgRequest,
            crate::auth::handlers::AddMemberRequest,
            crate::auth::handlers::CreateGroupRequest,
            crate::auth::handlers::UpdateGroupRequest,
            crate::auth::handlers::CreateDatasetRequest,
            crate::auth::handlers::UpdateDatasetRequest,
            crate::auth::handlers::DatasetShaclRequest,
            crate::auth::handlers::GraphIriRequest,
            crate::auth::handlers::PatchDatasetGraphRoleRequest,
            crate::auth::handlers::CreateServiceRequest,
            crate::auth::handlers::UpdateServiceRequest,
            crate::auth::handlers::AccountActionRequest,
            crate::auth::handlers::SetResourceGrantRequest,
            // SHACL report types
            crate::shacl::report::ValidationReport,
            crate::shacl::report::ValidationUnit,
            crate::shacl::report::UnitRole,
            crate::shacl::report::UnitOutcome,
            crate::shacl::report::RunMetrics,
            crate::shacl::report::ValidationResult,
            crate::shacl::report::ResultAnnotationValue,
            crate::shacl::report::Severity,
            // Route-level types
            super::routes::SparqlQueryParams,
            super::routes::GraphStoreParams,
            super::routes::BrowseTripleParams,
            super::routes::BrowseResourceParams,
            super::routes::DatasetSparqlParams,
            // Model registry responses (with the licence record of seeded vocabularies)
            crate::data_models::models::DataModelResponse,
            crate::data_models::models::DataModelVersionResponse,
            crate::data_models::models::DataModelRecord,
            crate::data_models::models::DataModelVersion,
            crate::data_models::models::VersionStatus,
            crate::data_models::models::SubGraphStatus,
            crate::data_models::models::SubGraphProfile,
            crate::data_models::models::ContentAttribution,
            crate::data_models::models::LicenseRef,
        )
    )
)]
pub struct ApiDoc;

/// Adds JWT/API-token Bearer security scheme to the OpenAPI spec.
struct SecurityAddon;

impl utoipa::Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        if let Some(components) = openapi.components.as_mut() {
            components.add_security_scheme(
                "bearer_auth",
                utoipa::openapi::security::SecurityScheme::Http(
                    utoipa::openapi::security::HttpBuilder::new()
                        .scheme(utoipa::openapi::security::HttpAuthScheme::Bearer)
                        .description(Some(
                            "JWT access token (from /api/auth/login) or an ots_… API token (from /api/auth/tokens).",
                        ))
                        .build(),
                ),
            );
        }
    }
}

/// Build the OpenAPI spec with manually-described paths for every endpoint.
/// `tests::spec_documents_every_mounted_route` holds it to the router: a new
/// `.route(...)` needs an operation here or an `UNDOCUMENTED_ROUTES` entry.
pub fn openapi_spec() -> utoipa::openapi::OpenApi {
    let mut spec = ApiDoc::openapi();

    use serde_json::{json, Value};
    use utoipa::openapi::path::HttpMethod as M;
    use utoipa::openapi::path::*;
    use utoipa::openapi::request_body::{RequestBody, RequestBodyBuilder};
    use utoipa::openapi::*;

    // ─── Parameter helpers ───────────────────────────────────────────────
    fn qp(name: &str, required: bool, desc: &str) -> Parameter {
        ParameterBuilder::new()
            .name(name)
            .parameter_in(ParameterIn::Query)
            .required(if required {
                Required::True
            } else {
                Required::False
            })
            .schema(Some(ObjectBuilder::new().schema_type(Type::String)))
            .description(Some(desc))
            .build()
    }
    fn pp(name: &str) -> Parameter {
        ParameterBuilder::new()
            .name(name)
            .parameter_in(ParameterIn::Path)
            .required(Required::True)
            .schema(Some(ObjectBuilder::new().schema_type(Type::String)))
            .build()
    }
    fn sec() -> SecurityRequirement {
        SecurityRequirement::new("bearer_auth", Vec::<String>::new())
    }

    /// Convert a route path to OpenAPI (`/a/{id}/{rest}`) and return the
    /// collected path-parameter names. The mounts below spell parameters
    /// `:id` / `*rest`, the router's (axum 0.8) `{id}` / `{*rest}`; both work.
    fn convert_path(axum: &str) -> (String, Vec<String>) {
        let mut names = Vec::new();
        let segs: Vec<String> = axum
            .split('/')
            .map(|s| {
                let braced = s
                    .strip_prefix('{')
                    .and_then(|s| s.strip_suffix('}'))
                    .map(|s| s.strip_prefix('*').unwrap_or(s));
                if let Some(n) = braced {
                    names.push(n.to_string());
                    format!("{{{n}}}")
                } else if let Some(n) = s.strip_prefix(':') {
                    names.push(n.to_string());
                    format!("{{{n}}}")
                } else if let Some(n) = s.strip_prefix('*') {
                    names.push(n.to_string());
                    format!("{{{n}}}")
                } else {
                    s.to_string()
                }
            })
            .collect();
        (segs.join("/"), names)
    }

    // ─── Operation helpers ───────────────────────────────────────────────
    fn o(
        tag: &str,
        summary: &str,
        desc: &str,
        params: Vec<Parameter>,
        responses: Vec<(&str, &str)>,
        secure: bool,
    ) -> OperationBuilder {
        let mut b = OperationBuilder::new()
            .tag(tag)
            .summary(Some(summary))
            .description(Some(desc));
        for p in params {
            b = b.parameter(p);
        }
        for (code, rdesc) in responses {
            b = b.response(code, ResponseBuilder::new().description(rdesc));
        }
        if secure {
            b = b.security(sec());
        }
        b
    }
    fn ob(
        tag: &str,
        summary: &str,
        desc: &str,
        params: Vec<Parameter>,
        body: RequestBody,
        responses: Vec<(&str, &str)>,
        secure: bool,
    ) -> OperationBuilder {
        o(tag, summary, desc, params, responses, secure).request_body(Some(body))
    }

    /// JSON request body referencing a registered component schema, with an example.
    fn ref_body(schema: &str, example: Value) -> RequestBody {
        RequestBodyBuilder::new()
            .required(Some(Required::True))
            .content(
                "application/json",
                ContentBuilder::new()
                    .schema(Some(Ref::from_schema_name(schema)))
                    .example(Some(example))
                    .build(),
            )
            .build()
    }
    /// JSON request body from an inline object schema, with an example.
    fn json_body(schema: ObjectBuilder, example: Value) -> RequestBody {
        RequestBodyBuilder::new()
            .required(Some(Required::True))
            .content(
                "application/json",
                ContentBuilder::new()
                    .schema(Some(schema))
                    .example(Some(example))
                    .build(),
            )
            .build()
    }

    /// The rich create/update body for a saved-query "API service".
    fn api_service_body(create: bool) -> RequestBody {
        let param_item = ObjectBuilder::new()
            .property("name", ObjectBuilder::new().schema_type(Type::String))
            .property(
                "type",
                ObjectBuilder::new()
                    .schema_type(Type::String)
                    .enum_values(Some([
                        "iri", "string", "integer", "decimal", "boolean", "date", "dateTime",
                    ]))
                    .description(Some("How the value is rendered into the SPARQL text.")),
            )
            .property("required", ObjectBuilder::new().schema_type(Type::Boolean))
            .property("default", ObjectBuilder::new().schema_type(Type::String))
            .property(
                "description",
                ObjectBuilder::new().schema_type(Type::String),
            )
            .required("name");

        let mut schema = ObjectBuilder::new()
            .property(
                "name",
                ObjectBuilder::new()
                    .schema_type(Type::String)
                    .description(Some("Human-readable service name.")),
            )
            .property(
                "slug",
                ObjectBuilder::new()
                    .schema_type(Type::String)
                    .description(Some("Optional URL-safe id; defaults to a slugified name.")),
            )
            .property("description", ObjectBuilder::new().schema_type(Type::String))
            .property(
                "sparql",
                ObjectBuilder::new()
                    .schema_type(Type::String)
                    .description(Some("SPARQL text. Use {{name}} placeholders for parameters.")),
            )
            .property(
                "parameters",
                ArrayBuilder::new().items(param_item).description(Some(
                    "Typed variables exposed when the service is run as an API.",
                )),
            )
            .property(
                "test_parameters",
                ObjectBuilder::new().description(Some(
                    "Example placeholder values (JSON) used for the test run and version regression tests.",
                )),
            )
            .property(
                "visibility",
                ObjectBuilder::new()
                    .schema_type(Type::String)
                    .description(Some("\"public\" | \"private\"; defaults to the owner's visibility.")),
            );

        let example = if create {
            schema = schema.required("name").required("sparql");
            json!({
                "name": "Cities by population",
                "slug": "cities-by-population",
                "description": "Cities above a population threshold, largest first.",
                "sparql": "SELECT ?city ?pop WHERE { ?city a :City ; :population ?pop . FILTER(?pop > {{min_pop}}) } ORDER BY DESC(?pop)",
                "parameters": [
                    { "name": "min_pop", "type": "integer", "required": true, "default": "100000", "description": "Minimum population" }
                ],
                "test_parameters": { "min_pop": "100000" },
                "visibility": "public"
            })
        } else {
            schema = schema
                .property(
                    "note",
                    ObjectBuilder::new()
                        .schema_type(Type::String)
                        .description(Some("Revision note, stored when `sparql` changes.")),
                )
                .property(
                    "is_active",
                    ObjectBuilder::new()
                        .schema_type(Type::Boolean)
                        .description(Some("Deactivate to hide the service without deleting it.")),
                );
            json!({
                "sparql": "SELECT ?city ?pop WHERE { ?city a :City ; :population ?pop . FILTER(?pop >= {{min_pop}}) } ORDER BY DESC(?pop)",
                "note": "Loosen the population filter to inclusive.",
                "is_active": true
            })
        };

        json_body(schema, example)
    }

    /// Mount a path: convert it, inject path params into every operation, insert.
    fn mount(paths: &mut Paths, axum_path: &str, ops: Vec<(M, OperationBuilder)>) {
        let (p, names) = convert_path(axum_path);
        let mut iter = ops.into_iter();
        let (m0, mut b0) = match iter.next() {
            Some(x) => x,
            None => return,
        };
        for n in &names {
            b0 = b0.parameter(pp(n));
        }
        let mut item = PathItem::new(m0, b0.build());
        for (method, mut b) in iter {
            for n in &names {
                b = b.parameter(pp(n));
            }
            // utoipa 5: PathItem no longer exposes an `operations` map; operations
            // live in per-method fields. Merge in a single-method PathItem (each
            // method appears once per path, so there's nothing to clobber).
            item.merge_operations(PathItem::new(method, b.build()));
        }
        let previous = paths.paths.insert(p, item);
        // A second mount of one path would silently replace the first.
        debug_assert!(previous.is_none(), "path mounted twice in the OpenAPI spec");
    }

    let paths = &mut spec.paths;

    // ═══════════════════════════════════════════════════════════════════════
    // SPARQL
    // ═══════════════════════════════════════════════════════════════════════
    mount(paths, "/sparql", vec![
        (M::Get, o("SPARQL", "SPARQL query (GET)",
            "Execute a read-only SPARQL query (SELECT, CONSTRUCT, ASK, DESCRIBE). The result format is content-negotiated via the Accept header. Without `query`, returns the SPARQL 1.1 Service Description (Turtle, scoped to the graphs the caller may read), as SPARQL 1.1 Service Description §2 recommends.",
            vec![qp("query", false, "SPARQL query string; omit it for the service description"),
                 qp("default-graph-uri", false, "A graph of the query's default graph (repeatable). With named-graph-uri it replaces the query's FROM / FROM NAMED; graphs the caller may not read are dropped"),
                 qp("named-graph-uri", false, "A named graph of the query's dataset (repeatable)"),
                 qp("entailment", false, "Entailment regime: rdfs, owl2-rl, owl2-el, owl2-ql, owl2-dl")],
            vec![("200", "Query results in the negotiated format, or the service description (text/turtle) without `query`"), ("400", "Invalid query syntax")], false)),
        (M::Post, o("SPARQL", "SPARQL query or update (POST)",
            "Content-Type selects the operation:\n- `application/sparql-query` — query in body\n- `application/sparql-update` — update in body (requires authentication)\n- `application/x-www-form-urlencoded` — `query` or `update` form field\n\nThe dataset parameters ride in the URL, or in the form body for a form-encoded request.",
            vec![qp("default-graph-uri", false, "Query: a graph of the default graph (repeatable); replaces the query's FROM / FROM NAMED"),
                 qp("named-graph-uri", false, "Query: a named graph of the dataset (repeatable)"),
                 qp("using-graph-uri", false, "Update: a graph of the WHERE clause's default graph (repeatable); 400 with an operation that has its own USING, USING NAMED or WITH"),
                 qp("using-named-graph-uri", false, "Update: a named graph of the WHERE clause's dataset (repeatable)")],
            vec![("200", "Query results"), ("204", "Update executed"), ("401", "Authentication required for updates"), ("403", "The target graph holds a model version whose licence allows no altered copies")], false)),
    ]);
    mount(paths, "/sparql/batch", vec![
        (M::Post, o("SPARQL", "Batched SPARQL update",
            "Apply several SPARQL updates (`{\"updates\": [\"…\", …]}`, at most 1000) as ONE transaction: either every statement is applied or none is. Statements run in order and each sees the effect of the previous ones. Requires authentication.",
            vec![], vec![("200", "`status: ok` — every statement applied"), ("422", "`status: rolled_back` — a statement failed at execution and nothing was applied; `error` says which statement and why, and the per-statement `results` mark the failing one `error` and every other one `rolled_back` (`ok` never appears there)"), ("400", "A statement does not parse or is not authorised for this caller; nothing applied"), ("401", "Authentication required"), ("403", "The target graph holds a model version whose licence allows no altered copies")], true)),
    ]);

    // ═══════════════════════════════════════════════════════════════════════
    // Graph Store
    // ═══════════════════════════════════════════════════════════════════════
    let gp = || {
        qp(
            "graph",
            false,
            "Named graph IRI. Omit or use ?default for the default graph.",
        )
    };
    mount(
        paths,
        "/store",
        vec![
            (
                M::Get,
                o(
                    "Graph Store",
                    "Retrieve graph",
                    "Return a named or default graph in the negotiated RDF format.",
                    vec![gp()],
                    vec![("200", "Graph contents"), ("404", "Graph not found")],
                    false,
                ),
            ),
            (
                M::Put,
                o(
                    "Graph Store",
                    "Replace graph",
                    "Replace all triples in the graph. Requires authentication.",
                    vec![gp()],
                    vec![
                        ("204", "Graph replaced"),
                        ("401", "Authentication required"),
                        ("403", "The target graph holds a model version whose licence allows no altered copies"),
                    ],
                    true,
                ),
            ),
            (
                M::Post,
                o(
                    "Graph Store",
                    "Merge into graph",
                    "Add triples to the graph. Requires authentication.",
                    vec![gp()],
                    vec![
                        ("204", "Triples merged"),
                        ("401", "Authentication required"),
                        ("403", "The target graph holds a model version whose licence allows no altered copies"),
                    ],
                    true,
                ),
            ),
            (
                M::Delete,
                o(
                    "Graph Store",
                    "Delete graph",
                    "Delete the graph. Requires authentication.",
                    vec![gp()],
                    vec![
                        ("204", "Graph deleted"),
                        ("401", "Authentication required"),
                        ("403", "The target graph holds a model version whose licence allows no altered copies"),
                    ],
                    true,
                ),
            ),
        ],
    );

    // ═══════════════════════════════════════════════════════════════════════
    // Management
    // ═══════════════════════════════════════════════════════════════════════
    mount(
        paths,
        "/",
        vec![(
            M::Get,
            o(
                "Management",
                "Service description",
                "SPARQL 1.1 Service Description in Turtle.",
                vec![],
                vec![("200", "Service description (text/turtle)")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/health",
        vec![(
            M::Get,
            o(
                "Management",
                "Health check",
                "Liveness probe with status, version, store counters and `capabilities` (the standards this build serves).",
                vec![],
                vec![("200", "Health status JSON")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api-docs/openapi.json",
        vec![(
            M::Get,
            o(
                "Management",
                "OpenAPI document",
                "This OpenAPI 3.0 specification as JSON.",
                vec![],
                vec![("200", "OpenAPI document")],
                false,
            ),
        )],
    );

    mount(paths, "/livez", vec![
        (M::Get, o("Management", "Liveness probe",
            "Answers 200 as long as the process serves HTTP; never touches the store, so a slow query cannot fail it. Use `/health` for store counters.",
            vec![], vec![("200", "Alive")], false)),
    ]);
    mount(paths, "/api/plugins", vec![
        (M::Get, o("Management", "List compiled-in plugins",
            "Every plugin compiled into this binary, with name and version. Each plugin's own routes live under `/ext/{name}` and are described by the plugin, not by this document.",
            vec![], vec![("200", "Array of `{name, version}`")], false)),
    ]);
    mount(paths, "/api/docs", vec![
        (M::Get, o("Docs", "List documentation pages",
            "The in-app documentation pages: the built-in guides plus pages admins added. Admin-only pages are left out for everyone but admins.",
            vec![], vec![("200", "Array of pages")], false)),
    ]);
    mount(paths, "/api/docs/:slug", vec![
        (M::Get, o("Docs", "Get a documentation page",
            "One page by slug, with its Markdown body. An admin-only page answers 404 to non-admins, so its existence is not revealed.",
            vec![], vec![("200", "The page"), ("404", "No such page, or not visible to the caller")], false)),
        (M::Put, ob("Admin", "Create or replace a documentation page",
            "Upsert the page at this slug (admin only). Editing a built-in page keeps the edit across restarts.",
            vec![], json_body(ObjectBuilder::new()
                .property("title", ObjectBuilder::new().schema_type(Type::String))
                .property("category", ObjectBuilder::new().schema_type(Type::String))
                .property("body_md", ObjectBuilder::new().schema_type(Type::String).description(Some("Markdown body.")))
                .property("admin_only", ObjectBuilder::new().schema_type(Type::Boolean))
                .property("sort_order", ObjectBuilder::new().schema_type(Type::Integer))
                .required("title"),
                json!({"title": "Loading data", "category": "Guides", "body_md": "# Loading data\n…", "admin_only": false})),
            vec![("200", "The saved page"), ("401", "Authentication required"), ("403", "Admin role required")], true)),
        (M::Post, ob("Admin", "Create or replace a documentation page (POST)",
            "Same as PUT on this path.",
            vec![], json_body(ObjectBuilder::new()
                .property("title", ObjectBuilder::new().schema_type(Type::String))
                .property("body_md", ObjectBuilder::new().schema_type(Type::String))
                .required("title"),
                json!({"title": "Loading data", "body_md": "# Loading data\n…"})),
            vec![("200", "The saved page"), ("401", "Authentication required"), ("403", "Admin role required")], true)),
        (M::Delete, o("Admin", "Delete a documentation page",
            "Remove the page (admin only). A deleted built-in page is seeded again on the next start.",
            vec![], vec![("204", "Deleted"), ("401", "Authentication required"), ("403", "Admin role required")], true)),
    ]);

    // ═══════════════════════════════════════════════════════════════════════
    // Feedback
    // ═══════════════════════════════════════════════════════════════════════
    mount(paths, "/api/feedback", vec![
        (M::Post, ob("Feedback", "Send a feedback report",
            "File a bug report, feature request, question or other note for this instance's admins. Needs a write-capable principal; rate-limited per client address and capped at 20 reports per user per day. `page` (the in-app path) is optional; `include_browser` records the browser's User-Agent.",
            vec![], json_body(ObjectBuilder::new()
                .property("kind", ObjectBuilder::new().schema_type(Type::String).description(Some("`bug` | `feature` | `question` | `other`.")))
                .property("title", ObjectBuilder::new().schema_type(Type::String))
                .property("body", ObjectBuilder::new().schema_type(Type::String))
                .property("page", ObjectBuilder::new().schema_type(Type::String))
                .property("include_browser", ObjectBuilder::new().schema_type(Type::Boolean))
                .required("kind").required("title").required("body"),
                json!({"kind": "bug", "title": "Import stalls", "body": "The import wizard stops at 90 %.", "page": "/import", "include_browser": true})),
            vec![("201", "The report as its sender sees it"), ("400", "Invalid kind, or a field too long or empty"), ("401", "Authentication required"), ("403", "Read-only principal"), ("429", "Too many reports")], true)),
    ]);
    mount(paths, "/api/feedback/mine", vec![
        (M::Get, o("Feedback", "My feedback reports",
            "The caller's own reports, newest first: `{id, kind, title, body, page, status, admin_response, created_at, updated_at}`. Never another user's reports or the admin's internal note.",
            vec![], vec![("200", "The caller's reports"), ("401", "Authentication required")], true)),
    ]);
    mount(paths, "/api/admin/feedback", vec![
        (M::Get, o("Admin", "Feedback inbox",
            "Every report, newest first, with its sender, browser, app version and internal note (admin only).",
            vec![qp("status", false, "`open` | `in_progress` | `resolved` | `closed`"), qp("kind", false, "`bug` | `feature` | `question` | `other`")],
            vec![("200", "The reports"), ("401", "Authentication required"), ("403", "Admin role required")], true)),
    ]);
    mount(paths, "/api/admin/feedback/:id", vec![
        (M::Patch, ob("Admin", "Triage a feedback report",
            "Set a report's `kind` and `status`, its `admin_response` (shown to the sender) and its internal `admin_note`; an empty string clears a text (admin only).",
            vec![pp("id")], json_body(ObjectBuilder::new()
                .property("kind", ObjectBuilder::new().schema_type(Type::String))
                .property("status", ObjectBuilder::new().schema_type(Type::String))
                .property("admin_response", ObjectBuilder::new().schema_type(Type::String))
                .property("admin_note", ObjectBuilder::new().schema_type(Type::String)),
                json!({"status": "resolved", "admin_response": "Fixed in 0.7.1."})),
            vec![("200", "The updated report"), ("400", "Unknown kind or status"), ("401", "Authentication required"), ("403", "Admin role required"), ("404", "Report not found")], true)),
        (M::Delete, o("Admin", "Delete a feedback report",
            "Remove a report (admin only).",
            vec![pp("id")], vec![("204", "Deleted"), ("401", "Authentication required"), ("403", "Admin role required"), ("404", "Report not found")], true)),
    ]);

    // ═══════════════════════════════════════════════════════════════════════
    // Browse
    // ═══════════════════════════════════════════════════════════════════════
    mount(
        paths,
        "/api/browse/graphs",
        vec![(
            M::Get,
            o(
                "Browse",
                "List named graphs",
                "Named graphs accessible to the caller, with triple counts.",
                vec![],
                vec![("200", "Array of graph objects")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/browse/triples",
        vec![(
            M::Get,
            o(
                "Browse",
                "Browse triples",
                "Paginated triple browser with optional subject/predicate/object/graph filters.",
                vec![
                    qp("subject", false, "Subject IRI filter"),
                    qp("predicate", false, "Predicate IRI filter"),
                    qp("object", false, "Object filter"),
                    qp("graph", false, "Graph IRI filter"),
                    qp("limit", false, "Max results (default 100)"),
                    qp("offset", false, "Result offset"),
                ],
                vec![("200", "Paginated triples with total count")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/browse/resource",
        vec![(
            M::Get,
            o(
                "Browse",
                "Resource neighbourhood",
                "All outgoing and incoming triples for a resource IRI.",
                vec![
                    qp("iri", true, "Resource IRI"),
                    qp("graph", false, "Graph IRI"),
                ],
                vec![("200", "Resource with outgoing and incoming triples")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/browse/resource/context",
        vec![(
            M::Get,
            o(
                "Browse",
                "Resource context",
                "Where a resource belongs: the models that define it, the classes it is an instance of and their models, the datasets holding it and the model each conforms to, and where its instances are.",
                vec![
                    qp("iri", true, "Resource IRI"),
                    qp("graph", false, "Graph IRI the page is scoped to"),
                ],
                vec![("200", "Models, classes, datasets and instance counts for the resource")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/browse/stats",
        vec![(
            M::Get,
            o(
                "Browse",
                "Store statistics",
                "Total triple count, named-graph count and version.",
                vec![],
                vec![("200", "Statistics JSON")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/browse/suggest",
        vec![(
            M::Get,
            o(
                "Browse",
                "Autocomplete suggestions",
                "Prefix-based suggestions of IRIs/labels for type-ahead UIs.",
                vec![
                    qp("q", true, "Search prefix"),
                    qp("limit", false, "Max suggestions"),
                ],
                vec![("200", "Array of suggestions")],
                false,
            ),
        )],
    );

    mount(paths, "/api/browse/facets", vec![
        (M::Get, o("Browse", "Facet counts",
            "Classes, properties and named graphs present in the browse scope, with counts. Takes the same scope parameters as `/api/browse/triples`, so the facets always match what the caller can browse.",
            vec![qp("graph", false, "Single graph IRI; wins over the other scopes"),
                 qp("dataset_id", false, "Dataset id scope"),
                 qp("dataset_ids", false, "Comma-separated dataset ids"),
                 qp("org_id", false, "Organisation id scope"),
                 qp("org_ids", false, "Comma-separated organisation ids"),
                 qp("versions", false, "Per-dataset version pins")],
            vec![("200", "Classes, properties and graphs with counts")], false)),
    ]);

    // ═══════════════════════════════════════════════════════════════════════
    // Datasets
    // ═══════════════════════════════════════════════════════════════════════
    mount(
        paths,
        "/api/datasets",
        vec![
            (
                M::Get,
                o(
                    "Datasets",
                    "List datasets",
                    "Datasets filtered by the caller's access. `shapes_graph_iri` is `null` in the record of a dataset whose shapes graph the caller may not read, with `shapes_graph_withheld: true`: a graph some dataset holds as private is named only to who may read it by the `/sparql` rule (its dataset's writers, graph-ACL readers, admins).",
                    vec![
                        qp(
                            "owner_type",
                            false,
                            "Filter by owner type: user | organisation | group",
                        ),
                        qp("owner_id", false, "Filter by owner id"),
                    ],
                    vec![("200", "Array of datasets")],
                    false,
                ),
            ),
            (
                M::Post,
                ob(
                    "Datasets",
                    "Create dataset",
                    "Create a dataset owned by a user, organisation or group.",
                    vec![],
                    ref_body(
                        "CreateDatasetRequest",
                        json!({
                            "name": "Library Catalogue 2025", "description": "Catalogue of books and publications",
                            "owner_type": "organisation", "owner_id": "org_example",
                            "visibility": "public", "graph_role": "abox"
                        }),
                    ),
                    vec![
                        ("201", "Created dataset"),
                        ("400", "Validation error"),
                        ("401", "Authentication required"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id",
        vec![
            (
                M::Get,
                o(
                    "Datasets",
                    "Get dataset",
                    "Dataset details, including the caller's effective role and permissions. `shapes_graph_iri` is the shapes graph the dataset is configured with, or `null` when there is none or the caller may not read it; `shapes_graph_withheld` is `true` in the second case only. A graph some dataset holds as private is named only to who may read it by the `/sparql` rule (its dataset's writers, graph-ACL readers, admins). So a public dataset's private shapes graph is not named to its viewers or to anonymous callers, and another dataset's private graph linked here is not named to this dataset's writers unless they may read it.",
                    vec![],
                    vec![("200", "Dataset (DatasetView)"), ("404", "Not found")],
                    false,
                ),
            ),
            (
                M::Put,
                ob(
                    "Datasets",
                    "Update dataset",
                    "Update dataset metadata (name, visibility, DCAT/VoID fields). The answer is the dataset record, with `shapes_graph_iri` `null` and `shapes_graph_withheld: true` when the caller may not read the shapes graph (see `GET`).",
                    vec![],
                    ref_body(
                        "UpdateDatasetRequest",
                        json!({
                            "name": "Library Catalogue 2025", "description": "Catalogue of books and publications",
                            "visibility": "public", "license": "https://creativecommons.org/licenses/by/4.0/",
                            "keywords": ["books", "publications"], "contact_email": "data@example.org"
                        }),
                    ),
                    vec![
                        ("200", "Updated dataset"),
                        ("401", "Authentication required"),
                        ("403", "Insufficient role"),
                    ],
                    true,
                ),
            ),
            (
                M::Delete,
                o(
                    "Datasets",
                    "Delete dataset",
                    "Delete the dataset and the graphs it owns: its registered graphs that are in its namespace, that it created, or that the caller may delete directly (an admin, or a graph-ACL write grant), unless another dataset still uses them; and its shapes graph when that is in its namespace. System, SHACL Studio Library and model-registry graphs, and graphs it only links or took over from someone else, lose only their registration.",
                    vec![],
                    vec![
                        ("204", "Deleted"),
                        ("401", "Authentication required"),
                        ("403", "Insufficient role"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/graphs",
        vec![
            (
                M::Get,
                o(
                    "Datasets",
                    "List dataset graphs",
                    "Named graphs registered to the dataset, each as `{graph_iri, graph_role, \
                     private, triple_count}`. A shapes graph that is a requirement profile (it \
                     restates shapes of a base and says which of its properties one use of the \
                     data needs) also has `profile_of`: the graphs of its base, an empty list \
                     when the caller may not read them. Its `graph_role` stays `shapes`; every \
                     other entry is unchanged.",
                    vec![],
                    vec![("200", "Array of graph entries")],
                    false,
                ),
            ),
            (
                M::Post,
                ob(
                    "Datasets",
                    "Add graph to dataset",
                    "Register a named graph with the dataset: one in its own namespace, a new graph (which the dataset creates), or — for a caller who may write it directly (an admin, or a graph-ACL write grant) — an existing graph that already holds data. The dataset's editors can then write it and a detach can delete it, so a graph someone else made is never attached on dataset authority alone. A new graph the graph ACL already grants to someone counts as theirs, like one that holds data. Graphs of another dataset, the system, the model registry or a server feature (`urn:shapes:`, `urn:source:`, `urn:mapping:`, `urn:run:`, `urn:dryrun:`, `urn:ots:`, `urn:config:`, `urn:entailment:`, another dataset's assets graph) are refused. A graph that was private when it last left this dataset is registered private again; `PATCH` with `\"private\": false` makes it public.",
                    vec![],
                    ref_body(
                        "GraphIriRequest",
                        json!({ "graph_iri": "https://data.example.org/graphs/catalogue" }),
                    ),
                    vec![
                        ("201", "Graph added"),
                        ("401", "Authentication required"),
                        ("403", "Graph outside the dataset's boundary, one that already holds data the caller may not write, or a model-registry graph (refused for admins too)"),
                    ],
                    true,
                ),
            ),
            (
                M::Patch,
                ob(
                    "Datasets",
                    "Set graph role / privacy",
                    "Set a registered graph's box role (abox/tbox/shapes/…) or private flag. Role `shapes` adopts the graph into the SHACL Studio Library. A graph made private takes the validation reports on it and its statement provenance along; the dataset's private statement-provenance graph cannot be made public (403).",
                    vec![],
                    ref_body(
                        "PatchDatasetGraphRoleRequest",
                        json!({
                            "graph_iri": "https://data.example.org/graphs/catalogue", "graph_role": "abox", "private": false
                        }),
                    ),
                    vec![
                        ("204", "Graph updated"),
                        ("401", "Authentication required"),
                        (
                            "403",
                            "Write access required, or the private statement-provenance graph cannot be made public",
                        ),
                        ("404", "Graph not registered to this dataset"),
                    ],
                    true,
                ),
            ),
            (
                M::Delete,
                ob(
                    "Datasets",
                    "Remove graph from dataset",
                    "Unregister a named graph from the dataset. The stored graph is also deleted when this dataset had it registered, the graph is the dataset's own (in its namespace, created by it, or one the caller may delete directly: an admin, or a graph-ACL write grant), no other dataset uses it (registered or as its shapes graph), it is not this dataset's shapes graph, and it is neither a system, SHACL Studio Library nor model-registry graph. Otherwise only the registration is removed. The dataset's versions and patch log keep their copies either way: those of a graph that is private when it is detached stay withheld from callers who may not write the dataset. A graph left in the store is read by administrators and graph-ACL readers only (and by the readers of another dataset that holds it), and one that is private when it is detached stays private for whatever else names it: a SHACL Studio Library entry, a shapes graph setting, a validation binding.",
                    vec![],
                    ref_body(
                        "GraphIriRequest",
                        json!({ "graph_iri": "https://data.example.org/graphs/catalogue" }),
                    ),
                    vec![
                        ("204", "Graph removed"),
                        ("401", "Authentication required"),
                        ("404", "Graph not registered to this dataset"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/role",
        vec![(
            M::Put,
            o(
                "Datasets",
                "Update dataset graph-role tagging",
                "Update the dataset's box-role classification used by reasoning and validation.",
                vec![],
                vec![("200", "Updated"), ("401", "Authentication required")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/image",
        vec![
            (
                M::Get,
                o(
                    "Datasets",
                    "Get dataset image",
                    "Dataset thumbnail/logo image.",
                    vec![],
                    vec![("200", "Image bytes"), ("404", "No image")],
                    false,
                ),
            ),
            (
                M::Put,
                o(
                    "Datasets",
                    "Upload dataset image",
                    "Upload a thumbnail/logo (multipart/form-data).",
                    vec![],
                    vec![("204", "Image stored"), ("401", "Authentication required")],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/banner",
        vec![
            (
                M::Get,
                o(
                    "Datasets",
                    "Get dataset banner",
                    "Dataset banner image.",
                    vec![],
                    vec![("200", "Image bytes"), ("404", "No banner")],
                    false,
                ),
            ),
            (
                M::Put,
                o(
                    "Datasets",
                    "Upload dataset banner",
                    "Upload a banner image (multipart/form-data).",
                    vec![],
                    vec![("204", "Banner stored"), ("401", "Authentication required")],
                    true,
                ),
            ),
        ],
    );

    mount(paths, "/api/datasets/:dataset_id/permissions/me", vec![
        (M::Get, o("Datasets", "The caller's access to a dataset",
            "The caller's effective role on one dataset through the whole ACL stack (system role, ownership, organisation and group membership, grants, public readability), so a client can ask \"may I write this?\" without re-deriving the rules. Anonymous callers get the public answer. A dataset the caller may not see answers 404, not 403, so ids cannot be probed.",
            vec![], vec![("200", "`{dataset_id, role, read, write, manage}`"), ("404", "Dataset not found or not visible")], false)),
    ]);
    mount(paths, "/api/datasets/:dataset_id/conformance", vec![
        (M::Get, o("Datasets", "Conformance layer",
            "Which graphs of the dataset play which role, which model versions and shape graphs it declares conformance to (`dct:conformsTo`), and the graphs reasoning reads and the shapes validation applies as a result. A graph some dataset holds as private is named only to who may read it by the `/sparql` rule (its dataset's writers, graph-ACL readers, admins): for anyone else it is left out of `graphs`, `shape_graphs`, `reasoning_sources` and `validation_shapes`.",
            vec![], vec![("200", "Conformance layer JSON"), ("404", "Dataset not found or not visible")], false)),
    ]);
    mount(
        paths,
        "/api/datasets/:dataset_id/profiles/instance",
        vec![(
            M::Get,
            o(
                "Datasets",
                "One instance against the requirement profiles",
                "How one instance stands against every requirement profile of the dataset. \
                 Per profile: `classes`, the classes of the profile the instance belongs to \
                 (by `rdf:type` with subclasses, or by the predicate a SPARQL target names), \
                 each with `complete` and, per path, `required` and whether the instance has \
                 it `filled`, read as the completeness counts read it; and `complete` for the \
                 profile as a whole, `null` when the profile is not about this instance \
                 (`classes` is then empty) or is `withheld` because a base of it is not the \
                 caller's to read. It reads the instance's own statements, so its cost does \
                 not follow the size of the dataset. A read, not a validation run: it records \
                 nothing. `instance` is an IRI, or `_:label` for a blank node as the \
                 completeness list names one; an instance the readable graphs say nothing of \
                 belongs to no class. The instance is read in the dataset graphs the caller \
                 may read (`partial: true` when that is not all of them) and the graphs of \
                 the model version the dataset conforms to. `align=skos` follows the same \
                 links as the completeness counts.",
                vec![
                    qp("instance", true, "IRI of the instance, or `_:label`"),
                    qp("align", false, "`skos`: let aligned terms count too"),
                    qp(
                        "lang",
                        false,
                        "Language of labels and titles (default `en`)",
                    ),
                ],
                vec![
                    (
                        "200",
                        "`{dataset, instance, partial, profiles: [{profile, title, profile_of, \
                         withheld, complete, classes: [{class, shape, label, complete, \
                         properties: [{path, label, min, required, filled}]}]}]}`",
                    ),
                    (
                        "400",
                        "`instance` is missing or no IRI, or `align` is unknown",
                    ),
                    ("404", "Dataset not found or not visible"),
                ],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/profiles/completeness",
        vec![(
            M::Get,
            o(
                "Datasets",
                "Completeness for a requirement profile",
                "How complete the dataset is for one requirement profile: per class of the \
                 profile the number of instances (subclasses included) and how many miss no \
                 required value (`complete`), per path whether it is `required` (the profile's \
                 `sh:minCount` is 1 or more) and how many instances have it `filled` (at least \
                 `min` values; at least one for a path with `sh:minCount 0`, which is relevant \
                 and never required), and in `missing` a page of the instances that miss a \
                 required value, each with the paths it misses. A shape whose target names no \
                 class is listed with `class: null` and not counted. A count, not a validation \
                 run: it records nothing and changes no status. `profile` is the graph IRI of a \
                 profile `GET /api/shacl/profiles?dataset=` lists for the caller; any other \
                 graph answers 404. The counts cover the dataset graphs the caller may read \
                 (`partial: true` when that is not all of them) and the graphs of the model \
                 version the dataset conforms to. With `align=skos`, a class or property that \
                 a model graph in scope links to the profile's term with `skos:exactMatch`, \
                 `skos:closeMatch`, `owl:sameAs`, `owl:equivalentProperty` or \
                 `owl:equivalentClass` counts for it, and is reported under `aligned` with the \
                 link (`via`) and what it filled; `skos:relatedMatch`, `skos:broadMatch` and \
                 `skos:narrowMatch` are never followed. Validation does not use alignment.",
                vec![
                    qp("profile", true, "Graph IRI of the profile"),
                    qp("class", false, "List only instances of this class (IRI)"),
                    qp(
                        "path",
                        false,
                        "List only instances that miss this path (as `path` names it)",
                    ),
                    qp(
                        "limit",
                        false,
                        "Page size of `missing.items` (default 50, max 500)",
                    ),
                    qp(
                        "offset",
                        false,
                        "Instances to skip in `missing.items` (default 0)",
                    ),
                    qp("align", false, "`skos`: count aligned terms too"),
                    qp(
                        "lang",
                        false,
                        "Language of labels and titles (default `en`)",
                    ),
                ],
                vec![
                    (
                        "200",
                        "`{dataset, profile, title, profile_of, partial, classes: [{class, \
                         shape, label, instances, complete, properties: [{path, label, min, \
                         required, filled}]}], missing: {total, limit, offset, items: \
                         [{instance, class, shape, paths}]}}`",
                    ),
                    (
                        "400",
                        "`profile` missing or no IRI, or an unknown `align` value",
                    ),
                    ("403", "A base of the profile is not the caller's to read"),
                    (
                        "404",
                        "Dataset not found or not visible, or `profile` is not a profile of it \
                         the caller may read",
                    ),
                ],
                false,
            ),
        )],
    );
    mount(paths, "/api/datasets/:dataset_id/provenance", vec![
        (M::Get, o("Datasets", "PROV-O provenance",
            "The dataset's provenance trail as one PROV-O document in Turtle: the dataset and its graphs as entities, the commits that changed them as activities, their agents, and the dataset's versions. Graph-level, not per triple. It covers the graphs the caller may read and the commits that touched them, and names the agent of a commit or a version only for OTS_ACTOR_VISIBILITY's audience (default `writers`: accounts that may write the dataset); the dataset's owner is always named.",
            vec![], vec![("200", "PROV-O (text/turtle)"), ("404", "Dataset not found or not visible")], false)),
    ]);
    // A container archive as the request body.
    fn zip_body() -> RequestBody {
        RequestBodyBuilder::new()
            .required(Some(Required::True))
            .description(Some("The container archive (ZIP; an `.icdd` file is one)."))
            .content(
                "application/zip",
                ContentBuilder::new()
                    .schema(Some(ObjectBuilder::new().schema_type(Type::String).format(
                        Some(utoipa::openapi::schema::SchemaFormat::KnownFormat(
                            utoipa::openapi::schema::KnownFormat::Binary,
                        )),
                    )))
                    .build(),
            )
            .build()
    }
    mount(paths, "/api/datasets/:dataset_id/containers/import", vec![
        (M::Post, ob("Import", "Import a linked-document container",
            "Import an ISO 21597-1 ICDD container (`?profile=icdd`, or detected from its `Index.rdf`). Internal, secured and encrypted documents become assets of the dataset (in folder `containers/<cid>`, sub-folders kept), a folder document becomes an asset sub-folder, an external document is recorded with its URL; linksets, RDF data documents and ontology resources become role-typed graphs, and the index a catalogue graph. Secured documents' checksums are verified (SHA-1/224/256/384/512); encrypted documents are kept as flagged opaque files; ISO's own `Container.rdf` / `Linkset.rdf` are recognised and not loaded. The response lists each document's kind, name, version, alternatives, parties and checksum status, the container's parties, and `validation` — the profile validator's report (`conforms`, `violations`, `warnings`, `findings[]` with `severity`, `code`, `message`, `focus`, `file`). A non-conformant container still imports what it can unless `strict=true`, which refuses it with 422 and the report. An index with several container descriptions is always refused. Needs write access and the `asset-archive` feature; body limit `OTS_MAX_UPLOAD_BYTES` (512 MiB). See docs/containers.md.",
            vec![qp("profile", false, "Container profile; `icdd` (default: detected)"),
                 qp("strict", false, "`true`: refuse (422) a container the validator finds a violation in; nothing is stored")],
            zip_body(),
            vec![("201", "Import summary with the validation report"), ("400", "Empty body or not a readable archive"), ("401", "Authentication required"), ("403", "Write access required"), ("404", "Dataset not found, or unknown profile"), ("422", "No profile recognises the archive, the index is unreadable or has several container descriptions, or (strict=true) the container is not conformant — `{error, validation}`"), ("503", "The container carries documents but no object storage is configured")], true)),
    ]);
    mount(paths, "/api/containers/profiles", vec![
        (M::Get, o("Import", "Container profiles",
            "The container profiles this server imports and exports: `{profiles: [{id, label, ontology_resources?}]}`. For `icdd`, `ontology_resources` is `{env, configured, complete, missing[]}`: whether the operator set `OTS_ICDD_ONTOLOGY_DIR` and which of ISO's `Container.rdf` / `Linkset.rdf` it lacks. Without them an export carries the `ontology-resource-missing` warning and is not Part 1-conformant. File names only, never the directory.",
            vec![], vec![("200", "Profiles"), ("401", "Authentication required")], true)),
    ]);
    mount(paths, "/api/containers/validate", vec![
        (M::Post, ob("Import", "Validate a linked-document container",
            "Validate an archive against a container profile without storing anything. For ICDD: Open Triplestore's own SHACL shapes for the Part 1 index and linksets (container description, documents, parties, links, link elements, identifiers — derived from the ontology restrictions, not ISO's annexes) plus structural checks (the root `Index.rdf`, the three folders, `Container.rdf` / `Linkset.rdf` in `Ontology resources/`, every listed file present at its path, duplicate names, path traversal, checksums, link elements naming listed documents, and no extension of the ICDD classes in a Part 1 container). Returns `{profile, conforms, violations, warnings, findings[]}`; `conforms` means no violation.",
            vec![qp("profile", false, "Container profile; `icdd` (default: detected, else `icdd`)")],
            zip_body(),
            vec![("200", "Validation report"), ("400", "Empty body or not a readable archive"), ("401", "Authentication required"), ("404", "Unknown profile")], true)),
    ]);
    mount(
        paths,
        "/api/datasets/:dataset_id/containers/export",
        vec![(
            M::Get,
            o(
                "Import",
                "Export as a linked-document container",
                "The dataset as an ICDD container (`<dataset>.icdd`, a ZIP): `Index.rdf` (RDF/XML, `ICDD-Part1-Container`) with typed parties, every document's `ct:name`, `ct:filename` relative to `Payload documents/` (asset folders kept, names made unique), `ct:filetype`, `ct:format` and `ct:belongsToContainer`; linkset graphs as RDF/XML under `Payload triples/`; other data graphs as RDF documents under `Payload documents/`; model graphs under `Ontology resources/`, plus ISO's `Container.rdf` and `Linkset.rdf` when the operator sets `OTS_ICDD_ONTOLOGY_DIR`. Documents an earlier import brought in keep their IRIs, names, versions, alternatives, parties and kinds. Private graphs and non-public assets only reach callers who may see them. The export runs the validator on itself: `X-Container-Conforms`, `X-Container-Validation` (`violations=…; warnings=…`) and `X-Container-Findings` (finding codes; `ontology-resource-missing` when the ISO files are not configured — not Part 1-conformant).",
                vec![qp("profile", false, "Container profile; `icdd` (default)")],
                vec![
                    ("200", "The container (application/zip)"),
                    ("404", "Dataset not found or not visible, or unknown profile"),
                ],
                false,
            ),
        )],
    );
    mount(paths, "/api/datasets/:dataset_id/form-manifest", vec![
        (M::Get, o("Validation", "Form manifest",
            "Everything an external form platform needs to load the dataset and its SHACL shapes itself: dataset metadata, prefixes, the effective shapes (Turtle and SHACLC) with their target classes, the data graph IRIs and the SPARQL and Graph Store endpoints. Anonymous for a public dataset; private graphs the caller may not read are left out.",
            vec![], vec![("200", "Form manifest JSON"), ("403", "Access denied"), ("404", "Dataset not found")], false)),
    ]);

    // ═══════════════════════════════════════════════════════════════════════
    // Access Control
    // ═══════════════════════════════════════════════════════════════════════
    mount(
        paths,
        "/api/datasets/:dataset_id/access",
        vec![
            (
                M::Get,
                o(
                    "Access Control",
                    "List access entries",
                    "Users with explicit access to the dataset.",
                    vec![],
                    vec![
                        ("200", "Array of access entries"),
                        ("401", "Authentication required"),
                    ],
                    true,
                ),
            ),
            (
                M::Post,
                o(
                    "Access Control",
                    "Grant user access",
                    "Grant a user a role on the dataset.",
                    vec![],
                    vec![
                        ("201", "Access granted"),
                        ("401", "Authentication required"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/access/:user_id",
        vec![(
            M::Delete,
            o(
                "Access Control",
                "Revoke user access",
                "Remove a user's explicit access entry.",
                vec![],
                vec![
                    ("204", "Access revoked"),
                    ("401", "Authentication required"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/grants",
        vec![
            (
                M::Get,
                o(
                    "Access Control",
                    "List role grants",
                    "Role grants to users, groups and organisations on the dataset.",
                    vec![],
                    vec![
                        ("200", "Array of grants"),
                        ("401", "Authentication required"),
                    ],
                    true,
                ),
            ),
            (
                M::Put,
                ob(
                    "Access Control",
                    "Set role grant",
                    "Grant or update a principal's role (viewer/editor/admin) on the dataset.",
                    vec![],
                    ref_body(
                        "SetResourceGrantRequest",
                        json!({
                            "principal_type": "group", "principal_id": "grp_gis", "role": "editor"
                        }),
                    ),
                    vec![("200", "Grant set"), ("401", "Authentication required")],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/grants/:principal_type/:principal_id",
        vec![(
            M::Delete,
            o(
                "Access Control",
                "Remove role grant",
                "Remove a principal's role grant on the dataset.",
                vec![],
                vec![("204", "Grant removed"), ("401", "Authentication required")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/share-links",
        vec![(
            M::Post,
            o(
                "Access Control",
                "Create share link",
                "Mint a tokenised link granting time-limited access to the dataset.",
                vec![],
                vec![
                    ("201", "Share link with token"),
                    ("401", "Authentication required"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/share-links/redeem",
        vec![(
            M::Post,
            o(
                "Access Control",
                "Redeem share link",
                "Redeem a share-link token to obtain access to the linked dataset.",
                vec![],
                vec![
                    ("200", "Access granted"),
                    ("404", "Invalid or expired token"),
                ],
                false,
            ),
        )],
    );

    // ═══════════════════════════════════════════════════════════════════════
    // API Services (saved queries) — dataset / organisation / group
    // ═══════════════════════════════════════════════════════════════════════
    // Mounted three times (one per scope) with identical shapes.
    for (scope_tag, base, owner) in [
        ("dataset", "/api/datasets/:dataset_id", "dataset"),
        ("organisation", "/api/organisations/:org_id", "organisation"),
        ("group", "/api/groups/:group_id", "group"),
    ] {
        let svc = format!("{base}/api-services");
        mount(paths, &svc, vec![
            (M::Get, o("API Services", &format!("List API services ({scope_tag})"),
                "Saved SPARQL queries published as APIs for this scope. Public scopes are readable anonymously.",
                vec![], vec![("200", "Array of API services with a can_write flag")], false)),
            (M::Post, ob("API Services", &format!("Create API service ({scope_tag})"),
                &format!("Publish a new parameterised, versioned SPARQL query for this {owner}. Use {{{{name}}}} placeholders in the query for each declared parameter. Requires owner-admin rights and a write scope."),
                vec![], api_service_body(true),
                vec![("201", "Created API service"), ("400", "Invalid query or parameters"), ("401", "Authentication required")], true)),
        ]);
        mount(paths, &format!("{svc}/:slug"), vec![
            (M::Get, o("API Services", &format!("Get API service ({scope_tag})"),
                "Full definition of one API service, including its current SPARQL text and parameters.",
                vec![], vec![("200", "API service"), ("404", "Not found")], false)),
            (M::Put, ob("API Services", &format!("Update API service ({scope_tag})"),
                "Update metadata or parameters. Supplying `sparql` creates a new revision; `note` annotates it.",
                vec![], api_service_body(false),
                vec![("200", "Updated API service (new revision)"), ("401", "Authentication required")], true)),
            (M::Delete, o("API Services", &format!("Delete API service ({scope_tag})"),
                "Delete the API service together with its revision and test history.",
                vec![], vec![("204", "Deleted"), ("401", "Authentication required")], true)),
        ]);
        mount(paths, &format!("{svc}/:slug/run"), vec![
            (M::Get, o("API Services", &format!("Run API service (GET, {scope_tag})"),
                "Execute the service. Pass each declared parameter as a query-string field. The reserved `version` selects a dataset version (or `latest`/`live`). Results are content-negotiated. See the scope's openapi.json for the exact per-service parameters.",
                vec![qp("version", false, "Dataset version label, or 'latest'/'live'. Defaults to the most recent known-good version.")],
                vec![("200", "SPARQL results"), ("400", "Invalid parameter value"), ("401", "Authentication required for private scopes"), ("404", "Service not found")], false)),
            (M::Post, o("API Services", &format!("Run API service (POST, {scope_tag})"),
                "Execute the service with a JSON body `{ version?, parameters: { … } }`. Equivalent to the GET form for callers that prefer a body.",
                vec![], vec![("200", "SPARQL results"), ("400", "Invalid parameter value"), ("401", "Authentication required for private scopes")], false)),
        ]);
        mount(
            paths,
            &format!("{svc}/:slug/revisions"),
            vec![(
                M::Get,
                o(
                    "API Services",
                    &format!("List service revisions ({scope_tag})"),
                    "Immutable edit history of the service's SPARQL text.",
                    vec![],
                    vec![("200", "Array of revisions")],
                    false,
                ),
            )],
        );
        mount(paths, &format!("{svc}/:slug/tests"), vec![
            (M::Get, o("API Services", &format!("List service version tests ({scope_tag})"),
                "Regression-test outcomes recorded as the dataset gains new versions (ok / changed / error).",
                vec![], vec![("200", "Array of test results")], false)),
        ]);
        mount(paths, &format!("{svc}/:slug/tests/:test_id/ack"), vec![
            (M::Post, o("API Services", &format!("Acknowledge a test result ({scope_tag})"),
                "Acknowledge a changed/failed regression result so it no longer flags as unreviewed.",
                vec![], vec![("200", "Acknowledged"), ("401", "Authentication required")], true)),
        ]);
        mount(paths, &format!("{svc}/:slug/repair"), vec![
            (M::Post, o("API Services", &format!("LLM-repair a broken service ({scope_tag})"),
                "Ask the LLM bridge to suggest a fix for a failing query. Body `{ error?, save? }`; with `save:true` the suggestion is committed as a new revision.",
                vec![], vec![("200", "Suggested (or saved) SPARQL"), ("401", "Authentication required"), ("503", "LLM gateway unavailable")], true)),
        ]);
        mount(paths, &format!("{base}/openapi.json"), vec![
            (M::Get, o("API Services", &format!("API-services OpenAPI document ({scope_tag})"),
                &format!("Auto-generated OpenAPI 3 document describing this {owner}'s published API services as runnable endpoints. Render it in any OpenAPI UI."),
                vec![], vec![("200", "OpenAPI document"), ("404", "Scope not found")], false)),
        ]);
    }

    // ═══════════════════════════════════════════════════════════════════════
    // SPARQL Services (graph-scoped endpoints)
    // ═══════════════════════════════════════════════════════════════════════
    mount(paths, "/api/datasets/:dataset_id/services", vec![
        (M::Get, o("SPARQL Services", "List SPARQL services", "Named SPARQL endpoints defined on the dataset, each scoped to a chosen subset of graphs.",
            vec![], vec![("200", "Array of services")], false)),
        (M::Post, ob("SPARQL Services", "Create SPARQL service", "Define a new named SPARQL endpoint; add graphs to it afterwards.",
            vec![], ref_body("CreateServiceRequest", json!({
                "name": "Public catalogue", "slug": "public-catalogue", "description": "Catalogue graph only"
            })),
            vec![("201", "Created service"), ("401", "Authentication required")], true)),
    ]);
    mount(
        paths,
        "/api/datasets/:dataset_id/services/:service_id",
        vec![
            (
                M::Get,
                o(
                    "SPARQL Services",
                    "Get SPARQL service",
                    "Service definition and its graph set.",
                    vec![],
                    vec![
                        ("200", "Service"),
                        ("404", "Service not found in this dataset"),
                    ],
                    false,
                ),
            ),
            (
                M::Put,
                ob(
                    "SPARQL Services",
                    "Update SPARQL service",
                    "Rename, re-describe or (de)activate the service. `is_active: false` \
                     switches its SPARQL endpoint off (it answers 404 until reactivated); \
                     omitting `is_active` leaves it as it was.",
                    vec![],
                    ref_body(
                        "UpdateServiceRequest",
                        json!({
                            "name": "Public catalogue", "description": "Catalogue graph only", "is_active": true
                        }),
                    ),
                    vec![
                        ("200", "Updated service"),
                        ("401", "Authentication required"),
                        ("403", "Write access required"),
                        ("404", "Service not found in this dataset"),
                    ],
                    true,
                ),
            ),
            (
                M::Delete,
                o(
                    "SPARQL Services",
                    "Delete SPARQL service",
                    "Delete the service (its graphs are untouched).",
                    vec![],
                    vec![
                        ("204", "Deleted"),
                        ("401", "Authentication required"),
                        ("403", "Write access required"),
                        ("404", "Service not found in this dataset"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/services/:service_id/graphs",
        vec![
            (
                M::Get,
                o(
                    "SPARQL Services",
                    "List service graphs",
                    "Graphs included in the service's query scope.",
                    vec![],
                    vec![("200", "Array of graph IRIs"), ("404", "Service not found in this dataset")],
                    false,
                ),
            ),
            (
                M::Post,
                ob(
                    "SPARQL Services",
                    "Add graph to service",
                    "Include a named graph in the service's scope. The dataset must hold the graph: inside its namespace, one of its well-known graphs, or registered to it (admins may name any graph). A query serves only the service graphs the dataset holds at that moment.",
                    vec![],
                    ref_body(
                        "GraphIriRequest",
                        json!({ "graph_iri": "https://data.example.org/graphs/catalogue" }),
                    ),
                    vec![
                        ("201", "Graph added"),
                        ("401", "Authentication required"),
                        ("403", "Write access required, or the dataset does not hold the graph"),
                        ("404", "Service not found in this dataset"),
                    ],
                    true,
                ),
            ),
            (
                M::Delete,
                ob(
                    "SPARQL Services",
                    "Remove graph from service",
                    "Remove a named graph from the service's scope.",
                    vec![],
                    ref_body(
                        "GraphIriRequest",
                        json!({ "graph_iri": "https://data.example.org/graphs/catalogue" }),
                    ),
                    vec![
                        ("204", "Graph removed"),
                        ("401", "Authentication required"),
                        ("403", "Write access required"),
                        ("404", "Service not found in this dataset"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/services/:service_slug/sparql",
        vec![
            (
                M::Get,
                o(
                    "SPARQL Services",
                    "Query a SPARQL service (GET)",
                    "Run a SPARQL query restricted to the service's graphs. A service \
                     that has been deactivated (`is_active: false`) answers `404 Service \
                     not found`, exactly like one that does not exist, to every caller \
                     including the dataset's owner and writers; reactivate it to query \
                     it again.",
                    vec![qp("query", true, "SPARQL query string")],
                    vec![
                        ("200", "SPARQL results"),
                        (
                            "404",
                            "Dataset or service not found, or the service is inactive",
                        ),
                    ],
                    false,
                ),
            ),
            (
                M::Post,
                o(
                    "SPARQL Services",
                    "Query a SPARQL service (POST)",
                    "Run a SPARQL query (body or form) restricted to the service's graphs. \
                     A deactivated service answers `404 Service not found` to every caller, \
                     as for GET.",
                    vec![],
                    vec![
                        ("200", "SPARQL results"),
                        (
                            "404",
                            "Dataset or service not found, or the service is inactive",
                        ),
                    ],
                    false,
                ),
            ),
        ],
    );

    // ═══════════════════════════════════════════════════════════════════════
    // Versions
    // ═══════════════════════════════════════════════════════════════════════
    mount(
        paths,
        "/api/datasets/:dataset_id/versions",
        vec![
            (
                M::Get,
                o(
                    "Versions",
                    "List versions",
                    "Version snapshots of the dataset, newest first. A caller who may write the dataset gets each record whole. Any other caller gets it for the graphs they may read: `source_map` and `snapshot_graphs` leave out the graphs whose live source graph is private (and a snapshot the map does not tie to a source graph), `quad_count` and `content_hash` are the totals of the graphs that remain (absent when one of them has none), and `change_count` is absent. A version that covers no private graph is returned as it is. `created_by` is null unless the caller is in OTS_ACTOR_VISIBILITY's audience (default `writers`: accounts that may write the dataset). The same holds on `…/versions/{ver}`.",
                    vec![],
                    vec![("200", "Array of versions")],
                    false,
                ),
            ),
            (
                M::Post,
                o(
                    "Versions",
                    "Create version",
                    "Snapshot the current dataset state as a new version.",
                    vec![],
                    vec![
                        ("201", "Created version"),
                        ("401", "Authentication required"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/versions/:ver",
        vec![
            (
                M::Get,
                o(
                    "Versions",
                    "Get version",
                    "Metadata for one version: its status, kind, graph map (`source_map`, `snapshot_graphs`), totals and notes. A caller who may not write the dataset gets the record without its private graphs and with the totals of the graphs that remain, as on the versions listing.",
                    vec![],
                    vec![("200", "Version metadata"), ("404", "Not found")],
                    false,
                ),
            ),
            (
                M::Patch,
                o(
                    "Versions",
                    "Update version metadata",
                    "Edit a version's notes/labels.",
                    vec![],
                    vec![("200", "Updated"), ("401", "Authentication required")],
                    true,
                ),
            ),
            (
                M::Delete,
                o(
                    "Versions",
                    "Delete version",
                    "Remove a version and drop its snapshot graphs. A published version is refused with 409 unless `?force=true`; deprecate it first.",
                    vec![qp("force", false, "`true` to delete a published version")],
                    vec![
                        ("200", "`{deleted, graphs_dropped}`"),
                        ("401", "Authentication required"),
                        ("403", "Write access required"),
                        ("404", "Version not found"),
                        ("409", "Published version; force required"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/versions/:ver/data",
        vec![(
            M::Get,
            o(
                "Versions",
                "Download version data",
                "RDF data captured in this version, in the negotiated format.",
                vec![],
                vec![("200", "RDF data")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/versions/:ver/stage",
        vec![(
            M::Post,
            o(
                "Versions",
                "Stage version",
                "Move the version into the staging state for review.",
                vec![],
                vec![("200", "Staged"), ("401", "Authentication required")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/versions/:ver/publish",
        vec![(
            M::Post,
            o(
                "Versions",
                "Publish version",
                "Publish the version as the current authoritative release.",
                vec![],
                vec![("200", "Published"), ("401", "Authentication required")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/versions/:ver/deprecate",
        vec![(
            M::Post,
            o(
                "Versions",
                "Deprecate version",
                "Mark a published version as deprecated.",
                vec![],
                vec![("200", "Deprecated"), ("401", "Authentication required")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/versions/:ver/restore",
        vec![(
            M::Post,
            o(
                "Versions",
                "Restore version",
                "Restore the dataset's live data to this version's snapshot. Each snapshot graph goes through the dataset graph gate: one the dataset no longer holds and may not take back (someone else's since, a source run a later promotion replaced, a model-registry graph) is skipped. The response is `{restored, skipped: [{graph, reason}], version}`.",
                vec![],
                vec![("200", "Restored (see `skipped`)"), ("401", "Authentication required")],
                true,
            ),
        )],
    );
    mount(paths, "/api/datasets/:dataset_id/versions/:ver/diff/:other", vec![
        (M::Get, o("Versions", "Diff two versions", "What changed from `ver` to `other` (another version, or `live` for the current graphs): per-graph `added` / `removed` counts as JSON, or with `?format=rdf-patch` (or `Accept: application/rdf-patch`) an RDF Patch that turns `ver` into `other` — `PD` / `PA` rows for the prefix-table changes when both sides recorded a table, then `D` / `A` quads against the live graph names, blank nodes by the store's ids. A diff to a version has a name-based `H id`, and its `H prev` names the diff from the version cut before `ver` to `ver`, so consecutive diffs chain. Graphs a non-writer may not read are left out.",
            vec![], vec![("200", "JSON counts or `application/rdf-patch`"), ("404", "Dataset or version not found")], false)),
    ]);
    mount(paths, "/api/datasets/:dataset_id/prefixes", vec![
        (M::Get, o("Datasets", "Dataset prefix table", "The dataset's own prefixes, `[{label, namespace, updated_by, updated_at}]` by label: part of its data, changed by an applied RDF Patch's `PA` / `PD` rows, recorded with each version and restored with it, and declared by the dataset's Turtle and TriG exports ahead of the prefix registry. The label may be empty (the default prefix `:`).",
            vec![], vec![("200", "The table"), ("404", "Dataset not found")], false)),
        (M::Put, o("Datasets", "Replace the prefix table", "Body: `{label: namespace}` — the whole table. A label is a Turtle `PN_PREFIX` or empty; a namespace any absolute IRI.",
            vec![], vec![("200", "The new table"), ("400", "Invalid label or namespace"), ("401", "Authentication required"), ("403", "Write access required")], true)),
    ]);
    mount(paths, "/api/datasets/:dataset_id/prefixes/:label", vec![
        (M::Put, o("Datasets", "Set a prefix", "Body: `{namespace}`. Sets or repoints one label of the dataset's prefix table.",
            vec![], vec![("201", "Added"), ("200", "Repointed"), ("400", "Invalid label or namespace"), ("401", "Authentication required"), ("403", "Write access required")], true)),
        (M::Delete, o("Datasets", "Remove a prefix", "Removes one label from the dataset's prefix table.",
            vec![], vec![("204", "Removed"), ("404", "No such prefix"), ("401", "Authentication required"), ("403", "Write access required")], true)),
    ]);
    mount(paths, "/api/datasets/:dataset_id/log", vec![
        (M::Get, o("Versions", "Dataset patch log", "The dataset's RDF Patch log (RDF Delta patch log, named by the dataset id): `{name, init, latest: {version, id}, entries: [{version, id, prev, kind, author, dataset_version, default_graph, graphs, created_at}]}`. `kind` is `patch` (appended here) or `version` (a version cut, the diff from the previous cut). An entry that changes a graph the caller may not read is listed as `{version, id, prev, kind, withheld: true}`. `author` is null unless the caller is in OTS_ACTOR_VISIBILITY's audience (default `writers`: accounts that may write the dataset). Page with `?after={version}&limit=`.",
            vec![], vec![("200", "The log"), ("404", "Dataset not found")], false)),
        (M::Post, o("Versions", "Append to the patch log", "Append an RDF Patch. It needs exactly one `H id` (an IRI the log does not hold) and at most one `H prev`, which must name the log's latest entry — none only when the log is empty; a mismatch is a 409 naming the latest entry, and nothing changes. The patch is then applied exactly as `POST …/patch` applies one (with `?graph=` for triples) and appended only when that succeeds. Writes made any other way are not journaled. Response: the apply result plus `{version, prev}`.",
            vec![], vec![("200", "Applied and appended"), ("400", "Invalid patch or headers"), ("401", "Authentication required"), ("403", "Write access required"), ("409", "H id taken, or H prev is not the latest entry"), ("422", "A SHACL write gate refused it")], true)),
    ]);
    mount(paths, "/api/datasets/:dataset_id/log/init", vec![
        (M::Get, o("Versions", "Patch log version 0", "The dataset the log starts from, as TriG (or N-Quads with `?format=nquads`): each graph under its live name, the prefix table declared. Empty for a log a version cut started, or one started on an empty dataset; otherwise the draft version cut when the first patch was appended (410 once that version is deleted).",
            vec![], vec![("200", "RDF data"), ("404", "Dataset not found, or the log is empty"), ("410", "Version 0's version was deleted")], false)),
    ]);
    mount(paths, "/api/datasets/:dataset_id/log/current", vec![
        (M::Get, o("Versions", "Latest patch in the log", "The log's latest patch, `application/rdf-patch`, with its log version in `X-Patch-Log-Version` (and `X-Patch-Default-Graph` when its triples went to a `?graph=`).",
            vec![], vec![("200", "The patch"), ("403", "It changes a graph the caller may not read"), ("404", "Dataset not found, or the log is empty")], false)),
    ]);
    mount(paths, "/api/datasets/:dataset_id/log/patch/:reference", vec![
        (M::Get, o("Versions", "A patch in the log", "One patch, by log version (all digits) or by id (the full IRI, or the UUID of a `uuid:` / `urn:uuid:` id), exactly as appended.",
            vec![], vec![("200", "The patch"), ("403", "It changes a graph the caller may not read"), ("404", "No such patch")], false)),
    ]);
    mount(paths, "/api/datasets/validate-and-commit", vec![
        (M::Post, o("Versions", "Validate and commit", "Validate a proposed dataset change and, if it passes, commit it as a new version atomically.",
            vec![], vec![("200", "Committed"), ("400", "Validation failed"), ("401", "Authentication required")], true)),
    ]);

    mount(paths, "/api/datasets/:dataset_id/versions/gc", vec![
        (M::Post, ob("Versions", "Collect old versions",
            "Retention: keep the newest `keep` non-published versions and delete the rest with their snapshot graphs. Published versions are never collected; deprecate and delete them explicitly.",
            vec![], json_body(ObjectBuilder::new()
                .property("keep", ObjectBuilder::new().schema_type(Type::Integer))
                .required("keep"),
                json!({"keep": 10})),
            vec![("200", "`{kept, deleted}`"), ("401", "Authentication required"), ("403", "Write access required")], true)),
    ]);

    // ═══════════════════════════════════════════════════════════════════════
    // History (branches & commits)
    // ═══════════════════════════════════════════════════════════════════════
    mount(
        paths,
        "/api/datasets/:dataset_id/branches",
        vec![
            (
                M::Get,
                o(
                    "History",
                    "List branches",
                    "Branches of the dataset's commit history. A branch's `owner` is null unless the caller is in OTS_ACTOR_VISIBILITY's audience (default `writers`: accounts that may write the dataset). A tip's `ahead` and `behind` against the latest published version count the graphs the caller may read: for a caller who may not write the dataset, a change in a private graph is not counted.",
                    vec![],
                    vec![("200", "Array of branches")],
                    false,
                ),
            ),
            (
                M::Post,
                o(
                    "History",
                    "Create branch",
                    "Create a new branch from a commit or the current head.",
                    vec![],
                    vec![
                        ("201", "Created branch"),
                        ("401", "Authentication required"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/commits",
        vec![(
            M::Get,
            o(
                "History",
                "List commits",
                "Commit history for the dataset (optionally per branch): the commits that touched a graph the caller may read, each listing only those graphs. `actor_iri`, `actor_username` and `actor_display_name` are present only for OTS_ACTOR_VISIBILITY's audience (default `writers`: accounts that may write the dataset).",
                vec![
                    qp("branch", false, "Branch name"),
                    qp("limit", false, "Max commits"),
                ],
                vec![("200", "Array of commits")],
                false,
            ),
        )],
    );

    // ═══════════════════════════════════════════════════════════════════════
    // Validation (SHACL & ShEx)
    // ═══════════════════════════════════════════════════════════════════════
    mount(
        paths,
        "/api/datasets/:dataset_id/validate",
        vec![(
            M::Post,
            o(
                "Validation",
                "Validate dataset (SHACL)",
                "Run SHACL validation against the dataset's shapes graph. The run reads only the \
                 dataset graphs the caller may read (a private graph only for the dataset's \
                 writers); a run that could not read all of them is answered as a test run \
                 (`test: true`, `partial: true`) and not recorded. The shapes graphs are \
                 validated a unit at a time: each by itself, a requirement profile (a shapes \
                 graph that names its base with `prof:isProfileOf` or `owl:imports`, or only \
                 restates node shapes of another shapes graph with cardinalities) together \
                 with its base, as one shapes graph. `report.units` lists them with their \
                 `role` (`base` | `profile`), `focus_nodes`, `results_count`, `conforms` and \
                 `outcome` (`conforms` | `does_not_conform` | `nothing_checked` | `withheld`): \
                 a unit whose shapes selected no node is `nothing_checked`, and a profile \
                 whose base the caller may not read is `withheld`, not validated at all, which \
                 makes the run partial. Every result names the shapes graph that states its \
                 constraint (`shapes_graph`); a constraint of the base is reported once. An \
                 optional JSON body `{\"shapes_graph\": \"<iri>\"}` validates against that \
                 graph instead of the dataset's own; when it is a profile, its base is added \
                 the same way.",
                vec![],
                vec![
                    ("200", "Validation report"),
                    ("401", "Authentication required"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/shapes",
        vec![
            (
                M::Get,
                o(
                    "Validation",
                    "Get shapes graph",
                    "The dataset's SHACL shapes graph in Turtle, or with `?format=shaclc` / `Accept: text/shaclc` in the W3C SHACL Compact Syntax: lossless, or a 422 whose `losses` list names every triple (subject, predicate, object, reason) the syntax cannot carry. A shapes graph some dataset holds as private is served only to those who may read it (the `/sparql` rule: its dataset's writers, graph-ACL read grants, admins).",
                    vec![qp("format", false, "`shaclc` for SHACL Compact Syntax; otherwise Turtle"), qp("lossy", false, "With SHACL-C: `true` returns the partial document (200, `X-SHACLC-Losses` count, losses named in a leading comment) instead of a 422.")],
                    vec![
                        ("200", "Shapes graph (text/turtle or text/shaclc)"),
                        ("400", "SHACL-C requested for a dataset that resolves to several shapes graphs"),
                        ("401", "Authentication required"),
                        ("422", "SHACL-C cannot express the whole graph (`losses` listed)"),
                        ("404", "No shapes graph, or none the caller may read"),
                    ],
                    true,
                ),
            ),
            (
                M::Put,
                o(
                    "Validation",
                    "Upload shapes graph",
                    "Replace the dataset's SHACL shapes graph (Turtle, or the W3C SHACL Compact Syntax with Content-Type: text/shaclc). SHACL-C is parsed strictly: input the grammar does not allow is a 400 naming its position and nothing is stored. A shapes graph the dataset only links (set with `PUT /shacl`, outside its namespace and not registered to it) is written only when it holds no data yet or the caller may write it directly; it is then registered to the dataset with the shapes role (an admin's write too), so the dataset's editors write it from then on. A SHACL Studio Library graph is written by those who may edit its Library entry.",
                    vec![qp("dialect", false, "SHACL-C grammar: `w3c` (default, the W3C SHACL Compact Syntax) or `legacy` (the dialect of 0.7 and earlier; deprecated, logged, accepted for one more release)."), qp("lenient", false, "With `dialect=legacy` only: `true` or `1` ignores unrecognised input instead of failing on it. Refused (400) for the W3C grammar, which is always strict.")],
                    vec![
                        ("204", "Shapes graph updated"),
                        ("400", "SHACL-C parse error (position named)"),
                        ("401", "Authentication required"),
                        ("403", "The shapes graph is linked, not the dataset's, and the caller may not write it; or it is a model-registry graph"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/shacl",
        vec![(
            M::Put,
            ob(
                "Validation",
                "Configure SHACL-on-write",
                "Enable/disable validation on write and choose the shapes graph. Linking is a read: for a non-admin the graph must be in the dataset's namespace, a SHACL Studio Library graph they may see, new (and granted to no one through the graph ACL), or one they may read (a graph-ACL read grant, or the shapes graph of a dataset they may read). Another dataset's shapes graph (its default `urn:dataset:{id}:shapes` included) is linkable by those who may read that dataset; an empty graph another dataset links is linkable only once its shapes are written. Resending the link the dataset already has is not checked again. A caller who may not read the linked graph is served `shapes_graph_iri: null` and `shapes_graph_withheld: true` in the dataset record; from such a caller a request without `shapes_graph_iri` (or with `null`) leaves the link as it is, so saving the on-write setting does not unlink a graph they were not shown, and an empty string clears it. From anyone else `null` clears it. Never a model-registry graph (bind a model's shapes in the SHACL Studio instead).",
                vec![],
                ref_body(
                    "DatasetShaclRequest",
                    json!({
                        "shacl_on_write": true, "shapes_graph_iri": "https://data.example.org/shapes"
                    }),
                ),
                vec![
                    ("204", "Updated"),
                    ("401", "Authentication required"),
                    ("403", "The caller may not link that graph"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/infer",
        vec![(
            M::Post,
            o(
                "Validation",
                "Run SHACL-AF inference",
                "Materialise inferred triples using SHACL-AF rules. Needs write access to the \
                 dataset. The rules of a shapes graph some dataset holds as private run only for \
                 who may read it (its dataset's writers, graph-ACL readers, admins); a run that \
                 leaves one out answers `partial: true`.",
                vec![],
                vec![
                    ("200", "Inference result with count and `partial`"),
                    (
                        "400",
                        "The dataset has no shapes graph, or none the caller may read",
                    ),
                    ("401", "Authentication required"),
                    ("403", "Write access to the dataset required"),
                ],
                true,
            ),
        )],
    );
    // Repair layer (docs/repair.md): proposals computed in a sandbox,
    // reviewed, then applied through the write gates.
    {
        let repair_body = json_body(
            ObjectBuilder::new()
                .property("rules", ArrayBuilder::new().items(ObjectBuilder::new().schema_type(Type::String)).description(Some("Graphs holding authored ots:Rule resources the caller may read.")))
                .property("derive", ObjectBuilder::new().description(Some("Which rules to compile: from_shapes (default true), from_owl (default true), entailment_rules (rdfs:domain/range/subClassOf, default false), shacl_rules (import SHACL-AF sh:rule, default false).")))
                .property("policies", ArrayBuilder::new().items(ObjectBuilder::new().schema_type(Type::String).enum_values(Some(["closed-delete", "maxCount-keep-lexmin", "datatype-relabel"]))).description(Some("Opt-in policies that make a declared choice.")))
                .property("shapes_graph", ObjectBuilder::new().schema_type(Type::String).description(Some("Use this shapes graph instead of the dataset's.")))
                .property("scope", ObjectBuilder::new().description(Some("graphs: dataset graphs to copy (default all); focus: focus-node IRIs the rules are limited to.")))
                .property("budget", ObjectBuilder::new().description(Some("rounds (default 100, cap 1000), nulls (10 000, cap 1 000 000), ops (50 000, cap 500 000), timeout_secs (the query timeout, cap 240).")))
                .property("validate", ObjectBuilder::new().schema_type(Type::Boolean).description(Some("Validate the sandbox before and after: counts by severity and the residual results.")))
                .property("persist", ObjectBuilder::new().schema_type(Type::Boolean).description(Some("Keep the proposal for review (…/repair/proposals).")))
                .property("semi_naive", ObjectBuilder::new().schema_type(Type::Boolean).description(Some("false re-evaluates every rule in full each round (default true).")))
                .property("heuristic_rules", ObjectBuilder::new().schema_type(Type::String).description(Some("Turtle ots:Rules proposed by the assistant: run alone under the heuristic guard and a smaller budget."))),
            json!({ "validate": true, "persist": true, "policies": [], "budget": { "rounds": 100 } }),
        );
        mount(
            paths,
            "/api/datasets/:dataset_id/repair",
            vec![(
                M::Post,
                ob(
                    "Validation",
                    "Propose a repair",
                    "Run the dataset's repair rules — compiled from its SHACL Core shapes and OWL axioms, authored as ots:Rule, or both — as a restricted chase over a throwaway copy, and answer with a proposal: an RDF Patch whose every line is explained (rule, trigger, premises, the violation it answers), plus merges, conflicts, what was left report-only and why, and optionally the validation before and after. Nothing is written. Needs write access to the dataset (a proposal quotes what it would delete). `Accept: application/rdf-patch` returns the patch text only. A budget that runs out returns the partial proposal with `summary.exhausted`.",
                    vec![],
                    repair_body,
                    vec![
                        ("200", "The proposal (JSON report, or the patch text)"),
                        ("400", "A rule that does not load, a rule set that cannot be stratified, no shapes graph, or premises over OTS_REPAIR_MAX_QUADS"),
                        ("401", "Authentication required"),
                        ("403", "Write access to the dataset required, or a named graph the caller may not read"),
                        ("404", "No such dataset, or one the caller cannot see"),
                        ("503", "Server overloaded (a repair is already running), or the time budget ran out copying the dataset"),
                    ],
                    true,
                ),
            )],
        );
        mount(
            paths,
            "/api/datasets/:dataset_id/repair/proposals",
            vec![(
                M::Get,
                o(
                    "Validation",
                    "List repair proposals",
                    "The proposals kept for the dataset (newest 20, OTS_REPAIR_PROPOSAL_TTL_DAYS days), newest first, with status and `stale` — a proposal whose dataset changed since it was computed becomes `superseded`. Write access required.",
                    vec![],
                    vec![
                        ("200", "`{proposals: [...]}`"),
                        ("401", "Authentication required"),
                        ("403", "Write access to the dataset required"),
                        ("404", "No such dataset"),
                    ],
                    true,
                ),
            )],
        );
        mount(
            paths,
            "/api/datasets/:dataset_id/repair/proposals/:proposal_id",
            vec![(
                M::Get,
                o(
                    "Validation",
                    "Get a repair proposal",
                    "One kept proposal: report, patch, a page of its actions and `stale`. `Accept: application/rdf-patch` returns the patch text. Write access required.",
                    vec![
                        qp("offset", false, "First action of the page (default 0)."),
                        qp("limit", false, "Actions per page (default and cap 10 000)."),
                    ],
                    vec![
                        ("200", "The proposal"),
                        ("401", "Authentication required"),
                        ("403", "Write access to the dataset required"),
                        ("404", "No such dataset or proposal"),
                    ],
                    true,
                ),
            )],
        );
        mount(
            paths,
            "/api/datasets/:dataset_id/repair/proposals/:proposal_id/reject",
            vec![(
                M::Post,
                o(
                    "Validation",
                    "Reject a repair proposal",
                    "Mark a kept proposal rejected. An applied proposal cannot be rejected (409). Write access required.",
                    vec![],
                    vec![
                        ("200", "`{proposal_id, status}`"),
                        ("401", "Authentication required"),
                        ("403", "Write access to the dataset required"),
                        ("404", "No such dataset or proposal"),
                        ("409", "The proposal was applied"),
                    ],
                    true,
                ),
            )],
        );
        mount(
            paths,
            "/api/datasets/:dataset_id/repair/proposals/:proposal_id/apply",
            vec![(
                M::Post,
                o(
                    "Validation",
                    "Apply a repair proposal",
                    "Apply a kept proposal under the dataset's patch lock. Its own base marker is the precondition (the change-log sequence when it carries one, else its base commit): a dataset that moved since answers 409 and the proposal becomes `superseded`. The write gates of every graph it touches run over the patched graphs, as for a Graph Store write (422 with the report; the proposal stays `proposed`). The patch is one ground update, recorded as a commit whose `metadata.repair` names the proposal; the proposal becomes `applied`. The optional `if-base-commit` / `if-base-sequence` / `if-base-epoch` add preconditions. Write access required.",
                    vec![
                        qp("if-base-commit", false, "Also require this commit IRI (or id) to be the newest touching the proposal's graphs."),
                        qp("if-base-sequence", false, "Also require no change-log row after this sequence to touch them (change capture on)."),
                        qp("if-base-epoch", false, "The change log's epoch the sequence belongs to."),
                    ],
                    vec![
                        ("200", "`{applied, proposal_id, status, commit, added, removed, graphs}`"),
                        ("400", "if-base-sequence without change capture"),
                        ("401", "Authentication required"),
                        ("403", "Write access to the dataset required"),
                        ("404", "No such dataset or proposal"),
                        ("409", "The dataset changed since the proposal was computed, or the proposal is not `proposed`"),
                        ("422", "A write gate refused the patched graphs"),
                    ],
                    true,
                ),
            )],
        );
    }
    mount(
        paths,
        "/api/datasets/:dataset_id/validation-reports",
        vec![(
            M::Get,
            o(
                "Validation",
                "List validation reports",
                "The dataset's report history, newest first, without the report bodies: one record per run of the dataset's `shacl_on_write` gate (`source` `on-write`; `data_ref` is the graph written, `shapes_ref` the gate's shapes graph) and one per validate-and-commit (`source` `platform`; `data_ref` is `inline`, `version` the version the commit cut). A record names the graphs it is about, so a caller is listed the records they may read, by the rule of a stored validation run, asked at every read. Administrators get every record. Nobody else gets a record whose shapes graph some dataset holds as private and they may not read. A caller without write access to the dataset also needs to be able to read every graph the record validated, by the rule `/sparql` applies (for a commit: every graph its version was cut from; a commit whose version is gone goes to writers only). The other records are left out: a caller who cannot write the dataset, an anonymous caller of a public dataset included, is listed no record about one of its private graphs. A record's `created_by` (the account that ran a validate-and-commit) is null unless the caller is in OTS_ACTOR_VISIBILITY's audience (default `writers`: accounts that may write the dataset).",
                vec![],
                vec![
                    ("200", "Array of the report records the caller may read"),
                    ("404", "No such dataset, or one the caller may not read"),
                ],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/validation-reports/:rid",
        vec![(
            M::Get,
            o(
                "Validation",
                "Get validation report",
                "One record of the dataset's report history with its body (`report_ttl`, Turtle): the gate's verdict and number of results for an `on-write` record, the validator's report for a `platform` record. A record the caller may not read (the rule is the listing's: a record about a private graph for a caller who may not read that graph) answers 404, as one that does not exist. `created_by` is null unless the caller is in OTS_ACTOR_VISIBILITY's audience, as in the listing.",
                vec![],
                vec![
                    ("200", "The report record"),
                    (
                        "404",
                        "No such dataset or report, or one the caller may not read",
                    ),
                ],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/validation/history",
        vec![(
            M::Get,
            o(
                "Validation",
                "Validation history",
                "Chronological summary of validation runs. A run in which no shapes graph \
                 selected a node carries `nothing_checked: true` next to its `conforms: true`: \
                 nothing was validated, which is not a pass.",
                vec![],
                vec![("200", "Array of run summaries")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/validation/latest",
        vec![(
            M::Get,
            o(
                "Validation",
                "Latest validation",
                "The most recent validation run for the dataset. Its full report goes to the \
                 dataset's writers and to callers who may read every graph the run validated; \
                 others get the summary with `report: null` and `report_withheld: true`.",
                vec![],
                vec![("200", "Latest run"), ("404", "No runs yet")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/validation/runs/:run_id",
        vec![(
            M::Get,
            o(
                "Validation",
                "Get validation run",
                "Details of one validation run. Its full report goes to the dataset's writers \
                 and to callers who may read every graph the run validated; others get the \
                 summary with `report: null` and `report_withheld: true`.",
                vec![],
                vec![("200", "Run details"), ("404", "Not found")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/shacl/profiles",
        vec![(
            M::Get,
            o(
                "Validation",
                "List requirement profiles",
                "The requirement profiles of a dataset (`dataset=`) or of a model version \
                 (`model=`, with `version=`; the latest published one when left out). A \
                 requirement profile is a shapes graph that restates node shapes of a base \
                 shapes graph by the same IRI and gives them property shapes with a path and a \
                 cardinality: `sh:minCount` 1 or more is required, `sh:minCount 0` is relevant \
                 and not required. It is recognised by its content (`owl:imports` of a shapes \
                 graph, `prof:isProfileOf`, or shapes it restates), never by its name. For a \
                 dataset the profiles are looked for among its shapes graphs (`source: \
                 \"dataset\"`) and the graphs of the model version it conforms to (`source: \
                 \"model\"`). Each profile comes with its title, description and version, the \
                 graphs of its base (`profile_of`) and what it asks for, read against the base: \
                 per class the paths, each with `min`, `max`, `required`, whether the base \
                 shape lists it (`in_base`) and the base's own `min`, `max`, `datatype` and \
                 `node_kind`. The class is the one the shape's target names (`sh:targetClass`, \
                 an implicit class shape, or a SPARQL target of the form `?this <predicate> \
                 <Class>`, then with `class_predicate`); for any other target `class` is null \
                 and the shape IRI is given: a class is never guessed. `path` is the predicate \
                 IRI, or the path in SPARQL syntax when it is not a single predicate. \
                 `findings` lists what does not line up with the base, by `code`: \
                 `shape_not_in_base`, `path_not_in_base`, `min_count_below_base`, \
                 `max_count_above_base`, `no_resolvable_target`. A graph the caller may not \
                 read is not listed; a profile whose base they may not read is listed with \
                 `withheld: true` and empty `profile_of`, `classes` and `findings`. With \
                 `align=skos`, the terms a model graph in scope links to a profile's class or \
                 path with `skos:exactMatch`, `skos:closeMatch`, `owl:sameAs`, \
                 `owl:equivalentProperty` or `owl:equivalentClass` are given under `aligned`, \
                 each with the link (`via`); `skos:relatedMatch`, `skos:broadMatch` and \
                 `skos:narrowMatch` are never followed. Alignment is for display and for the \
                 completeness count; validation does not use it.",
                vec![
                    qp("dataset", false, "Dataset id (this or `model`)"),
                    qp("model", false, "Model id (this or `dataset`)"),
                    qp(
                        "version",
                        false,
                        "Model version (default: latest published)",
                    ),
                    qp("align", false, "`skos`: give aligned terms"),
                    qp(
                        "unasked",
                        false,
                        "`true`: per class, also the paths the base shape lists that the \
                         profile does not ask for (`unasked`)",
                    ),
                    qp(
                        "lang",
                        false,
                        "Language of labels and titles (default `en`)",
                    ),
                ],
                vec![
                    (
                        "200",
                        "`{dataset | model, version, profiles: [{graph_iri, title, description, \
                         version, source, profile_of, withheld, classes: [{class, shape, label, \
                         properties: [{path, label, min, max, required, in_base, base: {min, \
                         max, datatype, node_kind}}], unasked?: [{path, label, base}]}], \
                         findings: [{code, shape, path, message}]}]}`",
                    ),
                    (
                        "400",
                        "Neither or both of `dataset` and `model`, or an unknown `align` or \
                         `unasked`",
                    ),
                    (
                        "403",
                        "The version's content is withheld (no altered copies)",
                    ),
                    ("404", "Dataset, model or version not found or not visible"),
                ],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/shacl/detect-shapes",
        vec![(
            M::Get,
            o(
                "Validation",
                "Detect shapes",
                "Infer candidate SHACL shapes from instance data.",
                vec![qp("graph", false, "Graph IRI to analyse")],
                vec![("200", "Candidate shapes")],
                false,
            ),
        )],
    );
    mount(paths, "/api/shacl/dataset-shape-graphs", vec![
        (M::Get, o("Validation", "List datasets' shape graphs", "The shapes graphs of the datasets accessible to the user: the configured one, SHACL Studio bindings and shapes-role graphs (Validation-page selector). A graph some dataset holds as private is listed only to who may read it by the `/sparql` rule.",
            vec![], vec![("200", "`{shape_graphs: [{dataset_id, dataset_name, shapes_graph_iri, source}]}`")], false)),
    ]);

    // ── SHACL Studio: shape graphs, the validation layer, pipelines ──────────
    // Every route here requires a token; visibility follows the shape graph's
    // owner and visibility, and writing needs manage access to it. Who made
    // an entry, a revision or a commit is named to OTS_ACTOR_VISIBILITY's
    // audience, where a writer is an account that manages the entry.
    mount(paths, "/api/shacl/shape-graphs", vec![
        (M::Get, o("Validation", "List shape graphs", "The reusable shape graphs the caller may read: their own, their organisations' and the public ones. An entry's `created_by` is null unless the caller is in OTS_ACTOR_VISIBILITY's audience for that entry (default `writers`: accounts that manage it — its owner, a member of the owning organisation, an administrator); `owner_type` and `owner_id` are always given. The same holds wherever the record is served: `/api/shacl/shape-graphs/{id}`, the shape graphs of `/api/shacl/bindings` and `/api/datasets/{id}/effective-shapes`.",
            vec![], vec![("200", "Array of shape graphs")], true)),
        (M::Post, o("Validation", "Create a shape graph", "Body: `{name, description?, visibility?, tags?, owner_type?, owner_id?, turtle?, source?}`. Without `turtle` the graph starts from an empty template. `owner_type` is `user` (default) or `organisation`.",
            vec![], vec![("201", "The shape graph"), ("400", "Invalid Turtle"), ("403", "Not a member of the owning organisation")], true)),
    ]);
    mount(paths, "/api/shacl/shape-graphs/:id", vec![
        (M::Get, o("Validation", "Get a shape graph", "The record: name, description, visibility, tags, status, owner, backing graph IRI and facets. `created_by` is null unless the caller is in OTS_ACTOR_VISIBILITY's audience (default `writers`: accounts that manage the entry).",
            vec![], vec![("200", "The shape graph"), ("403", "Not readable"), ("404", "Not found")], true)),
        (M::Put, o("Validation", "Update a shape graph's metadata", "Body: `{name, description?, visibility?, tags?}`. The content is written through `/turtle`. Changing the visibility of an entry whose graph the Studio did not mint needs the right to change that graph (see `/turtle`).",
            vec![], vec![("200", "The updated shape graph"), ("403", "Not manageable, or a visibility change of a graph the caller may not change"), ("404", "Not found")], true)),
        (M::Delete, o("Validation", "Delete a shape graph", "Removes the record, and clears its backing graph when the Studio minted it (`urn:shapes:`); an adopted graph keeps its content.",
            vec![], vec![("204", "Deleted"), ("403", "Not manageable"), ("404", "Not found")], true)),
    ]);
    mount(paths, "/api/shacl/shape-graphs/:id/turtle", vec![
        (M::Get, o("Validation", "Read a shape graph's content", "The shapes as Turtle, with an `@prefix` header built from the prefix registry for the namespaces the graph actually uses. `?format=shaclc` (or `Accept: text/shaclc`) serialises to the W3C SHACL Compact Syntax instead: lossless, or a 422 listing what the syntax cannot carry.",
            vec![qp("format", false, "`shaclc` for SHACL Compact Syntax; otherwise Turtle"), qp("lossy", false, "With SHACL-C: `true` returns the partial document (200, `X-SHACLC-Losses` count, losses named in a leading comment) instead of a 422.")],
            vec![("200", "Turtle (`text/turtle`) or SHACL-C (`text/shaclc`)"), ("403", "Not readable"), ("404", "Not found"), ("422", "SHACL-C cannot express the whole graph (`losses` listed)")], true)),
        (M::Put, o("Validation", "Replace a shape graph's content", "Body is the whole document: Turtle, or the W3C SHACL Compact Syntax with `Content-Type: text/shaclc` (parsed strictly before anything is stored; `?dialect=legacy` for the deprecated 0.7 dialect). Writes a new revision and a Shapes commit. Managing the entry is not enough for a graph the Studio did not mint: the caller must be able to change that graph — an admin, write access to a dataset holding it (its namespace or registered to it), write access to the registry entry holding it, or a graph-ACL write grant. Restore and import-shapes follow the same rule.",
            vec![qp("message", false, "Revision note shown in the history (default `Edited`); trimmed, control characters removed, at most 200 characters"), qp("dialect", false, "SHACL-C grammar: `w3c` (default) or `legacy` (deprecated 0.7 dialect)")],
            vec![("200", "`{version}` — the new revision number"), ("400", "Invalid UTF-8, Turtle or SHACL-C"), ("403", "Not manageable, or the caller may not change the graph"), ("404", "Not found")], true)),
    ]);
    mount(paths, "/api/shacl/shape-graphs/:id/revisions", vec![
        (M::Get, o("Validation", "List revisions", "Every stored revision of the shape graph, newest first: version, note, author, timestamp. The author (`created_by`) is null unless the caller is in OTS_ACTOR_VISIBILITY's audience (default `writers`: accounts that manage the entry).",
            vec![], vec![("200", "Array of revisions"), ("404", "Not found")], true)),
    ]);
    mount(
        paths,
        "/api/shacl/shape-graphs/:id/revisions/:rev",
        vec![(
            M::Get,
            o(
                "Validation",
                "Get a revision",
                "One revision with its Turtle snapshot. `created_by` is null unless the caller is in OTS_ACTOR_VISIBILITY's audience, as in the listing.",
                vec![],
                vec![
                    ("200", "The revision"),
                    ("404", "Shape graph or revision not found"),
                ],
                true,
            ),
        )],
    );
    mount(paths, "/api/shacl/shape-graphs/:id/restore/:rev", vec![
        (M::Post, o("Validation", "Restore a revision", "Writes the revision's snapshot back as a new revision (the history is never rewritten).",
            vec![], vec![("200", "`{version}`"), ("403", "Not manageable, or the caller may not change the graph"), ("404", "Shape graph or revision not found")], true)),
    ]);
    mount(paths, "/api/shacl/shape-graphs/:id/clone", vec![
        (M::Post, o("Validation", "Clone a shape graph", "Copies the content into a new private shape graph owned by the caller. Body: `{name?}` (default: the source name with \" (copy)\").",
            vec![], vec![("201", "The new shape graph"), ("404", "Not found")], true)),
    ]);
    mount(paths, "/api/shacl/shape-graphs/:id/import-shapes", vec![
        (M::Post, o("Validation", "Import shapes from other graphs", "Copies picked shapes — each with its full blank-node closure — into this shape graph. Body: `{shapes: [{source_graph, shape}], note?}`. Records a revision and a Shapes commit.",
            vec![], vec![("200", "`{imported, version}`"), ("400", "No shapes given"), ("403", "Not manageable, a source the caller may not read, or a graph they may not change"), ("404", "Not found")], true)),
    ]);
    mount(paths, "/api/shacl/shape-graphs/:id/validate", vec![
        (M::Post, o("Validation", "Meta-validate a shape graph", "Validates the shape graph *as data* against the built-in SHACL-SHACL shapes. Nothing is persisted.",
            vec![], vec![("200", "A validation report"), ("404", "Not found")], true)),
    ]);
    mount(paths, "/api/shacl/shape-graphs/:id/commits", vec![
        (M::Get, o("Validation", "Commit history", "The shape graph's slice of the shared commit trail, newest first. `actor_iri`, `actor_username` and `actor_display_name` are present only for OTS_ACTOR_VISIBILITY's audience (default `writers`: accounts that manage the entry); messages, times and revisions are every reader's. Takes the commit-log paging parameters.",
            vec![], vec![("200", "Array of commits"), ("404", "Not found")], true)),
    ]);
    for (path, verb, to) in [
        ("/api/shacl/shape-graphs/:id/stage", "Stage", "staged"),
        (
            "/api/shacl/shape-graphs/:id/publish",
            "Publish",
            "published",
        ),
        (
            "/api/shacl/shape-graphs/:id/deprecate",
            "Deprecate",
            "deprecated",
        ),
    ] {
        mount(paths, path, vec![
            (M::Post, o("Validation", &format!("{verb} a shape graph"), &format!("Moves the shape graph to the `{to}` status along `draft → staged → published → deprecated`."),
                vec![], vec![("200", "`{status}`"), ("400", "Not a permitted transition"), ("403", "Not manageable"), ("404", "Not found")], true)),
        ]);
    }
    mount(paths, "/api/shacl/shapes", vec![
        (M::Get, o("Validation", "Shapes catalog", "Graph-first discovery of every SHACL shape in the store, including shapes embedded in data graphs. Without `graph` a summary of the graphs holding shapes, with node/property counts and registration; with `?graph=<iri>` that graph's shapes. Lists only graphs the caller may read: a Library entry by the Library's rule, any other graph by the `/sparql` rule (admins read all); `?graph=` on any other graph answers 403.",
            vec![qp("graph", false, "Graph IRI whose shapes to list")],
            vec![("200", "`{graphs}` or `{graph, shapes}`")], true)),
    ]);
    mount(paths, "/api/shacl/register-shape-graph", vec![
        (M::Post, o("Validation", "Register an existing graph as a shape graph", "Adopts a named graph that already holds SHACL as a shape graph *in place* — no copy; the record points at the graph, and its owner edits it there. So the caller must be able to change the graph: an admin, a graph-ACL write grant, write access to a dataset holding it, or write access to the registry entry holding it. `urn:shapes:` graphs are registered only by admins. Every Studio write checks that right again. Idempotent: the existing record is returned to a caller who may see it. Body: `{graph_iri, name, description?, visibility?, tags?, owner_type?, owner_id?}`.",
            vec![], vec![("200", "The existing record"), ("201", "The new shape graph"), ("400", "Not a valid graph IRI, or no shapes in it"), ("403", "The graph is not writable by the caller, or its existing record is not visible to them")], true)),
    ]);
    mount(paths, "/api/shacl/bindings", vec![
        (M::Get, o("Validation", "List bindings", "The validation layer. `?target_kind=&target_id=` lists the shape graphs bound to a target (`dataset` | `graph` | `shapegraph`); `?shape_graph_id=` lists the targets a shape graph validates.",
            vec![qp("target_kind", false, "`dataset`, `graph` or `shapegraph`"), qp("target_id", false, "Dataset id, graph IRI or shape graph id"), qp("shape_graph_id", false, "Reverse lookup: the targets of this shape graph")],
            vec![("200", "Bindings")], true)),
        (M::Post, o("Validation", "Bind a shape graph to a target", "Body: `{target: {kind, id}, shape_graph_id}`. Idempotent. The shape graph then gates writes to the target. Needs write access to the target and manage access to the shape graph.",
            vec![], vec![("201", "`{target, shape_graph_id, shape_graph_graph}`"), ("403", "Not allowed")], true)),
        (M::Delete, o("Validation", "Remove a binding", "Same body and access rules as creating one.",
            vec![], vec![("204", "Removed"), ("403", "Not allowed")], true)),
    ]);
    mount(paths, "/api/datasets/:id/effective-shapes", vec![
        (M::Get, o("Validation", "A dataset's effective shapes", "The shape graphs that apply to the dataset: its own bindings and the bindings of every graph it contains. This set gates writes, runs in pipelines and drives the form manifest. An entry of a private dataset graph is listed only to those who may read that graph.",
            vec![], vec![("200", "Array of shape graphs"), ("403", "Not readable"), ("404", "Dataset not found")], true)),
    ]);
    mount(paths, "/api/shacl/pipelines", vec![
        (M::Get, o("Validation", "List pipelines", "The saved validation pipelines the caller may read.",
            vec![], vec![("200", "Array of pipelines")], true)),
        (M::Post, o("Validation", "Create a pipeline", "Body: `{name, description?, visibility?, owner_type?, owner_id?, targets: [{kind, id}], shape_graph_ids, severity_threshold?, run_inference?, max_results?, gate_writes?, triggers…}`. A target is a dataset, a graph or a shape graph. Every dataset, data graph and shape graph in the scope must be readable by the caller. With `gate_writes`, every dataset and graph the gate covers must also be writable by the caller: the gate refuses writes for everyone who writes them.",
            vec![], vec![("201", "The pipeline"), ("400", "Invalid body"), ("403", "Scope not readable, a write target not writable, or a gated dataset or graph not writable"), ("404", "A gated dataset does not exist")], true)),
    ]);
    mount(
        paths,
        "/api/shacl/pipelines/:id",
        vec![
            (
                M::Get,
                o(
                    "Validation",
                    "Get a pipeline",
                    "",
                    vec![],
                    vec![("200", "The pipeline"), ("404", "Not found")],
                    true,
                ),
            ),
            (
                M::Put,
                o(
                    "Validation",
                    "Update a pipeline",
                    "Same body as creation. Every dataset, data graph and shape graph in the scope must be readable by the caller, and with `gate_writes` every dataset and graph the gate covers writable.",
                    vec![],
                    vec![
                        ("200", "The pipeline"),
                        ("403", "Not manageable, scope not readable, or a gated dataset or graph not writable"),
                        ("404", "Not found, or a gated dataset does not exist"),
                    ],
                    true,
                ),
            ),
            (
                M::Delete,
                o(
                    "Validation",
                    "Delete a pipeline",
                    "",
                    vec![],
                    vec![
                        ("204", "Deleted"),
                        ("403", "Not manageable"),
                        ("404", "Not found"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/shacl/pipelines/:id/run",
        vec![(
            M::Post,
            o(
                "Validation",
                "Run a pipeline",
                "Validates every target against the composed shape graphs and stores the run (`?test=true`: validates without storing it). The report carries the data it validated, so the caller must be able to read the pipeline's whole scope. A run in which no shape of the shape graphs selected a node (a requirement profile composed without its base, shapes whose target classes the data does not use) carries `nothing_checked: true` next to its `conforms: true`, and `report.units` says so per shape graph: nothing was validated, which is not a pass. The key is absent from a run that checked something.",
                vec![],
                vec![
                    ("200", "The run, with its report"),
                    ("403", "Scope not readable"),
                    ("404", "Not found"),
                    ("503", "Server overloaded"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/shacl/pipelines/:id/runs",
        vec![(
            M::Get,
            o(
                "Validation",
                "List a pipeline's runs",
                "Run summaries (counts, no report), newest first. A run that checked nothing (no shape selected a node) carries `nothing_checked: true` next to its `conforms: true`; the key is absent otherwise, and on runs stored before runs recorded it.",
                vec![],
                vec![("200", "Array of runs"), ("404", "Not found")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/shacl/pipelines/:id/runs/:run_id",
        vec![(
            M::Get,
            o(
                "Validation",
                "Get a run",
                "One run with its full validation report, for a caller who may read the pipeline's scope. `nothing_checked: true` when no unit of the report checked a node, also for a run stored before the run row recorded it.",
                vec![],
                vec![
                    ("200", "The run"),
                    ("403", "Scope not readable"),
                    ("404", "Pipeline or run not found"),
                ],
                true,
            ),
        )],
    );
    mount(paths, "/api/shacl/pipelines/latest", vec![
        (M::Post, o("Validation", "Latest run per pipeline", "Body: `{pipeline_ids}`. The newest run summary of each pipeline the caller may read, for dashboards. A run that checked nothing carries `nothing_checked: true` next to its `conforms: true`.",
            vec![], vec![("200", "Array of runs")], true)),
    ]);
    mount(paths, "/api/shacl/model-context", vec![
        (M::Get, o("Validation", "Model context for shape authoring", "Classes, properties and datatypes found in a scope, for the shape builder's suggestions. Scope is `?dataset=<id>` or `?graphs=<iri,iri>`.",
            vec![qp("dataset", false, "Dataset id"), qp("graphs", false, "Comma-separated graph IRIs")],
            vec![("200", "The model context"), ("403", "Scope not readable")], true)),
    ]);
    mount(paths, "/api/shacl/derive", vec![
        (M::Post, o("Validation", "Derive shapes from data", "Body: `{dataset_id?, graphs?, target_classes?}`. Infers candidate node and property shapes from instance data in the scope.",
            vec![], vec![("200", "`{turtle, stats}` — the candidate shapes and what they were derived from"), ("403", "Scope not readable")], true)),
    ]);
    mount(
        paths,
        "/api/shacl/validation/latest",
        vec![(
            M::Post,
            o(
                "Validation",
                "Validate against latest shapes",
                "Validate supplied or referenced data against the latest shapes.",
                vec![],
                vec![("200", "Validation report")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/shex/validate",
        vec![(
            M::Post,
            o(
                "Validation",
                "Validate dataset (ShEx)",
                "Validate the dataset's graphs the caller may read against a ShEx 2.1 schema. Body: `schema` (ShExC or ShExJ text, or a ShExJ object), optional `schema_format` (`shexc`|`shexj`), `base`, and `shape_map` (ShapeMap language string, `[{node, shape}]`, or `{shape: [nodes]}`; absent: every shape on the nodes using its predicates). `IMPORT` reads ShExR from readable named graphs, never the network.",
                vec![],
                vec![
                    ("200", "ShEx validation result"),
                    ("400", "Invalid schema, import or shape map"),
                    ("401", "Authentication required"),
                    ("422", "Validation stopped: references nest deeper than the engine allows"),
                ],
                true,
            ),
        )],
    );
    mount(paths, "/api/shex/validate", vec![
        (M::Post, o("Validation", "Validate (ShEx, inline)", "Validate the graphs the caller may read (as `/sparql` would) against a ShEx 2.1 schema. Body: `schema` (ShExC or ShExJ text, or a ShExJ object), optional `schema_format` (`shexc`|`shexj`), `base`, and `shape_map` (ShapeMap language string, `[{node, shape}]`, or `{shape: [nodes]}`; absent: every shape on the nodes using its predicates). `IMPORT` reads ShExR from readable named graphs, never the network.",
            vec![], vec![("200", "ShEx validation result"), ("400", "Invalid schema, import or shape map"), ("422", "Validation stopped: references nest deeper than the engine allows")], false)),
    ]);

    // Constraint-specification import/export (buildingSMART IDS today).
    mount(paths, "/api/shacl/importers", vec![
        (M::Get, o("Validation", "List specification importers", "Specification formats that can be turned into SHACL shapes. Each entry is `{id, label, media_types}`.",
            vec![], vec![("200", "Array of importers")], true)),
    ]);
    mount(
        paths,
        "/api/shacl/import/:format",
        vec![(
            M::Post,
            o(
                "Validation",
                "Import a constraint specification",
                "Body is the specification document (for `ids`: an IDS 1.0 XML file). Returns `{format, title, description, turtle, specifications, warnings, shape_graph}`; `warnings` lists everything the importer could not carry. With `?create=true` the result is also stored as a SHACL Studio shape graph and the response is a 201.",
                vec![
                    qp("create", false, "`true` also creates a SHACL Studio shape graph from the result (default: false)."),
                    qp("name", false, "Name for the created shape graph (default: the specification title)."),
                    qp("visibility", false, "Visibility of the created shape graph: `public` or `private`."),
                ],
                vec![
                    ("200", "Imported shapes (Turtle + per-specification summary)"),
                    ("201", "Imported and stored as a shape graph"),
                    ("400", "Empty body"),
                    ("401", "Authentication required"),
                    ("404", "Unknown format (the known ids are named)"),
                    ("422", "The document could not be imported. An IDS that is not well-formed XML, fails the IDS 1.0 XSD or fails the IDS audit rules answers `{error, stage, problems}`: `stage` is `xml`, `schema` or `audit`, `problems` lists every problem found"),
                ],
                true,
            ),
        )],
    );
    mount(paths, "/api/shacl/exporters", vec![
        (M::Get, o("Validation", "List specification exporters", "Specification formats SHACL shapes can be exported to. Each entry is `{id, label, media_type, file_extension}`.",
            vec![], vec![("200", "Array of exporters")], true)),
    ]);
    mount(
        paths,
        "/api/shacl/export/:format",
        vec![(
            M::Post,
            o(
                "Validation",
                "Export shapes to a constraint specification",
                "Body is a shapes graph in Turtle. The default response is a JSON report `{format, document, specification_count, verbatim_specifications, losses}` — `verbatim_specifications` counts the specifications written back unchanged from the IDS an import recorded (a lossless re-export while the shapes are unedited) — `losses` names every constraint the target format cannot express, which for IDS is most of SHACL beyond a facet, a required/prohibited cardinality and one value restriction. `?raw=true` returns the bare document with the format's media type. A shapes graph from which nothing can be expressed is a 422, not an empty document.",
                vec![
                    qp("raw", false, "`true` returns the document itself instead of the report (default: false)."),
                    qp("title", false, "Title written into the document (default: `Exported shapes`)."),
                ],
                vec![
                    ("200", "Export report, or the bare document with `?raw=true`"),
                    ("400", "Empty body, or the Turtle does not parse"),
                    ("401", "Authentication required"),
                    ("404", "Unknown format (the known ids are named)"),
                    ("422", "The shapes could not be loaded, or nothing in them is expressible in the target format"),
                ],
                true,
            ),
        )],
    );

    // ═══════════════════════════════════════════════════════════════════════
    // Linked Data Event Streams
    // ═══════════════════════════════════════════════════════════════════════
    mount(
        paths,
        "/api/datasets/:dataset_id/ldes",
        vec![
            (
                M::Get,
                o(
                    "Datasets",
                    "Event stream",
                    "The dataset's `ldes:EventStream` (Turtle, JSON-LD or N-Triples by `Accept`): its declared paths, the delete path and object (`rdf:type` / `as:Delete`), `ldes:pollingInterval`, the `tree:shape` every member conforms to, `tree:view` to the root node (`nodes/0`), and — when declared — the retention policy on that root node as an IRI described in the same document. Every stream document carries an `ETag` and answers a matching `If-None-Match` with 304.",
                    vec![],
                    vec![("200", "Stream description"), ("304", "Not modified (`If-None-Match`)"), ("404", "No stream, or dataset not visible"), ("429", "The stream is busy; retry after `Retry-After` seconds")],
                    false,
                ),
            ),
            (
                M::Put,
                ob(
                    "Datasets",
                    "Enable a stream and declare its retention",
                    "Enable (or disable) the dataset's event stream. Enabling a stream with no members yet publishes every entity of the non-private graphs. `retention` declares and enforces an LDES 1.0 §4.4 policy: absent leaves it unchanged, `{}` clears it. Full pages are frozen before any member is removed, so a fragment served as immutable only ever shrinks; a fragment emptied by the policy answers 410. A policy is applied when set and after later writes.",
                    vec![],
                    json_body(
                        ObjectBuilder::new()
                            .property("enabled", ObjectBuilder::new().schema_type(Type::Boolean))
                            .property("page_size", ObjectBuilder::new().schema_type(Type::Integer).description(Some("Members per fragment, 1–10000 (default 100). Already-full pages keep their old size.")))
                            .property("polling_interval", ObjectBuilder::new().schema_type(Type::Integer).description(Some("`ldes:pollingInterval` in seconds (at least 1). Absent: unchanged (60 until set).")))
                            .property(
                                "retention",
                                ObjectBuilder::new()
                                    .property("full_log_duration", ObjectBuilder::new().schema_type(Type::String).description(Some("`ldes:fullLogDuration`, an xsd:duration: every member from now back this far is kept.")))
                                    .property("version_amount", ObjectBuilder::new().schema_type(Type::Integer).description(Some("`ldes:versionAmount` (> 0): the newest N versions of each entity are kept.")))
                                    .property("version_duration", ObjectBuilder::new().schema_type(Type::String).description(Some("`ldes:versionDuration`: those versions are kept only this long (needs version_amount).")))
                                    .property("version_delete_duration", ObjectBuilder::new().schema_type(Type::String).description(Some("`ldes:versionDeleteDuration`: tombstones are kept this long.")))
                                    .property("starting_from", ObjectBuilder::new().schema_type(Type::String).description(Some("`ldes:startingFrom`, an xsd:dateTime with a timezone: nothing older is kept.")))
                                    .description(Some("The retention policy; `{}` clears it. Durations are the `PnYnMnDTnHnMnS` subset of xsd:duration (a year counts as 365 days, a month as 30).")),
                            )
                            .required("enabled"),
                        json!({ "enabled": true, "page_size": 100, "retention": { "full_log_duration": "P30D", "version_amount": 2, "version_delete_duration": "P7D" } }),
                    ),
                    vec![
                        ("200", "`{dataset_id, enabled, page_size, stream, members_seeded, members_pruned, members, retention, polling_interval}`"),
                        ("400", "Malformed retention policy, or a polling interval of 0"),
                        ("401", "Authentication required"),
                        ("403", "Write access required"),
                        ("404", "Dataset not found"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/ldes/config",
        vec![(
            M::Get,
            o(
                "Datasets",
                "Event stream settings",
                "The stream's settings as JSON, for a settings form: `{dataset_id, enabled, configured, page_size, polling_interval, retention, members, sealed_nodes, created_at, stream, can_write}`. `page_size` is the fragmentation (members per page; a full page is sealed and immutable); `retention` is the declared policy or null; `can_write` says whether the caller may change them with PUT on the stream. A dataset that never enabled a stream answers its defaults with `enabled: false`. Readable by everyone who can see the dataset.",
                vec![],
                vec![("200", "Stream settings"), ("404", "Dataset not found or not visible")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/ldes/nodes/:n",
        vec![(
            M::Get,
            o(
                "Datasets",
                "Event stream node",
                "Node 0 is the root (the `tree:view`): no members, a `tree:GreaterThanOrEqualToRelation` and a `tree:LessThanOrEqualToRelation` on `dct:created` to every sealed fragment that still has members, and a lower-bounded relation to the first unsealed fragment. Fragment `n` (from 1): the stream description, `<node> a tree:Node`, and its members as version objects. A sealed (full) fragment carries `ldes:immutable true` plus `Cache-Control: immutable` and links nowhere; an unsealed fragment links to the next with a lower bound.",
                vec![],
                vec![
                    ("200", "Node"),
                    ("304", "Not modified (`If-None-Match`)"),
                    ("404", "No such node, or no stream"),
                    ("410", "The node's members were all removed by the retention policy; the root no longer links it"),
                    ("429", "The stream is busy; retry after `Retry-After` seconds"),
                ],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/ldes/members/:member_id",
        vec![(
            M::Get,
            o(
                "Datasets",
                "Event stream member",
                "One member, dereferenced: `<stream> tree:member <member>` and the member's quads, exactly as a fragment carries them. Members never change, so the response is `Cache-Control: immutable`.",
                vec![],
                vec![
                    ("200", "Member"),
                    ("304", "Not modified (`If-None-Match`)"),
                    ("404", "Not a member of this stream (or removed by its retention policy), or no stream"),
                    ("429", "The stream is busy; retry after `Retry-After` seconds"),
                ],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/ldes/sync",
        vec![(
            M::Post,
            ob(
                "Datasets",
                "Sync a remote event stream",
                "Replicate a remote LDES (LDES 1.0 consumer, unordered mode) into `graph_iri` of `dataset_id`. `url` is the event stream, its root node, a redirect to either, or a page with exactly one `tree:view`; its origin, and every redirect hop, must be in `OTS_LDES_ALLOWLIST`. Members are extracted with their named graphs, versions ordered and deletes recognised by the stream's declared (SHACL) paths, and the newest version of each entity replaces what the previous one wrote. State per `(dataset, url)` makes later runs incremental: a bookmark on `xsd:dateTime` values with the members at its own timestamp, immutable pages (not fetched again), ETags of mutable pages (`If-None-Match`). 408/425/429/5xx are retried with back-off; `410 Gone` is an empty page. The report carries the publisher's declared retention policy and warns when the bookmark predates its window.",
                vec![],
                json_body(
                    ObjectBuilder::new()
                        .property("url", ObjectBuilder::new().schema_type(Type::String))
                        .property("dataset_id", ObjectBuilder::new().schema_type(Type::String))
                        .property("graph_iri", ObjectBuilder::new().schema_type(Type::String))
                        .required("url")
                        .required("dataset_id")
                        .required("graph_iri"),
                    json!({ "url": "https://other.example.org/api/datasets/roads/ldes", "dataset_id": "roads-mirror", "graph_iri": "https://example.org/roads-mirror/instances" }),
                ),
                vec![
                    ("200", "Sync report: stream, root_node, polling_interval, shapes, nodes_visited, nodes_gone, nodes_not_modified, nodes_skipped_immutable, nodes_pruned, retries, members_seen, members_skipped_older, versions_superseded, entities_updated, entities_deleted, last_timestamp, retention_policy, warnings"),
                    ("401", "Authentication required"),
                    ("403", "Write access required, or the origin is not allow-listed"),
                    ("404", "Dataset not found"),
                    ("502", "The remote stream could not be read, is not an LDES entry point (LDES 1.0 §3.1), or answered an error status that is not retried"),
                ],
                true,
            ),
        )],
    );

    mount(
        paths,
        "/api/admin/ldes/syncs",
        vec![
            (
                M::Get,
                o(
                    "Admin",
                    "LDES sync jobs",
                    "Every `(dataset, source)` sync `POST /api/ldes/sync` has run: `[{dataset_id, dataset_name, source_url, graph_iri, created_by, last_timestamp, members_applied, synced_at, last_run_at, last_status, last_error, last_report, schedule, interval_secs, next_run_at, consecutive_failures, paused_at}]`, most recently run first. `last_status` is `ok` or `error`; a failed run keeps the previous bookmark and report, so the next run resumes. `schedule` is `off`, `auto` or `interval` (`interval_secs`); `next_run_at` is when the scheduler runs the job next (null while it is off or paused); `consecutive_failures` doubles the wait before it; `paused_at` is set when the job's owner could no longer have it run, with the reason in `last_error`. Admin only.",
                    vec![],
                    vec![("200", "Sync jobs"), ("401", "Authentication required"), ("403", "Admin role required")],
                    true,
                ),
            ),
            (
                M::Delete,
                o(
                    "Admin",
                    "Forget an LDES sync job",
                    "Remove a sync job and its client state (bookmark, pages, applied versions). The mirrored graph is left as it is; the next sync from that source reads the whole stream again. Admin only.",
                    vec![
                        qp("dataset_id", true, "The dataset the job writes to"),
                        qp("url", true, "The job's source URL, as it was synced"),
                    ],
                    vec![("204", "Forgotten"), ("401", "Authentication required"), ("403", "Admin role required"), ("404", "No such sync job")],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/admin/ldes/syncs/schedule",
        vec![(
            M::Put,
            ob(
                "Admin",
                "Schedule an LDES sync job",
                "When a sync job runs on its own: `off` (only when someone runs it; every job's default), `auto` (every `ldes:pollingInterval` the stream declared at its last successful run, 60 s when it declares none) or `interval` with `interval_secs`. A job never runs more often than every 60 s. Runs start on the node that writes (not on a follower), at most `OTS_LDES_SYNC_CONCURRENCY` at once, as the job's owner (`created_by`), whose write access to the dataset and the target graph are checked at every run; a run the owner may no longer have pauses the job (`paused_at`, `last_error`). After a failure the wait doubles, up to 6 hours (or the interval when longer), until a run succeeds. Setting the schedule, to anything, resumes a paused job and forgets its failures. Answers the job as `GET /api/admin/ldes/syncs` lists it. Admin only.",
                vec![
                    qp("dataset_id", true, "The dataset the job writes to"),
                    qp("url", true, "The job's source URL, as it was synced"),
                ],
                json_body(
                    ObjectBuilder::new()
                        .property("schedule", ObjectBuilder::new().schema_type(Type::String).enum_values(Some(["off", "auto", "interval"])))
                        .property("interval_secs", ObjectBuilder::new().schema_type(Type::Integer).description(Some("Seconds between runs of an `interval` schedule, 60 to 31622400")))
                        .required("schedule"),
                    json!({ "schedule": "interval", "interval_secs": 900 }),
                ),
                vec![
                    ("200", "The job, with its schedule and `next_run_at`"),
                    ("400", "Not off, auto or interval, or an interval under 60 s"),
                    ("401", "Authentication required"),
                    ("403", "Admin role required"),
                    ("404", "No such sync job"),
                    ("409", "The job predates recorded target graphs and owners: run it once first"),
                ],
                true,
            ),
        )],
    );

    // ═══════════════════════════════════════════════════════════════════════
    // Property states (OPM)
    // ═══════════════════════════════════════════════════════════════════════
    let ps_errors_write = || {
        vec![
            ("400", "Not an IRI, an unknown reliability, a bad time or language tag, or a graph that is not one of the dataset's data graphs"),
            ("401", "Authentication required"),
            ("403", "Write access required"),
            ("404", "Dataset not found"),
        ]
    };
    let ps_lifecycle_body = |example: Value| {
        json_body(
            ObjectBuilder::new()
                .property(
                    "entity",
                    ObjectBuilder::new()
                        .schema_type(Type::String)
                        .description(Some("The item (feature of interest) IRI.")),
                )
                .property(
                    "property",
                    ObjectBuilder::new()
                        .schema_type(Type::String)
                        .description(Some("The property kind IRI.")),
                )
                .property(
                    "valid_from",
                    ObjectBuilder::new()
                        .schema_type(Type::String)
                        .description(Some("RFC 3339 or YYYY-MM-DD; default now.")),
                )
                .property("note", ObjectBuilder::new().schema_type(Type::String))
                .property(
                    "documentation",
                    ArrayBuilder::new()
                        .items(ObjectBuilder::new().schema_type(Type::String))
                        .description(Some("`opm:documentation` IRIs.")),
                )
                .property(
                    "graph",
                    ObjectBuilder::new()
                        .schema_type(Type::String)
                        .description(Some(
                            "The data graph of the plain value (default: where the value was).",
                        )),
                )
                .required("entity")
                .required("property"),
            example,
        )
    };
    let ps_select = || {
        vec![
            qp("entity", true, "Item (feature of interest) IRI"),
            qp("property", true, "Property kind IRI"),
        ]
    };
    mount(
        paths,
        "/api/datasets/:dataset_id/properties",
        vec![(
            M::Get,
            o(
                "Property States",
                "List properties and their states",
                "Every property of the dataset — of one item (`entity`), of one kind (`property`), or both — with its latest state (`history=latest`, default), every state (`history=full`, newest first) or the state valid at a time (`at`; with `entity` this is the item's snapshot). Reads the server's own states and canonical OPM (`<item> <kind> <property>` with `opm:hasPropertyState`) loaded into any graph of the dataset the caller may read; a state whose value lives in a graph withheld from the caller is left out. Each entry is `{entity, property, property_iri, states}`; a state is `{state, value, datatype, language, valid_from, recorded_at, attributed_to, reliability, note, current, deleted, documentation, canonical}`, plus `expression`, `derived_from`, `calculation` and `revision_of` when set. A deleted state has `value: null`.",
                vec![
                    qp("entity", false, "Only this item's properties"),
                    qp("property", false, "Only properties of this kind"),
                    qp("reliability", false, "assumed | confirmed | derived | required"),
                    qp("deleted", false, "false (default for latest and `at`) | true (only deleted) | any (default for `history=full`)"),
                    qp("derived", false, "true: only derived states (opm:Derived or with an expression) | false: none | any (default)"),
                    qp("history", false, "latest (default) | full"),
                    qp("at", false, "Snapshot time (RFC 3339 or YYYY-MM-DD)"),
                    qp("limit", false, "Properties per page, 1–10000 (default 1000)"),
                    qp("offset", false, "Properties to skip (default 0)"),
                ],
                vec![
                    ("200", "`{dataset_id, history, at, total, offset, limit, properties}`"),
                    ("400", "Bad filter value or time"),
                    ("404", "Dataset not found or not visible"),
                    ("422", "The read matched too many rows; narrow it with `entity` or `property`"),
                ],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/properties/state",
        vec![(
            M::Post,
            ob(
                "Property States",
                "Set a property state",
                "Record a new current `opm:PropertyState` of (`entity`, `property`) in the dataset's states graph (`urn:ots:property-states:<id>`, role `provenance`, registered on first use); the previous current state becomes `opm:OutdatedPropertyState` and the data graph's plain value is replaced. The value is typed from the string (boolean, integer, decimal, else string) unless `datatype` (an XSD type or `iri`) or `language` says otherwise. One commit.",
                vec![],
                json_body(
                    ObjectBuilder::new()
                        .property("entity", ObjectBuilder::new().schema_type(Type::String))
                        .property("property", ObjectBuilder::new().schema_type(Type::String))
                        .property("value", ObjectBuilder::new().schema_type(Type::String))
                        .property("datatype", ObjectBuilder::new().schema_type(Type::String).description(Some("`xsd:…`, a datatype IRI, or `iri`.")))
                        .property("language", ObjectBuilder::new().schema_type(Type::String))
                        .property("graph", ObjectBuilder::new().schema_type(Type::String).description(Some("Data graph for the plain value (default: where the current value is, else the instances graph).")))
                        .property("valid_from", ObjectBuilder::new().schema_type(Type::String))
                        .property("reliability", ObjectBuilder::new().schema_type(Type::String).description(Some("assumed | confirmed | derived | required")))
                        .property("note", ObjectBuilder::new().schema_type(Type::String))
                        .property("documentation", ArrayBuilder::new().items(ObjectBuilder::new().schema_type(Type::String)).description(Some("`opm:documentation` IRIs.")))
                        .required("entity")
                        .required("property")
                        .required("value"),
                    json!({ "entity": "https://example.org/bridge/b1", "property": "https://example.org/loadRating", "value": "45", "valid_from": "2026-01-01", "reliability": "confirmed", "documentation": ["https://example.org/docs/inspection-2026"] }),
                ),
                {
                    let mut r = vec![("201", "`{state, property_iri, value, valid_from, recorded_at, data_graph, states_graph, reliability, documentation}`")];
                    r.extend(ps_errors_write());
                    r
                },
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/properties/delete",
        vec![(
            M::Post,
            ob(
                "Property States",
                "Delete a property (opm:Deleted)",
                "OPM deletes a property without removing it: a new current state typed `opm:Deleted`, with no value, ends the chain and the plain triple leaves the data graph. History and as-of report it; restore undoes it.",
                vec![],
                ps_lifecycle_body(json!({ "entity": "https://example.org/bridge/b1", "property": "https://example.org/loadRating", "note": "superseded by the new design" })),
                {
                    let mut r = vec![("201", "`{state, property_iri, deleted: true, valid_from, recorded_at, data_graph}`"), ("409", "Already deleted")];
                    r.extend(ps_errors_write());
                    r.push(("404", "Dataset not found, or nothing to delete"));
                    r
                },
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/properties/restore",
        vec![(
            M::Post,
            ob(
                "Property States",
                "Restore a deleted property",
                "A new current state carrying the value, reliability and documentation of the last state before the deletion (`prov:wasRevisionOf` it), and the plain triple back in the data graph.",
                vec![],
                ps_lifecycle_body(json!({ "entity": "https://example.org/bridge/b1", "property": "https://example.org/loadRating" })),
                {
                    let mut r = vec![("201", "`{state, restored_from, value, datatype, language, valid_from, recorded_at, data_graph}`"), ("409", "Not deleted, or no earlier value")];
                    r.extend(ps_errors_write());
                    r.push(("404", "Dataset not found, or the property has no recorded state"));
                    r
                },
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/properties/history",
        vec![(
            M::Get,
            o(
                "Property States",
                "Property history",
                "Every state of (`entity`, `property`), newest first by validity then recording time, including deletions (`deleted: true`, `value: null`) and canonical OPM states found in the dataset's graphs.",
                ps_select(),
                vec![("200", "`{entity, property, property_iri, states}`"), ("404", "Dataset not found or not visible")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/properties/as-of",
        vec![(
            M::Get,
            o(
                "Property States",
                "Property state at a time",
                "The state of (`entity`, `property`) valid at `at`: the latest `ots:validFrom` (for canonical data without one, `prov:generatedAtTime`) not after it. A property deleted by then answers with its `opm:Deleted` state.",
                {
                    let mut v = ps_select();
                    v.push(qp("at", true, "RFC 3339 or YYYY-MM-DD"));
                    v
                },
                vec![("200", "`{entity, property, at, state}`"), ("400", "Missing or malformed `at`"), ("404", "No state valid at that time, or dataset not visible")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/properties/export",
        vec![(
            M::Get,
            o(
                "Property States",
                "Export as canonical OPM",
                "The dataset's property states as canonical OPM — `<item> <kind> <property>`, `<property> a opm:Property ; opm:hasPropertyState <state>`, each state with `schema:value`, `prov:generatedAtTime`, `prov:wasAttributedTo`, its OPM classes, `opm:documentation`, notes, derivations and `ots:validFrom` — in Turtle (default), N-Triples, JSON-LD or RDF/XML by `Accept`. The server's own `ots:propertyOf` bookkeeping is left out. States whose value lives in a graph withheld from the caller are omitted.",
                vec![],
                vec![("200", "OPM document"), ("404", "Dataset not found or not visible")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/properties/import",
        vec![(
            M::Post,
            o(
                "Property States",
                "Import canonical OPM",
                "Body: RDF (Turtle by default; N-Triples, TriG, N-Quads, RDF/XML or JSON-LD by `Content-Type`; named graphs are merged), at most 500 000 triples. Every `<item> <kind> <property>` whose property has `opm:hasPropertyState` (and the server's own `ots:propertyOf` form) is read. States keep their IRIs (a blank node gets one); a state already in the dataset is skipped; a state without `prov:generatedAtTime`, or without a value unless it is `opm:Deleted`, is rejected and listed. Per property the newest-recorded state becomes current and its value the plain triple in the data graph. One commit.",
                vec![qp("graph", false, "Data graph for the current values (default: the dataset's instances graph)")],
                {
                    let mut r = vec![
                        ("200", "`{properties, imported_states, skipped_duplicates, rejected_count, rejected, data_graph, states_graph}`"),
                        ("413", "More than 500 000 triples"),
                        ("415", "Not an RDF media type"),
                        ("422", "No OPM property states in the body"),
                    ];
                    r.extend(ps_errors_write());
                    r
                },
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/properties/validate",
        vec![(
            M::Get,
            o(
                "Property States",
                "Validate against the OPM profile",
                "Run the OPM profile shapes (`GET /api/properties/profile`) over the dataset's states graph, in a scratch store: one current state per property, current/outdated and assumed/confirmed disjoint, a `prov:generatedAtTime` on every state, a value on every state that is not deleted, the structure of derived states and calculations.",
                vec![],
                vec![("200", "`{dataset_id, states_graph, report}` — a SHACL validation report"), ("404", "Dataset not found or not visible")],
                false,
            ),
        )],
    );
    let calc_errors = |extra: Vec<(&'static str, &'static str)>| {
        let mut r = extra;
        r.extend([
            ("401", "Authentication required"),
            ("403", "Write access required"),
            ("404", "Dataset or calculation not found"),
        ]);
        r
    };
    mount(
        paths,
        "/api/datasets/:dataset_id/properties/calculations",
        vec![
            (
                M::Get,
                o(
                    "Property States",
                    "List calculations",
                    "The dataset's `opm:Calculation`s, each re-validated as it is loaded: `{calculation, id, label, inferred_property, argument_paths, arguments, expression, foi_restriction, path_restriction, graph, valid}`, plus `error` when a stored definition no longer passes the allow-list.",
                    vec![],
                    vec![("200", "`{dataset_id, calculations}`"), ("404", "Dataset not found or not visible")],
                    false,
                ),
            ),
            (
                M::Post,
                ob(
                    "Property States",
                    "Define a calculation",
                    "Store an `opm:Calculation` in the states graph. Each argument path is triple patterns and property paths from `?foi` binding one argument variable as the object of a last step with a plain predicate; the path restriction may use `?foi` and blank nodes only; the expression may use arithmetic, comparisons, `&&` `||` `!`, `IF`, `COALESCE`, `BOUND`, `IN`, `ABS`, `CEIL`, `FLOOR`, `ROUND`, `isNumeric`, `isLiteral`, `STR`, `DATATYPE` and XSD numeric/boolean/string casts over the arguments. `SERVICE`, `GRAPH`, `FILTER`, `EXISTS`, `OPTIONAL`, `UNION`, `VALUES`, `BIND`, subqueries, aggregates and other functions are refused. Prefixed names resolve with `prefixes`; the definition is stored with full IRIs. Nothing runs until POST or PUT on the calculation.",
                    vec![],
                    json_body(
                        ObjectBuilder::new()
                            .property("label", ObjectBuilder::new().schema_type(Type::String))
                            .property("inferred_property", ObjectBuilder::new().schema_type(Type::String).description(Some("`opm:inferredProperty`: the property kind derived.")))
                            .property("argument_paths", ArrayBuilder::new().items(ObjectBuilder::new().schema_type(Type::String)).description(Some("`opm:argumentPaths`, e.g. `?foi ex:width ?w`.")))
                            .property("expression", ObjectBuilder::new().schema_type(Type::String).description(Some("`opm:expression` over the arguments, e.g. `?w * ?h`.")))
                            .property("prefixes", ObjectBuilder::new().description(Some("Prefix → namespace map for the paths, restriction and expression.")))
                            .property("foi_restriction", ObjectBuilder::new().schema_type(Type::String).description(Some("`opm:foiRestriction`: the one feature of interest to derive for.")))
                            .property("path_restriction", ObjectBuilder::new().schema_type(Type::String).description(Some("`opm:pathRestriction`: a pattern every feature of interest must match, e.g. `?foi a ex:Window`.")))
                            .property("graph", ObjectBuilder::new().schema_type(Type::String).description(Some("Data graph for derived values (default: where the property's value is, else the instances graph).")))
                            .required("inferred_property")
                            .required("argument_paths")
                            .required("expression"),
                        json!({ "label": "Window area", "inferred_property": "ex:area", "argument_paths": ["?foi ex:width ?w", "?foi ex:height ?h"], "expression": "?w * ?h", "path_restriction": "?foi a ex:Window", "prefixes": { "ex": "https://example.org/" } }),
                    ),
                    calc_errors(vec![("201", "The stored definition, canonical"), ("400", "A path, restriction or expression outside the allow-list, or a bad IRI")]),
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/properties/calculations/:calc",
        vec![
            (
                M::Get,
                o(
                    "Property States",
                    "Get a calculation",
                    "One calculation; `calc` is its id or its full IRI, percent-encoded.",
                    vec![],
                    vec![("200", "The definition"), ("404", "Dataset or calculation not found")],
                    false,
                ),
            ),
            (
                M::Post,
                o(
                    "Property States",
                    "Run a calculation (OPM POST)",
                    "Derive the inferred property for every feature of interest that has all arguments and does not have the property yet (as a state or a plain value). Matching runs over the dataset's own data graphs only, capped at `OTS_OPM_CALC_MAX_ROWS` rows (default 10 000; more is a 422, nothing derived) and the query timeout; arguments must be current, not deleted and numeric XSD values; the expression is evaluated in an empty scratch store. Each derived state is `opm:Derived` with the `opm:expression` and `prov:wasDerivedFrom` an `rdf:Seq` of the argument states; one commit per run.",
                    vec![],
                    calc_errors(vec![("200", "`{calculation, mode, derived_count, derived, skipped_count, skipped}`"), ("422", "The stored definition is invalid, the match exceeds the row cap or timeout, or the expression cannot be evaluated")]),
                    true,
                ),
            ),
            (
                M::Put,
                o(
                    "Property States",
                    "Recompute a calculation (OPM PUT)",
                    "Recompute every current derived state of this calculation one of whose argument states is no longer current. Same rules and report as POST.",
                    vec![],
                    calc_errors(vec![("200", "`{calculation, mode, derived_count, derived, skipped_count, skipped}`"), ("422", "The stored definition is invalid, or the run hit a cap")]),
                    true,
                ),
            ),
            (
                M::Delete,
                o(
                    "Property States",
                    "Remove a calculation",
                    "Remove the definition from the states graph. The states it derived stay.",
                    vec![],
                    calc_errors(vec![("204", "Removed")]),
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/properties/calculations/:calc/outdated",
        vec![(
            M::Get,
            o(
                "Property States",
                "Outdated derived states",
                "The current derived states of this calculation one of whose argument states has since been outdated (what PUT would recompute): `{foi, state, outdated_arguments}`.",
                vec![],
                vec![("200", "`{calculation, outdated_count, outdated}`"), ("404", "Dataset or calculation not found"), ("422", "The stored definition is invalid")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/properties/profile",
        vec![(
            M::Get,
            o(
                "Property States",
                "OPM profile shapes",
                "The SHACL shapes of the OPM profile as Turtle, for use as a dataset shapes graph. Also shipped as the `opm-profile` seed bundle.",
                vec![],
                vec![("200", "Shapes graph (text/turtle)")],
                false,
            ),
        )],
    );

    // ═══════════════════════════════════════════════════════════════════════
    // SHACL-C
    // ═══════════════════════════════════════════════════════════════════════
    mount(
        paths,
        "/api/shaclc/parse",
        vec![(
            M::Post,
            o(
                "SHACL-C",
                "Parse SHACL Compact Syntax",
                "Parse W3C SHACL Compact Syntax (the SHACL Community Group report's grammar and production rules) and return the equivalent SHACL RDF. Strict: input the grammar does not allow is a 400 naming its line and column.",
                vec![qp("dialect", false, "SHACL-C grammar: `w3c` (default, the W3C SHACL Compact Syntax) or `legacy` (the dialect of 0.7 and earlier; deprecated, logged, accepted for one more release)."), qp("lenient", false, "With `dialect=legacy` only: `true` or `1` ignores unrecognised input instead of failing on it. Refused (400) for the W3C grammar, which is always strict."), qp("base", false, "Initial base IRI (the report's optional base URI); a `BASE` directive replaces it. Without either, no `owl:Ontology` triple is produced and relative IRIs are an error.")],
                vec![("200", "SHACL graph (text/turtle)"), ("400", "Parse error (position named)"), ("401", "Authentication required")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/shaclc/serialize",
        vec![(
            M::Post,
            o(
                "SHACL-C",
                "Serialize to SHACL Compact Syntax",
                "Serialise a stored shapes graph (body: its IRI, or `{\"shapes_graph_iri\": …}`) into W3C SHACL-C text. Lossless or loud: a graph with triples the compact syntax cannot express is a 422 listing them.",
                vec![qp("lossy", false, "With SHACL-C: `true` returns the partial document (200, `X-SHACLC-Losses` count, losses named in a leading comment) instead of a 422.")],
                vec![("200", "SHACL-C text"), ("400", "Invalid body"), ("403", "No read access to that graph"), ("422", "SHACL-C cannot express the whole graph (`losses` listed)")],
                false,
            ),
        )],
    );

    // ═══════════════════════════════════════════════════════════════════════
    // Reasoning
    // ═══════════════════════════════════════════════════════════════════════
    mount(paths, "/api/datasets/:dataset_id/identity", vec![
        (M::Get, o("Reasoning", "Dataset identity policy",
            "What the dataset's reasoning does with `owl:sameAs`: the policy in force (`sameas-off` — the equality rules never run; `sameas-narrow` — they run over the dataset's own graphs, linkset graphs are not premises; `sameas-full` — every sameAs propagates, linksets included), where it comes from (`dataset`, `organisation`, `default`), the dataset's own setting and the options with descriptions.",
            vec![pp("dataset_id")], vec![("200", "Effective policy, source, setting, options"), ("404", "Dataset not found")], true)),
        (M::Put, o("Reasoning", "Set the dataset's identity policy",
            "Body `{\"policy\": \"sameas-off|sameas-narrow|sameas-full\"}`. Overrides the organisation's setting for this dataset; a dataset in `materialize` mode is re-materialised at once. Requires write access to the dataset.",
            vec![pp("dataset_id")], vec![("200", "Effective policy after the change"), ("400", "Unknown policy"), ("403", "Write access required")], true)),
        (M::Delete, o("Reasoning", "Drop the dataset's identity setting",
            "The dataset falls back to its organisation's policy, or the built-in default (`sameas-narrow`).",
            vec![pp("dataset_id")], vec![("200", "Effective policy after the change"), ("403", "Write access required")], true)),
    ]);
    mount(paths, "/api/organisations/:org_id/identity", vec![
        (M::Get, o("Reasoning", "Organisation identity policy",
            "The `owl:sameAs` policy every dataset the organisation owns inherits unless the dataset sets its own. Members may read it.",
            vec![pp("org_id")], vec![("200", "Policy, source, setting, options"), ("404", "Organisation not found or not a member")], true)),
        (M::Put, o("Reasoning", "Set the organisation's identity policy",
            "Body `{\"policy\": \"sameas-off|sameas-narrow|sameas-full\"}`. Inheriting datasets in `materialize` mode are re-materialised. Organisation admin role required.",
            vec![pp("org_id")], vec![("200", "Policy after the change"), ("400", "Unknown policy"), ("403", "Organisation admin role required")], true)),
        (M::Delete, o("Reasoning", "Drop the organisation's identity setting",
            "Inheriting datasets fall back to the built-in default (`sameas-narrow`).",
            vec![pp("org_id")], vec![("200", "Policy after the change"), ("403", "Organisation admin role required")], true)),
    ]);
    mount(paths, "/api/datasets/:dataset_id/entailment", vec![
        (M::Get, o("Reasoning", "Dataset entailment setting",
            "The dataset's regime, mode (`materialize` | `off`), entailment graph `urn:entailment:<regime>:<id>`, identity policy and the graphs a run reads, plus the last run: `last_run_at`, `last_triples`, `consistent` (`true`/`false` for a regime that checks consistency, `null` otherwise or after a run that failed for another reason), `inconsistency` (`{rule, detail}` of the check that fired), `status` (`queued` / `running` while an `owl2-dl` run waits or runs in the background, else `ok`, `inconsistent`, `not_converged`, `not_in_profile`, `unavailable`, `timeout`, `too_large` or `failed`), `error`, `backend` and `complete` (the DL backend that ran and whether it is a complete reasoner). `dl_backend` is the server's configured OWL 2 DL backend (`null`: `owl2-dl` is unavailable).",
            vec![pp("dataset_id")], vec![("200", "Setting and last run"), ("404", "Dataset not found")], true)),
        (M::Put, o("Reasoning", "Select the dataset's entailment regime",
            "Body `{\"regime\": \"rdfs|owl2-rl|owl2-el|owl2-ql|owl2-dl|skos\", \"mode\": \"materialize|off\", \"eq_ref\": bool}`. `eq_ref` (`owl2-rl` and `skos` only; omitted: unchanged, off for a new setting) also runs eq-ref, writing `x owl:sameAs x` for every term; it is part of the setting, so every later run of the dataset honours it. The identity policy is not set here but with `PUT /api/datasets/{dataset_id}/identity`; an `identity` field (like any unknown field) is refused with 422. In `materialize` mode the regime runs at once over the dataset's conformance layer and again after every write to its graphs — for `owl2-dl` as a debounced background run (`OTS_DL_DEBOUNCE_MS`), so writes never wait for a DL reasoner. A failing run answers as `POST /api/reasoning/materialize` does; the setting is saved and the run recorded. Requires write access to the dataset.",
            vec![pp("dataset_id")], vec![("200", "Setting, entailment graph size, `consistent`, `status`, `backend`, `complete`"), ("400", "Unknown regime or mode, or `eq_ref` with a regime other than `owl2-rl`/`skos`"), ("403", "Write access required"), ("404", "Dataset not found"), ("413", "Too much input for the DL backend"), ("422", "The dataset is inconsistent (`{consistent: false, rule, detail, regime, target_graph}`), the run did not converge (`{converged: false, iterations, …}`) or the input is not in OWL 2 DL (`{in_profile: false, violations}`)"), ("503", "`owl2-dl` with no DL backend configured or reachable"), ("504", "The DL backend timed out (`result: unknown`)")], true)),
    ]);
    mount(paths, "/api/reasoning/materialize", vec![
        (M::Post, o("Reasoning", "Materialise entailments",
            "Materialise inferred triples for an entailment regime (rdfs, owl2-rl, owl2-el, owl2-ql, owl2-dl). Body `{regime, target_graph?, dataset?, source_graphs?, eq_ref?, identity?}`. `eq_ref` (`owl2-rl` only: also write `x owl:sameAs x` for every term) defaults to the dataset's entailment setting with `dataset`, else false. `identity` (`sameas-off`, `sameas-narrow`, `sameas-full`; default `sameas-narrow`, the dataset default) says what `owl:sameAs` may do in a run without `dataset`; a dataset run applies the dataset's policy (`PUT /api/datasets/{id}/identity`) and refuses the field with 400. With a `dataset` and no `target_graph` the triples go to the dataset's own graph for the regime, `urn:entailment:<regime>:<dataset>`, which the dataset's writers may fill (any other target needs write access to that graph). Without `dataset` or `source_graphs` the rules read the unnamed default graph; they always read the target graph too, so they see their own consequences. The report carries `triples_added`, `iterations`, `elapsed_ms`, `target_graph`, `sources`, `identity` (the policy applied) and `consistent` (`true` for every regime: `rdfs` checks datatype clashes, the OWL regimes their inconsistency rules); `owl2-el` and `owl2-ql` add `ignored` — `[{construct, count, example}]`, the axioms outside the profile they left out, by construct, most frequent first — when there are any (the other regimes use every triple, or refuse input outside their profile); an `owl2-dl` run adds `backend` (`native`, `konclude` or `sidecar`, from `OTS_DL_BACKEND`), `backend_version`, `complete` (`false` for the native rules) and `warnings`. `owl2-dl` with no backend configured is a 503 — there is no default and no silent fallback. `?async=true` answers 202 with a job (`GET /api/reasoning/jobs/{job_id}`).",
            vec![qp("async", false, "`true`: run as a background job and answer 202 with its id")],
            vec![("200", "Reasoning report"), ("202", "Queued as a job: `{job_id, status, location}`"), ("400", "Unknown regime"), ("401", "Authentication required"), ("403", "No write access to the target graph or no read access to a source graph"), ("404", "Dataset not found"), ("413", "More triples than the DL backend accepts (`OTS_REASONER_MAX_TRIPLES`)"), ("422", "The ontology is inconsistent — `{consistent: false, rule, detail, regime, target_graph}`, the derived triples stay in the target graph — or the run did not reach its fixed point within 500 iterations (`{converged: false, iterations, regime, target_graph}`), or (`owl2-dl`) the input is not in OWL 2 DL (`{in_profile: false, violations: [{rule, detail}]}`) or the identity policy cannot be honoured"), ("502", "The DL backend failed"), ("503", "`owl2-dl`: no DL backend configured, or it cannot be reached"), ("504", "The DL backend did not answer in time; the result is unknown (`{result: \"unknown\"}`)")], true)),
    ]);
    mount(paths, "/api/reasoning/check", vec![
        (M::Post, o("Reasoning", "OWL 2 DL check",
            "Consistency, entailment, satisfiability or OWL 2 DL profile check (OWL 2 Conformance §2.2), through the configured DL backend. Body `{task: consistency|entailment|satisfiability|profile, dataset?, source_graphs?, premise?, conclusion?, class?, identity?}` (`identity` as for materialisation: without `dataset` only, default `sameas-narrow`): the premise is a dataset's readable conformance layer, readable `source_graphs`, Turtle in `premise`, or (none given) the unnamed default graph; `conclusion` is Turtle (entailment), `class` an IRI (satisfiability). A check that ran answers 200 `{task, result: \"true\"|\"false\"|\"unknown\", backend, backend_version, complete, regime, sources, warnings}`; an inconsistent premise adds the materialisation 422's `consistent: false`, `rule` and `detail`; a profile check adds `in_profile` and `violations` and needs no backend. The native backend answers `false` (sound) or `unknown`, never a `true` it cannot prove. `?async=true` answers 202 with a job.",
            vec![qp("async", false, "`true`: run as a background job and answer 202 with its id")],
            vec![("200", "The check's result"), ("202", "Queued as a job"), ("400", "Unknown task, missing conclusion/class, invalid Turtle, or both premise and graphs"), ("401", "Authentication required"), ("403", "No read access to a source graph"), ("404", "Dataset not found"), ("413", "More triples than the DL backend accepts"), ("422", "The premise is not in OWL 2 DL (`{in_profile: false, violations}`)"), ("502", "The DL backend failed"), ("503", "No DL backend configured, or it cannot be reached"), ("504", "The DL backend did not answer in time (`{result: \"unknown\"}`)")], true)),
    ]);
    mount(paths, "/api/reasoning/jobs", vec![
        (M::Get, o("Reasoning", "Reasoning jobs",
            "The caller's background runs (`?async=true`), newest first; an admin sees every user's. Each as `GET /api/reasoning/jobs/{job_id}` answers it, plus `dataset` (the dataset the run reasons over, or `null`). `?dataset=` narrows the list to one dataset. Jobs live in process memory for an hour after they finish.",
            vec![qp("dataset", false, "Only the jobs over this dataset")],
            vec![("200", "`{jobs: [...]}`"), ("401", "Authentication required")], true)),
    ]);
    mount(paths, "/api/datasets/:dataset_id/rules", vec![
        (M::Get, o("Reasoning", "Stored SWRL rules",
            "The dataset's stored SWRL rules. `sets`: the rule sets this API keeps in the dataset's managed rules graph `urn:ots:rules:<dataset>` (an `entailment`-role graph), each `{id, iri, label, format, source, options, updated_at, updated_by, rules: [{iri, functional}]}` — the source as written and every rule in OWL 2 functional syntax. `other`: the rules in the dataset's other `entailment`- and `model`-role graphs and its model version, read-only, per graph (`{graph, rules, error}`; a private graph only for the dataset's writers). Also `can_write`, `inference_graph`, `last_run` and `formats`.",
            vec![pp("dataset_id")], vec![("200", "The stored rules"), ("404", "Dataset not found"), ("503", "No SWRL support in this build")], false)),
        (M::Post, o("Reasoning", "Add a rule set",
            "Body `{label?, rules, format?, rdf_format?, base_iri?, prefixes?}`: rules in any syntax `POST /api/swrl/execute` reads (`format`, default `swrlapi`). Every rule is checked as a run checks it, against the regime the dataset runs its rules with (class-expression atoms need one), and a property atom the text or SWRLAPI syntax leaves open must be settled by the rule (a literal, a class atom, …); a refused rule writes nothing. The rules are stored in the SWRL RDF syntax with their source, and the dataset's rules (with its regime in `materialize` mode) run again at once. Response: `{id, rules, run}`, `run` as `POST …/rules/run` answers. Requires write access to the dataset.",
            vec![pp("dataset_id")], vec![("201", "Stored"), ("400", "Rules refused (the message names the rule, atom or built-in)"), ("401", "Authentication required"), ("403", "Write access required"), ("404", "Dataset not found")], true)),
    ]);
    mount(paths, "/api/datasets/:dataset_id/rules/run", vec![
        (M::Post, o("Reasoning", "Run the stored rules",
            "Run the dataset's stored rules now: with its regime when it is in `materialize` mode (an `owl2-dl` run is queued: `queued: true`), else alone into `urn:entailment:swrl:<dataset>`. Response `{regime, queued, report, error}`, `report` the rules report `GET …/entailment` shows (`rule_graphs`, `rules`, `target_graph`, `triples_inferred`, `rounds`, `converged`, `error`, `ran_at`). Requires write access to the dataset.",
            vec![pp("dataset_id")], vec![("200", "What the run did"), ("401", "Authentication required"), ("403", "Write access required"), ("404", "Dataset not found")], true)),
    ]);
    mount(paths, "/api/datasets/:dataset_id/rules/:set_id", vec![
        (M::Put, o("Reasoning", "Replace a rule set",
            "Body as `POST …/rules`; replaces the set's rules, source and label, then runs the rules again. Requires write access to the dataset.",
            vec![pp("dataset_id"), pp("set_id")], vec![("200", "Replaced"), ("400", "Rules refused"), ("401", "Authentication required"), ("403", "Write access required"), ("404", "Dataset or rule set not found")], true)),
        (M::Delete, o("Reasoning", "Remove a rule set",
            "Removes the set and its rules, then runs the remaining rules again (their consequences go with them). Requires write access to the dataset.",
            vec![pp("dataset_id"), pp("set_id")], vec![("200", "`{deleted, run}`"), ("401", "Authentication required"), ("403", "Write access required"), ("404", "Dataset or rule set not found")], true)),
    ]);
    mount(paths, "/api/reasoning/jobs/:job_id", vec![
        (M::Get, o("Reasoning", "Reasoning job",
            "A background materialisation or check (`?async=true`): `{id, kind, status: queued|running|succeeded|failed, created_at, started_at, finished_at, http_status, result}` — `http_status` and `result` are the status and body the synchronous call would have answered with. Jobs live in process memory for an hour after they finish. Visible to the user who started the job and to admins.",
            vec![], vec![("200", "The job"), ("401", "Authentication required"), ("404", "No such job, or not yours")], true)),
    ]);
    mount(
        paths,
        "/api/reasoning/status",
        vec![(
            M::Get,
            o(
                "Reasoning",
                "Reasoning status",
                "`{graphs, dl_backend}`: the number of entailed triples in each shared entailment graph (`urn:entailment:<regime>`), and the server's OWL 2 DL backend (`native`, `konclude` or `sidecar` from `OTS_DL_BACKEND`; `null`: `owl2-dl` is unavailable).",
                vec![],
                vec![
                    ("200", "Triple counts per graph and the DL backend"),
                    ("401", "Authentication required"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/reasoning/rewrite",
        vec![(
            M::Post,
            o(
                "Reasoning",
                "Debug query rewriting",
                "Body `{query, regime?, dataset?}`: the query rewritten under OWL 2 QL (the default regime; any other regime returns it unchanged), not run. The TBox is read from the graphs the caller may read (an admin: the unnamed default graph), or with `dataset` from that dataset's reasoning sources, read-checked as a materialisation's are.",
                vec![],
                vec![
                    ("200", "Rewritten query"),
                    ("401", "Authentication required"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/swrl/execute",
        vec![(
            M::Post,
            o(
                "Reasoning",
                "Execute SWRL rules",
                "Run SWRL rules to a fixed point and materialise their consequences. \
                 `format`: `text`, `xml`/`owlxml` (OWL/XML), `rdf` (SWRL RDF syntax in \
                 `rdf_format`, default turtle), `functional` (OWL 2 functional syntax), \
                 `swrlapi` (human-readable; `prefixes` then the server's registry) or \
                 `ruleml` (SWRL §4 XML). Rule bodies read the default graph, or a \
                 `dataset`'s reasoning sources and `source_graphs`, read-checked like \
                 /api/reasoning/materialize; `identity` picks the sameAs policy of a run \
                 with a `regime` and no `dataset`, as there. Derived triples go to `target_graph` (an \
                 absolute IRI), else the dataset's inference graph (its writers only), \
                 else the default graph. All SWRL §8 built-ins are evaluated natively and \
                 may bind variables; data-range atoms are evaluated natively; class-expression \
                 atoms need `regime` (rdfs, owl2-rl, owl2-el, owl2-ql, owl2-dl), which runs \
                 the rules and that regime to one joint fixed point. Every rule is checked \
                 before any runs: an element a reader does not understand, an unsafe rule, \
                 a built-in in the head, an unknown built-in, a built-in pattern with \
                 infinitely many solutions or a class expression without a regime refuses \
                 the request and nothing is written. The report carries `converged`, \
                 `stop_reason` (`fixpoint`, `max_iterations` or `timeout`), `target_graph` \
                 and `sources`; with a regime also `rounds` and `regime_triples`.",
                vec![],
                vec![
                    ("200", "Rule execution report"),
                    ("400", "Rules, format, scope or target graph refused"),
                    ("401", "Authentication required"),
                    (
                        "403",
                        "No write access to the target, or no read access to a source graph",
                    ),
                    ("404", "Dataset not found"),
                    ("503", "Server overloaded or execution timed out"),
                ],
                true,
            ),
        )],
    );

    // ═══════════════════════════════════════════════════════════════════════
    // Mappings (RML)
    // ═══════════════════════════════════════════════════════════════════════
    mount(
        paths,
        "/api/datasets/:dataset_id/mappings",
        vec![
            (
                M::Get,
                o(
                    "Mappings",
                    "Get RML mapping",
                    "The dataset's stored RML mapping document.",
                    vec![],
                    vec![("200", "RML mapping"), ("401", "Authentication required")],
                    true,
                ),
            ),
            (
                M::Put,
                o(
                    "Mappings",
                    "Save RML mapping",
                    "Store/replace the dataset's RML mapping document.",
                    vec![],
                    vec![("204", "Mapping saved"), ("401", "Authentication required")],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/mappings/execute",
        vec![(
            M::Post,
            o(
                "Mappings",
                "Execute RML mapping",
                "Run the stored RML mapping against its source files — multipart parts named \
                 as the logical sources name them, decompressed and decoded as the mapping \
                 declares (rml:compression, rml:encoding) — and load the resulting triples.",
                vec![
                    qp(
                        "preview",
                        false,
                        "true: return the generated Turtle without writing it",
                    ),
                    qp(
                        "graph",
                        false,
                        "Target graph (default: urn:dataset:<id>:rml-output)",
                    ),
                    qp(
                        "base",
                        false,
                        "Base IRI that relative IRIs resolve against (R2RML §11.2); a triples \
                         map's rml:baseIRI wins",
                    ),
                    qp(
                        "on_data_error",
                        false,
                        "abort (default): a row value that cannot become its term (R2RML §4.3) \
                         fails the run, which writes nothing and names the rows; skip: leave \
                         those terms out and report the rows as data_errors",
                    ),
                ],
                vec![
                    ("200", "Mapping result with triple count"),
                    (
                        "400",
                        "Invalid mapping, a column the source lacks, or a data error",
                    ),
                    ("401", "Authentication required"),
                ],
                true,
            ),
        )],
    );
    mount(paths, "/api/rml/preview", vec![
        (M::Post, o("Mappings", "Preview RML mapping", "Run an inline RML mapping against sample input and return the generated triples without storing them.",
            vec![qp("on_data_error", false, "abort (default) or skip, as on the execute endpoint")],
            vec![("200", "Generated triples"), ("400", "Invalid mapping, a column the source lacks, or a data error"), ("401", "Authentication required")], true)),
    ]);

    // ═══════════════════════════════════════════════════════════════════════
    // SQL sources, mappings and runs (admin only — see docs/sources.md)
    // ═══════════════════════════════════════════════════════════════════════
    const CRED_NOTE: &str = "The credential is a secret REFERENCE (env:NAME, file:/path, \
vault:<mount>/data/<path>#<key>), never a value: nothing here accepts or returns a secret.";

    mount(
        paths,
        "/api/sources",
        vec![
            (
                M::Get,
                o(
                    "Sources",
                    "List datasources",
                    "Every registered SQL datasource, with its credential reference, whether its \
                     endpoint passes the egress allowlist, and the graph it currently serves from.",
                    vec![],
                    vec![
                        ("200", "Array of datasources"),
                        ("401", "Authentication required"),
                        ("403", "Admin access required"),
                    ],
                    true,
                ),
            ),
            (
                M::Post,
                o(
                    "Sources",
                    "Register a datasource",
                    "Register a datasource: a SQL database (`sqlite`, `postgresql`, `mysql`, \
                     `mssql`), or a SPARQL endpoint (`sparql` — an Ontop virtual knowledge \
                     graph, say) whose `host`, `port`, `database` (the path, `/sparql` by \
                     default) and `tls` name the endpoint and whose `username` and credential \
                     reference become HTTP Basic. The credential reference is validated — \
                     well-formed and resolvable — before the record is stored. In the production \
                     posture a raw secret, a missing statement timeout, a host outside the egress \
                     allowlist and a file outside OTS_SOURCES_DIR are all refused; a `sparql` \
                     endpoint must be on the allowlist in every posture, since every request to \
                     it goes through the same door as SPARQL federation.",
                    vec![],
                    vec![
                        ("201", "Registered"),
                        (
                            "400",
                            "Invalid registration (the message never echoes a secret)",
                        ),
                        ("409", "A datasource with this id already exists"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/sources/test",
        vec![(
            M::Post,
            o(
                "Sources",
                "Test a connection",
                "Open a connection with the supplied settings and throw it away. Persists \
                 nothing. Answers 200 with {\"ok\": false, \"error\": …} when the database will \
                 not answer; the message is scrubbed of the credential, database, host and user.",
                vec![],
                vec![("200", "Probe result"), ("400", "Invalid settings")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/sources/metrics",
        vec![(
            M::Get,
            o(
                "Sources",
                "Source metrics",
                "Rows extracted, triples produced, run outcomes, total duration and the SHACL \
                 pass rate across every datasource.",
                vec![],
                vec![("200", "Counters")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/sources/:id",
        vec![
            (
                M::Get,
                o(
                    "Sources",
                    "Get a datasource",
                    CRED_NOTE,
                    vec![],
                    vec![("200", "The datasource"), ("404", "Not found")],
                    true,
                ),
            ),
            (
                M::Put,
                o(
                    "Sources",
                    "Update a datasource",
                    "Omit the credential to keep the reference already registered. Updating \
                     clears the resolved-secret cache, so a rotation takes effect immediately.",
                    vec![],
                    vec![("200", "Updated"), ("400", "Invalid"), ("404", "Not found")],
                    true,
                ),
            ),
            (
                M::Delete,
                o(
                    "Sources",
                    "Delete a datasource",
                    "Refused while mappings still reference it.",
                    vec![],
                    vec![
                        ("204", "Deleted"),
                        ("404", "Not found"),
                        ("409", "Mappings still reference this datasource"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/sources/:id/introspect",
        vec![(
            M::Get,
            o(
                "Sources",
                "Introspect the schema",
                "Tables and views with columns (generic and native types, nullability, defaults, \
                 comments), primary and foreign keys, indexes and a row estimate.",
                vec![],
                vec![
                    ("200", "Schema"),
                    ("404", "Not found"),
                    ("502", "The datasource did not answer"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/sources/:id/preview",
        vec![(
            M::Get,
            o(
                "Sources",
                "Preview raw rows",
                "The first rows of a table, unmapped. This is pre-clean source data.",
                vec![
                    qp("table", true, "Table or view name"),
                    qp("limit", false, "Rows to return (1-1000, default 20)"),
                ],
                vec![
                    ("200", "Rows"),
                    ("404", "Not found"),
                    ("502", "The datasource did not answer"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/sources/:id/provenance",
        vec![(
            M::Get,
            o(
                "Sources",
                "Datasource provenance",
                "The datasource's PROV-O trail — every run and rollback — as Turtle. Served here \
                 because these records live in a system graph, outside a caller's SPARQL scope.",
                vec![],
                vec![("200", "Turtle"), ("404", "Not found")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/sources/:id/runs",
        vec![
            (
                M::Get,
                o(
                    "Sources",
                    "Run history",
                    "Runs for this datasource, newest first. A run whose gates selected no node \
                     of its graph carries `shacl.nothing_checked: true` next to \
                     `shacl.conforms: true` (see Start a run); the key is absent otherwise, and on \
                     runs recorded before runs said it.",
                    vec![],
                    vec![("200", "Array of runs"), ("404", "Not found")],
                    true,
                ),
            ),
            (
                M::Post,
                o(
                    "Sources",
                    "Start a run",
                    "Materialise the mapping into a fresh graph urn:run:<id>, record a PROV \
                     activity, apply the SHACL write gate to that graph, and — only on a pass — \
                     give it the production role atomically. A failing gate answers 422 with the \
                     report; production is untouched and the candidate graph is kept. `mode` is \
                     `full` (default), `watermark` (only rows past the last cursor), or \
                     `snapshot` — a virtual (`sparql`) source's whole graph as the endpoint \
                     serves it, with no mapping involved; a snapshot run carries no `mapping`. \
                     `on_data_error` decides what a row value that cannot become its term does \
                     (R2RML §4.3): `abort` (default) fails the run and names the offending rows; \
                     `skip` leaves those terms out and reports the rows as `data_errors` on the run. \
                     A mapping's shapes graph that is a requirement profile is validated together \
                     with its base. A gate of which no shape selects a node of the candidate \
                     (shapes whose target classes the mapping does not produce, a profile that \
                     restates shapes of classes the mapping does not produce) finds nothing and \
                     passes. \
                     When that holds for every gate that applied, the run's `shacl` summary \
                     carries `nothing_checked: true` next to `conforms: true`: the run was \
                     promoted without being checked, which is not a pass. The key is absent from \
                     a run that checked something; a run no gate applied to has no `shacl`. The \
                     `report` of a refusal (422) lists the `units` it validated.",
                    vec![],
                    vec![
                        ("201", "The run"),
                        (
                            "400",
                            "Unknown mode or on_data_error, no mapping outside snapshot mode, a \
                             snapshot of a database, or the mapping belongs to another datasource",
                        ),
                        ("404", "Datasource or mapping not found"),
                        ("422", "The SHACL write gate refused the run"),
                        ("503", "Server overloaded"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/sources/:id/profile",
        vec![
            (
                M::Get,
                o(
                    "Sources",
                    "Get the newest profile",
                    "The datasource's newest profile graph as Turtle. `?version=n` serves an \
                     older one. Served here rather than over SPARQL because a profile graph \
                     belongs to no dataset and is therefore outside a caller's query scope.",
                    vec![qp(
                        "version",
                        false,
                        "Profile version (1-based); defaults to the newest",
                    )],
                    vec![
                        ("200", "Turtle"),
                        ("400", "No such version"),
                        ("404", "Datasource not found, or never profiled"),
                    ],
                    true,
                ),
            ),
            (
                M::Post,
                o(
                    "Sources",
                    "Re-profile a datasource",
                    "Write a new profile version: per-column distinct and NULL counts, \
                     cardinality, length and numeric summaries, a sampled lexical-shape \
                     detection, and a structural hash per table. An optional `tables` array \
                     narrows what is scanned. Values appear only as the top-k of a genuinely \
                     low-cardinality column, and never for a column whose values are longer than \
                     a code plausibly is.",
                    vec![],
                    vec![
                        ("201", "Counts and hashes for what was profiled"),
                        ("400", "Unknown table, or a body that does not parse"),
                        ("404", "Datasource not found"),
                        ("502", "The datasource did not answer"),
                        ("503", "Server overloaded"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/models/:id/versions/:ver/profile",
        vec![(
            M::Get,
            o(
                "Models",
                "Ontology profile of a model version",
                "The version flattened for a mapping proposer: classes with their full \
                 superclass chains, properties with domain, range and datatype, every SHACL \
                 property shape flattened past sh:node, and enumerations from owl:oneOf, SKOS \
                 concept schemes and sh:in. A fixed number of SPARQL queries whatever the size \
                 of the ontology, and byte-identical output for unchanged data. A shape graph \
                 reached through the validation layer is included only when the caller may read \
                 that shape set.",
                vec![],
                vec![
                    ("200", "The profile"),
                    ("404", "Unknown model or version, or not readable"),
                ],
                true,
            ),
        )],
    );

    mount(paths, "/api/sources/gates", vec![
        (M::Get, o("Sources", "The mapping gates", "The thresholds a proposal is judged by, as a config graph (`urn:config:mapping-gates`): the confidence bands (`auto_threshold`, `review_threshold`), `datatype_mismatch_cap`, `ambiguity_margin`, `enum_match_minimum`, the dry-run classifier's `systematic_share` and `systematic_min_subjects`, `drift_kl_threshold`, and the lexical scorer's weights. `source` says whether these are the built-in defaults or a saved configuration. `Accept: text/turtle` serves the graph itself. The proposer reads this; it is outside a caller's SPARQL scope.",
            vec![], vec![("200", "The gates, JSON or Turtle")], true)),
        (M::Put, o("Sources", "Change the mapping gates", "A partial update: every field optional, an unknown field refused rather than ignored. Bands that cross, a fraction outside `[0, 1]` or a weight set summing to zero are a 400. Recorded in the commit log.",
            vec![], vec![("200", "The gates as they now stand"), ("400", "A value that cannot be applied"), ("422", "An unknown field")], true)),
    ]);
    mount(paths, "/api/sources/:id/dry-run", vec![
        (M::Post, o("Sources", "Dry-run a mapping on a sample", "Materialises a sample into a scratch graph `urn:dryrun:<id>` (kept for `OTS_DRYRUN_TTL_SECS`, default fifteen minutes), validates it and classifies every violation. The mapping is named in exactly one of `mapping` (id or IRI, with optional `version`), `mapping_graph` (a version graph), `rml` or `yarrrml` (unregistered — what the proposer sends before it writes a proposal). `sample_size` rows (default 20, at most 1 000) are taken from each triples map, or from those reading `table` / listed in `triples_maps`; every row a sampled row references through `rr:parentTriplesMap` is pulled in as well, so a one-row preview of a child table does not fake an `sh:class` violation. Shapes come from `shapes_graph`, else the registered mapping's, else the model version's (`model` + `model_version`). A violation hitting at least `systematic_share` of a type's subjects over at least `systematic_min_subjects` of them is a **mapping defect**; anything sparser is a **data issue**. Returns per-entity Turtle with each entity's violations, the classification, the report, the produced triple count and what each triples map contributed. A requirement profile among the shapes graphs is validated together with its base, as one unit. `report.units` has one entry per unit (a shapes graph by itself, or a profile with its base), with the `focus_nodes` its shapes selected and its `outcome` (`conforms`, `does_not_conform`, `nothing_checked` or `withheld`), and each result names the `shapes_graph` that states its constraint. Shapes of which no target matches a node of the sample report nothing, and that is not a sample that conforms: when no unit checked a node the response carries `nothing_checked: true` next to `report.conforms: true`. The key is absent when a unit checked something, and when no shapes graph applied (there is no `report` then). Nothing is registered, promoted or published.",
            vec![], vec![("200", "The dry-run result"), ("400", "The request names no mapping, two, or a table nothing reads"), ("404", "Datasource or mapping not found"), ("502", "The datasource did not answer"), ("503", "Server overloaded")], true)),
    ]);
    mount(paths, "/api/sources/:id/drift", vec![
        (M::Post, o("Sources", "Drift between two profile versions", "Compares `candidate` (default: the newest profile) with `baseline` (default: the profile version the named `mapping` was registered or approved against — `profile_version` on the mapping — else the previous version). Per table: new and removed columns, type changes, code lists whose value distribution moved (KL divergence above `kl_threshold`, default the gates' `drift_kl_threshold`), code lists gained or lost, and whether the structural hash moved; plus new and removed tables, and a `model_version_bump` when the mapping's model has published a newer version than the one it targets. Anything affected opens one re-map ticket for the (datasource, mapping) pair — a model bump lists every table on that one ticket — and a later check updates it rather than opening another. `open_ticket: false` only reports.",
            vec![], vec![("200", "The drift report, with the ticket it opened or updated"), ("400", "Fewer than two profile versions, or an unknown one"), ("404", "Datasource or mapping not found")], true)),
    ]);
    mount(paths, "/api/sources/:id/tickets", vec![
        (M::Get, o("Sources", "Re-map tickets of a datasource", "Every ticket a drift check opened for the datasource, open and closed, newest first.",
            vec![], vec![("200", "Array of tickets"), ("404", "Datasource not found")], true)),
    ]);
    mount(paths, "/api/tickets/:id", vec![
        (M::Get, o("Sources", "Get a re-map ticket", "The ticket: datasource, mapping, status, reason (`schema-drift`, `model-version-bump` or `both`), affected tables, the profile versions compared, and who opened it.",
            vec![], vec![("200", "The ticket"), ("404", "Not found")], true)),
    ]);
    mount(paths, "/api/tickets/:id/close", vec![
        (M::Post, o("Sources", "Close a re-map ticket", "Marks the ticket closed and records it in the commit log. The next finding for the same mapping opens a new one.",
            vec![], vec![("200", "The closed ticket"), ("404", "Not found")], true)),
    ]);
    mount(paths, "/api/mappings/convert", vec![
        (M::Post, o("Sources", "Convert a legacy mapping bundle to RML", "Body: `{format: \"sql2rdf\", source, document, empty_as_null?}`. Reads the legacy `mapping.sql2rdf.yaml` format — `entities` with `subject_iri`, `rdf_type`, `properties` (typed literals, `lookup`, `reference`, `enumeration` objects) and `nested` maps — and returns standard RML for the datasource, registered nowhere: register it with `POST /api/mappings` once reviewed. `{value_slug}` and `{column_slug}` placeholders become the `otsfn:mintIri` function. With `empty_as_null` the logical sources become queries reading text columns through `NULLIF(col, '')`, for a mapping that must behave identically under another RML processor; by default they stay `rr:tableName`, which this store's engine already reads the legacy way and which keeps join pushdown and watermark runs available.",
            vec![], vec![("200", "`{rml, triples_maps, warnings}`"), ("400", "The document cannot be converted; the error names the entity and property"), ("404", "Datasource not found")], true)),
    ]);
    mount(
        paths,
        "/api/mappings",
        vec![
            (
                M::Get,
                o(
                    "Sources",
                    "List mappings",
                    "Registered RML mappings.",
                    vec![qp(
                        "source",
                        false,
                        "Filter by datasource IRI (urn:source:<id>)",
                    )],
                    vec![("200", "Array of mappings")],
                    true,
                ),
            ),
            (
                M::Post,
                o(
                    "Sources",
                    "Register a mapping",
                    "Store RML as version 1, in its own named graph. The datasource is read from \
                     the RML itself, so 'source' is optional. A mapping must read exactly one \
                     registered datasource and may not declare rr:graphMap or rr:graph. The \
                     version is stamped with the term-generation rules it runs under: \
                     'semantics' is 'r2rml' (the default) or 'legacy'.",
                    vec![],
                    vec![
                        ("201", "Registered"),
                        ("400", "Invalid RML, or it reads the wrong datasource"),
                        ("409", "A mapping with this id already exists"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/mappings/:id",
        vec![
            (
                M::Get,
                o(
                    "Sources",
                    "Get a mapping",
                    "Mapping metadata, its current version and its join structure.",
                    vec![],
                    vec![("200", "The mapping"), ("404", "Not found")],
                    true,
                ),
            ),
            (
                M::Put,
                o(
                    "Sources",
                    "Update a mapping",
                    "New RML freezes the NEXT version; earlier versions are never rewritten, \
                     because runs reference them, and each keeps the term-generation rules it \
                     was frozen with. 'semantics' ('r2rml', the default, or 'legacy') stamps the \
                     new version; 'legacy' keeps the IRIs and blank nodes a version frozen \
                     before the R2RML term rules produced. A metadata-only edit keeps the \
                     current version.",
                    vec![],
                    vec![
                        ("200", "Updated"),
                        ("400", "Invalid RML"),
                        ("404", "Not found"),
                    ],
                    true,
                ),
            ),
            (
                M::Delete,
                o(
                    "Sources",
                    "Delete a mapping",
                    "Refused while runs reference it — their provenance would point at nothing.",
                    vec![],
                    vec![
                        ("204", "Deleted"),
                        ("404", "Not found"),
                        ("409", "Runs reference this mapping"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/mappings/:id/rml",
        vec![(
            M::Get,
            o(
                "Sources",
                "Get a mapping version's RML",
                "The stored RML as Turtle. Defaults to the current version.",
                vec![qp("version", false, "Version number (1-based)")],
                vec![
                    ("200", "Turtle"),
                    ("400", "No such version"),
                    ("404", "Not found"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/runs/:id",
        vec![
            (
                M::Get,
                o(
                    "Sources",
                    "Get a run",
                    "One run, including graph_triples — what its graph holds now, which is how a \
                     caller tells a kept candidate from a collected one. `shacl.nothing_checked` \
                     is `true` when its gates selected no node of its graph (see Start a run).",
                    vec![],
                    vec![("200", "The run"), ("404", "Not found")],
                    true,
                ),
            ),
            (
                M::Delete,
                o(
                    "Sources",
                    "Delete a run",
                    "Removes the run record and its graph.",
                    vec![],
                    vec![
                        ("204", "Deleted"),
                        ("404", "Not found"),
                        ("409", "The run is in production"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/runs/:id/provenance",
        vec![(
            M::Get,
            o(
                "Sources",
                "Run provenance",
                "The run's PROV-O trail as Turtle.",
                vec![],
                vec![("200", "Turtle"), ("404", "Not found")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/runs/:id/rollback",
        vec![(
            M::Post,
            o(
                "Sources",
                "Roll a run back",
                "Re-point the datasource at the graph it served before this run. Never re-runs \
                 the mapping, so it cannot fail on a source that has since changed.",
                vec![],
                vec![
                    ("200", "The datasource, re-pointed"),
                    ("400", "Not the production run, or nothing to roll back to"),
                    ("404", "Not found"),
                ],
                true,
            ),
        )],
    );
    mount(paths, "/api/mappings/:id/decisions", vec![
        (M::Post, o("Sources", "Record a review decision", "Body: `{decision, target?, confidence?, note?}` with `decision` one of `approve`, `edit`, `reject`. Each is a distinct PROV outcome: a `ds:ReviewDecision` activity at `urn:mapping:<id>:decision:<uuid>` that `prov:used` the mapping version it judged, with the reviewer, the confidence the proposal carried (`0..=1`) and the note. `approve` moves the mapping to `approved` and re-baselines its profile version for drift; `reject` moves it to `rejected`; `edit` records that the reviewer changed the proposal before accepting — the edit itself is a `PUT /api/mappings/{id}`. Administrators only: a `mappings:propose` token proposes, it never decides.",
            vec![], vec![("201", "The decision"), ("400", "Unknown decision, or a confidence outside `[0, 1]`"), ("404", "Mapping not found")], true)),
    ]);
    mount(paths, "/api/mappings/:id/reviews", vec![
        (M::Get, o("Sources", "The decisions taken on a mapping", "Every review decision on the mapping, newest first, each with its outcome, the version it judged, the target, the confidence, the note and the reviewer. The proposer's training data: readable with `sources:read`.",
            vec![], vec![("200", "Array of decisions"), ("404", "Mapping not found")], true)),
    ]);
    mount(paths, "/api/mappings/:id/provenance", vec![
        (M::Get, o("Sources", "Mapping provenance", "The mapping's PROV-O trail as Turtle: the mapping, its frozen versions, the runs that used them and the decisions taken on them. Served here because the records live in `urn:system:sources`, outside a caller's SPARQL scope.",
            vec![], vec![("200", "Turtle"), ("404", "Mapping not found")], true)),
    ]);
    mount(paths, "/api/sources/calibration", vec![
        (M::Post, o("Sources", "Calibrate proposal confidences", "Fits a monotone map from stated confidence to observed acceptance rate — isotonic regression by pool-adjacent-violators — over `points: [{confidence, accepted}]` from the body, or, without a body, over every recorded decision that carries a confidence (an approval counts as accepted; an edit or a rejection does not). Returns the counts, the curve (one point per distinct confidence, never decreasing) and the Brier score before and after. **One-class data is refused**: a set of only acceptances or only refusals would fit a curve that assigns that outcome to every confidence. Open to `sources:read`: it computes and writes nothing.",
            vec![], vec![("200", "The calibration"), ("400", "A confidence outside `[0, 1]`"), ("422", "Fewer than two points, or one-class data")], true)),
    ]);
    mount(paths, "/api/sources/:id/reviews", vec![
        (M::Get, o("Sources", "The review queue of a datasource", "Every review item a refused run opened for the datasource, newest first — one per subject with violations, carrying the violations, a snapshot of the subject as the candidate graph describes it (N-Triples, refreshed after every fix), the fixes applied so far, the status and the last decision. Items live in `urn:system:reviews:<id>`, outside SPARQL scope. Administrators only: a snapshot is instance data, which the proposer never receives.",
            vec![qp("status", false, "One of needsHuman, gathering, corrected, valid, approved, rejected, promoted")], vec![("200", "Array of review items"), ("400", "Unknown status"), ("404", "Datasource not found")], true)),
    ]);
    mount(
        paths,
        "/api/reviews/:id",
        vec![(
            M::Get,
            o(
                "Sources",
                "Get a review item",
                "One item, whichever datasource it belongs to.",
                vec![],
                vec![("200", "The item"), ("404", "Not found")],
                true,
            ),
        )],
    );
    mount(paths, "/api/reviews/:id/status", vec![
        (M::Post, o("Sources", "Decide a review item", "Body: `{status, note?}`. Sets the status — `needsHuman`, `gathering`, `corrected`, `valid`, `approved`, `rejected` or `promoted` — records who decided and keeps the note as the decision. Recorded in the commit log.",
            vec![], vec![("200", "The item as it now stands"), ("400", "Unknown status"), ("404", "Not found")], true)),
    ]);
    mount(paths, "/api/reviews/:id/autofix", vec![
        (M::Post, o("Sources", "The deterministic fixer", "Body: `{apply}`. Two rules and no others: a negative value where `sh:minInclusive` names a non-negative bound is a **sign typo** and loses its sign; a value past an inclusive bound is **clamped** to it. Both turn a literal that exists into one the constraint names. Nothing is invented — a missing required value, a wrong class, a pattern — and an item with nothing to fix is a 422. With `apply: false` the change is returned as an RDF Patch (`TX` / `D` / `A` / `TC`) and nothing moves; with `apply: true` the patch is applied through the store's patch path into the candidate graph as one commit, the snapshot refreshed and the item marked `corrected`.",
            vec![], vec![("200", "`{applied, status, fixes: [{rule, path, from, to, constraint}], patch, unfixable}`"), ("404", "Not found"), ("422", "Nothing can be fixed without inventing a value")], true)),
    ]);
    mount(paths, "/api/reviews/:id/suggest", vec![
        (M::Post, o("Sources", "Ask the model about a review item", "Sends the item's constraints and paths to the configured LLM gateway and returns its suggestion — `{explanation, replacement}` when it answered as asked. Applies nothing. What leaves the deployment follows the datasource's `allow_model_assist`: with it, the offending values go along; without it, they are withheld and only the constraints and paths are sent. The snapshot and any credential never leave.",
            vec![], vec![("200", "`{model, applied: false, values_shared, suggestion}`"), ("404", "Not found"), ("503", "No LLM gateway reachable")], true)),
    ]);
    mount(paths, "/api/runs/:id/promote", vec![
        (M::Post, o("Sources", "Promote a corrected candidate", "Runs the SHACL write gate again over the run's kept candidate graph as it now stands — after the fixer, a patch or a human edit — and, when it passes, gives it the production role exactly as a passing run would: one pointer swap, the previous graph demoted and kept, LDES members published. Recorded as a `ds:Promotion` activity on the run's PROV trail naming who promoted it; the run's review items are marked `promoted`. `run.shacl.nothing_checked` is `true` when the gate that let the candidate through selected no node of it, as on a run.",
            vec![], vec![("200", "`{promotion, run, source}`"), ("404", "Not found"), ("409", "The run is in production already, or has no candidate graph"), ("422", "The gate still refuses; the report says why and production is unchanged")], true)),
    ]);

    // ═══════════════════════════════════════════════════════════════════════
    // Assets
    // ═══════════════════════════════════════════════════════════════════════
    mount(
        paths,
        "/api/datasets/:dataset_id/assets",
        vec![
            (
                M::Get,
                o(
                    "Assets",
                    "List assets",
                    "File assets attached to the dataset, with their IRIs.",
                    vec![],
                    vec![
                        ("200", "Array of assets"),
                        ("401", "Authentication required"),
                    ],
                    true,
                ),
            ),
            (
                M::Post,
                o(
                    "Assets",
                    "Upload asset",
                    "Upload a file asset (multipart/form-data). An optional `folder` text part places the file in a file-manager folder (e.g. \"docs/reports\").",
                    vec![],
                    vec![
                        ("201", "Created asset with IRI"),
                        ("401", "Authentication required"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/folders",
        vec![
            (
                M::Get,
                o(
                    "Assets",
                    "List folders",
                    "Every file-manager folder of the dataset (explicit and implied by asset paths), with per-folder direct file counts and sizes.",
                    vec![],
                    vec![("200", "Folder list"), ("404", "Dataset not found")],
                    false,
                ),
            ),
            (
                M::Post,
                o(
                    "Assets",
                    "Create folder",
                    "Create an (empty) file-manager folder: {\"path\": \"docs/reports\"}.",
                    vec![],
                    vec![
                        ("201", "Created"),
                        ("400", "Invalid folder path"),
                        ("401", "Authentication required"),
                    ],
                    true,
                ),
            ),
            (
                M::Patch,
                o(
                    "Assets",
                    "Rename or move folder",
                    "Rename/move a folder subtree and everything in it: {\"from\": \"docs\", \"to\": \"archive/docs\"}.",
                    vec![],
                    vec![
                        ("200", "Moved, with affected asset count"),
                        ("400", "Invalid folder path"),
                        ("401", "Authentication required"),
                    ],
                    true,
                ),
            ),
            (
                M::Delete,
                o(
                    "Assets",
                    "Delete folder",
                    "Delete a folder (`?path=…`). Refuses with 409 when it still contains files unless `recursive=true`, which also deletes the contained assets.",
                    vec![],
                    vec![
                        ("204", "Deleted"),
                        ("401", "Authentication required"),
                        ("409", "Folder not empty"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/assets/:asset_id",
        vec![
            (
                M::Get,
                o(
                    "Assets",
                    "Download asset",
                    "Download a file asset.",
                    vec![],
                    vec![("200", "File contents"), ("404", "Not found")],
                    true,
                ),
            ),
            (
                M::Patch,
                o(
                    "Assets",
                    "Update asset metadata",
                    "Edit an asset's metadata (title, description), rename it (filename) and/or move it to another file-manager folder (folder; null or \"\" = root). Absent keys keep their stored value.",
                    vec![],
                    vec![("200", "Updated asset"), ("401", "Authentication required")],
                    true,
                ),
            ),
            (
                M::Delete,
                o(
                    "Assets",
                    "Delete asset",
                    "Delete a file asset.",
                    vec![],
                    vec![("204", "Deleted"), ("401", "Authentication required")],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/assets/:asset_id/visibility",
        vec![(
            M::Put,
            o(
                "Assets",
                "Set asset visibility",
                "Set an asset's visibility (public/private).",
                vec![],
                vec![("200", "Updated"), ("401", "Authentication required")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/datasets/:dataset_id/assets/:asset_id",
        vec![(
            M::Get,
            o(
                "Assets",
                "Public asset download",
                "Stable Linked-Data URL for downloading a (public) asset by IRI.",
                vec![],
                vec![("200", "File contents"), ("404", "Not found")],
                false,
            ),
        )],
    );

    mount(paths, "/api/datasets/:dataset_id/assets/:asset_id/download", vec![
        (M::Get, o("Assets", "Download an asset (anonymous-capable)",
            "The asset's bytes. The dataset's visibility decides: a public dataset's files, such as the IFC file behind a 3D model, download without a session; a private one needs read access.",
            vec![], vec![("200", "The file"), ("403", "Access denied"), ("404", "Dataset or asset not found")], false)),
    ]);
    mount(paths, "/api/datasets/:dataset_id/assets/:asset_id/metadata", vec![
        (M::Get, o("Assets", "Asset metadata",
            "The typed metadata derived on upload, as JSON: dimensions, duration, page/point/row counts, checksum, geographic extent, thumbnail and the like. The JSON view of what `/datasets/{dataset_id}/assets/{asset_id}` serves as RDF.",
            vec![], vec![("200", "Metadata JSON"), ("403", "Access denied"), ("404", "Asset not found")], false)),
    ]);

    // ═══════════════════════════════════════════════════════════════════════
    // Import
    // ═══════════════════════════════════════════════════════════════════════
    mount(paths, "/api/import/analyze", vec![
        (M::Post, o("Import", "Analyze source", "Inspect an upload/URL and report its detected RDF format, graphs and counts before importing.",
            vec![], vec![("200", "Analysis result"), ("401", "Authentication required")], true)),
    ]);
    mount(
        paths,
        "/api/import/bulk",
        vec![(
            M::Post,
            o(
                "Import",
                "Bulk import",
                "Stream-load a large RDF file (up to ~200 MB) into a target graph/dataset.",
                vec![],
                vec![
                    ("200", "Import result with counts"),
                    ("401", "Authentication required"),
                    ("413", "Payload too large"),
                ],
                true,
            ),
        )],
    );

    mount(paths, "/api/datasets/:dataset_id/ingest/cityjson", vec![
        (M::Post, o("Import", "Ingest CityJSON",
            "Convert a CityJSON document (multipart field `file`; optional `target_graph`, and `public=true` to make the stored source asset public) to RDF and load it into the dataset. `?preview=true` converts without writing and returns stats and sample N-Triples. Needs write access.",
            vec![qp("preview", false, "`true` for a dry run")],
            vec![("200", "`{graph, asset_id, asset_url, stats}`"), ("400", "Invalid CityJSON"), ("401", "Authentication required"), ("403", "Write access required")], true)),
    ]);

    // ═══════════════════════════════════════════════════════════════════════
    // Catalog
    // ═══════════════════════════════════════════════════════════════════════
    mount(
        paths,
        "/api/catalog",
        vec![(
            M::Get,
            o(
                "Catalog",
                "Catalogue",
                "DCAT catalogue of datasets, data models and vocabularies visible to the caller.",
                vec![],
                vec![("200", "Catalogue JSON")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/public/catalog",
        vec![(
            M::Get,
            o(
                "Catalog",
                "Public catalogue",
                "The public registry entries that have a published version, as JSON for a releases page (no authentication): `{models, vocabularies}`, each entry with its owner, its published and deprecated versions and their notes. The owner (`owner`: the organisation or user) is always named. The accounts that made the versions (`versions[].published_by`, `publishers`) are named only when OTS_ACTOR_VISIBILITY is `readers`: the route has no caller to ask, so under `writers` (the default) and `signed-in` `published_by` is null and `publishers` is empty.",
                vec![],
                vec![("200", "Catalogue JSON")],
                false,
            ),
        )],
    );

    // ═══════════════════════════════════════════════════════════════════════
    // Vocabulary search service (internal LOV) + prefix service
    // ═══════════════════════════════════════════════════════════════════════
    mount(
        paths,
        "/api/vocab/list",
        vec![(
            M::Get,
            o(
                "Vocabularies",
                "List vocabularies",
                "Every vocabulary in the catalog: platform-registered entries first, then the bundled LOV catalog (~900 vocabularies). LOV entries carry the vocabulary's licence (license, with each licence's URI in license_uris, same order, null where a label names no licence document; license_declared, license_status: open|restricted|unrecognised|copyright-only|none), where it comes from (license_source: graph — the vocabulary's own graph — or publisher-terms — the graph names none and the publisher states its terms elsewhere, cited by license_source_url), the notice that licence requires on copies (license_notice), whether every licence offered allows only unaltered copies (no_derivatives), how many literals of LOV's copy hold mis-decoded characters (lov_misdecoded; the notice then says so) and whether this platform may redistribute the vocabulary (redistributable; redistribution_withheld says why an openly licensed one is not). Descriptions are included only for redistributable vocabularies. The source block's license (CC BY 4.0, license_url) is LOV's, for LOV's own metadata only (license_scope).",
                vec![],
                vec![("200", "Catalog listing")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/vocab/info",
        vec![(
            M::Get,
            o(
                "Vocabularies",
                "Vocabulary info",
                "Full record for one vocabulary, looked up by prefix, ontology URI or namespace (LOV `vocabulary/info` semantics). Includes the vocabulary's licence (license, license_uris, license_declared, license_status, license_source: graph|publisher-terms, license_source_url, license_notice, no_derivatives, lov_misdecoded, redistributable, redistribution_withheld) and installable (its graph is in this instance's corpus).",
                vec![qp("vocab", true, "Prefix, ontology URI or namespace")],
                vec![("200", "Vocabulary record"), ("404", "Unknown vocabulary")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/vocab/notice",
        vec![(
            M::Get,
            o(
                "Vocabularies",
                "Vocabulary licence page",
                "Plain-text licence page of one LOV vocabulary, looked up by prefix, registry id of an install, ontology URI or namespace: its licences with their URIs, where they are stated, the notice copies must carry, whether this platform redistributes it, where LOV's copy comes from, and LOV's own attribution. The licence record (attribution.notice_url) of every version installed from the LOV corpus links here.",
                vec![qp("vocab", true, "Prefix, registry id, ontology URI or namespace")],
                vec![("200", "Licence page (text/plain)"), ("404", "Unknown LOV vocabulary")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/vocab/tags",
        vec![(
            M::Get,
            o(
                "Vocabularies",
                "List tags",
                "All vocabulary tags with usage counts.",
                vec![],
                vec![("200", "Tag list")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/vocab/search",
        vec![(
            M::Get,
            o(
                "Vocabularies",
                "Search vocabularies",
                "Ranked vocabulary search over prefixes, titles, descriptions and tags, with tag/language filters.",
                vec![
                    qp("q", false, "Search text (empty lists alphabetically)"),
                    qp("tag", false, "Comma-separated tag filters (ANDed)"),
                    qp("lang", false, "Comma-separated language filters"),
                    qp("page", false, "1-based page (default 1)"),
                    qp("page_size", false, "Page size (default 15, max 100)"),
                ],
                vec![("200", "Search results")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/vocab/autocomplete",
        vec![(
            M::Get,
            o(
                "Vocabularies",
                "Autocomplete vocabularies",
                "Prefix typeahead over vocabulary prefixes and titles.",
                vec![
                    qp("q", true, "Typed prefix fragment"),
                    qp("page_size", false, "Max results (default 10)"),
                ],
                vec![("200", "Candidates")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/vocab/status",
        vec![(
            M::Get,
            o(
                "Vocabularies",
                "Service status",
                "Catalog size, prefix dataset size, corpus availability, how many catalog vocabularies the corpus holds (corpus_vocabularies — the image ships only the redistributable ones), term-index build state (engine.lov_vocabularies: how many of them are term-indexed — only redistributable ones are, whatever the corpus) and the catalog source (LOV's CC BY 4.0 for its own metadata).",
                vec![],
                vec![("200", "Status")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/vocab/terms/search",
        vec![(
            M::Get,
            o(
                "Vocabularies",
                "Search terms",
                "LOV-style term search across the LOV vocabularies in this instance's corpus that this platform may redistribute (the image ships those) and the public vocabularies registered here: BM25 text relevance blended with LOD-corpus reuse metrics and local usage. Requires the vocab-search feature (503 otherwise).",
                vec![
                    qp("q", false, "Search text (empty browses by popularity)"),
                    qp("type", false, "Comma-separated: class,property,datatype,instance (default class,property)"),
                    qp("vocab", false, "Restrict to one vocabulary prefix"),
                    qp("tag", false, "Comma-separated tag filters"),
                    qp("source", false, "platform | lov"),
                    qp("page", false, "1-based page"),
                    qp("page_size", false, "Page size (default 10, max 100)"),
                ],
                vec![
                    ("200", "Term search envelope with aggregations"),
                    ("503", "Term search engine unavailable"),
                ],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/vocab/terms/autocomplete",
        vec![(
            M::Get,
            o(
                "Vocabularies",
                "Autocomplete terms",
                "Typeahead over prefixed names (foaf:Pe…) and local names, popularity-ranked.",
                vec![
                    qp("q", true, "Typed fragment"),
                    qp("type", false, "Comma-separated term-type filter"),
                    qp("page_size", false, "Max results (default 10)"),
                ],
                vec![("200", "Candidates"), ("503", "Engine unavailable")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/vocab/terms/suggest",
        vec![(
            M::Get,
            o(
                "Vocabularies",
                "Suggest terms",
                "\"Did you mean\" suggestions via fuzzy matching on labels and local names.",
                vec![
                    qp("q", true, "Possibly misspelled term"),
                    qp("page_size", false, "Max suggestions (default 5)"),
                ],
                vec![("200", "Suggestions"), ("503", "Engine unavailable")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/vocab/recommend",
        vec![(
            M::Post,
            o(
                "Vocabularies",
                "Recommend vocabularies",
                "CLARIAH-style recommender: per-term ranked matches plus a minimal vocabulary set covering every search term (combiSQORE homogenization). Body: {terms:[\"bridge\", {term,category}]} — terms accepts plain strings or {term, category: class|property|all}; plus preferred_vocabs? (prefix→weight) and per_term_limit?.",
                vec![],
                vec![("200", "Recommendation"), ("503", "Engine unavailable")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/vocab/install",
        vec![(
            M::Post,
            o(
                "Vocabularies",
                "Install vocabulary",
                "Copy a vocabulary from this instance's LOV corpus into the model registry (admin only, fully offline). Body: {vocab}. A vocabulary this platform may redistribute becomes a public entry; any other (from a full dump mounted with OTS_VOCAB_CORPUS_PATH) is installed private, owned by the installing admin, so the instance does not re-serve it publicly (is_public: false). The outcome (license, license_status, license_source, license_source_url, license_notice, redistributable, no_derivatives, redistribution_withheld, is_public, note) and the version notes record the licence, the notice it requires and the visibility. The installed version also gets a licence record (attribution on /api/models/{id}/versions): its licences with their URIs, the notice, where the copy comes from and whether the store holds LOV's copy unchanged. A vocabulary whose every licence allows only unaltered copies (no_derivatives: CC BY-ND, the OGC Document Notice) cannot then be copied into a draft or branch or otherwise edited (403). 503 when the corpus lacks the vocabulary — the image's corpus holds only vocabularies this platform may redistribute.",
                vec![],
                vec![
                    ("200", "Install outcome"),
                    ("404", "Unknown vocabulary"),
                    ("409", "Already installed"),
                    ("503", "Corpus unavailable"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/prefixes",
        vec![(
            M::Get,
            o(
                "Prefixes",
                "Search prefixes",
                "Ranked prefix search over the bundled prefix.cc + LOV snapshot (~3.7k prefixes) and platform-registered vocabularies.",
                vec![
                    qp("q", false, "Substring to match on labels/namespaces"),
                    qp("limit", false, "Max results (default 25, max 200)"),
                ],
                vec![("200", "Ranked prefix candidates")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/prefixes/all",
        vec![(
            M::Get,
            o(
                "Prefixes",
                "Export all prefixes",
                "Bulk export of every known prefix in json, jsonld, ttl, sparql, csv or txt.",
                vec![qp(
                    "format",
                    false,
                    "json | jsonld | ttl | sparql | csv | txt",
                )],
                vec![("200", "Prefix export")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/prefixes/context.jsonld",
        vec![(
            M::Get,
            o(
                "Prefixes",
                "JSON-LD context",
                "A JSON-LD @context with every known prefix mapping.",
                vec![],
                vec![("200", "JSON-LD context")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/prefixes/reverse",
        vec![(
            M::Get,
            o(
                "Prefixes",
                "Reverse lookup",
                "Namespace (or term IRI) → prefix, longest-namespace matching.",
                vec![qp("uri", true, "Namespace or term IRI")],
                vec![("200", "Resolved prefix"), ("404", "No registered prefix")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/prefixes/expand",
        vec![(
            M::Get,
            o(
                "Prefixes",
                "Expand CURIE",
                "foaf:name → http://xmlns.com/foaf/0.1/name.",
                vec![qp("curie", true, "CURIE to expand")],
                vec![("200", "Expansion"), ("404", "Unknown prefix")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/prefixes/shrink",
        vec![(
            M::Get,
            o(
                "Prefixes",
                "Shrink IRI",
                "http://xmlns.com/foaf/0.1/name → foaf:name (longest known namespace wins).",
                vec![qp("iri", true, "IRI to shrink")],
                vec![("200", "CURIE"), ("404", "No known namespace")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/prefixes/:label",
        vec![(
            M::Get,
            o(
                "Prefixes",
                "Look up prefix",
                "Forward lookup for one prefix label, or comma-separated multi-lookup (prefix.cc ergonomics).",
                vec![],
                vec![("200", "Resolved prefix"), ("404", "Unknown prefix")],
                false,
            ),
        )],
    );

    // ═══════════════════════════════════════════════════════════════════════
    // Model registry (OWL/RDFS ontologies and SKOS vocabularies)
    // ═══════════════════════════════════════════════════════════════════════
    // One unified registry. Each entry carries a `kind` (data-model | vocabulary)
    // and is dereferenced per-term via `/term` (SKOS concepts included).
    //
    // Entries and versions carry `attribution`: for the bundled vocabularies the
    // server seeds, the licence record of their content (ContentAttribution).

    /// A JSON response whose body is a registered component schema, or an
    /// array of it.
    fn json_response(desc: &str, schema: &str, array: bool) -> Response {
        let body: RefOr<Schema> = if array {
            ArrayBuilder::new()
                .items(Ref::from_schema_name(schema))
                .into()
        } else {
            Ref::from_schema_name(schema).into()
        };
        ResponseBuilder::new()
            .description(desc)
            .content(
                "application/json",
                ContentBuilder::new().schema(Some(body)).build(),
            )
            .build()
    }
    const ACTOR_NOTE: &str = "`created_by` (the account that registered the entry or made the \
        version) is null unless the caller is in OTS_ACTOR_VISIBILITY's audience (default \
        `writers`: accounts that may write the entry — its owning user, an administrator of the \
        owning organisation, an administrator). The entry's owner (`owner_type`, `owner_id`) is \
        always given.";
    const ATTRIBUTION_NOTE: &str = "`attribution` is the licence record of the content: for the \
        bundled standard vocabularies the server seeds (and drafts copied from them), their \
        licence(s) with URIs, copyright, the notice the licence requires, the source document's \
        status, the source, the changes, the bundled file's own header and a link to the full \
        notice (/vocab/NOTICE.md); null otherwise. It is registry metadata, never part of the \
        stored graph. `unchanged` is true only when the seeder checked that the stored triples \
        are the bundled file's; drafts, branches, merges, rebases and edited copies keep the \
        record with `unchanged: false`, and so does a version whose graph was written directly \
        (SPARQL Update, /sparql/batch, the Graph Store Protocol). A direct write into the graph \
        of a version whose record allows no altered copies is refused (403). A seed bundle's \
        model can carry a record too (`[data_models.license]`). An entry's record describes its \
        latest published version's content.";
    const PROFILE_NOTE: &str = "`sub_graph_profiles` lists the graphs of the version that are \
        requirement profiles (shapes that restate shapes of a base and say which of its \
        properties one use of the data needs), each as `{graph_iri, profile_of}` with the graphs \
        of its base; it is left out for a version without one, and `sub_graphs` is unchanged.";
    const NAMED_GRAPHS_NOTE: &str = "By default the sub-graphs are merged into one graph. With \
        `graphs=named` and a format that holds named graphs (`format=trig`, the default, or \
        `format=nquads`), each sub-graph is written as its own named graph, under the IRI the \
        version lists it by in `sub_graphs` (a version without sub-graphs: its own graph IRI), \
        so a base shapes graph and a requirement profile that state the same shape IRIs stay \
        apart; with another format it answers 400.";
    /// The query parameters of a version download.
    fn download_params() -> Vec<Parameter> {
        vec![
            qp(
                "graph",
                false,
                "Only the sub-graph(s) answering to this name or IRI (default: all)",
            ),
            qp(
                "format",
                false,
                "`trig` (default), `turtle`, `ntriples` or `nquads`",
            ),
            qp(
                "graphs",
                false,
                "`merged` (default): one graph. `named`: each sub-graph as its own named graph",
            ),
        ]
    }
    const DOWNLOAD_NOTE: &str = "For content with a licence record, `Link` headers name its \
        licence(s) (rel=license), source (rel=via) and full notice (rel=describedby), and the \
        body starts with the bundled file's header as `#` comments, then a line saying whether \
        the content is that file's triples, unchanged, or a copy that may have been modified. \
        Content whose licence allows no altered copies (IMBOR) gets the headers only; in its \
        entry only the checked, unchanged copy is served to callers who may not write the entry \
        (403 for any other version, here and on /diff, /merge/preview and /term), including a \
        copy the seeder kept aside (`{version}-kept-{n}`) when the stored copy differed from the \
        file.";
    // A write is refused to a caller who may not write the entry. Every way of
    // creating, changing or publishing content in an entry whose content
    // allows no altered copies (IMBOR) is refused to everyone.
    const WRITE_403: (&str, &str) = (
        "403",
        "The caller may not write the entry, or it holds content whose licence allows no \
         altered copies (IMBOR): no upload, edit, draft, branch, merge, rebase or publish",
    );
    const WRITER_403: (&str, &str) = ("403", "The caller may not write the entry");
    const ADMIN_403: (&str, &str) = ("403", "Admin access required");
    const PUBLISH_403: (&str, &str) = (
        "403",
        "Admin access required, or the entry holds content whose licence allows no altered \
         copies (IMBOR)",
    );

    for (tag, base, lookup, lookup_summary, lookup_desc) in [(
        "Models",
        "/api/models",
        "term",
        "Look up a term",
        "Resolve a class/property or SKOS concept within the model. For content with a licence \
         record, `Link` headers name its licence(s), source and full notice.",
    )] {
        mount(
            paths,
            base,
            vec![
                (
                    M::Get,
                    o(
                        tag,
                        &format!("List ({tag})"),
                        &format!("List registry entries visible to the caller. {ACTOR_NOTE} {ATTRIBUTION_NOTE}"),
                        vec![],
                        vec![],
                        false,
                    )
                    .response(
                        "200",
                        json_response("Array of entries", "DataModelResponse", true),
                    ),
                ),
                (
                    M::Post,
                    o(
                        tag,
                        &format!("Create ({tag})"),
                        "Create a new registry entry. Requires publisher rights.",
                        vec![],
                        vec![
                            ("201", "Created"),
                            ("401", "Authentication required"),
                            (
                                "403",
                                "Publisher rights required, or the caller may not create models \
                                 or may not act as the owner",
                            ),
                        ],
                        true,
                    ),
                ),
            ],
        );
        mount(
            paths,
            &format!("{base}/:id"),
            vec![
                (
                    M::Get,
                    o(
                        tag,
                        &format!("Get ({tag})"),
                        &format!("Registry entry details. {ACTOR_NOTE} {ATTRIBUTION_NOTE}"),
                        vec![],
                        vec![("404", "Not found")],
                        false,
                    )
                    .response("200", json_response("Entry", "DataModelResponse", false)),
                ),
                (
                    M::Patch,
                    o(
                        tag,
                        &format!("Update ({tag})"),
                        "Update entry metadata.",
                        vec![],
                        vec![
                            ("200", "Updated"),
                            ("401", "Authentication required"),
                            (
                                "403",
                                "The caller may not write the entry; changing its owner needs \
                                 an admin, making it public needs publisher rights",
                            ),
                        ],
                        true,
                    ),
                ),
                (
                    M::Delete,
                    o(
                        tag,
                        &format!("Delete ({tag})"),
                        "Delete the entry.",
                        vec![],
                        vec![
                            ("204", "Deleted"),
                            ("401", "Authentication required"),
                            ("403", "Super-admin access required"),
                        ],
                        true,
                    ),
                ),
            ],
        );
        mount(
            paths,
            &format!("{base}/:id/{lookup}"),
            vec![(
                M::Get,
                o(
                    tag,
                    lookup_summary,
                    lookup_desc,
                    vec![qp("iri", true, "Term/concept IRI")],
                    vec![("200", "Resolved entry"), ("404", "Not found")],
                    false,
                ),
            )],
        );
        mount(
            paths,
            &format!("{base}/:id/collaborators"),
            vec![(
                M::Get,
                o(
                    tag,
                    &format!("List collaborators ({tag})"),
                    "The accounts around the entry, as `{user_id, username, display_name, email, role, source}`: its owning user (`source` `owner`), the members of the owning organisation (`organisation`) and any other account that made a version (`draft`). The owning user is named to every reader. The organisation's members are listed to its members and to administrators only, as `/api/organisations/{id}/members` lists them. Who made a version is listed only for OTS_ACTOR_VISIBILITY's audience (default `writers`: accounts that may write the entry). `email` is null unless the caller is the owning user, a member of the owning organisation or an administrator.",
                    vec![],
                    vec![("200", "Array of collaborators")],
                    false,
                ),
            )],
        );
        mount(
            paths,
            &format!("{base}/:id/dependents"),
            vec![(
                M::Get,
                o(
                    tag,
                    &format!("List dependent datasets ({tag})"),
                    "The datasets that declare conformance to this entry, each with the version \
                     it is pinned to, the version in effect, whether a newer version has been \
                     published since (`update_available`) and its own latest published version. \
                     Only datasets the caller may read are listed; an entry the caller may not \
                     see answers 404.",
                    vec![],
                    vec![
                        ("200", "`{model_id, latest_published, datasets}`"),
                        ("404", "Not found or not visible"),
                    ],
                    false,
                ),
            )],
        );
        mount(
            paths,
            &format!("{base}/:id/branches"),
            vec![
                (
                    M::Get,
                    o(
                        tag,
                        &format!("List branches ({tag})"),
                        "Branches of the entry's history. A branch's `owner` (the account that made its tip) is null unless the caller is in OTS_ACTOR_VISIBILITY's audience (default `writers`: accounts that may write the entry).",
                        vec![],
                        vec![("200", "Array of branches")],
                        false,
                    ),
                ),
                (
                    M::Post,
                    o(
                        tag,
                        &format!("Create branch ({tag})"),
                        "Create a branch from a commit or head. It keeps the licence record \
                         of the version it copies.",
                        vec![],
                        vec![
                            ("201", "Created branch"),
                            ("401", "Authentication required"),
                            (
                                "403",
                                "Publisher access required, the caller may not write the \
                                 entry, or it holds content whose licence allows no altered \
                                 copies (IMBOR)",
                            ),
                        ],
                        true,
                    ),
                ),
            ],
        );
        mount(
            paths,
            &format!("{base}/:id/commits"),
            vec![(
                M::Get,
                o(
                    tag,
                    &format!("List commits ({tag})"),
                    "Commit history for the entry. `actor_iri`, `actor_username` and `actor_display_name` are present only for OTS_ACTOR_VISIBILITY's audience (default `writers`: accounts that may write the entry); messages, times and counts are every reader's.",
                    vec![],
                    vec![("200", "Array of commits")],
                    false,
                ),
            )],
        );
        mount(
            paths,
            &format!("{base}/:id/diff"),
            vec![(
                M::Get,
                o(
                    tag,
                    &format!("Diff ({tag})"),
                    "Triple-level diff between two commits/versions.",
                    vec![
                        qp("from", false, "Base commit/version"),
                        qp("to", false, "Target commit/version"),
                    ],
                    vec![("200", "Added/removed triples")],
                    false,
                ),
            )],
        );
        mount(
            paths,
            &format!("{base}/:id/merge"),
            vec![(
                M::Post,
                o(
                    tag,
                    &format!("Merge ({tag})"),
                    "Merge one version into another as a new draft, which carries the licence \
                     records of the versions it draws on. `from` and `into` must differ (400).",
                    vec![],
                    vec![
                        ("201", "Merged draft"),
                        ("400", "from and into are the same version"),
                        ("401", "Authentication required"),
                        WRITE_403,
                        ("409", "Merge conflict"),
                    ],
                    true,
                ),
            )],
        );
        mount(
            paths,
            &format!("{base}/:id/merge/preview"),
            vec![(
                M::Get,
                o(
                    tag,
                    &format!("Preview merge ({tag})"),
                    "Preview a branch merge, reporting conflicts.",
                    vec![
                        qp("from", true, "Source branch"),
                        qp("to", true, "Target branch"),
                    ],
                    vec![("200", "Merge preview")],
                    false,
                ),
            )],
        );
        mount(
            paths,
            &format!("{base}/:id/latest/data"),
            vec![(
                M::Get,
                o(
                    tag,
                    &format!("Download latest data ({tag})"),
                    &format!(
                        "RDF data of the latest published version. {NAMED_GRAPHS_NOTE} \
                         {DOWNLOAD_NOTE}"
                    ),
                    download_params(),
                    vec![
                        ("200", "RDF data"),
                        ("400", "`graphs=named` with a format without named graphs"),
                    ],
                    false,
                ),
            )],
        );
        mount(
            paths,
            &format!("{base}/:id/versions"),
            vec![
                (
                    M::Get,
                    o(
                        tag,
                        &format!("List versions ({tag})"),
                        &format!(
                            "Version snapshots of the entry. {ACTOR_NOTE} {ATTRIBUTION_NOTE} \
                             {PROFILE_NOTE}"
                        ),
                        vec![],
                        vec![],
                        false,
                    )
                    .response(
                        "200",
                        json_response("Array of versions", "DataModelVersionResponse", true),
                    ),
                ),
                (
                    M::Post,
                    o(
                        tag,
                        &format!("Create version ({tag})"),
                        "Snapshot the entry as a new version.",
                        vec![],
                        vec![
                            ("201", "Created version"),
                            ("401", "Authentication required"),
                            WRITE_403,
                        ],
                        true,
                    ),
                ),
            ],
        );
        mount(
            paths,
            &format!("{base}/:id/versions/:ver"),
            vec![
                (
                    M::Get,
                    o(
                        tag,
                        &format!("Get version ({tag})"),
                        &format!(
                            "Metadata for one version. {ACTOR_NOTE} {ATTRIBUTION_NOTE} \
                             {PROFILE_NOTE}"
                        ),
                        vec![],
                        vec![("404", "Not found")],
                        false,
                    )
                    .response(
                        "200",
                        json_response("Version metadata", "DataModelVersionResponse", false),
                    ),
                ),
                (
                    M::Patch,
                    o(
                        tag,
                        &format!("Update version ({tag})"),
                        "Edit a version's metadata.",
                        vec![],
                        vec![
                            ("200", "Updated"),
                            ("401", "Authentication required"),
                            WRITER_403,
                        ],
                        true,
                    ),
                ),
                (
                    M::Delete,
                    o(
                        tag,
                        &format!("Delete version ({tag})"),
                        "Delete one version: its graphs and its registry record, in one \
                         transaction (a graph another version record also names is kept). \
                         Admins, and publishers who may write the entry. A published version \
                         (or one with a published subgraph) answers 409 unless `force=true`. \
                         While datasets depend on the version (pinned to it, floating on it as \
                         the latest published one, or a dataset version that is not deprecated \
                         records it) the answer is 409 whatever `force` says, with `reasons`: \
                         each `{code, message}`, the dependents one listing the datasets the \
                         caller may read and counting the rest (`hidden_datasets`); \
                         `force_allowed` says whether repeating with `force=true` would \
                         succeed. Recorded on the entry's commit log and in the audit log.",
                        vec![qp(
                            "force",
                            false,
                            "Delete a published version too (never overrides dependents)",
                        )],
                        vec![
                            ("200", "Deleted: graphs dropped and kept, triples removed"),
                            ("401", "Authentication required"),
                            (
                                "403",
                                "Not an admin, or a publisher who may write the entry",
                            ),
                            ("404", "Entry or version not found"),
                            ("409", "Published (without force) or datasets depend on it"),
                        ],
                        true,
                    ),
                ),
            ],
        );
        mount(
            paths,
            &format!("{base}/:id/versions/:ver/data"),
            vec![
                (
                    M::Get,
                    o(
                        tag,
                        &format!("Download version data ({tag})"),
                        &format!(
                            "RDF data captured in this version. {NAMED_GRAPHS_NOTE} \
                             {DOWNLOAD_NOTE}"
                        ),
                        download_params(),
                        vec![
                            ("200", "RDF data"),
                            ("400", "`graphs=named` with a format without named graphs"),
                        ],
                        false,
                    ),
                ),
                (
                    M::Patch,
                    o(
                        tag,
                        &format!("Update version data ({tag})"),
                        "Replace the draft version's data. A licence record that called the \
                         content the bundled file, unchanged, then says it may have been \
                         modified.",
                        vec![],
                        vec![
                            ("200", "Updated"),
                            ("401", "Authentication required"),
                            WRITE_403,
                        ],
                        true,
                    ),
                ),
            ],
        );
        for (state, summary) in [
            ("draft", "Return version to draft"),
            ("stage", "Stage version"),
            ("publish", "Publish version"),
            ("deprecate", "Deprecate version"),
            ("rebase", "Rebase version"),
        ] {
            mount(
                paths,
                &format!("{base}/:id/versions/:ver/{state}"),
                vec![(
                    M::Post,
                    o(
                        tag,
                        &format!("{summary} ({tag})"),
                        &format!("Transition a version to the `{state}` lifecycle state."),
                        vec![],
                        vec![
                            ("200", "Transitioned"),
                            ("401", "Authentication required"),
                            match state {
                                "draft" | "rebase" => WRITE_403,
                                "stage" => WRITER_403,
                                "publish" => PUBLISH_403,
                                _ => ADMIN_403,
                            },
                        ],
                        true,
                    ),
                )],
            );
        }
        for state in ["stage", "publish", "deprecate"] {
            mount(paths, &format!("{base}/:id/versions/:ver/subgraph/{state}"), vec![
                (M::Post, o(tag, &format!("Subgraph {state} ({tag})"),
                    &format!("Apply the `{state}` transition to a single subgraph of the version rather than the whole entry."),
                    vec![], vec![("200", "Transitioned"), ("401", "Authentication required"), match state { "stage" => WRITER_403, "publish" => PUBLISH_403, _ => ADMIN_403 }], true)),
            ]);
        }
    }
    mount(
        paths,
        crate::data_models::vocab_files::NOTICE_PATH,
        vec![(
            M::Get,
            o(
                "Models",
                "Bundled vocabulary notice",
                "Attribution and licence texts of every bundled vocabulary the server seeds as a \
                 reference model, as plain text. Each licence record's notice_url links here.",
                vec![],
                vec![("200", "The notice (text/plain)")],
                false,
            ),
        )],
    );

    // ═══════════════════════════════════════════════════════════════════════
    // Search
    // ═══════════════════════════════════════════════════════════════════════
    mount(
        paths,
        "/api/text-search/reindex",
        vec![(
            M::Post,
            o(
                "Search",
                "Rebuild full-text index",
                "Rebuild the full-text search index over literals from the store, synchronously: `{indexed}` is the number of literals indexed. Admin only; the outcome is kept for `GET /api/text-search/status`.",
                vec![],
                vec![
                    ("200", "`{indexed}`"),
                    ("401", "Authentication required"),
                    ("403", "Admin role required"),
                    ("500", "The rebuild failed"),
                    ("503", "No full-text index on this server"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/text-search/status",
        vec![(
            M::Get,
            o(
                "Search",
                "Full-text index status",
                "`{available, documents, stale, substring_pushdown, reindexing, last_reindex}`: whether the index is open, how many literals it holds, whether writes are waiting to reach it, whether substring push-down is usable, whether a reindex is running, and the latest reindex this process ran (`started_at`, `finished_at`, `duration_ms`, `indexed` or `error`, `by`). Without an index: `{available: false, reason}`. Admin only.",
                vec![],
                vec![
                    ("200", "Index status"),
                    ("401", "Authentication required"),
                    ("403", "Admin role required"),
                ],
                true,
            ),
        )],
    );

    // ═══════════════════════════════════════════════════════════════════════
    // Auth
    // ═══════════════════════════════════════════════════════════════════════
    mount(
        paths,
        "/api/auth/register",
        vec![(
            M::Post,
            ob(
                "Auth",
                "Register",
                "Register a new user (email, username and password are validated; a verification link is emailed). The first registered user becomes super_admin.",
                vec![],
                ref_body(
                    "RegisterRequest",
                    json!({ "username": "alice", "email": "alice@example.org", "password": "s3cret-passphrase" }),
                ),
                vec![("201", "User created"), ("409", "Username taken")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/login",
        vec![(
            M::Post,
            ob(
                "Auth",
                "Login",
                "Authenticate and receive access + refresh tokens (also set as HttpOnly cookies). Accounts with two-factor enabled instead receive `{ mfa_required, mfa_token }` to redeem at /api/auth/2fa/verify.",
                vec![],
                ref_body(
                    "LoginRequest",
                    json!({ "username": "alice", "password": "s3cret-passphrase" }),
                ),
                vec![("200", "Auth tokens"), ("401", "Invalid credentials")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/refresh",
        vec![(
            M::Post,
            o(
                "Auth",
                "Refresh token",
                "Exchange a refresh token for a new token pair.",
                vec![],
                vec![("200", "New token pair"), ("401", "Invalid token")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/logout",
        vec![(
            M::Post,
            o(
                "Auth",
                "Logout",
                "Revoke the supplied refresh token (body `refresh_token`, else the cookie). \
                 For a SAML session the whole refresh-token family is revoked, and when the \
                 IdP has a Single Logout endpoint the answer carries `saml_logout_url`, \
                 where the browser goes next. Issued access tokens stay valid until they \
                 expire.",
                vec![],
                vec![
                    (
                        "200",
                        "Logged out here; `{saml_logout_url}` ends the IdP session",
                    ),
                    ("204", "Logged out"),
                ],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/me",
        vec![
            (
                M::Get,
                o(
                    "Auth",
                    "Current user",
                    "Profile of the authenticated user.",
                    vec![],
                    vec![("200", "User profile"), ("401", "Authentication required")],
                    true,
                ),
            ),
            (
                M::Put,
                ob(
                    "Auth",
                    "Update profile",
                    "Update the current user's profile fields.",
                    vec![],
                    ref_body(
                        "UpdateProfileRequest",
                        json!({ "username": "alice", "display_name": "Alice" }),
                    ),
                    vec![("200", "Updated user"), ("401", "Authentication required")],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/auth/change-password",
        vec![(
            M::Post,
            ob(
                "Auth",
                "Change password",
                "Change the current user's password.",
                vec![],
                ref_body(
                    "ChangePasswordRequest",
                    json!({ "current_password": "old-pass", "new_password": "new-stronger-pass" }),
                ),
                vec![
                    ("204", "Password changed"),
                    ("401", "Authentication required"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/features",
        vec![(
            M::Get,
            o(
                "Auth",
                "Auth capability flags",
                "Public flags the auth UI adapts to: whether account email is actually delivered (SMTP configured), whether verified email is required for password login, and whether self-registration is closed.",
                vec![],
                vec![("200", "Capability flags")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/forgot-password",
        vec![(
            M::Post,
            ob(
                "Auth",
                "Forgot password",
                "Start self-service password recovery. Always answers 200 with the same body (no account enumeration); when the identifier matches an active account, a single-use reset link (1h) is emailed.",
                vec![],
                ref_body(
                    "ForgotPasswordRequest",
                    json!({ "identifier": "alice" }),
                ),
                vec![("200", "Generic acknowledgement")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/forgot-username",
        vec![(
            M::Post,
            ob(
                "Auth",
                "Forgot username",
                "Email the username tied to an address. Always answers 200 with the same body (no account enumeration).",
                vec![],
                ref_body(
                    "ForgotUsernameRequest",
                    json!({ "email": "alice@example.org" }),
                ),
                vec![("200", "Generic acknowledgement")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/reset-password",
        vec![(
            M::Post,
            ob(
                "Auth",
                "Reset password",
                "Redeem an emailed reset token and set a new password. Revokes every existing session and marks the email verified (mailbox control was proven).",
                vec![],
                ref_body(
                    "ResetPasswordRequest",
                    json!({ "token": "…from the email link…", "new_password": "new-stronger-pass" }),
                ),
                vec![("204", "Password reset"), ("400", "Invalid or expired link")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/verify-email",
        vec![(
            M::Post,
            ob(
                "Auth",
                "Verify email",
                "Redeem an emailed confirmation link: first-time address verification or the confirmation step of an email change.",
                vec![],
                ref_body(
                    "VerifyEmailRequest",
                    json!({ "token": "…from the email link…" }),
                ),
                vec![("200", "Email verified"), ("400", "Invalid or expired link")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/verify-email/resend",
        vec![(
            M::Post,
            o(
                "Auth",
                "Resend verification email",
                "Mail a fresh confirmation link to the signed-in (unverified) account. Throttled per account.",
                vec![],
                vec![
                    ("202", "Sent"),
                    ("400", "Already verified"),
                    ("429", "Sent too recently"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/change-email",
        vec![(
            M::Post,
            ob(
                "Auth",
                "Change email",
                "Start an email change (requires the current password). With SMTP configured the new address only takes effect once its mailbox confirms the emailed link; without SMTP the change applies immediately but is marked unverified.",
                vec![],
                ref_body(
                    "ChangeEmailRequest",
                    json!({ "new_email": "alice@new.example.org", "password": "s3cret-passphrase" }),
                ),
                vec![
                    ("200", "Changed directly (no SMTP)"),
                    ("202", "Confirmation link sent"),
                    ("401", "Wrong password"),
                    ("409", "Email already in use"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/2fa/setup",
        vec![(
            M::Post,
            o(
                "Auth",
                "Begin 2FA enrollment",
                "Mint a TOTP shared secret and otpauth:// URI for the authenticator app. 2FA only activates after /api/auth/2fa/enable proves a correct code.",
                vec![],
                vec![("200", "Secret + otpauth URL"), ("409", "Already enabled")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/2fa/enable",
        vec![(
            M::Post,
            ob(
                "Auth",
                "Activate 2FA",
                "Confirm enrollment with a live TOTP code. Returns ten single-use recovery codes — shown exactly once.",
                vec![],
                ref_body("TotpEnableRequest", json!({ "code": "123456" })),
                vec![("200", "Recovery codes"), ("400", "Incorrect code")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/2fa/disable",
        vec![(
            M::Post,
            ob(
                "Auth",
                "Disable 2FA",
                "Turn two-factor off. Requires the current password AND a live TOTP code (or an unused recovery code).",
                vec![],
                ref_body(
                    "TotpDisableRequest",
                    json!({ "password": "s3cret-passphrase", "code": "123456" }),
                ),
                vec![("204", "Disabled"), ("401", "Wrong password or code")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/2fa/verify",
        vec![(
            M::Post,
            ob(
                "Auth",
                "Finish 2FA login",
                "Second step of a two-factor login: exchange the short-lived `mfa_token` from POST /api/auth/login plus a TOTP or recovery code for a session.",
                vec![],
                ref_body(
                    "MfaVerifyRequest",
                    json!({ "mfa_token": "…from login…", "code": "123456" }),
                ),
                vec![("200", "Auth tokens"), ("401", "Invalid code or expired login")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/passkeys",
        vec![(
            M::Get,
            o(
                "Auth",
                "List passkeys",
                "WebAuthn passkeys registered to the current account.",
                vec![],
                vec![("200", "Passkey list")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/passkeys/register/start",
        vec![(
            M::Post,
            o(
                "Auth",
                "Begin passkey registration",
                "Mint a WebAuthn creation challenge for the signed-in user. Pass the returned `options.publicKey` to `navigator.credentials.create()` and redeem the result at /api/auth/passkeys/register/finish within 5 minutes.",
                vec![],
                vec![("200", "challenge_id + creation options"), ("400", "Passkey limit reached")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/passkeys/register/finish",
        vec![(
            M::Post,
            ob(
                "Auth",
                "Finish passkey registration",
                "Verify the authenticator's response and store the new credential under the given name.",
                vec![],
                ref_body(
                    "RegisterFinishRequest",
                    json!({ "challenge_id": "…from register/start…", "name": "MacBook Touch ID", "credential": { "id": "…", "rawId": "…", "response": {}, "type": "public-key" } }),
                ),
                vec![
                    ("201", "Passkey registered"),
                    ("400", "Unknown/expired challenge or invalid attestation"),
                    ("409", "Credential already registered"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/passkeys/:credential_id",
        vec![(
            M::Delete,
            ob(
                "Auth",
                "Remove a passkey",
                "Delete one of the account's passkeys. Requires the current password — a hijacked session must not be able to strip credentials.",
                vec![],
                ref_body(
                    "DeletePasskeyRequest",
                    json!({ "password": "s3cret-passphrase" }),
                ),
                vec![
                    ("204", "Removed"),
                    ("401", "Wrong password"),
                    ("404", "No such passkey"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/passkeys/login/start",
        vec![(
            M::Post,
            o(
                "Auth",
                "Begin passkey login",
                "Mint a discoverable-credential WebAuthn challenge (no username needed). Pass the returned `options.publicKey` to `navigator.credentials.get()` and redeem at /api/auth/passkeys/login/finish.",
                vec![],
                vec![("200", "challenge_id + request options")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/passkeys/login/finish",
        vec![(
            M::Post,
            ob(
                "Auth",
                "Finish passkey login",
                "Verify the authenticator's assertion and receive the same access + refresh tokens (and HttpOnly cookies) as POST /api/auth/login.",
                vec![],
                ref_body(
                    "LoginFinishRequest",
                    json!({ "challenge_id": "…from login/start…", "credential": { "id": "…", "rawId": "…", "response": {}, "type": "public-key" } }),
                ),
                vec![("200", "Auth tokens"), ("401", "Invalid credentials")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/tokens",
        vec![
            (
                M::Get,
                o(
                    "Auth",
                    "List API tokens",
                    "API tokens belonging to the current user.",
                    vec![],
                    vec![
                        ("200", "Array of API tokens"),
                        ("401", "Authentication required"),
                    ],
                    true,
                ),
            ),
            (
                M::Post,
                ob(
                    "Auth",
                    "Create API token",
                    "Mint a new `ots_…` API token. The secret is shown only once.",
                    vec![],
                    ref_body(
                        "CreateApiTokenRequest",
                        json!({ "name": "CI pipeline", "scopes": ["sparql:read", "sparql:write"], "expires_in_days": 90 }),
                    ),
                    vec![
                        ("201", "Created token with secret"),
                        ("401", "Authentication required"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/auth/tokens/:token_id",
        vec![(
            M::Delete,
            o(
                "Auth",
                "Revoke API token",
                "Revoke one of the current user's API tokens.",
                vec![],
                vec![("204", "Revoked"), ("401", "Authentication required")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/account",
        vec![(
            M::Delete,
            ob(
                "Auth",
                "Deactivate account",
                "Deactivate (soft-delete) the current user's account.",
                vec![],
                ref_body(
                    "AccountActionRequest",
                    json!({ "password": "s3cret-passphrase" }),
                ),
                vec![
                    ("204", "Account deactivated"),
                    ("401", "Authentication required"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/account/purge",
        vec![(
            M::Post,
            ob(
                "Auth",
                "Purge account",
                "Permanently erase the current user's account and owned private data. The account's avatar and the files it uploaded are deleted from the object store first; if the store cannot delete one, the request answers `500` and nothing has changed. The commit trail and `full` statement provenance keep the account's IRI on its writes unless OTS_PURGE_ATTRIBUTION is `deleted-user`, which then attributes them to the shared `Deleted user` agent (`{base}/users/deleted`) and answers `500`, leaving the account in place, if that fails.",
                vec![],
                ref_body(
                    "AccountActionRequest",
                    json!({ "password": "s3cret-passphrase" }),
                ),
                vec![
                    ("204", "Account purged"),
                    ("401", "Authentication required"),
                    (
                        "500",
                        "The history attribution or a stored file could not be changed; the account was not erased",
                    ),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/oauth/providers",
        vec![(
            M::Get,
            o(
                "Auth",
                "List SSO providers",
                "Configured OAuth2/OIDC sign-in providers.",
                vec![],
                vec![("200", "Array of providers")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/oauth/:slug/authorize",
        vec![(
            M::Get,
            o(
                "Auth",
                "Begin OAuth login",
                "Redirect to the provider's authorization endpoint.",
                vec![],
                vec![("302", "Redirect to provider")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/oauth/:slug/callback",
        vec![(
            M::Get,
            o(
                "Auth",
                "OAuth callback",
                "Provider redirect target; exchanges the code and establishes a session.",
                vec![
                    qp("code", false, "Authorization code"),
                    qp("state", false, "Opaque state"),
                ],
                vec![("302", "Redirect to app with session")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/saml/:slug/login",
        vec![(
            M::Get,
            o(
                "Auth",
                "Start SAML sign-in",
                "SP-initiated SAML sign-in: redirects to the IdP's SSO URL with an \
                 AuthnRequest and binds the attempt to the browser (`saml_state` cookie).",
                vec![],
                vec![
                    ("307", "Redirect to the IdP"),
                    ("404", "No SAML provider a sign-in can start from"),
                ],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/saml/:slug/metadata",
        vec![(
            M::Get,
            o(
                "Auth",
                "SAML SP metadata",
                "Service-provider SAML metadata of an active provider: our entity ID (by \
                 default this URL), the ACS and Single Logout endpoints, the signing and \
                 encryption keys, the NameID format and the contact.",
                vec![],
                vec![
                    ("200", "SAML metadata (application/samlmetadata+xml)"),
                    ("404", "No active SAML provider with this slug"),
                ],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/saml/:slug/acs",
        vec![(
            M::Post,
            o(
                "Auth",
                "SAML assertion consumer",
                "SAML ACS endpoint (HTTP-POST). Accepts a response signed with SHA-256 or \
                 stronger, plain or with an encrypted assertion, that answers the AuthnRequest \
                 this browser started, once, and redirects to the app with a session. \
                 IdP-initiated responses only when the provider allows them, each assertion once.",
                vec![],
                vec![
                    ("303", "Redirect to /oauth/callback with the session tokens"),
                    ("400", "Bad or missing state binding"),
                    ("401", "Response rejected (the reason is in the audit log)"),
                ],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/auth/saml/:slug/slo",
        vec![
            (
                M::Get,
                o(
                    "Auth",
                    "SAML Single Logout (redirect)",
                    "HTTP-Redirect binding. A signed LogoutRequest from the IdP revokes the \
                     named subject's sessions and answers with a signed LogoutResponse; a \
                     LogoutResponse to our request lands the browser on the app.",
                    vec![],
                    vec![
                        ("303", "To the IdP with our LogoutResponse, or to the app"),
                        ("400", "LogoutRequest refused"),
                    ],
                    false,
                ),
            ),
            (
                M::Post,
                o(
                    "Auth",
                    "SAML Single Logout (POST)",
                    "HTTP-POST binding of the same exchange; the message must carry an XML signature.",
                    vec![],
                    vec![
                        ("303", "To the IdP with our LogoutResponse, or to the app"),
                        ("400", "LogoutRequest refused"),
                    ],
                    false,
                ),
            ),
        ],
    );

    mount(paths, "/api/me/dataset-usage", vec![
        (M::Get, o("Auth", "My dataset usage",
            "The caller's own dataset usage, per dataset (count, last used), most used first. Only the caller's activity.",
            vec![], vec![("200", "Array of usage rows"), ("401", "Authentication required")], true)),
    ]);
    mount(paths, "/.well-known/openid-configuration", vec![
        (M::Get, o("OIDC Provider", "OpenID Provider discovery",
            "OpenID Connect discovery document of the built-in provider: issuer, endpoints, supported scopes, grant types and PKCE methods. See docs/oidc-provider.md.",
            vec![], vec![("200", "Discovery document")], false)),
    ]);
    mount(
        paths,
        "/oauth/jwks",
        vec![(
            M::Get,
            o(
                "OIDC Provider",
                "JSON Web Key Set",
                "The public keys that verify ID tokens and access tokens the provider issues.",
                vec![],
                vec![("200", "JWKS")],
                false,
            ),
        )],
    );
    mount(paths, "/oauth/token", vec![
        (M::Post, o("OIDC Provider", "Token endpoint",
            "RFC 6749 token endpoint, form-encoded: `grant_type=authorization_code` (with `code`, `redirect_uri`, `client_id`, and `code_verifier` for PKCE or `client_secret` for a confidential client) or `grant_type=refresh_token`. Rate-limited.",
            vec![], vec![("200", "`{access_token, token_type, expires_in, id_token, refresh_token}`"), ("400", "OAuth error (`invalid_grant`, `invalid_client`, …)")], false)),
    ]);
    mount(paths, "/oauth/userinfo", vec![
        (M::Get, o("OIDC Provider", "UserInfo",
            "Standard claims for the user of a provider-issued access token, sent as `Authorization: Bearer <access_token>`.",
            vec![], vec![("200", "Claims"), ("401", "Missing or invalid access token")], false)),
    ]);
    mount(paths, "/oauth/logout", vec![
        (M::Get, o("OIDC Provider", "End session",
            "The `end_session_endpoint`: ends the store's own browser session, then redirects to `post_logout_redirect_uri` when it is on a registered client's origin (echoing `state`), else to the sign-in page.",
            vec![qp("client_id", false, "Client id"),
                 qp("post_logout_redirect_uri", false, "Where to send the browser afterwards"),
                 qp("state", false, "Echoed back on the redirect"),
                 qp("id_token_hint", false, "Accepted and ignored")],
            vec![("302", "Redirect"), ("400", "Invalid redirect")], false)),
    ]);

    // ═══════════════════════════════════════════════════════════════════════
    // Users
    // ═══════════════════════════════════════════════════════════════════════
    mount(
        paths,
        "/api/users",
        vec![(
            M::Get,
            o(
                "Users",
                "List users",
                "Directory of users (authenticated callers).",
                vec![qp("search", false, "Filter by username/email")],
                vec![
                    ("200", "Array of users"),
                    ("401", "Authentication required"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/users/public",
        vec![(
            M::Get,
            o(
                "Users",
                "List public users",
                "Minimal public user directory (id, username, avatar), scoped to the users the caller can already see: the owners of the datasets it may read, the members of its organisations, and itself. An admin sees every account.",
                vec![],
                vec![("200", "Array of public users")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/users/:user_id",
        vec![
            (
                M::Get,
                o(
                    "Users",
                    "Get user",
                    "Public profile of a user.",
                    vec![],
                    vec![
                        ("200", "User"),
                        ("404", "Not found"),
                        ("401", "Authentication required"),
                    ],
                    true,
                ),
            ),
            (
                M::Delete,
                o(
                    "Users",
                    "Delete user",
                    "Permanently erase a user (admin only; the legacy route, which takes an active account). Erases what `POST /api/admin/users/{user_id}/purge` erases, after applying the effects of a deactivation, and answers `500`, erasing nothing, under the same conditions.",
                    vec![],
                    vec![
                        ("204", "Deleted"),
                        ("401", "Authentication required"),
                        ("403", "Admin role required"),
                        (
                            "500",
                            "The history attribution or a stored file could not be changed; the account was not erased",
                        ),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/users/:user_id/avatar",
        vec![(
            M::Get,
            o(
                "Users",
                "Get user avatar",
                "A user's avatar image.",
                vec![],
                vec![("200", "Image bytes"), ("404", "No avatar")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/users/me/avatar",
        vec![(
            M::Put,
            o(
                "Users",
                "Upload my avatar",
                "Upload the current user's avatar (multipart/form-data).",
                vec![],
                vec![("204", "Avatar stored"), ("401", "Authentication required")],
                true,
            ),
        )],
    );

    // ═══════════════════════════════════════════════════════════════════════
    // Organisations
    // ═══════════════════════════════════════════════════════════════════════
    mount(
        paths,
        "/api/organisations",
        vec![
            (
                M::Get,
                o(
                    "Organisations",
                    "List organisations",
                    "All organisations (filtered by visibility/membership).",
                    vec![],
                    vec![("200", "Array of organisations")],
                    false,
                ),
            ),
            (
                M::Post,
                ob(
                    "Organisations",
                    "Create organisation",
                    "Create an organisation; the caller becomes its admin.",
                    vec![],
                    ref_body(
                        "CreateOrgRequest",
                        json!({ "name": "Example Organization", "slug": "example-organization", "description": "Example library and publisher" }),
                    ),
                    vec![
                        ("201", "Created organisation"),
                        ("401", "Authentication required"),
                        ("409", "Slug taken"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/organisations/:org_id",
        vec![
            (
                M::Get,
                o(
                    "Organisations",
                    "Get organisation",
                    "Organisation details.",
                    vec![],
                    vec![("200", "Organisation"), ("404", "Not found")],
                    false,
                ),
            ),
            (
                M::Put,
                ob(
                    "Organisations",
                    "Update organisation",
                    "Update organisation metadata and contact details.",
                    vec![],
                    ref_body(
                        "UpdateOrgRequest",
                        json!({
                            "name": "Example Organization", "homepage": "https://example.org",
                            "contact_email": "info@example.org", "org_type": "FormalOrganization"
                        }),
                    ),
                    vec![("200", "Updated"), ("401", "Authentication required")],
                    true,
                ),
            ),
            (
                M::Delete,
                o(
                    "Organisations",
                    "Delete organisation",
                    "Delete the organisation.",
                    vec![],
                    vec![("204", "Deleted"), ("401", "Authentication required")],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/organisations/:org_id/members",
        vec![
            (
                M::Get,
                o(
                    "Organisations",
                    "List members",
                    "Members of the organisation and their roles.",
                    vec![],
                    vec![
                        ("200", "Array of members"),
                        ("401", "Authentication required"),
                    ],
                    true,
                ),
            ),
            (
                M::Post,
                ob(
                    "Organisations",
                    "Add member",
                    "Add a user to the organisation with a role.",
                    vec![],
                    ref_body(
                        "AddMemberRequest",
                        json!({ "user_id": "usr_123", "role": "editor" }),
                    ),
                    vec![("201", "Member added"), ("401", "Authentication required")],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/organisations/:org_id/members/:user_id",
        vec![
            (
                M::Put,
                o(
                    "Organisations",
                    "Update member role",
                    "Change a member's role within the organisation.",
                    vec![],
                    vec![("200", "Updated"), ("401", "Authentication required")],
                    true,
                ),
            ),
            (
                M::Delete,
                o(
                    "Organisations",
                    "Remove member",
                    "Remove a member from the organisation.",
                    vec![],
                    vec![("204", "Removed"), ("401", "Authentication required")],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/organisations/:org_id/groups",
        vec![
            (
                M::Get,
                o(
                    "Organisations",
                    "List groups",
                    "Groups within the organisation.",
                    vec![],
                    vec![
                        ("200", "Array of groups"),
                        ("401", "Authentication required"),
                    ],
                    true,
                ),
            ),
            (
                M::Post,
                ob(
                    "Organisations",
                    "Create group",
                    "Create a group within the organisation.",
                    vec![],
                    ref_body("CreateGroupRequest", json!({ "name": "GIS team" })),
                    vec![("201", "Created group"), ("401", "Authentication required")],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/organisations/:org_id/groups/:group_id",
        vec![
            (
                M::Get,
                o(
                    "Organisations",
                    "Get group",
                    "Group details.",
                    vec![],
                    vec![("200", "Group"), ("404", "Not found")],
                    true,
                ),
            ),
            (
                M::Put,
                ob(
                    "Organisations",
                    "Update group",
                    "Rename or re-parent the group.",
                    vec![],
                    ref_body("UpdateGroupRequest", json!({ "name": "GIS team" })),
                    vec![("200", "Updated"), ("401", "Authentication required")],
                    true,
                ),
            ),
            (
                M::Delete,
                o(
                    "Organisations",
                    "Delete group",
                    "Delete the group.",
                    vec![],
                    vec![("204", "Deleted"), ("401", "Authentication required")],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/organisations/:org_id/groups/:group_id/members",
        vec![
            (
                M::Get,
                o(
                    "Organisations",
                    "List group members",
                    "Members of the group.",
                    vec![],
                    vec![
                        ("200", "Array of members"),
                        ("401", "Authentication required"),
                    ],
                    true,
                ),
            ),
            (
                M::Post,
                ob(
                    "Organisations",
                    "Add group member",
                    "Add a user to the group.",
                    vec![],
                    ref_body(
                        "AddMemberRequest",
                        json!({ "user_id": "usr_123", "role": "member" }),
                    ),
                    vec![("201", "Member added"), ("401", "Authentication required")],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/organisations/:org_id/groups/:group_id/members/:user_id",
        vec![(
            M::Delete,
            o(
                "Organisations",
                "Remove group member",
                "Remove a user from the group.",
                vec![],
                vec![("204", "Removed"), ("401", "Authentication required")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/organisations/:org_id/image",
        vec![
            (
                M::Get,
                o(
                    "Organisations",
                    "Get organisation image",
                    "Organisation logo image.",
                    vec![],
                    vec![("200", "Image bytes"), ("404", "No image")],
                    false,
                ),
            ),
            (
                M::Put,
                o(
                    "Organisations",
                    "Upload organisation image",
                    "Upload an organisation logo (multipart/form-data).",
                    vec![],
                    vec![("204", "Image stored"), ("401", "Authentication required")],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/organisations/:org_id/banner",
        vec![
            (
                M::Get,
                o(
                    "Organisations",
                    "Get organisation banner",
                    "Organisation banner image.",
                    vec![],
                    vec![("200", "Image bytes"), ("404", "No banner")],
                    false,
                ),
            ),
            (
                M::Put,
                o(
                    "Organisations",
                    "Upload organisation banner",
                    "Upload an organisation banner (multipart/form-data).",
                    vec![],
                    vec![("204", "Banner stored"), ("401", "Authentication required")],
                    true,
                ),
            ),
        ],
    );

    // ═══════════════════════════════════════════════════════════════════════
    // Admin
    // ═══════════════════════════════════════════════════════════════════════
    mount(
        paths,
        "/api/admin/users",
        vec![
            (
                M::Get,
                o(
                    "Admin",
                    "List users (admin)",
                    "Paginated user list with optional search.",
                    vec![
                        qp("page", false, "Page number"),
                        qp("limit", false, "Page size"),
                        qp("search", false, "Search term"),
                    ],
                    vec![
                        ("200", "Paginated user list"),
                        ("403", "Admin role required"),
                    ],
                    true,
                ),
            ),
            (
                M::Post,
                ob(
                    "Admin",
                    "Create user (admin)",
                    "Create a user account with a role.",
                    vec![],
                    ref_body(
                        "AdminCreateUserRequest",
                        json!({ "username": "bob", "email": "bob@example.org", "password": "init-pass", "role": "user", "can_publish": true }),
                    ),
                    vec![("201", "Created user"), ("403", "Admin role required")],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/admin/users/:user_id",
        vec![
            (
                M::Get,
                o(
                    "Admin",
                    "Get user (admin)",
                    "Full user details.",
                    vec![],
                    vec![("200", "User"), ("403", "Admin role required")],
                    true,
                ),
            ),
            (
                M::Put,
                ob(
                    "Admin",
                    "Update user (admin)",
                    "Update a user's role, status or publish rights.",
                    vec![],
                    ref_body(
                        "AdminUpdateUserRequest",
                        json!({ "role": "user", "is_active": true, "can_publish": false }),
                    ),
                    vec![("200", "Updated user"), ("403", "Admin role required")],
                    true,
                ),
            ),
            (
                M::Delete,
                o(
                    "Admin",
                    "Deactivate user (admin)",
                    "Deactivate a user account.",
                    vec![],
                    vec![("204", "Deactivated"), ("403", "Admin role required")],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/admin/users/:user_id/identities",
        vec![(
            M::Get,
            o(
                "Admin",
                "List user SSO identities",
                "Linked OAuth/SAML identities for the user.",
                vec![],
                vec![
                    ("200", "Array of identities"),
                    ("403", "Admin role required"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/admin/users/:user_id/purge",
        vec![(
            M::Post,
            o(
                "Admin",
                "Purge user (admin)",
                "Permanently erase a user and their owned private data. The account's avatar and the files it uploaded are deleted from the object store first; if the store cannot delete one, the request answers `500` and nothing has changed. The commit trail and `full` statement provenance keep the account's IRI on its writes unless OTS_PURGE_ATTRIBUTION is `deleted-user`, which then attributes them to the shared `Deleted user` agent (`{base}/users/deleted`) and answers `500`, leaving the account in place, if that fails.",
                vec![],
                vec![
                    ("204", "Purged"),
                    ("403", "Admin role required"),
                    (
                        "500",
                        "The history attribution or a stored file could not be changed; the account was not erased",
                    ),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/admin/users/:user_id/reset-password",
        vec![(
            M::Post,
            ob(
                "Admin",
                "Reset password (admin)",
                "Set a new password for a user.",
                vec![],
                ref_body(
                    "AdminResetPasswordRequest",
                    json!({ "new_password": "temp-reset-pass" }),
                ),
                vec![("204", "Password reset"), ("403", "Admin role required")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/admin/telemetry",
        vec![(
            M::Get,
            o(
                "Admin",
                "Workload telemetry",
                "Which exit of the query path answers (result cache, count index, mirror shards, full copy, engine) with latency percentiles split by the analytical bit; SHACL runs by path, data source and duration; the inter-write gap histogram. Fixed-size rings since start, nothing persisted — the inputs to the analytical-layer decision. See docs/performance.md.",
                vec![],
                vec![
                    ("200", "Telemetry summary"),
                    ("401", "Authentication required"),
                    ("403", "Admin role required"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/admin/changes",
        vec![(
            M::Get,
            o(
                "Admin",
                "Change log rows",
                "Rows of the per-quad change log with a sequence number above `after`, in commit order: one row per graph per write with its extent (`full` carries the added and removed quads as N-Quads, `counts` only the exact counts, `unknown` says the graph changed), the count after the write, origin, kind, actor and commit. `graph` narrows to one graph plus the store-scoped rows every reader must see. Returns `epoch`, `rows` and `next_after` (pass it back as `after`), and how far retention has deleted rows: `max_deleted_seq`, and `max_deleted_ephemeral_seq` for the rows of version snapshot and restore staging graphs, which go after a day whatever cursors exist. A reader whose `after` is below either was not given every write. Admins only. See docs/versioning.md.",
                vec![
                    qp("after", false, "Return rows with seq above this (default 0)."),
                    qp("limit", false, "Rows per page, 1-5000 (default 500)."),
                    qp("graph", false, "Only this graph's rows, plus store-scoped rows."),
                    qp("wait_ms", false, "Long-poll: when no row is above `after`, hold the request up to this many milliseconds (at most 30000) for one to land, then answer."),
                ],
                vec![
                    ("200", "Rows in commit order"),
                    ("401", "Authentication required"),
                    ("403", "Admin role required"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/admin/changes/status",
        vec![(
            M::Get,
            o(
                "Admin",
                "Change log status",
                "Whether capture is on, the epoch, the next sequence number, row counts by state, the oldest and newest sequence numbers, the live cursors, the scan and payload caps and the retention window.",
                vec![],
                vec![
                    ("200", "Status"),
                    ("401", "Authentication required"),
                    ("403", "Admin role required"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/admin/changes/cursors/:name",
        vec![
            (
                M::Put,
                ob(
                    "Admin",
                    "Set a change-log cursor",
                    "Bookmark a consumer's position (the last sequence number it applied). Retention keeps every row above the lowest live cursor; a cursor expires after OTS_CURSOR_TTL_DAYS without an update.",
                    vec![],
                    json_body(
                        ObjectBuilder::new()
                            .property("seq", ObjectBuilder::new().schema_type(Type::Integer))
                            .required("seq"),
                        json!({ "seq": 42 }),
                    ),
                    vec![
                        ("200", "The cursor"),
                        ("400", "Invalid name or seq beyond the log"),
                        ("401", "Authentication required"),
                        ("403", "Admin role required"),
                    ],
                    true,
                ),
            ),
            (
                M::Delete,
                o(
                    "Admin",
                    "Delete a change-log cursor",
                    "Drop a consumer's bookmark; retention no longer waits for it.",
                    vec![],
                    vec![
                        ("204", "Deleted"),
                        ("401", "Authentication required"),
                        ("403", "Admin role required"),
                        ("404", "No such cursor"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/admin/changes/stats",
        vec![(
            M::Get,
            o(
                "Admin",
                "Change log statistics",
                "Size accounting for the change log and the delta versions built on it: rows and payload bytes per dataset, live builds of delta versions and the quads they hold, checkpoints and deltas per dataset, rows of graphs no dataset holds, store-scoped rows, and the pins and cursors holding retention back, with their owners.",
                vec![],
                vec![
                    ("200", "Statistics"),
                    ("401", "Authentication required"),
                    ("403", "Admin role required"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/admin/versions/sweep",
        vec![(
            M::Post,
            o(
                "Admin",
                "Sweep orphaned versions",
                "Purge what deleted datasets and interrupted operations left behind: every version of a dataset that no longer exists (graphs, registry records, change-log pins), version graphs no registry record names, pins of versions the registry no longer holds, builds of delta versions past their time-to-live, and the SHACL Studio bindings of a dataset that no longer exists (its own, and those of graphs in its namespace that hold no data and no dataset holds).",
                vec![],
                vec![
                    ("200", "`{purged_datasets, orphan_graphs_dropped, pins_released, builds_dropped, bindings_removed}`"),
                    ("401", "Authentication required"),
                    ("403", "Admin role required"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/changes",
        vec![(
            M::Get,
            o(
                "Versions",
                "The dataset's change feed",
                "Change-log rows of the dataset's graphs the caller may read (plus store-scoped rows, which bound every chain) above `since`, in commit order, without their quads. Rows of its statement-provenance graphs are listed and served to callers who can write the dataset only. Returns `enabled`, `epoch`, `rows` and `next` (pass it back as `since`). A row's `actor_iri` is null unless the caller is in OTS_ACTOR_VISIBILITY's audience (default `writers`: accounts that may write the dataset). Empty while change capture is off. See docs/versioning.md, \"The dataset's change feed\".",
                vec![
                    qp("since", false, "Return rows with seq above this (default 0)."),
                    qp("limit", false, "Rows per page, 1-5000 (default 500)."),
                    qp("wait_ms", false, "Long-poll up to this many milliseconds (at most 30000) when nothing is new."),
                ],
                vec![("200", "Rows in commit order"), ("404", "Dataset not found")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/changes/:seq",
        vec![(
            M::Get,
            o(
                "Versions",
                "One change as an RDF Patch",
                "The change as `application/rdf-patch`: its removed quads as `D` lines, its added ones as `A`, with `H seq`, `H epoch`, `H dataset` and `H commit`. A patch holds quads the graph may no longer hold, so it is served to OTS_CHANGE_PATCH_ACCESS's audience: `writers` by default (accounts that may write the dataset), `signed-in` (any account that may read it) or `readers` (anonymous readers of a public dataset too).",
                vec![],
                vec![
                    ("200", "The patch"),
                    ("401", "Authentication required (unless OTS_CHANGE_PATCH_ACCESS is `readers`)"),
                    ("403", "Not in OTS_CHANGE_PATCH_ACCESS's audience"),
                    ("404", "Not a change of this dataset, or not readable"),
                    ("409", "The row carries no quads (`extent` counts or unknown)"),
                    ("410", "Retention removed the change"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/changes/:seq/inverse",
        vec![(
            M::Get,
            o(
                "Versions",
                "The patch that undoes one change",
                "The inverse of the change's patch: `A` and `D` swapped, lines reversed, `H prev` naming the forward patch. Served to OTS_CHANGE_PATCH_ACCESS's audience, like the patch itself.",
                vec![],
                vec![
                    ("200", "The patch"),
                    ("401", "Authentication required (unless OTS_CHANGE_PATCH_ACCESS is `readers`)"),
                    ("403", "Not in OTS_CHANGE_PATCH_ACCESS's audience"),
                    ("404", "Not a change of this dataset, or not readable"),
                    ("409", "The row carries no quads"),
                    ("410", "Retention removed the change"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/changes/cursors/:name",
        vec![
            (
                M::Put,
                ob(
                    "Versions",
                    "Set a feed cursor",
                    "Keep a consumer's position in the dataset's change feed (the last seq it applied). It pins retention until it expires (OTS_CURSOR_TTL_DAYS, refreshed by every PUT); it belongs to whoever set it. Because it holds rows back from the sweep, only an account OTS_CHANGE_PATCH_ACCESS serves patches to may set one (default `writers`: accounts that may write the dataset).",
                    vec![],
                    json_body(
                        ObjectBuilder::new()
                            .property("seq", ObjectBuilder::new().schema_type(Type::Integer))
                            .required("seq"),
                        json!({ "seq": 42 }),
                    ),
                    vec![
                        ("200", "The cursor"),
                        ("400", "Invalid name or seq beyond the log"),
                        ("401", "Authentication required"),
                        ("403", "Someone else's cursor, or not in OTS_CHANGE_PATCH_ACCESS's audience"),
                        ("409", "Change capture is off"),
                    ],
                    true,
                ),
            ),
            (
                M::Delete,
                o(
                    "Versions",
                    "Delete a feed cursor",
                    "Drop a cursor; its owner or an admin, whatever OTS_CHANGE_PATCH_ACCESS says.",
                    vec![],
                    vec![
                        ("204", "Deleted"),
                        ("401", "Authentication required"),
                        ("403", "Someone else's cursor"),
                        ("404", "No such cursor"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/settings",
        vec![
            (
                M::Get,
                o(
                    "Versions",
                    "Dataset settings",
                    "The dataset's opt-ins: `skolem` (blank nodes imported into its graphs become content-derived Skolem IRIs) and `provenance` (`off`, `minimal`, `full`: statement-level provenance in `urn:ots:statement-provenance:{id}`, and for the dataset's private graphs in the private graph `urn:ots:statement-provenance:{id}:private`; it needs change capture).",
                    vec![],
                    vec![("200", "The settings"), ("404", "Dataset not found")],
                    false,
                ),
            ),
            (
                M::Put,
                ob(
                    "Versions",
                    "Change dataset settings",
                    "Set `skolem` and/or `provenance`; a field left out keeps its value. Dataset writers only.",
                    vec![],
                    json_body(
                        ObjectBuilder::new()
                            .property("skolem", ObjectBuilder::new().schema_type(Type::Boolean))
                            .property("provenance", ObjectBuilder::new().schema_type(Type::String)),
                        json!({ "provenance": "minimal" }),
                    ),
                    vec![
                        ("200", "The settings"),
                        ("401", "Authentication required"),
                        ("403", "Write access required"),
                        ("404", "Dataset not found"),
                    ],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/datasets/:dataset_id/patch",
        vec![(
            M::Post,
            ob(
                "Versions",
                "Apply an RDF Patch",
                "Apply an RDF Patch (`application/rdf-patch`) to the dataset, atomically, as one commit recorded in the change log: `A` / `D` quads must name a registered graph (triples go to the registered graph `?graph=` names, else 400), `H base-digest` makes the apply conditional on the set hash of the graphs the rows name (412), the SHACL write gates run over each touched graph's future contents (422 with the report), blank nodes name the store's own nodes, RDF 1.2 triple terms `<<( s p o )>>` are accepted as objects, and `PA` / `PD` rows change the dataset's prefix table. The repair layer's `?if-base-commit=` / `?if-base-sequence=` preconditions apply (409). Not journaled in the dataset's patch log; append to `…/log` for that. Response: `{applied, id, aborted, transactions, added, removed, graphs, seq}` — `added` / `removed` are the net change, `seq` the write's last change-log sequence number when the log recorded it.",
                vec![],
                RequestBodyBuilder::new()
                    .required(Some(Required::True))
                    .content(
                        "application/rdf-patch",
                        ContentBuilder::new()
                            .schema(Some(ObjectBuilder::new().schema_type(Type::String)))
                            .example(Some(json!(
                                "TX .\nD <http://e/s> <http://e/p> \"old\" <urn:g> .\nA <http://e/s> <http://e/p> \"new\" <urn:g> .\nTC ."
                            )))
                            .build(),
                    )
                    .build(),
                vec![
                    ("200", "Applied (or `applied: false` for TA / no rows)"),
                    ("400", "Invalid patch, or a graph the dataset does not hold"),
                    ("401", "Authentication required"),
                    ("403", "Write access required"),
                    ("409", "An `if-base-*` precondition does not hold"),
                    ("412", "H base-digest does not match the graphs"),
                    ("415", "Not an RDF Patch"),
                    ("422", "A SHACL write gate refused it"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/replication/status",
        vec![(
            M::Get,
            o(
                "Replication",
                "Replication status",
                "This node's replication role (`none`, `leader`, `follower`), temperature (`cold`, `warm`, `hot`), scope, and — on a follower — the leader epoch it adopted, the last sequence number it applied, the leader's newest sequence number and the lag in rows, the last catch-up time and error, and `healthy`. Public, beside /livez. See docs/operations.md (Replication).",
                vec![],
                vec![("200", "Replication status")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/replication/manifest",
        vec![(
            M::Get,
            o(
                "Replication",
                "Replication manifest",
                "What a follower needs to start or resynchronise: the leader's change-log epoch and newest sequence number, whether capture is on, every graph the store holds (`null` is the default graph) and each dataset's graphs. Admins only.",
                vec![],
                vec![
                    ("200", "Manifest"),
                    ("401", "Authentication required"),
                    ("403", "Admin role required"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/replication/identity",
        vec![(
            M::Get,
            o(
                "Replication",
                "Identity database snapshot",
                "The identity database (users, organisations, datasets, tokens, rules), whole, as a consistent SQLite file (`application/vnd.sqlite3`) taken with the online backup API. A follower fetches it when the manifest's `identity_version` moves and applies it in place. Admins only.",
                vec![],
                vec![
                    ("200", "The database as SQLite file bytes"),
                    ("401", "Authentication required"),
                    ("403", "Admin role required"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/admin/acl/endpoints",
        vec![
            (
                M::Get,
                o(
                    "Admin",
                    "List endpoint ACL rules",
                    "Endpoint-level access-control rules.",
                    vec![],
                    vec![("200", "Array of rules"), ("403", "Admin role required")],
                    true,
                ),
            ),
            (
                M::Post,
                o(
                    "Admin",
                    "Create endpoint ACL rule",
                    "Add an endpoint-level access rule.",
                    vec![],
                    vec![("201", "Created"), ("403", "Admin role required")],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/admin/acl/endpoints/:id",
        vec![
            (
                M::Put,
                o(
                    "Admin",
                    "Update endpoint ACL rule",
                    "Update an endpoint ACL rule.",
                    vec![],
                    vec![("200", "Updated"), ("403", "Admin role required")],
                    true,
                ),
            ),
            (
                M::Delete,
                o(
                    "Admin",
                    "Delete endpoint ACL rule",
                    "Delete an endpoint ACL rule.",
                    vec![],
                    vec![("204", "Deleted"), ("403", "Admin role required")],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/admin/acl/graphs",
        vec![
            (
                M::Get,
                o(
                    "Admin",
                    "List graph ACL rules",
                    "Graph-level access-control rules.",
                    vec![],
                    vec![("200", "Array of rules"), ("403", "Admin role required")],
                    true,
                ),
            ),
            (
                M::Post,
                o(
                    "Admin",
                    "Create graph ACL rule",
                    "Add a graph-level access rule.",
                    vec![],
                    vec![("201", "Created"), ("403", "Admin role required")],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/admin/acl/graphs/:id",
        vec![(
            M::Delete,
            o(
                "Admin",
                "Delete graph ACL rule",
                "Delete a graph ACL rule.",
                vec![],
                vec![("204", "Deleted"), ("403", "Admin role required")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/admin/acl/triples",
        vec![
            (
                M::Get,
                o(
                    "Admin",
                    "List triple ACL rules",
                    "Triple-pattern access-control rules.",
                    vec![],
                    vec![("200", "Array of rules"), ("403", "Admin role required")],
                    true,
                ),
            ),
            (
                M::Post,
                o(
                    "Admin",
                    "Create triple ACL rule",
                    "Add a triple-pattern access rule.",
                    vec![],
                    vec![("201", "Created"), ("403", "Admin role required")],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/admin/acl/triples/:id",
        vec![(
            M::Delete,
            o(
                "Admin",
                "Delete triple ACL rule",
                "Delete a triple-pattern ACL rule.",
                vec![],
                vec![("204", "Deleted"), ("403", "Admin role required")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/admin/audit",
        vec![(
            M::Get,
            o(
                "Admin",
                "Audit log",
                "Paginated security/audit event log.",
                vec![
                    qp("page", false, "Page number"),
                    qp("limit", false, "Page size"),
                    qp("action", false, "Filter by action"),
                ],
                vec![("200", "Audit events"), ("403", "Admin role required")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/admin/audit/export",
        vec![(
            M::Get,
            o(
                "Admin",
                "Export audit log",
                "Export the audit log (CSV/JSON).",
                vec![],
                vec![("200", "Audit export"), ("403", "Admin role required")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/admin/backup",
        vec![
            (
                M::Get,
                o(
                    "Admin",
                    "List backups",
                    "The backups in the backup directory, newest first: `[{id, created_at, software_version, rdf_path, rdf_sha256, rdf_quad_count, sqlite_path, sqlite_sha256, encrypted, changes_path?, changes_sha256?, changes_seq?}]`. The `changes_*` fields describe the change log, when the store keeps one (`changes_seq` is the change-log sequence number the RDF dump holds exactly); a backup made before 0.8.1 has none. super_admin only.",
                    vec![],
                    vec![("200", "Array of backups"), ("403", "super_admin role required"), ("503", "Backups are not configured")],
                    true,
                ),
            ),
            (
                M::Post,
                o(
                    "Admin",
                    "Create backup",
                    "Take a backup now (the RDF store as gzipped N-Quads, the change log when the store keeps one, and the identity DB, with SHA-256 checksums; age-encrypted when `OTS_BACKUP_ENCRYPTION_ENABLED=true`). With `OTS_BACKUP_S3_ENABLED=true` and object storage configured it is also copied to S3, as scheduled backups are: `s3` is `{uploaded, error?}`, or null when S3 is off. Returns the manifest plus `s3`. super_admin only.",
                    vec![],
                    vec![("200", "The new backup's manifest and `s3`"), ("403", "super_admin role required"), ("500", "The backup failed"), ("503", "Backups are not configured")],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/admin/backup/:id/verify",
        vec![(
            M::Post,
            o(
                "Admin",
                "Verify backup",
                "Recompute the SHA-256 of a backup's files and compare them with its manifest: `{id, verified}`. super_admin only.",
                vec![],
                vec![
                    ("200", "Verification result"),
                    ("403", "super_admin role required"),
                    ("503", "Backups are not configured"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/admin/backup/status",
        vec![(
            M::Get,
            o(
                "Admin",
                "Backup status",
                "`{configured, dir, retention, encrypted, decrypt_identity_configured, schedule_secs, count, latest, s3: {enabled, object_store_configured, last_upload}, pending_restore, last_restore}`. Without a backup subsystem: `{configured: false, s3}`. super_admin only.",
                vec![],
                vec![("200", "Backup status"), ("403", "super_admin role required")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/admin/backup/:id/restore",
        vec![(
            M::Post,
            o(
                "Admin",
                "Stage a restore",
                "Stage a restore of backup `id` for the next start: a restore replaces the identity DB the running server holds open, so it runs when the server restarts, before anything is opened (as `--restore` does). The checksums are verified now, and an encrypted backup is refused unless `OTS_BACKUP_DECRYPTION_IDENTITY_PATH` is set. Staging another backup replaces the earlier choice. The outcome is reported by `GET /api/admin/backup/status` (`last_restore`) after the restart. super_admin only.",
                vec![],
                vec![
                    ("200", "`{id, requested_by, requested_at}`"),
                    ("403", "super_admin role required"),
                    ("422", "No such backup, a checksum mismatch, or an encrypted backup without a decryption identity"),
                    ("503", "Backups are not configured"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/admin/backup/restore",
        vec![(
            M::Delete,
            o(
                "Admin",
                "Cancel a staged restore",
                "Withdraw the restore staged for the next start. super_admin only.",
                vec![],
                vec![
                    ("204", "Cancelled"),
                    ("403", "super_admin role required"),
                    ("404", "No restore is staged"),
                    ("503", "Backups are not configured"),
                ],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/admin/oauth/providers",
        vec![
            (
                M::Get,
                o(
                    "Admin",
                    "List SSO providers (admin)",
                    "All configured OAuth/SAML providers, including secrets metadata.",
                    vec![],
                    vec![
                        ("200", "Array of providers"),
                        ("403", "Admin role required"),
                    ],
                    true,
                ),
            ),
            (
                M::Post,
                o(
                    "Admin",
                    "Create SSO provider",
                    "Configure a new OAuth/SAML provider.",
                    vec![],
                    vec![("201", "Created"), ("403", "Admin role required")],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/admin/oauth/providers/:id",
        vec![
            (
                M::Get,
                o(
                    "Admin",
                    "Get SSO provider",
                    "Configuration of one provider.",
                    vec![],
                    vec![("200", "Provider"), ("403", "Admin role required")],
                    true,
                ),
            ),
            (
                M::Put,
                o(
                    "Admin",
                    "Update SSO provider",
                    "Update a provider's configuration.",
                    vec![],
                    vec![("200", "Updated"), ("403", "Admin role required")],
                    true,
                ),
            ),
            (
                M::Delete,
                o(
                    "Admin",
                    "Delete SSO provider",
                    "Delete a provider configuration.",
                    vec![],
                    vec![("204", "Deleted"), ("403", "Admin role required")],
                    true,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/api/admin/oauth/saml-metadata",
        vec![(
            M::Post,
            o(
                "Admin",
                "Read SAML IdP metadata",
                "Read IdP metadata from `{url}` (https, no redirects) or `{xml}` and return the \
                 entity ID, SSO and SLO URLs and every signing certificate, to fill in a provider.",
                vec![],
                vec![("200", "IdP fields"), ("400", "Not usable IdP metadata")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/admin/oauth/providers/:id/saml",
        vec![(
            M::Get,
            o(
                "Admin",
                "SAML provider overview",
                "Our entity ID, metadata, ACS and SLO URLs, our SP keys and the IdP certificates.",
                vec![],
                vec![("200", "Overview"), ("404", "No such SAML provider")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/admin/oauth/providers/:id/saml/metadata",
        vec![(
            M::Get,
            o(
                "Admin",
                "SAML SP metadata (admin)",
                "The SP metadata, also for a provider that is not active yet.",
                vec![],
                vec![("200", "SAML metadata"), ("404", "No such SAML provider")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/admin/oauth/providers/:id/saml/keys",
        vec![(
            M::Post,
            o(
                "Admin",
                "Add SAML SP key",
                "Generate a key pair, or import `{private_key, certificate}` (the key as a \
                 secret reference, or PEM outside production). The first key signs; later \
                 ones are published and decrypt until activated.",
                vec![],
                vec![("201", "Key added"), ("400", "Unusable key or certificate")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/admin/oauth/providers/:id/saml/keys/:kid/activate",
        vec![(
            M::Post,
            o(
                "Admin",
                "Activate SAML SP key",
                "Make this key the one that signs (key rollover).",
                vec![],
                vec![("204", "Activated"), ("404", "No such key")],
                true,
            ),
        )],
    );
    mount(
        paths,
        "/api/admin/oauth/providers/:id/saml/keys/:kid",
        vec![(
            M::Delete,
            o(
                "Admin",
                "Delete SAML SP key",
                "Retire a key that no longer signs.",
                vec![],
                vec![
                    ("204", "Deleted"),
                    ("404", "No such key"),
                    ("409", "The current key cannot be deleted"),
                ],
                true,
            ),
        )],
    );

    mount(paths, "/api/admin/dataset-usage", vec![
        (M::Get, o("Admin", "Dataset usage across users",
            "Dataset usage aggregated over every user. Private activity data: super_admin only.",
            vec![qp("since", false, "Only usage after this timestamp"), qp("limit", false, "Max rows")],
            vec![("200", "Array of usage rows"), ("401", "Authentication required"), ("403", "super_admin required")], true)),
    ]);
    mount(paths, "/api/admin/config", vec![
        (M::Get, o("Admin", "Effective configuration",
            "Every setting the server reads, with its effective value, its default, its kind and where the value came from (`cli`, `env`, `file`, `profile` or `default`). Secret values are redacted; a secret given as a reference (`env:`, `file:`, `vault:`) shows the reference.",
            vec![], vec![("200", "The profile and every setting"), ("401", "Authentication required"), ("403", "Admin role required")], true)),
    ]);
    mount(paths, "/api/admin/settings", vec![
        (M::Get, o("Admin", "Runtime settings",
            "The settings an administrator can change without a restart (self-registration, guest capabilities, embed framing, AI budgets, OIDC token policies), each with its effective value, the configured value it overrides (environment, profile or default) and whether an override is set.",
            vec![], vec![("200", "The runtime settings"), ("401", "Authentication required"), ("403", "Admin role required")], true)),
    ]);
    mount(paths, "/api/admin/settings/:name", vec![
        (M::Put, ob("Admin", "Change a runtime setting",
            "Override a runtime setting, validated exactly as its environment variable would be, or remove the override with `{\"value\": null}` so the configured value applies again. Audit-logged as `setting_changed`.",
            vec![pp("name")], json_body(ObjectBuilder::new()
                .property("value", ObjectBuilder::new().schema_type(Type::String).description(Some("The new value; null removes the override."))),
                json!({"value": "false"})),
            vec![("200", "The setting after the change"), ("400", "The value does not validate"), ("401", "Authentication required"), ("403", "Admin role required"), ("404", "No runtime setting of that name")], true)),
    ]);
    mount(paths, "/api/admin/settings/guest-registration", vec![
        (M::Get, o("Admin", "Guest registration setting",
            "Whether guest self-registration is on, with the current guest counts.",
            vec![], vec![("200", "Setting and counts"), ("401", "Authentication required"), ("403", "Admin role required")], true)),
        (M::Put, ob("Admin", "Turn guest registration on or off",
            "Turning it off deactivates every active guest account; turning it back on reactivates exactly those. Guests an admin deactivated one by one are left alone.",
            vec![], json_body(ObjectBuilder::new()
                .property("enabled", ObjectBuilder::new().schema_type(Type::Boolean))
                .required("enabled"),
                json!({"enabled": false})),
            vec![("200", "The new setting"), ("401", "Authentication required"), ("403", "Admin role required")], true)),
    ]);
    mount(paths, "/api/admin/oauth-clients", vec![
        (M::Get, o("Admin", "List OIDC clients",
            "Every relying-party client registered with the built-in OIDC provider. Secrets never leave the server; only `has_secret` is reported.",
            vec![], vec![("200", "Array of clients"), ("401", "Authentication required"), ("403", "Admin role required")], true)),
        (M::Post, ob("Admin", "Create or update an OIDC client",
            "Register a client app or update one by `client_id`. A public client uses PKCE; a confidential one (`public: false`) also needs a `secret`, which is kept when omitted on update.",
            vec![], json_body(ObjectBuilder::new()
                .property("client_id", ObjectBuilder::new().schema_type(Type::String))
                .property("name", ObjectBuilder::new().schema_type(Type::String))
                .property("redirect_uris", ArrayBuilder::new().items(ObjectBuilder::new().schema_type(Type::String)))
                .property("public", ObjectBuilder::new().schema_type(Type::Boolean).description(Some("Default true.")))
                .property("secret", ObjectBuilder::new().schema_type(Type::String))
                .required("client_id").required("name").required("redirect_uris"),
                json!({"client_id": "viewer", "name": "Viewer app", "redirect_uris": ["https://viewer.example.org/callback"], "public": true})),
            vec![("200", "The saved client"), ("400", "Invalid client"), ("401", "Authentication required"), ("403", "Admin role required")], true)),
    ]);
    mount(
        paths,
        "/api/admin/oauth-clients/:client_id",
        vec![(
            M::Delete,
            o(
                "Admin",
                "Delete an OIDC client",
                "Remove the client and revoke its outstanding refresh tokens.",
                vec![],
                vec![
                    ("200", "`{deleted}`"),
                    ("401", "Authentication required"),
                    ("403", "Admin role required"),
                    ("404", "No such client"),
                ],
                true,
            ),
        )],
    );
    mount(paths, "/api/admin/prefixes", vec![
        (M::Get, o("Admin", "List prefix overrides",
            "The prefixes this deployment has decided on, which win over the platform overlay, installed bundles and the community snapshot.",
            vec![], vec![("200", "Array of overrides"), ("401", "Authentication required"), ("403", "Admin role required")], true)),
        (M::Post, ob("Admin", "Claim a prefix",
            "Claim a shorthand for a namespace. A label that already has an override is refused with 409 and what it resolves to now; use PUT to repoint it.",
            vec![], json_body(ObjectBuilder::new()
                .property("label", ObjectBuilder::new().schema_type(Type::String))
                .property("namespace", ObjectBuilder::new().schema_type(Type::String))
                .required("label").required("namespace"),
                json!({"label": "ex", "namespace": "https://example.org/ns#"})),
            vec![("201", "Created"), ("400", "Invalid label or namespace"), ("401", "Authentication required"), ("403", "Admin role required"), ("409", "Label already overridden")], true)),
    ]);
    mount(paths, "/api/admin/prefixes/:label", vec![
        (M::Put, ob("Admin", "Set or repoint a prefix",
            "Set the namespace of a shorthand. 201 when new, 200 when it repointed one.",
            vec![], json_body(ObjectBuilder::new()
                .property("namespace", ObjectBuilder::new().schema_type(Type::String))
                .required("namespace"),
                json!({"namespace": "https://example.org/ns#"})),
            vec![("200", "Repointed"), ("201", "Created"), ("400", "Invalid label or namespace"), ("401", "Authentication required"), ("403", "Admin role required")], true)),
        (M::Delete, o("Admin", "Drop a prefix override",
            "Drop this deployment's override. The prefix falls back to the platform overlay, an installed bundle's seeds or the community snapshot.",
            vec![], vec![("204", "Dropped"), ("401", "Authentication required"), ("403", "Admin role required"), ("404", "No override for this label")], true)),
    ]);

    // ═══════════════════════════════════════════════════════════════════════
    // LLM
    // ═══════════════════════════════════════════════════════════════════════
    mount(paths, "/api/llm/sparql", vec![
        (M::Post, o("LLM", "Natural language to SPARQL", "Translate a natural-language question into a SPARQL query via the configured LLM gateway.",
            vec![], vec![("200", "Generated SPARQL"), ("503", "LLM gateway unavailable")], false)),
    ]);
    mount(
        paths,
        "/api/llm/health",
        vec![(
            M::Get,
            o(
                "LLM",
                "LLM health",
                "Reachability of the LLM gateway, whether OTS_LLM_GATEWAY_URL is configured (unset: the AI features are off and nothing is probed), why an unreachable gateway failed, whether this caller may use AI at all, the request budgets (0 = refused, null = unlimited), and per AI feature (chat, sparql, shacl) the configured model and whether the gateway's /v1/models list serves it (listed: true/false, or null when there is no list to judge by). Makes no request beyond the gateway probe.",
                vec![],
                vec![("200", "{ gateway, configured, reachable, unreachable_reason, available_to_caller, rate_limit_per_min, rate_limit_anon_per_min, detail, chat_model, context_tokens, services: [{ id, model, listed }], … }")],
                false,
            ),
        )],
    );
    mount(paths, "/api/llm/feedback", vec![
        (M::Post, o("LLM", "Submit LLM feedback", "Record approve/edit/reject feedback on a generated query to improve future suggestions.",
            vec![], vec![("204", "Feedback recorded")], false)),
    ]);
    mount(paths, "/api/llm/chat", vec![
        (M::Post, o("LLM", "Spark chat (buffered)", "One grounded chat turn against the caller's accessible platform state; may run scoped read-only SPARQL rounds. Guarded (rate limit, size caps, injection screen) and logged for admins.",
            vec![], vec![("200", "{ answer, model, queries[], … }"), ("400", "Guard rejected the request"), ("429", "Per-user AI rate limit")], false)),
    ]);
    mount(paths, "/api/llm/chat/stream", vec![
        (M::Post, o("LLM", "Spark chat (SSE stream)", "The same grounded chat turn streamed as server-sent events: status/delta/query/query_result events, terminated by done (full response) or error.",
            vec![], vec![("200", "text/event-stream"), ("400", "Guard rejected the request"), ("429", "Per-user AI rate limit")], false)),
    ]);
    mount(
        paths,
        "/api/llm/shacl",
        vec![(
            M::Post,
            o(
                "LLM",
                "SHACL assistant",
                "Draft, explain or improve SHACL shapes via the configured LLM gateway.",
                vec![],
                vec![("200", "{ turtle | explanation }")],
                false,
            ),
        )],
    );
    mount(paths, "/api/llm/conversations", vec![
        (M::Get, o("LLM", "List chat conversations", "The caller's saved Spark conversations, newest first.",
            vec![], vec![("200", "{ conversations[] }"), ("401", "Authentication required")], true)),
        (M::Post, o("LLM", "Create chat conversation", "Start a saved conversation; the title derives from the first message when empty.",
            vec![], vec![("200", "Conversation"), ("401", "Authentication required")], true)),
    ]);
    mount(paths, "/api/llm/conversations/:id", vec![
        (M::Get, o("LLM", "Get chat conversation", "All messages of one owned conversation, including each turn's retrieval trail.",
            vec![], vec![("200", "{ id, messages[] }"), ("404", "Not found / not owned")], true)),
        (M::Patch, o("LLM", "Rename chat conversation", "Set the conversation title.",
            vec![], vec![("200", "Renamed"), ("404", "Not found / not owned")], true)),
        (M::Delete, o("LLM", "Delete chat conversation", "Delete the conversation and its messages.",
            vec![], vec![("200", "Deleted"), ("404", "Not found / not owned")], true)),
    ]);
    mount(paths, "/api/llm/conversations/:id/messages", vec![
        (M::Post, o("LLM", "Append chat message", "Append one finished turn message (user or assistant, with optional queries trail) to an owned conversation.",
            vec![], vec![("200", "Appended"), ("404", "Not found / not owned")], true)),
    ]);
    mount(paths, "/api/llm/memory", vec![
        (M::Get, o("LLM", "Get chat memory", "The caller's standing Spark preferences and whether they are applied.",
            vec![], vec![("200", "{ instructions, enabled }")], true)),
        (M::Put, o("LLM", "Set chat memory", "Save standing preferences injected into the Spark system prompt. Screened against prompt-injection phrasing.",
            vec![], vec![("200", "Saved"), ("400", "Too long or injection-like")], true)),
    ]);
    mount(paths, "/api/admin/llm/requests", vec![
        (M::Get, o("Admin", "LLM request log", "Admin telemetry for every LLM-backed request: outcome, latency, time-to-first-token, sizes and guard flags. Filter by status, endpoint, user_id, since.",
            vec![], vec![("200", "{ requests[] }"), ("403", "Admin role required")], true)),
    ]);
    mount(
        paths,
        "/api/admin/llm/stats",
        vec![(
            M::Get,
            o(
                "Admin",
                "LLM request stats",
                "24h aggregates (by status, average latency/TTFT) and 7-day top users.",
                vec![],
                vec![("200", "Aggregates"), ("403", "Admin role required")],
                true,
            ),
        )],
    );

    // ═══════════════════════════════════════════════════════════════════════
    // Geo, 3D Tiles and OGC API – Features
    // ═══════════════════════════════════════════════════════════════════════
    mount(paths, "/api/datasets/:dataset_id/viewer-feed", vec![
        (M::Get, o("Geo", "Viewer feed",
            "Per-element geometry, reprojected to EPSG:4326/3857, plus references to 3D model files (glTF, IFC, …), resolved from the BOT/OMG/FOG/GeoSPARQL layering. Feeds the map and 3D viewers. Anonymous for a public dataset.",
            vec![qp("root", false, "Restrict to this object IRI and the elements it directly contains"),
                 qp("located", false, "`true` for coordinate-bearing elements only (the 2D map's subset)"),
                 qp("lang", false, "Preferred label language")],
            vec![("200", "Feed JSON"), ("403", "Access denied"), ("404", "Dataset not found")], false)),
    ]);
    mount(paths, "/api/datasets/:dataset_id/geo-stats", vec![
        (M::Get, o("Geo", "Geo capability of a dataset",
            "Whether the dataset has mappable coordinates, loadable 3D models and volumetric geometry: the cheap probe the UI uses to offer a map or 3D view.",
            vec![], vec![("200", "Capability flags"), ("403", "Access denied"), ("404", "Dataset not found")], false)),
    ]);
    mount(paths, "/api/geo-stats", vec![
        (M::Get, o("Geo", "Geo capability across datasets",
            "The same capability flags OR-aggregated over several datasets in one probe. Datasets the caller cannot read, or that do not exist, are skipped.",
            vec![qp("datasets", false, "Comma-separated dataset ids")],
            vec![("200", "Capability flags")], false)),
    ]);
    mount(paths, "/api/datasets/:dataset_id/3dtiles/tileset.json", vec![
        (M::Get, o("Geo", "3D Tiles tileset",
            "A 3D Tiles 1.1 tileset with one root tile whose content is `content.glb` below. Needs the `geometry3d` feature. Anonymous for a public dataset.",
            vec![], vec![("200", "tileset.json"), ("403", "Access denied"), ("404", "Dataset not found")], false)),
    ]);
    mount(paths, "/api/datasets/:dataset_id/3dtiles/content.glb", vec![
        (M::Get, o("Geo", "3D Tiles content",
            "Binary glTF (GLB) with the dataset's building meshes, carrying EXT_mesh_features and EXT_structural_metadata: each feature's `iri` property is the RDF subject, so a picked feature leads back to SPARQL. Needs the `geometry3d` feature.",
            vec![], vec![("200", "GLB (model/gltf-binary)"), ("403", "Access denied"), ("404", "Dataset not found")], false)),
    ]);
    mount(paths, "/api/ogc", vec![
        (M::Get, o("OGC API Features", "Landing page",
            "OGC API – Features landing page with links to the conformance declaration and the collections. Also served at `/api/ogc/`.",
            vec![], vec![("200", "Landing page JSON")], false)),
    ]);
    mount(
        paths,
        "/api/ogc/conformance",
        vec![(
            M::Get,
            o(
                "OGC API Features",
                "Conformance declaration",
                "The conformance classes implemented: Core, OpenAPI 3.0 and GeoJSON.",
                vec![],
                vec![("200", "`{conformsTo: [...]}`")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/ogc/collections",
        vec![(
            M::Get,
            o(
                "OGC API Features",
                "Collections",
                "One collection per dataset the caller can read that carries geometry.",
                vec![],
                vec![("200", "Collections JSON")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/api/ogc/collections/:collectionId",
        vec![(
            M::Get,
            o(
                "OGC API Features",
                "Collection",
                "One collection (a dataset id) with its extent and links.",
                vec![],
                vec![
                    ("200", "Collection JSON"),
                    ("403", "Access denied"),
                    ("404", "Unknown collection"),
                ],
                false,
            ),
        )],
    );
    mount(paths, "/api/ogc/collections/:collectionId/items", vec![
        (M::Get, o("OGC API Features", "Features",
            "The collection's features as a GeoJSON FeatureCollection (`application/geo+json`) in WGS84; each feature's `id` is its RDF subject IRI.",
            vec![qp("bbox", false, "`minx,miny,maxx,maxy` in WGS84 lon/lat"),
                 qp("limit", false, "Page size (default 100, max 1000)"),
                 qp("offset", false, "Paging offset")],
            vec![("200", "GeoJSON FeatureCollection"), ("400", "Invalid bbox"), ("403", "Access denied"), ("404", "Unknown collection")], false)),
    ]);
    mount(
        paths,
        "/api/ogc/collections/:collectionId/items/:featureId",
        vec![(
            M::Get,
            o(
                "OGC API Features",
                "Feature",
                "One feature as GeoJSON.",
                vec![],
                vec![
                    ("200", "GeoJSON Feature"),
                    ("403", "Access denied"),
                    (
                        "404",
                        "Unknown feature or collection, or a feature without geometry",
                    ),
                ],
                false,
            ),
        )],
    );

    // ═══════════════════════════════════════════════════════════════════════
    // Linked Data
    // ═══════════════════════════════════════════════════════════════════════
    mount(
        paths,
        "/.well-known/void",
        vec![(
            M::Get,
            o(
                "Linked Data",
                "VoID/DCAT description",
                "Machine-readable dataset description in VoID/DCAT, scoped to the caller: the datasets they may access, and of those the graphs they may read. A dataset validated on write `dct:conformsTo` its shapes graph, unless that is a private graph the caller may not read.",
                vec![],
                vec![("200", "Description (text/turtle)")],
                false,
            ),
        )],
    );
    mount(
        paths,
        "/:org_id/.well-known/void",
        vec![(
            M::Get,
            o(
                "Linked Data",
                "Organisation VoID/DCAT",
                "VoID/DCAT description scoped to one organisation, and to the caller as `/.well-known/void` is.",
                vec![],
                vec![("200", "Description (text/turtle)")],
                false,
            ),
        )],
    );
    mount(paths, "/resource/*path", vec![
        (M::Get, o("Linked Data", "Dereference IRI", "Content-negotiated IRI dereference: RDF Accept types return a CONSTRUCT description; text/html redirects to the SPA view.",
            vec![qp("format", false, "Override format: turtle, jsonld, ntriples, rdfxml")],
            vec![("200", "RDF description"), ("303", "Redirect to SPA view")], false)),
    ]);

    // ═══════════════════════════════════════════════════════════════════════
    // LDP (Linked Data Platform)
    // ═══════════════════════════════════════════════════════════════════════
    mount(
        paths,
        "/ldp/",
        vec![
            (
                M::Get,
                o(
                    "LDP",
                    "Read root container",
                    "Read the root LDP container listing.",
                    vec![],
                    vec![("200", "Container representation")],
                    false,
                ),
            ),
            (
                M::Post,
                o(
                    "LDP",
                    "Create in root container",
                    "Create a new LDP resource in the root container.",
                    vec![],
                    vec![
                        ("201", "Created (Location header)"),
                        ("401", "Authentication required"),
                    ],
                    true,
                ),
            ),
            (
                M::Put,
                o(
                    "LDP",
                    "Replace root container",
                    "Replace the root container's own triples; behaves like PUT on any container.",
                    vec![],
                    vec![("204", "Replaced"), ("401", "Authentication required")],
                    true,
                ),
            ),
            (
                M::Patch,
                o(
                    "LDP",
                    "Patch root container",
                    "Modify the root container (SPARQL Update patch).",
                    vec![],
                    vec![("204", "Patched"), ("401", "Authentication required")],
                    true,
                ),
            ),
            (
                M::Delete,
                o(
                    "LDP",
                    "Delete root container",
                    "Remove the root container's own triples, like a DELETE on any container; its members are not touched.",
                    vec![],
                    vec![("204", "Deleted"), ("401", "Authentication required")],
                    true,
                ),
            ),
            (
                M::Head,
                o(
                    "LDP",
                    "Headers of the root container",
                    "Same as GET without a body: `ETag`, `Link` and `WAC-Allow`.",
                    vec![],
                    vec![("200", "Headers only"), ("404", "Not found")],
                    false,
                ),
            ),
            (
                M::Options,
                o(
                    "LDP",
                    "Options of the root container",
                    "Advertises `Allow`, `Accept-Post`, `Accept-Patch` and `Link`.",
                    vec![],
                    vec![("200", "Headers only")],
                    false,
                ),
            ),
        ],
    );
    mount(
        paths,
        "/ldp/*path",
        vec![
            (
                M::Get,
                o(
                    "LDP",
                    "Read LDP resource",
                    "Read an LDP container or RDF/non-RDF resource.",
                    vec![],
                    vec![("200", "Resource representation"), ("404", "Not found")],
                    false,
                ),
            ),
            (
                M::Post,
                o(
                    "LDP",
                    "Create LDP resource",
                    "Create a resource inside the addressed container.",
                    vec![],
                    vec![
                        ("201", "Created (Location header)"),
                        ("401", "Authentication required"),
                    ],
                    true,
                ),
            ),
            (
                M::Put,
                o(
                    "LDP",
                    "Replace LDP resource",
                    "Create or replace the addressed resource.",
                    vec![],
                    vec![("204", "Replaced"), ("401", "Authentication required")],
                    true,
                ),
            ),
            (
                M::Patch,
                o(
                    "LDP",
                    "Patch LDP resource",
                    "Modify the resource (e.g. SPARQL Update patch).",
                    vec![],
                    vec![("204", "Patched"), ("401", "Authentication required")],
                    true,
                ),
            ),
            (
                M::Delete,
                o(
                    "LDP",
                    "Delete LDP resource",
                    "Delete the addressed resource.",
                    vec![],
                    vec![("204", "Deleted"), ("401", "Authentication required")],
                    true,
                ),
            ),
            (
                M::Head,
                o(
                    "LDP",
                    "Headers of an LDP resource",
                    "Same as GET without a body: `ETag`, `Link` and `WAC-Allow`.",
                    vec![],
                    vec![("200", "Headers only"), ("404", "Not found")],
                    false,
                ),
            ),
            (
                M::Options,
                o(
                    "LDP",
                    "Options of an LDP resource",
                    "Advertises `Allow`, `Accept-Post`, `Accept-Patch` and `Link`.",
                    vec![],
                    vec![("200", "Headers only")],
                    false,
                ),
            ),
        ],
    );
    mount(paths, "/ldp/constraints", vec![
        (M::Get, o("LDP", "LDP server constraints",
            "The document every LDP response's `Link: rel=\"http://www.w3.org/ns/ldp#constrainedBy\"` points at: authentication, Web Access Control, accepted media types and reserved names. A static segment, so no LDP resource can be called `constraints`.",
            vec![], vec![("200", "Constraints (text/markdown)")], false)),
    ]);

    spec
}

/// Build a spec tailored to the caller, hiding operations they cannot invoke.
///
/// An operation "requires a token" when it carries the `bearer_auth` security
/// requirement. The rule:
/// - public (unsecured) operations are always shown;
/// - token-required operations are hidden from **unauthenticated** callers;
/// - `Admin`-tagged operations are hidden from authenticated callers who are
///   not admins.
///
/// Per-resource grants (e.g. write access to one specific dataset) cannot be
/// expressed against a templated path, so authenticated non-admins still see
/// resource-scoped secured operations; the handler enforces access at call time.
pub fn filtered_spec(user: Option<&AuthenticatedUser>) -> utoipa::openapi::OpenApi {
    let mut spec = openapi_spec();

    let is_authenticated = user.is_some();
    let is_admin = user.map(AuthenticatedUser::is_admin).unwrap_or(false);

    let visible = |op: &utoipa::openapi::path::Operation| -> bool {
        let requires_token = op
            .security
            .as_ref()
            .map(|reqs| !reqs.is_empty())
            .unwrap_or(false);
        if !requires_token {
            return true;
        }
        if !is_authenticated {
            return false;
        }
        let admin_only = op
            .tags
            .as_ref()
            .map(|tags| tags.iter().any(|t| t == "Admin"))
            .unwrap_or(false);
        !admin_only || is_admin
    };

    // utoipa 5: a PathItem holds operations in per-method `Option<Operation>`
    // fields rather than an `operations` map. Clear each method whose operation
    // the caller can't see, then drop any path left with no operations.
    for item in spec.paths.paths.values_mut() {
        for slot in [
            &mut item.get,
            &mut item.put,
            &mut item.post,
            &mut item.delete,
            &mut item.options,
            &mut item.head,
            &mut item.patch,
            &mut item.trace,
        ] {
            if slot.as_ref().is_some_and(|op| !visible(op)) {
                *slot = None;
            }
        }
    }
    spec.paths.paths.retain(|_, item| {
        [
            &item.get,
            &item.put,
            &item.post,
            &item.delete,
            &item.options,
            &item.head,
            &item.patch,
            &item.trace,
        ]
        .iter()
        .any(|op| op.is_some())
    });

    spec
}

/// HTTP handler — serves the OpenAPI spec as JSON at `/api-docs/openapi.json`,
/// scoped to the caller's access (see [`filtered_spec`]). Mounted under
/// `optional_auth`, so an `AuthenticatedUser` is present iff a valid token/cookie
/// accompanied the request.
pub async fn openapi_json_handler(
    user: Option<axum::Extension<AuthenticatedUser>>,
) -> impl axum::response::IntoResponse {
    axum::Json(filtered_spec(user.as_ref().map(|e| &e.0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect_refs(node: &serde_json::Value, out: &mut Vec<String>) {
        match node {
            serde_json::Value::Object(m) => {
                for (k, v) in m {
                    if k == "$ref" {
                        if let Some(s) = v.as_str() {
                            out.push(s.to_string());
                        }
                    } else {
                        collect_refs(v, out);
                    }
                }
            }
            serde_json::Value::Array(a) => a.iter().for_each(|v| collect_refs(v, out)),
            _ => {}
        }
    }

    /// The spec must serialize to JSON, every `$ref` must resolve to a registered
    /// component schema (a dangling ref compiles fine but breaks Swagger UI), and
    /// the headline API-services endpoints must be present and typed.
    #[test]
    fn spec_serializes_with_resolvable_refs() {
        let v = serde_json::to_value(openapi_spec()).expect("spec serializes to JSON");

        let schemas = v["components"]["schemas"]
            .as_object()
            .expect("components.schemas object");

        let mut refs = Vec::new();
        collect_refs(&v, &mut refs);
        assert!(!refs.is_empty(), "expected some $ref usage");
        for r in &refs {
            let name = r
                .strip_prefix("#/components/schemas/")
                .unwrap_or_else(|| panic!("unexpected $ref form: {r}"));
            assert!(
                schemas.contains_key(name),
                "dangling $ref to undefined schema: {name}"
            );
        }

        let paths = v["paths"].as_object().expect("paths object");
        assert!(
            paths.len() >= 150,
            "expected >=150 documented paths, got {}",
            paths.len()
        );

        // Headline feature: API Services create has a typed request body, run + discovery exist.
        let create = &v["paths"]["/api/datasets/{dataset_id}/api-services"]["post"];
        assert!(create.is_object(), "missing API service create operation");
        assert!(
            create["requestBody"].is_object(),
            "API service create lacks a request body"
        );
        assert!(
            v["paths"]["/api/datasets/{dataset_id}/api-services/{slug}/run"]["get"].is_object(),
            "missing API service run operation"
        );
        assert!(
            v["paths"]["/api/datasets/{dataset_id}/openapi.json"]["get"].is_object(),
            "missing dataset openapi.json discovery endpoint"
        );
        // Separate SPARQL-services create is documented too.
        assert!(
            v["paths"]["/api/datasets/{dataset_id}/services"]["post"].is_object(),
            "missing SPARQL service create operation"
        );
    }

    /// Every property name the spec describes, with its JSON path.
    fn collect_properties(node: &serde_json::Value, at: &str, out: &mut Vec<(String, String)>) {
        match node {
            serde_json::Value::Object(m) => {
                for (k, v) in m {
                    let here = format!("{at}/{k}");
                    if k == "properties" {
                        if let Some(props) = v.as_object() {
                            for name in props.keys() {
                                out.push((name.clone(), here.clone()));
                            }
                        }
                    }
                    collect_properties(v, &here, out);
                }
            }
            serde_json::Value::Array(a) => a
                .iter()
                .enumerate()
                .for_each(|(i, v)| collect_properties(v, &format!("{at}/{i}"), out)),
            _ => {}
        }
    }

    /// The HTTP API names every JSON field in snake_case (owner decision,
    /// 2026-10): no schema the spec describes may have a camelCase (or any
    /// upper-case) property.
    /// Formats defined elsewhere keep their own names and are listed here
    /// with the standard that fixes them.
    #[test]
    fn spec_has_no_camel_case_properties() {
        // Field names fixed by an external specification, not by this API.
        const EXTERNAL: &[&str] = &[];
        let v = serde_json::to_value(openapi_spec()).unwrap();
        let mut props = Vec::new();
        collect_properties(&v, "", &mut props);
        assert!(
            props.len() > 100,
            "expected many properties, got {}",
            props.len()
        );
        let camel: Vec<&(String, String)> = props
            .iter()
            .filter(|(name, _)| {
                name.chars().any(|c| c.is_ascii_uppercase()) && !EXTERNAL.contains(&name.as_str())
            })
            .collect();
        assert!(
            camel.is_empty(),
            "camelCase properties in the OpenAPI spec: {camel:#?}"
        );
    }

    fn user(role: crate::auth::models::SystemRole) -> AuthenticatedUser {
        AuthenticatedUser {
            user_id: "test-user".into(),
            role,
            can_publish: false,
            write_access: true,
            can_mint_api_tokens: true,
            scopes: Vec::new(),
        }
    }

    const METHODS: [&str; 5] = ["get", "post", "put", "delete", "patch"];

    /// Anonymous callers must not see any token-required operation.
    #[test]
    fn anonymous_spec_hides_token_required_operations() {
        let full = serde_json::to_value(openapi_spec()).unwrap();
        let anon = serde_json::to_value(filtered_spec(None)).unwrap();

        let full_paths = full["paths"].as_object().unwrap();
        let anon_paths = anon["paths"].as_object().unwrap();
        assert!(
            anon_paths.len() < full_paths.len(),
            "anonymous spec should drop the secured-only paths"
        );

        for (path, item) in anon_paths {
            for (method, op) in item.as_object().unwrap() {
                if !METHODS.contains(&method.as_str()) {
                    continue;
                }
                assert!(
                    op.get("security").is_none(),
                    "anonymous spec exposed a token-required operation: {method} {path}"
                );
            }
        }

        // A public read stays; a secured read and an admin op are gone.
        assert!(
            anon_paths.contains_key("/sparql"),
            "public SPARQL query should remain"
        );
        assert!(
            !anon_paths.contains_key("/api/auth/me"),
            "secured read must be hidden from anon"
        );
        assert!(
            !anon_paths.contains_key("/api/admin/users"),
            "admin op must be hidden from anon"
        );
    }

    /// Admins see the entire surface.
    #[test]
    fn admin_spec_matches_full_spec() {
        use crate::auth::models::SystemRole;
        let full = serde_json::to_value(openapi_spec()).unwrap();
        let admin = serde_json::to_value(filtered_spec(Some(&user(SystemRole::Admin)))).unwrap();
        assert_eq!(
            full["paths"].as_object().unwrap().len(),
            admin["paths"].as_object().unwrap().len(),
            "admins should see the full API surface"
        );
    }

    /// A regular authenticated user keeps secured non-admin reads but loses Admin ops.
    #[test]
    fn regular_user_sees_secured_reads_but_not_admin() {
        use crate::auth::models::SystemRole;
        let v = serde_json::to_value(filtered_spec(Some(&user(SystemRole::User)))).unwrap();
        let paths = v["paths"].as_object().unwrap();

        assert!(
            paths.contains_key("/api/auth/me"),
            "user should see their own profile read"
        );
        assert!(
            paths["/api/auth/me"].get("get").is_some(),
            "the GET on /api/auth/me should remain"
        );
        assert!(
            !paths.contains_key("/api/admin/users"),
            "regular user must not see admin operations"
        );
    }

    /// Routes the spec deliberately leaves out, as `(METHOD, axum path)`.
    /// Everything else a `.route(...)` registers must be documented.
    const UNDOCUMENTED_ROUTES: &[(&str, &str)] = &[
        // Built inside a unit test of the panic-catching layer; never mounted.
        ("GET", "/boom"),
        // Raft transport between cluster members (X-Cluster-Secret), not a
        // user API; docs/operations.md (Consensus) describes it.
        ("POST", "/api/replication/raft/vote"),
        ("POST", "/api/replication/raft/append"),
        ("POST", "/api/replication/raft/snapshot"),
        // Driven by the web UI only: the consent step of the /oauth/authorize
        // page, and the animated-banner pickers.
        ("POST", "/api/oauth/authorize"),
        ("PUT", "/api/datasets/:dataset_id/banner-preset"),
        ("PUT", "/api/organisations/:org_id/banner-preset"),
        // Trailing-slash alias of the documented `/api/ogc` landing page.
        ("GET", "/api/ogc/"),
    ];

    /// Index of the `)` that closes the `(` at `open`, skipping string literals.
    fn closing_paren(src: &str, open: usize) -> usize {
        let b = src.as_bytes();
        let (mut depth, mut i) = (0usize, open);
        loop {
            match b[i] {
                b'"' => {
                    i += 1;
                    while b[i] != b'"' {
                        i += if b[i] == b'\\' { 2 } else { 1 };
                    }
                }
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return i;
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    fn rust_sources(dir: &std::path::Path, out: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(dir).expect("read src dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                rust_sources(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).expect("read source");
                out.push((path.display().to_string(), text));
            }
        }
    }

    /// `/a/:id/*rest` and `/a/{id}/{*rest}` both become `/a/{}/{}`: the parity
    /// check is about which operations exist, not what a parameter is called.
    fn shape(path: &str) -> String {
        path.split('/')
            .map(|s| {
                if s.starts_with(':') || s.starts_with('*') || s.starts_with('{') {
                    "{}"
                } else {
                    s
                }
            })
            .collect::<Vec<_>>()
            .join("/")
    }

    /// Every `(METHOD, path)` a `.route(...)` call under `src/` registers.
    /// Paths are read from the string literal (or the `&str` const it names);
    /// methods from the `get(…)`/`.post(…)`/… calls of the method router.
    fn router_pairs() -> std::collections::BTreeSet<(String, String)> {
        let mut files = Vec::new();
        rust_sources(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        let method_re = regex::Regex::new(
            r"(?:^|[^A-Za-z0-9_])(get|post|put|delete|patch|head|options|any|on)\(",
        )
        .unwrap();
        let path_re = regex::Regex::new(r#"^\s*"([^"]*)"\s*,"#).unwrap();
        let const_path = |name: &str| -> String {
            let re = regex::Regex::new(&format!(r#"const {name}: &str = "([^"]*)""#)).unwrap();
            files
                .iter()
                .find_map(|(_, text)| re.captures(text).map(|c| c[1].to_string()))
                .unwrap_or_else(|| panic!("route path const {name} not found"))
        };

        let mut pairs = std::collections::BTreeSet::new();
        for (file, text) in &files {
            if file.ends_with(file!()) {
                continue; // mounts no routes, but these tests spell `.route(`
            }
            for (at, _) in text.match_indices(".route(") {
                let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
                if text[line_start..at].contains("//") {
                    continue; // commented out
                }
                let open = at + ".route".len();
                let args = &text[open + 1..closing_paren(text, open)];
                let (path, router) = match path_re.captures(args) {
                    Some(c) => (c[1].to_string(), &args[c.get(0).unwrap().end()..]),
                    None => {
                        let (name, router) = args
                            .split_once(',')
                            .unwrap_or_else(|| panic!("{file}: cannot read .route({args})"));
                        let name = name.trim().rsplit("::").next().unwrap();
                        (const_path(name), router)
                    }
                };
                let methods: Vec<_> = method_re
                    .captures_iter(router)
                    .map(|c| c[1].to_uppercase())
                    .collect();
                assert!(
                    !methods.is_empty(),
                    "{file}: no HTTP method found in .route(\"{path}\", …)"
                );
                for m in methods {
                    assert!(
                        m != "ANY" && m != "ON",
                        "{file}: .route(\"{path}\", {m}(…)) — list the methods so the parity test can check them"
                    );
                    pairs.insert((m, path.clone()));
                }
            }
        }
        pairs
    }

    /// Every route the server mounts is in the spec, and every operation the
    /// spec documents is mounted. Internal routes go in [`UNDOCUMENTED_ROUTES`].
    #[test]
    fn spec_documents_every_mounted_route() {
        let skip: std::collections::BTreeSet<(String, String)> = UNDOCUMENTED_ROUTES
            .iter()
            .map(|(m, p)| (m.to_string(), shape(p)))
            .collect();
        let all_routes: std::collections::BTreeSet<(String, String)> = router_pairs()
            .into_iter()
            .map(|(m, p)| (m, shape(&p)))
            .collect();
        let stale: Vec<_> = skip.difference(&all_routes).collect();
        assert!(
            stale.is_empty(),
            "UNDOCUMENTED_ROUTES names routes the router no longer has: {stale:?}"
        );
        let routed: std::collections::BTreeSet<(String, String)> =
            all_routes.difference(&skip).cloned().collect();

        let spec = serde_json::to_value(openapi_spec()).unwrap();
        let mut documented = std::collections::BTreeSet::new();
        for (path, item) in spec["paths"].as_object().unwrap() {
            for method in ["get", "post", "put", "delete", "patch", "head", "options"] {
                if item.get(method).is_some() {
                    documented.insert((method.to_uppercase(), shape(path)));
                }
            }
        }

        let missing: Vec<_> = routed.difference(&documented).collect();
        let phantom: Vec<_> = documented.difference(&routed).collect();
        assert!(
            missing.is_empty() && phantom.is_empty(),
            "OpenAPI spec and router disagree.\n\
             Mounted but not documented ({}):\n{}\n\
             Documented but not mounted ({}):\n{}",
            missing.len(),
            missing
                .iter()
                .map(|(m, p)| format!("  {m} {p}"))
                .collect::<Vec<_>>()
                .join("\n"),
            phantom.len(),
            phantom
                .iter()
                .map(|(m, p)| format!("  {m} {p}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
}
