/**
 * Organisation page: removing a person from a team takes their access to the
 * team's datasets away, so it does not call the server before the user has
 * confirmed.
 */
import { describe, it, expect, vi, beforeAll, beforeEach } from 'vitest';
import { render, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { init, addMessages } from 'svelte-i18n';
import en from '../i18n/en.json';
import { user, authInitialized, isAuthenticated } from '../stores';

const api = vi.hoisted(() => ({
  getOrganisation: vi.fn(),
  listOrganisations: vi.fn(),
  updateOrganisation: vi.fn(),
  deleteOrganisation: vi.fn(),
  listOrgMembers: vi.fn(),
  addOrgMember: vi.fn(),
  removeOrgMember: vi.fn(),
  updateOrgMemberRole: vi.fn(),
  listGroups: vi.fn(),
  listGroupMembers: vi.fn(),
  createGroup: vi.fn(),
  deleteGroup: vi.fn(),
  addGroupMember: vi.fn(),
  removeGroupMember: vi.fn(),
  listPublicUsers: vi.fn(),
  listDatasets: vi.fn(),
  createDataset: vi.fn(),
  uploadOrgImage: vi.fn(),
  getOrgImageUrl: vi.fn(),
  uploadOrgBanner: vi.fn(),
  setOrgBannerPreset: vi.fn(),
  clearOrgBanner: vi.fn(),
  getOrgBannerUrl: vi.fn(),
  listDatasetGrants: vi.fn(),
  setDatasetGrant: vi.fn(),
  revokeDatasetGrant: vi.fn(),
  getGeoStatsBatch: vi.fn(),
}));
vi.mock('../api.js', async (importOriginal) => ({ ...(await importOriginal<object>()), ...api }));

const confirm = vi.hoisted(() => ({ askConfirm: vi.fn() }));
vi.mock('../confirm', () => confirm);

import OrgDetail from '../../pages/OrgDetail.svelte';

const MEMBER = { user_id: 'u2', username: 'maria', role: 'member' };

beforeAll(() => {
  addMessages('en', en as unknown as Parameters<typeof addMessages>[1]);
  init({ fallbackLocale: 'en', initialLocale: 'en' });
});

beforeEach(() => {
  cleanup();
  vi.clearAllMocks();
  for (const fn of Object.values(api)) fn.mockResolvedValue([]);
  api.getOrganisation.mockResolvedValue({ id: 'org1', name: 'Roads', slug: 'roads' });
  api.getGeoStatsBatch.mockResolvedValue(null);
  api.listGroups.mockResolvedValue([{ id: 'g1', name: 'Design team' }]);
  api.listGroupMembers.mockResolvedValue([MEMBER]);
  api.removeGroupMember.mockResolvedValue(undefined);
  user.set({ id: 'u1', username: 'admin', role: 'super_admin' } as never);
  authInitialized.set(true);
  isAuthenticated.set(true);
});

async function openTeam() {
  const view = render(OrgDetail, { id: 'org1' });
  const row = (await view.findByText('Design team')).closest('tr') as HTMLElement;
  await fireEvent.click(row.querySelector('button.btn-ghost') as HTMLElement);
  await view.findByTitle('Remove from team');
  return view;
}

describe('removing a team member', () => {
  it('asks first and does not call the server until the dialog is answered', async () => {
    let answer!: (ok: boolean) => void;
    confirm.askConfirm.mockReturnValue(new Promise<boolean>((r) => { answer = r; }));
    const view = await openTeam();
    await fireEvent.click(view.getByTitle('Remove from team'));
    expect(confirm.askConfirm).toHaveBeenCalledTimes(1);
    expect(api.removeGroupMember).not.toHaveBeenCalled();
    answer(true);
    await waitFor(() => expect(api.removeGroupMember).toHaveBeenCalledTimes(1));
    expect(api.removeGroupMember).toHaveBeenCalledWith('org1', 'g1', 'u2');
  });

  it('makes no call when the dialog is cancelled', async () => {
    confirm.askConfirm.mockResolvedValue(false);
    const view = await openTeam();
    await fireEvent.click(view.getByTitle('Remove from team'));
    await waitFor(() => expect(confirm.askConfirm).toHaveBeenCalledTimes(1));
    await new Promise((r) => setTimeout(r, 0));
    expect(api.removeGroupMember).not.toHaveBeenCalled();
  });

  it('shows the error when the server refuses', async () => {
    confirm.askConfirm.mockResolvedValue(true);
    api.removeGroupMember.mockRejectedValue(new Error('last team admin'));
    const view = await openTeam();
    await fireEvent.click(view.getByTitle('Remove from team'));
    await view.findByText('last team admin');
  });
});
