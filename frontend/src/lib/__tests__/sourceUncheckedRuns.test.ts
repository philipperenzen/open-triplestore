/**
 * A mapping's dry run, or a datasource run, whose shapes select no node
 * reports no violation: the mapping produces sensors, the shapes target
 * bridges, so nothing was looked at. That conforms and is not a pass.
 *
 * The datasource page showed such a dry run as "conforms" and such a run as
 * "SHACL clean", and announced the snapshot and the promotion as having
 * "passed the gate". It now says "Nothing was checked", in amber, as the
 * dataset, Validation and pipeline pages do.
 *
 * These drive the real page against what the API answers with: a dry run
 * carries `nothing_checked` and a report with `units`; a run carries
 * `nothing_checked` in its `shacl` summary, next to `conforms`. Every case
 * has its counterpart: a dry run or run that did check something renders as
 * it always did.
 */
import { describe, it, expect, vi, beforeAll, beforeEach } from 'vitest';
import { render, cleanup, fireEvent, waitFor } from '@testing-library/svelte';
import { init, addMessages, locale } from 'svelte-i18n';
import { tick } from 'svelte';
import { get } from 'svelte/store';
import en from '../i18n/en.json';
import nl from '../i18n/nl.json';
import { toasts } from '../toast';

const api = vi.hoisted(() => ({
  getSource: vi.fn(),
  introspectSource: vi.fn(),
  previewSourceTable: vi.fn(),
  listSourceMappings: vi.fn(),
  listSourceRuns: vi.fn(),
  startSourceRun: vi.fn(),
  rollbackRun: vi.fn(),
  deleteRun: vi.fn(),
  getMappingRml: vi.fn(),
  profileSource: vi.fn(),
  getSourceProfile: vi.fn(),
  driftSource: vi.fn(),
  listSourceTickets: vi.fn(),
  closeTicket: vi.fn(),
  dryRunSource: vi.fn(),
  createMapping: vi.fn(),
  updateMapping: vi.fn(),
  convertLegacyMapping: vi.fn(),
  decideMapping: vi.fn(),
  listMappingDecisions: vi.fn(),
  promoteRun: vi.fn(),
  listSourceReviews: vi.fn(),
  setReviewStatus: vi.fn(),
  autofixReviewItem: vi.fn(),
  suggestReviewFix: vi.fn(),
}));
vi.mock('../api.js', () => api);

// Imported after the mock so the page picks it up.
const SourceDetail = (await import('../../pages/SourceDetail.svelte')).default;

const NOTHING = en.pages.validation.nothingChecked;
const HINT = en.pages.validation.nothingCheckedHint;
const page = en.pages.sourceDetail;

const now = new Date().toISOString();

const SOURCE = {
  id: 'sensor-register',
  name: 'Sensor register',
  dialect: 'sqlite',
  database: 'sensors.db',
  read_only: true,
  allowlisted: true,
  allow_model_assist: false,
  statement_timeout_ms: 5000,
  production: { graph: 'urn:run:r-clean', run: 'r-clean' },
  previous: null,
};
const MAPPING = { id: 'sensors-map', title: 'Sensors', version: 1, state: 'approved' };

// ── Dry runs ──

const SENSOR_SHAPES = 'http://example.org/shapes/sensors';
const BRIDGE_SHAPES = 'http://example.org/shapes/bridges';
/** The bridge shapes select none of the sensors the mapping produces. */
const UNCHECKED_UNIT = {
  shapes_graph: BRIDGE_SHAPES,
  shapes_graphs: [BRIDGE_SHAPES],
  role: 'base',
  focus_nodes: 0,
  results_count: 0,
  conforms: true,
  outcome: 'nothing_checked',
  note: 'no target matched: nothing was checked',
};
const CHECKED_UNIT = {
  shapes_graph: SENSOR_SHAPES,
  shapes_graphs: [SENSOR_SHAPES],
  role: 'base',
  focus_nodes: 3,
  results_count: 0,
  conforms: true,
  outcome: 'conforms',
};
const VIOLATION = {
  severity: 'violation',
  focus_node: 'http://example.org/sensors/s2',
  path: '<http://example.org/unit>',
  value: null,
  source_shape: 'http://example.org/shapes/sensors#SensorShape',
  source_constraint: 'sh:minCount 1',
  source_constraint_component: 'http://www.w3.org/ns/shacl#MinCountConstraintComponent',
  message: 'A sensor states its unit',
  shapes_graph: SENSOR_SHAPES,
};
const dryRun = (report: Record<string, unknown> | undefined, extra: Record<string, unknown> = {}) => ({
  id: 'd1',
  graph: 'urn:dryrun:d1',
  expires_at: now,
  source: 'urn:source:sensor-register',
  sample_size: 20,
  rows: 3,
  triples: 9,
  maps: [{ triples_map: 'http://example.org/maps#Sensors', table: 'sensors', sampled_rows: 3, pulled_in_rows: 0, triples: 9 }],
  shapes_graphs: report ? [SENSOR_SHAPES] : [],
  ...(report ? { report } : {}),
  classification: { systematic_share: 0.9, systematic_min_subjects: 2, mapping_defects: [], data_issues: [] },
  entities: [],
  warnings: [],
  ...extra,
});
const UNCHECKED_REPORT = { conforms: true, results_count: 0, results: [], units: [UNCHECKED_UNIT] };
const UNCHECKED_DRY = dryRun(UNCHECKED_REPORT, { nothing_checked: true, shapes_graphs: [BRIDGE_SHAPES] });
const CONFORMING_DRY = dryRun({ conforms: true, results_count: 0, results: [], units: [CHECKED_UNIT] });
const VIOLATING_DRY = dryRun({
  conforms: false,
  results_count: 2,
  results: [VIOLATION, { ...VIOLATION, focus_node: 'http://example.org/sensors/s3' }],
  units: [{ ...CHECKED_UNIT, results_count: 2, conforms: false, outcome: 'does_not_conform' }],
});

// ── Runs ──

const run = (id: string, extra: Record<string, unknown> = {}) => ({
  id,
  activity: `urn:run:${id}:activity`,
  source: 'urn:source:sensor-register',
  graph: `urn:run:${id}`,
  status: 'succeeded',
  mode: 'full',
  mapping: { id: 'sensors-map', version: 1, iri: 'urn:mapping:sensors-map:version:1' },
  rows_extracted: 3,
  triples_produced: 9,
  graph_triples: 9,
  duration_ms: 12,
  started_at: now,
  ended_at: now,
  ldes_members: 0,
  ...extra,
});
const CLEAN = { conforms: true, violations: 0 };
/** The gates passed and selected no node: the summary says so. */
const UNCHECKED = { ...CLEAN, nothing_checked: true };
const UNCHECKED_RUN = run('r-unchecked', { shacl: UNCHECKED });
const CLEAN_RUN = run('r-clean', { shacl: CLEAN });
const REJECTED_RUN = run('r-rejected', { status: 'rejected', shacl: { conforms: false, violations: 2 } });
const UNGATED_RUN = run('r-ungated');

const text = (el: Element | null | undefined) => (el?.textContent ?? '').replace(/\s+/g, ' ').trim();
const tabs = (container: HTMLElement) => [...container.querySelectorAll('[role="tab"]')] as HTMLButtonElement[];

/** Render the page and wait until the datasource has loaded. */
async function open() {
  const view = render(SourceDetail, { id: SOURCE.id });
  await waitFor(() => expect(tabs(view.container)).toHaveLength(4));
  return view;
}

/** Open the dry-run tab and run one dry run, which answers `result`. */
async function dryRunOnce(container: HTMLElement, result: unknown) {
  api.dryRunSource.mockResolvedValueOnce(result);
  if (!tabs(container)[2].classList.contains('active')) await fireEvent.click(tabs(container)[2]);
  const before = container.querySelectorAll('.round-list li').length;
  await fireEvent.click(container.querySelector('.card .bar button.btn') as HTMLButtonElement);
  await waitFor(() => expect(container.querySelectorAll('.round-list li')).toHaveLength(before + 1));
}

/** The summary bar of the dry run on screen: rows and triples, then its verdict. */
const summaryBar = (container: HTMLElement) => container.querySelector('.card .bar strong')?.parentElement ?? null;
/** The verdict chip in that bar. */
const verdict = (container: HTMLElement) => summaryBar(container)?.querySelector('.chip') ?? null;

/** Open the runs tab; `{ run id: card }`. */
async function runCards(container: HTMLElement) {
  await fireEvent.click(tabs(container)[3]);
  await waitFor(() => expect(container.querySelector('.run-list')).toBeTruthy());
  const cards = [...container.querySelectorAll('.run-card')];
  return Object.fromEntries(cards.map((card) => [text(card.querySelector('.graph')).replace(/^.*:/, ''), card]));
}
/** How a run card words its validation: the last item of its meta row before nothing else follows it. */
const metaItems = (card: Element) => [...(card.querySelector('.run-meta')?.children ?? [])].map(text);

beforeAll(() => {
  addMessages('en', en as unknown as Parameters<typeof addMessages>[1]);
  addMessages('nl', nl as unknown as Parameters<typeof addMessages>[1]);
  init({ fallbackLocale: 'en', initialLocale: 'en' });
  Element.prototype.scrollIntoView ??= () => {};
});

beforeEach(() => {
  cleanup();
  vi.clearAllMocks();
  toasts.set([]);
  api.getSource.mockResolvedValue(SOURCE);
  api.listSourceMappings.mockResolvedValue([MAPPING]);
  api.listSourceRuns.mockResolvedValue([UNCHECKED_RUN, CLEAN_RUN, REJECTED_RUN, UNGATED_RUN]);
  api.listSourceTickets.mockResolvedValue([]);
  api.listSourceReviews.mockResolvedValue([]);
  api.listMappingDecisions.mockResolvedValue([]);
  api.introspectSource.mockResolvedValue({ tables: [] });
  api.getSourceProfile.mockRejectedValue(Object.assign(new Error('not profiled'), { status: 404 }));
});

describe('the dry-run tab', () => {
  it('words a sample of which no shape selected a node as "Nothing was checked", in amber', async () => {
    const { container } = await open();
    await dryRunOnce(container, UNCHECKED_DRY);

    const chip = verdict(container);
    expect(text(chip)).toBe(NOTHING);
    expect(chip?.classList.contains('chip-unchecked')).toBe(true);
    expect(chip?.classList.contains('chip-ok')).toBe(false);
    expect(chip?.classList.contains('chip-warn')).toBe(false);
    expect(chip?.getAttribute('title')).toBe(HINT);
    // The reason is on the page, not only in a tooltip.
    expect(text(container.querySelector('.unchecked-note'))).toBe(HINT);
    expect(text(summaryBar(container))).not.toContain(page.drConforms);
  });

  it('says it from the units of the report alone', async () => {
    const { container } = await open();
    await dryRunOnce(container, dryRun(UNCHECKED_REPORT, { shapes_graphs: [BRIDGE_SHAPES] }));

    expect(text(verdict(container))).toBe(NOTHING);
    expect(container.querySelector('.unchecked-note')).toBeTruthy();
  });

  it('renders a sample that conforms exactly as before', async () => {
    const { container } = await open();
    await dryRunOnce(container, CONFORMING_DRY);

    const chip = verdict(container);
    expect(text(chip)).toBe(page.drConforms);
    expect(chip?.classList.contains('chip-ok')).toBe(true);
    expect(chip?.classList.contains('chip-warn')).toBe(false);
    expect(chip?.hasAttribute('title')).toBe(false);
    expect(chip?.querySelector('svg')).toBeNull();
    expect(container.querySelector('.chip-unchecked')).toBeNull();
    expect(container.querySelector('.unchecked-note')).toBeNull();
  });

  it('renders a sample with violations exactly as before', async () => {
    const { container } = await open();
    await dryRunOnce(container, VIOLATING_DRY);

    const chip = verdict(container);
    expect(text(chip)).toBe('2 violations');
    expect(chip?.classList.contains('chip-warn')).toBe(true);
    expect(chip?.classList.contains('chip-ok')).toBe(false);
    expect(container.querySelector('.chip-unchecked')).toBeNull();
    expect(container.querySelector('.unchecked-note')).toBeNull();
  });

  it('reads a sample of which one unit checked a node as before', async () => {
    // A profile that selected nothing beside shapes that did check the sample:
    // the answer carries no flag, and the server's warning names the profile.
    const profile = { ...UNCHECKED_UNIT, role: 'profile', title: 'Bridge inspections' };
    const { container } = await open();
    await dryRunOnce(
      container,
      dryRun(
        { conforms: true, results_count: 0, results: [], units: [CHECKED_UNIT, profile] },
        { warnings: [`shapes graph <${BRIDGE_SHAPES}> is a profile whose shapes select no node of the sample; nothing was checked against it`] },
      ),
    );

    expect(text(verdict(container))).toBe(page.drConforms);
    expect(container.querySelector('.chip-unchecked')).toBeNull();
    expect(container.querySelector('.unchecked-note')).toBeNull();
    expect(text(container.querySelector('.warnings'))).toContain('nothing was checked against it');
  });

  it('reads a report without units as it always did', async () => {
    const { container } = await open();
    await dryRunOnce(container, dryRun({ conforms: true, results_count: 0, results: [] }));

    expect(text(verdict(container))).toBe(page.drConforms);
    expect(container.querySelector('.chip-unchecked')).toBeNull();
  });

  it('shows no verdict for a dry run that validated against nothing', async () => {
    const { container } = await open();
    await dryRunOnce(container, dryRun(undefined, { warnings: ['no shapes graph applies'] }));

    expect(verdict(container)).toBeNull();
    expect(container.querySelector('.chip-unchecked')).toBeNull();
    expect(container.querySelector('.unchecked-note')).toBeNull();
  });

  it('marks the round that checked nothing, and only that one', async () => {
    const { container } = await open();
    await dryRunOnce(container, UNCHECKED_DRY);
    await dryRunOnce(container, CONFORMING_DRY);

    // Newest first: the conforming round, then the one that checked nothing.
    const rounds = [...container.querySelectorAll('.round-list li')];
    expect(rounds).toHaveLength(2);
    expect(rounds[0].querySelector('.chip-unchecked')).toBeNull();
    expect(text(rounds[1].querySelector('.chip-unchecked'))).toBe(NOTHING);
    expect(rounds[1].querySelector('.chip-unchecked')?.getAttribute('title')).toBe(HINT);

    // Reopening the round brings its verdict back.
    expect(text(verdict(container))).toBe(page.drConforms);
    await fireEvent.click(rounds[1].querySelector('button') as HTMLButtonElement);
    await waitFor(() => expect(text(verdict(container))).toBe(NOTHING));
  });

  it('says it in Dutch', async () => {
    locale.set('nl');
    await tick();
    try {
      const { container } = await open();
      await dryRunOnce(container, UNCHECKED_DRY);

      expect(text(verdict(container))).toBe(nl.pages.validation.nothingChecked);
      expect(verdict(container)?.getAttribute('title')).toBe(nl.pages.validation.nothingCheckedHint);
      expect(text(container.querySelector('.unchecked-note'))).toBe(nl.pages.validation.nothingCheckedHint);
    } finally {
      locale.set('en');
      await tick();
    }
  });
});

describe('the runs tab', () => {
  it('words a run whose gates selected no node as "Nothing was checked", not as "SHACL clean"', async () => {
    const { container } = await open();
    const cards = await runCards(container);

    const chip = cards['r-unchecked'].querySelector('.run-meta .chip-unchecked');
    expect(text(chip)).toBe(NOTHING);
    expect(chip?.getAttribute('title')).toBe(HINT);
    expect(metaItems(cards['r-unchecked'])).not.toContain(page.shaclClean);
    expect(metaItems(cards['r-unchecked']).at(-1)).toBe(NOTHING);
    // The run did reach production: its status is what it was.
    expect(text(cards['r-unchecked'].querySelector('.status'))).toBe(page.status_succeeded);
  });

  it('renders runs that checked something, and runs without a gate, exactly as before', async () => {
    const { container } = await open();
    const cards = await runCards(container);

    expect(Object.keys(cards)).toEqual(['r-unchecked', 'r-clean', 'r-rejected', 'r-ungated']);
    const last = (id: string) => cards[id].querySelector('.run-meta')?.lastElementChild ?? null;

    expect(text(last('r-clean'))).toBe(page.shaclClean);
    expect(last('r-clean')?.classList.contains('bad')).toBe(false);
    expect(last('r-clean')?.classList.contains('chip')).toBe(false);

    expect(text(last('r-rejected'))).toBe('2 violations');
    expect(last('r-rejected')?.classList.contains('bad')).toBe(true);

    // No gate applied: no verdict at all, the duration closes the row.
    expect(text(last('r-ungated'))).toBe('12 ms');

    expect(container.querySelectorAll('.chip-unchecked')).toHaveLength(1);
  });

  it('warns after "Run now" instead of announcing a pass', async () => {
    api.startSourceRun.mockResolvedValue(UNCHECKED_RUN);
    const { container } = await open();
    await runCards(container);

    await fireEvent.click(container.querySelector('.run-bar button.btn') as HTMLButtonElement);
    await waitFor(() => expect(get(toasts)).toHaveLength(1));

    expect(api.startSourceRun).toHaveBeenCalledWith(SOURCE.id, { mapping: MAPPING.id, mode: 'full' });
    expect(get(toasts)[0]).toMatchObject({ type: 'warning', message: page.promotedUnchecked });
  });

  it('still announces a run that checked something', async () => {
    api.startSourceRun.mockResolvedValue(CLEAN_RUN);
    const { container } = await open();
    await runCards(container);

    await fireEvent.click(container.querySelector('.run-bar button.btn') as HTMLButtonElement);
    await waitFor(() => expect(get(toasts)).toHaveLength(1));

    expect(get(toasts)[0]).toMatchObject({ type: 'success', message: page.runSucceeded });
  });

  it('warns after a snapshot that no gate checked, and announces one that was', async () => {
    api.getSource.mockResolvedValue({ ...SOURCE, dialect: 'sparql' });
    api.startSourceRun.mockResolvedValueOnce(run('r-snap', { mode: 'snapshot', mapping: undefined, shacl: UNCHECKED }));
    api.startSourceRun.mockResolvedValueOnce(run('r-snap-2', { mode: 'snapshot', mapping: undefined, shacl: CLEAN }));
    const { container } = await open();
    await runCards(container);

    const snapshot = () => container.querySelector('.run-bar button.btn-ghost') as HTMLButtonElement;
    await fireEvent.click(snapshot());
    await waitFor(() => expect(get(toasts)).toHaveLength(1));
    expect(get(toasts)[0]).toMatchObject({ type: 'warning', message: page.promotedUnchecked });

    await waitFor(() => expect(snapshot().disabled).toBe(false));
    await fireEvent.click(snapshot());
    await waitFor(() => expect(get(toasts)).toHaveLength(2));
    expect(get(toasts)[1]).toMatchObject({ type: 'success', message: page.snapshotSucceeded });
  });

  it('warns after promoting a candidate that the gate let through unchecked', async () => {
    api.promoteRun.mockResolvedValue({
      promotion: 'urn:promotion:p1',
      run: run('r-rejected', { shacl: UNCHECKED }),
      source: SOURCE,
    });
    const { container } = await open();
    const cards = await runCards(container);

    await fireEvent.click(cards['r-rejected'].querySelector('.run-actions button.btn:not(.btn-ghost)') as HTMLButtonElement);
    await waitFor(() => expect(get(toasts)).toHaveLength(1));

    expect(api.promoteRun).toHaveBeenCalledWith('r-rejected');
    expect(get(toasts)[0]).toMatchObject({ type: 'warning', message: page.promotedUnchecked });
  });

  it('still announces the promotion of a candidate the gate checked', async () => {
    api.promoteRun.mockResolvedValue({
      promotion: 'urn:promotion:p1',
      run: run('r-rejected', { shacl: CLEAN }),
      source: SOURCE,
    });
    const { container } = await open();
    const cards = await runCards(container);

    await fireEvent.click(cards['r-rejected'].querySelector('.run-actions button.btn:not(.btn-ghost)') as HTMLButtonElement);
    await waitFor(() => expect(get(toasts)).toHaveLength(1));

    expect(get(toasts)[0]).toMatchObject({ type: 'success', message: page.promoted });
  });

  it('says it in Dutch', async () => {
    locale.set('nl');
    await tick();
    try {
      api.startSourceRun.mockResolvedValue(UNCHECKED_RUN);
      const { container } = await open();
      const cards = await runCards(container);

      const chip = cards['r-unchecked'].querySelector('.run-meta .chip-unchecked');
      expect(text(chip)).toBe(nl.pages.validation.nothingChecked);
      expect(chip?.getAttribute('title')).toBe(nl.pages.validation.nothingCheckedHint);
      expect(text(cards['r-clean'].querySelector('.run-meta')?.lastElementChild)).toBe(nl.pages.sourceDetail.shaclClean);

      await fireEvent.click(container.querySelector('.run-bar button.btn') as HTMLButtonElement);
      await waitFor(() => expect(get(toasts)).toHaveLength(1));
      expect(get(toasts)[0]).toMatchObject({ type: 'warning', message: nl.pages.sourceDetail.promotedUnchecked });
    } finally {
      locale.set('en');
      await tick();
    }
  });
});

describe('the strings', () => {
  it('exist in both languages', () => {
    expect(nl.pages.sourceDetail.promotedUnchecked).toBeTruthy();
    expect(nl.pages.sourceDetail.promotedUnchecked).not.toBe(en.pages.sourceDetail.promotedUnchecked);
  });
});
