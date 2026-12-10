// Dialogs built into pages use the shared focus action too: opening one moves
// focus inside, Escape closes it from the keyboard and focus returns to the
// button that opened it.
import { describe, it, expect, vi, beforeAll, afterEach } from 'vitest';
import { render, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { init, addMessages } from 'svelte-i18n';
import en from '../i18n/en.json';
import { isAuthenticated } from '../stores';

vi.mock('../api.js', async (importOriginal) => ({
  ...((await importOriginal()) as object),
  listOrganisations: vi.fn().mockResolvedValue([]),
  createOrganisation: vi.fn(),
  deleteOrganisation: vi.fn(),
}));

import Organisations from '../../pages/Organisations.svelte';

beforeAll(() => {
  addMessages('en', en as never);
  init({ fallbackLocale: 'en', initialLocale: 'en' });
});
afterEach(() => cleanup());

describe('page dialogs', () => {
  it('Organisations: the create dialog takes focus, closes on Escape and gives focus back', async () => {
    isAuthenticated.set(true);
    const { container, findByText } = render(Organisations);
    const opener = (await findByText(en.pages.organisations.newOrg)).closest('button') as HTMLButtonElement;
    opener.focus();
    await fireEvent.click(opener);

    const dialog = await waitFor(() => {
      const el = container.querySelector<HTMLElement>('[role="dialog"]');
      expect(el).not.toBeNull();
      return el as HTMLElement;
    });
    await waitFor(() => expect(dialog.contains(document.activeElement)).toBe(true));

    await fireEvent.keyDown(document.activeElement as Element, { key: 'Escape' });
    await waitFor(() => expect(container.querySelector('[role="dialog"]')).toBeNull());
    expect(document.activeElement).toBe(opener);
  });
});
