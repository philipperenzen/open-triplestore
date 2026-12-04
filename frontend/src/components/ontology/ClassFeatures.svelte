<script lang="ts">
  // Attributes, relations and shape constraints of the selected class. A
  // property is listed once, in the table its kind belongs to, with the facts
  // from rdfs:domain/range and from SHACL merged into that one row; the badges
  // say where each row comes from.
  import type { SchemaModel } from '../../lib/ontology/schema-model';
  import type { ClassDetails, FeatureRow } from '../../lib/ontology/class-details';
  import { renderPath } from '../../lib/shaclModel';
  import { shortenIRI } from '../../lib/rdf-utils';
  import { t } from 'svelte-i18n';
  import { TriangleAlert } from 'lucide-svelte';
  import AskMark from '../profiles/AskMark.svelte';
  import AskLegend from '../profiles/AskLegend.svelte';
  import {
    asksOf, isPathExpression, pathText, profileName, samePath,
    type Ask, type AskedPath, type Profile,
  } from '../../lib/shaclProfiles';

  export let model: SchemaModel;
  export let details: ClassDetails;
  export let classIri: string;
  export let onSelectClass: (_iri: string) => void = () => {};
  export let onOpenProperty: (_iri: string) => void = () => {};
  export let onOpenShape: (_iri: string) => void = () => {};
  export let onOpen: (_iri: string) => void = () => {};
  /**
   * The requirement profiles in scope. Each gets a column that marks, per
   * property, whether the profile requires it, finds it relevant or does not
   * ask for it. None: the tables are as they always were.
   */
  export let profiles: Profile[] = [];
  /** The profile the pane is filtered to (its graph IRI): only what it asks. */
  export let pickedProfile: string = '';

  // Inherited groups stay open while the whole pane fits on a screen or so.
  const OPEN_INHERITED_UP_TO = 12;

  type Group = { origin: string; rows: FeatureRow[] };
  function groups(rows: FeatureRow[]): Group[] {
    const out: Group[] = [];
    for (const r of rows) {
      const last = out[out.length - 1];
      if (last && last.origin === r.origin) last.rows.push(r);
      else out.push({ origin: r.origin, rows: [r] });
    }
    return out;
  }

  // ── Requirement profiles ────────────────────────────────────────────────
  type Asks = Map<string, AskedPath>;
  /** A path the profiles ask for that no table of the class shows. */
  type ExtraPath = { path: string; label: string | null; inBase: boolean };

  $: columns = profiles.filter(p => !p.withheld);
  // A shape on a class holds for its subclasses, so the class is read with
  // the classes it inherits from.
  $: lineage = [classIri, ...details.ancestors];
  $: asks = columns.map(p => asksOf(p, lineage)) as Asks[];
  $: pickedAt = columns.findIndex(p => p.graph_iri === pickedProfile);
  $: only = pickedAt >= 0 ? asks[pickedAt] : null;

  const pathKey = (pc: { prop: { pathExpr?: unknown; path: string } }) =>
    renderPath((pc.prop.pathExpr ?? pc.prop.path) as any, iri => `<${iri}>`);
  /** What the profile at `i` asks of a predicate, or of a path expression. */
  function askAt(all: Asks[], i: number, path: string, expression = false): Ask {
    const a = expression
      ? [...all[i].values()].find(x => isPathExpression(x.path) && samePath(x.path, path))
      : all[i].get(path);
    return a ? a.ask : 'none';
  }

  $: attributes = only ? details.attributes.filter(r => only.has(r.iri)) : details.attributes;
  $: outgoing = only ? details.outgoing.filter(r => only.has(r.iri)) : details.outgoing;
  $: pathConstraints = only
    ? details.pathConstraints.filter(pc => askAt([only], 0, pathKey(pc), true) !== 'none')
    : details.pathConstraints;

  // What a profile asks for and no table shows: the class does not have it.
  $: extras = extraPaths(only ? [only] : asks, details);
  function extraPaths(all: Asks[], d: ClassDetails): ExtraPath[] {
    const shown = new Set([...d.attributes, ...d.outgoing].map(r => r.iri));
    const expressions = d.pathConstraints.map(pathKey);
    const out = new Map<string, ExtraPath>();
    for (const m of all) {
      for (const a of m.values()) {
        const there = isPathExpression(a.path)
          ? expressions.some(e => samePath(e, a.path))
          : shown.has(a.path);
        if (there) continue;
        const seen = out.get(a.path);
        if (seen) seen.inBase = seen.inBase || a.inBase;
        else out.set(a.path, { path: a.path, label: a.label, inBase: a.inBase });
      }
    }
    return [...out.values()].sort((x, y) => (x.label || x.path).localeCompare(y.label || y.path));
  }

  $: attrGroups = groups(attributes);
  $: outGroups = groups(outgoing);
  $: inheritedCount = [...details.attributes, ...details.outgoing].filter(r => r.origin !== classIri).length;
  $: openInherited = inheritedCount <= OPEN_INHERITED_UP_TO;

  const curie = (iri: string) => shortenIRI(iri);
  const classLabel = (iri: string) => model.classes.get(iri)?.label || curie(iri);
  const shapeLabel = (iri: string) => model.shapes.get(iri)?.label || curie(iri);

  function cardinality(r: { minCount?: string; maxCount?: string }): string {
    if (r.minCount == null && r.maxCount == null) return '';
    return `${r.minCount ?? '0'}..${r.maxCount ?? '*'}`;
  }

  function openProp(r: { iri: string; propKind: unknown }) {
    // Only declared properties have a row in the properties tab.
    if (r.propKind) onOpenProperty(r.iri); else onOpen(r.iri);
  }
</script>

{#snippet classRef(iri: string)}
  {#if model.classes.has(iri)}
    <button type="button" class="link" title={iri}
      aria-label={$t('components.classAxiomPanel.selectClass', { values: { cls: classLabel(iri) } })}
      on:click={() => onSelectClass(iri)}>{classLabel(iri)}</button>
  {:else}
    <code class="dt" title={iri}>{curie(iri)}</code>
  {/if}
{/snippet}

{#snippet propRef(r: { iri: string; label: string; propKind: unknown; name?: string })}
  <button type="button" class="link prop" title={r.propKind ? $t('components.classAxiomPanel.openInProperties') : r.iri}
    on:click={() => openProp(r)}>{r.label || r.name || curie(r.iri)}</button>
  <code class="curie">{curie(r.iri)}</code>
{/snippet}

{#snippet sources(r: FeatureRow)}
  {#if r.declared}
    <span class="badge declared" title={$t('components.classAxiomPanel.badgeDeclaredTitle')}>{$t('components.classAxiomPanel.badgeDeclared')}</span>
  {/if}
  {#if r.viaUnion}
    <span class="badge union" title={$t('components.classAxiomPanel.badgeUnionTitle')}>{$t('components.classAxiomPanel.badgeUnion')}</span>
  {/if}
  {#each r.shapes as s}
    <button type="button" class="badge shape" title={$t('components.classAxiomPanel.openInShacl')} on:click={() => onOpenShape(s)}>
      {$t('components.classAxiomPanel.badgeShape')}: {shapeLabel(s)}
    </button>
  {/each}
{/snippet}

{#snippet facets(r: FeatureRow)}
  {#each r.targets as tgt}<span class="tgt">{@render classRef(tgt)}</span>{/each}
  {#if r.nodeKind}<code class="dt">{curie(r.nodeKind)}</code>{/if}
  {#if r.inCount != null}<span class="facet">{$t('components.classAxiomPanel.inValues', { values: { count: r.inCount } })}</span>{/if}
  {#if r.pattern}<code class="facet pattern" title={r.pattern}>/{r.pattern}/</code>{/if}
  {#if !r.targets.length && !r.nodeKind && r.inCount == null && !r.pattern}<span class="muted">—</span>{/if}
{/snippet}

{#snippet cardCell(r: FeatureRow)}
  <span class="mono">{cardinality(r)}</span>
  {#if r.functional}<span class="badge fn" title={$t('components.classAxiomPanel.functionalTitle')}>{$t('components.classAxiomPanel.functional')}</span>{/if}
{/snippet}

{#snippet featureTable(rows: FeatureRow[], relation: boolean)}
  <table class="cf-table">
    <thead><tr>
      <th scope="col">{relation ? $t('components.classAxiomPanel.colRelation') : $t('components.classAxiomPanel.colAttribute')}</th>
      <th scope="col">{relation ? $t('components.classAxiomPanel.colTarget') : $t('components.classAxiomPanel.colType')}</th>
      <th scope="col">{$t('components.classAxiomPanel.colCardinality')}</th>
      <th scope="col">{$t('components.classAxiomPanel.colSource')}</th>
      {@render profileHeads()}
    </tr></thead>
    <tbody>
      {#each rows as r (r.iri)}
        <tr data-prop={r.iri}>
          <td>{@render propRef(r)}</td>
          <td>{#if relation}→ {/if}{@render facets(r)}</td>
          <td>{@render cardCell(r)}</td>
          <td>{@render sources(r)}</td>
          {@render profileCells(asks, r.iri, false)}
        </tr>
      {/each}
    </tbody>
  </table>
{/snippet}

{#snippet profileHeads()}
  {#each columns as p (p.graph_iri)}
    <th scope="col" class="pf" class:picked={p.graph_iri === pickedProfile} title={p.graph_iri}>
      <span class="pf-name">{profileName(p)}</span>
    </th>
  {/each}
{/snippet}

{#snippet profileCells(all: Asks[], path: string, expression: boolean)}
  {#each columns as p, i (p.graph_iri)}
    <td class="pf" class:picked={p.graph_iri === pickedProfile} data-profile={p.graph_iri}>
      <AskMark ask={askAt(all, i, path, expression)} />
    </td>
  {/each}
{/snippet}

{#snippet grouped(gs: Group[], relation: boolean)}
  {#each gs as g (g.origin)}
    {#if g.origin === classIri}
      {@render featureTable(g.rows, relation)}
    {:else}
      <details class="inherited" open={openInherited}>
        <summary>
          {$t('components.classAxiomPanel.inheritedFrom', { values: { cls: classLabel(g.origin), count: g.rows.length } })}
        </summary>
        {@render featureTable(g.rows, relation)}
      </details>
    {/if}
  {/each}
{/snippet}

{#if only && attributes.length + outgoing.length + pathConstraints.length + extras.length === 0}
  <p class="cf-note">{$t('components.profiles.classPanel.asksNothing')}</p>
{/if}

{#if attributes.length}
  <section class="cf">
    <h4>{$t('components.classAxiomPanel.attributes')} <span class="n">{attributes.length}</span></h4>
    {@render grouped(attrGroups, false)}
    {#if columns.length}<AskLegend />{/if}
  </section>
{/if}

{#if outgoing.length || (!only && details.incoming.length)}
  <section class="cf">
    <h4>{$t('components.classAxiomPanel.relations')} <span class="n">{outgoing.length + (only ? 0 : details.incoming.length)}</span></h4>
    {#if outgoing.length}
      <h5>{$t('components.classAxiomPanel.outgoing')}</h5>
      {@render grouped(outGroups, true)}
      {#if columns.length && !attributes.length}<AskLegend />{/if}
    {/if}
    {#if !only && details.incoming.length}
      <h5>{$t('components.classAxiomPanel.incoming')}</h5>
      <table class="cf-table">
        <thead><tr>
          <th scope="col">{$t('components.classAxiomPanel.colSourceClass')}</th>
          <th scope="col">{$t('components.classAxiomPanel.colRelation')}</th>
          <th scope="col">{$t('components.classAxiomPanel.colSource')}</th>
        </tr></thead>
        <tbody>
          {#each details.incoming as r (r.iri)}
            <tr data-prop={r.iri}>
              <td>
                {#each r.sources as s}<span class="tgt">{@render classRef(s)}</span>{/each}
                {#if !r.sources.length}<span class="muted">{$t('components.classAxiomPanel.anyClass')}</span>{/if}
              </td>
              <td>← {@render propRef(r)}</td>
              <td>
                {#if r.declared}<span class="badge declared" title={$t('components.classAxiomPanel.badgeDeclaredTitle')}>{$t('components.classAxiomPanel.badgeDeclared')}</span>{/if}
                {#each r.shapes as s}
                  <button type="button" class="badge shape" title={$t('components.classAxiomPanel.openInShacl')} on:click={() => onOpenShape(s)}>
                    {$t('components.classAxiomPanel.badgeShape')}: {shapeLabel(s)}
                  </button>
                {/each}
                {#if r.origin !== classIri}
                  <span class="badge inh">{$t('components.classAxiomPanel.inheritedBadge', { values: { cls: classLabel(r.origin) } })}</span>
                {/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    {/if}
  </section>
{/if}

{#if details.shapes.length}
  <section class="cf">
    <h4>{$t('components.classAxiomPanel.shapes')} <span class="n">{details.shapes.length}</span></h4>
    <ul class="cf-list">
      {#each details.shapes as s (s.iri)}
        <li>
          <button type="button" class="link" title={$t('components.classAxiomPanel.openInShacl')} on:click={() => onOpenShape(s.iri)}>{s.label || curie(s.iri)}</button>
          <span class="muted">
            {s.implicit ? $t('components.classAxiomPanel.shapeImplicit') : $t('components.classAxiomPanel.shapeTargets', { values: { cls: classLabel(s.origin) } })}
            · {$t('components.classAxiomPanel.shapePropertyCount', { values: { count: s.propertyCount } })}
          </span>
          {#if s.origin !== classIri}<span class="badge inh">{$t('components.classAxiomPanel.inheritedBadge', { values: { cls: classLabel(s.origin) } })}</span>{/if}
        </li>
      {/each}
    </ul>
    {#if pathConstraints.length}
      <h5>{$t('components.classAxiomPanel.pathConstraints')}</h5>
      <table class="cf-table">
        <thead><tr>
          <th scope="col">{$t('components.classAxiomPanel.colPath')}</th>
          <th scope="col">{$t('components.classAxiomPanel.colType')}</th>
          <th scope="col">{$t('components.classAxiomPanel.colCardinality')}</th>
          <th scope="col">{$t('components.classAxiomPanel.colSource')}</th>
          {@render profileHeads()}
        </tr></thead>
        <tbody>
          {#each pathConstraints as pc}
            <tr>
              <td><code>{renderPath(pc.prop.pathExpr ?? pc.prop.path, curie)}</code>{#if pc.prop.name}<span class="muted"> — {pc.prop.name}</span>{/if}</td>
              <td>
                {#if pc.prop.datatype}<code class="dt">{curie(pc.prop.datatype)}</code>{/if}
                {#if pc.prop.cls}<span class="tgt">{@render classRef(pc.prop.cls)}</span>{/if}
                {#if pc.prop.nodeKind}<code class="dt">{curie(pc.prop.nodeKind)}</code>{/if}
                {#if pc.prop.inCount != null}<span class="facet">{$t('components.classAxiomPanel.inValues', { values: { count: pc.prop.inCount } })}</span>{/if}
                {#if pc.prop.pattern}<code class="facet pattern">/{pc.prop.pattern}/</code>{/if}
              </td>
              <td class="mono">{cardinality(pc.prop)}</td>
              <td>
                <button type="button" class="badge shape" title={$t('components.classAxiomPanel.openInShacl')} on:click={() => onOpenShape(pc.shape)}>
                  {$t('components.classAxiomPanel.badgeShape')}: {shapeLabel(pc.shape)}
                </button>
              </td>
              {@render profileCells(asks, pathKey(pc), true)}
            </tr>
          {/each}
        </tbody>
      </table>
    {/if}
  </section>
{/if}

{#if extras.length}
  <section class="cf" data-testid="profile-extras">
    <h4>{$t('components.profiles.classPanel.alsoAsked')} <span class="n">{extras.length}</span></h4>
    <table class="cf-table">
      <thead><tr>
        <th scope="col">{$t('components.classAxiomPanel.colPath')}</th>
        {@render profileHeads()}
      </tr></thead>
      <tbody>
        {#each extras as x (x.path)}
          <tr data-prop={x.path}>
            <td>
              <span class="link-like" title={x.path}>{x.label || pathText(x.path)}</span>
              {#if x.label}<code class="curie">{pathText(x.path)}</code>{/if}
              {#if !x.inBase}
                <span class="cf-warn" role="note">
                  <TriangleAlert size={12} /> {$t('components.profiles.classPanel.notOnClass')}
                </span>
              {/if}
            </td>
            {@render profileCells(asks, x.path, isPathExpression(x.path))}
          </tr>
        {/each}
      </tbody>
    </table>
  </section>
{/if}

<style>
  .cf { border: 1px solid #f1f5f9; border-radius: 8px; padding: 0.4rem 0.55rem; background: #fbfdff; margin-top: 0.5rem; }
  .cf h4 { font-size: 0.78rem; font-weight: 700; color: #475569; margin: 0 0 0.25rem 0; }
  .cf h5 { font-size: 0.72rem; font-weight: 700; color: #64748b; margin: 0.35rem 0 0.15rem; text-transform: uppercase; letter-spacing: 0.03em; }
  .n { background: #e2e8f0; color: #475569; border-radius: 999px; padding: 0 0.4rem; font-size: 0.66rem; }
  .cf-table { width: 100%; border-collapse: collapse; font-size: 0.78rem; }
  .cf-table th { text-align: left; font-weight: 600; color: #64748b; padding: 0.2rem 0.35rem; border-bottom: 1px solid #e2e8f0; }
  .cf-table td { padding: 0.22rem 0.35rem; border-bottom: 1px solid #f1f5f9; vertical-align: top; color: #1e293b; }
  .cf-list { list-style: none; margin: 0; padding: 0; }
  .cf-list li { font-size: 0.8rem; padding: 0.1rem 0; }
  .inherited { margin: 0.25rem 0; }
  .inherited summary { cursor: pointer; font-size: 0.74rem; color: #6d28d9; font-weight: 600; padding: 0.1rem 0; }
  .link { background: none; border: none; color: #2563eb; cursor: pointer; padding: 0; font: inherit; text-align: left; }
  .link:hover { text-decoration: underline; }
  .link.prop { font-weight: 500; }
  .curie { display: block; font-size: 0.68rem; color: #94a3b8; }
  .dt { font-size: 0.72rem; color: #0f766e; }
  .tgt + .tgt::before { content: ', '; color: #94a3b8; }
  .facet { font-size: 0.7rem; color: #475569; margin-left: 0.25rem; }
  .pattern { word-break: break-all; }
  .mono { font-family: 'JetBrains Mono', monospace; font-size: 0.74rem; }
  .muted { color: #94a3b8; font-size: 0.74rem; }
  .badge { display: inline-block; font-size: 0.64rem; font-weight: 600; padding: 0 6px; border-radius: 999px;
    margin: 1px 2px 1px 0; border: 1px solid transparent; font-family: inherit; line-height: 1.5; }
  .badge.declared { background: #dcfce7; color: #15803d; }
  .badge.union { background: #f1f5f9; color: #475569; }
  .badge.shape { background: #ede9fe; color: #6d28d9; border-color: #ddd6fe; cursor: pointer; }
  .badge.shape:hover { text-decoration: underline; }
  .badge.fn { background: #ecfeff; color: #0e7490; }
  .badge.inh { background: #fef3c7; color: #92400e; }
  /* One narrow column per requirement profile. */
  .cf-table th.pf, .cf-table td.pf { text-align: center; vertical-align: middle; padding-left: 0.2rem; padding-right: 0.2rem; }
  .cf-table th.pf { max-width: 6.5rem; }
  .pf-name { display: block; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-size: 0.7rem; }
  .cf-table .pf.picked { background: color-mix(in srgb, var(--brand-500) 10%, transparent); }
  .cf-note { margin: 0.5rem 0 0; font-size: 0.78rem; color: var(--ink-500); }
  .link-like { font-weight: 500; }
  .cf-warn { display: flex; align-items: center; gap: 0.3rem; margin-top: 0.15rem; font-size: 0.72rem; color: #92400e; }
  :global(:is([data-theme="dark"], .dark)) .cf-warn { color: #fcd34d; }

  :global(:is([data-theme="dark"], .dark)) .cf { background: var(--bg-soft); border-color: var(--line-soft); }
  :global(:is([data-theme="dark"], .dark)) .cf h4,
  :global(:is([data-theme="dark"], .dark)) .cf h5,
  :global(:is([data-theme="dark"], .dark)) .cf-table th { color: var(--ink-600); }
  :global(:is([data-theme="dark"], .dark)) .cf-table td { color: var(--ink-900); border-color: var(--line-soft); }
  :global(:is([data-theme="dark"], .dark)) .cf-table th { border-color: var(--line-strong); }
  :global(:is([data-theme="dark"], .dark)) .n { background: rgba(255,255,255,0.1); color: var(--ink-400); }
  :global(:is([data-theme="dark"], .dark)) .link { color: #93c5fd; }
  :global(:is([data-theme="dark"], .dark)) .dt { color: #5eead4; }
  :global(:is([data-theme="dark"], .dark)) .inherited summary { color: #c4b5fd; }
  :global(:is([data-theme="dark"], .dark)) .badge.declared { background: rgba(16,185,129,0.18); color: #6ee7b7; }
  :global(:is([data-theme="dark"], .dark)) .badge.union { background: rgba(255,255,255,0.06); color: var(--ink-400); }
  :global(:is([data-theme="dark"], .dark)) .badge.shape { background: rgba(139,92,246,0.2); color: #c4b5fd; border-color: rgba(139,92,246,0.35); }
  :global(:is([data-theme="dark"], .dark)) .badge.fn { background: rgba(34,211,238,0.18); color: #67e8f9; }
  :global(:is([data-theme="dark"], .dark)) .badge.inh { background: rgba(245,158,11,0.18); color: #fcd34d; }
</style>
