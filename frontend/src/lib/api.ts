
// The active UI language, for requests whose response depends on it (see
// getViewerFeed). termDisplay owns it and pulls in nothing itself, so this stays
// free of the import cycle api.ts is otherwise careful to avoid.
import { uiLang } from './ontology/termDisplay';
import { BASE_PATH, withBase } from './basePath';
import { byProfileName } from './shaclProfiles';
import type { Completeness, InstanceProfiles, ProfilesResponse } from './shaclProfiles';

// The backend sits under the same path prefix as the web UI (a reverse proxy
// strips it for both, see docs/operations.md): '' at the root, `/ots` under
// OTS_BASE_PATH=/ots/. Every URL below is `${API_BASE}/api/…`.
const API_BASE = BASE_PATH;

// In-memory token storage (M-2: avoids localStorage XSS exposure).
// The server sets HttpOnly cookies for the actual auth; these in-memory copies
// are only used to know whether we are logged in and to populate UI state.
let _accessToken: string | null = null;
let _refreshToken: string | null = null;

class ApiError extends Error {
  status?: number;
  /**
   * The server's error body, parsed, when it sent JSON. Some refusals carry
   * facts the caller has to act on and not just a sentence to display — a 409
   * from the prefix admin endpoints names the namespace the label resolves to
   * today, which is what makes repointing it an informed choice.
   */
  body?: unknown;
}

function getAccessToken(): string | null {
  return _accessToken;
}

function getRefreshToken(): string | null {
  return _refreshToken;
}

export function setTokens(accessToken: string | null, refreshToken: string | null): void {
  _accessToken = accessToken || null;
  if (refreshToken) _refreshToken = refreshToken;
}

export function clearTokens(): void {
  _accessToken = null;
  _refreshToken = null;
}

// Backward compat
export function setToken(token: string | null): void { setTokens(token, null); }
export function clearToken(): void { clearTokens(); }

function authHeaders() {
  const headers = { 'Content-Type': 'application/json' };
  // Do NOT set Authorization header — the HttpOnly cookie is sent automatically
  // by the browser when credentials: 'include' is set (M-2).
  return headers;
}

// Reads a failed response once, for both the sentence to show and the body it
// came from: the response stream can only be consumed once, so a caller that
// needs the structured body cannot read it after asking for the message.
async function extractError(res): Promise<{ message: string; body: unknown }> {
  try {
    const text = await res.text();
    let json: any = null;
    try {
      json = JSON.parse(text);
    } catch {}
    if (json) {
      const msg = json.message || json.error || json.detail;
      if (msg) return { message: msg, body: json };
    }
    const stripped = text.replace(/<[^>]+>/g, ' ').replace(/\s+/g, ' ').trim();
    return { message: stripped || res.statusText, body: json };
  } catch {
    return { message: res.statusText, body: null };
  }
}

async function extractErrorMessage(res) {
  return (await extractError(res)).message;
}

let isRefreshing = false;
let refreshPromise = null;

export async function tryRefreshToken() {
  if (isRefreshing) {
    return refreshPromise;
  }

  isRefreshing = true;
  refreshPromise = (async () => {
    try {
      // M-2: send credentials so the HttpOnly refresh_token cookie is included;
      // no explicit refresh_token body is required.
      const res = await fetch(`${API_BASE}/api/auth/refresh`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        credentials: 'include',
        body: '{}',
      });
      if (!res.ok) return false;
      const data = await res.json();
      setTokens(data.access_token, data.refresh_token);
      return true;
    } catch {
      return false;
    } finally {
      isRefreshing = false;
      refreshPromise = null;
    }
  })();
  return refreshPromise;
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

// Compute backoff delay for a 429 response. Takes the LARGER of the server's
// suggestion (`Retry-After`, or the governor's `x-ratelimit-after` on older
// deployments — often `0` when the refill is sub-second) and capped exponential
// backoff, plus jitter so a burst of throttled requests doesn't retry in
// lockstep and immediately re-contend for the same refill token.
function backoffDelayMs(res: Response, attempt: number): number {
  const expo = Math.min(500 * Math.pow(2, attempt), 8000);
  const jitter = Math.random() * 250;
  const ra = res.headers.get('Retry-After') ?? res.headers.get('x-ratelimit-after');
  const secs = ra ? Number(ra) : NaN;
  const suggested = !Number.isNaN(secs) && secs >= 0 ? secs * 1000 : 0;
  return Math.max(suggested, expo) + jitter;
}

/**
 * fetch() that transparently retries rate-limited (429) responses with the
 * server-suggested delay. Every interactive surface that talks to the
 * rate-limited endpoints (/sparql, /store …) must go through this — pages like
 * the dataset detail or graph explorer legitimately fire short query bursts,
 * and a raw 429 would otherwise surface as an error box mid-interaction.
 */
export async function fetchRetry429(
  input: RequestInfo | URL,
  init?: RequestInit,
  attempts = 5,
): Promise<Response> {
  let res = await fetch(input, init);
  for (let attempt = 0; attempt < attempts && res.status === 429; attempt++) {
    await sleep(backoffDelayMs(res, attempt));
    res = await fetch(input, init);
  }
  return res;
}

/**
 * fetch() for the calls that present the in-memory access token as a Bearer
 * header. The server answers a bearer it no longer honours with 401, also on
 * the routes anyone may read (a stale session cookie is ignored there, a stale
 * header is not). So when a call that carried the token comes back 401, the
 * session is renewed from the refresh cookie and the call made once more.
 * When it cannot be renewed the session is over: the token is dropped,
 * `auth-expired` tells the app, and the call goes out as the anonymous
 * visitor the user now is, so what anyone may see still shows.
 *
 * `init.headers` is a plain object; the Authorization header is added here.
 */
export async function fetchWithToken(
  input: RequestInfo | URL,
  init: RequestInit = {},
  doFetch: (input: RequestInfo | URL, init?: RequestInit) => Promise<Response> = fetchRetry429,
): Promise<Response> {
  const send = (token: string | null) => {
    const headers: Record<string, string> = { ...((init.headers as Record<string, string>) || {}) };
    if (token) headers['Authorization'] = `Bearer ${token}`;
    return doFetch(input, { ...init, headers });
  };
  const sent = getAccessToken();
  let res = await send(sent);
  if (res.status === 401 && sent) {
    if (await tryRefreshToken()) {
      res = await send(getAccessToken());
    } else {
      clearTokens();
      window.dispatchEvent(new CustomEvent('auth-expired'));
      res = await send(null);
    }
  }
  return res;
}

// `init.signal` is optional and defaulted, so no existing call site changes: it
// exists so callers that can be superseded mid-flight (the dataset viewer's
// inspector windows switch resource on every click) can cancel the request
// instead of merely ignoring its answer. The same `opts` object is reused by the
// 429-retry and 401-refresh retries below, so the abort applies to those too.
async function request(method, path, body = null, init: { signal?: AbortSignal } = {}) {
  const opts: RequestInit = { method, headers: authHeaders(), credentials: 'include' };
  if (init.signal) opts.signal = init.signal;
  if (body) opts.body = JSON.stringify(body);
  let res = await fetch(withBase(path), opts);

  // Transparent retry on 429 (rate limited).
  for (let attempt = 0; attempt < 3 && res.status === 429; attempt++) {
    await sleep(backoffDelayMs(res, attempt));
    res = await fetch(withBase(path), opts);
  }

  if (res.status === 401) {
    const wasAuthenticated = _accessToken !== null;
    const refreshed = await tryRefreshToken();
    if (refreshed) {
      opts.headers = authHeaders();
      res = await fetch(withBase(path), opts);
    } else {
      clearTokens();
      // Only redirect to login if the user was previously authenticated.
      // Anonymous users hitting a protected endpoint should not be redirected.
      if (wasAuthenticated) {
        window.dispatchEvent(new CustomEvent('auth-expired'));
      }
    }
  }

  if (!res.ok) {
    const { message, body: errorBody } = await extractError(res);
    const err = new ApiError(message);
    err.status = res.status;
    err.body = errorBody;
    throw err;
  }
  const ct = res.headers.get('content-type') || '';
  if (ct.includes('application/json')) return res.json();
  return res.text();
}

// Like `request`, but sends a raw text body with a custom Content-Type (e.g.
// Turtle). Uses the same cookie-based auth + 429/401 handling as `request`.
async function requestRaw(method, path, body, contentType) {
  const makeOpts = (): RequestInit => ({ method, headers: { 'Content-Type': contentType }, credentials: 'include', body });
  let res = await fetch(withBase(path), makeOpts());
  for (let attempt = 0; attempt < 3 && res.status === 429; attempt++) {
    await sleep(backoffDelayMs(res, attempt));
    res = await fetch(withBase(path), makeOpts());
  }
  if (res.status === 401) {
    const wasAuthenticated = _accessToken !== null;
    const refreshed = await tryRefreshToken();
    if (refreshed) {
      res = await fetch(withBase(path), makeOpts());
    } else {
      clearTokens();
      if (wasAuthenticated) window.dispatchEvent(new CustomEvent('auth-expired'));
    }
  }
  if (!res.ok) {
    // The structured body too: an RDF Patch refused by a SHACL write gate
    // answers 422 with the report, which the caller shows.
    const { message, body: errorBody } = await extractError(res);
    const err = new ApiError(message);
    err.status = res.status;
    err.body = errorBody;
    throw err;
  }
  const ct = res.headers.get('content-type') || '';
  if (ct.includes('application/json')) return res.json();
  return res.text();
}

// Auth
export const login = (username, password) =>
  request('POST', '/api/auth/login', { username, password });

export const register = (username, email, password) =>
  request('POST', '/api/auth/register', { username, email, password });

export const refreshAccessToken = () => {
  const refreshToken = getRefreshToken();
  return request('POST', '/api/auth/refresh', { refresh_token: refreshToken });
};

/**
 * Sign out: the server revokes the refresh token (this one, else the cookie's)
 * and clears the HttpOnly cookies. For a SAML session it also answers with the
 * IdP's Single Logout URL, which this returns so the caller can send the
 * browser there; otherwise `null`.
 */
export const logout = async (): Promise<string | null> => {
  let samlLogoutUrl: string | null = null;
  try {
    // M-2: send credentials so the HttpOnly cookies are cleared server-side
    const refreshToken = getRefreshToken();
    const res = await fetch(`${API_BASE}/api/auth/logout`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      credentials: 'include',
      body: JSON.stringify(refreshToken ? { refresh_token: refreshToken } : {}),
    });
    if (res.status === 200) {
      const body = await res.json().catch(() => null);
      if (body && typeof body.saml_logout_url === 'string') samlLogoutUrl = body.saml_logout_url;
    }
  } catch {}
  clearTokens();
  return samlLogoutUrl;
};

export const getMe = () => request('GET', '/api/auth/me');
export const updateMe = (data) => request('PUT', '/api/auth/me', data);
export const changePassword = (current_password, new_password) =>
  request('POST', '/api/auth/change-password', { current_password, new_password });

// Account recovery, email verification & two-factor login
export const getAuthFeatures = () => request('GET', '/api/auth/features');
export const forgotPassword = (identifier) =>
  request('POST', '/api/auth/forgot-password', { identifier });
export const forgotUsername = (email) =>
  request('POST', '/api/auth/forgot-username', { email });
export const resetPassword = (token, new_password) =>
  request('POST', '/api/auth/reset-password', { token, new_password });
export const verifyEmail = (token) =>
  request('POST', '/api/auth/verify-email', { token });
export const resendVerification = () =>
  request('POST', '/api/auth/verify-email/resend');
export const changeEmail = (new_email, password) =>
  request('POST', '/api/auth/change-email', { new_email, password });
export const verify2fa = (mfa_token, code) =>
  request('POST', '/api/auth/2fa/verify', { mfa_token, code });
export const totpSetup = () => request('POST', '/api/auth/2fa/setup');
export const totpEnable = (code) => request('POST', '/api/auth/2fa/enable', { code });
export const totpDisable = (password, code) =>
  request('POST', '/api/auth/2fa/disable', { password, code });

// WebAuthn passkeys
export const listPasskeys = () => request('GET', '/api/auth/passkeys');
export const passkeyRegisterStart = () =>
  request('POST', '/api/auth/passkeys/register/start');
export const passkeyRegisterFinish = (challenge_id, name, credential) =>
  request('POST', '/api/auth/passkeys/register/finish', { challenge_id, name, credential });
export const deletePasskey = (passkeyId, password) =>
  request('DELETE', `/api/auth/passkeys/${passkeyId}`, { password });
export const passkeyLoginStart = () =>
  request('POST', '/api/auth/passkeys/login/start');
export const passkeyLoginFinish = (challenge_id, credential) =>
  request('POST', '/api/auth/passkeys/login/finish', { challenge_id, credential });

// API Tokens
export const listApiTokens = () => request('GET', '/api/auth/tokens');
export const createApiToken = (data) => request('POST', '/api/auth/tokens', data);
export const revokeApiToken = (tokenId) => request('DELETE', `/api/auth/tokens/${tokenId}`);

// Self-service account management
export const selfDeactivate = (password) =>
  request('DELETE', '/api/auth/account', { password });
export const selfPurge = (password) =>
  request('POST', '/api/auth/account/purge', { password });

// Admin user management
export const adminListUsers = (params = {}) => {
  const qs = new URLSearchParams(params).toString();
  return request('GET', `/api/admin/users?${qs}`);
};
export const adminCreateUser = (data) => request('POST', '/api/admin/users', data);
export const adminGetUser = (id) => request('GET', `/api/admin/users/${id}`);
export const adminUpdateUser = (id, data) => request('PUT', `/api/admin/users/${id}`, data);
export const adminDeleteUser = (id) => request('DELETE', `/api/admin/users/${id}`);
export const adminResetPassword = (id, new_password) =>
  request('POST', `/api/admin/users/${id}/reset-password`, { new_password });
export const adminPurgeUser = (id) => request('POST', `/api/admin/users/${id}/purge`);

// Public user directory (no auth required — returns only users with is_public=true)
export const listPublicUsers = () => request('GET', '/api/users/public');

// Organisations
export const listOrganisations = () => request('GET', '/api/organisations');
export const createOrganisation = (data) => request('POST', '/api/organisations', data);
export const getOrganisation = (id) => request('GET', `/api/organisations/${id}`);
export const updateOrganisation = (id, data) => request('PUT', `/api/organisations/${id}`, data);
export const deleteOrganisation = (id) => request('DELETE', `/api/organisations/${id}`);
export const listOrgMembers = (orgId) => request('GET', `/api/organisations/${orgId}/members`);
export const addOrgMember = (orgId, data) => request('POST', `/api/organisations/${orgId}/members`, data);
export const removeOrgMember = (orgId, userId) => request('DELETE', `/api/organisations/${orgId}/members/${userId}`);
export const updateOrgMemberRole = (orgId, userId, role: string) => request('PUT', `/api/organisations/${orgId}/members/${userId}`, { role });

// Groups
export const listGroups = (orgId) => request('GET', `/api/organisations/${orgId}/groups`);
export const listGroupMembers = (orgId, groupId) =>
  request('GET', `/api/organisations/${orgId}/groups/${groupId}/members`);
export const createGroup = (orgId, data) => request('POST', `/api/organisations/${orgId}/groups`, data);
export const getGroup = (orgId, id) => request('GET', `/api/organisations/${orgId}/groups/${id}`);
export const updateGroup = (orgId, id, data) => request('PUT', `/api/organisations/${orgId}/groups/${id}`, data);
export const deleteGroup = (orgId, id) => request('DELETE', `/api/organisations/${orgId}/groups/${id}`);
export const addGroupMember = (orgId, groupId, data: { user_id: string; role: string }) =>
  request('POST', `/api/organisations/${orgId}/groups/${groupId}/members`, data);
export const removeGroupMember = (orgId, groupId, userId) =>
  request('DELETE', `/api/organisations/${orgId}/groups/${groupId}/members/${userId}`);

// Datasets
export const listDatasets = () => request('GET', '/api/datasets');
export const createDataset = (data) => request('POST', '/api/datasets', data);
export const getDataset = (id) => request('GET', `/api/datasets/${id}`);
export const updateDataset = (id, data) => request('PUT', `/api/datasets/${id}`, data);
export const deleteDataset = (id) => request('DELETE', `/api/datasets/${id}`);
export const listDatasetAccess = (id) => request('GET', `/api/datasets/${id}/access`);
export const grantDatasetAccess = (id, userId: string) => request('POST', `/api/datasets/${id}/access`, { user_id: userId });
export const revokeDatasetAccess = (id, userId: string) => request('DELETE', `/api/datasets/${id}/access/${userId}`);

// Role-based per-resource grants (viewer | editor | admin) for a principal
// (user | group). These override the role a user derives from org/group
// membership, and can both elevate and restrict.
export type ResourceGrant = {
  id: string;
  resource_type: string;
  resource_id: string;
  principal_type: 'user' | 'group';
  principal_id: string;
  role: 'viewer' | 'editor' | 'admin';
};
export const listDatasetGrants = (id): Promise<ResourceGrant[]> => request('GET', `/api/datasets/${id}/grants`);
export const setDatasetGrant = (id, data: { principal_type: 'user' | 'group'; principal_id: string; role: 'viewer' | 'editor' | 'admin' }) =>
  request('PUT', `/api/datasets/${id}/grants`, data);
export const revokeDatasetGrant = (id, principalType: 'user' | 'group', principalId: string) =>
  request('DELETE', `/api/datasets/${id}/grants/${principalType}/${principalId}`);
export const updateDatasetShacl = (id, data) => request('PUT', `/api/datasets/${id}/shacl`, data);
export const updateDatasetRole = (id, graph_role) => request('PUT', `/api/datasets/${id}/role`, { graph_role });
// `suggested_datasets` may flag candidates that already have shapes attached.
export type DetectShapesResponse = {
  shapes_detected: boolean;
  shape_count: number;
  suggested_datasets: { id: string; name: string; has_shapes?: boolean }[];
};
export const detectShapes = (graphIri: string): Promise<DetectShapesResponse> =>
  request('GET', `/api/shacl/detect-shapes?graph=${encodeURIComponent(graphIri)}`);
// Datasets that can act as shapes sources: a configured shapes_graph_iri, a
// Studio binding, or a shapes-role graph (shapes_graph_iri may be null then).
export type DatasetShapeGraph = {
  dataset_id: string;
  dataset_name: string;
  shapes_graph_iri: string | null;
  source?: string;
};
export const listAccessibleShapeGraphs = (): Promise<{ shape_graphs: DatasetShapeGraph[] }> =>
  request('GET', '/api/shacl/dataset-shape-graphs');
export type DatasetGraph = { graph_iri: string; graph_role?: string | null; private?: boolean; triple_count?: number };

export const listDatasetGraphs = (id): Promise<DatasetGraph[]> => request('GET', `/api/datasets/${id}/graphs`);
export const getDatasetCommits = (id) => request('GET', `/api/datasets/${id}/commits`);
export const addDatasetGraph = (id, data: { graph_iri: string; graph_role?: string }) => request('POST', `/api/datasets/${id}/graphs`, data);
export const removeDatasetGraph = (id, data) => request('DELETE', `/api/datasets/${id}/graphs`, data);
export const updateGraphRole = (datasetId: string, graphIri: string, graphRole: string | null) =>
  request('PATCH', `/api/datasets/${datasetId}/graphs`, { graph_iri: graphIri, graph_role: graphRole });
export const setGraphPrivacy = (datasetId: string, graphIri: string, isPrivate: boolean) =>
  request('PATCH', `/api/datasets/${datasetId}/graphs`, { graph_iri: graphIri, private: isPrivate });

// ── Saved / versioned SPARQL queries ──────────────────────────────────────────
// `scope` is the URL segment: 'datasets' | 'organisations' | 'groups'.
export type SavedQueryScope = 'datasets' | 'organisations' | 'groups';
export type SavedQueryParam = {
  name: string;
  type?: 'iri' | 'string' | 'integer' | 'decimal' | 'boolean' | 'date' | 'dateTime';
  required?: boolean;
  default?: string | null;
  description?: string | null;
};
export type SavedQuery = {
  id: string;
  scope: 'dataset' | 'organisation' | 'group';
  owner_id: string;
  name: string;
  slug: string;
  description?: string | null;
  current_revision: number;
  parameters: SavedQueryParam[];
  test_parameters?: Record<string, string> | null;
  visibility?: string | null;
  is_active: boolean;
  sparql?: string | null;
  created_at: string;
  updated_at: string;
  // Attached by the list endpoint (not on get/create): where the service reads
  // its data from, and whether the current caller may edit this specific service.
  reads_from?: SavedQueryReadsFrom | null;
  can_write?: boolean;
};
export type SavedQueryReadsFrom = {
  kind: 'dataset' | 'organisation' | 'group';
  dataset_id?: string;
  dataset_name?: string | null;
  datasets?: { id: string; name: string }[];
};
export type SavedQueryRevision = {
  revision: number;
  // Optional commit-style title for this revision (mirrors dataset-version naming).
  name?: string | null;
  sparql: string;
  note?: string | null;
  origin: string; // 'manual' | 'llm_repair' | 'import'
  created_by?: string | null;
  created_at: string;
};
export type SavedQueryTest = {
  id: string;
  revision: number;
  dataset_version: string;
  prev_version?: string | null;
  status: 'ok' | 'changed' | 'error';
  result_rowcount?: number | null;
  error_message?: string | null;
  acknowledged: boolean;
  acknowledged_by?: string | null;
  created_at: string;
};

const sqBase = (scope: SavedQueryScope, ownerId: string) =>
  `/api/${scope}/${encodeURIComponent(ownerId)}/api-services`;

export const listSavedQueries = (scope: SavedQueryScope, ownerId: string): Promise<{ queries: SavedQuery[]; can_write: boolean }> =>
  request('GET', sqBase(scope, ownerId));
export const getSavedQuery = (scope: SavedQueryScope, ownerId: string, slug: string): Promise<SavedQuery> =>
  request('GET', `${sqBase(scope, ownerId)}/${encodeURIComponent(slug)}`);
export const createSavedQuery = (scope: SavedQueryScope, ownerId: string, data): Promise<SavedQuery> =>
  request('POST', sqBase(scope, ownerId), data);
export const updateSavedQuery = (scope: SavedQueryScope, ownerId: string, slug: string, data): Promise<SavedQuery> =>
  request('PUT', `${sqBase(scope, ownerId)}/${encodeURIComponent(slug)}`, data);
export const deleteSavedQuery = (scope: SavedQueryScope, ownerId: string, slug: string) =>
  request('DELETE', `${sqBase(scope, ownerId)}/${encodeURIComponent(slug)}`);
export const listSavedQueryRevisions = (scope: SavedQueryScope, ownerId: string, slug: string): Promise<{ revisions: SavedQueryRevision[] }> =>
  request('GET', `${sqBase(scope, ownerId)}/${encodeURIComponent(slug)}/revisions`);
export const listSavedQueryTests = (scope: SavedQueryScope, ownerId: string, slug: string): Promise<{ tests: SavedQueryTest[] }> =>
  request('GET', `${sqBase(scope, ownerId)}/${encodeURIComponent(slug)}/tests`);
export const acknowledgeSavedQueryTest = (scope: SavedQueryScope, ownerId: string, slug: string, testId: string) =>
  request('POST', `${sqBase(scope, ownerId)}/${encodeURIComponent(slug)}/tests/${encodeURIComponent(testId)}/ack`);
export const repairSavedQuery = (scope: SavedQueryScope, ownerId: string, slug: string, data): Promise<{ sparql: string; model: string; valid: boolean; parse_error: string | null; saved_revision: number | null }> =>
  request('POST', `${sqBase(scope, ownerId)}/${encodeURIComponent(slug)}/repair`, data);
export const savedQueryOpenApiUrl = (scope: SavedQueryScope, ownerId: string) =>
  withBase(`/api/${scope}/${encodeURIComponent(ownerId)}/openapi.json`);

/// Run a saved query as an API. Returns parsed SPARQL-results JSON plus the
/// dataset version that served it (from the `x-ots-dataset-version` header).
export const runSavedQuery = async (
  scope: SavedQueryScope,
  ownerId: string,
  slug: string,
  params: Record<string, string> = {},
  version: string | null = null,
  accept: string = 'application/sparql-results+json',
): Promise<{ data: any; versionServed: string | null; raw: string; contentType: string }> => {
  const qs = new URLSearchParams();
  if (version) qs.set('version', version);
  for (const [k, v] of Object.entries(params)) if (v !== '' && v != null) qs.set(k, String(v));
  const suffix = qs.toString() ? `?${qs.toString()}` : '';
  const res = await fetch(`${API_BASE}${sqBase(scope, ownerId)}/${encodeURIComponent(slug)}/run${suffix}`, {
    headers: { Accept: accept },
    credentials: 'include',
  });
  const text = await res.text();
  if (!res.ok) throw new Error(text || res.statusText);
  const versionServed = res.headers.get('x-ots-dataset-version');
  const contentType = res.headers.get('content-type') || '';
  // Only SPARQL-results JSON is rendered as a table; every other negotiated
  // format (CSV, Turtle, JSON-LD, …) is returned verbatim for display/download.
  let data: any;
  if (contentType.includes('sparql-results+json')) {
    try { data = JSON.parse(text); } catch { data = { raw: text }; }
  } else {
    data = { raw: text };
  }
  return { data, versionServed, raw: text, contentType };
};

// ── Dataset versioning (snapshots + branches) ─────────────────────────────────

export type DatasetGraphMapping = { snapshot_graph: string; source_graph: string };
export type DatasetVersion = {
  dataset_id: string;
  version: string;
  status: 'published' | 'staged' | 'draft' | 'deprecated';
  graph_iri: string;
  snapshot_graphs: string[];
  source_map?: DatasetGraphMapping[];
  created_at: string;
  created_by?: string | null;
  derived_from?: string | null;
  notes?: string | null;
  branch?: string | null;
};

export const listDatasetVersions = (id): Promise<DatasetVersion[]> => request('GET', `/api/datasets/${id}/versions`);
export const getDatasetVersion = (id, ver): Promise<DatasetVersion> => request('GET', `/api/datasets/${id}/versions/${ver}`);
export const createDatasetVersion = (id, data: { version: string; notes?: string; branch?: string; graphs?: string[] }) =>
  request('POST', `/api/datasets/${id}/versions`, data);
export const updateDatasetVersionNotes = (id, ver, notes) => request('PATCH', `/api/datasets/${id}/versions/${ver}`, { notes });
export const stageDatasetVersion = (id, ver) => request('POST', `/api/datasets/${id}/versions/${ver}/stage`);
export const publishDatasetVersion = (id, ver) => request('POST', `/api/datasets/${id}/versions/${ver}/publish`);
export const deprecateDatasetVersion = (id, ver) => request('POST', `/api/datasets/${id}/versions/${ver}/deprecate`);
export const restoreDatasetVersion = (id, ver) => request('POST', `/api/datasets/${id}/versions/${ver}/restore`);
export const getDatasetBranches = (id) => request('GET', `/api/datasets/${id}/branches`);
export const createDatasetBranch = (id, branch, fromVersion, targetVersion?) =>
  request('POST', `/api/datasets/${id}/branches`, { branch, from_version: fromVersion, target_version: targetVersion || undefined });
export function getDatasetVersionDataUrl(id, ver, format?, graph?) {
  let url = withBase(`/api/datasets/${id}/versions/${ver}/data?format=${format || 'trig'}`);
  if (graph) url += `&graph=${encodeURIComponent(graph)}`;
  return url;
}

export async function analyzeImport(file: File): Promise<{ total_triples: number; splits: { role: string; triple_count: number; suggested_suffix: string }[]; is_mixed: boolean }> {
  const fd = new FormData();
  fd.append('file', file, file.name);
  const headers: Record<string, string> = {};
  const token = getAccessToken();
  if (token) headers['Authorization'] = `Bearer ${token}`;
  const res = await fetch(`${API_BASE}/api/import/analyze`, { method: 'POST', headers, body: fd, credentials: 'include' });
  if (!res.ok) {
    const msg = await extractErrorMessage(res);
    const err = new ApiError(msg);
    err.status = res.status;
    throw err;
  }
  return res.json();
}

// Services
export const listServices = (datasetId) => request('GET', `/api/datasets/${datasetId}/services`);
export const createService = (datasetId, data) => request('POST', `/api/datasets/${datasetId}/services`, data);
export const getService = (datasetId, id) => request('GET', `/api/datasets/${datasetId}/services/${id}`);
export const updateService = (datasetId, id, data) => request('PUT', `/api/datasets/${datasetId}/services/${id}`, data);
export const deleteService = (datasetId, id) => request('DELETE', `/api/datasets/${datasetId}/services/${id}`);

// Service Graphs
export const listServiceGraphs = (datasetId, serviceId) => request('GET', `/api/datasets/${datasetId}/services/${serviceId}/graphs`);
export const addServiceGraph = (datasetId, serviceId, data) => request('POST', `/api/datasets/${datasetId}/services/${serviceId}/graphs`, data);
export const removeServiceGraph = (datasetId, serviceId, data) => request('DELETE', `/api/datasets/${datasetId}/services/${serviceId}/graphs`, data);

// Browse
export const browseGraphs = () => request('GET', '/api/browse/graphs');
export const browseSuggest = (
  field,
  prefix,
  limit = 30,
  opts: { dataset?: string | null; predicate?: string | null } = {},
) => {
  const qs = new URLSearchParams({
    field,
    ...(prefix ? { prefix } : {}),
    limit: String(limit),
    ...(opts.dataset ? { dataset: opts.dataset } : {}),
    ...(opts.predicate ? { predicate: opts.predicate } : {}),
  }).toString();
  return request('GET', `/api/browse/suggest?${qs}`);
};
// `init` carries optional fetch options — in practice `{ signal }`, so a superseded
// page/count fetch can release its socket. Aborting does NOT stop the server-side
// work (it is already running in a blocking task); it only frees the client.
export const browseTriples = (params, init: RequestInit = {}) => {
  const qs = new URLSearchParams(params).toString();
  return request('GET', `/api/browse/triples?${qs}`, null, init);
};
// `opts` may be a bare graph IRI (back-compat) or an object carrying the same
// scope params as browseTriples: { graph, dataset_id, dataset_ids, org_id,
// org_ids, versions }.
// Scope lets the graph view expand a resource within the active browse scope
// (dataset/org + version pins) instead of the broad accessible set.
// `init.signal` cancels an in-flight lookup — the viewer's inspector windows
// switch resource faster than the endpoint (three SPARQL queries) can answer.
export const browseResource = (iri, opts = {}, init: { signal?: AbortSignal } = {}) => {
  const qs = new URLSearchParams({ iri });
  const o = typeof opts === 'string' ? { graph: opts } : (opts || {});
  for (const k of ['graph', 'dataset_id', 'dataset_ids', 'org_id', 'org_ids', 'versions']) {
    if (o[k]) qs.set(k, o[k]);
  }
  return request('GET', `/api/browse/resource?${qs.toString()}`, null, init);
};
// Where a resource belongs: the models that define it, the classes it is an
// instance of with their models, the datasets holding it and what each
// conforms to, and where a class's instances are. Scoped by the server to what
// the caller may read. `graph` is the graph the page is scoped to, if any.
export const browseResourceContext = (iri: string, graph?: string, init: { signal?: AbortSignal } = {}) => {
  const qs = new URLSearchParams({ iri });
  if (graph) qs.set('graph', graph);
  return request('GET', `/api/browse/resource/context?${qs.toString()}`, null, init);
};
export const browseStats = () => request('GET', '/api/browse/stats');
// Viewer feed: per-element geometry (reprojected to EPSG:4326/3857) + 3D-file
// references (glTF/IFC/...), resolved from BOT/OMG/FOG/GeoSPARQL. Feeds the
// dataset 3D & map viewer; optional root IRI scopes to one object + children.
// `located: true` fetches only coordinate-bearing elements (+ model refs) — the
// fast subset the 2D map renders, so the map can paint before the full feed (the
// structure tree, which on a big BIM dataset includes thousands of sub-elements)
// finishes loading.
export const getViewerFeed = (datasetId, root = null, opts: { located?: boolean } = {}) => {
  const params = new URLSearchParams();
  if (root) params.set('root', root);
  // The backend parses this tolerantly (true|1|yes|on all work); 'true' is the
  // canonical spelling we send.
  if (opts.located) params.set('located', 'true');
  // Element labels are collapsed to one per element server-side, so the reader's
  // language has to travel with the request — otherwise a Dutch UI gets whichever
  // rdfs:label the store happened to return first.
  const lang = uiLang();
  if (lang) params.set('lang', lang);
  const qs = params.toString() ? `?${params.toString()}` : '';
  return request('GET', `/api/datasets/${encodeURIComponent(datasetId)}/viewer-feed${qs}`);
};

// Cheap geo capability summary that gates the map / 3D-viewer UI affordances.
// { has_coordinates, has_models, has_3d_geometry, has_3d, element_count }.
export interface GeoStats {
  has_coordinates: boolean;
  has_models: boolean;
  has_3d_geometry: boolean;
  has_3d: boolean;
  element_count: number;
}
export const getGeoStats = (datasetId): Promise<GeoStats> =>
  request('GET', `/api/datasets/${encodeURIComponent(datasetId)}/geo-stats`);
// OR-aggregated geo capability across a whole browse scope in ONE request, so the
// Map/3D gate costs a single probe instead of one getGeoStats per dataset.
export const getGeoStatsBatch = (datasetIds: string[]): Promise<GeoStats> => {
  const qs = new URLSearchParams({ datasets: (datasetIds || []).join(',') }).toString();
  return request('GET', `/api/geo-stats?${qs}`);
};
// Classes / properties / graphs present in the current scope, with counts.
// Accepts the same scope params as browseTriples (dataset_id, dataset_ids,
// org_id, org_ids, versions, graph) — the rail describes the same scope the
// results do only because both are sent the whole selection. The chip `filters`
// JSON may also be passed through.
export const browseFacets = (params, init: { signal?: AbortSignal } = {}) => {
  const qs = new URLSearchParams(params).toString();
  return request('GET', `/api/browse/facets?${qs}`, null, init);
};

// SPARQL

/**
 * Detect whether a SPARQL query is a graph-producing query (CONSTRUCT/DESCRIBE)
 * vs a tabular/boolean query (SELECT/ASK).
 */
function isGraphQuery(query) {
  // Strip comments and string literals, then check for CONSTRUCT/DESCRIBE keyword
  const stripped = query
    .replace(/#[^\n]*/g, '')           // line comments
    .replace(/'[^']*'|"[^"]*"/g, '')   // string literals
    .replace(/<[^>]*>/g, '');           // IRIs (avoid matching keywords inside IRIs)
  return /\b(CONSTRUCT|DESCRIBE)\b/i.test(stripped);
}

async function executeSparql(url, query, init: RequestInit = {}) {
  const graphQ = isGraphQuery(query);
  const headers = {
    'Content-Type': 'application/sparql-query',
    'Accept': graphQ ? 'application/n-triples' : 'application/sparql-results+json',
  };
  // /sparql is rate-limited per IP; retry 429s with the server-suggested delay
  // so legitimate UI query bursts never surface "Too Many Requests" errors.
  // `init` carries an optional `{ signal }` so a caller can abort a long probe
  // (e.g. the content-kind scan) when it unmounts.
  const res = await fetchWithToken(url, { method: 'POST', headers, body: query, ...init });
  if (!res.ok) {
    const msg = await extractErrorMessage(res);
    const err = new ApiError(msg);
    err.status = res.status;
    throw err;
  }
  if (graphQ) {
    const text = await res.text();
    return { _graphResult: true, ntriples: text };
  }
  return res.json();
}

export const sparqlQuery = (query, init: RequestInit = {}) =>
  executeSparql(`${API_BASE}/sparql`, query, init);

/** Query a dataset service, optionally scoped to a version snapshot. A version
 *  of '', 'live', 'latest' or 'current' means live data. */
export const datasetSparqlQuery = (datasetId, serviceSlug, query, version = null) => {
  let url = `${API_BASE}/api/datasets/${encodeURIComponent(datasetId)}/services/${encodeURIComponent(serviceSlug)}/sparql`;
  if (version && !['live', 'latest', 'current'].includes(version)) {
    url += `?version=${encodeURIComponent(version)}`;
  }
  return executeSparql(url, query);
};

// Natural-language → SPARQL via any OpenAI-compatible LLM endpoint.
// Generation only: the returned query is run through the normal scoped SPARQL endpoint,
// so it passes the same authorization boundary as any user-typed query.
export async function nlToSparql(question, schemaHint, currentQuery = null) {
  const headers = { 'Content-Type': 'application/json' };
  const res = await fetchWithToken(`${API_BASE}/api/llm/sparql`, {
    method: 'POST',
    headers,
    body: JSON.stringify({
      question,
      schema_hint: schemaHint || null,
      current_query: (currentQuery && currentQuery.trim()) ? currentQuery : null,
    }),
  });
  if (!res.ok) {
    const msg = await extractErrorMessage(res);
    const err = new ApiError(msg);
    err.status = res.status;
    throw err;
  }
  return res.json(); // { sparql, model }
}

/** The LLM features the server reports on, one entry each, in this order. */
export type LlmServiceId = 'chat' | 'sparql' | 'shacl';

/** One LLM feature in `GET /api/llm/health`'s `services` array. */
export interface LlmServiceStatus {
  /** `chat` = Spark, `sparql` = natural language → SPARQL (and saved-query
   *  repair), `shacl` = the SHACL Studio assistant. A newer server may add ids. */
  id: LlmServiceId | string;
  /** The model this feature sends to the gateway. */
  model: string;
  /** Whether the gateway's model list names that model: `null` when the
   *  gateway is unreachable or answered without an OpenAI-style model list. */
  listed: boolean | null;
}

/**
 * `GET /api/llm/health`. Everything but `reachable` is optional: `llmHealth()`
 * returns `{ reachable: false, error: true }` when the endpoint itself could
 * not be read, and servers older than the `configured` / `services` fields
 * leave them out.
 */
export interface LlmHealth {
  reachable: boolean;
  /** Set only by `llmHealth()`'s own fallback: the request failed, so nothing
   *  is known about the gateway (never sent by the server). */
  error?: true;
  /** Gateway base URL the server talks to; `null` when none is configured. */
  gateway?: string | null;
  /** Why the gateway probe failed, when it did (connection or HTTP error). */
  unreachable_reason?: string | null;
  /** `false`: AI is turned off for this caller (a `0` budget, or an anonymous
   *  caller with anonymous AI off). */
  available_to_caller?: boolean;
  /** Body of the gateway's `/v1/models` (or `/health`) response. */
  detail?: unknown;
  /** Requests per minute: `0` = refused, `null` = unlimited. */
  rate_limit_per_min?: number | null;
  rate_limit_anon_per_min?: number | null;
  caller?: 'user' | 'guest';
  chat_model?: string;
  context_tokens?: number | null;
  /** `OTS_LLM_GATEWAY_URL` is set; `false` = the AI features are off. */
  configured?: boolean;
  services?: LlmServiceStatus[];
}

// Is the LLM gateway reachable, and which model does each LLM feature use?
// Used to show LLM availability in service health; never throws.
export async function llmHealth(): Promise<LlmHealth> {
  try {
    const res = await fetchWithToken(`${API_BASE}/api/llm/health`);
    if (!res.ok) return { reachable: false, error: true };
    // Awaited here so a body that is not JSON lands in the catch below.
    return await res.json(); // LlmHealth
  } catch {
    return { reachable: false, error: true };
  }
}

// Best-effort training feedback (approve / edit / reject) for a generated SPARQL query.
// Forwarded by the backend to the gateway's /v1/signals; never throws.
export async function sendLlmFeedback(signal) {
  try {
    const headers = { 'Content-Type': 'application/json' };
    await fetchWithToken(`${API_BASE}/api/llm/feedback`, {
      method: 'POST',
      headers,
      body: JSON.stringify(signal),
      keepalive: true,
    });
  } catch {
    // feedback is best-effort telemetry
  }
}

// Grounded knowledge-graph chat. Sends the running conversation; the backend grounds
// it in the platform state THIS caller can see (datasets, API services, named graphs)
// and may run a scoped SPARQL query to answer. Returns the assistant turn:
//   { answer, model, ran_query, sparql?, columns?, rows?, truncated }
export async function llmChat(messages, model = null) {
  const headers = { 'Content-Type': 'application/json' };
  const res = await fetchWithToken(`${API_BASE}/api/llm/chat`, {
    method: 'POST',
    headers,
    credentials: 'include',
    body: JSON.stringify({ messages, model }),
  });
  if (!res.ok) {
    const msg = await extractErrorMessage(res);
    const err = new ApiError(msg);
    err.status = res.status;
    throw err;
  }
  return res.json();
}

// Streaming variant of llmChat. Calls `onEvent` for every server-sent event —
// status / delta / round_reset / query / query_result — and resolves with the
// terminal `done` payload (the same shape llmChat returns). Throws on transport
// errors, on a terminal `error` event, and when the server doesn't actually
// stream (older server, buffering proxy) — callers fall back to llmChat then.
// Abort via `signal` to stop generation (closing the stream stops the server-side
// turn as well).
export async function llmChatStream(
  messages,
  {
    model = null,
    signal,
    onEvent,
  }: { model?: string | null; signal?: AbortSignal; onEvent?: (event: unknown) => void } = {}
) {
  const headers = { 'Content-Type': 'application/json', Accept: 'text/event-stream' };
  const res = await fetchWithToken(`${API_BASE}/api/llm/chat/stream`, {
    method: 'POST',
    headers,
    credentials: 'include',
    body: JSON.stringify({ messages, model }),
    signal,
  }, fetch);
  if (!res.ok) {
    const msg = await extractErrorMessage(res);
    const err = new ApiError(msg);
    err.status = res.status;
    throw err;
  }
  const contentType = res.headers.get('content-type') || '';
  if (!res.body || !contentType.includes('text/event-stream')) {
    throw new ApiError('streaming unavailable');
  }
  const { sseJsonEvents } = await import('./sse.js');
  for await (const ev of sseJsonEvents(res.body)) {
    if (ev?.type === 'done') return ev.response;
    if (ev?.type === 'error') throw new ApiError(ev.message || 'chat failed');
    onEvent?.(ev);
  }
  throw new ApiError('stream ended unexpectedly');
}

// ─── Spark chat history + memory (auth required; guests keep no history) ────
export const llmConversations = () =>
  request('GET', '/api/llm/conversations'); // { conversations: [{id,title,created_at,updated_at,message_count}] }
export const llmCreateConversation = (title = '') =>
  request('POST', '/api/llm/conversations', { title });
export const llmGetConversation = (id) =>
  request('GET', `/api/llm/conversations/${encodeURIComponent(id)}`); // { id, messages: [{role,content,queries?,model?,stopped?,created_at}] }
export const llmRenameConversation = (id, title) =>
  request('PATCH', `/api/llm/conversations/${encodeURIComponent(id)}`, { title });
export const llmDeleteConversation = (id) =>
  request('DELETE', `/api/llm/conversations/${encodeURIComponent(id)}`);
// message: { role, content, queries?, model?, stopped? }
export const llmAppendMessage = (id, message) =>
  request('POST', `/api/llm/conversations/${encodeURIComponent(id)}/messages`, message);
export const llmMemory = () =>
  request('GET', '/api/llm/memory'); // { instructions, enabled }
export const llmSetMemory = (instructions, enabled = true) =>
  request('PUT', '/api/llm/memory', { instructions, enabled });

// ─── Admin: LLM request telemetry (admin only; server enforces) ─────────────
export const adminLlmRequests = (opts: { limit?: number; offset?: number; status?: string; endpoint?: string; user_id?: string; since?: string } = {}) => {
  const p = new URLSearchParams();
  for (const k of ['limit', 'offset', 'status', 'endpoint', 'user_id', 'since'] as const) {
    if (opts[k] !== undefined && opts[k] !== '') p.set(k, String(opts[k]));
  }
  const qs = p.toString();
  return request('GET', `/api/admin/llm/requests${qs ? `?${qs}` : ''}`); // { requests, limit, offset }
};
export const adminLlmStats = () =>
  request('GET', '/api/admin/llm/stats'); // { last_24h: {...}, top_users_7d: [...] }

// ─── Operations: replication, workload telemetry, the change log ─────────────
// Public, beside /livez: { role, configured_role, mode, scope, leader_url,
// node_id, read_only, epoch, applied_seq, leader_newest_seq, lag_rows,
// last_sync_at, last_error, applied_rows, refetched_graphs, resyncs,
// interval_secs, healthy, sync?, identity?, cluster? }
export const replicationStatus = () =>
  request('GET', '/api/replication/status');
// Admin: { uptime_secs, queries: { total, window, by_served, analytical, other },
// validations: {...}, writes: { total, gaps } } — see docs/performance.md "Telemetry".
export const adminTelemetry = () =>
  request('GET', '/api/admin/telemetry');
// Admin: { enabled, epoch, next_seq, rows, committed, pending, unknown,
// oldest_seq, newest_seq, cursors, max_scan, max_payload, retention_days, size_bytes }
export const adminChangesStatus = () =>
  request('GET', '/api/admin/changes/status');

// ─── OIDC provider (this store as the identity provider for client apps) ─────
// decision: 'check' → { client_name, scope, requires_consent };
// decision: 'approve' → { redirect_to } (single-use code minted).
export const oauthAuthorize = (body) =>
  request('POST', '/api/oauth/authorize', body);
export const adminListOauthClients = () =>
  request('GET', '/api/admin/oauth-clients');
export const adminUpsertOauthClient = (body) =>
  request('POST', '/api/admin/oauth-clients', body);
export const adminDeleteOauthClient = (clientId) =>
  request('DELETE', `/api/admin/oauth-clients/${encodeURIComponent(clientId)}`);

// ─── Admin: instance settings (admin only; server enforces) ──────────────────
// The effective configuration: every setting with its value and source
// (secrets redacted). Returns { profile, settings, warnings }.
export const adminGetConfig = () => request('GET', '/api/admin/config');
// Runtime settings an admin can change without a restart. Returns { settings }.
export const adminListSettings = () => request('GET', '/api/admin/settings');
// Override one (validated like its environment variable), or reset it with
// value null. Returns { setting }.
export const adminSetSetting = (name: string, value: string | null) =>
  request('PUT', `/api/admin/settings/${encodeURIComponent(name)}`, { value });
export const adminGetGuestRegistration = () =>
  request('GET', '/api/admin/settings/guest-registration'); // { enabled }
// Flipping OFF bulk-disables guest accounts (with a clear sign-in message);
// flipping ON re-enables exactly those. Returns { enabled, guests_swept }.
export const adminSetGuestRegistration = (enabled) =>
  request('PUT', '/api/admin/settings/guest-registration', { enabled });

// SHACL
// Returns { report, run_id, ran_at } — the run is persisted server-side.
// Pass { test: true } for a dry run that validates but is NOT recorded.
export const validateDataset = (datasetId, data = {}, opts: { test?: boolean } = {}) =>
  request('POST', `/api/datasets/${datasetId}/validate${opts.test ? '?test=true' : ''}`, data);
export const getShapes = (datasetId) =>
  request('GET', `/api/datasets/${datasetId}/shapes`);
// Shapes are Turtle text — send as text/turtle via the shared cookie auth path.
export const putShapes = (datasetId, turtle) =>
  requestRaw('PUT', `/api/datasets/${datasetId}/shapes`, turtle, 'text/turtle');

// Validation run history
export const getLatestValidationRun = (datasetId) =>
  request('GET', `/api/datasets/${datasetId}/validation/latest`);
export const getValidationHistory = (datasetId, limit = 50) =>
  request('GET', `/api/datasets/${datasetId}/validation/history?limit=${limit}`);
export const getValidationRun = (datasetId, runId) =>
  request('GET', `/api/datasets/${datasetId}/validation/runs/${encodeURIComponent(runId)}`);
export const listLatestValidationRuns = (datasetIds) =>
  request('POST', `/api/shacl/validation/latest`, { dataset_ids: datasetIds });

// The caller's own dataset usage (count + last_used per dataset), most-used
// first. Powers "recently used / use a lot" ranking. Private telemetry: this
// only ever returns the current user's own footprint.
export const myDatasetUsage = () =>
  request('GET', `/api/me/dataset-usage`);
// Cross-user usage aggregate — super_admin only (server enforces).
export const adminDatasetUsage = (opts: { since?: string; limit?: number } = {}) => {
  const p = new URLSearchParams();
  if (opts.since) p.set('since', opts.since);
  if (opts.limit) p.set('limit', String(opts.limit));
  const qs = p.toString();
  return request('GET', `/api/admin/dataset-usage${qs ? `?${qs}` : ''}`);
};

// Infer (SHACL-AF)
export const inferDataset = (datasetId) =>
  request('POST', `/api/datasets/${datasetId}/infer`, {});

// ─── SHACL Studio: shape graphs (the Library) ────────────────────────────────
export const listShapeGraphs = () => request('GET', '/api/shacl/shape-graphs');
export const createShapeGraph = (body) => request('POST', '/api/shacl/shape-graphs', body);
export const getShapeGraph = (id) => request('GET', `/api/shacl/shape-graphs/${id}`);
export const updateShapeGraph = (id, body) => request('PUT', `/api/shacl/shape-graphs/${id}`, body);
export const deleteShapeGraph = (id) => request('DELETE', `/api/shacl/shape-graphs/${id}`);
export const cloneShapeGraph = (id, body = {}) => request('POST', `/api/shacl/shape-graphs/${id}/clone`, body);
export const listShapeGraphRevisions = (id) => request('GET', `/api/shacl/shape-graphs/${id}/revisions`);
export const getShapeGraphRevision = (id, rev) => request('GET', `/api/shacl/shape-graphs/${id}/revisions/${rev}`);
export const restoreShapeGraphRevision = (id, rev) => request('POST', `/api/shacl/shape-graphs/${id}/restore/${rev}`, {});

// Meta-validation: validate the shape graph's own shapes against the built-in
// SHACL-SHACL meta shapes. Returns a validation report like a pipeline run.
export const validateShapeGraph = (id) => request('POST', `/api/shacl/shape-graphs/${id}/validate`, {});

// ─── Shapes catalog & compose ───────────────────────────────────────────────
// Graph-first shapes catalog. Without a graph → a cheap summary of the graphs
// that hold shapes (`{ graphs: [{graph, node_count, property_count, total,
// registered, shape_graph_id, shape_graph_name}] }`). With a graph → that one
// graph's shapes (`{ graph, shapes: [...] }`). Scales to stores with tens of
// thousands of shapes (e.g. a large information model).
export const listShapesCatalog = (graph?: string) =>
  request('GET', graph ? `/api/shacl/shapes?graph=${encodeURIComponent(graph)}` : '/api/shacl/shapes');
// Copy existing shapes (each with its full closure) into a shape graph — the
// "add existing shapes" / "compose" primitive. Copy semantics.
export const importShapesIntoGraph = (
  id: string,
  shapes: { source_graph: string; shape: string }[],
  note?: string,
) => request('POST', `/api/shacl/shape-graphs/${id}/import-shapes`, { shapes, note });
// Adopt an existing shapes-bearing named graph as a first-class shape graph, in
// place (no copy). Idempotent — returns the existing record if already known.
export const registerShapeGraph = (body: {
  graph_iri: string;
  name: string;
  description?: string;
  visibility?: string;
  tags?: string[];
}) => request('POST', '/api/shacl/register-shape-graph', body);

// Lifecycle transitions (draft → staged → published → deprecated).
export const stageShapeGraph = (id) => request('POST', `/api/shacl/shape-graphs/${id}/stage`, {});
export const publishShapeGraph = (id) => request('POST', `/api/shacl/shape-graphs/${id}/publish`, {});
export const deprecateShapeGraph = (id) => request('POST', `/api/shacl/shape-graphs/${id}/deprecate`, {});

// The shape graph's slice of the shared commit trail (kind = Shapes).
export const getShapeGraphCommits = (id, limit = 50) =>
  request('GET', `/api/shacl/shape-graphs/${id}/commits?limit=${limit}`);

/** Fetch the shape graph's Turtle (or SHACLC via `?format=shaclc`). */
export async function getShapeGraphTurtle(id: string, format: 'turtle' | 'shaclc' = 'turtle'): Promise<string> {
  const url = withBase(`/api/shacl/shape-graphs/${id}/turtle${format === 'shaclc' ? '?format=shaclc' : ''}`);
  const res = await fetch(url, { credentials: 'include' });
  if (!res.ok) throw new Error(`Failed to load shape graph turtle: ${res.status}`);
  return res.text();
}

export interface PutShapeGraphTurtleOptions {
  /** Commit note for the revision. Omitted/blank lets the server name it. */
  message?: string;
  /** Body media type — `text/shaclc` to save SHACL Compact syntax. */
  contentType?: string;
}

/** Save the shape graph's Turtle (or SHACLC via `contentType: "text/shaclc"`). */
export async function putShapeGraphTurtle(
  id: string,
  body: string,
  options: PutShapeGraphTurtleOptions = {},
): Promise<{ version: number }> {
  const { message = '', contentType = 'text/turtle' } = options;
  const query = message.trim() ? `?message=${encodeURIComponent(message.trim())}` : '';
  const res = await fetch(`${API_BASE}/api/shacl/shape-graphs/${id}/turtle${query}`, {
    method: 'PUT',
    credentials: 'include',
    headers: { 'Content-Type': contentType },
    body,
  });
  if (!res.ok) throw new Error(`Failed to save shape graph turtle: ${res.status} ${await res.text()}`);
  return res.json();
}

// ─── SQL datasources, RML mappings and materialisation runs ─────────────────
// Admin-only (src/sources). A datasource response carries the credential
// REFERENCE (env:/file:/vault:), never a value — there is no password field
// anywhere in this surface.
export const listSources = () => request('GET', '/api/sources');
export const getSource = (id) => request('GET', `/api/sources/${encodeURIComponent(id)}`);
export const createSource = (body) => request('POST', '/api/sources', body);
export const updateSource = (id, body) => request('PUT', `/api/sources/${encodeURIComponent(id)}`, body);
export const deleteSource = (id) => request('DELETE', `/api/sources/${encodeURIComponent(id)}`);
/// Open a connection and throw it away. Never persists anything.
export const testSource = (body) => request('POST', '/api/sources/test', body);
export const introspectSource = (id) => request('GET', `/api/sources/${encodeURIComponent(id)}/introspect`);
export const previewSourceTable = (id, table, limit = 20) =>
  request('GET', `/api/sources/${encodeURIComponent(id)}/preview?table=${encodeURIComponent(table)}&limit=${limit}`);
export const sourceMetrics = () => request('GET', '/api/sources/metrics');

export const listSourceMappings = (sourceId) =>
  request('GET', sourceId ? `/api/mappings?source=${encodeURIComponent(`urn:source:${sourceId}`)}` : '/api/mappings');
export const getMapping = (id) => request('GET', `/api/mappings/${encodeURIComponent(id)}`);
export const createMapping = (body) => request('POST', '/api/mappings', body);
export const updateMapping = (id, body) => request('PUT', `/api/mappings/${encodeURIComponent(id)}`, body);
export const deleteMapping = (id) => request('DELETE', `/api/mappings/${encodeURIComponent(id)}`);
// `request` returns text when the response is not JSON, which the RML
// endpoint (text/turtle) relies on.
export const getMappingRml = (id, version?: number) =>
  request('GET', `/api/mappings/${encodeURIComponent(id)}/rml${version ? `?version=${version}` : ''}`);

// Profiling: counts and shapes per table, never rows. The profile is Turtle.
export const profileSource = (sourceId, tables?: string[]) =>
  request('POST', `/api/sources/${encodeURIComponent(sourceId)}/profile`, tables?.length ? { tables } : {});
export const getSourceProfile = (sourceId, version?: number) =>
  request('GET', `/api/sources/${encodeURIComponent(sourceId)}/profile${version ? `?version=${version}` : ''}`);
// Drift between two profile versions, and the re-map tickets it opens.
export const driftSource = (sourceId, body = {}) =>
  request('POST', `/api/sources/${encodeURIComponent(sourceId)}/drift`, body);
export const listSourceTickets = (sourceId) =>
  request('GET', `/api/sources/${encodeURIComponent(sourceId)}/tickets`);
export const closeTicket = (ticketId) => request('POST', `/api/tickets/${encodeURIComponent(ticketId)}/close`, {});
// A sample of a mapping, validated and classified; registers nothing.
export const dryRunSource = (sourceId, body) =>
  request('POST', `/api/sources/${encodeURIComponent(sourceId)}/dry-run`, body);
// The mapping gates config graph.
export const getMappingGates = () => request('GET', '/api/sources/gates');
export const updateMappingGates = (patch) => request('PUT', '/api/sources/gates', patch);
// A legacy `mapping.sql2rdf.yaml` bundle as RML, registered nowhere.
export const convertLegacyMapping = (body) => request('POST', '/api/mappings/convert', body);

// Review decisions on a mapping — approve, edit, reject — as PROV, and the
// calibration curve those decisions support.
export const decideMapping = (mappingId, body) =>
  request('POST', `/api/mappings/${encodeURIComponent(mappingId)}/decisions`, body);
export const listMappingDecisions = (mappingId) =>
  request('GET', `/api/mappings/${encodeURIComponent(mappingId)}/reviews`);
export const calibrateConfidence = (body = {}) => request('POST', '/api/sources/calibration', body);

export const listSourceRuns = (sourceId) => request('GET', `/api/sources/${encodeURIComponent(sourceId)}/runs`);
export const startSourceRun = (sourceId, body) => request('POST', `/api/sources/${encodeURIComponent(sourceId)}/runs`, body);
export const getRun = (runId) => request('GET', `/api/runs/${encodeURIComponent(runId)}`);
export const rollbackRun = (runId) => request('POST', `/api/runs/${encodeURIComponent(runId)}/rollback`, {});
export const deleteRun = (runId) => request('DELETE', `/api/runs/${encodeURIComponent(runId)}`);
// A refused run's kept candidate, re-gated and swapped in after correction.
export const promoteRun = (runId) => request('POST', `/api/runs/${encodeURIComponent(runId)}/promote`, {});

// The review queue a refused run opens: one item per subject, with the
// deterministic fixer (preview as an RDF Patch, or apply) and a human's
// explicit status.
export const listSourceReviews = (sourceId, status?: string) =>
  request(
    'GET',
    `/api/sources/${encodeURIComponent(sourceId)}/reviews${status ? `?status=${encodeURIComponent(status)}` : ''}`,
  );
export const getReviewItem = (itemId) => request('GET', `/api/reviews/${encodeURIComponent(itemId)}`);
export const setReviewStatus = (itemId, body) =>
  request('POST', `/api/reviews/${encodeURIComponent(itemId)}/status`, body);
export const autofixReviewItem = (itemId, apply: boolean) =>
  request('POST', `/api/reviews/${encodeURIComponent(itemId)}/autofix`, { apply });
export const suggestReviewFix = (itemId) => request('POST', `/api/reviews/${encodeURIComponent(itemId)}/suggest`, {});

// ─── SHACL Studio: validation pipelines ─────────────────────────────────────
export const listPipelines = () => request('GET', '/api/shacl/pipelines');
export const createPipeline = (body) => request('POST', '/api/shacl/pipelines', body);
export const getPipeline = (id) => request('GET', `/api/shacl/pipelines/${id}`);
export const updatePipeline = (id, body) => request('PUT', `/api/shacl/pipelines/${id}`, body);
export const deletePipeline = (id) => request('DELETE', `/api/shacl/pipelines/${id}`);

// ── In-app documentation (admin-editable; admin-only docs filtered server-side) ──
export const listDocs = () => request('GET', '/api/docs');
export const getDoc = (slug) => request('GET', `/api/docs/${slug}`);
export const saveDoc = (slug, body) => request('PUT', `/api/docs/${slug}`, body);
export const deleteDoc = (slug) => request('DELETE', `/api/docs/${slug}`);

// Feedback: bug reports, feature requests and questions for this instance's admins.
export const submitFeedback = (body: {
  kind: string; title: string; body: string; page?: string | null; include_browser?: boolean;
}) => request('POST', '/api/feedback', body);
export const listMyFeedback = () => request('GET', '/api/feedback/mine');
export const adminListFeedback = (filter: { status?: string; kind?: string } = {}) => {
  const q = new URLSearchParams();
  if (filter.status) q.set('status', filter.status);
  if (filter.kind) q.set('kind', filter.kind);
  const qs = q.toString();
  return request('GET', `/api/admin/feedback${qs ? `?${qs}` : ''}`);
};
export const adminUpdateFeedback = (id: string, body: {
  status?: string; admin_response?: string; admin_note?: string;
}) => request('PATCH', `/api/admin/feedback/${encodeURIComponent(id)}`, body);
export const adminDeleteFeedback = (id: string) =>
  request('DELETE', `/api/admin/feedback/${encodeURIComponent(id)}`);
// Pass { test: true } for a dry run that validates but is NOT recorded.
export const runPipeline = (id, opts: { test?: boolean } = {}) =>
  request('POST', `/api/shacl/pipelines/${id}/run${opts.test ? '?test=true' : ''}`, {});
export const listPipelineRuns = (id, limit = 50) => request('GET', `/api/shacl/pipelines/${id}/runs?limit=${limit}`);
export const getPipelineRun = (pipelineId, runId) => request('GET', `/api/shacl/pipelines/${pipelineId}/runs/${runId}`);
export const listLatestPipelineRuns = (pipelineIds) =>
  request('POST', '/api/shacl/pipelines/latest', { pipeline_ids: pipelineIds });

// ─── SHACL Studio: the validation layer (shape ↔ target bindings) ───────────
// A binding records `<target> ots:validatedBy <shapeGraph>` as RDF in a system
// graph. Target kind is 'dataset' | 'graph' | 'shapegraph' (these are the wire
// values the backend deserialises). For a graph the id is the graph IRI; for a
// dataset or shape graph the id is the entity id.
export type ValidationTarget = { kind: 'dataset' | 'graph' | 'shapegraph'; id: string };
export const listBindingsForTarget = (kind: string, id: string) =>
  request('GET', `/api/shacl/bindings?target_kind=${encodeURIComponent(kind)}&target_id=${encodeURIComponent(id)}`);
export const listBindingsForShapeGraph = (shapeGraphId: string) =>
  request('GET', `/api/shacl/bindings?shape_graph_id=${encodeURIComponent(shapeGraphId)}`);
export const createBinding = (target: ValidationTarget, shapeGraphId: string) =>
  request('POST', '/api/shacl/bindings', { target, shape_graph_id: shapeGraphId });
export const deleteBinding = (target: ValidationTarget, shapeGraphId: string) =>
  request('DELETE', '/api/shacl/bindings', { target, shape_graph_id: shapeGraphId });
// The shape graphs that effectively apply to a dataset = its own bindings ∪ each
// contained graph's bindings (dynamic inheritance from graph-attached shapes).
export const getDatasetEffectiveShapes = (datasetId: string) =>
  request('GET', `/api/datasets/${datasetId}/effective-shapes`);

// ─── Requirement profiles ───────────────────────────────────────────────────
// Read-only, and scoped by the server to what the caller may read. Titles and
// labels come back in one language, so the reader's travels with the request.
function profileQuery(params: Record<string, string | number | boolean | undefined | null>): string {
  const qs = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) {
    if (v !== undefined && v !== null && v !== '' && v !== false) qs.set(k, String(v));
  }
  const lang = uiLang();
  if (lang) qs.set('lang', lang);
  return qs.toString();
}
/**
 * The requirement profiles of a dataset or of a model version, each read
 * against its base. `unasked` adds, per class, the paths the base shape lists
 * and the profile does not ask for.
 */
export const listShaclProfiles = async (
  scope: { dataset: string } | { model: string; version?: string },
  opts: { unasked?: boolean; align?: 'skos'; signal?: AbortSignal } = {},
): Promise<ProfilesResponse> => {
  const res: ProfilesResponse = await request(
    'GET',
    `/api/shacl/profiles?${profileQuery({ ...scope, unasked: opts.unasked, align: opts.align })}`,
    null,
    { signal: opts.signal },
  );
  // By name, so every view shows the profiles in the same order.
  if (Array.isArray(res?.profiles)) res.profiles = byProfileName(res.profiles);
  return res;
};
/** How complete a dataset is for one profile, with a page of the instances that miss a required value. */
export const getProfileCompleteness = (
  datasetId: string,
  profile: string,
  opts: { class?: string; path?: string; limit?: number; offset?: number; align?: 'skos'; signal?: AbortSignal } = {},
): Promise<Completeness> => {
  const { signal, ...filters } = opts;
  return request(
    'GET',
    `/api/datasets/${encodeURIComponent(datasetId)}/profiles/completeness?${profileQuery({ profile, ...filters })}`,
    null,
    { signal },
  );
};
/** One node of a dataset against every profile of the dataset. */
export const getInstanceProfiles = async (
  datasetId: string,
  instance: string,
  opts: { signal?: AbortSignal } = {},
): Promise<InstanceProfiles> => {
  const res: InstanceProfiles = await request(
    'GET',
    `/api/datasets/${encodeURIComponent(datasetId)}/profiles/instance?${profileQuery({ instance })}`,
    null,
    { signal: opts.signal },
  );
  if (Array.isArray(res?.profiles)) res.profiles = byProfileName(res.profiles);
  return res;
};

// ─── SHACL Studio: tooling ──────────────────────────────────────────────────
/** Real classes + properties present in the selected scope — feeds the visual builder + autocomplete. */
export const getModelContext = (params: { dataset?: string; graphs?: string[] }) => {
  const q = params.dataset
    ? `?dataset=${encodeURIComponent(params.dataset)}`
    : params.graphs && params.graphs.length
      ? `?graphs=${encodeURIComponent(params.graphs.join(','))}`
      : '';
  return request('GET', `/api/shacl/model-context${q}`);
};

/** Induce a draft SHACL shapes Turtle from existing instance data. */
export const deriveShapes = (body: { dataset_id?: string; graphs?: string[]; target_classes?: string[] }) =>
  request('POST', '/api/shacl/derive', body);

/** Form-manifest contract: dataset + attached shapes + endpoints, ready for an external form platform to load. */
export const getFormManifest = (datasetId: string) =>
  request('GET', `/api/datasets/${datasetId}/form-manifest`);

/**
 * SHACL Studio AI assistant. `task` is one of:
 *  - `'draft'`   — generate SHACL Turtle from a NL description (uses `modelContext` for real IRIs)
 *  - `'explain'` — describe what existing `turtle` validates
 *  - `'improve'` — suggest refinements to existing `turtle`
 * Returns `{ task, model, turtle?, explanation? }`.
 */
export async function aiShacl({ task, description, turtle, modelContext, model }: {
  task: 'draft' | 'explain' | 'improve';
  description?: string;
  turtle?: string;
  modelContext?: unknown;
  model?: string;
}) {
  const headers: Record<string, string> = { 'Content-Type': 'application/json' };
  const res = await fetchWithToken(`${API_BASE}/api/llm/shacl`, {
    method: 'POST',
    headers,
    credentials: 'include',
    body: JSON.stringify({ task, description, turtle, model_context: modelContext, model }),
  });
  if (!res.ok) {
    const msg = await extractErrorMessage(res);
    const err = new ApiError(msg);
    (err as any).status = res.status;
    throw err;
  }
  return res.json();
}

// Health check
export const getHealth = () => request('GET', '/health');

// Graph Store Protocol (raw fetch — needs binary/text body)
export function deleteGraph(graphIri) {
  const token = getAccessToken();
  const headers = {};
  if (token) headers['Authorization'] = `Bearer ${token}`;
  return fetchRetry429(withBase(`/store?graph=${encodeURIComponent(graphIri)}`), { method: 'DELETE', headers }).then(async (res) => {
    if (!res.ok) throw new Error(await res.text());
    return true;
  });
}

export async function uploadToGraph(graphIri, body, contentType, replace = false) {
  const token = getAccessToken();
  const headers = { 'Content-Type': contentType };
  if (token) headers['Authorization'] = `Bearer ${token}`;
  const method = replace ? 'PUT' : 'POST';
  const url = withBase(`/store?graph=${encodeURIComponent(graphIri)}`);
  let res = await fetch(url, { method, headers, body });
  for (let attempt = 0; attempt < 3 && res.status === 429; attempt++) {
    await sleep(backoffDelayMs(res, attempt));
    res = await fetch(url, { method, headers, body });
  }
  if (!res.ok) throw new Error(await res.text());
  return true;
}

/**
 * Bulk multi-file import — uploads N RDF files in a single multipart POST.
 *
 * `entries`: each is one file plus its routing decision.
 *   - `file`: the File/Blob (filename and content-type are read from it)
 *   - `targetGraph`: target graph IRI for triple-format files; for quad
 *      formats this only takes effect when `merge` is true.
 *   - `graphRemap`: for quad formats (merge off), `{ embeddedIri: newTargetIri }`
 *      re-homing each embedded graph to a different write target — used to move
 *      embedded graphs under the dataset namespace so the server's per-graph
 *      write boundary admits them (applied at write time, not a post-import MOVE).
 * `opts`:
 *   - `datasetId`: if set, every touched graph is registered with this dataset.
 *   - `replace`: drop touched graphs before insertion.
 *   - `merge`: force every quad into its file's `targetGraph` even for `.nq`/`.trig`.
 *   - `defaultTargetGraph`: fallback when an entry has no `targetGraph`.
 *
 * Returns the server's BulkResponse (per-file status + aggregate counts).
 */
export async function bulkImport(
  entries: { file: File | Blob; filename?: string; targetGraph?: string; autoSplit?: boolean; replace?: boolean; graphRole?: string; graphRemap?: Record<string, string> }[],
  opts: { datasetId?: string; replace?: boolean; merge?: boolean; defaultTargetGraph?: string; versionBump?: string } = {},
) {
  const fd = new FormData();
  const targets: Record<string, string> = {};
  const autoSplitFiles: string[] = [];
  const replaceFiles: string[] = [];
  const graphRoles: Record<string, string> = {};
  const graphRemap: Record<string, Record<string, string>> = {};
  for (const e of entries) {
    const fname = e.filename || (e.file as File).name || 'upload.bin';
    fd.append('file', e.file, fname);
    if (e.targetGraph) targets[fname] = e.targetGraph;
    if (e.autoSplit) autoSplitFiles.push(fname);
    if (e.replace) replaceFiles.push(fname);
    if (e.graphRole) graphRoles[fname] = e.graphRole;
    if (e.graphRemap && Object.keys(e.graphRemap).length) graphRemap[fname] = e.graphRemap;
  }
  fd.append('meta', JSON.stringify({
    dataset_id: opts.datasetId,
    replace: !!opts.replace,
    merge: !!opts.merge,
    default_target_graph: opts.defaultTargetGraph,
    targets,
    auto_split_files: autoSplitFiles,
    replace_files: replaceFiles,
    graph_roles: graphRoles,
    graph_remap: graphRemap,
    version_bump: opts.versionBump,
  }));

  const headers: Record<string, string> = {};
  const token = getAccessToken();
  if (token) headers['Authorization'] = `Bearer ${token}`;

  const url = `${API_BASE}/api/import/bulk`;
  let res = await fetch(url, { method: 'POST', headers, body: fd });
  for (let attempt = 0; attempt < 3 && res.status === 429; attempt++) {
    await sleep(backoffDelayMs(res, attempt));
    res = await fetch(url, { method: 'POST', headers, body: fd });
  }
  if (res.status === 401) {
    const refreshed = await tryRefreshToken();
    if (refreshed) {
      const h2 = { ...headers, Authorization: `Bearer ${getAccessToken()}` };
      res = await fetch(url, { method: 'POST', headers: h2, body: fd });
    }
  }
  if (!res.ok) {
    const msg = await extractErrorMessage(res);
    const err = new ApiError(msg);
    err.status = res.status;
    throw err;
  }
  return res.json();
}

export function exportGraph(graphIri) {
  const headers = { 'Accept': 'text/turtle' };
  return fetchWithToken(withBase(`/store?graph=${encodeURIComponent(graphIri)}`), { method: 'GET', headers }).then(async (res) => {
    if (!res.ok) throw new Error(await res.text());
    return res.text();
  });
}

// SPARQL Update
export async function sparqlUpdate(update) {
  function buildHeaders() {
    const h = { 'Content-Type': 'application/sparql-update' };
    const token = getAccessToken();
    if (token) h['Authorization'] = `Bearer ${token}`;
    return h;
  }
  // A 429 rejection happens before the update executes, so retrying is safe.
  let res = await fetchRetry429(withBase('/sparql'), { method: 'POST', headers: buildHeaders(), body: update });
  if (res.status === 401) {
    const wasAuthenticated = getAccessToken() !== null;
    const refreshed = await tryRefreshToken();
    if (refreshed) {
      res = await fetchRetry429(withBase('/sparql'), { method: 'POST', headers: buildHeaders(), body: update });
    } else {
      clearTokens();
      if (wasAuthenticated) {
        window.dispatchEvent(new CustomEvent('auth-expired'));
      }
    }
  }
  if (!res.ok) {
    const msg = await extractErrorMessage(res);
    const err = new ApiError(msg);
    err.status = res.status;
    throw err;
  }
  return true;
}

// Users (admin) — legacy
export const listUsers = () => request('GET', '/api/users');
export const getUser = (id) => request('GET', `/api/users/${id}`);
export const deleteUser = (id) => request('DELETE', `/api/users/${id}`);

// Image uploads (multipart/form-data)
async function uploadImage(path, file) {
  const token = getAccessToken();
  const formData = new FormData();
  formData.append('file', file);
  const headers = {};
  if (token) headers['Authorization'] = `Bearer ${token}`;
  const res = await fetch(withBase(path), { method: 'PUT', headers, body: formData });
  if (!res.ok) {
    const msg = await extractErrorMessage(res);
    const err = new ApiError(msg);
    err.status = res.status;
    throw err;
  }
  const ct = res.headers.get('content-type') || '';
  return ct.includes('application/json') ? res.json() : res.text();
}

export const uploadUserAvatar = (file) => uploadImage('/api/users/me/avatar', file);
export const getUserAvatarUrl = (userId) => `${API_BASE}/api/users/${userId}/avatar`;

export const uploadOrgImage = (orgId, file) => uploadImage(`/api/organisations/${orgId}/image`, file);
export const getOrgImageUrl = (orgId) => `${API_BASE}/api/organisations/${orgId}/image`;

export const uploadDatasetImage = (datasetId, file) => uploadImage(`/api/datasets/${datasetId}/image`, file);
export const getDatasetImageUrl = (datasetId) => `${API_BASE}/api/datasets/${datasetId}/image`;

export const uploadOrgBanner = (orgId, file) => uploadImage(`/api/organisations/${orgId}/banner`, file);
export const getOrgBannerUrl = (orgId) => `${API_BASE}/api/organisations/${orgId}/banner`;

export const uploadDatasetBanner = (datasetId, file) => uploadImage(`/api/datasets/${datasetId}/banner`, file);
export const getDatasetBannerUrl = (datasetId) => `${API_BASE}/api/datasets/${datasetId}/banner`;

// Banner presets — select a built-in animated/gradient banner instead of
// uploading. Stored server-side as `banner_key = "preset:<id>"`; passing a
// null/empty preset clears the banner.
export const setOrgBannerPreset = (orgId, preset) =>
  request('PUT', `/api/organisations/${orgId}/banner-preset`, { preset: preset ?? null });
export const clearOrgBanner = (orgId) => setOrgBannerPreset(orgId, null);

export const setDatasetBannerPreset = (datasetId, preset) =>
  request('PUT', `/api/datasets/${datasetId}/banner-preset`, { preset: preset ?? null });
export const clearDatasetBanner = (datasetId) => setDatasetBannerPreset(datasetId, null);

// Assets
export const listAssets = (datasetId) =>
  request('GET', `/api/datasets/${datasetId}/assets`);

// Upload one file, optionally into a file-manager folder ("docs/reports").
export function uploadAsset(datasetId, file, onProgress, folder = '') {
  const token = getAccessToken();
  const formData = new FormData();
  if (folder) formData.append('folder', folder);
  formData.append('file', file);
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open('POST', withBase(`/api/datasets/${datasetId}/assets`));
    if (token) xhr.setRequestHeader('Authorization', `Bearer ${token}`);
    if (onProgress) {
      xhr.upload.addEventListener('progress', (e) => {
        if (e.lengthComputable) onProgress(e.loaded / e.total);
      });
    }
    xhr.onload = () => {
      if (xhr.status === 201) {
        resolve(JSON.parse(xhr.responseText));
      } else {
        let msg = xhr.responseText || 'Upload failed';
        try { msg = JSON.parse(msg).message || msg; } catch { /* plain-text error body */ }
        const err = new ApiError(msg);
        err.status = xhr.status;
        reject(err);
      }
    };
    xhr.onerror = () => reject(new Error('Network error'));
    xhr.send(formData);
  });
}

// File-manager folders. GET works anonymously for public datasets.
export const listAssetFolders = (datasetId) =>
  request('GET', `/api/datasets/${datasetId}/folders`);

export const createAssetFolder = (datasetId, path) =>
  request('POST', `/api/datasets/${datasetId}/folders`, { path });

export const renameAssetFolder = (datasetId, from, to) =>
  request('PATCH', `/api/datasets/${datasetId}/folders`, { from, to });

export const deleteAssetFolder = (datasetId, path, recursive = false) =>
  request(
    'DELETE',
    `/api/datasets/${datasetId}/folders?path=${encodeURIComponent(path)}${recursive ? '&recursive=true' : ''}`
  );

// Move (folder) and/or rename (filename) an asset; absent keys keep their value.
export const moveAsset = (
  datasetId,
  assetId,
  { folder, filename }: { folder?: string; filename?: string } = {}
) => {
  const body: Record<string, string> = {};
  if (folder !== undefined) body.folder = folder;
  if (filename !== undefined) body.filename = filename;
  return request('PATCH', `/api/datasets/${datasetId}/assets/${assetId}`, body);
};

export const deleteAsset = (datasetId, assetId) =>
  request('DELETE', `/api/datasets/${datasetId}/assets/${assetId}`);

export const updateAssetVisibility = (datasetId, assetId, isPublic) =>
  request('PUT', `/api/datasets/${datasetId}/assets/${assetId}/visibility`, { public: isPublic });

export const updateAssetMetadata = (datasetId, assetId, data) =>
  request('PATCH', `/api/datasets/${datasetId}/assets/${assetId}`, data);

// The asset's typed metadata (dimensions, duration, page/point/sheet/row counts, panorama, sha256,
// bbox, thumbnail IRI, schema_class) the triplestore derived on upload. Optional-auth, like the
// linked-data endpoint, so it works for public assets without a token.
export const assetMetadata = (datasetId, assetId) =>
  request('GET', `/api/datasets/${datasetId}/assets/${assetId}/metadata`);

// Fetch raw asset content with auth headers via the API endpoint. Returns a Response.
export function fetchAssetContent(datasetId, assetId) {
  return fetchWithToken(`${API_BASE}/api/datasets/${datasetId}/assets/${assetId}`, {}, fetch);
}

// Auth state
export function isLoggedIn() {
  return !!getAccessToken();
}

// ── Model Registry (OWL/RDFS ontologies and SKOS vocabularies) ─────────────────
// Each entry carries a `kind` ("data-model" | "vocabulary"), auto-detected on upload.

/** A licence by name and canonical URI. */
export interface ModelLicenseRef {
  name: string;
  uri: string;
}

/**
 * Licence and attribution of the content a registry entry or version holds:
 * set for the bundled standard vocabularies the server seeds (and drafts
 * copied from them), `null` otherwise. Registry metadata, not part of the
 * stored graph. Mirrors `ContentAttribution` in src/data_models/models.rs.
 */
export interface ModelAttribution {
  /** The bundled file, relative to /vocab/ (e.g. "dcat/2.0.0.ttl"). */
  file: string;
  /** Empty when no licence is known (a DOAP copy seeded by 0.7.0 or earlier). */
  licenses: ModelLicenseRef[];
  /** Copyright notices or, where a source states none, its creator credit. */
  copyright: string[];
  /** The statement the licence asks every copy to carry, verbatim. */
  notice: string | null;
  /** The source document's status (the W3C Document License asks for it). */
  status: string | null;
  source_url: string;
  specification_url: string | null;
  /** How the bundled file differs from its source. */
  changes: string | null;
  /** How the stored copy relates to the bundled file. */
  stored_copy: string;
  /**
   * The server checked that the stored triples are the bundled file's.
   * False for drafts, branches, merges, rebases and edited copies, which may
   * have been modified. Absent from older servers' records.
   */
  unchanged?: boolean;
  remarks: string | null;
  /** The rights holder allows no altered copies (IMBOR). */
  no_derivatives: boolean;
  /** The bundled file's own comment header, verbatim. */
  header: string | null;
  /** Full attribution and licence texts (/vocab/NOTICE.md on this server). */
  notice_url: string;
}

export const listDataModels = () => request('GET', '/api/models');

// A prefix candidate derived from an on-platform registered model/vocabulary.
// Shape lines up with PrefixCandidate in prefixService so the search panel can
// merge these straight into its result list.
export type PlatformPrefix = {
  prefix: string;
  namespace: string;
  title?: string;
  description?: string;
  source: 'platform';
  kind?: 'data-model' | 'vocabulary';
};

// Turn a model title (or id) into a short, valid prefix label: lowercase,
// alnum/underscore, must start with a letter. Falls back to "ns" if nothing usable.
function slugifyPrefix(raw: string): string {
  const base = (raw || '').toLowerCase().replace(/[^a-z0-9]+/g, '');
  const trimmed = base.replace(/^[^a-z]+/, '');
  return (trimmed || base || 'ns').slice(0, 24);
}

/**
 * On-platform prefixes derived from the model registry. For every registered
 * model/vocabulary that declares a `namespace`, yields a prefix candidate whose
 * label is slugified from the model title (falling back to its id). Best-effort:
 * returns [] if the registry can't be loaded (e.g. anonymous user). De-duplicates
 * by namespace and disambiguates colliding prefix labels with a numeric suffix.
 */
export async function listPlatformPrefixes(): Promise<PlatformPrefix[]> {
  let models: any[];
  try {
    models = await listDataModels();
  } catch {
    return [];
  }
  if (!Array.isArray(models)) return [];

  const out: PlatformPrefix[] = [];
  const seenNs = new Set<string>();
  const usedPrefixes = new Set<string>();
  for (const m of models) {
    const namespace = (m?.namespace || '').trim();
    if (!namespace || seenNs.has(namespace)) continue;
    seenNs.add(namespace);

    let prefix = slugifyPrefix(m?.title || m?.id || '');
    if (usedPrefixes.has(prefix)) {
      let i = 2;
      while (usedPrefixes.has(`${prefix}${i}`)) i++;
      prefix = `${prefix}${i}`;
    }
    usedPrefixes.add(prefix);

    out.push({
      prefix,
      namespace,
      title: m?.title || undefined,
      description: m?.description || undefined,
      source: 'platform',
      kind: m?.kind === 'vocabulary' ? 'vocabulary' : 'data-model',
    });
  }
  return out;
}

export const createDataModel = (data) => request('POST', '/api/models', data);
export const getDataModel = (id) => request('GET', `/api/models/${id}`);
export const deleteDataModel = (id) => request('DELETE', `/api/models/${id}`);
export const updateDataModel = (id, data) => request('PATCH', `/api/models/${id}`, data);

export const listDataModelVersions = (id) => request('GET', `/api/models/${id}/versions`);
export const getDataModelVersion = (id, ver) => request('GET', `/api/models/${id}/versions/${ver}`);
/**
 * Delete one model version (admins, and publishers who may write the entry).
 * A published version answers 409 unless `force`; datasets depending on it
 * answer 409 whatever `force` says. The 409 body (on `err.body`) carries
 * `reasons` and `force_allowed`.
 */
export const deleteDataModelVersion = (id, ver, force = false) =>
  request('DELETE', `/api/models/${id}/versions/${ver}${force ? '?force=true' : ''}`);
export const updateDataModelVersionNotes = (id, ver, notes) => request('PATCH', `/api/models/${id}/versions/${ver}`, { notes });
export const stageDataModelVersion = (id, ver) => request('POST', `/api/models/${id}/versions/${ver}/stage`);
export const publishDataModelVersion = (id, ver) => request('POST', `/api/models/${id}/versions/${ver}/publish`);
export const createDataModelDraft = (id, fromVer, targetVer) =>
  request('POST', `/api/models/${id}/versions/${fromVer}/draft`, { target_version: targetVer });
export const getDataModelDiff = (id, from, to) =>
  request('GET', `/api/models/${id}/diff?from=${encodeURIComponent(from)}&to=${encodeURIComponent(to)}`);
export const getDataModelCollaborators = (id) => request('GET', `/api/models/${id}/collaborators`);
/** Datasets that declare conformance to this model, with their pinned version and whether a newer one is published. */
export const getDataModelDependents = (id) => request('GET', `/api/models/${id}/dependents`);
/** The dataset's resolved conformance layer (model version, latest published, update_available, shapes). */
export const getDatasetConformance = (id) => request('GET', `/api/datasets/${id}/conformance`);
export const getDataModelBranches = (id) => request('GET', `/api/models/${id}/branches`);
export const getDataModelCommits = (id, branch) =>
  request('GET', `/api/models/${id}/commits${branch ? `?branch=${encodeURIComponent(branch)}` : ''}`);
export const createDataModelBranch = (id, branch, fromVersion, targetVersion) =>
  request('POST', `/api/models/${id}/branches`, { branch, from_version: fromVersion, target_version: targetVersion || undefined });
export const previewDataModelMerge = (id, from, into) =>
  request('GET', `/api/models/${id}/merge/preview?from=${encodeURIComponent(from)}&into=${encodeURIComponent(into)}`);
export const mergeDataModel = (id, body) => request('POST', `/api/models/${id}/merge`, body);
/** Phase 6 — stage/publish/deprecate a single subgraph of a version. */
export const subgraphActionDataModel = (id, ver, action: 'stage' | 'publish' | 'deprecate', graph) =>
  request('POST', `/api/models/${id}/versions/${ver}/subgraph/${action}`, { graph });

export function uploadDataModelVersion(id, file, versionOverride, notes, merge, isPublic) {
  const token = getAccessToken();
  const headers = {};
  if (token) headers['Authorization'] = `Bearer ${token}`;
  const form = new FormData();
  form.append('file', file);
  if (versionOverride) form.append('version', versionOverride);
  if (notes) form.append('notes', notes);
  if (merge) form.append('merge', 'true');
  form.append('is_public', isPublic ? 'true' : 'false');
  return fetch(`${API_BASE}/api/models/${id}/versions`, { method: 'POST', headers, body: form })
    .then(async (res) => {
      if (!res.ok) {
        const msg = await res.text().then(t => {
          try { return JSON.parse(t).message || t; } catch { return t; }
        });
        const err = new ApiError(msg);
        err.status = res.status;
        throw err;
      }
      return res.json();
    });
}

// `graphs: 'named'` (with `trig` or `nquads`) keeps the sub-graphs of the
// version apart, each under its own graph IRI, instead of merging them.
export function getDataModelVersionDataUrl(id, ver, format, graph, graphs: '' | 'named' = '') {
  let url = withBase(`/api/models/${id}/versions/${ver}/data?format=${format || 'trig'}`);
  if (graph) url += `&graph=${encodeURIComponent(graph)}`;
  if (graphs) url += `&graphs=${graphs}`;
  return url;
}

// ─── OAuth / SSO ──────────────────────────────────────────────────────────────

/** List active SSO providers (public — no auth required). */
export const getOauthProviders = () =>
  request('GET', '/api/auth/oauth/providers');

// ─── Admin: OAuth provider management ────────────────────────────────────────

export const adminListOauthProviders = () =>
  request('GET', '/api/admin/oauth/providers');

export const adminGetOauthProvider = (id) =>
  request('GET', `/api/admin/oauth/providers/${id}`);

export const adminCreateOauthProvider = (data) =>
  request('POST', '/api/admin/oauth/providers', data);

export const adminUpdateOauthProvider = (id, data) =>
  request('PUT', `/api/admin/oauth/providers/${id}`, data);

export const adminDeleteOauthProvider = (id) =>
  request('DELETE', `/api/admin/oauth/providers/${id}`);

/** Read IdP metadata from `{ url }` (https) or `{ xml }` into provider fields. */
export const adminReadSamlMetadata = (data: { url?: string; xml?: string }) =>
  request('POST', '/api/admin/oauth/saml-metadata', data);

/** Our entity ID, endpoints and SP keys, and the IdP certificates. */
export const adminSamlOverview = (id) =>
  request('GET', `/api/admin/oauth/providers/${id}/saml`);

/** Add an SP key: generated, or `{ private_key, certificate }`. */
export const adminCreateSamlKey = (id, data = {}) =>
  request('POST', `/api/admin/oauth/providers/${id}/saml/keys`, data);

export const adminActivateSamlKey = (id, kid) =>
  request('POST', `/api/admin/oauth/providers/${id}/saml/keys/${encodeURIComponent(kid)}/activate`, {});

export const adminDeleteSamlKey = (id, kid) =>
  request('DELETE', `/api/admin/oauth/providers/${id}/saml/keys/${encodeURIComponent(kid)}`);

// ─── Admin: Endpoint ACL ──────────────────────────────────────────────────────

export const listEndpointAclRules = () =>
  request('GET', '/api/admin/acl/endpoints');

export const createEndpointAclRule = (data) =>
  request('POST', '/api/admin/acl/endpoints', data);

export const updateEndpointAclRule = (id, data) =>
  request('PUT', `/api/admin/acl/endpoints/${id}`, data);

export const deleteEndpointAclRule = (id) =>
  request('DELETE', `/api/admin/acl/endpoints/${id}`);

// ─── Admin: Graph ACL ─────────────────────────────────────────────────────────

export const listGraphAclRules = (graphIri) => {
  const qs = graphIri ? `?graph_iri=${encodeURIComponent(graphIri)}` : '';
  return request('GET', `/api/admin/acl/graphs${qs}`);
};

export const grantGraphPermission = (data) =>
  request('POST', '/api/admin/acl/graphs', data);

export const revokeGraphPermission = (id) =>
  request('DELETE', `/api/admin/acl/graphs/${id}`);

// ─── Admin: Triple Security Labels ───────────────────────────────────────────

export const listTripleSecurityLabels = (graphIri) => {
  const qs = graphIri ? `?graph_iri=${encodeURIComponent(graphIri)}` : '';
  return request('GET', `/api/admin/acl/triples${qs}`);
};

export const createTripleSecurityLabel = (data) =>
  request('POST', '/api/admin/acl/triples', data);

export const deleteTripleSecurityLabel = (id) =>
  request('DELETE', `/api/admin/acl/triples/${id}`);

// ─── Admin: Prefix overrides ─────────────────────────────────────────────────
// What a prefix label means *on this deployment*, outranking the bundled
// community snapshot and the labels derived from the store's own datasets.

export interface PrefixOverride {
  label: string;
  namespace: string;
  created_by: string | null;
  created_at: string;
  updated_at: string;
}

/** The overrides this deployment has set, ordered by label. */
export const adminListPrefixOverrides = (): Promise<PrefixOverride[]> =>
  request('GET', '/api/admin/prefixes');

/**
 * Claim a label. Refused with 409 when the label already has an override —
 * the thrown ApiError's `body` then carries `{ error, label, namespace }`,
 * where `namespace` is what the label resolves to today.
 */
export const adminCreatePrefixOverride = (label: string, namespace: string): Promise<PrefixOverride> =>
  request('POST', '/api/admin/prefixes', { label, namespace });

/** Repoint a label, or create it if this deployment had no opinion of it yet. */
export const adminPutPrefixOverride = (label: string, namespace: string): Promise<PrefixOverride> =>
  request('PUT', `/api/admin/prefixes/${encodeURIComponent(label)}`, { namespace });

/**
 * Drop this deployment's opinion of a label. The prefix itself survives: it
 * falls back to whichever lower tier answers first.
 */
export const adminDeletePrefixOverride = (label: string) =>
  request('DELETE', `/api/admin/prefixes/${encodeURIComponent(label)}`);


// ─── Vocabulary search service (internal LOV) ────────────────────────────────
// Backed by the platform's own vocabulary catalog (bundled LOV snapshot +
// registered models/vocabularies) and term search engine — no external calls.

export interface VocabCatalogEntry {
  prefix: string;
  uri: string;
  nsp: string;
  titles: { value: string; lang?: string | null }[];
  descriptions: { value: string; lang?: string | null }[];
  tags: string[];
  homepage?: string | null;
  issued?: string | null;
  langs: string[];
  creators: string[];
  metrics: {
    occurrences_in_datasets: number;
    reused_by_datasets: number;
    reused_by_vocabularies: number;
    incoming_links: number;
  };
  versions: {
    name?: string | null;
    issued?: string | null;
    class_count: number;
    property_count: number;
    datatype_count: number;
    instance_count: number;
  }[];
  source: 'platform' | 'lov';
  model_id?: string | null;
  /** Its graph is in this instance's corpus (the image ships only
   *  vocabularies this platform may redistribute). */
  installable: boolean;
  /** The vocabulary's licence: the one its own graph declares or, where it
   *  names none, its publisher's published terms (`license_source`). LOV
   *  entries only; null status on platform entries. LOV's CC BY 4.0 covers
   *  only LOV's metadata, not the vocabularies. */
  license: string[];
  license_declared: string[];
  license_status: 'open' | 'restricted' | 'unrecognised' | 'copyright-only' | 'none' | null;
  /** This platform may redistribute it (and term-indexes it). */
  redistributable: boolean;
  /** `graph`: the licence fields are what the vocabulary's own graph states;
   *  `publisher-terms`: the graph names none and the publisher states its
   *  terms elsewhere (`license_source_url`). */
  license_source?: 'graph' | 'publisher-terms' | null;
  license_source_url?: string | null;
  /** The statement the licence requires on copies (a copyright line, the
   *  W3C or OGC document notice, …), whatever the licence's source. */
  license_notice?: string | null;
  /** Why an openly licensed vocabulary is still not redistributed. */
  redistribution_withheld?: string | null;
}

export interface VocabTermHit {
  iri: string;
  local_name: string;
  prefixed: string;
  ttype: string;
  vocab: string;
  labels: string;
  secondary: string;
  tags: string[];
  source: string;
  model_id: string;
  score: number;
}

export const listVocabularies = () => request('GET', '/api/vocab/list');

export const vocabInfo = (key: string) =>
  request('GET', `/api/vocab/info?vocab=${encodeURIComponent(key)}`);

export const vocabTags = () => request('GET', '/api/vocab/tags');

export const vocabStatus = () => request('GET', '/api/vocab/status');

export const searchVocabularies = (
  q: string,
  opts: { tag?: string; lang?: string; page?: number; pageSize?: number } = {},
) => {
  const params = new URLSearchParams();
  if (q) params.set('q', q);
  if (opts.tag) params.set('tag', opts.tag);
  if (opts.lang) params.set('lang', opts.lang);
  if (opts.page) params.set('page', String(opts.page));
  if (opts.pageSize) params.set('page_size', String(opts.pageSize));
  return request('GET', `/api/vocab/search?${params.toString()}`);
};

export const searchVocabTerms = (
  q: string,
  opts: {
    types?: string;
    vocab?: string;
    tag?: string;
    source?: string;
    page?: number;
    pageSize?: number;
  } = {},
) => {
  const params = new URLSearchParams();
  if (q) params.set('q', q);
  if (opts.types) params.set('type', opts.types);
  if (opts.vocab) params.set('vocab', opts.vocab);
  if (opts.tag) params.set('tag', opts.tag);
  if (opts.source) params.set('source', opts.source);
  if (opts.page) params.set('page', String(opts.page));
  if (opts.pageSize) params.set('page_size', String(opts.pageSize));
  return request('GET', `/api/vocab/terms/search?${params.toString()}`);
};

export const autocompleteVocabTerms = (q: string, types?: string) => {
  const params = new URLSearchParams({ q });
  if (types) params.set('type', types);
  return request('GET', `/api/vocab/terms/autocomplete?${params.toString()}`);
};

export const suggestVocabTerms = (q: string) =>
  request('GET', `/api/vocab/terms/suggest?q=${encodeURIComponent(q)}`);

export const recommendVocabularies = (body: {
  terms: { term: string; category?: 'class' | 'property' | 'all' }[];
  preferred_vocabs?: Record<string, number>;
  per_term_limit?: number;
}) => request('POST', '/api/vocab/recommend', body);

export const installVocabulary = (vocab: string) =>
  request('POST', '/api/vocab/install', { vocab });

// ─── Prefix service (internal prefix.cc) ─────────────────────────────────────

export const searchPrefixService = (q: string, limit = 25) =>
  request('GET', `/api/prefixes?q=${encodeURIComponent(q)}&limit=${limit}`);

export const expandCurie = (curie: string) =>
  request('GET', `/api/prefixes/expand?curie=${encodeURIComponent(curie)}`);

export const shrinkIri = (iri: string) =>
  request('GET', `/api/prefixes/shrink?iri=${encodeURIComponent(iri)}`);

/**
 * What a label resolves to right now, and from which tier — `admin` (an
 * override set here), `platform`, `seeded`, `dataset` or `cache`. Resolves
 * through the tiers in order, so it answers "what would this prefix mean if I
 * used it today?" rather than "is there an override for it?".
 *
 * A label nothing knows gets a 404, which callers read as "undefined so far"
 * rather than as a failure.
 */
export const lookupPrefixLabel = (label: string): Promise<ResolvedPrefixLookup> =>
  request('GET', `/api/prefixes/${encodeURIComponent(label)}`);

export interface ResolvedPrefixLookup {
  prefix: string;
  namespace: string;
  source: string;
}

// ─── Identity policy (owl:sameAs) — docs/reasoning.md "Identity policy" ─────────

export type IdentityPolicyName = 'sameas-off' | 'sameas-narrow' | 'sameas-full';
export type IdentityScope = 'dataset' | 'organisation';

/** `GET/PUT/DELETE /api/{datasets|organisations}/:id/identity`. */
export interface IdentityPolicyState {
  scope: IdentityScope;
  id: string;
  /** The policy in force. */
  policy: IdentityPolicyName;
  /** Where it comes from: this resource's own setting, its organisation, or the built-in default. */
  source: 'dataset' | 'organisation' | 'default';
  /** This resource's own setting; null when it inherits. */
  setting: IdentityPolicyName | null;
  description: string;
  /** Correspondence predicates that are never identity, whatever the policy. */
  never_identity: string[];
  options: { policy: IdentityPolicyName; description: string }[];
}

const identityPath = (scope: IdentityScope, id: string) =>
  `/api/${scope === 'dataset' ? 'datasets' : 'organisations'}/${encodeURIComponent(id)}/identity`;

export const getIdentityPolicy = (scope: IdentityScope, id: string): Promise<IdentityPolicyState> =>
  request('GET', identityPath(scope, id));
export const setIdentityPolicy = (scope: IdentityScope, id: string, policy: IdentityPolicyName): Promise<IdentityPolicyState> =>
  request('PUT', identityPath(scope, id), { policy });
/** Drop the resource's own setting: back to the organisation's or the default. */
export const clearIdentityPolicy = (scope: IdentityScope, id: string): Promise<IdentityPolicyState> =>
  request('DELETE', identityPath(scope, id));


// ─── Uploads with progress ───────────────────────────────────────────────────
// XMLHttpRequest, not fetch, because only XHR reports upload progress. Same
// auth as uploadAsset (the HttpOnly cookie, plus the in-memory bearer token
// when there is one). A non-2xx answer rejects with an ApiError carrying the
// parsed JSON body, so a caller can show a refusal's report (a strict
// container import's `validation`, say) and not just its sentence.
export function xhrSend(
  method: string,
  path: string,
  body: XMLHttpRequestBodyInit,
  opts: { contentType?: string; onProgress?: (fraction: number) => void } = {},
): Promise<any> {
  const token = getAccessToken();
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open(method, withBase(path));
    xhr.withCredentials = true;
    if (token) xhr.setRequestHeader('Authorization', `Bearer ${token}`);
    if (opts.contentType) xhr.setRequestHeader('Content-Type', opts.contentType);
    if (opts.onProgress) {
      const report = opts.onProgress;
      xhr.upload.addEventListener('progress', (e) => {
        if (e.lengthComputable && e.total > 0) report(e.loaded / e.total);
      });
    }
    xhr.onload = () => {
      let parsed: any = null;
      try { parsed = xhr.responseText ? JSON.parse(xhr.responseText) : null; } catch { /* not JSON */ }
      if (xhr.status >= 200 && xhr.status < 300) {
        resolve(parsed ?? xhr.responseText);
        return;
      }
      const msg = (parsed && (parsed.message || parsed.error || parsed.detail))
        || xhr.responseText?.replace(/<[^>]+>/g, ' ').replace(/\s+/g, ' ').trim()
        || xhr.statusText
        || 'Request failed';
      const err = new ApiError(msg);
      err.status = xhr.status;
      err.body = parsed;
      reject(err);
    };
    xhr.onerror = () => reject(new Error('Network error'));
    xhr.send(body);
  });
}

// ─── Linked Data Event Streams ───────────────────────────────────────────────
export interface LdesRetention {
  full_log_duration?: string;
  version_amount?: number;
  version_duration?: string;
  version_delete_duration?: string;
  starting_from?: string;
}
export interface LdesConfig {
  dataset_id: string;
  enabled: boolean;
  configured: boolean;
  page_size: number;
  polling_interval: number;
  retention: LdesRetention | null;
  members: number;
  sealed_nodes: number;
  created_at: string | null;
  stream: string;
  can_write: boolean;
}
export const getLdesConfig = (datasetId: string): Promise<LdesConfig> =>
  request('GET', `/api/datasets/${encodeURIComponent(datasetId)}/ldes/config`);
/** Enable or disable the stream; `retention: {}` clears the policy, absent leaves it. */
export const putLdesStream = (datasetId: string, body: {
  enabled: boolean; page_size?: number; polling_interval?: number; retention?: LdesRetention;
}) => request('PUT', `/api/datasets/${encodeURIComponent(datasetId)}/ldes`, body);
/** Run a sync now (adds the job when it is new). Answers the run's report. */
export const runLdesSync = (body: { url: string; dataset_id: string; graph_iri: string }) =>
  request('POST', '/api/ldes/sync', body);
export interface LdesSyncJob {
  dataset_id: string;
  dataset_name: string | null;
  source_url: string;
  graph_iri: string | null;
  created_by: string | null;
  last_timestamp: string | null;
  members_applied: number;
  synced_at: string | null;
  last_run_at: string | null;
  last_status: 'ok' | 'error' | null;
  last_error: string | null;
  last_report: Record<string, any> | null;
  /** When the job runs on its own: `auto` waits the stream's ldes:pollingInterval, `interval` `interval_secs`. */
  schedule?: LdesSchedule;
  interval_secs?: number | null;
  /** The scheduler's next run; null while the schedule is off or paused. */
  next_run_at?: string | null;
  consecutive_failures?: number;
  /** Set when the owner could no longer have the job run; `last_error` says why. */
  paused_at?: string | null;
}
export type LdesSchedule = 'off' | 'auto' | 'interval';
export const adminListLdesSyncs = (): Promise<LdesSyncJob[]> => request('GET', '/api/admin/ldes/syncs');
export const adminForgetLdesSync = (datasetId: string, url: string) =>
  request('DELETE', `/api/admin/ldes/syncs?dataset_id=${encodeURIComponent(datasetId)}&url=${encodeURIComponent(url)}`);
/** Set when a job runs on its own (at least every 60 s); also resumes a paused job. Answers the job. */
export const adminSetLdesSyncSchedule = (
  datasetId: string, url: string, body: { schedule: LdesSchedule; interval_secs?: number },
): Promise<LdesSyncJob> =>
  request('PUT', `/api/admin/ldes/syncs/schedule?dataset_id=${encodeURIComponent(datasetId)}&url=${encodeURIComponent(url)}`, body);

// ─── Linked-document containers (ICDD) ───────────────────────────────────────
export const listContainerProfiles = () => request('GET', '/api/containers/profiles');
/** Import a container archive into a dataset; `strict` refuses (422 + `validation`) a non-conformant one. */
export const importContainer = (
  datasetId: string, file: Blob, opts: { strict?: boolean; profile?: string } = {},
  onProgress?: (f: number) => void,
) => {
  const q = new URLSearchParams();
  if (opts.profile) q.set('profile', opts.profile);
  if (opts.strict) q.set('strict', 'true');
  const qs = q.toString();
  return xhrSend('POST', `/api/datasets/${encodeURIComponent(datasetId)}/containers/import${qs ? `?${qs}` : ''}`,
    file, { contentType: 'application/zip', onProgress });
};
/** Validate a container without storing anything: `{profile, conforms, violations, warnings, findings}`. */
export const validateContainer = (file: Blob, onProgress?: (f: number) => void, profile?: string) =>
  xhrSend('POST', `/api/containers/validate${profile ? `?profile=${encodeURIComponent(profile)}` : ''}`,
    file, { contentType: 'application/zip', onProgress });
/**
 * Export a dataset as a container. The archive comes back with the export's
 * own validation in headers (X-Container-Conforms / -Validation / -Findings),
 * which a plain download link would hide, so it is fetched here and the
 * caller saves the blob.
 */
export async function exportContainer(datasetId: string, profile = 'icdd'): Promise<{
  blob: Blob; filename: string; headers: { conforms: string | null; validation: string | null; findings: string | null };
}> {
  const res = await fetchRetry429(
    withBase(`/api/datasets/${encodeURIComponent(datasetId)}/containers/export?profile=${encodeURIComponent(profile)}`),
    { credentials: 'include' },
  );
  if (!res.ok) {
    const { message, body } = await extractError(res);
    const err = new ApiError(message);
    err.status = res.status;
    err.body = body;
    throw err;
  }
  const cd = res.headers.get('content-disposition') || '';
  const m = /filename="?([^";]+)"?/i.exec(cd);
  return {
    blob: await res.blob(),
    filename: m ? m[1] : `${datasetId}.icdd`,
    headers: {
      conforms: res.headers.get('x-container-conforms'),
      validation: res.headers.get('x-container-validation'),
      findings: res.headers.get('x-container-findings'),
    },
  };
}

// ─── CityJSON ingest ─────────────────────────────────────────────────────────
/** Convert (and with `preview`, only convert) a CityJSON file into a dataset graph. */
export const ingestCityJson = (
  datasetId: string, file: File,
  opts: { targetGraph?: string; publicAsset?: boolean; preview?: boolean } = {},
  onProgress?: (f: number) => void,
) => {
  const fd = new FormData();
  fd.append('file', file, file.name);
  if (opts.targetGraph) fd.append('target_graph', opts.targetGraph);
  if (opts.publicAsset) fd.append('public', 'true');
  return xhrSend('POST',
    `/api/datasets/${encodeURIComponent(datasetId)}/ingest/cityjson${opts.preview ? '?preview=true' : ''}`,
    fd, { onProgress });
};

// ─── Constraint specifications (IDS) ─────────────────────────────────────────
export const listSpecImporters = () => request('GET', '/api/shacl/importers');
export const listSpecExporters = () => request('GET', '/api/shacl/exporters');
/**
 * Import a specification document (IDS XML) as SHACL. A refused document
 * rejects with `err.body = {error, stage, problems}` — the audit report.
 */
export const importSpec = (
  format: string, xml: string,
  opts: { create?: boolean; name?: string; visibility?: string } = {},
) => {
  const q = new URLSearchParams();
  if (opts.create) q.set('create', 'true');
  if (opts.name) q.set('name', opts.name);
  if (opts.visibility) q.set('visibility', opts.visibility);
  const qs = q.toString();
  return requestRaw('POST', `/api/shacl/import/${encodeURIComponent(format)}${qs ? `?${qs}` : ''}`, xml, 'application/xml');
};
/** Export Turtle shapes: `{format, document, specification_count, verbatim_specifications, losses}`. */
export const exportSpec = (format: string, turtle: string, title?: string) =>
  requestRaw('POST', `/api/shacl/export/${encodeURIComponent(format)}${title ? `?title=${encodeURIComponent(title)}` : ''}`,
    turtle, 'text/turtle');

// ─── Admin: backups and the text index ───────────────────────────────────────
export const adminBackupStatus = () => request('GET', '/api/admin/backup/status');
export const adminListBackups = () => request('GET', '/api/admin/backup');
export const adminCreateBackup = () => request('POST', '/api/admin/backup', {});
export const adminVerifyBackup = (id: string) =>
  request('POST', `/api/admin/backup/${encodeURIComponent(id)}/verify`, {});
export const adminStageRestore = (id: string) =>
  request('POST', `/api/admin/backup/${encodeURIComponent(id)}/restore`, {});
export const adminCancelRestore = () => request('DELETE', '/api/admin/backup/restore');
export const textSearchStatus = () => request('GET', '/api/text-search/status');
export const textSearchReindex = () => request('POST', '/api/text-search/reindex', {});
// ─── Dataset reasoning — docs/reasoning.md, docs/owl2-dl.md ─────────────────────

export type EntailmentRegime = 'rdfs' | 'owl2-rl' | 'owl2-el' | 'owl2-ql' | 'owl2-dl' | 'skos';
export type MaterializeRegime = Exclude<EntailmentRegime, 'skos'>;

/** What the last run of a dataset's stored SWRL rules did. */
export interface RulesReport {
  rule_graphs: string[];
  rules: number;
  target_graph: string;
  triples_inferred: number;
  rounds: number;
  converged: boolean;
  error?: string | null;
  ran_at: string;
}

/** `GET /api/datasets/:id/entailment`. */
export interface EntailmentState {
  dataset_id: string;
  regime: EntailmentRegime | null;
  mode: 'materialize' | 'off';
  graph?: string;
  updated_at?: string;
  last_run_at?: string | null;
  last_triples?: number | null;
  consistent?: boolean | null;
  inconsistency?: { rule: string; detail: string } | null;
  /** queued | running | ok | inconsistent | not_converged | not_in_profile | unavailable | timeout | too_large | failed */
  status?: string | null;
  error?: string | null;
  backend?: string | null;
  complete?: boolean | null;
  /** `owl2-rl` / `skos`: also derive `x owl:sameAs x` for every term. */
  eq_ref?: boolean;
  identity: IdentityPolicyName;
  identity_source: 'dataset' | 'organisation' | 'default';
  identity_options: IdentityPolicyName[];
  reasoning_sources: string[];
  /** The server's OWL 2 DL backend; null: `owl2-dl` is unavailable. */
  dl_backend: string | null;
  inference_graph: string;
  rules: { graphs: string[]; count: number; error: string | null; last_run: RulesReport | null } | null;
}

export const getEntailment = (datasetId: string): Promise<EntailmentState> =>
  request('GET', `/api/datasets/${encodeURIComponent(datasetId)}/entailment`);
export const setEntailment = (
  datasetId: string,
  body: { regime: EntailmentRegime; mode: 'materialize' | 'off'; eq_ref?: boolean },
) => request('PUT', `/api/datasets/${encodeURIComponent(datasetId)}/entailment`, body);

/** One axiom construct a regime left out (outside its profile). */
export interface IgnoredConstruct { construct: string; count: number; example?: string | null }

/** `POST /api/reasoning/materialize` (200). */
export interface MaterializeReport {
  regime: string;
  triples_added: number;
  iterations: number;
  elapsed_ms: number;
  target_graph: string;
  sources: string[] | null;
  consistent: boolean | null;
  ignored?: IgnoredConstruct[];
  /** The identity policy the run applied. */
  identity?: IdentityPolicyName;
  backend?: string;
  backend_version?: string | null;
  complete?: boolean;
  warnings?: string[];
}

/** The 202 answer of an `?async=true` run. */
export interface QueuedJob { job_id: string; status: string; location: string }

export const materializeEntailment = (
  body: { regime: MaterializeRegime; dataset?: string; target_graph?: string; source_graphs?: string[]; eq_ref?: boolean; identity?: IdentityPolicyName },
  runAsync = false,
): Promise<MaterializeReport | QueuedJob> =>
  request('POST', `/api/reasoning/materialize${runAsync ? '?async=true' : ''}`, body);

export type CheckTask = 'consistency' | 'entailment' | 'satisfiability' | 'profile';

/** `POST /api/reasoning/check` (200). */
export interface CheckResult {
  task: CheckTask;
  result: 'true' | 'false' | 'unknown';
  regime: string;
  backend: string;
  backend_version?: string | null;
  complete: boolean;
  sources: string[] | null;
  warnings?: string[];
  detail?: string;
  in_profile?: boolean;
  violations?: { rule: string; detail: string }[];
  consistent?: boolean | null;
  rule?: string;
}

export const reasoningCheck = (
  body: { task: CheckTask; dataset?: string; source_graphs?: string[]; premise?: string; conclusion?: string; class?: string; identity?: IdentityPolicyName },
  runAsync = false,
): Promise<CheckResult | QueuedJob> =>
  request('POST', `/api/reasoning/check${runAsync ? '?async=true' : ''}`, body);

/** A background materialisation or check. */
export interface ReasoningJob {
  id: string;
  kind: 'materialize' | 'check';
  dataset: string | null;
  status: 'queued' | 'running' | 'succeeded' | 'failed';
  created_at: string;
  started_at: string | null;
  finished_at: string | null;
  http_status: number | null;
  result: Record<string, unknown> | null;
}

export const listReasoningJobs = (datasetId?: string): Promise<{ jobs: ReasoningJob[] }> =>
  request('GET', `/api/reasoning/jobs${datasetId ? `?dataset=${encodeURIComponent(datasetId)}` : ''}`);
export const getReasoningJob = (jobId: string): Promise<ReasoningJob> =>
  request('GET', `/api/reasoning/jobs/${encodeURIComponent(jobId)}`);
/** Triples per shared entailment graph, and the server's DL backend (null: owl2-dl unavailable). */
export const getReasoningStatus = (): Promise<{ graphs: Record<string, number>; dl_backend: string | null }> =>
  request('GET', '/api/reasoning/status');
/** The OWL 2 QL rewriting of a query (not run). */
export const rewriteQuery = (query: string, regime = 'owl2-ql', dataset?: string): Promise<{ rewritten: string }> =>
  request('POST', '/api/reasoning/rewrite', dataset ? { query, regime, dataset } : { query, regime });

// ─── SWRL — docs/swrl.md ─────────────────────────────────────────────────────────

export type SwrlFormat = 'swrlapi' | 'text' | 'functional' | 'xml' | 'rdf' | 'ruleml';

export interface SwrlRuleSetBody {
  label?: string;
  rules: string;
  format: SwrlFormat;
  rdf_format?: string;
  base_iri?: string;
  prefixes?: Record<string, string>;
}

/** A rule set kept in the dataset's managed rules graph. */
export interface SwrlRuleSet {
  id: string;
  iri: string;
  label: string | null;
  format: SwrlFormat | null;
  source: string | null;
  options: { rdf_format?: string | null; base_iri?: string | null; prefixes?: Record<string, string> };
  updated_at: string | null;
  updated_by: string | null;
  rules: { iri: string; functional: string | null }[];
}

export interface DatasetRules {
  dataset_id: string;
  graph: string;
  can_write: boolean;
  sets: SwrlRuleSet[];
  other: { graph: string; rules: { iri: string | null; functional: string }[]; error: string | null }[];
  inference_graph: string;
  last_run: RulesReport | null;
  formats: string[];
}

/** What running a dataset's rules again did. */
export interface RulesRun { regime: string | null; queued: boolean; report: RulesReport | null; error: string | null }

const rulesPath = (datasetId: string) => `/api/datasets/${encodeURIComponent(datasetId)}/rules`;
export const listDatasetRules = (datasetId: string): Promise<DatasetRules> => request('GET', rulesPath(datasetId));
export const createDatasetRules = (datasetId: string, body: SwrlRuleSetBody): Promise<{ id: string; rules: number; run: RulesRun }> =>
  request('POST', rulesPath(datasetId), body);
export const updateDatasetRules = (datasetId: string, setId: string, body: SwrlRuleSetBody): Promise<{ id: string; rules: number; run: RulesRun }> =>
  request('PUT', `${rulesPath(datasetId)}/${encodeURIComponent(setId)}`, body);
export const deleteDatasetRules = (datasetId: string, setId: string): Promise<{ deleted: string; run: RulesRun }> =>
  request('DELETE', `${rulesPath(datasetId)}/${encodeURIComponent(setId)}`);
export const runDatasetRules = (datasetId: string): Promise<RulesRun> => request('POST', `${rulesPath(datasetId)}/run`);

/** `POST /api/swrl/execute` (200). */
export interface SwrlExecuteReport {
  rules_count: number;
  iterations: number;
  triples_inferred: number;
  converged: boolean;
  stop_reason: 'fixpoint' | 'max_iterations' | 'timeout';
  rule_results?: { rule_name: string; sparql: string; success: boolean; error: string | null }[];
  target_graph?: string | null;
  sources?: string[] | null;
  regime?: string;
  rounds?: number;
  regime_triples?: number;
  [k: string]: unknown;
}

export const executeSwrl = (body: SwrlRuleSetBody & {
  dataset?: string; source_graphs?: string[]; target_graph?: string; regime?: MaterializeRegime; max_iterations?: number; identity?: IdentityPolicyName;
}): Promise<SwrlExecuteReport> => request('POST', '/api/swrl/execute', body);

// ─── ShEx — docs/shex.md ─────────────────────────────────────────────────────────

export type ShexStatus = 'Conformant' | { NonConformant: string };
export interface ShexResult { focus_node: string; shape: string; status: ShexStatus }
export interface ShexReport { conforms: boolean; results: ShexResult[] }

export const validateShex = (
  datasetId: string | null,
  body: { schema: string; schema_format?: 'shexc' | 'shexj'; base?: string; shape_map?: string | { node: string; shape: string }[] },
): Promise<ShexReport> =>
  request('POST', datasetId ? `/api/datasets/${encodeURIComponent(datasetId)}/shex/validate` : '/api/shex/validate', body);

// ─── RDF Patch and the patch log — docs/versioning.md ───────────────────────────

/** `POST …/patch` and `POST …/log` (the latter adds `version`, `prev`). */
export interface PatchApplied {
  applied: boolean;
  id?: string | null;
  aborted?: boolean;
  /** The blocks committed and aborted, and the rows as written. */
  transactions?: {
    committed: number;
    aborted: number;
    add_rows: number;
    delete_rows: number;
    prefix_rows: number;
  };
  /** The net change: quads that were not there before, and that went. */
  added: number;
  removed: number;
  graphs?: string[];
  /** The write's last change-log sequence number, when capture recorded it. */
  seq?: number | null;
  reason?: string;
  version?: number;
  prev?: string | null;
}

export interface PatchLogEntry {
  version: number;
  id: string;
  prev?: string | null;
  kind?: 'patch' | 'version';
  author?: string | null;
  dataset_version?: string | null;
  default_graph?: string | null;
  graphs?: string[];
  created_at?: string;
  withheld?: boolean;
}

export interface PatchLog {
  name: string;
  init?: unknown;
  latest: { version: number; id: string } | null;
  entries: PatchLogEntry[];
}

const graphParam = (graph?: string | null) => (graph ? `?graph=${encodeURIComponent(graph)}` : '');
export const applyDatasetPatch = (datasetId: string, patch: string, graph?: string | null): Promise<PatchApplied> =>
  requestRaw('POST', `/api/datasets/${encodeURIComponent(datasetId)}/patch${graphParam(graph)}`, patch, 'application/rdf-patch');
export const appendDatasetPatchLog = (datasetId: string, patch: string, graph?: string | null): Promise<PatchApplied> =>
  requestRaw('POST', `/api/datasets/${encodeURIComponent(datasetId)}/log${graphParam(graph)}`, patch, 'application/rdf-patch');
export const getDatasetPatchLog = (datasetId: string, opts: { after?: number; limit?: number } = {}): Promise<PatchLog> => {
  const qs = new URLSearchParams();
  if (opts.after != null) qs.set('after', String(opts.after));
  if (opts.limit != null) qs.set('limit', String(opts.limit));
  const q = qs.toString();
  return request('GET', `/api/datasets/${encodeURIComponent(datasetId)}/log${q ? `?${q}` : ''}`);
};
/** One patch of the log, by log version or id, as text. */
export const getDatasetLogPatch = (datasetId: string, ref: string | number): Promise<string> =>
  request('GET', `/api/datasets/${encodeURIComponent(datasetId)}/log/patch/${encodeURIComponent(String(ref))}`);
/** Download links (same-origin, the session cookie authorises them). */
export const datasetLogPatchUrl = (datasetId: string, ref: string | number) =>
  withBase(`/api/datasets/${encodeURIComponent(datasetId)}/log/patch/${encodeURIComponent(String(ref))}`);
export const datasetLogInitUrl = (datasetId: string, format: 'trig' | 'nquads' = 'trig') =>
  withBase(`/api/datasets/${encodeURIComponent(datasetId)}/log/init${format === 'nquads' ? '?format=nquads' : ''}`);
export const datasetLogCurrentUrl = (datasetId: string) =>
  withBase(`/api/datasets/${encodeURIComponent(datasetId)}/log/current`);

// ─── Dataset version diff and retention ─────────────────────────────────────────

export interface DatasetVersionDiff {
  dataset_id: string;
  from: string;
  to: string;
  added: number;
  removed: number;
  graphs: { source_graph: string; added: number; removed: number; missing_on_other_side?: boolean; only_on_other_side?: boolean }[];
}

const diffPath = (datasetId: string, from: string, to: string) =>
  `/api/datasets/${encodeURIComponent(datasetId)}/versions/${encodeURIComponent(from)}/diff/${encodeURIComponent(to)}`;
/** Per-graph added/removed counts from `from` to `to` (a version, or `live`). */
export const diffDatasetVersions = (datasetId: string, from: string, to: string): Promise<DatasetVersionDiff> =>
  request('GET', diffPath(datasetId, from, to));
/** The same diff as an RDF Patch (text). */
export const diffDatasetVersionsPatch = (datasetId: string, from: string, to: string): Promise<string> =>
  request('GET', `${diffPath(datasetId, from, to)}?format=rdf-patch`);
export const datasetVersionDiffPatchUrl = (datasetId: string, from: string, to: string) =>
  withBase(`${diffPath(datasetId, from, to)}?format=rdf-patch`);
/** Keep the newest `keep` unpublished versions; delete the rest. */
export const gcDatasetVersions = (datasetId: string, keep: number): Promise<{ kept: number; deleted: string[] }> =>
  request('POST', `/api/datasets/${encodeURIComponent(datasetId)}/versions/gc`, { keep });
