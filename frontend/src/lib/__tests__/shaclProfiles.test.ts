// The reading of requirement profiles the views share. The fixture is two
// purposes on one base: an asset list that needs a bridge's name and finds its
// length relevant, and an inspection that needs the name and the inspection
// date.
import { describe, it, expect } from 'vitest';
import { parseShapesGraph } from '../shaclModel';
import {
  asksOf,
  byProfileName,
  classesOf,
  filledShare,
  filterMatrix,
  groupEffectiveShapes,
  isPathExpression,
  localName,
  matrixClasses,
  matrixCsvRows,
  matrixRows,
  missingOf,
  overlayOf,
  pathName,
  pathText,
  percent,
  profileName,
  profilesAbout,
  requiredShare,
  samePath,
  toCsv,
  unitOf,
  withCardinality,
  type CompletenessClass,
  type InstanceProfiles,
  type Profile,
} from '../shaclProfiles';

const EX = 'http://example.org/def/';
const BASE = 'http://example.org/shapes/base';
const ASSET_LIST = 'http://example.org/shapes/profile/asset-list';
const INSPECTION = 'http://example.org/shapes/profile/inspection';

const baseSide = { min: null, max: 1, datatype: 'http://www.w3.org/2001/XMLSchema#string', node_kind: null };

function profile(over: Partial<Profile> & { graph_iri: string }): Profile {
  return {
    title: null,
    description: null,
    version: null,
    source: 'dataset',
    profile_of: [BASE],
    withheld: false,
    classes: [],
    findings: [],
    ...over,
  };
}

const assetList = profile({
  graph_iri: ASSET_LIST,
  title: 'Asset list',
  classes: [
    {
      class: `${EX}Bridge`,
      shape: `${BASE}#Bridge`,
      label: 'Bridge',
      properties: [
        { path: `${EX}length`, label: null, min: 0, max: null, required: false, in_base: false, base: null },
        { path: `${EX}name`, label: 'name', min: 1, max: null, required: true, in_base: true, base: baseSide },
      ],
      unasked: [{ path: `${EX}builtIn`, label: 'built in', base: { ...baseSide, datatype: null } }],
    },
    {
      class: `${EX}Asset`,
      shape: `${BASE}#Asset`,
      label: 'Asset',
      properties: [
        { path: `${EX}name`, label: 'name', min: 0, max: null, required: false, in_base: true, base: baseSide },
        { path: `${EX}owner`, label: 'owner', min: 1, max: null, required: true, in_base: true, base: baseSide },
      ],
    },
  ],
});

const inspection = profile({
  graph_iri: INSPECTION,
  classes: [
    {
      class: `${EX}Bridge`,
      shape: `${BASE}#Bridge`,
      label: null,
      properties: [
        { path: `${EX}inspected`, label: 'inspected', min: 1, max: null, required: true, in_base: true, base: baseSide },
        { path: `${EX}name`, label: 'name', min: 1, max: null, required: true, in_base: true, base: baseSide },
      ],
    },
    {
      class: null,
      shape: `${BASE}#Loose`,
      label: null,
      properties: [{ path: `^<${EX}partOf>`, label: null, min: 1, max: null, required: true, in_base: true, base: baseSide }],
    },
  ],
});

describe('names', () => {
  it('calls a profile by its title, else by the last part of its graph IRI', () => {
    expect(profileName(assetList)).toBe('Asset list');
    expect(profileName(inspection)).toBe('inspection');
    expect(profileName({ profile: 'http://example.org/shapes#core', title: null })).toBe('core');
  });

  it('orders profiles by what they are called, whatever order they came in', () => {
    const untitled = profile({ graph_iri: 'http://example.org/shapes/profile/culverts' });
    const sorted = byProfileName([inspection, untitled, assetList]);
    expect(sorted.map(profileName)).toEqual(['Asset list', 'culverts', 'inspection']);
    // An instance answer names its profile by `profile`, not `graph_iri`.
    expect(byProfileName([{ profile: `${EX}b`, title: null }, { profile: `${EX}a`, title: null }]).map((p) => p.profile))
      .toEqual([`${EX}a`, `${EX}b`]);
  });

  it('takes the local name after the last # or /', () => {
    expect(localName('http://example.org/a/b')).toBe('b');
    expect(localName('http://example.org/a/b/')).toBe('b');
    expect(localName('urn:x')).toBe('urn:x');
  });

  it('tells a path expression from a predicate', () => {
    expect(isPathExpression(`${EX}name`)).toBe(false);
    expect(isPathExpression(`^<${EX}partOf>`)).toBe(true);
    expect(isPathExpression(`<${EX}a>/<${EX}b>`)).toBe(true);
    expect(isPathExpression(`(<${EX}a>|<${EX}b>)`)).toBe(true);
  });

  it('names a path by its label, else by what it is', () => {
    expect(pathName({ path: `${EX}name`, label: 'name' })).toBe('name');
    expect(pathName({ path: 'http://www.w3.org/2000/01/rdf-schema#label', label: null })).toBe('rdfs:label');
    expect(pathText('^<http://www.w3.org/2000/01/rdf-schema#label>')).toBe('^rdfs:label');
  });

  it('compares path expressions without their grouping', () => {
    expect(samePath(`(<${EX}a>/<${EX}b>)`, `<${EX}a> / <${EX}b>`)).toBe(true);
    expect(samePath(`^<${EX}a>`, `<${EX}a>`)).toBe(false);
  });
});

describe('what a profile asks of a class', () => {
  it('reads the class itself', () => {
    const asks = asksOf(inspection, [`${EX}Bridge`]);
    expect([...asks.keys()].sort()).toEqual([`${EX}inspected`, `${EX}name`]);
    expect(asks.get(`${EX}name`)?.ask).toBe('required');
  });

  it('adds what a class it inherits from is asked, and required wins', () => {
    const asks = asksOf(assetList, [`${EX}Bridge`, `${EX}Asset`]);
    // Required on Bridge, relevant on Asset.
    expect(asks.get(`${EX}name`)).toMatchObject({ ask: 'required', from: `${EX}Bridge` });
    expect(asks.get(`${EX}length`)).toMatchObject({ ask: 'optional', inBase: false });
    expect(asks.get(`${EX}owner`)).toMatchObject({ ask: 'required', from: `${EX}Asset` });
  });

  it('lets a required ask further up win over a relevant one on the class', () => {
    const asks = asksOf(assetList, [`${EX}Asset`, `${EX}Bridge`]);
    expect(asks.get(`${EX}name`)).toMatchObject({ ask: 'required', from: `${EX}Bridge` });
  });

  it('asks nothing of a class the profile does not name', () => {
    expect(asksOf(assetList, [`${EX}Sensor`]).size).toBe(0);
  });

  it('lists the classes a profile names', () => {
    expect([...classesOf(inspection)]).toEqual([`${EX}Bridge`]);
  });
});

describe('the matrix', () => {
  const both = [assetList, inspection];

  it('lists every class a profile asks something of, a shape without a class by its shape', () => {
    expect(matrixClasses(both).map((c) => [c.key, c.label])).toEqual([
      [`${EX}Asset`, 'Asset'],
      // No label and no class: the shape, by its short name, in label order.
      [`shape:${BASE}#Loose`, 'base:Loose'],
      [`${EX}Bridge`, 'Bridge'],
    ]);
  });

  it('has a row per property and a cell per profile', () => {
    const rows = matrixRows(both, `${EX}Bridge`);
    expect(rows.map((r) => [r.label, r.cells, r.askedBy])).toEqual([
      ['built in', ['none', 'none'], 0],
      [pathText(`${EX}length`), ['optional', 'none'], 1],
      ['inspected', ['none', 'required'], 1],
      ['name', ['required', 'required'], 2],
    ]);
  });

  it('filters to what is asked and to what is shared', () => {
    const rows = matrixRows(both, `${EX}Bridge`);
    expect(filterMatrix(rows, 'all')).toHaveLength(4);
    expect(filterMatrix(rows, 'asked').map((r) => r.label)).not.toContain('built in');
    expect(filterMatrix(rows, 'shared').map((r) => r.label)).toEqual(['name']);
  });

  it('writes the same cells as CSV', () => {
    const rows = matrixRows(both, `${EX}Bridge`);
    const csv = matrixCsvRows(both, filterMatrix(rows, 'shared'), {
      property: 'Property',
      path: 'IRI',
      required: 'required',
      optional: 'optional',
      none: 'not asked',
    });
    expect(csv).toEqual([
      ['Property', 'IRI', 'Asset list', 'inspection'],
      ['name', `${EX}name`, 'required', 'required'],
    ]);
  });

  it('quotes CSV cells and disarms formulas', () => {
    expect(toCsv([['a "b"', '=1+1'], ['x,y', '']])).toBe('"a ""b""","\'=1+1"\r\n"x,y",""\r\n');
  });
});

describe('shapes under their base', () => {
  const shapes = [
    { id: 's1', graph_iri: BASE },
    { id: 's2', graph_iri: ASSET_LIST },
    { id: 's3', graph_iri: 'http://example.org/shapes/other' },
  ];

  it('leaves a list without profiles as it is', () => {
    expect(groupEffectiveShapes(shapes, [])).toEqual(
      shapes.map((shape) => ({ kind: 'graph', shape, profiles: [] })),
    );
  });

  it('puts a profile under its base, also one that is no shape graph of the list', () => {
    const entries = groupEffectiveShapes(shapes, [assetList, inspection]);
    expect(entries.map((e) => (e.kind === 'graph' ? e.shape.id : 'base'))).toEqual(['s1', 's3']);
    const base = entries[0];
    expect(base.profiles.map((p) => [p.profile.graph_iri, p.shape?.id ?? null])).toEqual([
      [ASSET_LIST, 's2'],
      [INSPECTION, null],
    ]);
  });

  it('names a base that is not in the list, and keeps withheld profiles apart', () => {
    const onModel = profile({ graph_iri: ASSET_LIST, profile_of: ['http://example.org/model/shapes'] });
    const withheld = profile({ graph_iri: INSPECTION, profile_of: [], withheld: true });
    const entries = groupEffectiveShapes([shapes[1]], [onModel, withheld]);
    expect(entries).toEqual([
      { kind: 'base', graphs: ['http://example.org/model/shapes'], profiles: [{ profile: onModel, shape: shapes[1] }] },
      { kind: 'base', graphs: [], profiles: [{ profile: withheld, shape: null }] },
    ]);
  });

  it('finds the unit of a report by its shapes graph', () => {
    const units = [
      { shapes_graph: BASE, shapes_graphs: [BASE], role: 'base' as const, focus_nodes: 4, results_count: 0, conforms: true, outcome: 'conforms' as const },
    ];
    expect(unitOf(units, BASE)?.outcome).toBe('conforms');
    expect(unitOf(units, ASSET_LIST)).toBeNull();
    expect(unitOf(undefined, BASE)).toBeNull();
  });
});

describe('completeness in numbers', () => {
  const bridge: CompletenessClass = {
    class: `${EX}Bridge`,
    shape: `${BASE}#Bridge`,
    label: 'Bridge',
    instances: 4,
    complete: 1,
    properties: [
      { path: `${EX}length`, label: null, min: 0, required: false, filled: 2 },
      { path: `${EX}name`, label: 'name', min: 1, required: true, filled: 3 },
      { path: `${EX}inspected`, label: 'inspected', min: 1, required: true, filled: 1 },
    ],
  };

  it('gives the share of required values that are there', () => {
    // 3 + 1 of 4 instances x 2 required paths.
    expect(requiredShare(bridge)).toBe(0.5);
    expect(filledShare(bridge, bridge.properties[1])).toBe(0.75);
  });

  it('has no share where there is nothing to share', () => {
    expect(requiredShare({ ...bridge, instances: 0 })).toBeNull();
    expect(requiredShare({ ...bridge, instances: null })).toBeNull();
    expect(requiredShare({ ...bridge, properties: [bridge.properties[0]] })).toBeNull();
  });

  it('never rounds a gap or a start away', () => {
    expect(percent(1)).toBe(100);
    expect(percent(0.996)).toBe(99);
    expect(percent(0.004)).toBe(1);
    expect(percent(0)).toBe(0);
    expect(percent(0.5)).toBe(50);
  });
});

describe('one instance', () => {
  const answer: InstanceProfiles = {
    dataset: 'bridges',
    instance: 'http://example.org/id/south',
    partial: false,
    profiles: [
      {
        profile: ASSET_LIST,
        title: 'Asset list',
        profile_of: [BASE],
        withheld: false,
        complete: false,
        classes: [
          {
            class: `${EX}Bridge`,
            shape: `${BASE}#Bridge`,
            label: 'Bridge',
            complete: false,
            properties: [
              { path: `${EX}length`, label: null, min: 0, required: false, filled: false },
              { path: `${EX}name`, label: 'name', min: 1, required: true, filled: false },
            ],
          },
          {
            class: `${EX}Asset`,
            shape: `${BASE}#Asset`,
            label: 'Asset',
            complete: false,
            properties: [{ path: `${EX}name`, label: 'name', min: 1, required: true, filled: false }],
          },
        ],
      },
      { profile: INSPECTION, title: null, profile_of: [BASE], withheld: false, complete: null, classes: [] },
      { profile: 'http://example.org/shapes/profile/hidden', title: null, profile_of: [], withheld: true, complete: null, classes: [] },
    ],
  };

  it('keeps the profiles that are about the instance', () => {
    expect(profilesAbout(answer).map((p) => p.profile)).toEqual([ASSET_LIST]);
    expect(profilesAbout(null)).toEqual([]);
  });

  it('lists each missing required path once', () => {
    expect(missingOf(answer.profiles[0]).map((p) => p.path)).toEqual([`${EX}name`]);
  });
});

describe('a profile as an overlay on its base', () => {
  // The profile as the editor holds it: the bridge shape of the base restated
  // with three paths, and a tunnel shape the base does not have.
  const turtle = `
    @prefix sh: <http://www.w3.org/ns/shacl#> .
    @prefix ex: <${EX}> .
    <${BASE}#Bridge> a sh:NodeShape ;
      sh:property [ sh:path ex:name ; sh:minCount 1 ] ;
      sh:property [ sh:path ex:length ; sh:minCount 0 ] ;
      sh:property [ sh:path ex:colour ; sh:minCount 1 ] .
    <${BASE}#Tunnel> a sh:NodeShape ;
      sh:property [ sh:path ex:name ; sh:minCount 1 ] .
  `;
  // What the listing said of it at its last save, before ex:colour was added.
  const listed = profile({
    graph_iri: ASSET_LIST,
    classes: [
      {
        class: `${EX}Bridge`,
        shape: `${BASE}#Bridge`,
        label: 'Bridge',
        properties: [
          { path: `${EX}length`, label: null, min: 0, max: null, required: false, in_base: false, base: null },
          { path: `${EX}name`, label: 'name', min: 1, max: null, required: true, in_base: true, base: { ...baseSide, min: 1 } },
        ],
      },
    ],
    findings: [
      { code: 'shape_not_in_base', shape: `${BASE}#Tunnel`, message: 'no such shape in the base' },
      { code: 'path_not_in_base', shape: `${BASE}#Bridge`, path: `${EX}length`, message: 'no such path in the base' },
    ],
  });
  const graph = parseShapesGraph(turtle);
  const [bridge, tunnel] = overlayOf(graph, listed);
  const entry = (path: string) => bridge.entries.find((e) => e.path === `${EX}${path}`)!;

  it('puts each entry next to the base property it restricts', () => {
    expect(graph.canRoundTrip).toBe(true);
    expect(bridge.classes).toEqual([{ class: `${EX}Bridge`, label: 'Bridge' }]);
    expect(bridge.ownTargets).toBe(0);
    expect(entry('name')).toMatchObject({ label: 'name', min: 1, max: null, base: { min: 1, max: 1 }, notes: [] });
  });

  it('says what the base does not have, on the row it concerns', () => {
    expect(entry('length').base).toBeNull();
    expect(entry('length').notes).toEqual([{ code: 'path_not_in_base' }]);
    // A shape the base does not state is noted once, not path by path.
    expect(tunnel.notes).toEqual([{ code: 'shape_not_in_base' }]);
    expect(tunnel.classes).toEqual([]);
    expect(tunnel.entries[0].notes).toEqual([]);
  });

  it('does not guess the base side of an entry that is not saved yet', () => {
    expect(entry('colour').base).toBeUndefined();
    expect(entry('colour').notes).toEqual([]);
  });

  it('notes a cardinality looser than the base from the values on screen', () => {
    const name = entry('name');
    const lower = withCardinality(graph, bridge.iri, name.index, { min: 0 });
    const more = withCardinality(graph, bridge.iri, name.index, { max: 3 });
    const at = (g: typeof graph) => overlayOf(g, listed)[0].entries[name.index];
    expect(at(lower).notes).toEqual([{ code: 'min_count_below_base', profile: 0, base: 1 }]);
    expect(at(more).notes).toEqual([{ code: 'max_count_above_base', profile: 3, base: 1 }]);
  });

  it('changes one cardinality and leaves the graph it was given alone', () => {
    const name = entry('name');
    const next = withCardinality(graph, bridge.iri, name.index, { min: 2, max: null });
    expect(next.shapes[0].properties[name.index].c).toMatchObject({ minCount: 2 });
    expect(next.shapes[0].properties[name.index].c.maxCount).toBeUndefined();
    expect(graph.shapes[0].properties[name.index].c.minCount).toBe(1);
    // Removing a count, and an index that is not there.
    const none = withCardinality(graph, bridge.iri, name.index, { min: null });
    expect(none.shapes[0].properties[name.index].c.minCount).toBeUndefined();
    expect(withCardinality(graph, bridge.iri, 99, { min: 1 })).toEqual(graph);
  });

  it('reads a profile the listing knows nothing of yet', () => {
    const [shape] = overlayOf(graph, null);
    expect(shape.classes).toEqual([]);
    expect(shape.entries.map((e) => e.base)).toEqual([undefined, undefined, undefined]);
  });
});
