/**
 * The file manager's grid tiles from the keyboard. A tile took focus (it is a
 * role="button") but Enter and Space did nothing, and its Actions menu opened
 * from the keyboard at the corner of the screen with focus left behind. Keys on
 * a tile now do what a single click does (open a folder, select a file), and
 * the Actions menu opened from the keyboard takes focus and gives it back.
 */
import { describe, it, expect, vi, beforeAll, beforeEach, afterEach } from 'vitest';
import { render, cleanup, fireEvent } from '@testing-library/svelte';
import { init, addMessages } from 'svelte-i18n';
import en from '../i18n/en.json';

const ASSETS = [
  { id: 'a1', filename: 'readme.txt', folder: '', content_type: 'text/plain', size_bytes: 10, public: true },
  { id: 'a2', filename: 'notes.txt', folder: '', content_type: 'text/plain', size_bytes: 20, public: true },
  { id: 'a3', filename: 'inside.txt', folder: 'docs', content_type: 'text/plain', size_bytes: 30, public: true },
];

const api = vi.hoisted(() => ({
  listAssets: vi.fn(),
  listAssetFolders: vi.fn(),
  uploadAsset: vi.fn(),
  deleteAsset: vi.fn(),
  moveAsset: vi.fn(),
  createAssetFolder: vi.fn(),
  renameAssetFolder: vi.fn(),
  deleteAssetFolder: vi.fn(),
  updateAssetVisibility: vi.fn(),
  updateAssetMetadata: vi.fn(),
  fetchAssetContent: vi.fn(),
  assetMetadata: vi.fn(),
}));
vi.mock('../api.js', () => api);

import FileBrowser from '../../components/files/FileBrowser.svelte';

beforeAll(() => {
  addMessages('en', en as unknown as Parameters<typeof addMessages>[1]);
  init({ fallbackLocale: 'en', initialLocale: 'en' });
});

beforeEach(() => {
  vi.clearAllMocks();
  api.listAssets.mockResolvedValue(ASSETS);
  api.listAssetFolders.mockResolvedValue({ folders: [] });
});

afterEach(cleanup);

async function renderGrid(props: Record<string, unknown> = {}) {
  const view = render(FileBrowser, { props: { datasetId: 'ds1', ...props } });
  await vi.waitFor(() => expect(view.container.querySelector('.fb-tile')).toBeTruthy());
  return view;
}

function tileNamed(container: HTMLElement, name: string): HTMLElement {
  const tile = [...container.querySelectorAll<HTMLElement>('.fb-tile')].find(
    (t) => t.querySelector('.fb-tile-name')?.textContent?.trim() === name,
  );
  if (!tile) throw new Error(`no tile named ${name}`);
  return tile;
}

function tileNames(container: HTMLElement) {
  return [...container.querySelectorAll('.fb-tile-name')].map((n) => n.textContent?.trim());
}

describe('FileBrowser grid tiles from the keyboard', () => {
  it('opens a folder on Enter', async () => {
    const { container } = await renderGrid();
    expect(tileNames(container)).toContain('readme.txt');
    await fireEvent.keyDown(tileNamed(container, 'docs'), { key: 'Enter' });
    await vi.waitFor(() => expect(tileNames(container)).toEqual(['inside.txt']));
  });

  it('opens a folder on Space, as a click does', async () => {
    const { container } = await renderGrid();
    await fireEvent.keyDown(tileNamed(container, 'docs'), { key: ' ' });
    await vi.waitFor(() => expect(tileNames(container)).toEqual(['inside.txt']));
  });

  it('selects a file on Enter', async () => {
    const view = await renderGrid();
    const tile = tileNamed(view.container, 'readme.txt');
    await fireEvent.keyDown(tile, { key: 'Enter' });
    expect(tile.classList.contains('selected')).toBe(true);
    expect(view.getByText('1 selected')).toBeTruthy();
  });

  it('selects a file on Space, and keeps the click modifiers (Ctrl adds to the selection)', async () => {
    const view = await renderGrid();
    const readme = tileNamed(view.container, 'readme.txt');
    const notes = tileNamed(view.container, 'notes.txt');
    await fireEvent.keyDown(readme, { key: ' ' });
    expect(readme.classList.contains('selected')).toBe(true);
    await fireEvent.keyDown(notes, { key: ' ', ctrlKey: true });
    expect(notes.classList.contains('selected')).toBe(true);
    expect(readme.classList.contains('selected')).toBe(true);
    expect(view.getByText('2 selected')).toBeTruthy();
  });

  it('acts once while a key is held down', async () => {
    const view = await renderGrid();
    const readme = tileNamed(view.container, 'readme.txt');
    await fireEvent.keyDown(readme, { key: ' ', ctrlKey: true });
    expect(readme.classList.contains('selected')).toBe(true);
    // The auto-repeat of a held key must not toggle the selection off again.
    await fireEvent.keyDown(readme, { key: ' ', ctrlKey: true, repeat: true });
    expect(readme.classList.contains('selected')).toBe(true);
  });

  it('leaves other keys alone', async () => {
    const view = await renderGrid();
    const tile = tileNamed(view.container, 'readme.txt');
    await fireEvent.keyDown(tile, { key: 'a' });
    expect(tile.classList.contains('selected')).toBe(false);
  });

  it('does not treat a key on the tile\'s Actions button as a key on the tile', async () => {
    const view = await renderGrid();
    const tile = tileNamed(view.container, 'readme.txt');
    const menuButton = tile.querySelector('.fb-tile-menu') as HTMLElement;
    const event = new KeyboardEvent('keydown', { key: ' ', bubbles: true, cancelable: true });
    menuButton.dispatchEvent(event);
    expect(event.defaultPrevented).toBe(false);
    expect(tile.classList.contains('selected')).toBe(false);
  });
});

describe('FileBrowser tile Actions menu', () => {
  it('opened from the keyboard: focus on the first item, arrows move, Escape returns focus to the button', async () => {
    const view = await renderGrid();
    const tile = tileNamed(view.container, 'readme.txt');
    const menuButton = tile.querySelector('.fb-tile-menu') as HTMLElement;
    menuButton.focus();
    // A browser turns Enter / Space on a focused button into a click with
    // detail 0 and no pointer position.
    await fireEvent.click(menuButton, { detail: 0 });
    const items = await view.findAllByRole('menuitem');
    expect(items.map((i) => i.textContent?.trim())).toEqual(['Preview', 'Download', 'Copy linked-data IRI', 'Copy Turtle description']);
    await vi.waitFor(() => expect(document.activeElement).toBe(items[0]));

    await fireEvent.keyDown(items[0], { key: 'ArrowDown' });
    expect(document.activeElement).toBe(items[1]);
    await fireEvent.keyDown(items[1], { key: 'ArrowUp' });
    expect(document.activeElement).toBe(items[0]);

    await fireEvent.keyDown(items[0], { key: 'Escape' });
    expect(view.queryByRole('menu')).toBeNull();
    expect(document.activeElement).toBe(menuButton);
  });

  it('opened from the keyboard: running an item does what it does from the mouse', async () => {
    const view = await renderGrid({ canWrite: true });
    const tile = tileNamed(view.container, 'docs');
    const menuButton = tile.querySelector('.fb-tile-menu') as HTMLElement;
    menuButton.focus();
    await fireEvent.click(menuButton, { detail: 0 });
    const items = await view.findAllByRole('menuitem');
    await vi.waitFor(() => expect(document.activeElement).toBe(items[0]));
    expect(items[0].textContent?.trim()).toBe('Open');
    await fireEvent.click(items[0]);
    await vi.waitFor(() => expect(tileNames(view.container)).toEqual(['inside.txt']));
  });

  it('opened from the keyboard: an item that opens a dialog does not pull focus back behind it', async () => {
    const view = await renderGrid({ canWrite: true });
    const tile = tileNamed(view.container, 'docs');
    const menuButton = tile.querySelector('.fb-tile-menu') as HTMLElement;
    menuButton.focus();
    await fireEvent.click(menuButton, { detail: 0 });
    const items = await view.findAllByRole('menuitem');
    await vi.waitFor(() => expect(document.activeElement).toBe(items[0]));
    const move = items.find((i) => i.textContent?.trim() === en.components.fileBrowser.moveTo);
    await fireEvent.click(move as HTMLElement);
    expect(await view.findByRole('dialog')).toBeTruthy();
    await new Promise((r) => setTimeout(r, 0));
    expect(document.activeElement).not.toBe(menuButton);
  });

  it('opened by the mouse: at the pointer, and focus does not move into it', async () => {
    const view = await renderGrid();
    const tile = tileNamed(view.container, 'readme.txt');
    const menuButton = tile.querySelector('.fb-tile-menu') as HTMLElement;
    await fireEvent.click(menuButton, { detail: 1, clientX: 300, clientY: 200 });
    const menu = (await view.findByRole('menu')) as HTMLElement;
    expect(menu.style.left).toBe('300px');
    expect(menu.style.top).toBe('200px');
    await new Promise((r) => setTimeout(r, 0));
    expect(menu.contains(document.activeElement)).toBe(false);
  });

  it('opened by a right-click on the tile: at the pointer, and focus does not move into it', async () => {
    const view = await renderGrid();
    const tile = tileNamed(view.container, 'readme.txt');
    await fireEvent.contextMenu(tile, { clientX: 120, clientY: 90 });
    const menu = (await view.findByRole('menu')) as HTMLElement;
    expect(menu.style.left).toBe('120px');
    expect(menu.style.top).toBe('90px');
    await new Promise((r) => setTimeout(r, 0));
    expect(menu.contains(document.activeElement)).toBe(false);
  });
});
