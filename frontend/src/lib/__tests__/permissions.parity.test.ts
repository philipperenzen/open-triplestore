// The frontend's role vocabulary calls itself the single source of truth and
// claims to mirror the Rust enums in src/auth/models.rs. Nothing checked that
// claim, and the two had drifted: SystemRole gained `Guest` and this side did
// not. Read the Rust source and compare, so the drift fails a test next time.
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import {
  MEMBERSHIP_ROLES,
  SYSTEM_ROLES,
  buildPeopleRows,
  membershipDefaultRole,
  resolveEffectiveAccess,
  type AccessContext,
  type AccessGrant,
  type OrgMemberLike,
  type TeamLike,
  type UserLike,
} from '../permissions';

const MODELS_RS = resolve(__dirname, '../../../../src/auth/models.rs');

/** Variant names of `pub enum <name> { … }` in models.rs, as snake_case. */
function rustEnumVariants(name: string): string[] {
  const src = readFileSync(MODELS_RS, 'utf8');
  const m = src.match(new RegExp(`pub enum ${name}\\s*\\{([^}]*)\\}`));
  if (!m) throw new Error(`enum ${name} not found in ${MODELS_RS}`);
  return m[1]
    .split('\n')
    .map((l) => l.replace(/\/\/.*$/, '').trim())
    .filter((l) => /^[A-Z][A-Za-z0-9]*,?$/.test(l))
    .map((l) => l.replace(/,$/, ''))
    .map((v) => v.replace(/([a-z0-9])([A-Z])/g, '$1_$2').toLowerCase());
}

describe('role vocabularies mirror the Rust enums', () => {
  it('SYSTEM_ROLES matches SystemRole', () => {
    const rust = rustEnumVariants('SystemRole').sort();
    const ts = SYSTEM_ROLES.map((o) => o.value).sort();
    expect(ts).toEqual(rust);
  });

  it('MEMBERSHIP_ROLES matches Role', () => {
    const rust = rustEnumVariants('Role').sort();
    const ts = MEMBERSHIP_ROLES.map((o) => o.value).sort();
    expect(ts).toEqual(rust);
  });
});

// ─── Effective dataset access ────────────────────────────────────────────────
//
// `resolveEffectiveAccess` is the frontend half of `effective_dataset_role`
// (src/auth/db.rs). The tables below are read off the Rust helpers
// `scope_membership_role` (db.rs:148) and `combine_membership_and_grant`
// (db.rs:127), which is what the backend applies to an organisation-owned
// dataset.

const DB_RS = resolve(__dirname, '../../../../src/auth/db.rs');

function ctx(visibility: string, grantMap: Record<string, string> = {}, orgGroups: TeamLike[] = []): AccessContext {
  return { visibility, grantMap, orgGroups };
}

describe('the Rust access rule is still the one the frontend mirrors', () => {
  // If one of these fragments changes, re-read effective_dataset_role and the
  // tables below before touching either side.
  const src = readFileSync(DB_RS, 'utf8');

  it('scope_membership_role: public and members keep the full membership role, private only admins', () => {
    expect(src).toContain('Visibility::Public | Visibility::Members => Some(ResourceRole::from_membership(role))');
    expect(src).toMatch(/Visibility::Private => \{\s*if role == Role::Admin \{\s*Some\(ResourceRole::Admin\)\s*\} else \{\s*None\s*\}/);
  });

  it('combine_membership_and_grant: a grant replaces membership, an admin membership is a floor', () => {
    expect(src).toMatch(/let admin_floor = if membership == Some\(ResourceRole::Admin\) \{\s*Some\(ResourceRole::Admin\)/);
    expect(src).toMatch(/let base = match grant \{\s*Some\(g\) => Some\(g\),\s*None => membership,\s*\};\s*stronger\(admin_floor, base\)/);
  });

  it('from_membership: admin -> admin, member -> editor, viewer -> viewer', () => {
    const models = readFileSync(MODELS_RS, 'utf8');
    expect(models).toMatch(/Role::Admin => ResourceRole::Admin,\s*Role::Member => ResourceRole::Editor,\s*Role::Viewer => ResourceRole::Viewer,/);
  });
});

describe('membership default (scope_membership_role + from_membership)', () => {
  it.each([
    ['public', 'admin', 'admin'],
    ['public', 'member', 'editor'],
    ['public', 'viewer', 'viewer'],
    ['members', 'admin', 'admin'],
    ['members', 'member', 'editor'],
    ['members', 'viewer', 'viewer'],
    ['private', 'admin', 'admin'],
    ['private', 'member', null],
    ['private', 'viewer', null],
    ['public', null, null],
    ['private', null, null],
  ])('%s dataset, org role %s -> %s', (visibility, orgRole, expected) => {
    expect(membershipDefaultRole(orgRole, visibility)).toBe(expected);
    expect(resolveEffectiveAccess('u1', orgRole, ctx(visibility)).effective).toBe(expected);
  });
});

describe('grant combined with membership (combine_membership_and_grant)', () => {
  // [visibility, org role, direct grant, effective]
  it.each([
    // No grant: membership alone.
    ['public', 'member', undefined, 'editor'],
    // "limit a member to read-only": a grant restricts below the membership default.
    ['public', 'member', 'viewer', 'viewer'],
    // "give an editor admin on one dataset": a grant elevates.
    ['public', 'member', 'admin', 'admin'],
    ['public', 'viewer', 'editor', 'editor'],
    // An org admin keeps a manage floor: a grant never demotes them.
    ['public', 'admin', 'viewer', 'admin'],
    ['members', 'admin', 'editor', 'admin'],
    ['private', 'admin', 'viewer', 'admin'],
    // Private: membership gives nothing to non-admins, so the grant is all they have.
    ['private', 'member', 'viewer', 'viewer'],
    ['private', 'viewer', 'editor', 'editor'],
    // Not a member at all: the grant alone.
    ['public', null, 'editor', 'editor'],
    ['private', null, 'viewer', 'viewer'],
    // Neither membership nor grant.
    ['private', null, undefined, null],
  ])('%s dataset, org role %s, direct grant %s -> %s', (visibility, orgRole, grant, expected) => {
    const grantMap = grant ? { 'user:u1': grant } : {};
    const r = resolveEffectiveAccess('u1', orgRole, ctx(visibility, grantMap));
    expect(r.effective).toBe(expected);
    expect(r.direct).toBe(grant ?? null);
    // `default` is what removing the grant would fall back to.
    expect(r.default).toBe(membershipDefaultRole(orgRole, visibility));
  });

  it('takes the strongest of a direct grant and team grants (the Rust query takes .max())', () => {
    const teams: TeamLike[] = [
      { id: 'g1', name: 'Eng', members: [{ user_id: 'u1' }] },
      { id: 'g2', name: 'Ops', members: [{ user: { id: 'u1' } }] },
      { id: 'g3', name: 'Other', members: [{ user_id: 'u2' }] },
    ];
    const grantMap = { 'user:u1': 'viewer', 'group:g1': 'editor', 'group:g2': 'viewer', 'group:g3': 'admin' };
    const r = resolveEffectiveAccess('u1', null, ctx('public', grantMap, teams));
    expect(r.direct).toBe('viewer');
    expect(r.viaTeams).toEqual([{ name: 'Eng', role: 'editor' }, { name: 'Ops', role: 'viewer' }]);
    expect(r.effective).toBe('editor');
  });

  it('a team grant replaces the membership default, like a direct grant', () => {
    const teams: TeamLike[] = [{ id: 'g1', name: 'Readers', members: [{ user_id: 'u1' }] }];
    const r = resolveEffectiveAccess('u1', 'member', ctx('public', { 'group:g1': 'viewer' }, teams));
    expect(r.effective).toBe('viewer');
    expect(r.default).toBe('editor');
  });

  it('a team without a grant, or a grant for a team the user is not in, changes nothing', () => {
    const teams: TeamLike[] = [
      { id: 'g1', name: 'A', members: [{ user_id: 'u1' }] },
      { id: 'g2', name: 'B', members: [{ user_id: 'u2' }] },
    ];
    const r = resolveEffectiveAccess('u1', 'member', ctx('public', { 'group:g2': 'admin' }, teams));
    expect(r.viaTeams).toEqual([]);
    expect(r.effective).toBe('editor');
  });
});

// KNOWN DIFFERENCES between this resolver and `effective_dataset_role`. Each test
// pins what the FRONTEND does today; the comment says what the backend does. Neither
// side is changed here. They matter because the People list shows `effective` as the
// person's access: where the two disagree the list can show a role the server will
// not apply.
describe('known differences from effective_dataset_role (frontend behaviour pinned)', () => {
  it('organisation grants are ignored; the backend counts them for every member of that org (db.rs:4753)', () => {
    // Backend: viewer membership + organisation grant admin -> admin.
    const r = resolveEffectiveAccess('u1', 'viewer', ctx('public', { 'organisation:o2': 'admin' }));
    expect(r.effective).toBe('viewer');
    expect(r.direct).toBeNull();
    expect(r.viaTeams).toEqual([]);
  });

  it('only teams of the owning organisation count; the backend counts every group the user is in (db.rs:4751)', () => {
    // Backend: a grant to a group outside the owning org still applies to its members.
    const r = resolveEffectiveAccess('u1', null, ctx('public', { 'group:elsewhere': 'editor' }, []));
    expect(r.effective).toBeNull();
  });

  it('a non-member of a public dataset has no access here; the backend gives every reader viewer (db.rs:4788)', () => {
    expect(resolveEffectiveAccess('u1', null, ctx('public')).effective).toBeNull();
  });

  it('an unrecognised role string in a grant is taken at face value; the backend drops it (db.rs:4761)', () => {
    // Backend: ResourceRole::from_str rejects it, so membership decides (editor here).
    const r = resolveEffectiveAccess('u1', 'member', ctx('public', { 'user:u1': 'superuser' }));
    expect(r.effective).toBe('superuser');
  });

  it('there is no input for system admins, the legacy private allow-list or group-owned datasets (db.rs:4797-4860)', () => {
    // Backend: a system admin is admin everywhere, an allow-listed user reads a
    // private dataset, and a group-owned dataset takes roles from group membership.
    // buildPeopleRows lists only org members, grantees and the user owner.
    const rows = buildPeopleRows({
      ...ctx('private'),
      dataset: { owner_type: 'group', owner_id: 'grp1' },
      orgMembers: [],
      grants: [],
      allUsers: [],
      currentUser: null,
    });
    expect(rows).toEqual([]);
  });
});

describe('buildPeopleRows', () => {
  const base = {
    ...ctx('public'),
    dataset: { owner_type: 'organisation', owner_id: 'org1' },
    orgMembers: [] as OrgMemberLike[],
    grants: [] as AccessGrant[],
    allUsers: [] as UserLike[],
    currentUser: null,
  };

  it('lists every org member with the access resolved for them', () => {
    const rows = buildPeopleRows({
      ...base,
      orgMembers: [
        { user_id: 'u1', username: 'ann', avatar_key: 'a.png', role: 'admin' },
        { user: { id: 'u2', username: 'bob' }, role: 'member' },
        { user_id: 'u3', role: 'viewer' },
      ],
      grantMap: { 'user:u3': 'editor' },
      grants: [{ principal_type: 'user', principal_id: 'u3', role: 'editor' }],
    });
    expect(rows).toEqual([
      { userId: 'u1', username: 'ann', avatar_key: 'a.png', orgRole: 'admin', isOwner: false, direct: null, viaTeams: [], effective: 'admin', default: 'admin' },
      { userId: 'u2', username: 'bob', avatar_key: undefined, orgRole: 'member', isOwner: false, direct: null, viaTeams: [], effective: 'editor', default: 'editor' },
      { userId: 'u3', username: 'u3', avatar_key: undefined, orgRole: 'viewer', isOwner: false, direct: 'editor', viaTeams: [], effective: 'editor', default: 'viewer' },
    ]);
  });

  it('adds an individually granted non-member after the members', () => {
    const rows = buildPeopleRows({
      ...base,
      orgMembers: [{ user_id: 'u1', username: 'ann', role: 'member' }],
      grants: [
        { principal_type: 'user', principal_id: 'u1', role: 'viewer' },
        { principal_type: 'user', principal_id: 'guest', role: 'editor' },
        { principal_type: 'group', principal_id: 'g1', role: 'admin' },
      ],
      grantMap: { 'user:u1': 'viewer', 'user:guest': 'editor', 'group:g1': 'admin' },
      allUsers: [{ id: 'guest', username: 'gus', avatar_key: 'g.png' }],
    });
    expect(rows.map((r) => r.userId)).toEqual(['u1', 'guest']);
    expect(rows[1]).toEqual({
      userId: 'guest', username: 'gus', avatar_key: 'g.png', orgRole: null, isOwner: false,
      direct: 'editor', viaTeams: [], effective: 'editor', default: null,
    });
  });

  it('names a grantee by id when the public-user list does not know them', () => {
    const rows = buildPeopleRows({
      ...base,
      grants: [{ principal_type: 'user', principal_id: 'ghost', role: 'viewer' }],
      grantMap: { 'user:ghost': 'viewer' },
    });
    expect(rows[0].username).toBe('ghost');
    expect(rows[0].avatar_key).toBeUndefined();
  });

  describe('owner of a user-owned dataset', () => {
    const owned = { ...base, dataset: { owner_type: 'user', owner_id: 'own' } };

    it('is listed first as a non-editable admin, whatever grants say', () => {
      const rows = buildPeopleRows({
        ...owned,
        grants: [
          { principal_type: 'user', principal_id: 'own', role: 'viewer' },
          { principal_type: 'user', principal_id: 'guest', role: 'viewer' },
        ],
        grantMap: { 'user:own': 'viewer', 'user:guest': 'viewer' },
        allUsers: [{ id: 'own', username: 'olga', avatar_key: 'o.png' }],
      });
      expect(rows.map((r) => r.userId)).toEqual(['own', 'guest']);
      expect(rows[0]).toEqual({
        userId: 'own', username: 'olga', avatar_key: 'o.png', orgRole: null, isOwner: true,
        direct: null, viaTeams: [], effective: 'admin', default: null,
      });
    });

    it('is named from the signed-in user when the public-user list lacks them', () => {
      const rows = buildPeopleRows({ ...owned, currentUser: { id: 'own', username: 'me', avatar_key: 'm.png' } });
      expect(rows[0].username).toBe('me');
      expect(rows[0].avatar_key).toBe('m.png');
    });

    it('falls back to the id when nobody can name them', () => {
      const rows = buildPeopleRows({ ...owned, currentUser: { id: 'someone-else', username: 'x' } });
      expect(rows[0].username).toBe('own');
      expect(rows[0].avatar_key).toBeUndefined();
    });

    it('is not added twice when they also appear among the org members', () => {
      const rows = buildPeopleRows({ ...owned, orgMembers: [{ user_id: 'own', username: 'olga', role: 'admin' }] });
      expect(rows.map((r) => [r.userId, r.isOwner])).toEqual([['own', false]]);
    });
  });

  it('is empty for an organisation dataset nobody has access to yet', () => {
    expect(buildPeopleRows(base)).toEqual([]);
  });
});
