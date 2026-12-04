<script lang="ts">
  // Properties against requirement profiles: for one class, a row per property
  // and a column per profile, each cell required, optional or not asked. It
  // answers "which purpose needs this property" (read a row) and "what do two
  // purposes have in common" (keep two columns, show what all of them ask).
  // The same cells go out as CSV.
  //
  // Serves a dataset (`/datasets/:id/profiles`) and a model version
  // (`/models/:id/profiles?version=`), over GET /api/shacl/profiles with the
  // rest of each base shape (`unasked=true`), so a property no profile asks
  // for has its row too.
  import { onMount } from 'svelte';
  import { t } from 'svelte-i18n';
  import { Table2, Download, Loader2, CircleAlert } from 'lucide-svelte';
  import PageHeader from '../components/PageHeader.svelte';
  import AskMark from '../components/profiles/AskMark.svelte';
  import { getDataset, getDataModel, listShaclProfiles } from '../lib/api';
  import { downloadFile } from '../lib/rdf-utils';
  import {
    filterMatrix, localName, matrixClasses, matrixCsvRows, matrixRows, pathText, profileName, toCsv,
    type MatrixFilter, type Profile,
  } from '../lib/shaclProfiles';

  let { id, scope }: { id: string; scope: 'dataset' | 'model' } = $props();

  const query = new URLSearchParams(window.location.search);
  const askedVersion = query.get('version') ?? '';

  let name = $state('');
  let version = $state('');
  let loading = $state(true);
  let error = $state('');
  let profiles = $state<Profile[]>([]);

  let classKey = $state(query.get('class') ?? '');
  let filter = $state<MatrixFilter>('all');
  /** Profiles left out of the table, by graph IRI. */
  let hidden = $state<Record<string, boolean>>({});

  onMount(async () => {
    // The name is for the breadcrumb only: the matrix does not wait for it.
    (scope === 'dataset' ? getDataset(id) : getDataModel(id))
      .then((r: any) => { name = r?.name ?? r?.title ?? ''; })
      .catch(() => {});
    try {
      const res = await listShaclProfiles(
        scope === 'dataset' ? { dataset: id } : { model: id, version: askedVersion || undefined },
        { unasked: true },
      );
      profiles = res?.profiles ?? [];
      version = res?.version ?? '';
    } catch (e: any) {
      error = e?.message || String(e);
    } finally {
      loading = false;
    }
  });

  const readable = $derived(profiles.filter((p) => !p.withheld));
  const withheld = $derived(profiles.filter((p) => p.withheld));
  const columns = $derived(readable.filter((p) => !hidden[p.graph_iri]));
  const classes = $derived(matrixClasses(readable));
  const current = $derived(classes.find((c) => c.key === classKey) ?? classes[0] ?? null);
  const allRows = $derived(current ? matrixRows(columns, current.key) : []);
  const rows = $derived(filterMatrix(allRows, filter));

  const home = $derived(scope === 'dataset' ? `/datasets/${id}` : `/models/${id}`);
  const breadcrumbs = $derived([
    scope === 'dataset'
      ? { label: $t('pages.profileMatrix.crumbDatasets'), href: '/datasets' }
      : { label: $t('pages.profileMatrix.crumbModels'), href: '/models' },
    { label: name || id, href: home },
    { label: $t('pages.profileMatrix.title') },
  ]);

  function download() {
    if (!current) return;
    const csv = toCsv(
      matrixCsvRows(columns, rows, {
        property: $t('pages.profileMatrix.colProperty'),
        path: $t('pages.profileMatrix.colIri'),
        required: $t('components.profiles.ask.required'),
        optional: $t('components.profiles.ask.optional'),
        none: $t('components.profiles.ask.none'),
      }),
    );
    const cls = localName(current.class ?? current.shape).replace(/[^\w.-]+/g, '-');
    downloadFile(csv, `profiles-${id}-${cls}.csv`, 'text/csv;charset=utf-8');
  }
</script>

<PageHeader title={$t('pages.profileMatrix.title')} icon={Table2} {breadcrumbs} />

<div class="card pm">
  <p class="pm-lead">
    {scope === 'dataset' ? $t('pages.profileMatrix.leadDataset') : $t('pages.profileMatrix.leadModel')}
    {#if scope === 'model' && version}<span class="pm-version">{$t('pages.profileMatrix.version', { values: { version } })}</span>{/if}
  </p>

  {#if loading}
    <p class="pm-note"><Loader2 size={14} class="animate-spin" /> {$t('system.loading')}</p>
  {:else if error}
    <p class="pm-note pm-error" role="alert"><CircleAlert size={14} /> {error}</p>
  {:else if profiles.length === 0}
    <p class="pm-note">{scope === 'dataset' ? $t('pages.profileMatrix.noneDataset') : $t('pages.profileMatrix.noneModel')}</p>
  {:else}
    {#if withheld.length > 0}
      <p class="pm-note" role="note">
        <CircleAlert size={14} />
        {$t('pages.profileMatrix.withheld', { values: { count: withheld.length } })}
      </p>
    {/if}

    {#if readable.length > 0}
      <div class="pm-controls">
        <div class="pm-field">
          <label for="pm-class">{$t('pages.profileMatrix.class')}</label>
          <select id="pm-class" value={current?.key ?? ''} onchange={(e) => (classKey = e.currentTarget.value)}>
            {#each classes as c (c.key)}
              <option value={c.key}>{c.label}</option>
            {/each}
          </select>
        </div>
        <div class="pm-field">
          <label for="pm-filter">{$t('pages.profileMatrix.show')}</label>
          <select id="pm-filter" bind:value={filter}>
            <option value="all">{$t('pages.profileMatrix.showAll')}</option>
            <option value="asked">{$t('pages.profileMatrix.showAsked')}</option>
            <option value="shared">{$t('pages.profileMatrix.showShared')}</option>
          </select>
        </div>
        <button type="button" class="btn btn-sm btn-ghost pm-download" onclick={download} disabled={!current || columns.length === 0}>
          <Download size={13} /> {$t('pages.profileMatrix.downloadCsv')}
        </button>
      </div>

      <fieldset class="pm-profiles">
        <legend>{$t('pages.profileMatrix.profiles')}</legend>
        {#each readable as p (p.graph_iri)}
          <label class="pm-profile">
            <input type="checkbox" checked={!hidden[p.graph_iri]}
              onchange={(e) => (hidden[p.graph_iri] = !e.currentTarget.checked)} />
            <span class="pm-profile-name" title={p.graph_iri}>{profileName(p)}</span>
            {#if p.version}<span class="pm-muted">{p.version}</span>{/if}
            {#if p.description}<span class="pm-muted pm-desc">{p.description}</span>{/if}
          </label>
        {/each}
      </fieldset>

      {#if current}
        <p class="pm-about">
          <span title={current.class ?? current.shape}>
            {current.class
              ? $t('pages.profileMatrix.aboutClass', { values: { cls: current.label } })
              : $t('pages.profileMatrix.aboutShape', { values: { shape: current.label } })}
          </span>
          <span class="pm-muted">{$t('pages.profileMatrix.rowCount', { values: { shown: rows.length, total: allRows.length } })}</span>
        </p>
      {/if}

      {#if columns.length === 0}
        <p class="pm-note">{$t('pages.profileMatrix.noColumns')}</p>
      {:else if rows.length === 0}
        <p class="pm-note">{$t('pages.profileMatrix.noRows')}</p>
      {:else}
        <div class="pm-scroll">
          <table class="pm-table">
            <thead>
              <tr>
                <th scope="col">{$t('pages.profileMatrix.colProperty')}</th>
                {#each columns as p (p.graph_iri)}
                  <th scope="col" class="pm-col pm-name" title={p.graph_iri}>{profileName(p)}</th>
                {/each}
                <th scope="col" class="pm-col">{$t('pages.profileMatrix.colAskedBy')}</th>
              </tr>
            </thead>
            <tbody>
              {#each rows as r (r.path)}
                <tr data-path={r.path}>
                  <th scope="row">
                    <span class="pm-prop" title={r.path}>{r.label}</span>
                    {#if r.label !== pathText(r.path)}<code class="pm-iri">{pathText(r.path)}</code>{/if}
                  </th>
                  {#each r.cells as cell, i (columns[i].graph_iri)}
                    <td class="pm-col" data-profile={columns[i].graph_iri}><AskMark ask={cell} words /></td>
                  {/each}
                  <td class="pm-col pm-count">{$t('pages.profileMatrix.askedBy', { values: { count: r.askedBy, total: columns.length } })}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    {/if}
  {/if}
</div>

<style>
  .pm { display: flex; flex-direction: column; gap: 0.8rem; }
  .pm-lead { margin: 0; font-size: 0.88rem; color: var(--ink-600); max-width: 60rem; }
  .pm-version { margin-left: 0.4rem; font-weight: 600; color: var(--ink-700); }
  .pm-note { display: flex; align-items: center; gap: 0.4rem; margin: 0; font-size: 0.85rem; color: var(--ink-500); }
  .pm-error { color: var(--danger-500); }
  .pm-controls { display: flex; flex-wrap: wrap; align-items: flex-end; gap: 0.8rem 1.2rem; }
  .pm-field { display: flex; flex-direction: column; gap: 0.2rem; font-size: 0.8rem; }
  .pm-field label, .pm-profiles legend { font-weight: 600; color: var(--ink-600); font-size: 0.78rem; }
  .pm-field select { font: inherit; padding: 0.3rem 0.5rem; border-radius: 8px; border: 1px solid var(--line-strong); background: var(--bg-strong); color: var(--ink-900); min-width: 12rem; max-width: 24rem; }
  .pm-field select:focus-visible, .pm-profile input:focus-visible { outline: 2px solid var(--brand-500); outline-offset: 1px; }
  .pm-download { margin-left: auto; }
  .pm-profiles { margin: 0; padding: 0.45rem 0.7rem 0.55rem; border: 1px solid var(--line-soft); border-radius: 10px; display: flex; flex-direction: column; gap: 0.3rem; }
  .pm-profile { display: flex; flex-wrap: wrap; align-items: baseline; gap: 0.45rem; font-size: 0.82rem; color: var(--ink-900); cursor: pointer; }
  .pm-profile-name { font-weight: 600; }
  .pm-muted { color: var(--ink-500); font-size: 0.76rem; }
  .pm-desc { flex-basis: 100%; margin-left: 1.5rem; }
  .pm-about { display: flex; flex-wrap: wrap; align-items: baseline; gap: 0.6rem; margin: 0; font-size: 0.9rem; font-weight: 600; color: var(--ink-900); }
  .pm-about .pm-muted { font-weight: 400; }
  .pm-scroll { overflow-x: auto; border: 1px solid var(--line-soft); border-radius: 10px; }
  .pm-table { width: 100%; border-collapse: collapse; font-size: 0.82rem; }
  .pm-table thead th { position: sticky; top: 0; text-align: left; font-weight: 600; color: var(--ink-600); background: var(--bg-soft); padding: 0.45rem 0.6rem; border-bottom: 1px solid var(--line-strong); white-space: nowrap; }
  /* A row header is a property name, not a column caption: as written, not in capitals. */
  .pm-table tbody th { text-align: left; font-weight: 500; font-size: inherit; letter-spacing: normal; text-transform: none; color: var(--ink-900); background: transparent; padding: 0.4rem 0.6rem; border-bottom: 1px solid var(--line-soft); }
  /* So is the name of a profile. */
  .pm-table thead th.pm-name { letter-spacing: normal; text-transform: none; font-size: 0.8rem; }
  .pm-table td { padding: 0.4rem 0.6rem; border-bottom: 1px solid var(--line-soft); color: var(--ink-900); }
  .pm-table tbody tr:hover > * { background: var(--bg-soft); }
  .pm-col { min-width: 7rem; }
  .pm-prop { display: block; }
  .pm-iri { display: block; font-size: 0.7rem; color: var(--ink-400); font-family: var(--font-mono); }
  .pm-count { color: var(--ink-500); font-variant-numeric: tabular-nums; white-space: nowrap; }
</style>
