// Pure helpers for the SHACL validation UI.
//
// POST /api/datasets/:id/validate returns an envelope `{ report, run_id,
// ran_at }` (plus `test: true` for dry runs, and `partial: true` when the run
// left out graphs the caller may not read, which makes it a test run too);
// stored runs from
// /validation/latest and /validation/runs/:id carry the report under the same
// `report` key but use `{ id, run_timestamp }` for identity/time. Components
// must never treat the envelope itself as the report — these helpers normalize
// both shapes into one.

import { shortenIRI } from './rdf-utils.js';

export interface ValidationResultRow {
  severity?: string;
  focus_node?: string;
  path?: string | null;
  message?: string;
  [key: string]: unknown;
}

/**
 * What a run validated as one (`report.units`): a shapes graph by itself, or
 * a requirement profile together with its base. `nothing_checked` says the
 * unit's shapes selected no node; `withheld` that the profile's base is not
 * the caller's to read, so the unit was not run.
 */
export interface ValidationUnitRow {
  shapes_graph: string;
  shapes_graphs: string[];
  role: 'base' | 'profile';
  title?: string;
  focus_nodes: number;
  results_count: number;
  conforms: boolean;
  outcome: 'conforms' | 'does_not_conform' | 'nothing_checked' | 'withheld';
  note?: string;
}

export interface ValidationReport {
  conforms: boolean;
  results_count: number;
  results: ValidationResultRow[];
  /** Absent or empty for a report stored before runs reported their units. */
  units?: ValidationUnitRow[];
}

/** How a report reads as a whole. */
export type ValidationVerdict = 'conforms' | 'does_not_conform' | 'nothing_checked';

export interface NormalizedValidationRun {
  report: ValidationReport | null;
  runId: string | null;
  ranAt: string | null;
  test: boolean;
  partial: boolean;
}

function looksLikeReport(o: unknown): o is Record<string, unknown> {
  return !!o && typeof o === 'object' && 'conforms' in (o as object);
}

function normalizeReport(r: Record<string, unknown>): ValidationReport {
  const results = Array.isArray(r.results) ? (r.results as ValidationResultRow[]) : [];
  return {
    conforms: !!r.conforms,
    results_count: typeof r.results_count === 'number' ? r.results_count : results.length,
    results,
    units: Array.isArray(r.units) ? (r.units as ValidationUnitRow[]) : [],
  };
}

/**
 * The headline of a report. A report without results conforms, unless its
 * units say that none of them checked anything: every shapes graph selected
 * no node (a requirement profile validated without its base, shapes whose
 * target classes the data does not use) or was withheld. That is "nothing was
 * checked", not "conforms". A report without units reads as it always did.
 */
export function validationVerdict(report: ValidationReport): ValidationVerdict {
  if (!report.conforms) return 'does_not_conform';
  const units = report.units ?? [];
  const checked = units.some((u) => u.outcome === 'conforms' || u.outcome === 'does_not_conform');
  return units.length > 0 && !checked ? 'nothing_checked' : 'conforms';
}

/**
 * Whether a run checked nothing, as the run itself says it. A run summary (a
 * history row, a pipeline's latest run) carries `nothing_checked`, since it
 * has no report to read; a run that comes with its report says it through
 * the report's units. A run that says neither reads as it always did.
 */
export function runCheckedNothing(run: unknown): boolean {
  if (!run || typeof run !== 'object') return false;
  const r = run as Record<string, unknown>;
  if (r.nothing_checked === true) return true;
  return looksLikeReport(r.report) && validationVerdict(normalizeReport(r.report)) === 'nothing_checked';
}

/**
 * The requirement profiles of a report that checked nothing or were not run:
 * what a reader would otherwise take for a profile the data meets.
 */
export function uncheckedProfiles(report: ValidationReport): ValidationUnitRow[] {
  return (report.units ?? []).filter(
    (u) => u.role === 'profile' && (u.outcome === 'nothing_checked' || u.outcome === 'withheld'),
  );
}

/**
 * Unwrap a validate response or stored-run record into `{ report, runId,
 * ranAt, test, partial }`. Accepts the envelope (`report`/`run_id`/`ran_at`), a stored
 * run (`report`/`id`/`run_timestamp`) and — defensively — a bare report.
 * Returns a null report when none is present.
 */
export function unwrapValidationRun(res: unknown): NormalizedValidationRun {
  if (!res || typeof res !== 'object') {
    return { report: null, runId: null, ranAt: null, test: false, partial: false };
  }
  const r = res as Record<string, unknown>;
  const report = looksLikeReport(r.report)
    ? normalizeReport(r.report as Record<string, unknown>)
    : looksLikeReport(r)
      ? normalizeReport(r)
      : null;
  return {
    report,
    runId:
      (typeof r.run_id === 'string' && r.run_id) ||
      (typeof r.id === 'string' && r.id) ||
      null,
    ranAt:
      (typeof r.ran_at === 'string' && r.ran_at) ||
      (typeof r.run_timestamp === 'string' && r.run_timestamp) ||
      null,
    test: r.test === true,
    partial: r.partial === true,
  };
}

/**
 * User-facing message for a failed validate call. The backend's 4xx body is
 * actionable ("No shapes graph configured …"), so prefer it; fall back to the
 * caller-supplied (i18n'd) generic message otherwise.
 */
export function validationErrorMessage(err: unknown, fallback = 'Validation failed'): string {
  if (err && typeof err === 'object') {
    const msg = (err as { message?: unknown }).message;
    if (typeof msg === 'string' && msg.trim()) return msg.trim();
  }
  return fallback;
}

/**
 * Display form of a result's `path`. The backend serialises a SHACL property
 * path in SPARQL path syntax, so a plain predicate arrives as `<http://…>` and
 * the composite forms as `^<a>` (inverse), `<a>/<b>` (sequence), `<a>|<b>`
 * (alternative) and `<a>*` / `<a>+` / `<a>?`. Every `<…>` term is shortened
 * with `shorten` (default `shortenIRI`) and the operators are kept, so
 * `<http://ex.org/a>/<http://ex.org/b>` renders as `ex.org:a/ex.org:b`. An
 * unbracketed full IRI is shortened as a whole; a prefixed name such as
 * `ex:label` passes through unchanged. Callers keep the raw path for the
 * tooltip.
 */
export function formatShaclPath(path: string, shorten: (iri: string) => string = shortenIRI): string {
  if (typeof path !== 'string') return path == null ? '' : String(path);
  if (!path) return '';
  if (!path.includes('<')) {
    // A bare term: a full IRI has a namespace boundary, a prefixed name does not.
    return /[/#]/.test(path) ? shorten(path) : path;
  }
  return path.replace(/<([^<>]*)>/g, (_m, iri: string) => shorten(iri));
}
