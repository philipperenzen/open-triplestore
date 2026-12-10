// Text that never went through the catalogues showed English to Dutch users:
// the modal's default cancel label, the shapes catalog and the 3D Tiles page.
// These render each one with the locale set to Dutch (and English) and read what
// is on screen.
import { describe, it, expect, vi, beforeAll, beforeEach } from 'vitest';
import fs from 'node:fs';
import path from 'node:path';
import { render, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { init, addMessages, locale } from 'svelte-i18n';
import en from '../i18n/en.json';
import nl from '../i18n/nl.json';

const api = vi.hoisted(() => ({
  listShapesCatalog: vi.fn(),
  listShapeGraphs: vi.fn(),
  createShapeGraph: vi.fn(),
  importShapesIntoGraph: vi.fn(),
  registerShapeGraph: vi.fn(),
  getShapeGraphTurtle: vi.fn(),
}));
vi.mock('../api.js', () => api);
vi.mock('../graphViewer.ts', () => ({
  openPendingViewerTab: vi.fn(),
  showShapesInViewer: vi.fn(),
  viewerConfigured: () => false,
}));
vi.mock('../../components/viewer/CesiumViewer.svelte', async () => import('./fixtures/NullComponent.svelte'));

import ConfirmModal from '../../components/ConfirmModal.svelte';
import ShapesCatalog from '../../components/ShapesCatalog.svelte';
import CesiumView from '../../pages/CesiumView.svelte';

beforeAll(() => {
  addMessages('en', en as never);
  addMessages('nl', nl as never);
  init({ fallbackLocale: 'en', initialLocale: 'en' });
});

beforeEach(() => {
  cleanup();
  vi.clearAllMocks();
  locale.set('nl');
});

const graph = (over = {}) => ({
  graph: 'urn:g:one', node_count: 1, property_count: 0, total: 1,
  registered: false, shape_graph_id: null, shape_graph_name: null, ...over,
});

async function renderCatalog(graphs: unknown[], shapes: unknown[] = []) {
  api.listShapesCatalog.mockImplementation(async (g?: string) => (g ? { shapes } : { graphs }));
  api.listShapeGraphs.mockResolvedValue([{ id: 'sg1', name: 'Mijn shapes' }]);
  const view = render(ShapesCatalog);
  await waitFor(() => expect(view.container.querySelector('.graph-group')).toBeTruthy());
  return view;
}

describe('ConfirmModal', () => {
  it('shows the translated cancel label when none is passed', () => {
    const { getByText, queryByText } = render(ConfirmModal, { props: { title: 'x' } });
    expect(getByText('Annuleren')).toBeTruthy();
    expect(queryByText('Cancel')).toBeNull();
  });

  it('still lets a caller override the cancel label', () => {
    const { getByText } = render(ConfirmModal, { props: { title: 'x', cancelLabel: 'Nee' } });
    expect(getByText('Nee')).toBeTruthy();
  });
});

describe('ShapesCatalog', () => {
  it('speaks Dutch in the toolbar, the counts line and the group row', async () => {
    const { container } = await renderCatalog([graph()]);
    const text = container.textContent || '';
    expect((container.querySelector('.search-input') as HTMLInputElement).placeholder).toMatch(/^Filter grafen/);
    expect(text).toContain('Beide');
    expect(text).toContain('1 graaf');
    expect(text).toContain('1 shape (1 node · 0 property)');
    expect(text).toContain('niet in Bibliotheek');
    expect(text).toContain('Registreren');
    for (const english of ['Both', 'not in Library', 'Register', 'shapes (']) expect(text).not.toContain(english);
    expect(container.querySelector('.kind-seg')?.getAttribute('aria-label')).not.toBe('Filter by shape type');
  });

  it('counts one shape and two shapes grammatically in both languages', async () => {
    const one = await renderCatalog([graph()]);
    expect(one.container.querySelector('.summary-line')?.textContent).toMatch(/1 graaf\s+·\s+1 shape \(/);
    cleanup();
    locale.set('en');
    const en1 = await renderCatalog([graph()]);
    expect(en1.container.querySelector('.summary-line')?.textContent).toMatch(/1 graph\s+·\s+1 shape \(/);
    cleanup();
    const en2 = await renderCatalog([graph({ node_count: 1, property_count: 1, total: 2 }), graph({ graph: 'urn:g:two' })]);
    expect(en2.container.querySelector('.summary-line')?.textContent).toMatch(/2 graphs\s+·\s+3 shapes \(/);
    cleanup();
    locale.set('nl');
    const nl2 = await renderCatalog([graph({ node_count: 2, total: 2 }), graph({ graph: 'urn:g:two' })]);
    expect(nl2.container.querySelector('.summary-line')?.textContent).toMatch(/2 grafen\s+·\s+3 shapes \(/);
  });

  it('translates the node and property filter counts', async () => {
    const { container, getByText } = await renderCatalog([graph({ node_count: 1, property_count: 2, total: 3 })]);
    await fireEvent.click(getByText('Property'));
    expect(container.querySelector('.summary-line')?.textContent).toContain('2 property-shapes');
    await fireEvent.click(getByText('Node'));
    expect(container.querySelector('.summary-line')?.textContent).toContain('1 node-shape');
    expect(container.querySelector('.summary-line')?.textContent).not.toContain('1 node-shapes');
  });

  it('translates the select-all link and the selection bar', async () => {
    const shapes = [{ shape: 'urn:s:1', kind: 'node', label: 'A', target_classes: [] }, { shape: 'urn:s:2', kind: 'node', label: 'B', target_classes: [] }];
    const { container, getByText } = await renderCatalog([graph({ node_count: 2, total: 2 })], shapes);
    await fireEvent.click(container.querySelector('.expander')!);
    await waitFor(() => expect(container.querySelector('.link-btn')).toBeTruthy());
    expect(container.querySelector('.link-btn')?.textContent?.trim()).toBe('Alles selecteren (2)');
    await fireEvent.click(container.querySelector('.link-btn')!);
    const bar = container.querySelector('.action-bar')!.textContent || '';
    expect(bar).toContain('2 geselecteerd');
    expect(bar).toContain('Nieuwe shape-graaf uit selectie');
    expect(bar).toContain('Wissen');
    expect(bar).toContain('Toevoegen');
    expect(bar).not.toMatch(/selected|New shape graph|Clear|Add/);
    expect(getByText('Toevoegen aan bestaande…')).toBeTruthy();
  });
});

describe('CesiumView page', () => {
  it('has a Dutch back link and title', () => {
    const { container } = render(CesiumView, { props: { id: 'd1' } });
    const head = container.querySelector('.page-head')?.textContent || '';
    expect(head).toContain('Terug naar verkenner');
    expect(head).toContain('3D Tiles-viewer');
    expect(head).not.toContain('Back to explorer');
  });
});

describe('CesiumViewer template', () => {
  it('has no user-visible literal left outside the catalogue', () => {
    const src = fs.readFileSync(path.resolve(__dirname, '../../components/viewer/CesiumViewer.svelte'), 'utf8');
    const template = src.slice(src.indexOf('</script>') + 9, src.indexOf('<style'));
    const attrs = [...template.matchAll(/\b(?:title|aria-label|placeholder|alt)="([^"]+)"/g)].map((m) => m[1]);
    const text = [...template.matchAll(/>([^<>{}]*[A-Za-z]{3,}[^<>{}]*)</g)].map((m) => m[1].trim()).filter(Boolean);
    expect([...attrs, ...text]).toEqual([]);
    const script = src.slice(0, src.indexOf('</script>'));
    expect(script).not.toMatch(/\|\|\s*'(Failed|Query)/);
  });
});
