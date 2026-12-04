/**
 * A validation run in which no shape selected a node conforms and is not a
 * pass: a requirement profile composed in a pipeline without its base names no
 * target, so the run reports no result and has checked nothing.
 *
 * The dataset page and the Validation page said so; the Studio's own pages
 * did not. The overview, the pipelines list and the results page showed
 * "Passed", the results page counted the run into its pass rate and opened it
 * as "Data conforms", "Run now" toasted "Validation passed", and a report in
 * the chat read "The data conforms to the shapes".
 *
 * These drive the real pages against the two shapes the API answers with: a
 * run summary, which carries `nothing_checked` because it has no report, and
 * a run with its report, which says it through `report.units`. Every case has
 * its counterpart: a run that did check something renders as it always did.
 */
import { describe, it, expect, vi, beforeAll, beforeEach, afterAll } from 'vitest';
import { render, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { init, addMessages, locale } from 'svelte-i18n';
import { tick } from 'svelte';
import { get } from 'svelte/store';
import en from '../i18n/en.json';
import nl from '../i18n/nl.json';
import { toasts } from '../toast';
import { shaclFromReport } from '../chatViz';

const api = vi.hoisted(() => ({
  listPipelines: vi.fn(),
  listLatestPipelineRuns: vi.fn(),
  getPipelineRun: vi.fn(),
  runPipeline: vi.fn(),
  getPipeline: vi.fn(),
  createPipeline: vi.fn(),
  updatePipeline: vi.fn(),
  deletePipeline: vi.fn(),
  listDatasets: vi.fn(),
  listShapeGraphs: vi.fn(),
  browseGraphs: vi.fn(),
  getDatasetEffectiveShapes: vi.fn(),
  listBindingsForTarget: vi.fn(),
  listLatestValidationRuns: vi.fn(),
  getLatestValidationRun: vi.fn(),
  validateDataset: vi.fn(),
  myDatasetUsage: vi.fn(),
  getGeoStats: vi.fn(),
}));
vi.mock('../api.js', () => api);

// Imported after the mock so the pages pick it up.
const ShaclResults = (await import('../../pages/ShaclResults.svelte')).default;
const PipelinesList = (await import('../../pages/PipelinesList.svelte')).default;
const PipelineEditor = (await import('../../pages/PipelineEditor.svelte')).default;
const ShaclStudio = (await import('../../pages/ShaclStudio.svelte')).default;
const ChatShaclReport = (await import('../../components/chat/ChatShaclReport.svelte')).default;

const NOTHING = en.pages.validation.nothingChecked;
const HINT = en.pages.validation.nothingCheckedHint;

const now = new Date().toISOString();
const pipeline = (id: string, name: string, extra: Record<string, unknown> = {}) => ({
  id,
  name,
  visibility: 'private',
  owner_type: 'user',
  owner_id: 'u1',
  shape_graph_ids: ['sg-1'],
  severity_threshold: 'violation',
  targets: [{ kind: 'dataset', id: 'ds-bridges' }],
  dataset_ids: ['ds-bridges'],
  graph_iris: [],
  last_run_at: now,
  last_conforms: true,
  ...extra,
});
const summary = (pipeline_id: string, extra: Record<string, unknown> = {}) => ({
  id: `run-${pipeline_id}`,
  pipeline_id,
  triggered_by: 'manual',
  ran_at: now,
  conforms: true,
  results_count: 0,
  violation_count: 0,
  warning_count: 0,
  info_count: 0,
  duration_ms: 4,
  ...extra,
});

// The inspection profile is composed without its base; the two others check
// the bridges, one of which fails.
const PROFILE_ONLY = pipeline('p-profile', 'Inspection profile only');
const WITH_BASE = pipeline('p-base', 'Bridge shapes');
const FAILING = pipeline('p-fail', 'Sensor shapes', { last_conforms: false });

const UNCHECKED_SUMMARY = summary('p-profile', { nothing_checked: true });
const PASSED_SUMMARY = summary('p-base');
const FAILED_SUMMARY = summary('p-fail', { conforms: false, results_count: 2, violation_count: 2 });

const PROFILE_UNIT = {
  shapes_graph: 'http://example.org/profiles/inspection',
  shapes_graphs: ['http://example.org/profiles/inspection'],
  role: 'profile',
  title: 'Inspection profile',
  focus_nodes: 0,
  results_count: 0,
  conforms: true,
  outcome: 'nothing_checked',
  note: 'the profile names no target and its base is not among the shapes graphs, so nothing was checked',
};
const BASE_UNIT = {
  shapes_graph: 'http://example.org/shapes',
  shapes_graphs: ['http://example.org/shapes'],
  role: 'base',
  focus_nodes: 3,
  results_count: 0,
  conforms: true,
  outcome: 'conforms',
};
/** A run as `POST …/run` and `GET …/runs/{id}` answer it: with its report. */
const UNCHECKED_RUN = {
  ...UNCHECKED_SUMMARY,
  report: { conforms: true, results_count: 0, results: [], units: [PROFILE_UNIT] },
};
const PASSED_RUN = {
  ...PASSED_SUMMARY,
  report: { conforms: true, results_count: 0, results: [], units: [BASE_UNIT] },
};

const text = (el: Element | null | undefined) => (el?.textContent ?? '').replace(/\s+/g, ' ').trim();
/** `[headline, line under it]` of a report's verdict banner. */
const banner = (el: Element | null) => [text(el?.querySelector('strong')), text(el?.querySelector('small'))];
/** `[name, verdict pill]` per row of the results page. */
const resultRows = (container: HTMLElement) =>
  [...container.querySelectorAll('.run-row')].map((row) => [
    text(row.querySelector('.run-name')),
    text(row.querySelector('.run-status .pill')),
  ]);
/** `[label, value]` per KPI cell of the results page. */
const kpis = (container: HTMLElement) =>
  Object.fromEntries(
    [...container.querySelectorAll('.kpi-cell')].map((c) => [text(c.querySelector('.kpi-label')), text(c.querySelector('.kpi-value'))]),
  );

beforeAll(() => {
  addMessages('en', en as unknown as Parameters<typeof addMessages>[1]);
  addMessages('nl', nl as unknown as Parameters<typeof addMessages>[1]);
  init({ fallbackLocale: 'en', initialLocale: 'en' });
  // The Studio overview warms the prefix table on mount; nothing answers here.
  vi.stubGlobal('fetch', vi.fn().mockRejectedValue(new Error('offline')));
  Element.prototype.scrollIntoView ??= () => {};
});

afterAll(() => {
  vi.unstubAllGlobals();
});

beforeEach(() => {
  cleanup();
  vi.clearAllMocks();
  toasts.set([]);
  api.listPipelines.mockResolvedValue([PROFILE_ONLY, WITH_BASE, FAILING]);
  api.listLatestPipelineRuns.mockResolvedValue([UNCHECKED_SUMMARY, PASSED_SUMMARY, FAILED_SUMMARY]);
  api.listDatasets.mockResolvedValue([]);
  api.listShapeGraphs.mockResolvedValue([]);
  api.browseGraphs.mockResolvedValue([]);
  api.getDatasetEffectiveShapes.mockResolvedValue([]);
  api.listBindingsForTarget.mockResolvedValue([]);
  api.listLatestValidationRuns.mockResolvedValue([]);
  api.myDatasetUsage.mockResolvedValue([]);
  api.getGeoStats.mockResolvedValue({});
});

describe('the results page', () => {
  it('words a run that checked nothing as such, between the failed and the passed runs', async () => {
    const { container } = render(ShaclResults);
    await waitFor(() => expect(resultRows(container)).toHaveLength(3));

    expect(resultRows(container)).toEqual([
      ['Sensor shapes', '2 issues'],
      ['Inspection profile only', NOTHING],
      ['Bridge shapes', en.pages.shaclResults.passed],
    ]);
    const pill = container.querySelector('.pill-unchecked');
    expect(pill?.getAttribute('title')).toBe(HINT);
    expect(container.querySelectorAll('.pill-ok')).toHaveLength(1);
  });

  it('counts it as neither passed nor failed', async () => {
    const { container } = render(ShaclResults);
    await waitFor(() => expect(resultRows(container)).toHaveLength(3));

    expect(kpis(container)).toMatchObject({
      [en.pages.shaclResults.filterPassed]: '1',
      [en.pages.shaclResults.filterFailed]: '1',
      [NOTHING]: '1',
      // One pass in three latest runs: an unchecked run is not a pass.
      [en.pages.shaclResults.passRate]: '33%',
    });
  });

  it('reads a dataset run the same way, from its history row', async () => {
    api.listPipelines.mockResolvedValue([]);
    api.listDatasets.mockResolvedValue([
      { id: 'ds-bridges', name: 'Riverside bridges', owner_type: 'user', owner_id: 'u1', shapes_graph_iri: 'http://example.org/profiles/inspection' },
    ]);
    api.listLatestValidationRuns.mockResolvedValue([
      { id: 'r1', dataset_id: 'ds-bridges', run_timestamp: now, conforms: true, results_count: 0, violation_count: 0, warning_count: 0, info_count: 0, nothing_checked: true },
    ]);
    const { container } = render(ShaclResults);
    await waitFor(() => expect(resultRows(container)).toHaveLength(1));

    expect(resultRows(container)).toEqual([['Riverside bridges', NOTHING]]);
    expect(kpis(container)[en.pages.shaclResults.filterPassed]).toBe('0');
  });

  it('filters on it: the passed view leaves it out, its own view shows only it', async () => {
    const { container } = render(ShaclResults);
    await waitFor(() => expect(resultRows(container)).toHaveLength(3));
    const cell = (label: string) =>
      [...container.querySelectorAll('.kpi-cell')].find((c) => text(c.querySelector('.kpi-label')) === label) as HTMLButtonElement;

    await fireEvent.click(cell(en.pages.shaclResults.filterPassed));
    expect(resultRows(container).map((r) => r[0])).toEqual(['Bridge shapes']);

    await fireEvent.click(cell(NOTHING));
    expect(resultRows(container).map((r) => r[0])).toEqual(['Inspection profile only']);
    expect(text(container.querySelector('.panel-head h3'))).toBe(NOTHING);
  });

  it('opens its report as "Nothing was checked" and names the profile', async () => {
    api.getPipelineRun.mockResolvedValue(UNCHECKED_RUN);
    const { container } = render(ShaclResults);
    await waitFor(() => expect(resultRows(container)).toHaveLength(3));

    await fireEvent.click(container.querySelectorAll('.run-row')[1]);
    await waitFor(() => expect(container.querySelector('.report-unchecked')).toBeTruthy());

    expect(api.getPipelineRun).toHaveBeenCalledWith('p-profile', 'run-p-profile');
    expect(banner(container.querySelector('.report-unchecked'))).toEqual([NOTHING, HINT]);
    expect(container.querySelector('.report-ok')).toBeNull();
    expect(text(container.querySelector('.unchecked-profiles'))).toBe(
      `Inspection profile: ${en.components.uncheckedProfilesNote.nothingChecked}`,
    );
  });

  it('says it after "Re-run" too, from the run that comes back', async () => {
    api.listLatestPipelineRuns.mockResolvedValue([PASSED_SUMMARY, { ...summary('p-profile') }, FAILED_SUMMARY]);
    api.runPipeline.mockResolvedValue(UNCHECKED_RUN);
    const { container } = render(ShaclResults);
    await waitFor(() => expect(resultRows(container)).toHaveLength(3));
    const row = () => [...container.querySelectorAll('.run-row')].find((r) => text(r.querySelector('.run-name')) === 'Inspection profile only')!;
    expect(text(row().querySelector('.pill'))).toBe(en.pages.shaclResults.passed);

    await fireEvent.click(row().querySelector('.act-run') as HTMLButtonElement);
    await waitFor(() => expect(text(row().querySelector('.pill'))).toBe(NOTHING));
  });

  it('renders runs that checked something exactly as before', async () => {
    api.listPipelines.mockResolvedValue([WITH_BASE, FAILING]);
    api.listLatestPipelineRuns.mockResolvedValue([PASSED_SUMMARY, FAILED_SUMMARY]);
    api.getPipelineRun.mockResolvedValue(PASSED_RUN);
    const { container } = render(ShaclResults);
    await waitFor(() => expect(resultRows(container)).toHaveLength(2));

    expect(resultRows(container)).toEqual([
      ['Sensor shapes', '2 issues'],
      ['Bridge shapes', en.pages.shaclResults.passed],
    ]);
    expect(container.querySelector('.pill-unchecked')).toBeNull();
    // No extra KPI cell, and the rate is what it was.
    expect(Object.keys(kpis(container))).toEqual([
      en.pages.shaclResults.passRate,
      en.pages.shaclResults.filterPassed,
      en.pages.shaclResults.filterFailed,
      en.pages.shaclResults.totalViolations,
    ]);
    expect(kpis(container)[en.pages.shaclResults.passRate]).toBe('50%');

    await fireEvent.click(container.querySelectorAll('.run-row')[1]);
    await waitFor(() => expect(container.querySelector('.report-ok')).toBeTruthy());
    expect(banner(container.querySelector('.report-ok'))).toEqual([
      en.pages.shaclResults.dataConforms,
      en.pages.shaclResults.noIssuesForShapes,
    ]);
    expect(container.querySelector('.report-unchecked')).toBeNull();
    expect(container.querySelector('.report-notes')).toBeNull();
  });

  it('names a profile that checked nothing in a report whose other units did', async () => {
    api.getPipelineRun.mockResolvedValue({
      ...PASSED_SUMMARY,
      report: { conforms: true, results_count: 0, results: [], units: [BASE_UNIT, PROFILE_UNIT] },
    });
    const { container } = render(ShaclResults);
    await waitFor(() => expect(resultRows(container)).toHaveLength(3));

    await fireEvent.click(container.querySelectorAll('.run-row')[2]);
    await waitFor(() => expect(container.querySelector('.report-ok')).toBeTruthy());
    // The base checked the bridges, so the run is a pass; the profile is named.
    expect(container.querySelector('.report-unchecked')).toBeNull();
    expect(text(container.querySelector('.report-notes'))).toContain('Inspection profile');
  });

  it('says it in Dutch', async () => {
    locale.set('nl');
    await tick();
    try {
      api.getPipelineRun.mockResolvedValue(UNCHECKED_RUN);
      const { container } = render(ShaclResults);
      await waitFor(() => expect(resultRows(container)).toHaveLength(3));

      expect(resultRows(container)[1]).toEqual(['Inspection profile only', nl.pages.validation.nothingChecked]);
      expect(kpis(container)[nl.pages.validation.nothingChecked]).toBe('1');
      const cell = [...container.querySelectorAll('.kpi-cell')].find((c) => c.querySelector('.kpi-unchecked'));
      expect(cell?.getAttribute('title')).toBe(nl.pages.shaclResults.showNothingChecked);

      await fireEvent.click(container.querySelectorAll('.run-row')[1]);
      await waitFor(() => expect(container.querySelector('.report-unchecked')).toBeTruthy());
      expect(banner(container.querySelector('.report-unchecked'))).toEqual([
        nl.pages.validation.nothingChecked,
        nl.pages.validation.nothingCheckedHint,
      ]);
    } finally {
      locale.set('en');
      await tick();
    }
  });
});

describe('the pipelines list', () => {
  /** `[name, verdict pill]` per pipeline card. */
  const cards = (container: HTMLElement) =>
    [...container.querySelectorAll('.pipe-card')].map((c) => [text(c.querySelector('.pipe-name-link')), text(c.querySelector('.pipe-last .pill'))]);

  it('words the last run of a pipeline that checked nothing as such', async () => {
    const { container } = render(PipelinesList);
    await waitFor(() => expect(cards(container)).toHaveLength(3));

    expect(cards(container)).toEqual([
      ['Inspection profile only', NOTHING],
      ['Bridge shapes', en.pages.pipelinesList.passed],
      ['Sensor shapes', 'Failed — 2 issues'],
    ]);
    expect(container.querySelector('.pill-unchecked')?.getAttribute('title')).toBe(HINT);
  });

  it('warns after "Run now" instead of announcing a pass', async () => {
    api.listLatestPipelineRuns.mockResolvedValue([]);
    api.runPipeline.mockResolvedValue(UNCHECKED_RUN);
    const { container } = render(PipelinesList);
    await waitFor(() => expect(cards(container)).toHaveLength(3));

    await fireEvent.click(container.querySelector('.pipe-actions button') as HTMLButtonElement);
    await waitFor(() => expect(get(toasts)).toHaveLength(1));

    expect(get(toasts)[0]).toMatchObject({ type: 'warning', message: HINT });
    expect(cards(container)[0]).toEqual(['Inspection profile only', NOTHING]);
  });

  it('still announces a pass for a run that checked something', async () => {
    api.listLatestPipelineRuns.mockResolvedValue([]);
    api.runPipeline.mockResolvedValue(PASSED_RUN);
    const { container } = render(PipelinesList);
    await waitFor(() => expect(cards(container)).toHaveLength(3));

    await fireEvent.click(container.querySelectorAll('.pipe-actions button')[1]);
    await waitFor(() => expect(get(toasts)).toHaveLength(1));

    expect(get(toasts)[0]).toMatchObject({ type: 'success', message: en.pages.pipelinesList.validationPassed });
    expect(cards(container)[1]).toEqual(['Bridge shapes', en.pages.pipelinesList.passed]);
    expect(container.querySelector('.pill-unchecked')).toBeNull();
  });

  it('says it in Dutch', async () => {
    locale.set('nl');
    await tick();
    try {
      const { container } = render(PipelinesList);
      await waitFor(() => expect(cards(container)).toHaveLength(3));
      expect(cards(container)[0]).toEqual(['Inspection profile only', nl.pages.validation.nothingChecked]);
      expect(cards(container)[1]).toEqual(['Bridge shapes', nl.pages.pipelinesList.passed]);
    } finally {
      locale.set('en');
      await tick();
    }
  });
});

describe('the pipeline editor', () => {
  async function runNow(run: unknown) {
    api.getPipeline.mockResolvedValue(PROFILE_ONLY);
    api.runPipeline.mockResolvedValue(run);
    const { findByText } = render(PipelineEditor, { id: 'p-profile' });
    await fireEvent.click(await findByText(en.pages.pipelineEditor.runNow));
    await waitFor(() => expect(get(toasts)).toHaveLength(1));
    return get(toasts)[0];
  }

  it('warns after "Run now" that nothing was checked', async () => {
    expect(await runNow(UNCHECKED_RUN)).toMatchObject({ type: 'warning', message: HINT });
    expect(api.runPipeline).toHaveBeenCalledWith('p-profile');
  });

  it('still announces a pass for a run that checked something', async () => {
    expect(await runNow(PASSED_RUN)).toMatchObject({
      type: 'success',
      message: en.pages.pipelineEditor.toastValidationPassed,
    });
  });
});

describe('the Studio overview', () => {
  /** `[name, verdict pill]` per recently run pipeline. */
  const recent = (container: HTMLElement) =>
    [...container.querySelectorAll('.recent-row')].map((r) => [text(r.querySelector('.recent-name')), text(r.querySelector('.pill'))]);

  it('does not show "Passed" for a pipeline whose last run checked nothing', async () => {
    const { container } = render(ShaclStudio);
    await waitFor(() => expect(recent(container)).toHaveLength(3));

    expect(api.listLatestPipelineRuns).toHaveBeenCalledWith(['p-profile', 'p-base', 'p-fail']);
    expect(Object.fromEntries(recent(container))).toEqual({
      'Inspection profile only': NOTHING,
      'Bridge shapes': en.pages.shaclStudio.pillPassed,
      'Sensor shapes': en.pages.shaclStudio.pillFailed,
    });
  });

  it('falls back to the pipeline’s own verdict when the run summaries do not load', async () => {
    api.listLatestPipelineRuns.mockRejectedValue(new Error('offline'));
    const { container } = render(ShaclStudio);
    await waitFor(() => expect(recent(container)).toHaveLength(3));

    expect(Object.fromEntries(recent(container))).toMatchObject({
      'Bridge shapes': en.pages.shaclStudio.pillPassed,
      'Sensor shapes': en.pages.shaclStudio.pillFailed,
    });
  });
});

describe('a report in the chat', () => {
  it('reads a run that checked nothing as such, not as conforming data', () => {
    const findings = shaclFromReport(UNCHECKED_RUN.report as never);
    expect(findings?.nothingChecked).toBe(true);

    const { container } = render(ChatShaclReport, { findings });
    const box = container.querySelector('.shacl');
    expect(box?.classList.contains('unchecked')).toBe(true);
    expect(box?.classList.contains('ok')).toBe(false);
    expect(text(container.querySelector('.verdict'))).toBe(`${NOTHING} · ${HINT}`);
    expect(container.textContent).not.toContain(en.components.chat.shacl.conforms);
    expect(text(container.querySelector('.unchecked-profiles'))).toContain('Inspection profile');
  });

  it('leaves a report that checked something as it was', () => {
    const findings = shaclFromReport(PASSED_RUN.report as never);
    expect(findings?.nothingChecked).toBeUndefined();

    const { container } = render(ChatShaclReport, { findings });
    expect(container.querySelector('.shacl.ok')).toBeTruthy();
    expect(container.querySelector('.shacl.unchecked')).toBeNull();
    expect(text(container.querySelector('.verdict'))).toBe(en.components.chat.shacl.conforms);
    expect(container.querySelector('.unchecked-profiles')).toBeNull();
  });

  it('adds nothing to a report without units', () => {
    expect(shaclFromReport({ conforms: true, results_count: 0, results: [] })).toEqual({ conforms: true, issues: [] });
  });

  it('says it in Dutch', async () => {
    locale.set('nl');
    await tick();
    try {
      const { container } = render(ChatShaclReport, { findings: shaclFromReport(UNCHECKED_RUN.report as never) });
      expect(text(container.querySelector('.verdict'))).toBe(
        `${nl.pages.validation.nothingChecked} · ${nl.pages.validation.nothingCheckedHint}`,
      );
    } finally {
      locale.set('en');
      await tick();
    }
  });
});
