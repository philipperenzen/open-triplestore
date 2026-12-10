// App shell navigation for assistive technology: the active nav item is
// marked, the tab title names the page, a skip link jumps to the content and
// <html lang> follows the UI language.
import { describe, it, expect, vi, beforeAll, beforeEach, afterEach } from 'vitest';
import { render, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { init, addMessages, locale } from 'svelte-i18n';
import en from '../i18n/en.json';
import nl from '../i18n/nl.json';
import { syncLocation } from '../locationStore';
import { isAuthenticated } from '../stores';

vi.mock('../api.js', async (importOriginal) => {
  const real = (await importOriginal()) as Record<string, unknown>;
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(real)) {
    out[k] = typeof v === 'function' ? vi.fn().mockResolvedValue(k.startsWith('list') ? [] : {}) : v;
  }
  return out;
});

import App from '../../App.svelte';

function at(path: string): void {
  window.history.replaceState({}, '', path);
  syncLocation();
}

beforeAll(() => {
  addMessages('en', en as never);
  addMessages('nl', nl as never);
  init({ fallbackLocale: 'en', initialLocale: 'en' });
});

beforeEach(() => {
  vi.stubGlobal('fetch', vi.fn().mockResolvedValue(new Response('{}', { status: 200 })));
  isAuthenticated.set(false);
  locale.set('en');
});

afterEach(() => {
  cleanup();
  at('/');
  vi.unstubAllGlobals();
});

describe('App navigation', () => {
  it('marks the current nav item, titles the tab and offers a skip link', async () => {
    at('/datasets');
    const { container } = render(App);
    const current = await waitFor(() => {
      const el = container.querySelector('a[aria-current="page"]');
      expect(el).not.toBeNull();
      return el as HTMLElement;
    });
    expect(current.getAttribute('href')).toContain('/datasets');
    expect(container.querySelectorAll('a[aria-current="page"]')).toHaveLength(1);

    expect(document.title).toBe(`${en.pages.datasets.title} · ${en.nav.brand}`);

    const skip = container.querySelector('a.skip-link') as HTMLAnchorElement;
    expect(skip.textContent).toBe(en.nav.skipToContent);
    const main = container.querySelector('main#main-content') as HTMLElement;
    expect(main.getAttribute('tabindex')).toBe('-1');
    await fireEvent.click(skip);
    expect(document.activeElement).toBe(main);
  });

  // <html lang> needs no code here: svelte-i18n's locale store sets it on every change.
  it('has <html lang> follow the language', async () => {
    at('/datasets');
    render(App);
    await waitFor(() => expect(document.documentElement.lang).toBe('en'));
    locale.set('nl');
    await waitFor(() => expect(document.documentElement.lang).toBe('nl'));
  });
});
