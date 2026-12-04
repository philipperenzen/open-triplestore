<script lang="ts">
  import { onMount, createEventDispatcher, tick } from 'svelte';
  import { t } from 'svelte-i18n';
  import {
    Layers, Shapes, Puzzle, AlertTriangle, Network, RefreshCw, Tag, Globe2, GitBranch
  } from 'lucide-svelte';
  import { navigate } from '../lib/router/index.js';
  import { shortenIRI } from '../lib/rdf-utils';
  import { renderPath } from '../lib/shaclModel';
  import { extractSchema } from '../lib/ontology/schema-model';
  import type { SchemaModel } from '../lib/ontology/schema-model';
  import { loadOntologyGraph } from '../lib/ontology/loader';
  import { validateSemantics } from '../lib/ontology/semanticValidator';
  import { applyFilter, emptyFilter } from '../lib/ontology/filters';
  import type { FilterState } from '../lib/ontology/filters';
  import FilterBar from './ontology/FilterBar.svelte';
  import ClassAxiomPanel from './ontology/ClassAxiomPanel.svelte';
  import PropertyAxiomPanel from './ontology/PropertyAxiomPanel.svelte';
  import SkosPanel from './ontology/SkosPanel.svelte';
  import NamespacePanel from './ontology/NamespacePanel.svelte';
  import DiagnosticsPanel from './ontology/DiagnosticsPanel.svelte';
  import OntologyInfoHeader from './ontology/OntologyInfoHeader.svelte';

  /** Primary named graph for this ontology version. */
  export let graphIri: string = '';
  /** Optional extra sub-graphs to merge into the query scope. */
  export let subGraphs: string[] = [];
  /** Optional pre-loaded N3 Store — skips SPARQL fetch when provided. */
  export let preloadedStore: any = null;
  /** Optional version label, shown in the info header. */
  export let versionLabel: string = '';
  /**
   * Allow falling back to a `CONSTRUCT` over `/sparql` when no `preloadedStore` is
   * supplied. Off by default: the model registry serves version data over its own
   * endpoint, and those graphs are not query-visible, so the fallback is dead
   * latency there. Callers whose graph genuinely lives in the quad store opt in.
   */
  export let allowSparqlFallback: boolean = false;

  type Tab = 'classes' | 'properties' | 'axioms' | 'shapes' | 'skos' | 'namespaces' | 'diagnostics';
  export let initialTab: Tab = 'classes';
  /**
   * A term of the model to open on: a class is selected in the hierarchy, a
   * property opens in the properties tab, a shape in the SHACL tab. Applied
   * once per term, when the model is there; a term the model does not hold
   * leaves the view as it is.
   */
  export let initialTerm: string = '';
  /** The requirement profiles in scope: the class panel shows one column each. */
  export let profiles: any[] = [];
  let activeTab: Tab = initialTab;
  $: if (initialTab) activeTab = initialTab;

  let loading = false;
  let error = '';
  let model: SchemaModel | null = null;
  // The parsed N3 store backing `model` — kept so we can run full semantic
  // validation (validateSemantics) over the raw triples, not just the view.
  let store: any = null;
  let filter: FilterState = emptyFilter();

  $: scopeGraphs = [graphIri, ...(subGraphs || [])].filter(Boolean);
  // NOTE: `$: view = …` is declared further down, immediately after the reactive
  // block that assigns `model`. Order matters — see the comment there.

  // Which preloadedStore identity `model` was built from. A store that arrives
  // (or changes) after mount must supersede any model derived from the SPARQL
  // path — whose named graph is often empty when the data is actually served via
  // rawDataUrl (model-registry versions). This was the bug behind "the ontology
  // viewer only works when opening the graph": the SPARQL load set a non-null but
  // empty model, and the old `!model` guard then refused to rebuild from the
  // parsed rawDataUrl store.
  let builtFrom: any = null;

  const dispatch = createEventDispatcher();
  // Reload is the owner's job: when the model comes from a preloadedStore, calling
  // load() here would only re-extract the store we already hold (a dead control).
  function requestReload() {
    if (preloadedStore) dispatch('reload');
    else load();
  }

  // Pure producer: parse a store into a schema model without touching component
  // state, so the imperative and reactive paths below can share it verbatim.
  function schemaFrom(s: any): { model: SchemaModel | null; error: string } {
    try {
      return { model: extractSchema(s), error: '' };
    } catch (e: any) {
      return { model: null, error: e?.message || $t('components.ontologyModelViewer.loadError') };
    }
  }

  function buildFromStore(s: any) {
    store = s;
    builtFrom = s;
    const r = schemaFrom(s);
    model = r.model;
    error = r.error;
  }

  async function load() {
    if (!scopeGraphs.length && !preloadedStore) return;
    loading = true;
    error = '';
    try {
      if (preloadedStore) {
        buildFromStore(preloadedStore);
        return;
      }
      // The SPARQL path is opt-in. Model-registry version graphs are never
      // inserted into `dataset_graphs`, so scope_query_to_authorized excludes them
      // for every principal (admins included) and this CONSTRUCT returns HTTP 200
      // with zero bytes — ~0.5s of latency whose only effect was to overwrite a
      // good preloadedStore-derived model with an empty one.
      if (!allowSparqlFallback) return;
      const loaded = await loadOntologyGraph(scopeGraphs);
      // Re-check the prop after the await: if a preloadedStore landed while the
      // CONSTRUCT was in flight, it wins. A sequence token alone is not enough —
      // the prop path never bumps one.
      if (preloadedStore) return;
      buildFromStore(loaded.store);
    } catch (e: any) {
      error = e?.message || $t('components.ontologyModelViewer.loadError');
    } finally {
      loading = false;
    }
  }

  onMount(load);

  // A preloadedStore that arrives or changes after mount rebuilds the model from it.
  //
  // These MUST be plain identifier assignments in the reactive block itself, not a
  // call to buildFromStore(). Svelte's `order_reactive_statements` pass collects the
  // identifiers a `$:` statement assigns; when the assignment happens inside a called
  // function it sees an empty set and does not order `$: view = …` after this block.
  // That is the bug behind "Classes 0 / Properties 0 under a header saying 7 / 54":
  // `view` was computed from a stale `model` and only recovered when some other
  // dependency (e.g. a keystroke in the filter box) re-triggered it.
  $: if (preloadedStore && preloadedStore !== builtFrom) {
    builtFrom = preloadedStore;
    store = preloadedStore;
    const r = schemaFrom(preloadedStore);
    model = r.model;
    error = r.error;
  }

  // Declared AFTER the block above so source order matches data flow even if the
  // compiler's dependency inference changes again.
  $: view = model ? applyFilter(model, filter) : null;

  function viewResource(iri: string) {
    const qs = new URLSearchParams({ iri });
    if (graphIri) qs.set('graph', graphIri);
    navigate(`/resource?${qs.toString()}`);
  }
  function viewInGraph() {
    navigate(`/browse?view=graph&graph=${encodeURIComponent(graphIri)}`);
  }

  // Diagnostics — full semantic validation over the loaded ontology store:
  // subclass cycles, unknown domain/range classes, property-kind conflicts,
  // SHACL path/target/min-max/datatype conflicts, missing labels, orphan
  // classes, literal-where-IRI-expected, … (see lib/ontology/semanticValidator).
  $: diagnostics = store ? validateSemantics(store) : [];
  $: issueCount = diagnostics.filter(d => d.severity === 'error' || d.severity === 'warning').length;

  $: shapesArr = model ? [...model.shapes.values()] : [];

  // Cross-tab links from the class detail pane.
  let selectedProperty = '';
  let focusedShape = '';
  let shapesEl: HTMLElement;

  function openProperty(iri: string) {
    // A filter that hides the property would leave the properties tab with
    // nothing selected, so clear it.
    if (view && !view.properties.some(p => p.iri === iri)) filter = emptyFilter();
    selectedProperty = iri;
    activeTab = 'properties';
  }

  async function openShape(iri: string) {
    focusedShape = iri;
    activeTab = 'shapes';
    await tick();
    const card = [...(shapesEl?.querySelectorAll<HTMLElement>('[data-shape-iri]') ?? [])]
      .find(el => el.dataset.shapeIri === iri);
    card?.scrollIntoView?.({ block: 'start' });
    card?.focus({ preventScroll: true });
  }

  // The term the page was linked with (see `initialTerm`).
  let openedTerm = '';
  let initialClass = '';
  $: if (model && initialTerm && initialTerm !== openedTerm) openTerm(initialTerm);
  function openTerm(iri: string) {
    openedTerm = iri;
    if (!model) return;
    if (model.classes.has(iri)) {
      // A filter that hides the class would leave it out of the tree.
      if (view && !view.classes.some(c => c.iri === iri)) filter = emptyFilter();
      activeTab = 'classes';
      initialClass = iri;
    } else if (model.properties.has(iri)) openProperty(iri);
    else if (model.shapes.has(iri)) openShape(iri);
  }
</script>

<div class="omv">
  {#if model}
    <OntologyInfoHeader {model} {store} {graphIri} {versionLabel} />
  {/if}

  <div class="omv-toolbar">
    <div class="omv-tabs">
      <button class="omv-tab" class:active={activeTab === 'classes'} on:click={() => (activeTab = 'classes')}>
        <Layers size={13} /> {$t('components.ontologyModelViewer.tabClasses')} <span class="count">{view?.classes.length ?? 0}</span>
      </button>
      <button class="omv-tab" class:active={activeTab === 'properties'} on:click={() => (activeTab = 'properties')}>
        <Puzzle size={13} /> {$t('components.ontologyModelViewer.tabProperties')} <span class="count">{view?.properties.length ?? 0}</span>
      </button>
      <button class="omv-tab" class:active={activeTab === 'axioms'} on:click={() => (activeTab = 'axioms')}>
        <GitBranch size={13} /> {$t('components.ontologyModelViewer.tabAxioms')}
      </button>
      <button class="omv-tab" class:active={activeTab === 'shapes'} on:click={() => (activeTab = 'shapes')}>
        <Shapes size={13} /> SHACL <span class="count">{shapesArr.length}</span>
      </button>
      <button class="omv-tab" class:active={activeTab === 'skos'} on:click={() => (activeTab = 'skos')}>
        <Tag size={13} /> SKOS <span class="count">{view?.concepts.length ?? 0}</span>
      </button>
      <button class="omv-tab" class:active={activeTab === 'namespaces'} on:click={() => (activeTab = 'namespaces')}>
        <Globe2 size={13} /> {$t('components.ontologyModelViewer.tabNamespaces')} <span class="count">{model ? model.namespaces.size : 0}</span>
      </button>
      <button class="omv-tab" class:active={activeTab === 'diagnostics'} on:click={() => (activeTab = 'diagnostics')}>
        <AlertTriangle size={13} /> {$t('components.ontologyModelViewer.tabDiagnostics')}
        {#if issueCount > 0}<span class="count warn">{issueCount}</span>{/if}
      </button>
    </div>
    <div class="omv-actions">
      <button class="btn btn-sm btn-ghost" on:click={viewInGraph} title={$t('components.ontologyModelViewer.visualizeTitle')}>
        <Network size={12} /> {$t('components.ontologyModelViewer.visualize')}
      </button>
      <button class="btn btn-sm btn-ghost" on:click={requestReload} disabled={loading} title={$t('components.ontologyModelViewer.reload')}>
        <RefreshCw size={12} /> {$t('components.ontologyModelViewer.reload')}
      </button>
    </div>
  </div>

  <FilterBar state={filter} onChange={(s) => (filter = s)} />

  {#if loading}
    <div class="omv-loading">{$t('components.ontologyModelViewer.loadingModel')}</div>
  {:else if error}
    <div class="omv-error">{error}</div>
  {:else if !model || !view}
    <div class="omv-empty">{$t('components.ontologyModelViewer.noGraphLoaded')}</div>
  {:else}
    {#if activeTab === 'classes'}
      <ClassAxiomPanel
        classes={view.classes}
        {model}
        onOpen={viewResource}
        onOpenProperty={openProperty}
        onOpenShape={openShape}
        resourceGraph={graphIri}
        initialSelected={initialClass}
        {profiles}
      />
    {:else if activeTab === 'properties' || activeTab === 'axioms'}
      <PropertyAxiomPanel properties={view.properties} onOpen={viewResource} bind:selectedIri={selectedProperty} />
      {#if activeTab === 'axioms'}
        <div class="ax-classes">
          <h3 class="ax-h">{$t('components.ontologyModelViewer.classAxioms')}</h3>
          <ClassAxiomPanel classes={view.classes} {model} onOpen={viewResource}
            onOpenProperty={openProperty} onOpenShape={openShape} resourceGraph={graphIri} />
        </div>
      {/if}
    {:else if activeTab === 'shapes'}
      {#if shapesArr.length === 0}
        <div class="omv-empty">{$t('components.ontologyModelViewer.noNodeShapes')}</div>
      {:else}
        <div class="shapes-list" bind:this={shapesEl}>
          {#each shapesArr as s}
            <div class="shape-card" class:focused={s.iri === focusedShape} data-shape-iri={s.iri} tabindex="-1">
              <div class="shape-head">
                <button class="linky" on:click={() => viewResource(s.iri)} title={s.iri}>
                  <strong>{shortenIRI(s.iri)}</strong>
                </button>
                <div class="shape-targets">
                  {#each s.targetClass as tc}<span class="target-chip">targetClass: {shortenIRI(tc)}</span>{/each}
                  {#each s.targetNode as tn}<span class="target-chip">targetNode: {shortenIRI(tn)}</span>{/each}
                  {#if s.implicitTarget}<span class="target-chip">{$t('components.ontologyModelViewer.implicitTarget')}</span>{/if}
                </div>
              </div>
              {#if s.properties.length > 0}
                <table class="omv-table sub">
                  <thead><tr><th>{$t('components.ontologyModelViewer.thPath')}</th><th>{$t('components.ontologyModelViewer.thCardinality')}</th><th>{$t('components.ontologyModelViewer.thDatatypeClass')}</th><th>{$t('components.ontologyModelViewer.thPattern')}</th></tr></thead>
                  <tbody>
                    {#each s.properties as pp}
                      <tr>
                        <td><code>{renderPath(pp.pathExpr ?? pp.path, shortenIRI)}</code>{#if pp.name}<span class="muted small"> — {pp.name}</span>{/if}</td>
                        <td class="mono small">{pp.minCount ?? '0'}…{pp.maxCount ?? '*'}</td>
                        <td>
                          {#if pp.datatype}<span class="chip">{shortenIRI(pp.datatype)}</span>{/if}
                          {#if pp.cls}<span class="chip">{shortenIRI(pp.cls)}</span>{/if}
                          {#if !pp.datatype && !pp.cls}<span class="muted small">—</span>{/if}
                        </td>
                        <td class="mono small">{pp.pattern || ''}</td>
                      </tr>
                    {/each}
                  </tbody>
                </table>
              {:else}
                <div class="muted small" style="padding:6px 10px">{$t('components.ontologyModelViewer.noPropertyDeclarations')}</div>
              {/if}
            </div>
          {/each}
        </div>
      {/if}
    {:else if activeTab === 'skos'}
      <SkosPanel concepts={view.concepts} {model} onOpen={viewResource} />
    {:else if activeTab === 'namespaces'}
      <NamespacePanel {model} onOpen={viewResource} />
    {:else if activeTab === 'diagnostics'}
      <DiagnosticsPanel issues={diagnostics} on:navigate={(e) => viewResource(e.detail.iri)} />
    {/if}
  {/if}
</div>

<style>
  .omv { display: flex; flex-direction: column; gap: 0.55rem; }
  .omv-toolbar { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: 0.5rem; }
  .omv-tabs { display: flex; gap: 0.25rem; padding: 0.3rem; border-radius: 12px; background: #f8fafc; border: 1px solid #e2e8f0; flex-wrap: wrap; }
  .omv-tab { display: inline-flex; align-items: center; gap: 0.35rem; padding: 0.35rem 0.7rem; border: none; background: transparent; border-radius: 8px; font-size: 0.8rem; color: #475569; cursor: pointer; }
  .omv-tab:hover { background: #e2e8f0; }
  .omv-tab.active { background: #1565c0; color: #fff; }
  .omv-tab .count { background: rgba(255,255,255,0.3); border-radius: 999px; padding: 0 0.4rem; font-size: 0.68rem; font-weight: 700; }
  .omv-tab:not(.active) .count { background: #e2e8f0; color: #475569; }
  .omv-tab .count.warn { background: #f59e0b; color: #fff; }
  .omv-actions { display: flex; gap: 0.35rem; }

  .omv-loading, .omv-empty { padding: 1rem; color: #64748b; font-size: 0.85rem; text-align: center; }
  .omv-error { padding: 0.75rem; color: #b91c1c; background: #fef2f2; border: 1px solid #fecaca; border-radius: 10px; font-size: 0.85rem; }

  .ax-classes { margin-top: 0.6rem; }
  .ax-h { font-size: 0.85rem; color: #475569; font-weight: 700; margin: 0.4rem 0 0.3rem; }

  .shapes-list { display: flex; flex-direction: column; gap: 0.75rem; }
  .shape-card { border: 1px solid #e2e8f0; border-radius: 12px; overflow: hidden; }
  .shape-card.focused { border-color: #8b5cf6; box-shadow: 0 0 0 2px rgba(139,92,246,0.25); }
  .shape-card:focus { outline: none; }
  .shape-head { display: flex; align-items: center; justify-content: space-between; gap: 0.5rem; padding: 0.55rem 0.75rem; background: #f8fafc; border-bottom: 1px solid #e2e8f0; flex-wrap: wrap; }
  .shape-targets { display: flex; gap: 0.3rem; flex-wrap: wrap; }
  .target-chip { font-size: 0.72rem; padding: 1px 8px; border-radius: 999px; background: #ede9fe; color: #6d28d9; border: 1px solid #ddd6fe; }
  .omv-table { width: 100%; border-collapse: collapse; font-size: 0.82rem; }
  .omv-table th { text-align: left; background: #f8fafc; padding: 0.45rem 0.65rem; border-bottom: 1px solid #e2e8f0; font-weight: 600; color: #475569; }
  .omv-table td { padding: 0.4rem 0.65rem; border-bottom: 1px solid #f1f5f9; vertical-align: top; }
  .omv-table.sub th { background: #fbfbfe; }
  .linky { background: none; border: none; cursor: pointer; color: #2563eb; padding: 0; text-align: left; }
  .linky:hover { text-decoration: underline; }
  .chip { display: inline-block; margin: 1px 2px 1px 0; padding: 1px 7px; border-radius: 999px; background: #eef5ff; color: #1565c0; border: 1px solid #bbdefb; font-size: 0.72rem; cursor: pointer; }


  .muted { color: #94a3b8; }
  .small { font-size: 0.75rem; }
  .mono { font-family: monospace; }

  :global(:is([data-theme="dark"], .dark)) .omv-tabs { background: var(--bg-soft); border-color: var(--line-strong); }
  :global(:is([data-theme="dark"], .dark)) .omv-tab:hover { background: rgba(255,255,255,0.06); }
  :global(:is([data-theme="dark"], .dark)) .omv-tab:not(.active) .count { background: rgba(255,255,255,0.1); color: var(--ink-400); }
  :global(:is([data-theme="dark"], .dark)) .omv-error { color: #fca5a5; background: rgba(220,38,38,0.12); border-color: rgba(220,38,38,0.35); }
  :global(:is([data-theme="dark"], .dark)) .shape-card { border-color: var(--line-strong); }
  :global(:is([data-theme="dark"], .dark)) .shape-head { background: var(--bg-soft); border-color: var(--line-strong); }
  :global(:is([data-theme="dark"], .dark)) .target-chip { background: rgba(139,92,246,0.2); color: #c4b5fd; border-color: rgba(139,92,246,0.35); }
  :global(:is([data-theme="dark"], .dark)) .omv-table th { background: var(--bg-soft); border-color: var(--line-strong); color: var(--ink-600); }
  :global(:is([data-theme="dark"], .dark)) .omv-table td { border-color: var(--line-soft); }
  :global(:is([data-theme="dark"], .dark)) .omv-table.sub th { background: var(--bg-soft); }
  :global(:is([data-theme="dark"], .dark)) .linky { color: #93c5fd; }
  :global(:is([data-theme="dark"], .dark)) .chip { background: rgba(59,130,246,0.18); color: #93c5fd; border-color: rgba(59,130,246,0.3); }
</style>
