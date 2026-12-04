<script>
  import { onMount } from 'svelte';
  import { t } from 'svelte-i18n';
  import { navigate } from '../lib/router/index.js';
  import { location } from '../lib/locationStore.js';
  import { ArrowLeft, Loader2, Table2 } from 'lucide-svelte';
  import { getDataModel, listDataModelVersions, getDataModelVersionDataUrl, listShaclProfiles } from '../lib/api.js';
  import { Link } from '../lib/router/index.js';
  import OntologyBrowserPanel from '../components/OntologyBrowserPanel.svelte';
  import FacetChips from '../components/FacetChips.svelte';
  import Select from '../components/Select.svelte';
  import ModelAttributionCard from '../components/ModelAttributionCard.svelte';

  export let id;
  export let versionId = '';

  // The term to open the model on (`?term=<iri>`): a class, a property or a
  // shape of this version. Pages that name a term of a model link here with it.
  $: initialTerm = new URLSearchParams($location.search).get('term') || '';

  let model = null;
  let versions = [];
  let selectedVersion = null;
  let loading = true;
  let error = '';

  onMount(async () => {
    try {
      [model, versions] = await Promise.all([getDataModel(id), listDataModelVersions(id)]);
      selectedVersion = versionId
        ? versions.find(v => v.version === versionId) || versions[0]
        : (versions.find(v => v.status === 'published') || versions[0]);
      if (!selectedVersion) {
        error = $t('pages.modelViewer.noVersions');
      }
    } catch (e) {
      error = e?.message || $t('pages.modelViewer.loadFailed');
    }
    loading = false;
  });

  function selectVersion(ver) {
    selectedVersion = ver;
    navigate(`/models/${id}/viewer/${ver.version}`);
  }

  // Requirement profiles among the graphs of the version. A profile restates
  // shapes of its base by the same IRI, so merged into one graph the two
  // cannot be told apart: a version that has profiles is loaded with its
  // graphs kept apart, and the profile graphs stay out of the model view,
  // which then shows the base as the base states it. A version without
  // profiles asks nothing and loads as it always did.
  let profiles = [];
  let profilesFor = '';
  $: profileGraphs = (selectedVersion?.sub_graph_profiles || []).map((p) => p.graph_iri);
  $: keepsABase = (selectedVersion?.sub_graphs || []).some((g) => !profileGraphs.includes(g));
  $: apart = profileGraphs.length > 0 && keepsABase;
  $: if (selectedVersion && profilesFor !== selectedVersion.version) loadProfiles(selectedVersion);

  async function loadProfiles(ver) {
    profilesFor = ver.version;
    profiles = [];
    if (!(ver.sub_graph_profiles || []).length) return;
    try {
      const res = await listShaclProfiles({ model: id, version: ver.version });
      if (profilesFor === ver.version) profiles = res?.profiles || [];
    } catch {
      // The model view stands without the profile columns.
      profiles = [];
    }
  }
</script>

<div class="space-y-4">
  <div class="flex items-center gap-3 flex-wrap">
    <button class="btn btn-ghost btn-sm" on:click={() => navigate(`/models/${id}`)}>
      <ArrowLeft size={16} /> {$t('pages.modelViewer.backToModel')}
    </button>
    {#if model}
      <h2 class="text-xl font-semibold m-0">{model.title}</h2>
    {/if}
    {#if versions.length > 1}
      <div class="ml-auto flex items-center gap-2">
        <label class="text-sm text-[var(--ink-400)]" for="ver-select">{$t('pages.modelViewer.version')}</label>
        <Select
          id="ver-select"
          value={selectedVersion?.version || ''}
          options={versions.map(ver => ({ value: ver.version, label: `v${ver.version} (${ver.status})` }))}
          on:change={e => {
            const v = versions.find(x => x.version === e.detail);
            if (v) selectVersion(v);
          }}
        />
      </div>
    {/if}
  </div>

  {#if loading}
    <div class="flex items-center justify-center py-16 text-[var(--ink-400)]">
      <Loader2 size={24} class="animate-spin mr-2" /> {$t('system.loading')}
    </div>
  {:else if error}
    <div class="p-4 rounded-xl bg-red-50 border border-red-200 text-red-700 text-sm">{error}</div>
  {:else if selectedVersion}
    {#if selectedVersion.attribution}
      <ModelAttributionCard attribution={selectedVersion.attribution} variant="compact" />
    {/if}
    <FacetChips facets={selectedVersion.facets} />
    {#if profiles.length > 0}
      <p class="profiles-line">
        {$t('pages.modelViewer.profilesInVersion', { values: { count: profiles.length } })}
        <Link to={`/models/${id}/profiles?version=${encodeURIComponent(selectedVersion.version)}`} class="profiles-link">
          <Table2 size={13} /> {$t('pages.modelViewer.openProfileMatrix')}
        </Link>
      </p>
    {/if}
    <OntologyBrowserPanel
      graphIri={selectedVersion.graph_iri}
      subGraphs={selectedVersion.sub_graphs || []}
      versionLabel={selectedVersion.version}
      rawDataUrl={apart
        ? getDataModelVersionDataUrl(id, selectedVersion.version, 'trig', 'all', 'named')
        : getDataModelVersionDataUrl(id, selectedVersion.version, 'turtle', 'all')}
      modelExcludesGraphs={apart ? profileGraphs : []}
      {profiles}
      {initialTerm}
    />
  {/if}
</div>

<style>
  .btn { display: inline-flex; align-items: center; gap: 0.375rem; padding: 0.5rem 1rem; border-radius: 0.75rem; font-size: 0.875rem; font-weight: 500; cursor: pointer; border: none; transition: all 0.15s; background: transparent; color: var(--ink-600, #475569); }
  .btn-ghost:hover { background: var(--bg-soft, #f1f5f9); }
  .btn-sm { padding: 0.375rem 0.75rem; font-size: 0.8125rem; }
  .profiles-line { display: flex; flex-wrap: wrap; align-items: center; gap: 0.6rem; margin: 0; font-size: 0.82rem; color: var(--ink-600); }
  :global(.profiles-link) { display: inline-flex; align-items: center; gap: 0.3rem; font-weight: 600; color: var(--brand-600); text-decoration: none; }
  :global(.profiles-link:hover) { text-decoration: underline; }
</style>
