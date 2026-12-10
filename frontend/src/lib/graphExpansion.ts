// Expansion bookkeeping for the Triple Browser graph view, kept away from the page
// so it can be unit-tested without a canvas.
//
// Four things used to be kept in step by hand: which keys (an IRI, or a blank-node
// id) have been expanded and what each expansion added, which directions of each
// key have been fetched, the cache of fetched neighbourhoods, and the sets the
// canvas needs for its expand badge. `createExpansion()` owns all of them. Fetching
// and the graph's own node/edge arrays stay in the page: `apply` tells the page
// what to append, `collapse` tells it what to remove.

import { collapseClosure, type CollapsePlan, type ExpansionRecord } from './graphCollapse';

export type ExpandDirection = 'in' | 'out';

/** What the expansion code needs of a graph node or edge. */
export interface GraphElement {
  data: { id: string; source?: string; target?: string };
}

/** A fetched neighbourhood, as held in the cache. */
export interface Neighbourhood<N extends GraphElement = GraphElement, E extends GraphElement = GraphElement> {
  nodes: N[];
  edges: E[];
}

/** The part of the expansion state that is persisted with the working state. */
export interface ExpansionSnapshot {
  expandedUris: Record<string, { nodeIds: string[]; edgeIds: string[] }>;
  expandedDirs: Record<string, string[]>;
}

export interface ExpansionApplied<N extends GraphElement, E extends GraphElement> {
  /** Fetched nodes that were not on the canvas yet. */
  nodesToAdd: N[];
  /** Fetched edges that were not on the canvas yet. */
  edgesToAdd: E[];
}

/**
 * The graph left after a collapse: the removed nodes are gone, and so are the
 * removed edges plus any edge whose endpoint no longer exists.
 */
export function pruneGraph<N extends GraphElement, E extends GraphElement>(
  nodes: readonly N[],
  edges: readonly E[],
  plan: Pick<CollapsePlan, 'removeNodeIds' | 'removeEdgeIds'>,
): { nodes: N[]; edges: E[] } {
  const keptNodes = nodes.filter((n) => !plan.removeNodeIds.has(n.data.id));
  const keptNodeIds = new Set(keptNodes.map((n) => n.data.id));
  const keptEdges = edges.filter(
    (e) =>
      !plan.removeEdgeIds.has(e.data.id) &&
      keptNodeIds.has(e.data.source as string) &&
      keptNodeIds.has(e.data.target as string),
  );
  return { nodes: keptNodes, edges: keptEdges };
}

export function createExpansion() {
  // key -> what that expansion ADDED to the graph
  let uris = new Map<string, ExpansionRecord>();
  // key -> directions already fetched
  let dirs = new Map<string, Set<string>>();
  // cache key -> fetched neighbourhood
  let cache = new Map<string, Neighbourhood>();

  return {
    /**
     * Record an expansion of `key` covering `dirsToAdd`. `graph` is what is on the
     * canvas now: only fetched elements not already there are recorded under `key`
     * (so collapsing `key` never removes something it did not add) and returned for
     * the page to append. Applying the same key again accumulates.
     */
    apply<N extends GraphElement, E extends GraphElement>(
      key: string,
      dirsToAdd: readonly string[],
      newNodes: readonly N[],
      newEdges: readonly E[],
      graph: { nodes: readonly GraphElement[]; edges: readonly GraphElement[] },
    ): ExpansionApplied<N, E> {
      const existingIds = new Set(graph.nodes.map((n) => n.data.id));
      const existingEdgeIds = new Set(graph.edges.map((e) => e.data.id));
      const nodesToAdd = newNodes.filter((n) => !existingIds.has(n.data.id));
      const edgesToAdd = newEdges.filter((e) => !existingEdgeIds.has(e.data.id));
      const prev = uris.get(key) || { nodeIds: new Set<string>(), edgeIds: new Set<string>() };
      uris.set(key, {
        nodeIds: new Set([...prev.nodeIds, ...nodesToAdd.map((n) => n.data.id)]),
        edgeIds: new Set([...prev.edgeIds, ...edgesToAdd.map((e) => e.data.id)]),
      });
      const next = new Set(dirs.get(key) || []);
      for (const d of dirsToAdd) next.add(d);
      dirs.set(key, next);
      return { nodesToAdd, edgesToAdd };
    },

    /**
     * Forget `key` and every expansion nested under it (see `collapseClosure`),
     * along with their directions and cached neighbourhoods, so a later re-expand
     * refetches rather than replaying a stale snapshot. Returns what to remove from
     * the graph; a key that was never expanded changes nothing and removes nothing.
     */
    collapse(key: string): CollapsePlan {
      const plan = collapseClosure(key, uris);
      if (!plan.keysToDrop.size) return plan;
      for (const k of plan.keysToDrop) {
        uris.delete(k);
        dirs.delete(k);
        for (const ck of [...cache.keys()]) {
          if (ck === `bnode::${k}` || ck.startsWith(`${k}::`)) cache.delete(ck);
        }
      }
      return plan;
    },

    /** The cached neighbourhood for `cacheKey`, if one was remembered. */
    cached(cacheKey: string): Neighbourhood | undefined {
      return cache.get(cacheKey);
    },
    remember(cacheKey: string, hood: Neighbourhood): void {
      cache.set(cacheKey, hood);
    },

    /** Has `key` got an expansion recorded against it (including a restored one)? */
    has(key: string): boolean {
      return uris.has(key);
    },
    /** The directions already fetched for `key`; empty when it was never expanded. */
    dirsOf(key: string): ReadonlySet<string> {
      return dirs.get(key) || new Set();
    },

    /** Keys with an expansion recorded: the canvas shows these as expanded. */
    expandedIds(): Set<string> {
      return new Set(uris.keys());
    },
    /** Keys expanded in BOTH directions: the canvas hides the + badge on these. */
    exhaustedIds(): Set<string> {
      return new Set([...dirs.entries()].filter(([, d]) => d.has('in') && d.has('out')).map(([k]) => k));
    },

    /** Forget everything, cache included (a fresh graph load). */
    reset(): void {
      uris = new Map();
      dirs = new Map();
      cache = new Map();
    },

    /** Plain-object form for JSON persistence. */
    serialize(): ExpansionSnapshot {
      const expandedUris: ExpansionSnapshot['expandedUris'] = {};
      for (const [k, v] of uris) expandedUris[k] = { nodeIds: [...v.nodeIds], edgeIds: [...v.edgeIds] };
      const expandedDirs: ExpansionSnapshot['expandedDirs'] = {};
      for (const [k, v] of dirs) expandedDirs[k] = [...v];
      return { expandedUris, expandedDirs };
    },
    /** Replace the recorded expansions from a saved snapshot. The cache is left alone. */
    restore(snap: Partial<ExpansionSnapshot> | null | undefined): void {
      uris = new Map();
      for (const k of Object.keys(snap?.expandedUris || {})) {
        const o = (snap?.expandedUris as ExpansionSnapshot['expandedUris'])[k];
        uris.set(k, { nodeIds: new Set(o.nodeIds || []), edgeIds: new Set(o.edgeIds || []) });
      }
      dirs = new Map();
      for (const k of Object.keys(snap?.expandedDirs || {})) {
        dirs.set(k, new Set((snap?.expandedDirs as ExpansionSnapshot['expandedDirs'])[k] || []));
      }
    },
  };
}

export type Expansion = ReturnType<typeof createExpansion>;
