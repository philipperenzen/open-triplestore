// The matrix of properties against requirement profiles: for one class a row
// per property and a column per profile, each cell required, optional or not
// asked, and the same cells as a CSV download.
import { describe, it, expect, beforeAll, beforeEach, afterEach, vi } from 'vitest';
import { render, cleanup, fireEvent } from '@testing-library/svelte';
import { tick } from 'svelte';
import { init, addMessages } from 'svelte-i18n';
import en from '../i18n/en.json';

vi.mock('../api', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../api')>()),
  listShaclProfiles: vi.fn(),
  getDataset: vi.fn(),
  getDataModel: vi.fn(),
}));
vi.mock('../rdf-utils', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../rdf-utils')>()),
  downloadFile: vi.fn(),
}));

import { getDataModel, getDataset, listShaclProfiles } from '../api';
import { downloadFile } from '../rdf-utils';
import ProfileMatrix from '../../pages/ProfileMatrix.svelte';
import type { Profile, ProfileProperty } from '../shaclProfiles';

const EX = 'http://example.org/def/';
const BASE = 'http://example.org/shapes/base';
const ASSET_LIST = 'http://example.org/shapes/profile/asset-list';
const INSPECTION = 'http://example.org/shapes/profile/inspection';

const base = { min: null, max: 1, datatype: null, node_kind: null };
const asked = (local: string, min: number): ProfileProperty => ({
  path: EX + local, label: local, min, max: null, required: min >= 1, in_base: true, base,
});
const profile = (graph: string, title: string, over: Partial<Profile>): Profile => ({
  graph_iri: graph, title, description: null, version: null, source: 'dataset',
  profile_of: [BASE], withheld: false, classes: [], findings: [], ...over,
});

const profiles: Profile[] = [
  profile(ASSET_LIST, 'Asset list', {
    classes: [
      {
        class: EX + 'Bridge', shape: `${BASE}#Bridge`, label: 'Bridge',
        properties: [asked('length', 0), asked('name', 1)],
        unasked: [{ path: EX + 'builtIn', label: 'built in', base }, { path: EX + 'inspected', label: 'inspected', base }],
      },
      { class: EX + 'Sensor', shape: `${BASE}#Sensor`, label: 'Sensor', properties: [asked('name', 1)] },
    ],
  }),
  profile(INSPECTION, 'Inspection', {
    classes: [{
      class: EX + 'Bridge', shape: `${BASE}#Bridge`, label: 'Bridge',
      properties: [asked('inspected', 1), asked('name', 1)],
      unasked: [{ path: EX + 'builtIn', label: 'built in', base }, { path: EX + 'length', label: 'length', base }],
    }],
  }),
  profile('http://example.org/shapes/profile/closed', 'Closed', { withheld: true }),
];

beforeAll(() => {
  addMessages('en', en as unknown as Parameters<typeof addMessages>[1]);
  init({ fallbackLocale: 'en', initialLocale: 'en' });
});
beforeEach(() => {
  vi.mocked(listShaclProfiles).mockReset().mockResolvedValue({ dataset: 'bridges', profiles } as never);
  vi.mocked(getDataset).mockReset().mockResolvedValue({ id: 'bridges', name: 'Bridges' } as never);
  vi.mocked(getDataModel).mockReset().mockResolvedValue({ id: 'bridge-model', name: 'Bridge model' } as never);
  vi.mocked(downloadFile).mockReset();
  window.history.replaceState({}, '', '/datasets/bridges/profiles');
});
afterEach(() => cleanup());

async function flush() {
  for (let i = 0; i < 6; i++) { await Promise.resolve(); await tick(); }
}

const cells = (container: HTMLElement) =>
  Object.fromEntries(
    [...container.querySelectorAll<HTMLElement>('.pm-table tbody tr')].map((tr) => [
      tr.getAttribute('data-path')!.slice(EX.length),
      [...tr.querySelectorAll('td[data-profile] [data-ask]')].map((el) => el.getAttribute('data-ask')),
    ]),
  );

describe('the matrix of properties against profiles', () => {
  it('asks for the rest of each base shape and shows a row per property, a column per profile', async () => {
    const { container } = render(ProfileMatrix, { props: { id: 'bridges', scope: 'dataset' } });
    await flush();

    expect(listShaclProfiles).toHaveBeenCalledWith({ dataset: 'bridges' }, { unasked: true });
    const heads = [...container.querySelectorAll('.pm-table thead th')].map((th) => th.textContent?.trim());
    expect(heads).toEqual(['Property', 'Asset list', 'Inspection', 'Asked by']);
    // Bridge comes first; a property no profile asks for has its row too.
    expect(cells(container)).toEqual({
      builtIn: ['none', 'none'],
      inspected: ['none', 'required'],
      length: ['optional', 'none'],
      name: ['required', 'required'],
    });
    // A profile on a base the caller may not read is counted, not shown.
    expect(container.querySelector('[role="note"]')?.textContent).toContain('1 profile is left out');
    expect(container.querySelectorAll('.pm-profile')).toHaveLength(2);
  });

  it('answers what two purposes have in common', async () => {
    const { container } = render(ProfileMatrix, { props: { id: 'bridges', scope: 'dataset' } });
    await flush();
    const filter = container.querySelector<HTMLSelectElement>('#pm-filter')!;
    filter.value = 'shared';
    await fireEvent.change(filter);
    await flush();
    expect(Object.keys(cells(container))).toEqual(['name']);

    filter.value = 'asked';
    await fireEvent.change(filter);
    await flush();
    expect(Object.keys(cells(container)).sort()).toEqual(['inspected', 'length', 'name']);
  });

  it('opens on the class the link names and switches class', async () => {
    window.history.replaceState({}, '', `/datasets/bridges/profiles?class=${encodeURIComponent(EX + 'Sensor')}`);
    const { container } = render(ProfileMatrix, { props: { id: 'bridges', scope: 'dataset' } });
    await flush();
    // The inspection asks nothing of sensors.
    expect(cells(container)).toEqual({ name: ['required', 'none'] });

    await fireEvent.change(container.querySelector('#pm-class')!, { target: { value: EX + 'Bridge' } });
    await flush();
    expect(Object.keys(cells(container))).toHaveLength(4);
  });

  it('leaves a profile out of the table when it is unticked', async () => {
    const { container } = render(ProfileMatrix, { props: { id: 'bridges', scope: 'dataset' } });
    await flush();
    const boxes = container.querySelectorAll<HTMLInputElement>('.pm-profile input');
    await fireEvent.click(boxes[1]);
    await flush();
    expect(cells(container).name).toEqual(['required']);
    // "inspected" is asked by the inspection only: with that column gone, nobody on screen asks for it.
    expect(cells(container).inspected).toEqual(['none']);
  });

  it('downloads the cells on screen as CSV', async () => {
    const { container } = render(ProfileMatrix, { props: { id: 'bridges', scope: 'dataset' } });
    await flush();
    await fireEvent.click(container.querySelector('.pm-download')!);

    expect(downloadFile).toHaveBeenCalledTimes(1);
    const [csv, name, type] = vi.mocked(downloadFile).mock.calls[0] as [string, string, string];
    expect(name).toBe('profiles-bridges-Bridge.csv');
    expect(type).toContain('text/csv');
    expect(csv.split('\r\n').filter(Boolean)).toEqual([
      '"Property","Path","Asset list","Inspection"',
      `"built in","${EX}builtIn","Not asked","Not asked"`,
      `"inspected","${EX}inspected","Not asked","Required"`,
      `"length","${EX}length","Optional","Not asked"`,
      `"name","${EX}name","Required","Required"`,
    ]);
  });

  it('serves a model version too', async () => {
    window.history.replaceState({}, '', '/models/bridge-model/profiles?version=2.0');
    vi.mocked(listShaclProfiles).mockResolvedValue({ model: 'bridge-model', version: '2.0', profiles } as never);
    const { container } = render(ProfileMatrix, { props: { id: 'bridge-model', scope: 'model' } });
    await flush();
    expect(listShaclProfiles).toHaveBeenCalledWith({ model: 'bridge-model', version: '2.0' }, { unasked: true });
    expect(container.querySelector('.pm-version')?.textContent).toBe('Version 2.0');
    expect(Object.keys(cells(container))).toHaveLength(4);
  });

  it('says so when nothing is in scope', async () => {
    vi.mocked(listShaclProfiles).mockResolvedValue({ dataset: 'bridges', profiles: [] } as never);
    const { container } = render(ProfileMatrix, { props: { id: 'bridges', scope: 'dataset' } });
    await flush();
    expect(container.textContent).toContain('No requirement profile is in scope for this dataset.');
    expect(container.querySelector('.pm-table')).toBeNull();
  });
});
