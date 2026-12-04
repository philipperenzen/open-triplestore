<script lang="ts">
  import { t } from 'svelte-i18n';
  import { Layers, TriangleAlert } from 'lucide-svelte';
  import { shortenIRI } from '../../lib/rdf-utils';
  import { parseShapesGraph, serializeShapesGraph } from '../../lib/shaclModel';
  import AskMark from './AskMark.svelte';
  import {
    overlayOf, pathText, withCardinality,
    type OverlayEntry, type OverlayNote, type OverlayShape, type Profile, type ProfileBase,
  } from '../../lib/shaclProfiles';

  /**
   * A requirement profile shown for what it is: an overlay on its base. A
   * profile restates node shapes of the base by the same IRI and gives them
   * no target, so the shape builder would show loose shapes that select
   * nothing. Here each entry stands next to the base property it restricts:
   * the base's cardinality and type are read-only, the profile's cardinality
   * is the one thing to edit, and what does not line up with the base is
   * said on the row it concerns.
   */
  let {
    turtle,
    profile,
    onChange,
    loading = false,
  }: {
    /** The profile's Turtle as the editor holds it, saved or not. */
    turtle: string;
    /** What the profiles listing says of this graph, as of its last save. */
    profile: Profile;
    onChange: (_turtle: string) => void;
    loading?: boolean;
  } = $props();

  const graph = $derived(parseShapesGraph(turtle));
  const shapes = $derived(overlayOf(graph, profile));
  // Without a parse there is no model to write an edit into.
  const editable = $derived(graph.canRoundTrip && !loading);

  const curie = (iri: string) => shortenIRI(iri) || iri;
  const entryName = (e: OverlayEntry) =>
    e.label || (e.path ? pathText(e.path) : e.propertyShape ? curie(e.propertyShape) : '');

  function cardinality(b: ProfileBase): string {
    if (b.min == null && b.max == null) return '0..*';
    return `${b.min ?? 0}..${b.max ?? '*'}`;
  }

  function setCount(shape: OverlayShape, entry: OverlayEntry, which: 'min' | 'max', raw: string) {
    const text = raw.trim();
    const value = text === '' ? null : Number(text);
    if (value != null && (!Number.isFinite(value) || value < 0)) return;
    onChange(serializeShapesGraph(withCardinality(graph, shape.iri, entry.index, { [which]: value })));
  }
</script>

{#snippet note(n: OverlayNote)}
  <span class="po-warn" role="note" data-code={n.code}>
    <TriangleAlert size={12} />
    {#if n.code === 'shape_not_in_base'}
      {$t('components.profiles.overlay.shapeNotInBase')}
    {:else if n.code === 'no_resolvable_target'}
      {$t('components.profiles.overlay.noResolvableTarget')}
    {:else if n.code === 'path_not_in_base'}
      {$t('components.profiles.overlay.pathNotInBase')}
    {:else if n.code === 'min_count_below_base'}
      {$t('components.profiles.overlay.minBelowBase', { values: { profile: n.profile, base: n.base } })}
    {:else}
      {$t('components.profiles.overlay.maxAboveBase', { values: { profile: n.profile, base: n.base } })}
    {/if}
  </span>
{/snippet}

<div class="po">
  <div class="po-lead">
    <Layers size={15} />
    <p>
      <strong>{$t('components.profiles.overlay.lead')}</strong>
      {#if profile.profile_of.length > 0}
        {$t('components.profiles.overlay.onBase')}
        {#each profile.profile_of as b, i (b)}{i > 0 ? ', ' : ''}<code title={b}>{curie(b)}</code>{/each}.
      {/if}
      {$t('components.profiles.overlay.explain')}
    </p>
  </div>

  {#if graph.parseError}
    <p class="po-warn po-block" role="alert"><TriangleAlert size={12} /> {$t('components.profiles.overlay.parseError')}</p>
  {/if}

  {#if shapes.length === 0 && !graph.parseError && !loading}
    <p class="po-empty">{$t('components.profiles.overlay.empty')}</p>
  {/if}

  {#each shapes as shape (shape.iri)}
    <section class="po-shape" data-shape={shape.iri}>
      <header>
        <h4 title={shape.iri}>{shape.label || curie(shape.iri)}</h4>
        {#if shape.label}<code class="po-iri">{curie(shape.iri)}</code>{/if}
        <span class="po-about">
          {#if shape.classes.length > 0}
            {$t('components.profiles.overlay.about')}
            {#each shape.classes as c, i (c.class)}{i > 0 ? ', ' : ''}<span title={c.class}>{c.label || curie(c.class)}</span>{/each}
          {/if}
        </span>
      </header>
      {#each shape.notes as n (n.code)}
        <p class="po-block">{@render note(n)}</p>
      {/each}

      {#if shape.entries.length === 0}
        <p class="po-empty">{$t('components.profiles.overlay.noEntries')}</p>
      {:else}
        <div class="po-scroll">
          <table class="po-table">
            <thead>
              <tr>
                <th scope="col" rowspan="2">{$t('components.profiles.overlay.colProperty')}</th>
                <th scope="colgroup" colspan="2" class="po-group">{$t('components.profiles.overlay.groupBase')}</th>
                <th scope="colgroup" colspan="3" class="po-group po-own">{$t('components.profiles.overlay.groupProfile')}</th>
              </tr>
              <tr>
                <th scope="col">{$t('components.profiles.overlay.colCardinality')}</th>
                <th scope="col">{$t('components.profiles.overlay.colType')}</th>
                <th scope="col" class="po-own">{$t('components.profiles.overlay.colMin')}</th>
                <th scope="col" class="po-own">{$t('components.profiles.overlay.colMax')}</th>
                <th scope="col" class="po-own">{$t('components.profiles.overlay.colReads')}</th>
              </tr>
            </thead>
            <tbody>
              {#each shape.entries as e (e.index)}
                {@const name = entryName(e)}
                <tr data-path={e.path} class:po-flagged={e.notes.length > 0}>
                  <th scope="row">
                    <span class="po-prop" title={e.path || e.propertyShape || ''}>{name}</span>
                    {#if e.path && name !== pathText(e.path)}<code class="po-iri">{pathText(e.path)}</code>{/if}
                    {#if !e.path}<span class="po-muted">{$t('components.profiles.overlay.pathFromBase')}</span>{/if}
                  </th>
                  {#if e.base}
                    <td class="po-base po-mono">{cardinality(e.base)}</td>
                    <td class="po-base">
                      {#if e.base.datatype}<code title={e.base.datatype}>{curie(e.base.datatype)}</code>{/if}
                      {#if e.base.node_kind}<code title={e.base.node_kind}>{curie(e.base.node_kind)}</code>{/if}
                      {#if !e.base.datatype && !e.base.node_kind}<span class="po-muted">—</span>{/if}
                    </td>
                  {:else}
                    <td class="po-base po-muted" colspan="2">
                      {e.base === null
                        ? $t('components.profiles.overlay.notInBase')
                        : $t('components.profiles.overlay.baseUnknown')}
                    </td>
                  {/if}
                  <td class="po-own">
                    <input type="number" min="0" step="1" inputmode="numeric" class="po-count"
                      value={e.min ?? ''} disabled={!editable}
                      aria-label={$t('components.profiles.overlay.minFor', { values: { property: name } })}
                      onchange={(ev) => setCount(shape, e, 'min', ev.currentTarget.value)} />
                  </td>
                  <td class="po-own">
                    <input type="number" min="0" step="1" inputmode="numeric" class="po-count"
                      value={e.max ?? ''} disabled={!editable} placeholder="*"
                      aria-label={$t('components.profiles.overlay.maxFor', { values: { property: name } })}
                      onchange={(ev) => setCount(shape, e, 'max', ev.currentTarget.value)} />
                  </td>
                  <td class="po-own"><AskMark ask={(e.min ?? 0) >= 1 ? 'required' : 'optional'} words /></td>
                </tr>
                {#if e.notes.length > 0}
                  <tr class="po-notes">
                    <td colspan="6">
                      {#each e.notes as n (n.code)}{@render note(n)}{/each}
                    </td>
                  </tr>
                {/if}
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>
  {/each}
</div>

<style>
  .po { display: flex; flex-direction: column; gap: 0.8rem; padding: 0.2rem; }
  .po-lead { display: flex; gap: 0.5rem; align-items: flex-start; padding: 0.55rem 0.7rem; border-radius: 10px; background: var(--bg-accent-soft); color: var(--ink-700); font-size: 0.82rem; line-height: 1.45; }
  .po-lead :global(svg) { flex-shrink: 0; margin-top: 0.15rem; color: var(--brand-600); }
  .po-lead p { margin: 0; }
  .po-lead code, .po-iri { font-family: var(--font-mono); font-size: 0.72rem; color: var(--ink-500); }
  .po-shape { border: 1px solid var(--line-soft); border-radius: 10px; padding: 0.6rem 0.7rem; background: var(--bg-strong); }
  .po-shape header { display: flex; flex-wrap: wrap; align-items: baseline; gap: 0.5rem; margin-bottom: 0.4rem; }
  .po-shape h4 { margin: 0; font-size: 0.92rem; font-weight: 600; color: var(--ink-900); }
  .po-about { font-size: 0.78rem; color: var(--ink-600); }
  .po-scroll { overflow-x: auto; }
  .po-table { width: 100%; border-collapse: collapse; font-size: 0.8rem; }
  .po-table th { text-align: left; font-weight: 600; color: var(--ink-500); padding: 0.25rem 0.5rem; border-bottom: 1px solid var(--line-strong); vertical-align: bottom; }
  .po-table th:not(.po-own) { background: transparent; }
  .po-table tbody th { font-weight: 500; font-size: inherit; letter-spacing: normal; text-transform: none; color: var(--ink-900); background: transparent; border-bottom: 1px solid var(--line-soft); vertical-align: middle; }
  .po-table td { padding: 0.25rem 0.5rem; border-bottom: 1px solid var(--line-soft); color: var(--ink-900); vertical-align: middle; }
  .po-group { text-transform: uppercase; letter-spacing: 0.04em; font-size: 0.66rem; border-bottom: none; }
  .po-base { color: var(--ink-600); }
  .po-own { background: color-mix(in srgb, var(--brand-500) 7%, transparent); }
  .po-mono { font-family: var(--font-mono); font-size: 0.76rem; }
  .po-prop { display: block; }
  .po-iri { display: block; }
  .po-shape header .po-iri { display: inline; }
  .po-muted { color: var(--ink-400); font-size: 0.76rem; }
  /* The global rule for inputs is more specific than one class. */
  .po-table input.po-count { width: 4.2rem; padding: 0.2rem 0.35rem; font: inherit; font-size: 0.8rem; border-radius: 6px; border: 1px solid var(--line-strong); background: var(--bg-strong); color: var(--ink-900); }
  .po-table input.po-count:focus-visible { outline: 2px solid var(--brand-500); outline-offset: 1px; }
  .po-table input.po-count:disabled { opacity: 0.6; }
  .po-notes td { padding-top: 0; border-bottom: 1px solid var(--line-soft); }
  .po-flagged th, .po-flagged td { border-bottom: none; }
  .po-warn { display: inline-flex; align-items: flex-start; gap: 0.3rem; margin-right: 0.9rem; font-size: 0.76rem; color: #92400e; }
  .po-warn :global(svg) { flex-shrink: 0; margin-top: 0.12rem; }
  .po-block { margin: 0 0 0.35rem; }
  .po-empty { margin: 0; font-size: 0.8rem; color: var(--ink-500); }
  :global(:is([data-theme="dark"], .dark)) .po-warn { color: #fcd34d; }
</style>
