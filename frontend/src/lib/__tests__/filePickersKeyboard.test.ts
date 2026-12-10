// File pickers must stay reachable by keyboard: the <input type="file"> inside
// each "upload" label is visually hidden (sr-only) but never display:none or
// `hidden`, which would take it out of the tab order.
import { describe, it, expect, vi, beforeAll, beforeEach } from 'vitest';
import { render, cleanup, waitFor, fireEvent } from '@testing-library/svelte';
import { init, addMessages } from 'svelte-i18n';
import en from '../i18n/en.json';
import { user, isAuthenticated, authInitialized } from '../stores';

// Every api function resolves to an empty object so pages mount quietly.
vi.mock('../api.js', async (importOriginal) => {
  const real = (await importOriginal()) as Record<string, unknown>;
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(real)) {
    out[k] = typeof v === 'function' ? vi.fn().mockResolvedValue(k.startsWith('list') ? [] : {}) : v;
  }
  out.getDataset = vi.fn().mockResolvedValue({ id: 'd1', name: 'Roads', can_write: true, visibility: 'public' });
  return out;
});

import FileBrowser from '../../components/files/FileBrowser.svelte';
import DataImport from '../../pages/DataImport.svelte';
import DatasetDetail from '../../pages/DatasetDetail.svelte';

beforeAll(() => {
  addMessages('en', en as never);
  init({ fallbackLocale: 'en', initialLocale: 'en' });
});
beforeEach(() => {
  cleanup();
  user.set({ id: 'u1', username: 'admin', role: 'admin' } as never);
  isAuthenticated.set(true);
  authInitialized.set(true);
});

function expectFocusable(root: HTMLElement) {
  const inputs = Array.from(root.querySelectorAll<HTMLInputElement>('input[type="file"]'));
  expect(inputs.length).toBeGreaterThan(0);
  for (const input of inputs) {
    expect(input.classList.contains('hidden')).toBe(false);
    expect(input.style.display).not.toBe('none');
    expect(input.classList.contains('sr-only')).toBe(true);
  }
}

describe('file pickers', () => {
  it('FileBrowser: the upload inputs stay focusable', async () => {
    const { container } = render(FileBrowser, { props: { datasetId: 'd1', canWrite: true } });
    await waitFor(() => expect(container.querySelectorAll('input[type="file"]').length).toBe(2));
    expectFocusable(container);
  });

  it('DataImport: the browse inputs stay focusable', async () => {
    const { container } = render(DataImport);
    await waitFor(() => expect(container.querySelector('input[type="file"]')).not.toBeNull());
    expectFocusable(container);
  });

  it('DatasetDetail: the RDF upload input stays focusable', async () => {
    const { container, findByText } = render(DatasetDetail, { props: { id: 'd1' } });
    await fireEvent.click(await findByText('Upload RDF'));
    await waitFor(() => expect(container.querySelector('.file-pick-btn input[type="file"]')).not.toBeNull());
    expectFocusable(container.querySelector('.rdf-upload-form') as HTMLElement);
  });
});
