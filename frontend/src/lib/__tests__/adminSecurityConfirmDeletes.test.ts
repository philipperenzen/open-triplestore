/**
 * Security page: deleting a sign-in app (OIDC client) or a SAML SP key cannot
 * be undone, so neither calls the server before the user has confirmed.
 */
import { describe, it, expect, vi, beforeAll, beforeEach } from 'vitest';
import { render, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { get } from 'svelte/store';
import { init, addMessages } from 'svelte-i18n';
import en from '../i18n/en.json';
import { user, authInitialized } from '../stores';
import { toasts } from '../toast';

const api = vi.hoisted(() => ({
  adminListOauthProviders: vi.fn(),
  adminGetGuestRegistration: vi.fn(),
  adminListOauthClients: vi.fn(),
  adminUpsertOauthClient: vi.fn(),
  adminDeleteOauthClient: vi.fn(),
  adminSamlOverview: vi.fn(),
  adminCreateSamlKey: vi.fn(),
  adminActivateSamlKey: vi.fn(),
  adminDeleteSamlKey: vi.fn(),
}));
vi.mock('../api.js', () => api);

const confirm = vi.hoisted(() => ({ askConfirm: vi.fn() }));
vi.mock('../confirm', () => confirm);

import AdminSecurity from '../../pages/AdminSecurity.svelte';

const CLIENT = { client_id: 'web-app', name: 'Web app', redirect_uris: ['https://app.example.org/cb'], public: true, has_secret: false };
const SAML = {
  id: 'p-saml',
  name: 'Example SAML',
  slug: 'example-saml',
  provider_type: 'saml',
  discovery_url: null,
  entity_id: 'https://idp.example.org/saml',
  sso_url: 'https://idp.example.org/sso',
  client_id: null,
  tenant_id: null,
  scopes: '',
  role_claim_map: '',
  is_active: true,
  auto_provision: true,
};

beforeAll(() => {
  addMessages('en', en as unknown as Parameters<typeof addMessages>[1]);
  init({ fallbackLocale: 'en', initialLocale: 'en' });
});

beforeEach(() => {
  cleanup();
  vi.clearAllMocks();
  toasts.set([]);
  for (const fn of Object.values(api)) fn.mockResolvedValue([]);
  api.adminListOauthProviders.mockResolvedValue([SAML]);
  api.adminListOauthClients.mockResolvedValue([CLIENT]);
  api.adminDeleteOauthClient.mockResolvedValue(undefined);
  api.adminDeleteSamlKey.mockResolvedValue(undefined);
  api.adminSamlOverview.mockResolvedValue({
    entity_id: 'https://store.example.org/metadata',
    metadata_url: 'https://store.example.org/metadata',
    acs_url: 'https://store.example.org/acs',
    slo_url: 'https://store.example.org/slo',
    transport_ok: true,
    sp_keys: [
      { kid: 'sp-new', is_current: true, certificate: {} },
      { kid: 'sp-old', is_current: false, certificate: {} },
    ],
  });
  user.set({ id: 'u1', username: 'admin', role: 'super_admin' } as never);
  authInitialized.set(true);
});

/** An open dialog: resolves when the test answers it. */
function pendingDialog() {
  let answer!: (ok: boolean) => void;
  confirm.askConfirm.mockReturnValue(new Promise<boolean>((r) => { answer = r; }));
  return (ok: boolean) => answer(ok);
}

async function openClients() {
  const view = render(AdminSecurity);
  await fireEvent.click(await view.findByText('Sign-in apps'));
  await view.findByText('Web app');
  return view;
}

async function openSamlKeys() {
  const view = render(AdminSecurity);
  await view.findByText('Example SAML');
  const row = view.getByText('Example SAML').closest('tr') as HTMLElement;
  await fireEvent.click(row.querySelector('button[title="Edit"]') as HTMLElement);
  await view.findByText('sp-old');
  return view;
}

function oldKeyDelete(view: { getByText: (t: string) => HTMLElement }) {
  const li = view.getByText('sp-old').closest('li') as HTMLElement;
  return Array.from(li.querySelectorAll('button')).find((b) => b.textContent?.trim() === 'Delete') as HTMLElement;
}

function clientDelete(view: { getByText: (t: string) => HTMLElement }) {
  return view.getByText('Delete').closest('button') as HTMLElement;
}

describe('deleting a sign-in app', () => {
  it('asks first and does not call the server until the dialog is answered', async () => {
    const answer = pendingDialog();
    const view = await openClients();
    await fireEvent.click(clientDelete(view));
    expect(confirm.askConfirm).toHaveBeenCalledTimes(1);
    expect(api.adminDeleteOauthClient).not.toHaveBeenCalled();
    answer(true);
    await waitFor(() => expect(api.adminDeleteOauthClient).toHaveBeenCalledTimes(1));
    expect(api.adminDeleteOauthClient).toHaveBeenCalledWith('web-app');
  });

  it('makes no call when the dialog is cancelled', async () => {
    confirm.askConfirm.mockResolvedValue(false);
    const view = await openClients();
    await fireEvent.click(clientDelete(view));
    await waitFor(() => expect(confirm.askConfirm).toHaveBeenCalledTimes(1));
    await new Promise((r) => setTimeout(r, 0));
    expect(api.adminDeleteOauthClient).not.toHaveBeenCalled();
  });

  it('shows the error when the server refuses', async () => {
    confirm.askConfirm.mockResolvedValue(true);
    api.adminDeleteOauthClient.mockRejectedValue(new Error('client is read-only'));
    const view = await openClients();
    await fireEvent.click(clientDelete(view));
    await waitFor(() => expect(get(toasts).map((x) => x.message)).toContain('client is read-only'));
  });
});

describe('deleting a SAML SP key', () => {
  it('asks first and does not call the server until the dialog is answered', async () => {
    const answer = pendingDialog();
    const view = await openSamlKeys();
    await fireEvent.click(oldKeyDelete(view));
    expect(confirm.askConfirm).toHaveBeenCalledTimes(1);
    expect(api.adminDeleteSamlKey).not.toHaveBeenCalled();
    answer(true);
    await waitFor(() => expect(api.adminDeleteSamlKey).toHaveBeenCalledTimes(1));
    expect(api.adminDeleteSamlKey).toHaveBeenCalledWith('p-saml', 'sp-old');
  });

  it('makes no call when the dialog is cancelled', async () => {
    confirm.askConfirm.mockResolvedValue(false);
    const view = await openSamlKeys();
    await fireEvent.click(oldKeyDelete(view));
    await waitFor(() => expect(confirm.askConfirm).toHaveBeenCalledTimes(1));
    await new Promise((r) => setTimeout(r, 0));
    expect(api.adminDeleteSamlKey).not.toHaveBeenCalled();
  });

  it('shows the error when the server refuses', async () => {
    confirm.askConfirm.mockResolvedValue(true);
    api.adminDeleteSamlKey.mockRejectedValue(new Error('the current key signs'));
    const view = await openSamlKeys();
    await fireEvent.click(oldKeyDelete(view));
    await view.findByText('the current key signs');
  });
});
