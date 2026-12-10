// Canonical role / permission vocabularies for the UI.
//
// SINGLE SOURCE OF TRUTH for the frontend. These mirror the Rust enums in
// `src/auth/models.rs` (SystemRole, Role, ResourceRole, ApiScope, Visibility,
// graph-ACL permission, ACL principal types). Keep them in sync with the
// backend; dropdowns and gates should import from here rather than hardcoding
// string lists, so the two sides can't drift.

export type Option = { value: string; label: string };

/**
 * System account roles — `SystemRole` (`super_admin` is assignable only by a
 * super-admin). `guest` is the self-registered low-privilege tier; it was
 * missing here, so a guest-registered account rendered an EMPTY role select on
 * the admin users page and no endpoint-ACL rule could target the guest role —
 * on the very page that toggles guest self-registration. A vitest case pins
 * this list against the Rust enum.
 */
export const SYSTEM_ROLES: Option[] = [
  { value: 'guest', label: 'Guest' },
  { value: 'user', label: 'User' },
  { value: 'admin', label: 'Admin' },
  { value: 'super_admin', label: 'Super Admin' },
];

/** Org / group membership roles — `Role`. */
export const MEMBERSHIP_ROLES: Option[] = [
  { value: 'admin', label: 'Admin' },
  { value: 'member', label: 'Member' },
  { value: 'viewer', label: 'Viewer' },
];

/** Per-resource grant levels — `ResourceRole`. Ordered weakest→strongest. */
export const RESOURCE_ROLES: Option[] = [
  { value: 'viewer', label: 'Viewer' },
  { value: 'editor', label: 'Editor' },
  { value: 'admin', label: 'Admin' },
];

/** Numeric rank for comparing resource roles (higher = stronger). */
export const RESOURCE_ROLE_RANK: Record<string, number> = { viewer: 1, editor: 2, admin: 3 };

/** API-token scopes — `ApiScope`. */
export const TOKEN_SCOPES: Option[] = [
  { value: 'read', label: 'read' },
  { value: 'write', label: 'write' },
  { value: 'admin', label: 'admin' },
];

/** Named-graph ACL permissions — graph-ACL `permission`. */
export const GRAPH_PERMISSIONS: Option[] = [
  { value: 'read', label: 'Read only' },
  { value: 'write', label: 'Write (includes read)' },
  { value: 'admin', label: 'Admin (includes write)' },
];

/** ACL principal types (endpoint & graph ACLs). `public` applies to graph ACLs only. */
export const ACL_PRINCIPAL_TYPES: Option[] = [
  { value: 'user', label: 'User' },
  { value: 'role', label: 'Role' },
  { value: 'organisation', label: 'Organisation' },
  { value: 'group', label: 'Group' },
];

/** Dataset visibility — `Visibility`. */
export const VISIBILITIES: Option[] = [
  { value: 'public', label: 'Public' },
  { value: 'members', label: 'Members only' },
  { value: 'private', label: 'Private' },
];

/** value → label lookup for visibility. */
export const VISIBILITY_LABEL: Record<string, string> =
  Object.fromEntries(VISIBILITIES.map((v) => [v.value, v.label]));

// ─── Effective dataset access (the People list) ──────────────────────────────
//
// Mirrors the backend rule `effective_dataset_role` in `src/auth/db.rs` for the
// people an owning organisation has: an explicit grant (direct, or through a team)
// REPLACES the membership default; the strongest of all grants wins; an org admin
// keeps a manage floor. What it does not model is listed in the parity test
// (`permissions.parity.test.ts`, "known differences").

/** One explicit grant on a dataset, as the grants endpoint returns it. */
export interface AccessGrant {
  principal_type: string;
  principal_id: string;
  role: string;
}

/** A member of an organisation, as the members endpoint returns it (shape varies). */
export interface OrgMemberLike {
  user_id?: string;
  user?: { id?: string; username?: string };
  username?: string;
  avatar_key?: string;
  role?: string;
}

/** A team of the owning organisation, with its members loaded. */
export interface TeamLike {
  id: string;
  name: string;
  members?: { user_id?: string; user?: { id?: string } }[];
}

/** A public user, for the add-person picker and for names of grantees. */
export interface UserLike {
  id: string;
  username?: string;
  avatar_key?: string;
}

/** What the page knows about the dataset's access setup. */
export interface AccessContext {
  /** `public` | `members` | `private`. */
  visibility?: string;
  /** "type:id" -> role, built from the grants. */
  grantMap: Record<string, string>;
  orgGroups: readonly TeamLike[];
}

export interface EffectiveAccess {
  /** Role granted to the user directly, if any. */
  direct: string | null;
  /** Roles granted through a team the user belongs to. */
  viaTeams: { name: string; role: string }[];
  /** The role the user ends up with, or null for none. */
  effective: string | null;
  /** The role membership alone would give (what clearing the grants falls back to). */
  default: string | null;
}

export interface PeopleRow extends EffectiveAccess {
  userId: string;
  username: string | undefined;
  avatar_key: string | undefined;
  orgRole: string | null | undefined;
  isOwner: boolean;
}

/** The strongest of the given roles, ignoring empty ones; null when none is left. */
export function strongestRole(roles: readonly (string | null | undefined)[]): string | null {
  return roles.filter(Boolean).sort((a, b) => RESOURCE_ROLE_RANK[b as string] - RESOURCE_ROLE_RANK[a as string])[0] || null;
}

/**
 * The role a member inherits from their org role when there is no explicit grant.
 * On a private dataset only an org admin keeps access.
 */
export function membershipDefaultRole(orgRole: string | null | undefined, visibility: string | undefined): string | null {
  if (!orgRole) return null;
  if (visibility === 'private' && orgRole !== 'admin') return null;
  if (orgRole === 'admin') return 'admin';
  if (orgRole === 'member') return 'editor';
  return 'viewer';
}

function teamHasMember(team: TeamLike, userId: string | undefined): boolean {
  return (team.members || []).some((m) => (m.user_id || m.user?.id) === userId);
}

/**
 * Resolve a user's effective access on a dataset: an explicit grant (direct or via
 * a team) replaces the membership default; the strongest of all grants wins; an
 * org admin keeps a manage floor.
 */
export function resolveEffectiveAccess(
  userId: string | undefined,
  orgRole: string | null | undefined,
  ctx: AccessContext,
): EffectiveAccess {
  const direct = ctx.grantMap[`user:${userId}`] || null;
  const viaTeams = ctx.orgGroups
    .filter((grp) => ctx.grantMap[`group:${grp.id}`] && teamHasMember(grp, userId))
    .map((grp) => ({ name: grp.name, role: ctx.grantMap[`group:${grp.id}`] }));
  const grantRoles = [direct, ...viaTeams.map((t) => t.role)].filter(Boolean);
  const base = grantRoles.length ? strongestRole(grantRoles) : membershipDefaultRole(orgRole, ctx.visibility);
  const floor = orgRole === 'admin' ? 'admin' : null;
  const effective = strongestRole([floor, base]);
  return { direct, viaTeams, effective, default: membershipDefaultRole(orgRole, ctx.visibility) };
}

export interface PeopleRowsInput extends AccessContext {
  dataset: { owner_type?: string; owner_id?: string } | null | undefined;
  orgMembers: readonly OrgMemberLike[];
  grants: readonly AccessGrant[];
  allUsers: readonly UserLike[];
  /** The signed-in user, used to name the owner when the public-user list lacks them. */
  currentUser: { id?: string; username?: string; avatar_key?: string } | null | undefined;
}

/**
 * Rows for the People list: every org member, plus any individually-granted user
 * who isn't an org member (e.g. a guest on a user-owned dataset). The owner of a
 * user-owned dataset has full control but is neither an org member nor an explicit
 * grantee, so they are added first as a non-editable owner row.
 */
export function buildPeopleRows(input: PeopleRowsInput): PeopleRow[] {
  const { dataset, orgMembers, grants, allUsers, currentUser } = input;
  const rows: PeopleRow[] = orgMembers.map((m) => {
    const userId = (m.user_id || m.user?.id) as string;
    return {
      userId,
      username: m.username || m.user?.username || userId,
      avatar_key: m.avatar_key,
      orgRole: m.role,
      isOwner: false,
      ...resolveEffectiveAccess(userId, m.role, input),
    };
  });
  const known = new Set(rows.map((r) => r.userId));
  if (dataset?.owner_type === 'user' && dataset.owner_id && !known.has(dataset.owner_id)) {
    const ownerId = dataset.owner_id;
    const u = allUsers.find((x) => x.id === ownerId);
    const ownerName = u?.username || (currentUser?.id === ownerId ? currentUser.username : ownerId);
    rows.unshift({
      userId: ownerId,
      username: ownerName,
      avatar_key: u?.avatar_key ?? (currentUser?.id === ownerId ? currentUser.avatar_key : undefined),
      orgRole: null,
      isOwner: true,
      direct: null,
      viaTeams: [],
      effective: 'admin',
      default: null,
    });
    known.add(ownerId);
  }
  for (const g of grants.filter((x) => x.principal_type === 'user' && !known.has(x.principal_id))) {
    const u = allUsers.find((x) => x.id === g.principal_id);
    rows.push({
      userId: g.principal_id,
      username: u?.username || g.principal_id,
      avatar_key: u?.avatar_key,
      orgRole: null,
      isOwner: false,
      ...resolveEffectiveAccess(g.principal_id, null, input),
    });
  }
  return rows;
}
