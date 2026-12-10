// Rows and tiles that look clickable must also work from the keyboard:
// Enter / Space activates them, and the selected one is announced.
import { describe, it, expect, vi, beforeAll, beforeEach } from 'vitest';
import { render, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { init, addMessages } from 'svelte-i18n';
import en from '../i18n/en.json';

vi.mock('../api.js', () => ({
  listAssets: vi.fn().mockResolvedValue([
    { id: 'a1', filename: 'roads.ttl', title: '', folder: '', content_type: 'text/turtle', size_bytes: 10, public: true, created_at: '2026-01-01T00:00:00Z' },
    { id: 'a2', filename: 'rail.ttl', title: '', folder: 'sub', content_type: 'text/turtle', size_bytes: 10, public: true, created_at: '2026-01-01T00:00:00Z' },
  ]),
  listAssetFolders: vi.fn().mockResolvedValue({ folders: [{ path: 'sub' }] }),
  uploadAsset: vi.fn(), deleteAsset: vi.fn(), moveAsset: vi.fn(), createAssetFolder: vi.fn(),
  renameAssetFolder: vi.fn(), deleteAssetFolder: vi.fn(), updateAssetVisibility: vi.fn(), updateAssetMetadata: vi.fn(),
}));

import FileBrowser from '../../components/files/FileBrowser.svelte';
import NamespacePanel from '../../components/ontology/NamespacePanel.svelte';
import PropertyAxiomPanel from '../../components/ontology/PropertyAxiomPanel.svelte';

beforeAll(() => {
  addMessages('en', en as never);
  init({ fallbackLocale: 'en', initialLocale: 'en' });
});
beforeEach(() => cleanup());

describe('FileBrowser keyboard', () => {
  it('Space selects a file tile and Enter on a folder tile opens it', async () => {
    const { container } = render(FileBrowser, { props: { datasetId: 'd1' } });
    const file = await waitFor(() => {
      const el = container.querySelector<HTMLElement>('.fb-tile:not(.fb-tile-folder)');
      expect(el).not.toBeNull();
      return el as HTMLElement;
    });
    expect(file.getAttribute('aria-pressed')).toBe('false');
    await fireEvent.keyDown(file, { key: ' ' });
    await waitFor(() => expect(container.querySelector('.fb-tile.selected')?.getAttribute('aria-pressed')).toBe('true'));

    const folder = container.querySelector<HTMLElement>('.fb-tile-folder') as HTMLElement;
    await fireEvent.keyDown(folder, { key: 'Enter' });
    await waitFor(() => expect(container.querySelector('.fb-tile-folder')).toBeNull());
  });

  it('compact list rows: Enter opens a folder, Space selects a file', async () => {
    const { container } = render(FileBrowser, { props: { datasetId: 'd1', compact: true } });
    const folderRow = await waitFor(() => {
      const el = container.querySelector<HTMLElement>('tr.fb-row-folder');
      expect(el).not.toBeNull();
      return el as HTMLElement;
    });
    expect(folderRow.getAttribute('tabindex')).toBe('0');
    const fileRow = container.querySelector<HTMLElement>('tr.fb-row:not(.fb-row-folder)') as HTMLElement;
    expect(fileRow.hasAttribute('aria-selected')).toBe(false);
    const check = () => fileRow.querySelector('.fb-check')?.getAttribute('aria-pressed');
    expect(check()).toBe('false');
    await fireEvent.keyDown(fileRow, { key: ' ' });
    await waitFor(() => expect(check()).toBe('true'));
    await fireEvent.keyDown(folderRow, { key: 'Enter' });
    await waitFor(() => expect(container.querySelector('tr.fb-row-folder')).toBeNull());
  });
});

describe('ontology rows', () => {
  it('NamespacePanel: Enter selects a namespace row', async () => {
    const model = {
      imports: [],
      namespaces: new Map([
        ['http://a.test/', { ns: 'http://a.test/', prefix: 'a', kind: 'class', count: 2, isImported: false }],
        ['http://b.test/', { ns: 'http://b.test/', prefix: 'b', kind: 'class', count: 1, isImported: false }],
      ]),
      classes: new Map(), properties: new Map(), concepts: new Map(), shapes: new Map(),
    };
    const { container } = render(NamespacePanel, { props: { model: model as never } });
    const rows = Array.from(container.querySelectorAll<HTMLElement>('tbody tr'));
    expect(rows).toHaveLength(2);
    expect(rows[1].getAttribute('tabindex')).toBe('0');
    expect(rows[1].getAttribute('aria-current')).toBe(null);
    await fireEvent.keyDown(rows[1], { key: 'Enter' });
    expect(rows[1].getAttribute('aria-current')).toBe('true');
    expect(rows[0].getAttribute('aria-current')).toBe(null);
  });

  it('PropertyAxiomPanel: Space selects a property row', async () => {
    const prop = (iri: string) => ({
      iri, label: iri, kind: 'object', characteristics: new Set<string>(), domain: [], range: [],
      comment: '', domainUnion: [], rangeUnion: [], superProperties: [], equivalentProperty: [], inverseOf: [], chains: [],
    });
    const { container } = render(PropertyAxiomPanel, { props: { properties: [prop('http://x.test/p1'), prop('http://x.test/p2')] as never } });
    const rows = Array.from(container.querySelectorAll<HTMLElement>('tbody tr'));
    expect(rows[0].getAttribute('tabindex')).toBe('0');
    await fireEvent.keyDown(rows[1], { key: ' ' });
    await waitFor(() => expect(rows[1].getAttribute('aria-current')).toBe('true'));
    expect(rows[0].getAttribute('aria-current')).toBe(null);
  });
});
