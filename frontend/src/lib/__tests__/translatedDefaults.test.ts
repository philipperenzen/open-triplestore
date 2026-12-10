// Text that used to be hard-coded English now comes from the locale files: the
// confirm dialog's default labels, the shape catalog, the section nav, the lazy
// page states, the 3D-tiles viewer and the SPARQL query templates. English
// stays as it was; Dutch no longer shows English.
import { describe, it, expect, vi, beforeAll, beforeEach, afterEach } from 'vitest';
import { render, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { init, addMessages, locale } from 'svelte-i18n';
import en from '../i18n/en.json';
import nl from '../i18n/nl.json';

const api = vi.hoisted(() => ({
  listShapesCatalog: vi.fn(),
  listShapeGraphs: vi.fn(),
  sparqlQuery: vi.fn(),
  listDatasets: vi.fn(),
  listOrganisations: vi.fn(),
  listServices: vi.fn(),
  listDatasetGraphs: vi.fn(),
  listDatasetVersions: vi.fn(),
  getDataset: vi.fn(),
  getOrganisation: vi.fn(),
  llmHealth: vi.fn(),
}));
vi.mock('../api.js', async (importOriginal) => ({ ...((await importOriginal()) as object), ...api }));

import ConfirmModal from '../../components/ConfirmModal.svelte';
import ShapesCatalog from '../../components/ShapesCatalog.svelte';
import SectionNav from '../../components/SectionNav.svelte';
import LazyPage from '../../components/LazyPage.svelte';
import CesiumViewer from '../../components/viewer/CesiumViewer.svelte';
import SparqlEditor from '../../pages/SparqlEditor.svelte';

beforeAll(() => {
  addMessages('en', en as never);
  addMessages('nl', nl as never);
  init({ fallbackLocale: 'en', initialLocale: 'en' });
});

beforeEach(() => {
  locale.set('en');
  api.listShapesCatalog.mockResolvedValue({
    graphs: [
      { graph: 'urn:g:one', node_count: 1, property_count: 2, total: 3, registered: false },
      { graph: 'urn:g:two', node_count: 4, property_count: 0, total: 4, registered: false },
    ],
  });
  api.listShapeGraphs.mockResolvedValue([]);
  api.llmHealth.mockResolvedValue({});
  for (const k of ['listDatasets', 'listOrganisations', 'listServices', 'listDatasetGraphs', 'listDatasetVersions']) {
    (api as Record<string, ReturnType<typeof vi.fn>>)[k].mockResolvedValue([]);
  }
});
afterEach(() => cleanup());

describe('ConfirmModal defaults', () => {
  it('English: Are you sure? / Delete / Cancel', () => {
    const { container } = render(ConfirmModal);
    expect(container.querySelector('.confirm-title')?.textContent).toBe('Are you sure?');
    expect(container.querySelector('.confirm-btn-danger')?.textContent?.trim()).toBe('Delete');
    expect(container.querySelector('.modal-cancel')?.textContent?.trim()).toBe('Cancel');
  });

  it('Dutch: the labels a caller does not pass are Dutch', () => {
    locale.set('nl');
    const { container } = render(ConfirmModal, { props: { title: 'Dataset verwijderen?' } });
    expect(container.querySelector('.confirm-title')?.textContent).toBe('Dataset verwijderen?');
    expect(container.querySelector('.confirm-btn-danger')?.textContent?.trim()).toBe(nl.system.delete);
    expect(container.querySelector('.modal-cancel')?.textContent?.trim()).toBe(nl.system.cancel);
    expect(nl.system.cancel).not.toBe('Cancel');
  });

  it('labels a caller passes are used as given', () => {
    const { container } = render(ConfirmModal, { props: { title: 'T', confirmLabel: 'Go', cancelLabel: 'Stop' } });
    expect(container.querySelector('.confirm-btn-danger')?.textContent?.trim()).toBe('Go');
    expect(container.querySelector('.modal-cancel')?.textContent?.trim()).toBe('Stop');
  });
});

describe('ShapesCatalog', () => {
  it('English text is unchanged', async () => {
    const { container, findByPlaceholderText } = render(ShapesCatalog);
    await findByPlaceholderText('Filter graphs — and shapes within an open graph…');
    await waitFor(() => expect(container.querySelector('.summary-line')).not.toBeNull());
    expect(container.querySelector('.summary-line')?.textContent?.replace(/\s+/g, ' ').trim()).toBe('2 graphs · 7 shapes (5 node · 2 property)');
    const counts = Array.from(container.querySelectorAll('.grp-counts')).map((e) => e.textContent?.replace(/\s+/g, ' ').trim());
    expect(counts).toEqual(['3 (1 node · 2 prop)', '4 (4 node)']);
    expect(container.textContent).toContain('not in Library');
    expect(container.querySelector('[role="group"]')?.getAttribute('aria-label')).toBe('Filter by shape type');
    expect(container.textContent).toContain('Both');
  });

  it('Dutch text is Dutch', async () => {
    locale.set('nl');
    const { container } = render(ShapesCatalog);
    await waitFor(() => expect(container.querySelector('.summary-line')).not.toBeNull());
    expect(container.querySelector('.summary-line')?.textContent).toContain('2 grafen');
    expect(container.textContent).toContain(nl.components.shapesCatalog.notInLibrary);
    expect(container.querySelector('[role="group"]')?.getAttribute('aria-label')).toBe(nl.components.shapesCatalog.filterByType);
  });
});

describe('SectionNav', () => {
  const sections = [{ id: 'a', label: 'A' }, { id: 'b', label: 'B' }, { id: 'c', label: 'C' }];
  it('names the navigation in the UI language', () => {
    const { container } = render(SectionNav, { props: { sections } });
    expect(container.querySelector('nav')?.getAttribute('aria-label')).toBe('Page sections');
    cleanup();
    locale.set('nl');
    const nlRender = render(SectionNav, { props: { sections } });
    expect(nlRender.container.querySelector('nav')?.getAttribute('aria-label')).toBe(nl.components.sectionNav.pageSections);
  });
});

describe('LazyPage', () => {
  it('shows a translated failure', async () => {
    const loader = () => Promise.reject({});
    const { container } = render(LazyPage, { props: { loader } });
    await waitFor(() => expect(container.textContent).toContain('Failed to load page: Failed to load page'));
    cleanup();
    locale.set('nl');
    const nlRender = render(LazyPage, { props: { loader } });
    await waitFor(() => expect(nlRender.container.textContent).toContain(nl.components.lazyPage.loadFailed));
  });
});

describe('CesiumViewer', () => {
  it('labels the viewer and its loading state in the UI language', () => {
    const { container } = render(CesiumViewer, { props: { datasetId: 'd1' } });
    expect(container.querySelector('[role="application"]')?.getAttribute('aria-label')).toBe('3D tiles viewer');
    expect(container.textContent).toContain('Loading 3D tiles…');
    cleanup();
    locale.set('nl');
    const nlRender = render(CesiumViewer, { props: { datasetId: 'd1' } });
    expect(nlRender.container.querySelector('[role="application"]')?.getAttribute('aria-label')).toBe(nl.viewer.cesium.viewerLabel);
    expect(nlRender.container.textContent).toContain(nl.viewer.cesium.loading);
  });
});

describe('SPARQL templates', () => {
  async function templateNames(): Promise<string[]> {
    const { container } = render(SparqlEditor);
    const btn = await waitFor(() => {
      const el = container.querySelector<HTMLButtonElement>('.templates-wrapper > button');
      expect(el).not.toBeNull();
      return el as HTMLButtonElement;
    });
    await fireEvent.click(btn);
    return Array.from(container.querySelectorAll('.templates-dropdown .dd-title')).map((e) => e.textContent ?? '');
  }

  it('English names are unchanged', async () => {
    expect(await templateNames()).toEqual([
      'List classes', 'Class hierarchy', 'Properties with domain/range', 'SHACL shapes', 'Count by type', 'Named graphs',
    ]);
  });

  it('Dutch names are Dutch', async () => {
    locale.set('nl');
    const names = await templateNames();
    expect(names).toHaveLength(6);
    expect(names[0]).toBe(nl.pages.sparql.tplListClasses);
    expect(names[0]).not.toBe('List classes');
  });
});
