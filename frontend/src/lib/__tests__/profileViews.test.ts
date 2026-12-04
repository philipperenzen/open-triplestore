// The views on requirement profiles: the mark for what a profile asks, the
// shape graphs of a dataset with each profile under its base, the
// completeness section, a profile as an overlay in the shape graph editor,
// and the per-profile lines on the resource page. The fixture is one base
// (bridge shapes) with two purposes on it: an asset list and an inspection.
import { describe, it, expect, vi, beforeAll, afterEach } from 'vitest';
import { render, cleanup, fireEvent, within } from '@testing-library/svelte';
import { tick } from 'svelte';
import { init, addMessages } from 'svelte-i18n';
import en from '../i18n/en.json';
import AskMark from '../../components/profiles/AskMark.svelte';
import EffectiveShapes from '../../components/profiles/EffectiveShapes.svelte';
import ProfileCompleteness from '../../components/profiles/ProfileCompleteness.svelte';
import ProfileOverlay from '../../components/profiles/ProfileOverlay.svelte';
import ResourceContext from '../../components/ResourceContext.svelte';
import { parseShapesGraph } from '../shaclModel';
import type { Completeness, InstanceProfiles, Profile } from '../shaclProfiles';
import type { ValidationUnitRow } from '../validationReport';

const EX = 'http://example.org/def/';
const BASE = 'http://example.org/shapes/base';
const ASSET_LIST = 'http://example.org/shapes/profile/asset-list';
const INSPECTION = 'http://example.org/shapes/profile/inspection';
const XSD_STRING = 'http://www.w3.org/2001/XMLSchema#string';

beforeAll(() => {
  addMessages('en', en as unknown as Parameters<typeof addMessages>[1]);
  init({ fallbackLocale: 'en', initialLocale: 'en' });
});
afterEach(() => cleanup());

async function flush() {
  for (let i = 0; i < 6; i++) { await Promise.resolve(); await tick(); }
}
const text = (el: Element | null | undefined) => (el?.textContent ?? '').replace(/\s+/g, ' ').trim();
const hrefs = (root: Element) => [...root.querySelectorAll('a')].map((a) => a.getAttribute('href'));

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

describe('the mark for what a profile asks', () => {
  it('says it in a word, on screen or for a screen reader', () => {
    const shown = render(AskMark, { props: { ask: 'required', words: true } });
    expect(shown.container.querySelector('[data-ask="required"] .word')?.textContent).toBe('Required');
    cleanup();

    const mark = render(AskMark, { props: { ask: 'none' } });
    const el = mark.container.querySelector('[data-ask="none"]')!;
    expect(el.getAttribute('title')).toBe('Not asked');
    expect(el.querySelector('.sr-only')?.textContent).toBe('Not asked');
  });
});

describe('the shape graphs of a dataset', () => {
  const shapes = [
    { id: 'sg-base', name: 'Bridge shapes', graph_iri: BASE, status: 'published' },
    { id: 'sg-assets', name: 'Asset list', graph_iri: ASSET_LIST, status: 'draft' },
  ];
  const profiles = [
    profile({ graph_iri: ASSET_LIST, title: 'Asset list' }),
    // Not a shape graph of the list: it comes with the model.
    profile({ graph_iri: INSPECTION, title: 'Inspection', source: 'model' }),
  ];
  const unit = (graph: string, outcome: ValidationUnitRow['outcome'], results = 0): ValidationUnitRow => ({
    shapes_graph: graph,
    shapes_graphs: [graph],
    role: graph === BASE ? 'base' : 'profile',
    focus_nodes: outcome === 'nothing_checked' ? 0 : 4,
    results_count: results,
    conforms: outcome === 'conforms',
    outcome,
  });
  const props = { shapes, boundIds: new Set(['sg-base']), profiles, datasetId: 'bridges' };

  it('lists each profile under its base, not beside it', () => {
    const { container } = render(EffectiveShapes, { props });
    const groups = container.querySelectorAll('.es-list > .es-group');
    expect(groups).toHaveLength(1);
    expect(text(groups[0].querySelector(':scope > .es-item'))).toContain('Bridge shapes');
    const under = [...groups[0].querySelectorAll('.es-profiles > li')].map((li) => li.getAttribute('data-profile'));
    expect(under).toEqual([ASSET_LIST, INSPECTION]);
    // The base opens as it did; a profile opens with the dataset it is read in.
    expect(hrefs(container)).toEqual(['/shacl/shapes/sg-base', '/shacl/shapes/sg-assets?dataset=bridges']);
    expect(text(container.querySelector(`[data-profile="${INSPECTION}"]`))).toContain('from the model');
    // No report on screen: no result is claimed.
    expect(container.querySelector('[data-outcome]')).toBeNull();
  });

  it('shows the result of each unit, and "nothing was checked" as that', () => {
    const units = [unit(BASE, 'conforms'), unit(ASSET_LIST, 'nothing_checked'), unit(INSPECTION, 'does_not_conform', 3)];
    const { container } = render(EffectiveShapes, { props: { ...props, units } });
    const outcome = (sel: string) => container.querySelector(`${sel} [data-outcome]`);
    expect(outcome('.es-group > .es-item')?.getAttribute('data-outcome')).toBe('conforms');
    const unchecked = outcome(`[data-profile="${ASSET_LIST}"]`)!;
    expect(unchecked.getAttribute('data-outcome')).toBe('nothing_checked');
    expect(text(unchecked)).toBe('Nothing was checked');
    expect(text(outcome(`[data-profile="${INSPECTION}"]`))).toBe('Does not conform (3)');
  });
});

describe('completeness of a dataset for its profiles', () => {
  const bridge = `${EX}Bridge`;
  const counts: Completeness = {
    dataset: 'bridges',
    profile: ASSET_LIST,
    title: 'Asset list',
    profile_of: [BASE],
    partial: false,
    classes: [
      {
        class: bridge,
        shape: `${BASE}#Bridge`,
        label: 'Bridge',
        instances: 4,
        complete: 3,
        properties: [
          { path: `${EX}name`, label: 'name', min: 1, required: true, filled: 3 },
          { path: `${EX}length`, label: null, min: 0, required: false, filled: 1 },
        ],
      },
    ],
    missing: { total: 0, limit: 0, offset: 0, items: [] },
  };
  const page: Completeness = {
    ...counts,
    missing: {
      total: 1,
      limit: 20,
      offset: 0,
      items: [{ instance: 'http://example.org/id/b4', class: bridge, shape: `${BASE}#Bridge`, paths: [`${EX}name`] }],
    },
  };
  const listed = [
    profile({ graph_iri: ASSET_LIST, title: 'Asset list' }),
    profile({ graph_iri: INSPECTION, title: 'Inspection', withheld: true }),
  ];

  it('counts each readable profile once and shows a bar per class', async () => {
    const load = vi.fn(async () => counts);
    const { container } = render(ProfileCompleteness, { props: { datasetId: 'bridges', profiles: listed, load } });
    await flush();

    expect(load).toHaveBeenCalledTimes(1);
    expect(load).toHaveBeenCalledWith('bridges', ASSET_LIST, expect.objectContaining({ limit: 0 }));
    const row = container.querySelector<HTMLButtonElement>(`[data-profile="${ASSET_LIST}"] .pc-row`)!;
    expect(row.getAttribute('aria-expanded')).toBe('false');
    expect(text(row)).toContain('Bridge');
    expect(text(row)).toContain('3 of 4 complete');
    // One required path, filled on three of four instances.
    expect(row.querySelector('[role="img"]')?.getAttribute('aria-label')).toBe('75% of the required values filled');
    // A profile on a base the caller may not read is named, not counted.
    expect(text(container.querySelector(`[data-profile="${INSPECTION}"]`))).toContain('Not counted.');
  });

  it('opens a class to its properties and a property to the instances that miss it', async () => {
    const load = vi.fn(async (_dataset: string, _profile: string, opts: { path?: string } = {}) => (opts.path ? page : counts));
    const { container } = render(ProfileCompleteness, {
      props: { datasetId: 'bridges', profiles: listed, load: load as never },
    });
    await flush();
    await fireEvent.click(container.querySelector('.pc-row')!);
    await flush();

    const name = container.querySelector<HTMLElement>(`tr[data-path="${EX}name"]`)!;
    expect(name.querySelector('[data-ask]')?.getAttribute('data-ask')).toBe('required');
    expect(text(name)).toContain('3 of 4');
    // Only a required path has instances to show.
    const optional = container.querySelector<HTMLElement>(`tr[data-path="${EX}length"]`)!;
    expect(optional.querySelector('[data-ask]')?.getAttribute('data-ask')).toBe('optional');
    expect(optional.querySelector('button')).toBeNull();

    await fireEvent.click(within(name).getByRole('button', { name: 'Show the 1 instance' }));
    await flush();
    expect(load).toHaveBeenLastCalledWith('bridges', ASSET_LIST, { class: bridge, path: `${EX}name`, limit: 20, offset: 0 });
    // Each instance opens in the triple browser, within this dataset.
    expect(hrefs(container)).toEqual([
      `/browse?subject=${encodeURIComponent('http://example.org/id/b4')}&dataset=bridges`,
    ]);
    expect(text(container.querySelector('.pc-listing-head'))).toBe('Instances without name: 1–1 of 1');
  });

  it('says so when a count fails', async () => {
    const load = vi.fn(async () => { throw new Error('the count failed'); });
    const { container } = render(ProfileCompleteness, {
      props: { datasetId: 'bridges', profiles: listed, load: load as never },
    });
    await flush();
    expect(text(container.querySelector('[role="alert"]'))).toBe('the count failed');
  });
});

describe('a profile in the shape graph editor', () => {
  const turtle = `
    @prefix sh: <http://www.w3.org/ns/shacl#> .
    @prefix ex: <${EX}> .
    <${BASE}#Bridge> a sh:NodeShape ;
      sh:property [ sh:path ex:name ; sh:minCount 1 ] ;
      sh:property [ sh:path ex:length ; sh:minCount 0 ] .
  `;
  const listed = profile({
    graph_iri: ASSET_LIST,
    classes: [
      {
        class: `${EX}Bridge`,
        shape: `${BASE}#Bridge`,
        label: 'Bridge',
        properties: [
          { path: `${EX}length`, label: null, min: 0, max: null, required: false, in_base: false, base: null },
          {
            path: `${EX}name`, label: 'name', min: 1, max: null, required: true, in_base: true,
            base: { min: 1, max: 1, datatype: XSD_STRING, node_kind: null },
          },
        ],
      },
    ],
    findings: [{ code: 'path_not_in_base', shape: `${BASE}#Bridge`, path: `${EX}length`, message: 'not in the base' }],
  });
  const row = (root: Element, path: string) => root.querySelector<HTMLElement>(`tr[data-path="${EX}${path}"]`)!;

  it('shows each entry next to the base property it restricts', () => {
    const { container } = render(ProfileOverlay, { props: { turtle, profile: listed, onChange: vi.fn() } });
    const shape = container.querySelector(`[data-shape="${BASE}#Bridge"]`)!;
    // The shape is about the class its base targets: it is not shown as a shape without a target.
    expect(text(shape.querySelector('.po-about'))).toBe('about Bridge');

    const name = row(container, 'name');
    const base = [...name.querySelectorAll('.po-base')].map(text);
    expect(base[0]).toBe('1..1');
    expect(base[1]).toContain('string');
    // The base's side is text; the profile's cardinality is the only thing to edit.
    expect(name.querySelectorAll('.po-base input')).toHaveLength(0);
    const min = within(name).getByLabelText<HTMLInputElement>('Minimum count for name');
    expect(min.value).toBe('1');
    expect(min.disabled).toBe(false);
    expect(name.querySelector('[data-ask]')?.getAttribute('data-ask')).toBe('required');

    // A path the base does not have: said on its row.
    expect(text(row(container, 'length'))).toContain('not in the base');
    expect(container.querySelector('[data-code="path_not_in_base"]')).not.toBeNull();
  });

  it('writes an edited cardinality into the Turtle and notes what no longer lines up', async () => {
    const onChange = vi.fn();
    const view = render(ProfileOverlay, { props: { turtle, profile: listed, onChange } });
    const min = within(row(view.container, 'name')).getByLabelText<HTMLInputElement>('Minimum count for name');
    await fireEvent.change(min, { target: { value: '0' } });

    expect(onChange).toHaveBeenCalledTimes(1);
    const next = onChange.mock.calls[0][0] as string;
    const name = parseShapesGraph(next).shapes[0].properties.find((p) => p.path === `${EX}name`)!;
    expect(name.c.minCount).toBe(0);

    await view.rerender({ turtle: next, profile: listed, onChange });
    const note = view.container.querySelector('[data-code="min_count_below_base"]');
    expect(text(note)).toContain('Minimum 0 is below the minimum 1 of the base');
    expect(row(view.container, 'name').querySelector('[data-ask]')?.getAttribute('data-ask')).toBe('optional');
  });

  it('ignores a count that is not a number of values', async () => {
    const onChange = vi.fn();
    const { container } = render(ProfileOverlay, { props: { turtle, profile: listed, onChange } });
    const max = within(row(container, 'name')).getByLabelText<HTMLInputElement>('Maximum count for name');
    await fireEvent.change(max, { target: { value: '-1' } });
    expect(onChange).not.toHaveBeenCalled();
  });

  it('offers nothing to edit while the Turtle does not parse', () => {
    const { container } = render(ProfileOverlay, {
      props: { turtle: '<broken', profile: listed, onChange: vi.fn() },
    });
    expect(container.querySelector('[role="alert"]')).not.toBeNull();
    expect(container.querySelectorAll('input:not([disabled])')).toHaveLength(0);
  });
});

describe('an instance against the profiles, on the resource page', () => {
  const bridge = `${EX}Bridge`;
  const instance = 'http://example.org/id/b1';
  const context = {
    defined_in: [],
    instance_of: [{ iri: bridge, defined_in: [] }],
    datasets: [{ id: 'inspections', name: 'Inspections', conforms_to: null }],
    conforming_datasets: [],
    instances: { total: 0, sources: [] },
  };
  const answer: InstanceProfiles = {
    dataset: 'inspections',
    instance,
    partial: false,
    profiles: [
      {
        profile: ASSET_LIST, title: 'Asset list', profile_of: [BASE], withheld: false, complete: true,
        classes: [{
          class: bridge, shape: `${BASE}#Bridge`, label: 'Bridge', complete: true,
          properties: [{ path: `${EX}name`, label: 'name', min: 1, required: true, filled: true }],
        }],
      },
      {
        profile: INSPECTION, title: 'Inspection', profile_of: [BASE], withheld: false, complete: false,
        classes: [{
          class: bridge, shape: `${BASE}#Bridge`, label: 'Bridge', complete: false,
          properties: [
            { path: `${EX}inspected`, label: 'inspected', min: 1, required: true, filled: false },
            { path: `${EX}name`, label: 'name', min: 1, required: true, filled: false },
            { path: `${EX}length`, label: null, min: 0, required: false, filled: false },
          ],
        }],
      },
      // Not about this instance: no line.
      { profile: 'http://example.org/shapes/profile/tunnels', title: 'Tunnels', profile_of: [BASE], withheld: false, complete: null, classes: [] },
    ],
  };

  it('has one line per profile in scope: complete, or what is missing', async () => {
    const loadProfiles = vi.fn(async () => answer);
    const { container } = render(ResourceContext, { props: { context, iri: instance, loadProfiles } });
    await flush();

    expect(loadProfiles).toHaveBeenCalledTimes(1);
    expect(loadProfiles.mock.calls[0].slice(0, 2)).toEqual(['inspections', instance]);
    const lines = [...container.querySelectorAll('.rc-profile')];
    expect(lines.map((li) => [li.getAttribute('data-profile'), li.getAttribute('data-complete')])).toEqual([
      [ASSET_LIST, 'true'],
      [INSPECTION, 'false'],
    ]);
    // Only what is required and not there; an optional path is not "missing".
    expect(lines.map(text)).toEqual(['Asset list: complete', 'Inspection: missing inspected, name']);
  });

  it('leaves the lines out when the answer does not come', async () => {
    const loadProfiles = vi.fn(async () => { throw new Error('no answer'); });
    const { container } = render(ResourceContext, { props: { context, iri: instance, loadProfiles: loadProfiles as never } });
    await flush();
    expect(container.querySelector('.rc-profiles')).toBeNull();
    expect(text(container)).toContain('Inspections');
  });
});
