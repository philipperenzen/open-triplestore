// Target-graph planning for the import wizard, kept away from the page so the rules
// can be unit-tested. Everything here is a pure function of the file list.
//
// A triple file writes to one graph (`graphIri`). A quad file (N-Quads, TriG)
// carries its own graphs: `detectedGraphIris` lists them and `graphIriRenameMap`
// maps each one to the IRI the user wants it written to. The map is the user's
// edit, so an entry can be missing, empty, unchanged or not a valid IRI — the
// "effective" target is the edited IRI only when it really changed AND is valid,
// otherwise the embedded graph keeps its own name.

import { isValidIri } from './rdf-utils.js';

/** The part of an import-wizard file entry that target planning reads. */
export interface ImportFileLike {
  file?: { name?: string } | null;
  /** Target graph of a triple file. */
  graphIri?: string;
  /** True while `graphIri` is still the generic default (not edited, not detected). */
  graphIriAutoDefault?: boolean;
  /** Graph names found inside a quad file. */
  detectedGraphIris?: string[];
  /** Embedded graph IRI -> the IRI the user wants it written to. */
  graphIriRenameMap?: Record<string, string>;
}

/** Quad formats whose graphs are chosen per embedded graph rather than per file. */
export function isQuadFile(name: string | null | undefined): boolean {
  const lower = (name || '').toLowerCase();
  return lower.endsWith('.nq') || lower.endsWith('.trig');
}

export function graphSlug(filename: string): string {
  return filename.replace(/\.[^.]+$/, '').replace(/[^a-zA-Z0-9_-]/g, '-').replace(/-+/g, '-').toLowerCase();
}

/**
 * Slugify the trailing segment of an IRI (after the last '/' or '#') for use as
 * a dataset-namespaced graph suffix. Falls back to a generic 'graph' when the
 * IRI has no usable tail.
 */
export function slugFromIri(iri: unknown): string {
  const tail = String(iri || '').split(/[#/]/).filter(Boolean).pop() || '';
  const slug = tail.replace(/[^a-zA-Z0-9_-]/g, '-').replace(/-+/g, '-').replace(/^-+|-+$/g, '').toLowerCase();
  return slug || 'graph';
}

export function generateDefaultGraphIri(filename: string): string {
  return `https://opentriplestore.org/graphs/${graphSlug(filename)}`;
}

/** The edited IRI `cur` when it changed from `orig` and is valid, else `orig`. */
function resolveTarget(orig: string, cur: string): string {
  return (cur !== orig && isValidIri(cur)) ? cur : orig;
}

/** Write target of one embedded graph: its rename-map entry when usable, else itself. */
export function effectiveQuadTarget(orig: string, renameMap: Record<string, string> | undefined): string {
  return resolveTarget(orig, renameMap?.[orig] ?? orig);
}

/** Final write-target graph IRIs for a file (rename map applied for quads). */
export function fileEffectiveTargets(f: ImportFileLike): string[] {
  if (isQuadFile(f.file?.name)) {
    return (f.detectedGraphIris || []).map((orig) => effectiveQuadTarget(orig, f.graphIriRenameMap));
  }
  return f.graphIri ? [f.graphIri] : [];
}

export interface ForeignQuadTarget {
  file: string | undefined;
  orig: string;
  target: string;
}

/**
 * Quad embedded-graph targets that the server's per-graph write boundary would
 * still reject (effective target not under the dataset namespace and not already
 * registered to it). Best-effort: the server's cross-dataset-ownership check
 * can't be mirrored client-side, so per-file import errors remain the backstop.
 */
export function foreignQuadTargets(
  files: readonly ImportFileLike[],
  datasetIri: string | null | undefined,
  registeredGraphIris: ReadonlySet<string>,
): ForeignQuadTarget[] {
  if (!datasetIri) return [];
  const ns = `${datasetIri}/`;
  const out: ForeignQuadTarget[] = [];
  for (const f of files) {
    if (!isQuadFile(f.file?.name)) continue;
    for (const orig of (f.detectedGraphIris || [])) {
      const eff = effectiveQuadTarget(orig, f.graphIriRenameMap);
      if (!registeredGraphIris.has(eff) && !eff.startsWith(ns)) {
        out.push({ file: f.file?.name, orig, target: eff });
      }
    }
  }
  return out;
}

/**
 * Distinct embedded graphs that would collapse into the SAME write target
 * (silent multi-graph merge). Counted across all files.
 */
export function mergedQuadTargets(files: readonly ImportFileLike[]): { target: string; count: number }[] {
  const byTarget = new Map<string, Set<string>>();
  for (const f of files) {
    if (!isQuadFile(f.file?.name)) continue;
    for (const orig of (f.detectedGraphIris || [])) {
      const eff = effectiveQuadTarget(orig, f.graphIriRenameMap);
      if (!byTarget.has(eff)) byTarget.set(eff, new Set());
      (byTarget.get(eff) as Set<string>).add(orig);
    }
  }
  return [...byTarget.entries()]
    .filter(([, origs]) => origs.size > 1)
    .map(([target, origs]) => ({ target, count: origs.size }));
}

/**
 * `target`, or `target-2`, `target-3`, ... — the first one not in `used`. Keeps two
 * distinct embedded graphs from silently merging into one target.
 */
export function uniqueTarget(target: string, used: ReadonlySet<string>): string {
  if (!used.has(target)) return target;
  let n = 2;
  while (used.has(`${target}-${n}`)) n++;
  return `${target}-${n}`;
}

/**
 * Re-home the embedded graphs of one quad file under `ns` ({datasetIri}/) for each
 * graph `shouldRehome(orig, cur)` accepts, where `cur` is its current rename-map
 * entry (or itself). Returns the same object when nothing changed. Within-file slug
 * collisions get a numeric suffix.
 */
function rehomeQuadGraphs<T extends ImportFileLike>(
  f: T,
  ns: string,
  shouldRehome: (orig: string, cur: string) => boolean,
): T {
  if (!f.detectedGraphIris?.length) return f;
  const map: Record<string, string> = { ...f.graphIriRenameMap };
  const used = new Set(Object.values(map).filter(Boolean));
  let changed = false;
  for (const orig of f.detectedGraphIris) {
    const cur = map[orig] ?? orig;
    if (shouldRehome(orig, cur)) {
      const target = uniqueTarget(`${ns}${slugFromIri(orig)}`, used);
      map[orig] = target;
      used.add(target);
      changed = true;
    }
  }
  return changed ? { ...f, graphIriRenameMap: map } : f;
}

/**
 * Re-home auto-generated default target graphs under the selected dataset's IRI
 * namespace ({datasetIri}/{slug}). The server's bulk-import write boundary only
 * admits graphs registered to the dataset or under this namespace, so an
 * unqualified default like https://opentriplestore.org/graphs/x would be rejected.
 *   - Triple files: re-home the auto-default `graphIri` (untouched <=>
 *     graphIriAutoDefault). User-edited and content-detected targets are kept.
 *   - Quad files: re-home each embedded graph's rename target to
 *     {datasetIri}/{slugFromIri(embedded)}, but only while it is still
 *     "untouched" (identity or empty) and not already under the namespace.
 *     User-edited and already-namespaced targets are kept. Idempotent.
 */
export function namespaceTargets<T extends ImportFileLike>(fileList: readonly T[], datasetIri: string | null | undefined): readonly T[] {
  if (!datasetIri) return fileList;
  const ns = `${datasetIri}/`;
  return fileList.map((f) => {
    if (isQuadFile(f.file?.name)) {
      return rehomeQuadGraphs(f, ns, (orig, cur) => {
        const untouched = cur === orig || cur === '';
        const alreadyNamespaced = typeof cur === 'string' && cur.startsWith(ns);
        return untouched && !alreadyNamespaced;
      });
    }
    if (!f.graphIriAutoDefault) return f;
    return { ...f, graphIri: `${datasetIri}/${graphSlug(f.file?.name || '')}` };
  });
}

/**
 * Pre-flight one-click fix: force-re-home every quad embedded graph whose
 * effective write target is still outside the dataset (exactly the entries
 * `foreignQuadTargets` lists), overriding a user-typed foreign IRI. Uses the same
 * collision disambiguation as `namespaceTargets`.
 */
export function namespaceForeignQuadTargets<T extends ImportFileLike>(
  files: readonly T[],
  datasetIri: string | null | undefined,
  registeredGraphIris: ReadonlySet<string>,
): T[] {
  if (!datasetIri) return [...files];
  const ns = `${datasetIri}/`;
  return files.map((f) => {
    if (!isQuadFile(f.file?.name)) return f;
    return rehomeQuadGraphs(f, ns, (orig, cur) => {
      const eff = resolveTarget(orig, cur);
      return !registeredGraphIris.has(eff) && !eff.startsWith(ns);
    });
  });
}

/**
 * Graph IRIs named inside a quad file (first 200 lines for N-Quads; the whole text
 * for TriG). Empty for any other extension.
 */
export function detectGraphIriFromContent(filename: string, content: string): string[] {
  const lower = filename.toLowerCase();
  const iris = new Set<string>();
  if (lower.endsWith('.nq') || lower.endsWith('.nquads')) {
    for (const line of content.split('\n').slice(0, 200)) {
      const trimmed = line.trim();
      if (!trimmed || trimmed.startsWith('#')) continue;
      const m = trimmed.match(/<[^>]+>\s+<[^>]+>\s+(?:<[^>]+>|"[^"]*"[^\s]*|\S+)\s+(<[^>]+>)\s*\./);
      if (m) iris.add(m[1].slice(1, -1));
    }
  } else if (lower.endsWith('.trig')) {
    // Parse @prefix and PREFIX declarations to resolve prefixed names
    const prefixes: Record<string, string> = {};
    for (const m of content.matchAll(/@prefix\s+([a-zA-Z0-9_-]*):\s*<([^>]+)>\s*\./gi))
      prefixes[m[1]] = m[2];
    for (const m of content.matchAll(/PREFIX\s+([a-zA-Z0-9_-]*):\s*<([^>]+)>/gi))
      prefixes[m[1]] = m[2];

    // Full IRI graph names: <...> {
    for (const m of content.matchAll(/(?:GRAPH\s+)?<([^>]+)>\s*\{/gi)) iris.add(m[1]);

    // Prefixed graph names: prefix:local { (skip if prefix looks like a URL scheme)
    for (const m of content.matchAll(/(?:GRAPH\s+)?([a-zA-Z][a-zA-Z0-9_-]*):([\w-]*)\s*\{/gi)) {
      const prefix = m[1];
      const local = m[2];
      if (prefixes[prefix] !== undefined) iris.add(prefixes[prefix] + local);
    }
  }
  return [...iris];
}

/**
 * Best-effort: does a quad file carry DEFAULT-graph triples (no graph label)?
 * These have no addressable IRI, so on a dataset-scoped import the server routes
 * them into the dataset's own default graph. Used only to show an info note.
 */
export function quadFileHasDefaultGraphTriples(filename: string, content: string): boolean {
  const lower = filename.toLowerCase();
  if (lower.endsWith('.nq') || lower.endsWith('.nquads')) {
    for (const line of content.split('\n').slice(0, 200)) {
      const trimmed = line.trim();
      if (!trimmed || trimmed.startsWith('#')) continue;
      // A 4-term quad ends with `<graph> .`; a 3-term default-graph triple does not.
      const endsWithGraph = /\s<[^>]+>\s*\.\s*$/.test(trimmed);
      const isStatement = /\.\s*$/.test(trimmed);
      if (isStatement && !endsWithGraph) return true;
    }
    return false;
  }
  if (lower.endsWith('.trig')) {
    // Strip whole `{ … }` graph blocks, then any remaining top-level triple is a
    // default-graph statement. Misses the rarer unlabelled `{ … }` block form.
    const topLevel = content.replace(/\{[^}]*\}/g, '');
    for (const line of topLevel.split('\n')) {
      const trimmed = line.trim();
      if (!trimmed || trimmed.startsWith('#') || trimmed.startsWith('@')) continue;
      if (/^(?:PREFIX|BASE)\b/i.test(trimmed)) continue;
      if (/\.\s*$/.test(trimmed)) return true;
    }
    return false;
  }
  return false;
}
