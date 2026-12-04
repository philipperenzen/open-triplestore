/**
 * Requirement profiles as the API serves them (`GET /api/shacl/profiles`, the
 * completeness count and the reading of one instance), and the reading of
 * those answers the views share: what a profile asks of a class, the matrix
 * of properties against profiles, how the dataset page groups shapes under
 * their base.
 *
 * Everything here is a pure function of the responses, so the views stay thin
 * and the rules are tested in one place.
 */
import { shortenIRI } from './rdf-utils';
import { renderPath, type PropertyShape, type ShapesGraph } from './shaclModel';
import type { ValidationUnitRow } from './validationReport';

// ─── The profiles listing ────────────────────────────────────────────────────

/** What the base shape says of a path. */
export interface ProfileBase {
  min: number | null;
  max: number | null;
  datatype: string | null;
  node_kind: string | null;
}

/** A class or property of the data that a model graph links to a profile's term. */
export interface AlignedTerm {
  term: string;
  via: string;
  filled?: number;
}

/** One path a profile asks for on a class. */
export interface ProfileProperty {
  /** The predicate IRI, or the path in SPARQL syntax (see `isPathExpression`). */
  path: string;
  label: string | null;
  min: number | null;
  max: number | null;
  /** The profile's own `sh:minCount` is 1 or more. */
  required: boolean;
  in_base: boolean;
  base: ProfileBase | null;
  aligned?: AlignedTerm[];
}

/** A path the base shape lists and the profile does not ask for. */
export interface UnaskedProperty {
  path: string;
  label: string | null;
  base: ProfileBase;
}

/** One shape of a profile, for one class its target names. */
export interface ProfileClass {
  /** `null`: no target of the shape names a class. */
  class: string | null;
  shape: string;
  label: string | null;
  class_predicate?: string;
  aligned?: AlignedTerm[];
  properties: ProfileProperty[];
  /** Only with `unasked=true`. */
  unasked?: UnaskedProperty[];
}

export type ProfileFindingCode =
  | 'shape_not_in_base'
  | 'path_not_in_base'
  | 'min_count_below_base'
  | 'max_count_above_base'
  | 'no_resolvable_target';

/** Something in a profile that does not line up with its base. */
export interface ProfileFinding {
  code: ProfileFindingCode | string;
  shape: string;
  path?: string;
  message: string;
  profile?: number;
  base?: number;
}

export interface Profile {
  graph_iri: string;
  title: string | null;
  description: string | null;
  version: string | null;
  source: 'dataset' | 'model';
  profile_of: string[];
  /** Its base is not the caller's to read: no classes, no findings. */
  withheld: boolean;
  classes: ProfileClass[];
  findings: ProfileFinding[];
}

export interface ProfilesResponse {
  dataset?: string;
  model?: string;
  version?: string;
  profiles: Profile[];
}

// ─── Completeness ────────────────────────────────────────────────────────────

export interface CompletenessProperty {
  path: string;
  label: string | null;
  min: number | null;
  required: boolean;
  /** Instances with the value there. `null`: nothing was counted. */
  filled: number | null;
  aligned?: AlignedTerm[];
}

export interface CompletenessClass {
  class: string | null;
  shape: string;
  label: string | null;
  instances: number | null;
  complete: number | null;
  properties: CompletenessProperty[];
}

export interface MissingItem {
  instance: string;
  class: string | null;
  shape: string;
  paths: string[];
}

export interface Completeness {
  dataset: string;
  profile: string;
  title: string | null;
  profile_of: string[];
  /** The dataset holds graphs the caller may not read. */
  partial: boolean;
  classes: CompletenessClass[];
  missing: { total: number; limit: number; offset: number; items: MissingItem[] };
}

// ─── One instance ────────────────────────────────────────────────────────────

export interface InstanceProperty {
  path: string;
  label: string | null;
  min: number | null;
  required: boolean;
  filled: boolean;
}

export interface InstanceClass {
  class: string | null;
  shape: string;
  label: string | null;
  class_predicate?: string;
  complete: boolean;
  properties: InstanceProperty[];
}

export interface InstanceProfile {
  profile: string;
  title: string | null;
  profile_of: string[];
  withheld: boolean;
  /** `null`: the profile is not about the instance, or is withheld. */
  complete: boolean | null;
  classes: InstanceClass[];
}

export interface InstanceProfiles {
  dataset: string;
  instance: string;
  partial: boolean;
  profiles: InstanceProfile[];
}

// ─── Names ───────────────────────────────────────────────────────────────────

/** The part of an IRI after its last `#` or `/`; the IRI when there is none. */
export function localName(iri: string): string {
  const trimmed = iri.replace(/[#/]+$/, '');
  const cut = Math.max(trimmed.lastIndexOf('#'), trimmed.lastIndexOf('/'));
  return cut >= 0 && cut < trimmed.length - 1 ? trimmed.slice(cut + 1) : iri;
}

/** What to call a profile: its own title, else the last part of its graph IRI. */
export function profileName(p: { title?: string | null; graph_iri?: string; profile?: string }): string {
  return p.title || localName(p.graph_iri ?? p.profile ?? '');
}

/**
 * Profiles by name. The routes list them in the order the store holds their
 * graphs, which changes when a graph is rewritten; the views show them by
 * name, so a column or a line stays where it was.
 */
export function byProfileName<T extends { title?: string | null; graph_iri?: string; profile?: string }>(list: T[]): T[] {
  const iri = (p: T) => p.graph_iri ?? p.profile ?? '';
  return [...list].sort((a, b) => profileName(a).localeCompare(profileName(b)) || iri(a).localeCompare(iri(b)));
}

/**
 * A path the API gives in SPARQL syntax because it is not a single predicate.
 * Such a path starts with `<`, `^` or `(`, which no IRI does.
 */
export function isPathExpression(path: string): boolean {
  return /^[<^(]/.test(path);
}

/** A path for reading: its label, else the prefixed name, else the expression with prefixed names. */
export function pathName(p: { path: string; label?: string | null }): string {
  return p.label || pathText(p.path);
}

/** A path without its label: the prefixed name, or the expression with prefixed names. */
export function pathText(path: string): string {
  if (!isPathExpression(path)) return shortenIRI(path) || path;
  return path.replace(/<([^>]*)>/g, (_m, iri: string) => shortenIRI(iri) || `<${iri}>`);
}

/**
 * Two path expressions compared without their grouping: the server and the
 * shapes parser both write SPARQL syntax and differ in where they put
 * parentheses and spaces.
 */
export function samePath(a: string, b: string): boolean {
  const loose = (s: string) => s.replace(/[()\s]/g, '');
  return loose(a) === loose(b);
}

// ─── What a profile asks ─────────────────────────────────────────────────────

/** How a profile reads a property: it must be there, it is relevant, or the profile does not mention it. */
export type Ask = 'required' | 'optional' | 'none';

export const askOfProperty = (p: { required: boolean } | null | undefined): Ask =>
  !p ? 'none' : p.required ? 'required' : 'optional';

/** A path a profile asks of a class, from the class itself or a class it inherits from. */
export interface AskedPath {
  path: string;
  label: string | null;
  ask: Exclude<Ask, 'none'>;
  min: number | null;
  max: number | null;
  /** Whether the base shape lists the path. */
  inBase: boolean;
  base: ProfileBase | null;
  /** The class whose shape asks it. */
  from: string;
}

/**
 * What `profile` asks of a class, by path. `classes` is the class and the
 * classes it inherits from, nearest first: a shape on a class holds for its
 * subclasses too. Where several shapes ask the same path, required wins.
 */
export function asksOf(profile: Profile, classes: string[]): Map<string, AskedPath> {
  const out = new Map<string, AskedPath>();
  const wanted = new Set(classes);
  // Nearest class first, so a tie keeps the entry closest to the class.
  const entries = profile.classes
    .filter((c) => c.class != null && wanted.has(c.class))
    .sort((a, b) => classes.indexOf(a.class as string) - classes.indexOf(b.class as string));
  for (const entry of entries) {
    for (const p of entry.properties) {
      const ask = p.required ? 'required' : 'optional';
      const seen = out.get(p.path);
      if (seen && !(seen.ask === 'optional' && ask === 'required')) {
        if (p.in_base) seen.inBase = true;
        continue;
      }
      out.set(p.path, {
        path: p.path,
        label: p.label ?? seen?.label ?? null,
        ask,
        min: p.min,
        max: p.max,
        inBase: p.in_base || !!seen?.inBase,
        base: p.base ?? seen?.base ?? null,
        from: entry.class as string,
      });
    }
  }
  return out;
}

/** The classes a profile names: what its shapes are about. */
export function classesOf(profile: Profile): Set<string> {
  const out = new Set<string>();
  for (const c of profile.classes) if (c.class) out.add(c.class);
  return out;
}

// ─── The matrix ──────────────────────────────────────────────────────────────

/** A class (or, for a shape whose target names none, the shape) the matrix can show. */
export interface MatrixClass {
  /** The class IRI, or `shape:<iri>` for a shape without a class. */
  key: string;
  class: string | null;
  shape: string;
  label: string;
}

const matrixKey = (c: { class: string | null; shape: string }) => c.class ?? `shape:${c.shape}`;

/** Every class the profiles ask something of, by label. */
export function matrixClasses(profiles: Profile[]): MatrixClass[] {
  const out = new Map<string, MatrixClass>();
  for (const p of profiles) {
    for (const c of p.classes) {
      const key = matrixKey(c);
      const seen = out.get(key);
      if (seen) {
        if (seen.label === fallbackClassLabel(seen) && c.label) seen.label = c.label;
        continue;
      }
      const entry: MatrixClass = { key, class: c.class, shape: c.shape, label: '' };
      entry.label = c.label || fallbackClassLabel(entry);
      out.set(key, entry);
    }
  }
  return [...out.values()].sort((a, b) => a.label.localeCompare(b.label) || a.key.localeCompare(b.key));
}

function fallbackClassLabel(c: { class: string | null; shape: string }): string {
  const iri = c.class ?? c.shape;
  return shortenIRI(iri) || iri;
}

export interface MatrixRow {
  path: string;
  label: string;
  /** One cell per profile, in the order the profiles were given. */
  cells: Ask[];
  /** How many of the profiles ask for the path. */
  askedBy: number;
  /** The base's side of the path, when a profile reports it. */
  base: ProfileBase | null;
}

/**
 * The properties of one class against the profiles. A row is a path any of
 * the profiles asks for, or one the base shape lists and none asks for (the
 * listing gives those with `unasked=true`). Rows are in label order.
 */
export function matrixRows(profiles: Profile[], classKey: string): MatrixRow[] {
  const rows = new Map<string, MatrixRow>();
  const rowFor = (path: string, label: string | null, base: ProfileBase | null): MatrixRow => {
    let row = rows.get(path);
    if (!row) {
      row = { path, label: '', cells: profiles.map(() => 'none' as Ask), askedBy: 0, base: null };
      rows.set(path, row);
    }
    if (!row.label && label) row.label = label;
    if (!row.base && base) row.base = base;
    return row;
  };
  profiles.forEach((profile, i) => {
    for (const c of profile.classes) {
      if (matrixKey(c) !== classKey) continue;
      for (const p of c.properties) {
        const row = rowFor(p.path, p.label, p.base);
        // Two shapes of one profile on the same class: required wins.
        if (p.required) row.cells[i] = 'required';
        else if (row.cells[i] === 'none') row.cells[i] = 'optional';
      }
      for (const u of c.unasked ?? []) rowFor(u.path, u.label, u.base);
    }
  });
  const out = [...rows.values()];
  for (const row of out) {
    if (!row.label) row.label = pathText(row.path);
    row.askedBy = row.cells.filter((c) => c !== 'none').length;
  }
  return out.sort((a, b) => a.label.localeCompare(b.label) || a.path.localeCompare(b.path));
}

/** Which rows of the matrix to show. */
export type MatrixFilter = 'all' | 'asked' | 'shared';

/**
 * `asked`: the rows at least one profile asks for. `shared`: the rows every
 * profile asks for, which is what the purposes have in common.
 */
export function filterMatrix(rows: MatrixRow[], filter: MatrixFilter): MatrixRow[] {
  if (filter === 'asked') return rows.filter((r) => r.askedBy > 0);
  if (filter === 'shared') return rows.filter((r) => r.cells.length > 0 && r.askedBy === r.cells.length);
  return rows;
}

/**
 * Rows of cells as CSV (RFC 4180: every cell quoted, quotes doubled, CRLF). A
 * cell that a spreadsheet would read as a formula gets a leading apostrophe.
 */
export function toCsv(rows: string[][]): string {
  const cell = (value: string) => {
    const safe = /^[=+\-@\t\r]/.test(value) ? `'${value}` : value;
    return `"${safe.replace(/"/g, '""')}"`;
  };
  return rows.map((r) => r.map(cell).join(',')).join('\r\n') + '\r\n';
}

/**
 * The matrix as CSV rows with the cells the page shows: a header of the
 * property, its IRI and one column per profile, then one line per row.
 * `words` are the words of the page for the three cells.
 */
export function matrixCsvRows(
  profiles: Profile[],
  rows: MatrixRow[],
  words: { property: string; path: string } & Record<Ask, string>,
): string[][] {
  return [
    [words.property, words.path, ...profiles.map(profileName)],
    ...rows.map((r) => [r.label, r.path, ...r.cells.map((c) => words[c])]),
  ];
}

// ─── The dataset page: shapes under their base ───────────────────────────────

/** A profile under its base: the shape graph record it is, when it is one. */
export interface ProfileUnder<T> {
  profile: Profile;
  shape: T | null;
}

/**
 * One line of the "effective shapes" list: a shape graph with the profiles on
 * it, or a base that is not a shape graph of the list (a graph of the model
 * the dataset conforms to, or a base the caller may not read) with its
 * profiles.
 */
export type EffectiveEntry<T> =
  | { kind: 'graph'; shape: T; profiles: ProfileUnder<T>[] }
  | { kind: 'base'; graphs: string[]; profiles: ProfileUnder<T>[] };

/**
 * Group the shape graphs that apply to a dataset: a requirement profile goes
 * under its base instead of beside it. Without profiles the list is the one
 * given, in its order. A profile of the listing that is no shape graph of the
 * list (a graph of the model) is listed under its base too, so its result
 * has a place.
 */
export function groupEffectiveShapes<T extends { graph_iri: string }>(
  shapes: T[],
  profiles: Profile[],
): EffectiveEntry<T>[] {
  const profileGraphs = new Set(profiles.map((p) => p.graph_iri));
  const entries: EffectiveEntry<T>[] = shapes
    .filter((s) => !profileGraphs.has(s.graph_iri))
    .map((shape) => ({ kind: 'graph' as const, shape, profiles: [] }));
  for (const profile of profiles) {
    const under: ProfileUnder<T> = {
      profile,
      shape: shapes.find((s) => s.graph_iri === profile.graph_iri) ?? null,
    };
    const home = entries.find(
      (e) => e.kind === 'graph' && profile.profile_of.includes(e.shape.graph_iri),
    );
    if (home) {
      home.profiles.push(under);
      continue;
    }
    const key = profile.profile_of.join('\n');
    const loose = entries.find((e) => e.kind === 'base' && e.graphs.join('\n') === key);
    if (loose) loose.profiles.push(under);
    else entries.push({ kind: 'base', graphs: [...profile.profile_of], profiles: [under] });
  }
  return entries;
}

/** The unit of a validation report that ran the shapes graph `graph`, if the report has one. */
export function unitOf(units: ValidationUnitRow[] | undefined | null, graph: string): ValidationUnitRow | null {
  return (units ?? []).find((u) => u.shapes_graph === graph) ?? null;
}

// ─── Completeness in numbers ─────────────────────────────────────────────────

/**
 * The share of required values that are there for a class: over every
 * instance and every required path, how many values are filled. `null` when
 * nothing was counted, when the class has no instance or when the profile
 * requires nothing of it: there is no share to show then.
 */
export function requiredShare(c: CompletenessClass): number | null {
  if (c.instances == null || c.instances === 0) return null;
  const required = c.properties.filter((p) => p.required);
  if (required.length === 0) return null;
  let filled = 0;
  for (const p of required) {
    if (p.filled == null) return null;
    filled += Math.min(p.filled, c.instances);
  }
  return filled / (c.instances * required.length);
}

/** The share of the instances of a class that have a value for one path. */
export function filledShare(c: CompletenessClass, p: CompletenessProperty): number | null {
  if (c.instances == null || c.instances === 0 || p.filled == null) return null;
  return Math.min(p.filled, c.instances) / c.instances;
}

/** A share as a whole percentage that never rounds a gap away: 99.6% reads 99, not 100. */
export function percent(share: number): number {
  if (share >= 1) return 100;
  if (share <= 0) return 0;
  return Math.min(99, Math.max(1, Math.round(share * 100)));
}

// ─── One instance ────────────────────────────────────────────────────────────

/** The profiles that are about the instance: those with a shape it belongs to. */
export function profilesAbout(answer: InstanceProfiles | null | undefined): InstanceProfile[] {
  return (answer?.profiles ?? []).filter((p) => !p.withheld && p.classes.length > 0);
}

/** The required paths an instance misses for a profile, each once. */
export function missingOf(profile: InstanceProfile): InstanceProperty[] {
  const out = new Map<string, InstanceProperty>();
  for (const c of profile.classes) {
    for (const p of c.properties) {
      if (p.required && !p.filled && !out.has(p.path)) out.set(p.path, p);
    }
  }
  return [...out.values()];
}

// ─── A profile as an overlay on its base (the shape graph editor) ────────────

/** Something that does not line up with the base, on a shape or on one entry. */
export interface OverlayNote {
  code: ProfileFindingCode;
  /** The profile's value and the base's, for the two cardinality notes. */
  profile?: number;
  base?: number;
}

/** One property shape of a profile, next to the base property it restricts. */
export interface OverlayEntry {
  /** Its place among the property shapes of its node shape: the handle for an edit. */
  index: number;
  /** As the API names it: the predicate IRI or SPARQL syntax. Empty when the profile leaves the path to the base. */
  path: string;
  label: string | null;
  /** The IRI of the property shape, when it has one. */
  propertyShape: string | null;
  min: number | null;
  max: number | null;
  /**
   * The base's side of the path. `null`: the base shape does not list it.
   * `undefined`: not known, because the entry is not saved yet.
   */
  base: ProfileBase | null | undefined;
  notes: OverlayNote[];
}

/** One node shape of a profile with what the base says of it. */
export interface OverlayShape {
  iri: string;
  label: string | null;
  /** The classes the shape is about: its target, in the profile or in the base. */
  classes: { class: string; label: string | null }[];
  /** How many targets the profile states itself; a profile usually states none. */
  ownTargets: number;
  entries: OverlayEntry[];
  notes: OverlayNote[];
}

const pathOf = (p: PropertyShape): string =>
  p.pathExpr ? renderPath(p.pathExpr, (iri) => `<${iri}>`) : p.path;

/**
 * Read the shapes of a profile (as the editor holds them, saved or not)
 * against what the listing says of the profile (as of the last save). The
 * cardinalities are the editor's; the base's side and the classes are the
 * listing's. A cardinality that is looser than the base's is noted from the
 * values on screen, so the note follows an edit before it is saved.
 */
export function overlayOf(graph: ShapesGraph, profile: Profile | null): OverlayShape[] {
  return graph.shapes.map((shape) => {
    const listed = (profile?.classes ?? []).filter((c) => c.shape === shape.iri);
    const about = listed.filter((c) => c.class != null);
    const findings = (profile?.findings ?? []).filter((f) => f.shape === shape.iri);
    const notes: OverlayNote[] = findings
      .filter((f) => !f.path && (f.code === 'shape_not_in_base' || f.code === 'no_resolvable_target'))
      .map((f) => ({ code: f.code as ProfileFindingCode }));
    // A shape the base does not state has no base side: its paths are not noted one by one.
    const inBase = !notes.some((n) => n.code === 'shape_not_in_base');
    const known = listed[0]?.properties ?? [];

    const entries = shape.properties.map((p, index): OverlayEntry => {
      const path = pathOf(p);
      const api = path
        ? known.find((k) => (isPathExpression(k.path) ? samePath(k.path, path) : k.path === path))
        : undefined;
      const min = p.c.minCount ?? null;
      const max = p.c.maxCount ?? null;
      const entryNotes: OverlayNote[] = [];
      if (api && inBase) {
        if (!api.in_base) entryNotes.push({ code: 'path_not_in_base' });
        if (api.base?.min != null && min != null && min < api.base.min) {
          entryNotes.push({ code: 'min_count_below_base', profile: min, base: api.base.min });
        }
        if (api.base?.max != null && max != null && max > api.base.max) {
          entryNotes.push({ code: 'max_count_above_base', profile: max, base: api.base.max });
        }
      }
      return {
        index,
        path,
        label: p.name ?? api?.label ?? null,
        propertyShape: p.iri ?? null,
        min,
        max,
        base: api ? api.base : undefined,
        notes: entryNotes,
      };
    });

    return {
      iri: shape.iri,
      label: shape.name ?? listed.find((c) => c.label)?.label ?? null,
      classes: about.map((c) => ({ class: c.class as string, label: c.label })),
      ownTargets: shape.targets.length,
      entries,
      notes,
    };
  });
}

/**
 * The graph with the cardinality of one entry changed. `null` removes the
 * count, `undefined` leaves it. The graph given is not touched.
 */
export function withCardinality(
  graph: ShapesGraph,
  shapeIri: string,
  index: number,
  change: { min?: number | null; max?: number | null },
): ShapesGraph {
  const next = structuredClone(graph);
  const entry = next.shapes.find((s) => s.iri === shapeIri)?.properties[index];
  if (!entry) return next;
  const set = (key: 'minCount' | 'maxCount', value: number | null | undefined) => {
    if (value === undefined) return;
    if (value === null) delete entry.c[key];
    else entry.c[key] = Math.max(0, Math.floor(value));
  };
  set('minCount', change.min);
  set('maxCount', change.max);
  return next;
}
