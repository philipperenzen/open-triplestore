<script>
  import { dialogFocus } from '../lib/actions/dialogFocus.ts';
  import { tHtml } from '../lib/i18n/html';
  import { askConfirm } from '../lib/confirm';
  import { onMount } from 'svelte';
  import { t as i18nT } from 'svelte-i18n';
  import { getShapeGraph, updateShapeGraph, listShapeGraphRevisions, getShapeGraphRevision, restoreShapeGraphRevision,
    validateShapeGraph, stageShapeGraph, publishShapeGraph, deprecateShapeGraph, listBindingsForShapeGraph,
    getShapeGraphTurtle, listDatasets, listShaclProfiles } from '../lib/api.js';
  import { shortenIRI, loadPrefixCcPrefixes, prefixesVersion } from '../lib/rdf-utils.js';
  import { formatShaclPath } from '../lib/validationReport.js';
  import { formatBytes } from '../lib/format.ts';
  import { ArrowLeft, History, Lock, Users, Globe, Save, Edit3, X, RotateCcw, Loader2, Sparkles, Database, ShieldCheck, Send, Archive, Check, Plus, Link2, ExternalLink } from 'lucide-svelte';
  import { Link, navigate } from '../lib/router/index.js';
  import { openPendingViewerTab, showShapesInViewer, viewerConfigured } from '../lib/graphViewer.ts';
  import ShaclStudioNav from '../components/ShaclStudioNav.svelte';
  import ShapesEditor from '../components/ShapesEditor.svelte';
  import ShapesCatalog from '../components/ShapesCatalog.svelte';
  import CommitHistory from '../components/CommitHistory.svelte';
  import Select from '../components/Select.svelte';
  import { isAuthenticated, authInitialized } from '../lib/stores.js';
  import { toastError, toastSuccess } from '../lib/toast.ts';

  export let id = '';

  let set = null;
  let loading = true;
  let error = '';

  let editingMeta = false;
  let editName = '';
  let editDescription = '';
  let editVisibility = 'private';
  let saving = false;

  let showHistory = false;
  let revisions = [];
  let revLoading = false;

  // Meta-validation (SHACL-of-SHACL) + lifecycle.
  let showMeta = false;
  let metaReport = null;
  let validatingMeta = false;
  let transitioning = false;

  // Compose ("add existing shapes") + impact ("what data this is applied on").
  let showAddShapes = false;
  let impact = [];
  let editorReloadToken = 0;

  // "Open in graph viewer" — hand the compiled shapes to an external viewer's
  // SHACL sandbox. Only shown when VITE_GRAPH_VIEWER_URL is configured.
  let openingViewer = false;

  // Datasets, only to put a name on a binding target: GET /api/shacl/bindings
  // answers with bare target IRIs, so the dataset id parsed out of the IRI is
  // all we have to join on.
  let allDatasets = [];

  let _guardChecked = false;
  $: if ($authInitialized && !_guardChecked) {
    _guardChecked = true;
    if (!$isAuthenticated) navigate('/login');
  }

  onMount(() => {
    loadPrefixCcPrefixes();
    load();
    // Names are decoration on the impact chips — never let this lookup delay
    // or break the editor itself.
    listDatasets().then((d) => (allDatasets = d || [])).catch(() => {});
  });

  $: if (id) { load(); }

  async function load() {
    if (!id) return;
    loading = true;
    error = '';
    try {
      set = await getShapeGraph(id);
      editName = set.name;
      editDescription = set.description || '';
      editVisibility = set.visibility;
      try { const imp = await listBindingsForShapeGraph(id); impact = imp?.targets || []; } catch { impact = []; }
      // Before the editor mounts, so a profile never opens in the builder first.
      await loadProfile();
    } catch (e) {
      error = e.message;
    } finally {
      loading = false;
    }
  }

  // Whether the open graph is a requirement profile, and how it reads against
  // its base. A profile is one within a scope: the datasets this shape graph
  // is applied to, and the dataset a link here names (`?dataset=`). The first
  // of them that lists the graph as a profile settles it.
  let profileEntry = null;
  async function loadProfile() {
    const graph = set?.graph_iri;
    if (!graph) { profileEntry = null; return; }
    const linked = new URLSearchParams(window.location.search).get('dataset');
    const scopes = [...new Set([linked, ...impact.map((iri) => parseTarget(iri, []).datasetId)].filter(Boolean))].slice(0, 5);
    let found = null;
    for (const dataset of scopes) {
      try {
        const res = await listShaclProfiles({ dataset });
        found = (res?.profiles || []).find((p) => p.graph_iri === graph && !p.withheld) || null;
      } catch {
        // A dataset the reader may not see: the next one may answer.
      }
      if (found) break;
    }
    profileEntry = found;
  }

  async function saveMeta() {
    saving = true;
    try {
      const updated = await updateShapeGraph(id, {
        name: editName.trim(),
        description: editDescription.trim() || undefined,
        visibility: editVisibility,
        tags: set.tags || [],
      });
      set = updated;
      editingMeta = false;
      toastSuccess($i18nT('pages.shapeGraphEditor.toastUpdated'));
    } catch (e) {
      toastError(e.message);
    } finally {
      saving = false;
    }
  }

  async function loadHistory() {
    showHistory = true;
    preview = null;
    revLoading = true;
    try {
      revisions = await listShapeGraphRevisions(id);
    } catch (e) {
      toastError(e.message);
    } finally {
      revLoading = false;
    }
  }

  // The revision's Turtle, shown inside the history dialog (it used to open as
  // raw text in a blank browser window).
  // A large revision is cut short: a <pre> holding tens of megabytes of text
  // takes the browser seconds to lay out, and the dialog with it.
  const PREVIEW_MAX_CHARS = 200_000;
  let preview = null; // { rev, turtle, shown } | null
  let previewLoading = null; // the revision being fetched
  function previewHead(turtle) {
    if (turtle.length <= PREVIEW_MAX_CHARS) return turtle;
    // End on a whole line, so the cut never splits a statement mid-token.
    const nl = turtle.lastIndexOf('\n', PREVIEW_MAX_CHARS);
    return turtle.slice(0, nl > 0 ? nl + 1 : PREVIEW_MAX_CHARS);
  }
  async function previewRevision(rev) {
    if (preview?.rev === rev) { preview = null; return; }
    previewLoading = rev;
    try {
      const r = await getShapeGraphRevision(id, rev);
      const turtle = r.turtle || '';
      preview = { rev, turtle, shown: previewHead(turtle) };
    } catch (e) { toastError(e.message); }
    finally { previewLoading = null; }
  }

  async function restoreRevision(rev) {
    const ok = await askConfirm({
      title: $i18nT('system.areYouSure'),
      message: $i18nT('pages.shapeGraphEditor.confirmRestore', { values: { rev } }),
      confirmLabel: $i18nT('system.restore'),
      variant: 'warning',
    });
    if (!ok) return;
    try {
      const res = await restoreShapeGraphRevision(id, rev);
      toastSuccess($i18nT('pages.shapeGraphEditor.toastRestored', { values: { version: res.version } }));
      await load();
      await loadHistory();
    } catch (e) { toastError(e.message); }
  }

  async function runMetaValidation() {
    showMeta = true;
    validatingMeta = true;
    metaReport = null;
    try {
      metaReport = await validateShapeGraph(id);
    } catch (e) {
      toastError(e.message);
      showMeta = false;
    } finally {
      validatingMeta = false;
    }
  }

  async function transition(fn, label) {
    transitioning = true;
    try {
      const res = await fn(id);
      set = { ...set, status: res.status };
      toastSuccess($i18nT('pages.shapeGraphEditor.toastTransitioned', { values: { label } }));
    } catch (e) {
      toastError(e.message);
    } finally {
      transitioning = false;
    }
  }

  function onShapesImported() {
    showAddShapes = false;
    editorReloadToken += 1; // remount the editor so it reloads the new Turtle
    load();                 // refresh shape_count / impact
  }

  async function openInViewer() {
    // Open the tab synchronously (inside the click gesture) so the browser
    // doesn't treat it as a blocked popup; navigate it once the Turtle loads.
    const win = openPendingViewerTab();
    openingViewer = true;
    try {
      const ttl = await getShapeGraphTurtle(id);
      if (!ttl || !ttl.trim()) {
        toastError($i18nT('pages.shapeGraphEditor.noShapesToOpen'));
        win?.close();
        return;
      }
      showShapesInViewer(win, ttl);
    } catch (e) {
      toastError(e.message);
      win?.close();
    } finally {
      openingViewer = false;
    }
  }

  function relativeTime(iso) {
    if (!iso) return '';
    const sec = Math.round((Date.now() - new Date(iso).getTime()) / 1000);
    if (sec < 60) return $i18nT('pages.shapeGraphEditor.justNow');
    const min = Math.round(sec / 60); if (min < 60) return $i18nT('pages.shapeGraphEditor.minutesAgo', { values: { count: min } });
    const hr = Math.round(min / 60); if (hr < 24) return $i18nT('pages.shapeGraphEditor.hoursAgo', { values: { count: hr } });
    const day = Math.round(hr / 24); if (day < 30) return $i18nT('pages.shapeGraphEditor.daysAgo', { values: { count: day } });
    return $i18nT('pages.shapeGraphEditor.monthsAgo', { values: { count: Math.round(day / 30) } });
  }

  function datasetName(datasetId, datasets) {
    return datasets.find((d) => String(d.id) === datasetId)?.name || datasetId;
  }

  /**
   * Classify a binding target IRI for display. Dataset targets are the
   * canonical `{base}/dataset/{id}` IRIs; graph targets nest under
   * `…/dataset/{id}/graphs/{tail}` — both link to the dataset page.
   *
   * The label used to be the raw dataset id (a slug/UUID); resolve it against
   * the dataset list, falling back to the id when the lookup misses or the
   * list has not landed yet.
   */
  function parseTarget(iri, datasets) {
    const s = String(iri);
    const g = s.match(/\/dataset\/([^/]+)\/graphs\/(.+)$/);
    if (g) return { iri: s, datasetId: g[1], label: `${datasetName(g[1], datasets)} / ${g[2]}` };
    const d = s.match(/\/dataset\/([^/]+)$/);
    if (d) return { iri: s, datasetId: d[1], label: datasetName(d[1], datasets) };
    return { iri: s, datasetId: null, label: shortenIRI(s) };
  }

  // Derived (not called inline in the markup) so the chips re-label themselves
  // when the dataset list arrives after the bindings.
  // `shortenIRI` reads a module-level prefix map, which creates no Svelte
  // dependency. Naming the version store here is what makes these labels
  // recompute once the ~3700-entry prefix snapshot lands, instead of keeping
  // the weaker form they were first rendered with.
  $: curie = ($prefixesVersion, (iri) => shortenIRI(iri));
  $: impactChips = ($prefixesVersion, impact.map((iri) => parseTarget(iri, allDatasets)));
</script>

<div class="editor-page">
  <ShaclStudioNav />

  {#if loading}
    <div class="card placeholder"><Loader2 size={28} class="spin" /><p>{$i18nT('pages.shapeGraphEditor.loadingShapeGraph')}</p></div>
  {:else if error}
    <div class="error" role="alert">{error}</div>
  {:else if set}
    <div class="card meta-card">
      <Link to="/shacl/shapes" class="back"><ArrowLeft size={13} /> {$i18nT('pages.shapeGraphEditor.libraryLink')}</Link>
      {#if editingMeta}
        <form class="meta-edit" on:submit|preventDefault={saveMeta}>
          <input bind:value={editName} class="name-input" />
          <textarea bind:value={editDescription} placeholder={$i18nT('pages.shapeGraphEditor.descriptionPlaceholder')} rows="2"></textarea>
          <div class="meta-edit-row">
            <Select bind:value={editVisibility} class="grow" options={[
              { value: 'private', label: $i18nT('pages.shapeGraphEditor.visibilityPrivate') },
              { value: 'members', label: $i18nT('pages.shapeGraphEditor.visibilityMembers') },
              { value: 'public', label: $i18nT('pages.shapeGraphEditor.visibilityPublic') },
            ]} />
            <button type="button" class="btn btn-sm btn-ghost" on:click={() => (editingMeta = false)}><X size={12} /> {$i18nT('system.cancel')}</button>
            <button type="submit" class="btn btn-sm" disabled={saving}>
              {#if saving}<Loader2 size={12} class="spin" />{:else}<Save size={12} />{/if} {$i18nT('system.save')}
            </button>
          </div>
        </form>
      {:else}
        <div class="meta-row">
          <div class="meta-main">
            <h2>{set.name}</h2>
            {#if set.description}<p class="meta-desc">{set.description}</p>{/if}
            <div class="meta-chips">
              {#if set.status}<span class="chip chip-cap status-{set.status}">{set.status}</span>{/if}
              {#if set.visibility === 'public'}<span class="chip chip-cap"><Globe size={10} /> {$i18nT('pages.shapeGraphEditor.chipPublic')}</span>{:else if set.visibility === 'members'}<span class="chip chip-cap"><Users size={10} /> {$i18nT('pages.shapeGraphEditor.chipMembers')}</span>{:else}<span class="chip chip-cap"><Lock size={10} /> {$i18nT('pages.shapeGraphEditor.chipPrivate')}</span>{/if}
              {#if set.source && set.source !== 'manual'}
                <span class="chip chip-cap chip-source-{set.source}">{#if set.source === 'ai'}<Sparkles size={10} />{/if} {set.source}</span>
              {/if}
              <span class="meta-quiet">
                v{set.version}
                · <strong>{set.shape_count}</strong> {set.shape_count === 1 ? $i18nT('pages.shapeGraphEditor.shapeSingular') : $i18nT('pages.shapeGraphEditor.shapePlural')}
                · {$i18nT('pages.shapeGraphEditor.updatedPrefix', { values: { time: relativeTime(set.updated_at) } })}
              </span>
            </div>
            {#if (set.target_classes || []).length}
              <div class="targets">
                {#each set.target_classes.slice(0, 24) as tc}<span class="chip chip-target" title={tc}><Database size={10} /> {curie(tc)}</span>{/each}
                {#if set.target_classes.length > 24}<span class="chip" title={set.target_classes.slice(24, 124).join('\n')}>+{set.target_classes.length - 24}</span>{/if}
              </div>
            {/if}
            {#if impact.length}
              <div class="impact">
                <span class="impact-label"><Link2 size={11} /> {impact.length === 1 ? $i18nT('pages.shapeGraphEditor.appliedToTarget', { values: { count: impact.length } }) : $i18nT('pages.shapeGraphEditor.appliedToTargets', { values: { count: impact.length } })}</span>
                <ul class="impact-list">
                  {#each impactChips.slice(0, 12) as tt}
                    <li>
                      {#if tt.datasetId}
                        <Link to={`/datasets/${tt.datasetId}`} class="impact-link" title={tt.iri}><Database size={10} /> {tt.label}</Link>
                      {:else}
                        <span class="chip chip-applied" title={tt.iri}>{tt.label}</span>
                      {/if}
                    </li>
                  {/each}
                  {#if impact.length > 12}<li><span class="chip">+{impact.length - 12}</span></li>{/if}
                </ul>
              </div>
            {/if}
          </div>
          <div class="meta-actions">
            {#if viewerConfigured()}
            <button class="btn btn-sm btn-ghost" on:click={openInViewer} disabled={openingViewer} title={$i18nT('pages.shapeGraphEditor.openInViewerTitle')}>
              {#if openingViewer}<Loader2 size={13} class="spin" />{:else}<ExternalLink size={13} />{/if} {$i18nT('pages.shapeGraphEditor.openInViewerButton')}
            </button>
            {/if}
            <button class="btn btn-sm btn-ghost" on:click={() => (showAddShapes = true)} title={$i18nT('pages.shapeGraphEditor.addShapesTitle')}><Plus size={13} /> {$i18nT('pages.shapeGraphEditor.addShapesButton')}</button>
            <button class="btn btn-sm btn-ghost" on:click={runMetaValidation} disabled={validatingMeta} title={$i18nT('pages.shapeGraphEditor.validateTitle')}>
              {#if validatingMeta}<Loader2 size={13} class="spin" />{:else}<ShieldCheck size={13} />{/if} {$i18nT('pages.shapeGraphEditor.validateButton')}
            </button>
            {#if set.status === 'draft'}
              <button class="btn btn-sm btn-ghost" on:click={() => transition(stageShapeGraph, $i18nT('pages.shapeGraphEditor.labelStaged'))} disabled={transitioning}><Check size={13} /> {$i18nT('pages.shapeGraphEditor.stageButton')}</button>
            {/if}
            {#if set.status === 'draft' || set.status === 'staged'}
              <button class="btn btn-sm btn-ghost" on:click={() => transition(publishShapeGraph, $i18nT('pages.shapeGraphEditor.labelPublished'))} disabled={transitioning}><Send size={13} /> {$i18nT('pages.shapeGraphEditor.publishButton')}</button>
            {/if}
            {#if set.status && set.status !== 'deprecated'}
              <button class="btn btn-sm btn-ghost" on:click={() => transition(deprecateShapeGraph, $i18nT('pages.shapeGraphEditor.labelDeprecated'))} disabled={transitioning}><Archive size={13} /> {$i18nT('pages.shapeGraphEditor.deprecateButton')}</button>
            {/if}
            <button class="btn btn-sm btn-ghost" on:click={loadHistory}><History size={13} /> {$i18nT('pages.shapeGraphEditor.historyButton')}</button>
            <button class="btn btn-sm btn-ghost" on:click={() => (editingMeta = true)}><Edit3 size={13} /> {$i18nT('pages.shapeGraphEditor.editDetailsButton')}</button>
          </div>
        </div>
      {/if}
    </div>

    <div class="card editor-host">
      {#key editorReloadToken}
        <ShapesEditor shapeGraphId={id} usageTargets={impactChips} height="calc(100vh - 360px)"
          profile={profileEntry} on:saved={loadProfile} />
      {/key}
    </div>

    <CommitHistory kind="shape-graph" {id} />
  {/if}

  {#if showAddShapes && set}
    <div class="modal-backdrop" on:click={() => (showAddShapes = false)} role="presentation">
      <div class="modal modal-wide" on:click|stopPropagation on:keydown|stopPropagation role="dialog" use:dialogFocus={{ onClose: () => (showAddShapes = false) }} aria-modal="true" tabindex="-1">
        <header class="modal-head">
          <h3><Plus size={14} /> {$i18nT('pages.shapeGraphEditor.addShapesHeading')}</h3>
          <button class="icon-btn" on:click={() => (showAddShapes = false)}><X size={14} /></button>
        </header>
        <div class="modal-body">
          <!-- eslint-disable-next-line svelte/no-at-html-tags -- $tHtml escapes values, sanitizes markup -->
          <p class="add-hint">{@html $tHtml('pages.shapeGraphEditor.addShapesHint', { values: { name: set.name } })}</p>
          <ShapesCatalog picker targetGraphId={id} excludeGraphIri={set.graph_iri} on:imported={onShapesImported} />
        </div>
      </div>
    </div>
  {/if}

  {#if showMeta}
    <div class="modal-backdrop" on:click={() => (showMeta = false)} role="presentation">
      <div class="modal" on:click|stopPropagation on:keydown|stopPropagation role="dialog" use:dialogFocus={{ onClose: () => (showMeta = false) }} aria-modal="true" tabindex="-1">
        <header class="modal-head">
          <h3><ShieldCheck size={14} /> {$i18nT('pages.shapeGraphEditor.metaValidationHeading')}</h3>
          <button class="icon-btn" on:click={() => (showMeta = false)}><X size={14} /></button>
        </header>
        <div class="modal-body">
          {#if validatingMeta}
            <div class="placeholder"><Loader2 size={22} class="spin" /> {$i18nT('pages.shapeGraphEditor.validatingShapes')}</div>
          {:else if metaReport}
            <p class="meta-verdict" class:ok={metaReport.conforms}>
              {#if metaReport.conforms}<Check size={15} /> {$i18nT('pages.shapeGraphEditor.shapesWellFormed')}{:else}<X size={15} /> {metaReport.results_count === 1 ? $i18nT('pages.shapeGraphEditor.issuesFound', { values: { count: metaReport.results_count } }) : $i18nT('pages.shapeGraphEditor.issuesFoundPlural', { values: { count: metaReport.results_count } })}{/if}
            </p>
            {#if (metaReport.results || []).length}
              <div class="table-scroll">
              <table class="meta-table">
                <thead><tr><th>{$i18nT('pages.shapeGraphEditor.colSeverity')}</th><th>{$i18nT('pages.shapeGraphEditor.colFocus')}</th><th>{$i18nT('pages.shapeGraphEditor.colPath')}</th><th>{$i18nT('pages.shapeGraphEditor.colMessage')}</th></tr></thead>
                <tbody>
                  {#each metaReport.results as r}
                    <tr>
                      <td><span class="sev sev-{r.severity}">{r.severity}</span></td>
                      <td><code title={r.focus_node}>{curie(r.focus_node)}</code></td>
                      <td title={r.path}>{r.path ? formatShaclPath(r.path, curie) : '—'}</td>
                      <td>{r.message}</td>
                    </tr>
                  {/each}
                </tbody>
              </table>
              </div>
            {/if}
          {/if}
        </div>
      </div>
    </div>
  {/if}

  {#if showHistory}
    <div class="modal-backdrop" on:click={() => (showHistory = false)} role="presentation">
      <div class="modal" class:modal-wide={preview} on:click|stopPropagation on:keydown|stopPropagation role="dialog" use:dialogFocus={{ onClose: () => (showHistory = false) }} aria-modal="true" tabindex="-1">
        <header class="modal-head">
          <h3><History size={14} /> {$i18nT('pages.shapeGraphEditor.revisionHistoryHeading')}</h3>
          <button class="icon-btn" on:click={() => (showHistory = false)}><X size={14} /></button>
        </header>
        <div class="modal-body">
          {#if revLoading}
            <div class="placeholder"><Loader2 size={22} class="spin" /></div>
          {:else if revisions.length === 0}
            <p class="dim">{$i18nT('pages.shapeGraphEditor.noRevisions')}</p>
          {:else}
            <ul class="rev-list">
              {#each revisions as r}
                <li class="rev-row">
                  <span class="rev-num">v{r.revision}</span>
                  <span class="rev-note">{r.note || $i18nT('pages.shapeGraphEditor.noNote')}</span>
                  <span class="rev-time">{relativeTime(r.created_at)}</span>
                  <button class="btn btn-xs btn-ghost" class:active={preview?.rev === r.revision} aria-pressed={preview?.rev === r.revision} on:click={() => previewRevision(r.revision)}>
                    {#if previewLoading === r.revision}<Loader2 size={11} class="spin" />{/if}
                    {$i18nT('pages.shapeGraphEditor.previewButton')}
                  </button>
                  {#if r.revision !== set.version}
                    <button class="btn btn-xs btn-ghost" on:click={() => restoreRevision(r.revision)}><RotateCcw size={11} /> {$i18nT('pages.shapeGraphEditor.restoreButton')}</button>
                  {/if}
                </li>
              {/each}
            </ul>
            {#if preview}
              <section class="rev-preview" aria-label={$i18nT('pages.shapeGraphEditor.revisionTitle', { values: { rev: preview.rev } })}>
                <header class="rev-preview-head">
                  <strong>{$i18nT('pages.shapeGraphEditor.revisionTitle', { values: { rev: preview.rev } })}</strong>
                  <button class="icon-btn" title={$i18nT('system.close')} aria-label={$i18nT('system.close')} on:click={() => (preview = null)}><X size={13} /></button>
                </header>
                {#if preview.shown.length < preview.turtle.length}
                  <p class="rev-cut">
                    {$i18nT('pages.shapeGraphEditor.previewTruncated', { values: { shown: formatBytes(preview.shown.length), total: formatBytes(preview.turtle.length) } })}
                    <button class="btn btn-xs btn-ghost" on:click={() => (preview = { ...preview, shown: preview.turtle })}>{$i18nT('pages.shapeGraphEditor.previewShowAll')}</button>
                  </p>
                {/if}
                <pre class="rev-turtle">{preview.shown}</pre>
              </section>
            {/if}
          {/if}
        </div>
      </div>
    </div>
  {/if}
</div>

<style>
  .editor-page { display: flex; flex-direction: column; }
  .error { color: #dc2626; background: #fef2f2; border: 1px solid #fecaca; padding: 0.6rem 0.8rem; border-radius: 10px; font-size: 0.85rem; }
  .placeholder { display: flex; align-items: center; justify-content: center; gap: 0.5rem; padding: 3rem; color: #94a3b8; }
  .placeholder p { margin: 0; }

  .meta-card { padding: 0.85rem 1.1rem !important; margin-bottom: 0.85rem; }
  :global(.editor-page .back) { display: inline-flex; align-items: center; gap: 0.3rem; font-size: 0.78rem; color: #2F7A8C; text-decoration: none; margin-bottom: 0.45rem; }
  :global(.editor-page .back:hover) { text-decoration: underline; }
  /* Stacked, not side-by-side: with this many actions the toolbar's intrinsic
     width would otherwise crush the (often machine-generated, very long) name
     into a one-word-per-line column. */
  .meta-row { display: flex; flex-direction: column; gap: 0.65rem; }
  .meta-main { min-width: 0; }
  .meta-main h2 { margin: 0 0 0.2rem; font-size: 1.15rem; overflow-wrap: anywhere; }
  .meta-desc { margin: 0 0 0.5rem; color: #64748b; font-size: 0.85rem; }
  .meta-chips, .targets { display: flex; gap: 0.25rem; flex-wrap: wrap; align-items: center; }
  .targets { margin-top: 0.45rem; }
  .meta-quiet { font-size: 0.74rem; color: #94a3b8; margin-left: 0.35rem; white-space: nowrap; }
  .meta-quiet strong { color: #475569; font-weight: 700; }
  .impact { display: flex; align-items: center; gap: 0.4rem; flex-wrap: wrap; margin-top: 0.5rem; font-size: 0.76rem; color: #475569; }
  .impact-label { display: inline-flex; align-items: center; gap: 0.3rem; font-weight: 600; }
  .impact-list { list-style: none; display: flex; align-items: center; gap: 0.3rem; flex-wrap: wrap; margin: 0; padding: 0; }
  :global(.editor-page .impact-link) { display: inline-flex; align-items: center; gap: 0.25rem; font-size: 0.72rem; font-weight: 600; font-family: 'IBM Plex Mono', monospace; color: #15803d; background: #f0fdf4; border: 1px solid #bbf7d0; padding: 1px 8px; border-radius: 999px; text-decoration: none; }
  :global(.editor-page .impact-link:hover) { border-color: #15803d; text-decoration: underline; }
  .chip-applied { background: #f0fdf4; color: #15803d; font-family: 'IBM Plex Mono', monospace; font-weight: 500; }
  .add-hint { margin: 0 0 0.6rem; font-size: 0.82rem; color: #64748b; }
  /* No text-transform on the base chip — identifiers (dataset ids, graph
     names) must render verbatim; only taxonomy chips get capitalised. */
  .chip { display: inline-flex; align-items: center; gap: 0.2rem; font-size: 0.7rem; padding: 2px 7px; border-radius: 999px; background: #f1f5f9; color: #475569; font-weight: 600; }
  .chip-cap { text-transform: capitalize; }
  /* Identifiers have no spaces to break at, so they break anywhere rather
     than push the card past the viewport. */
  .chip-target { background: #ecfeff; color: #0e7490; font-family: 'IBM Plex Mono', monospace; font-weight: 500; text-transform: none; max-width: 100%; overflow-wrap: anywhere; }
  .chip-source-derived { background: #fef3c7; color: #92400e; }
  .chip-source-ai { background: #fce7f3; color: #9d174d; }
  .chip-source-imported { background: #dbeafe; color: #1d4ed8; }
  .status-draft { background: #f3f4f6; color: #6b7280; }
  .status-staged { background: #fef3c7; color: #92400e; }
  .status-published { background: #dcfce7; color: #166534; }
  .status-deprecated { background: #fee2e2; color: #991b1b; }
  .meta-actions { display: flex; gap: 0.4rem; flex-wrap: wrap; }

  .meta-verdict { display: inline-flex; align-items: center; gap: 0.4rem; font-weight: 600; font-size: 0.9rem; color: #991b1b; margin: 0 0 0.6rem; }
  .meta-verdict.ok { color: #166534; }
  /* Four columns of report detail need more room than a phone has; the table
     carries its own sideways scroll so the page keeps none. */
  .table-scroll { overflow-x: auto; }
  .meta-table { width: 100%; border-collapse: collapse; font-size: 0.78rem; }
  .meta-table th, .meta-table td { text-align: left; padding: 0.3rem 0.45rem; border-bottom: 1px solid var(--line-soft, #e5e7eb); vertical-align: top; }
  .sev { padding: 0.05rem 0.35rem; border-radius: 4px; font-size: 0.7rem; text-transform: capitalize; }
  .sev-violation { background: #fee2e2; color: #991b1b; }
  .sev-warning { background: #fef3c7; color: #92400e; }
  .sev-info { background: #dbeafe; color: #1e40af; }

  .meta-edit { display: flex; flex-direction: column; gap: 0.5rem; }
  .meta-edit input, .meta-edit textarea { padding: 0.4rem 0.55rem; font-size: 0.88rem; border: 1px solid var(--line-soft); border-radius: 8px; }
  .name-input { font-weight: 600; font-size: 1rem; }
  .meta-edit-row { display: flex; gap: 0.5rem; align-items: center; }

  .editor-host { padding: 1rem !important; }

  .modal-backdrop { position: fixed; inset: 0; background: rgba(15,23,42,0.45); display: grid; place-items: center; z-index: 100; }
  .modal { background: #fff; border-radius: 14px; width: min(560px, 92vw); max-height: 80vh; display: flex; flex-direction: column; box-shadow: 0 20px 50px rgba(15,23,42,0.25); }
  .modal-wide { width: min(820px, 94vw); max-height: 86vh; }
  .modal-head { display: flex; align-items: center; justify-content: space-between; padding: 0.85rem 1rem; border-bottom: 1px solid var(--line-soft); }
  .modal-head h3 { margin: 0; font-size: 1rem; display: inline-flex; align-items: center; gap: 0.4rem; }
  .modal-body { padding: 0.6rem 1rem 1rem; overflow: auto; }
  .icon-btn { display: grid; place-items: center; width: 26px; height: 26px; border-radius: 7px; border: 1px solid transparent; background: transparent; color: #64748b; cursor: pointer; }
  .icon-btn:hover { background: #f1f5f9; color: #334155; }
  .rev-list { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 0.35rem; }
  .rev-row { display: flex; align-items: center; gap: 0.6rem; padding: 0.45rem 0.55rem; border: 1px solid var(--line-soft); border-radius: 8px; }
  .rev-num { font-family: 'IBM Plex Mono', monospace; font-weight: 700; color: #2F7A8C; min-width: 2.4rem; }
  .rev-note { flex: 1; font-size: 0.85rem; color: #334155; }
  .rev-time { font-size: 0.75rem; color: #94a3b8; }
  .btn-xs { font-size: 0.72rem; padding: 0.2rem 0.5rem; }
  .btn-xs.active { background: #e0f2f1; }
  .rev-preview { margin-top: 0.75rem; border: 1px solid var(--line-soft); border-radius: 8px; overflow: hidden; }
  .rev-preview-head { display: flex; align-items: center; justify-content: space-between; padding: 0.4rem 0.6rem; border-bottom: 1px solid var(--line-soft); font-size: 0.85rem; }
  .rev-turtle { margin: 0; padding: 0.6rem; max-height: 50vh; overflow: auto; font-family: 'IBM Plex Mono', monospace; font-size: 0.78rem; line-height: 1.45; white-space: pre; }
  .dim { color: #94a3b8; }
  .rev-cut { display: flex; align-items: center; gap: 0.5rem; flex-wrap: wrap; margin: 0; padding: 0.35rem 0.6rem; font-size: 0.76rem; color: #64748b; border-bottom: 1px solid var(--line-soft); }

  /* Phone. Every `.btn` is full width below this breakpoint, which turned the
     header's seven small actions into seven stacked bars and left the edit
     form's Cancel/Save and each revision's Preview/Restore fighting a select
     or a note for the same line. They pair up two to a row instead, each row
     tall enough to be tapped. */
  @media (max-width: 720px) {
    .meta-actions .btn { width: auto; flex: 1 1 9rem; min-height: 2.5rem; }
    .meta-quiet { white-space: normal; margin-left: 0; }
    .meta-edit-row { flex-wrap: wrap; }
    .meta-edit-row :global(.sel-trigger) { flex: 1 1 100%; min-height: 2.5rem; }
    .meta-edit-row .btn { width: auto; flex: 1 1 8rem; min-height: 2.5rem; }
    .rev-row { flex-wrap: wrap; row-gap: 0.35rem; }
    .rev-note { flex: 1 1 8rem; overflow-wrap: break-word; }
    .rev-row .btn { width: auto; flex: 1 1 6rem; min-height: 2.5rem; }
    .icon-btn { width: 2.5rem; height: 2.5rem; }
  }

  :global(:is([data-theme="dark"], .dark)) .error { color: #fca5a5; background: rgba(220,38,38,0.12); border-color: rgba(220,38,38,0.35); }
  :global(:is([data-theme="dark"], .dark) .editor-page .back) { color: var(--brand-700); }
  :global(:is([data-theme="dark"], .dark)) .chip { background: rgba(255,255,255,0.06); color: var(--ink-400); }
  :global(:is([data-theme="dark"], .dark)) .btn-xs.active { background: rgba(255,255,255,0.08); }
  :global(:is([data-theme="dark"], .dark)) .chip-target { background: var(--brand-100); color: var(--brand-700); }
  :global(:is([data-theme="dark"], .dark)) .impact { color: var(--ink-500); }
  :global(:is([data-theme="dark"], .dark)) .meta-quiet { color: var(--ink-500); }
  :global(:is([data-theme="dark"], .dark)) .meta-quiet strong { color: var(--ink-800); }
  :global(:is([data-theme="dark"], .dark)) .chip-applied { background: rgba(34,197,94,0.18); color: #86efac; }
  :global(:is([data-theme="dark"], .dark) .editor-page .impact-link) { background: rgba(34,197,94,0.18); border-color: rgba(34,197,94,0.4); color: #86efac; }
  :global(:is([data-theme="dark"], .dark) .editor-page .impact-link:hover) { border-color: #86efac; }
  :global(:is([data-theme="dark"], .dark)) .chip-source-derived { background: rgba(245,158,11,0.18); color: #fcd34d; }
  :global(:is([data-theme="dark"], .dark)) .chip-source-ai { background: rgba(236,72,153,0.2); color: #f9a8d4; }
  :global(:is([data-theme="dark"], .dark)) .chip-source-imported { background: rgba(59,130,246,0.2); color: #93c5fd; }
  :global(:is([data-theme="dark"], .dark)) .modal { background: var(--bg-strong); }
  :global(:is([data-theme="dark"], .dark)) .icon-btn:hover { background: rgba(255,255,255,0.06); color: var(--ink-800); }
  :global(:is([data-theme="dark"], .dark)) .rev-num { color: var(--brand-700); }
  :global(:is([data-theme="dark"], .dark)) .rev-note { color: var(--ink-800); }
</style>
