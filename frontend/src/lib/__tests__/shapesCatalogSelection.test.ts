/**
 * Picking shapes in the shapes catalog without a mouse. Each shape row was a
 * clickable list item with a drawn box: not reachable with Tab and with no
 * checked state for assistive technology, so only "Select all" worked from the
 * keyboard. Each row is now a label around a native checkbox.
 */
import { describe, it, expect, vi, beforeAll, afterEach } from 'vitest';
import { render, cleanup, fireEvent } from '@testing-library/svelte';
import { init, addMessages } from 'svelte-i18n';
import en from '../i18n/en.json';
import ShapesCatalog from '../../components/ShapesCatalog.svelte';

const GRAPH = 'https://data.example/shapes/building';

vi.mock('../api.js', () => ({
  listShapesCatalog: (graph?: string) =>
    Promise.resolve(
      graph
        ? {
            shapes: [
              { shape: 'https://data.example/shapes/building#WallShape', kind: 'node' },
              { shape: 'https://data.example/shapes/building#DoorShape', kind: 'node' },
            ],
          }
        : { graphs: [{ graph: GRAPH, node_count: 2, property_count: 0, total: 2, registered: false }] },
    ),
  listShapeGraphs: () => Promise.resolve([]),
  createShapeGraph: vi.fn(),
  importShapesIntoGraph: vi.fn(),
  registerShapeGraph: vi.fn(),
  getShapeGraphTurtle: vi.fn(),
}));

// The catalog reads its texts from the catalogue, so it needs a locale to render.
beforeAll(() => {
  addMessages('en', en as unknown as Parameters<typeof addMessages>[1]);
  init({ fallbackLocale: 'en', initialLocale: 'en' });
});

afterEach(cleanup);

async function openGraph() {
  const view = render(ShapesCatalog, {});
  await vi.waitFor(() => expect(view.container.querySelector('.expander')).toBeTruthy());
  await fireEvent.click(view.container.querySelector('.expander')!);
  await vi.waitFor(() => expect(view.container.querySelector('.shape-row')).toBeTruthy());
  return view;
}

const selectionCount = (container: HTMLElement) => container.querySelector('.sel-count')?.textContent?.trim() ?? null;

describe('ShapesCatalog shape rows', () => {
  it('exposes every shape as a native checkbox named after the shape', async () => {
    const view = await openGraph();
    const wall = view.getByRole('checkbox', { name: /building:WallShape/ }) as HTMLInputElement;
    const door = view.getByRole('checkbox', { name: /building:DoorShape/ }) as HTMLInputElement;
    for (const box of [wall, door]) {
      // A native, enabled checkbox: in the Tab order and toggled by Space.
      expect(box.tagName).toBe('INPUT');
      expect(box.type).toBe('checkbox');
      expect(box.disabled).toBe(false);
      expect(box.tabIndex).toBe(0);
      expect(box.checked).toBe(false);
    }
  });

  it('toggling a checkbox updates the selection bar', async () => {
    const view = await openGraph();
    const wall = view.getByRole('checkbox', { name: /building:WallShape/ }) as HTMLInputElement;
    expect(selectionCount(view.container)).toBeNull();

    // Space on a focused checkbox reaches the page as a click.
    await fireEvent.click(wall);
    expect(wall.checked).toBe(true);
    expect(selectionCount(view.container)).toBe('1 selected');

    await fireEvent.click(view.getByRole('checkbox', { name: /building:DoorShape/ }));
    expect(selectionCount(view.container)).toBe('2 selected');

    await fireEvent.click(wall);
    expect(wall.checked).toBe(false);
    expect(selectionCount(view.container)).toBe('1 selected');
  });

  it('clicking anywhere on the row toggles it, once', async () => {
    const view = await openGraph();
    const wall = view.getByRole('checkbox', { name: /building:WallShape/ }) as HTMLInputElement;
    const name = wall.closest('.shape-row')!.querySelector('.shape-name') as HTMLElement;
    await fireEvent.click(name);
    expect(wall.checked).toBe(true);
    expect(selectionCount(view.container)).toBe('1 selected');
  });

  it('"Select all" still selects and clears every row, and the checkboxes follow', async () => {
    const view = await openGraph();
    const boxes = () => view.getAllByRole('checkbox') as HTMLInputElement[];
    const selectAll = view.getByRole('button', { name: /Select all/ });
    await fireEvent.click(selectAll);
    expect(boxes().every((b) => b.checked)).toBe(true);
    expect(selectionCount(view.container)).toBe('2 selected');

    // The same button clears them again.
    await fireEvent.click(selectAll);
    expect(boxes().some((b) => b.checked)).toBe(false);
    expect(selectionCount(view.container)).toBeNull();
  });

  it('"Clear" in the selection bar unchecks the rows', async () => {
    const view = await openGraph();
    await fireEvent.click(view.getByRole('checkbox', { name: /building:WallShape/ }));
    await fireEvent.click(view.getByRole('button', { name: 'Clear' }));
    expect((view.getByRole('checkbox', { name: /building:WallShape/ }) as HTMLInputElement).checked).toBe(false);
  });
});
