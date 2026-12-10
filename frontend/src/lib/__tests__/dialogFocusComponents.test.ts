// The dialog components are wired to the shared focus action: ConfirmModal
// focuses Cancel, keeps Tab inside, closes on Escape and hands focus back to
// the button that opened it; the file manager's own dialogs close on Escape.
import { describe, it, expect, vi, beforeAll, afterEach } from 'vitest';
import { render, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { init, addMessages } from 'svelte-i18n';
import en from '../i18n/en.json';

vi.mock('../api.js', () => ({
  listAssets: vi.fn().mockResolvedValue([]),
  listAssetFolders: vi.fn().mockResolvedValue({ folders: [] }),
  uploadAsset: vi.fn(), deleteAsset: vi.fn(), moveAsset: vi.fn(), createAssetFolder: vi.fn(),
  renameAssetFolder: vi.fn(), deleteAssetFolder: vi.fn(), updateAssetVisibility: vi.fn(), updateAssetMetadata: vi.fn(),
}));

import ConfirmHarness from './fixtures/ConfirmHarness.svelte';
import FileBrowser from '../../components/files/FileBrowser.svelte';

beforeAll(() => {
  addMessages('en', en as never);
  init({ fallbackLocale: 'en', initialLocale: 'en' });
});
afterEach(() => cleanup());

describe('ConfirmModal focus', () => {
  it('focuses Cancel, keeps Tab inside, cancels on Escape and returns focus to the opener', async () => {
    const opener = document.createElement('button');
    opener.textContent = 'Delete…';
    document.body.appendChild(opener);
    opener.focus();

    const onCancel = vi.fn();
    const view = render(ConfirmHarness, { props: { onCancel } });

    const cancel = view.container.querySelector('.modal-cancel') as HTMLElement;
    const confirm = view.container.querySelector('.confirm-btn-danger') as HTMLElement;
    await waitFor(() => expect(document.activeElement).toBe(cancel));

    // Cancel is the last control in the dialog: Tab wraps to the first (Delete).
    await fireEvent.keyDown(cancel, { key: 'Tab' });
    expect(document.activeElement).toBe(confirm);
    // …and Shift+Tab from the first wraps back to the last.
    await fireEvent.keyDown(confirm, { key: 'Tab', shiftKey: true });
    expect(document.activeElement).toBe(cancel);

    await fireEvent.keyDown(cancel, { key: 'Escape' });
    expect(onCancel).toHaveBeenCalledTimes(1);

    view.unmount();
    expect(document.activeElement).toBe(opener);
    opener.remove();
  });

  it('does not cancel on Escape while loading', async () => {
    const onCancel = vi.fn();
    render(ConfirmHarness, { props: { onCancel, loading: true } });
    await fireEvent.keyDown(document.body, { key: 'Escape' });
    expect(onCancel).not.toHaveBeenCalled();
  });
});

describe('FileBrowser dialogs', () => {
  it('the new-folder dialog takes focus and closes on Escape', async () => {
    const { container, findByText } = render(FileBrowser, { props: { datasetId: 'd1', canWrite: true } });
    await fireEvent.click(await findByText('New folder'));
    const dialog = await waitFor(() => {
      const el = container.querySelector<HTMLElement>('.fb-modal[role="dialog"]');
      expect(el).not.toBeNull();
      return el as HTMLElement;
    });
    await waitFor(() => expect(dialog.contains(document.activeElement)).toBe(true));
    await fireEvent.keyDown(document.activeElement as Element, { key: 'Escape' });
    await waitFor(() => expect(container.querySelector('.fb-modal[role="dialog"]')).toBeNull());
  });
});
