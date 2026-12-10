/**
 * The expansion bookkeeping behind the Triple Browser graph. Expected values are
 * the behaviour the page had when this state was five hand-synchronised variables.
 */
import { describe, it, expect } from 'vitest';
import { createExpansion, pruneGraph, type GraphElement } from '../graphExpansion';

const node = (id: string): GraphElement => ({ data: { id } });
const edge = (id: string, source: string, target: string): GraphElement => ({ data: { id, source, target } });
const ids = (xs: GraphElement[]) => xs.map((x) => x.data.id);
const sorted = (s: Iterable<string>) => [...s].sort();
const none = { nodes: [], edges: [] };

describe('apply', () => {
  it('returns only the nodes and edges that were not on the canvas yet', () => {
    const x = createExpansion();
    const r = x.apply(
      'A', ['out'],
      [node('A'), node('B'), node('C')], [edge('e1', 'A', 'B'), edge('e2', 'A', 'C')],
      { nodes: [node('A'), node('B')], edges: [edge('e1', 'A', 'B')] },
    );
    expect(ids(r.nodesToAdd)).toEqual(['C']);
    expect(ids(r.edgesToAdd)).toEqual(['e2']);
  });

  it('records only what it added, so a collapse never removes pre-existing elements', () => {
    const x = createExpansion();
    x.apply('A', ['out'], [node('A'), node('B')], [edge('e1', 'A', 'B')], { nodes: [node('A')], edges: [] });
    const plan = x.collapse('A');
    expect(sorted(plan.removeNodeIds)).toEqual(['B']);
    expect(sorted(plan.removeEdgeIds)).toEqual(['e1']);
  });

  it('accumulates when the same key is expanded again in another direction', () => {
    const x = createExpansion();
    x.apply('A', ['out'], [node('B')], [edge('e1', 'A', 'B')], none);
    x.apply('A', ['in'], [node('C')], [edge('e2', 'C', 'A')], { nodes: [node('B')], edges: [edge('e1', 'A', 'B')] });
    expect(sorted(x.dirsOf('A'))).toEqual(['in', 'out']);
    const plan = x.collapse('A');
    expect(sorted(plan.removeNodeIds)).toEqual(['B', 'C']);
    expect(sorted(plan.removeEdgeIds)).toEqual(['e1', 'e2']);
  });

  it('records an expansion that added nothing, so the node still counts as expanded', () => {
    const x = createExpansion();
    x.apply('A', ['out'], [node('B')], [], { nodes: [node('B')], edges: [] });
    expect(x.has('A')).toBe(true);
    expect(sorted(x.expandedIds())).toEqual(['A']);
  });

  it('dedupes only against the canvas, not within one fetch (the page did the same)', () => {
    const x = createExpansion();
    const r = x.apply('A', ['in', 'out'], [node('B'), node('B')], [], none);
    expect(ids(r.nodesToAdd)).toEqual(['B', 'B']);
  });
});

describe('expandedIds / exhaustedIds / dirsOf / has', () => {
  it('is empty before anything was expanded', () => {
    const x = createExpansion();
    expect([...x.expandedIds()]).toEqual([]);
    expect([...x.exhaustedIds()]).toEqual([]);
    expect([...x.dirsOf('A')]).toEqual([]);
    expect(x.has('A')).toBe(false);
  });

  it('exhausts a key only once both directions were fetched', () => {
    const x = createExpansion();
    x.apply('A', ['out'], [], [], none);
    expect([...x.exhaustedIds()]).toEqual([]);
    x.apply('A', ['in'], [], [], none);
    expect([...x.exhaustedIds()]).toEqual(['A']);
    x.apply('B', ['in', 'out'], [], [], none);
    expect(sorted(x.exhaustedIds())).toEqual(['A', 'B']);
    expect(sorted(x.expandedIds())).toEqual(['A', 'B']);
  });

  it('hands out fresh sets, so mutating one does not touch the state', () => {
    const x = createExpansion();
    x.apply('A', ['out'], [], [], none);
    x.expandedIds().add('Z');
    expect(sorted(x.expandedIds())).toEqual(['A']);
  });
});

describe('collapse', () => {
  it('does nothing for a key that was never expanded', () => {
    const x = createExpansion();
    x.apply('A', ['out'], [node('B')], [], none);
    const plan = x.collapse('nope');
    expect(plan.keysToDrop.size).toBe(0);
    expect(plan.removeNodeIds.size).toBe(0);
    expect(sorted(x.expandedIds())).toEqual(['A']);
  });

  it('forgets the key, its directions and its expanded state', () => {
    const x = createExpansion();
    x.apply('A', ['in', 'out'], [node('B')], [], none);
    x.collapse('A');
    expect(x.has('A')).toBe(false);
    expect([...x.dirsOf('A')]).toEqual([]);
    expect([...x.exhaustedIds()]).toEqual([]);
  });

  // Same orphan case as graphCollapse.test.ts, now through the whole state.
  it('forgets nested expansions with their directions (A -> B -> D)', () => {
    const x = createExpansion();
    x.apply('A', ['out'], [node('B')], [edge('a-b', 'A', 'B')], none);
    x.apply('B', ['out'], [node('D')], [edge('b-d', 'B', 'D')], { nodes: [node('B')], edges: [] });
    const plan = x.collapse('A');
    expect(sorted(plan.keysToDrop)).toEqual(['A', 'B']);
    expect(sorted(plan.removeNodeIds)).toEqual(['B', 'D']);
    expect([...x.expandedIds()]).toEqual([]);
    expect([...x.dirsOf('B')]).toEqual([]);
  });

  it('drops cached neighbourhoods of the collapsed keys only', () => {
    const x = createExpansion();
    const hood = { nodes: [node('B')], edges: [] };
    x.apply('urn:a', ['out'], [node('B')], [], none);
    x.apply('urn:b', ['out'], [node('C')], [], none);
    x.remember('urn:a::both', hood);
    x.remember('urn:a::out', hood);
    x.remember('bnode::urn:a', hood);
    x.remember('urn:b::both', hood);
    x.remember('urn:ab::both', hood);
    x.collapse('urn:a');
    expect(x.cached('urn:a::both')).toBeUndefined();
    expect(x.cached('urn:a::out')).toBeUndefined();
    expect(x.cached('bnode::urn:a')).toBeUndefined();
    expect(x.cached('urn:b::both')).toBe(hood);
    // A key that merely starts with the collapsed key's text is not a match.
    expect(x.cached('urn:ab::both')).toBe(hood);
  });

  it('keeps a node another surviving expansion also owns', () => {
    const x = createExpansion();
    x.apply('A', ['out'], [node('B'), node('S')], [], none);
    // S is already drawn when X expands, so X does not own it; A does.
    x.apply('X', ['out'], [node('S')], [], { nodes: [node('S')], edges: [] });
    expect(sorted(x.collapse('A').removeNodeIds)).toEqual(['B', 'S']);
    // Once S is owned by a surviving expansion too, it stays.
    const y = createExpansion();
    y.apply('A', ['out'], [node('B'), node('S')], [], none);
    y.apply('X', ['out'], [node('S')], [], none);
    expect(sorted(y.collapse('A').removeNodeIds)).toEqual(['B']);
  });
});

describe('cache', () => {
  it('returns what was remembered and nothing for an unknown key', () => {
    const x = createExpansion();
    const hood = { nodes: [node('B')], edges: [edge('e', 'A', 'B')] };
    expect(x.cached('urn:a::both')).toBeUndefined();
    x.remember('urn:a::both', hood);
    expect(x.cached('urn:a::both')).toBe(hood);
  });
});

describe('reset', () => {
  it('forgets expansions and the cache (a fresh graph load)', () => {
    const x = createExpansion();
    x.apply('A', ['in', 'out'], [node('B')], [], none);
    x.remember('A::both', { nodes: [], edges: [] });
    x.reset();
    expect([...x.expandedIds()]).toEqual([]);
    expect([...x.exhaustedIds()]).toEqual([]);
    expect(x.cached('A::both')).toBeUndefined();
  });
});

describe('serialize / restore', () => {
  it('writes plain JSON-able objects', () => {
    const x = createExpansion();
    x.apply('A', ['out', 'in'], [node('B')], [edge('e1', 'A', 'B')], none);
    expect(x.serialize()).toEqual({
      expandedUris: { A: { nodeIds: ['B'], edgeIds: ['e1'] } },
      expandedDirs: { A: ['out', 'in'] },
    });
  });

  it('round-trips, and a restored key counts as expanded and exhausted', () => {
    const x = createExpansion();
    x.apply('A', ['in', 'out'], [node('B')], [edge('e1', 'A', 'B')], none);
    const y = createExpansion();
    y.restore(JSON.parse(JSON.stringify(x.serialize())));
    expect(y.has('A')).toBe(true);
    expect([...y.exhaustedIds()]).toEqual(['A']);
    expect(sorted(y.collapse('A').removeNodeIds)).toEqual(['B']);
  });

  it('replaces what was there, and tolerates a missing snapshot or missing fields', () => {
    const x = createExpansion();
    x.apply('Old', ['out'], [], [], none);
    x.restore({ expandedUris: { A: {} as never }, expandedDirs: { A: undefined as never } });
    expect(sorted(x.expandedIds())).toEqual(['A']);
    expect([...x.dirsOf('A')]).toEqual([]);
    x.restore(undefined);
    expect([...x.expandedIds()]).toEqual([]);
  });

  it('leaves the neighbourhood cache alone when restoring', () => {
    const x = createExpansion();
    const hood = { nodes: [], edges: [] };
    x.remember('A::both', hood);
    x.restore({ expandedUris: {}, expandedDirs: {} });
    expect(x.cached('A::both')).toBe(hood);
  });
});

describe('pruneGraph', () => {
  const plan = (n: string[], e: string[]) => ({ removeNodeIds: new Set(n), removeEdgeIds: new Set(e) });

  it('removes the planned nodes and edges', () => {
    const g = pruneGraph(
      [node('A'), node('B'), node('C')],
      [edge('e1', 'A', 'B'), edge('e2', 'A', 'C')],
      plan(['B'], ['e1']),
    );
    expect(ids(g.nodes)).toEqual(['A', 'C']);
    expect(ids(g.edges)).toEqual(['e2']);
  });

  it('also drops an edge whose endpoint is gone, even when it was not planned', () => {
    const g = pruneGraph([node('A'), node('B')], [edge('e1', 'A', 'B'), edge('e9', 'A', 'B')], plan(['B'], ['e1']));
    expect(ids(g.nodes)).toEqual(['A']);
    expect(ids(g.edges)).toEqual([]);
  });

  it('leaves the graph as it was for an empty plan', () => {
    const g = pruneGraph([node('A'), node('B')], [edge('e1', 'A', 'B')], plan([], []));
    expect(ids(g.nodes)).toEqual(['A', 'B']);
    expect(ids(g.edges)).toEqual(['e1']);
  });
});
