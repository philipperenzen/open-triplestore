// Requirement profiles in the model viewer's class panel: a column per
// profile next to a class's attributes and relations, a picker above the tree
// that filters it to what one profile asks, and a warning for a property a
// profile asks for that the class does not have. A model without profiles
// shows none of it.
import { describe, it, expect, beforeAll, beforeEach, vi } from 'vitest';
import { render, fireEvent } from '@testing-library/svelte';
import { tick } from 'svelte';
import { init, addMessages } from 'svelte-i18n';
import { Parser, Store } from 'n3';
import en from '../i18n/en.json';

vi.mock('../api', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../api')>()),
  sparqlQuery: vi.fn(),
}));

import { sparqlQuery } from '../api';
import OntologyModelViewer from '../../components/OntologyModelViewer.svelte';
import type { Profile, ProfileProperty } from '../shaclProfiles';

const EX = 'http://example.org/ns#';
const BASE = 'http://example.org/shapes/base';
const ASSET_LIST = 'http://example.org/shapes/profile/asset-list';
const INSPECTION = 'http://example.org/shapes/profile/inspection';

beforeAll(() => {
  addMessages('en', en as unknown as Parameters<typeof addMessages>[1]);
  init({ fallbackLocale: 'en', initialLocale: 'en' });
});
beforeEach(() => {
  vi.mocked(sparqlQuery).mockReset();
  vi.mocked(sparqlQuery).mockResolvedValue({ results: { bindings: [{ n: { value: '0' } }] } } as never);
});

function store(): Store {
  return new Store(new Parser().parse(`
    @prefix ex:   <${EX}> .
    @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
    @prefix owl:  <http://www.w3.org/2002/07/owl#> .
    @prefix xsd:  <http://www.w3.org/2001/XMLSchema#> .
    ex:Asset a owl:Class ; rdfs:label "Asset"@en .
    ex:Bridge a owl:Class ; rdfs:label "Bridge"@en ; rdfs:subClassOf ex:Asset .
    ex:River a owl:Class ; rdfs:label "River"@en .
    ex:name a owl:DatatypeProperty ; rdfs:label "name"@en ; rdfs:domain ex:Asset ; rdfs:range xsd:string .
    ex:span a owl:DatatypeProperty ; rdfs:label "span"@en ; rdfs:domain ex:Bridge ; rdfs:range xsd:decimal .
    ex:crosses a owl:ObjectProperty ; rdfs:label "crosses"@en ; rdfs:domain ex:Bridge ; rdfs:range ex:River .
  `));
}

const asked = (local: string, min: number, inBase = true): ProfileProperty => ({
  path: EX + local,
  label: local,
  min,
  max: null,
  required: min >= 1,
  in_base: inBase,
  base: inBase ? { min: null, max: null, datatype: null, node_kind: null } : null,
});

function profile(graph: string, title: string, classes: Profile['classes']): Profile {
  return {
    graph_iri: graph, title, description: null, version: null, source: 'model',
    profile_of: [BASE], withheld: false, classes, findings: [],
  };
}

// The asset list needs a name of every asset, and of a bridge its span and a
// colour the class does not have. The inspection finds the span relevant and
// needs to know what the bridge crosses.
const profiles: Profile[] = [
  profile(ASSET_LIST, 'Asset list', [
    { class: EX + 'Asset', shape: `${BASE}#Asset`, label: 'Asset', properties: [asked('name', 1)] },
    { class: EX + 'Bridge', shape: `${BASE}#Bridge`, label: 'Bridge', properties: [asked('colour', 1, false), asked('span', 1)] },
  ]),
  profile(INSPECTION, 'Inspection', [
    { class: EX + 'Bridge', shape: `${BASE}#Bridge`, label: 'Bridge', properties: [asked('crosses', 1), asked('span', 0)] },
  ]),
];

async function flush() {
  for (let i = 0; i < 4; i++) { await Promise.resolve(); await tick(); }
}

async function mount(given: Profile[] | undefined) {
  const r = render(OntologyModelViewer, {
    graphIri: '', subGraphs: [], preloadedStore: store(), ...(given ? { profiles: given } : {}),
  });
  await tick();
  return r;
}

async function selectInTree(container: HTMLElement, label: string) {
  // A subclass sits under its parent, which starts closed.
  for (const toggle of container.querySelectorAll<HTMLButtonElement>('.cap-list button.t-toggle')) {
    if (!toggle.closest('.node')?.querySelector('.nested')) await fireEvent.click(toggle);
  }
  await flush();
  const btn = [...container.querySelectorAll<HTMLButtonElement>('.cls-btn')]
    .find((b) => b.querySelector('.cls-label')?.textContent === label)!;
  await fireEvent.click(btn);
  await flush();
}

const treeLabels = (container: HTMLElement) =>
  [...container.querySelectorAll('.cap-list .cls-label')].map((el) => el.textContent);
const asks = (container: HTMLElement, local: string) =>
  [...container.querySelectorAll(`.cap-detail tr[data-prop="${EX}${local}"] td.pf [data-ask]`)]
    .map((el) => el.getAttribute('data-ask'));
const rows = (container: HTMLElement) =>
  [...container.querySelectorAll('.cap-detail tr[data-prop]')].map((tr) => tr.getAttribute('data-prop')!.slice(EX.length));

describe('the class panel with requirement profiles', () => {
  it('shows nothing of profiles for a model without them', async () => {
    const { container } = await mount(undefined);
    await selectInTree(container, 'Bridge');
    expect(container.querySelector('#class-panel-profile')).toBeNull();
    expect(container.querySelector('.cap-detail .pf')).toBeNull();
    expect(container.querySelector('[data-testid="profile-extras"]')).toBeNull();
    expect(rows(container).sort()).toEqual(['crosses', 'name', 'span']);
  });

  it('adds a column per profile with a mark per property', async () => {
    const { container } = await mount(profiles);
    await selectInTree(container, 'Bridge');

    const heads = [...container.querySelectorAll('.cap-detail table')][0].querySelectorAll('th.pf');
    expect([...heads].map((th) => th.textContent?.trim())).toEqual(['Asset list', 'Inspection']);
    expect(asks(container, 'span')).toEqual(['required', 'optional']);
    expect(asks(container, 'crosses')).toEqual(['none', 'required']);
    // What a profile asks of a class holds for its subclasses.
    expect(asks(container, 'name')).toEqual(['required', 'none']);
  });

  it('lists a property a profile asks for that the class does not have, with a warning', async () => {
    const { container } = await mount(profiles);
    await selectInTree(container, 'Bridge');

    const extras = container.querySelector<HTMLElement>('[data-testid="profile-extras"]')!;
    const colour = extras.querySelector(`tr[data-prop="${EX}colour"]`)!;
    expect(colour.querySelector('[role="note"]')?.textContent?.trim()).toBe('Not a property of this class');
    expect([...colour.querySelectorAll('td.pf [data-ask]')].map((el) => el.getAttribute('data-ask')))
      .toEqual(['required', 'none']);
  });

  it('filters the tree and the class to what the picked profile asks', async () => {
    const { container } = await mount(profiles);
    expect(treeLabels(container)).toContain('River');

    const picker = container.querySelector<HTMLSelectElement>('#class-panel-profile')!;
    expect([...picker.options].map((o) => o.textContent?.trim())).toEqual([
      'All classes and properties', 'Asset list', 'Inspection',
    ]);
    await fireEvent.change(picker, { target: { value: INSPECTION } });
    await flush();

    // The inspection asks something of bridges only.
    expect(treeLabels(container)).toEqual(['Bridge']);
    await selectInTree(container, 'Bridge');
    expect(rows(container).sort()).toEqual(['crosses', 'span']);
    expect(container.querySelector('[data-testid="profile-extras"]')).toBeNull();

    await fireEvent.change(picker, { target: { value: '' } });
    await flush();
    expect(treeLabels(container)).toContain('River');
    expect(rows(container).sort()).toEqual(['colour', 'crosses', 'name', 'span']);
  });
});
