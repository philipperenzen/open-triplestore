// Errors and status changes must reach screen readers: error blocks are
// alerts, only error toasts interrupt, the chat log is a polite live region
// that is busy while a reply streams, and form hints are linked to their field.
import { describe, it, expect, vi, beforeAll, beforeEach } from 'vitest';
import { render, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { init, addMessages } from 'svelte-i18n';
import { readFileSync, readdirSync, statSync } from 'node:fs';
import { join } from 'node:path';
import en from '../i18n/en.json';
import { isAuthenticated } from '../stores';
import { toasts, toast } from '../toast';

const api = vi.hoisted(() => ({
  login: vi.fn(),
  verify2fa: vi.fn(),
  setTokens: vi.fn(),
  getOauthProviders: vi.fn(),
  passkeyLoginStart: vi.fn(),
  passkeyLoginFinish: vi.fn(),
  getAuthFeatures: vi.fn(),
  register: vi.fn(),
  llmChatStream: vi.fn(),
  llmChat: vi.fn(),
  llmHealth: vi.fn(),
  sendLlmFeedback: vi.fn(),
  llmConversations: vi.fn(),
  llmCreateConversation: vi.fn(),
  llmGetConversation: vi.fn(),
  llmRenameConversation: vi.fn(),
  llmDeleteConversation: vi.fn(),
  llmAppendMessage: vi.fn(),
  llmMemory: vi.fn(),
  llmSetMemory: vi.fn(),
  listAssets: vi.fn(),
  listAssetFolders: vi.fn(),
  sparqlQuery: vi.fn(),
  datasetSparqlQuery: vi.fn(),
  listDatasets: vi.fn(),
  listOrganisations: vi.fn(),
  listServices: vi.fn(),
  listDatasetGraphs: vi.fn(),
  listDatasetVersions: vi.fn(),
  getDataset: vi.fn(),
  getOrganisation: vi.fn(),
  nlToSparql: vi.fn(),
}));
vi.mock('../api.js', async (importOriginal) => ({ ...((await importOriginal()) as object), ...api }));

import Login from '../../pages/Login.svelte';
import Register from '../../pages/Register.svelte';
import Toasts from '../../components/Toasts.svelte';
import LlmChat from '../../pages/LlmChat.svelte';
import SparqlEditor from '../../pages/SparqlEditor.svelte';
import FileBrowser from '../../components/files/FileBrowser.svelte';

beforeAll(() => {
  addMessages('en', en as never);
  init({ fallbackLocale: 'en', initialLocale: 'en' });
});

beforeEach(() => {
  cleanup();
  vi.clearAllMocks();
  toasts.set([]);
  isAuthenticated.set(false);
  sessionStorage.clear();
  api.getOauthProviders.mockResolvedValue([]);
  api.getAuthFeatures.mockResolvedValue({});
  api.llmHealth.mockResolvedValue({});
  api.llmConversations.mockResolvedValue({ conversations: [] });
  api.llmMemory.mockResolvedValue({});
  api.llmCreateConversation.mockResolvedValue({ id: 'c1' });
  api.llmAppendMessage.mockResolvedValue({});
  api.sendLlmFeedback.mockResolvedValue({});
  for (const k of ['listDatasets', 'listOrganisations', 'listServices', 'listDatasetGraphs', 'listDatasetVersions']) {
    (api as Record<string, ReturnType<typeof vi.fn>>)[k].mockResolvedValue([]);
  }
});

// Shown on page load, not in response to anything: announcing them would be noise.
const EXEMPT_FROM_ALERT = ['pages.shex.signIn', 'pages.adminSecurity.samlTransportWarning'];

describe('error blocks are alerts', () => {
  it('Login: a failed sign-in is announced', async () => {
    api.login.mockRejectedValue(new Error('Invalid credentials'));
    const { container, getByLabelText } = render(Login);
    await fireEvent.input(getByLabelText('Username'), { target: { value: 'alice' } });
    await fireEvent.input(getByLabelText('Password'), { target: { value: 'wrong-password' } });
    await fireEvent.submit(container.querySelector('form') as HTMLFormElement);
    const err = await waitFor(() => {
      const el = container.querySelector('.error');
      expect(el).not.toBeNull();
      return el as HTMLElement;
    });
    expect(err.getAttribute('role')).toBe('alert');
  });

  it('every .error block in the source carries role="alert"', () => {
    const root = join(__dirname, '..', '..');
    const files: string[] = [];
    const walk = (d: string) => {
      for (const n of readdirSync(d)) {
        const p = join(d, n);
        if (statSync(p).isDirectory()) {
          if (n !== '__tests__') walk(p);
        } else if (p.endsWith('.svelte')) files.push(p);
      }
    };
    walk(root);
    const missing: string[] = [];
    for (const f of files) {
      readFileSync(f, 'utf8').split('\n').forEach((line, i) => {
        const exempt = EXEMPT_FROM_ALERT.some((k) => line.includes(k));
        if (exempt) {
          // Present on load and not caused by an action: must stay silent.
          if (line.includes('role="alert"')) missing.push(`${f}:${i + 1} (must not be an alert)`);
        } else if (/class="([^"]* )?error( [^"]*)?"/.test(line) && !line.includes('role="alert"')) missing.push(`${f}:${i + 1}`);
      });
    }
    expect(missing).toEqual([]);
  });
});

describe('Toasts', () => {
  it('only an error toast interrupts as an alert', async () => {
    const { container } = render(Toasts);
    toast('Saved', 'success', 0);
    toast('Heads up', 'info', 0);
    toast('Broke', 'error', 0);
    await waitFor(() => expect(container.querySelectorAll('.toast').length).toBe(3));
    const alerts = Array.from(container.querySelectorAll('[role="alert"]'));
    expect(alerts).toHaveLength(1);
    expect(alerts[0].textContent).toContain('Broke');
    expect(container.querySelector('.toast-container')?.getAttribute('aria-live')).toBe('polite');
  });
});

describe('Register', () => {
  it('links the password hint to the password field', async () => {
    const { container, getByLabelText } = render(Register);
    await fireEvent.input(getByLabelText('Username'), { target: { value: 'alice' } });
    await fireEvent.input(getByLabelText('Email'), { target: { value: 'alice@example.org' } });
    await fireEvent.submit(container.querySelector('form') as HTMLFormElement);
    const pw = await waitFor(() => {
      const el = container.querySelector<HTMLInputElement>('#password');
      expect(el).not.toBeNull();
      return el as HTMLInputElement;
    });
    const id = pw.getAttribute('aria-describedby');
    expect(id).toBeTruthy();
    expect(container.querySelector(`#${id}`)?.textContent).toContain(en.pages.register.passwordHint);
  });
});

describe('Spark chat', () => {
  it('is a polite live log, busy while streaming, with labelled and pressable controls', async () => {
    let finish: (v: unknown) => void = () => {};
    api.llmChatStream.mockReturnValue(new Promise((r) => { finish = r; }));
    sessionStorage.setItem('ots_spark_prompt', 'What is in the store?');
    const { container } = render(LlmChat);
    const log = container.querySelector('.messages') as HTMLElement;
    expect(log.getAttribute('aria-live')).toBe('polite');
    await waitFor(() => expect(log.getAttribute('aria-busy')).toBe('true'));
    finish({ answer: 'Three graphs.', model: 'm' });
    await waitFor(() => expect(log.getAttribute('aria-busy')).toBe('false'));

    const composer = container.querySelector('textarea.composer-input') as HTMLTextAreaElement;
    expect(composer.getAttribute('aria-label')).toBe(en.pages.llmChat.composerPlaceholder);

    const up = await waitFor(() => {
      const el = container.querySelector<HTMLButtonElement>(`button[aria-label="${en.pages.llmChat.helpfulYes}"]`);
      expect(el).not.toBeNull();
      return el as HTMLButtonElement;
    });
    expect(up.getAttribute('aria-pressed')).toBe('false');
    await fireEvent.click(up);
    await waitFor(() => expect(up.getAttribute('aria-pressed')).toBe('true'));
    const down = container.querySelector(`button[aria-label="${en.pages.llmChat.helpfulNo}"]`) as HTMLElement;
    expect(down.getAttribute('aria-pressed')).toBe('false');
  });
});

describe('FileBrowser', () => {
  it('names the error-dismiss button', async () => {
    api.listAssets.mockRejectedValue(new Error('Boom'));
    api.listAssetFolders.mockResolvedValue({ folders: [] });
    const { container } = render(FileBrowser, { props: { datasetId: 'd1' } });
    const alert = await waitFor(() => {
      const el = container.querySelector('.fb-error');
      expect(el).not.toBeNull();
      return el as HTMLElement;
    });
    expect(alert.querySelector('button')?.getAttribute('aria-label')).toBe(en.components.toasts.dismiss);
  });
});

describe('SPARQL editor', () => {
  it('announces the result summary politely and a failed query as an alert', async () => {
    api.sparqlQuery.mockResolvedValueOnce({ head: { vars: ['s'] }, results: { bindings: [{ s: { type: 'uri', value: 'urn:a' } }] } });
    const { container, findByText } = render(SparqlEditor);
    const run = (await findByText('Execute')).closest('button') as HTMLButtonElement;
    const region = run.parentElement?.querySelector('[aria-live="polite"]');
    expect(region).not.toBeNull();
    expect(region?.textContent?.trim()).toBe('');
    await fireEvent.click(run);
    await waitFor(() => expect(region?.querySelector('.elapsed')).not.toBeNull());

    api.sparqlQuery.mockRejectedValueOnce(new Error('Parse error at line 1'));
    await fireEvent.click(run);
    const card = await waitFor(() => {
      const el = container.querySelector('.error-card');
      expect(el).not.toBeNull();
      return el as HTMLElement;
    });
    expect(card.getAttribute('role')).toBe('alert');
  });
});

describe('Spark chat history', () => {
  it('is silent and busy while a saved conversation is swapped in', async () => {
    isAuthenticated.set(true);
    api.llmConversations.mockResolvedValue({ conversations: [{ id: 'c9', title: 'Old chat' }] });
    let finish: (v: unknown) => void = () => {};
    api.llmGetConversation.mockReturnValue(new Promise((r) => { finish = r; }));
    const { container, findByText } = render(LlmChat);
    const log = container.querySelector('.messages') as HTMLElement;
    expect(log.getAttribute('aria-live')).toBe('polite');
    await fireEvent.click((await findByText('Old chat')).closest('button') as HTMLElement);
    await waitFor(() => expect(log.getAttribute('aria-busy')).toBe('true'));
    expect(log.getAttribute('aria-live')).toBe('off');
    finish({ messages: [{ role: 'user', content: 'hi' }, { role: 'assistant', content: 'hello' }] });
    await waitFor(() => expect(log.getAttribute('aria-busy')).toBe('false'));
    expect(log.getAttribute('aria-live')).toBe('polite');
  });
});
