/**
 * Target-graph planning for the import wizard. The rules are the ones the page
 * carried in its comments; expected values are literals.
 */
import { describe, it, expect } from 'vitest';
import {
  detectGraphIriFromContent,
  effectiveQuadTarget,
  fileEffectiveTargets,
  foreignQuadTargets,
  generateDefaultGraphIri,
  graphSlug,
  isQuadFile,
  mergedQuadTargets,
  namespaceForeignQuadTargets,
  namespaceTargets,
  quadFileHasDefaultGraphTriples,
  slugFromIri,
  uniqueTarget,
  type ImportFileLike,
} from '../importPlan';

const DS = 'https://example.org/ds/people';
const quad = (name: string, detected: string[], map: Record<string, string> = {}): ImportFileLike => ({
  file: { name },
  detectedGraphIris: detected,
  graphIriRenameMap: map,
});
const triple = (name: string, graphIri: string, auto = false): ImportFileLike => ({
  file: { name },
  graphIri,
  graphIriAutoDefault: auto,
});

describe('isQuadFile', () => {
  it.each([
    ['data.nq', true],
    ['data.trig', true],
    ['DATA.NQ', true],
    ['Data.TriG', true],
    ['data.ttl', false],
    ['data.nt', false],
    ['data.nq.gz', false],
    ['nq', false],
    ['', false],
  ])('%s -> %s', (name, expected) => {
    expect(isQuadFile(name)).toBe(expected);
  });

  it('is false for a missing name', () => {
    expect(isQuadFile(undefined)).toBe(false);
    expect(isQuadFile(null)).toBe(false);
  });
});

// KNOWN INCONSISTENCY, pinned as it is today and deliberately not fixed here:
// `isQuadFile` does not treat `.nquads` as a quad file, but the two content
// detectors do accept `.nquads`. A `.nquads` file therefore has its graph names
// detected and is then handled as a TRIPLE file (one graphIri, no rename map).
describe('known inconsistency: .nquads', () => {
  const line = '<http://e/s> <http://e/p> <http://e/o> <http://e/g> .\n';

  it('isQuadFile rejects .nquads', () => {
    expect(isQuadFile('data.nquads')).toBe(false);
  });

  it('the graph-name detector accepts .nquads', () => {
    expect(detectGraphIriFromContent('data.nquads', line)).toEqual(['http://e/g']);
    expect(detectGraphIriFromContent('data.nq', line)).toEqual(['http://e/g']);
  });

  it('the default-graph detector accepts .nquads', () => {
    expect(quadFileHasDefaultGraphTriples('data.nquads', '<http://e/s> <http://e/p> "lit" .\n')).toBe(true);
    expect(quadFileHasDefaultGraphTriples('data.nq', '<http://e/s> <http://e/p> "lit" .\n')).toBe(true);
  });

  it('so a .nquads file is planned as a triple file and its detected graphs are ignored', () => {
    const f: ImportFileLike = {
      file: { name: 'data.nquads' },
      graphIri: 'http://e/chosen',
      detectedGraphIris: ['http://e/g'],
      graphIriRenameMap: { 'http://e/g': 'http://e/renamed' },
    };
    expect(fileEffectiveTargets(f)).toEqual(['http://e/chosen']);
    expect(foreignQuadTargets([f], DS, new Set())).toEqual([]);
    expect(mergedQuadTargets([f])).toEqual([]);
  });
});

describe('slugs', () => {
  it.each([
    ['people.ttl', 'people'],
    ['My Data (v2).ttl', 'my-data-v2-'],
    ['a__b.nt', 'a__b'],
    ['Weird---Name.TriG', 'weird-name'],
    ['archive.tar.gz', 'archive-tar'],
  ])('graphSlug(%s) = %s', (name, slug) => {
    expect(graphSlug(name)).toBe(slug);
  });

  it('builds the default graph IRI from the file name', () => {
    expect(generateDefaultGraphIri('People List.ttl')).toBe('https://opentriplestore.org/graphs/people-list');
  });

  it.each([
    ['http://e/graphs/People', 'people'],
    ['http://e/graphs/people/', 'people'],
    ['http://e/vocab#Term', 'term'],
    ['http://e/a b!c', 'a-b-c'],
    ['http://e/-x-', 'x'],
    ['http://e/---', 'graph'],
    ['', 'graph'],
    [undefined, 'graph'],
  ])('slugFromIri(%s) = %s', (iri, slug) => {
    expect(slugFromIri(iri)).toBe(slug);
  });
});

describe('effectiveQuadTarget (the rename rule)', () => {
  const o = 'http://e/orig';
  it.each([
    ['unchanged entry', { [o]: o }, o],
    ['missing entry', {}, o],
    ['empty entry', { [o]: '' }, o],
    ['changed and valid', { [o]: 'http://e/new' }, 'http://e/new'],
    ['changed but not an IRI', { [o]: 'not an iri' }, o],
    ['changed to a urn', { [o]: 'urn:x:y' }, 'urn:x:y'],
  ])('%s', (_label, map, expected) => {
    expect(effectiveQuadTarget(o, map)).toBe(expected);
  });

  it('copes with no map at all', () => {
    expect(effectiveQuadTarget(o, undefined)).toBe(o);
  });
});

describe('fileEffectiveTargets', () => {
  it('uses the file graphIri for a triple file', () => {
    expect(fileEffectiveTargets(triple('a.ttl', 'http://e/g'))).toEqual(['http://e/g']);
  });

  it('is empty for a triple file without a graph', () => {
    expect(fileEffectiveTargets(triple('a.ttl', ''))).toEqual([]);
  });

  it('applies the rename map per embedded graph of a quad file, in detection order', () => {
    const f = quad('a.nq', ['http://e/a', 'http://e/b', 'http://e/c'], {
      'http://e/a': 'http://e/a2',
      'http://e/b': 'bad iri',
      'http://e/c': 'http://e/c',
    });
    expect(fileEffectiveTargets(f)).toEqual(['http://e/a2', 'http://e/b', 'http://e/c']);
  });

  it('ignores graphIri on a quad file', () => {
    const f = { ...quad('a.trig', ['http://e/a']), graphIri: 'http://e/ignored' };
    expect(fileEffectiveTargets(f)).toEqual(['http://e/a']);
  });

  it('is empty for a quad file with nothing detected', () => {
    expect(fileEffectiveTargets(quad('a.nq', []))).toEqual([]);
  });
});

describe('foreignQuadTargets', () => {
  it('lists embedded graphs whose effective target is outside the dataset namespace', () => {
    const files = [quad('a.nq', ['http://x/g1', `${DS}/g2`], {})];
    expect(foreignQuadTargets(files, DS, new Set())).toEqual([
      { file: 'a.nq', orig: 'http://x/g1', target: 'http://x/g1' },
    ]);
  });

  it('judges the renamed target, not the embedded name', () => {
    const files = [quad('a.nq', ['http://x/g1'], { 'http://x/g1': `${DS}/g1` })];
    expect(foreignQuadTargets(files, DS, new Set())).toEqual([]);
  });

  it('accepts a target already registered to the dataset', () => {
    const files = [quad('a.nq', ['http://x/g1'])];
    expect(foreignQuadTargets(files, DS, new Set(['http://x/g1']))).toEqual([]);
  });

  it('requires the namespace slash: a sibling IRI sharing the prefix is foreign', () => {
    const files = [quad('a.nq', [`${DS}-other/g`])];
    expect(foreignQuadTargets(files, DS, new Set())).toHaveLength(1);
  });

  it('is empty without a dataset, and skips triple files', () => {
    expect(foreignQuadTargets([quad('a.nq', ['http://x/g'])], '', new Set())).toEqual([]);
    expect(foreignQuadTargets([quad('a.nq', ['http://x/g'])], undefined, new Set())).toEqual([]);
    expect(foreignQuadTargets([triple('a.ttl', 'http://x/g')], DS, new Set())).toEqual([]);
  });

  it('reports every offending graph of every file', () => {
    const files = [quad('a.nq', ['http://x/1']), quad('b.trig', ['http://x/2', 'http://x/3'])];
    expect(foreignQuadTargets(files, DS, new Set()).map((t) => `${t.file}:${t.target}`)).toEqual([
      'a.nq:http://x/1', 'b.trig:http://x/2', 'b.trig:http://x/3',
    ]);
  });
});

describe('mergedQuadTargets', () => {
  it('reports distinct embedded graphs renamed to the same target', () => {
    const files = [quad('a.nq', ['http://x/1', 'http://x/2', 'http://x/3'], {
      'http://x/1': 'http://t/same',
      'http://x/2': 'http://t/same',
    })];
    expect(mergedQuadTargets(files)).toEqual([{ target: 'http://t/same', count: 2 }]);
  });

  it('counts across files', () => {
    const files = [
      quad('a.nq', ['http://x/1'], { 'http://x/1': 'http://t/same' }),
      quad('b.trig', ['http://x/2'], { 'http://x/2': 'http://t/same' }),
    ];
    expect(mergedQuadTargets(files)).toEqual([{ target: 'http://t/same', count: 2 }]);
  });

  it('does not count the same embedded graph twice', () => {
    const files = [quad('a.nq', ['http://x/1']), quad('b.nq', ['http://x/1'])];
    expect(mergedQuadTargets(files)).toEqual([]);
  });

  it('is empty when every target is distinct, and ignores triple files', () => {
    expect(mergedQuadTargets([quad('a.nq', ['http://x/1', 'http://x/2'])])).toEqual([]);
    expect(mergedQuadTargets([triple('a.ttl', 'http://x/1'), triple('b.ttl', 'http://x/1')])).toEqual([]);
  });

  it('merges via an invalid rename that falls back to a name another graph is renamed to', () => {
    const files = [quad('a.nq', ['http://x/1', 'http://x/2'], { 'http://x/2': 'http://x/1' })];
    expect(mergedQuadTargets(files)).toEqual([{ target: 'http://x/1', count: 2 }]);
  });
});

describe('uniqueTarget', () => {
  it('returns the target when free', () => {
    expect(uniqueTarget('http://t/a', new Set(['http://t/b']))).toBe('http://t/a');
  });
  it('suffixes -2 on the first collision', () => {
    expect(uniqueTarget('http://t/a', new Set(['http://t/a']))).toBe('http://t/a-2');
  });
  it('skips suffixes already taken', () => {
    expect(uniqueTarget('http://t/a', new Set(['http://t/a', 'http://t/a-2', 'http://t/a-3']))).toBe('http://t/a-4');
  });
});

describe('namespaceTargets', () => {
  it('does nothing without a dataset IRI', () => {
    const files = [triple('a.ttl', 'https://opentriplestore.org/graphs/a', true)];
    expect(namespaceTargets(files, '')).toBe(files);
  });

  it('re-homes an auto-default triple graph under the dataset namespace', () => {
    const [f] = namespaceTargets([triple('People List.ttl', 'https://opentriplestore.org/graphs/people-list', true)], DS);
    expect(f.graphIri).toBe(`${DS}/people-list`);
  });

  it('keeps a user-edited or content-detected triple graph', () => {
    const f = triple('a.ttl', 'http://e/mine', false);
    expect(namespaceTargets([f], DS)[0]).toBe(f);
  });

  it('re-homes an untouched quad graph, whether the map is identity, empty or missing', () => {
    const f = quad('a.nq', ['http://x/graphs/One', 'http://x/graphs/Two', 'http://x/graphs/Three'], {
      'http://x/graphs/One': 'http://x/graphs/One',
      'http://x/graphs/Two': '',
    });
    expect(namespaceTargets([f], DS)[0].graphIriRenameMap).toEqual({
      'http://x/graphs/One': `${DS}/one`,
      'http://x/graphs/Two': `${DS}/two`,
      'http://x/graphs/Three': `${DS}/three`,
    });
  });

  it('keeps a user-edited quad target', () => {
    const f = quad('a.nq', ['http://x/g'], { 'http://x/g': 'http://mine/g' });
    expect(namespaceTargets([f], DS)[0]).toBe(f);
  });

  it('keeps a quad graph that is already under the namespace, and is idempotent', () => {
    const f = quad('a.nq', [`${DS}/g`]);
    expect(namespaceTargets([f], DS)[0]).toBe(f);
    const once = namespaceTargets([quad('a.nq', ['http://x/g'])], DS);
    expect(namespaceTargets(once, DS)[0]).toBe(once[0]);
  });

  it('disambiguates slug collisions inside one file', () => {
    const f = quad('a.trig', ['http://x/a/data', 'http://y/b/data', 'http://z/data']);
    expect(namespaceTargets([f], DS)[0].graphIriRenameMap).toEqual({
      'http://x/a/data': `${DS}/data`,
      'http://y/b/data': `${DS}/data-2`,
      'http://z/data': `${DS}/data-3`,
    });
  });

  it('counts a target the user already typed as taken', () => {
    const f = quad('a.nq', ['http://x/a', 'http://x/b'], { 'http://x/b': `${DS}/a` });
    expect(namespaceTargets([f], DS)[0].graphIriRenameMap).toEqual({
      'http://x/a': `${DS}/a-2`,
      'http://x/b': `${DS}/a`,
    });
  });

  it('leaves a quad file with nothing detected alone', () => {
    const f = quad('a.nq', []);
    expect(namespaceTargets([f], DS)[0]).toBe(f);
  });

  it('does not mutate its input', () => {
    const f = quad('a.nq', ['http://x/g']);
    namespaceTargets([f], DS);
    expect(f.graphIriRenameMap).toEqual({});
  });
});

describe('namespaceForeignQuadTargets', () => {
  it('re-homes exactly the graphs foreignQuadTargets lists, overriding a typed foreign IRI', () => {
    const files = [quad('a.nq', ['http://x/one', 'http://x/two', `${DS}/three`], { 'http://x/two': 'http://typed/two' })];
    const listed = foreignQuadTargets(files, DS, new Set()).map((t) => t.orig);
    expect(listed).toEqual(['http://x/one', 'http://x/two']);
    const out = namespaceForeignQuadTargets(files, DS, new Set());
    expect(out[0].graphIriRenameMap).toEqual({
      'http://x/one': `${DS}/one`,
      'http://x/two': `${DS}/two`,
    });
    expect(foreignQuadTargets(out, DS, new Set())).toEqual([]);
  });

  it('leaves registered targets alone', () => {
    const files = [quad('a.nq', ['http://x/one'])];
    const out = namespaceForeignQuadTargets(files, DS, new Set(['http://x/one']));
    expect(out[0]).toBe(files[0]);
  });

  it('uses the same collision suffixes as namespaceTargets', () => {
    const files = [quad('a.nq', ['http://x/a/data', 'http://y/data'])];
    expect(namespaceForeignQuadTargets(files, DS, new Set())[0].graphIriRenameMap).toEqual({
      'http://x/a/data': `${DS}/data`,
      'http://y/data': `${DS}/data-2`,
    });
  });

  it('does not touch triple files', () => {
    const files = [triple('a.ttl', 'http://x/g')];
    expect(namespaceForeignQuadTargets(files, DS, new Set())[0]).toBe(files[0]);
  });
});

describe('detectGraphIriFromContent', () => {
  it('reads the fourth term of each N-Quads line, skipping comments and blanks', () => {
    const content = [
      '# comment',
      '',
      '<http://e/s> <http://e/p> "lit" <http://e/g1> .',
      '<http://e/s> <http://e/p> "x"@en <http://e/g2> .',
      '<http://e/s> <http://e/p> <http://e/o> .',
      '<http://e/s> <http://e/p> <http://e/o> <http://e/g1> .',
    ].join('\n');
    expect(detectGraphIriFromContent('d.nq', content)).toEqual(['http://e/g1', 'http://e/g2']);
  });

  it('only looks at the first 200 lines of N-Quads', () => {
    const lines = Array.from({ length: 200 }, () => '<http://e/s> <http://e/p> <http://e/o> <http://e/early> .');
    lines.push('<http://e/s> <http://e/p> <http://e/o> <http://e/late> .');
    expect(detectGraphIriFromContent('d.nq', lines.join('\n'))).toEqual(['http://e/early']);
  });

  it('finds full-IRI and prefixed graph names in TriG, resolving prefixes', () => {
    const content = [
      '@prefix ex: <http://e/ns/> .',
      'PREFIX other: <http://o/>',
      '<http://e/full> { <http://e/s> <http://e/p> <http://e/o> . }',
      'GRAPH ex:named { <http://e/s> <http://e/p> <http://e/o> . }',
      'other:thing { <http://e/s> <http://e/p> <http://e/o> . }',
      'unknown:skipped { <http://e/s> <http://e/p> <http://e/o> . }',
    ].join('\n');
    expect(detectGraphIriFromContent('d.trig', content)).toEqual([
      'http://e/full', 'http://e/ns/named', 'http://o/thing',
    ]);
  });

  it('matches the extension case-insensitively', () => {
    expect(detectGraphIriFromContent('D.NQ', '<http://e/s> <http://e/p> <http://e/o> <http://e/g> .')).toEqual(['http://e/g']);
  });

  it('finds nothing in a triple format', () => {
    expect(detectGraphIriFromContent('d.ttl', '<http://e/s> <http://e/p> <http://e/o> <http://e/g> .')).toEqual([]);
  });
});

describe('quadFileHasDefaultGraphTriples', () => {
  it('N-Quads: a 3-term statement with a literal object is a default-graph triple', () => {
    expect(quadFileHasDefaultGraphTriples('d.nq', '<http://e/s> <http://e/p> "lit" .')).toBe(true);
  });
  // Today's limit of the heuristic: a 3-term statement whose OBJECT is an IRI ends
  // in `<iri> .` exactly like a quad's graph term, so it is not reported.
  it('N-Quads: a 3-term statement with an IRI object is NOT reported (heuristic limit)', () => {
    expect(quadFileHasDefaultGraphTriples('d.nq', '<http://e/s> <http://e/p> <http://e/o> .')).toBe(false);
  });
  it('N-Quads: only 4-term statements means none', () => {
    expect(quadFileHasDefaultGraphTriples('d.nq', '# c\n<http://e/s> <http://e/p> <http://e/o> <http://e/g> .\n')).toBe(false);
  });
  it('TriG: a top-level triple outside any block is default-graph', () => {
    const content = '@prefix e: <http://e/> .\nPREFIX x: <http://x/>\nBASE <http://b/>\n<http://e/s> <http://e/p> <http://e/o> .\n<http://e/g> { <http://e/s> <http://e/p> <http://e/o> . }';
    expect(quadFileHasDefaultGraphTriples('d.trig', content)).toBe(true);
  });
  it('TriG: prefixes and graph blocks alone are not default-graph triples', () => {
    const content = '@prefix e: <http://e/> .\nPREFIX x: <http://x/>\n<http://e/g> { <http://e/s> <http://e/p> <http://e/o> . }';
    expect(quadFileHasDefaultGraphTriples('d.trig', content)).toBe(false);
  });
  it('is false for other formats', () => {
    expect(quadFileHasDefaultGraphTriples('d.ttl', '<http://e/s> <http://e/p> <http://e/o> .')).toBe(false);
  });
});
