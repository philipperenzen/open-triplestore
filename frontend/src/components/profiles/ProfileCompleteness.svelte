<script lang="ts">
  import { untrack } from 'svelte';
  import { t } from 'svelte-i18n';
  import { ChevronRight, ChevronDown, Loader2, CircleAlert } from 'lucide-svelte';
  import { Link } from '../../lib/router/index.js';
  import { shortenIRI } from '../../lib/rdf-utils';
  import { getProfileCompleteness } from '../../lib/api.js';
  import AskMark from './AskMark.svelte';
  import {
    askOfProperty, filledShare, pathName, percent, profileName, requiredShare,
    type Completeness, type CompletenessClass, type CompletenessProperty, type MissingItem, type Profile,
  } from '../../lib/shaclProfiles';

  /**
   * How complete a dataset is for each of its requirement profiles: per
   * profile a bar per class (the share of required values that are there),
   * opening to the properties, and from a property to the instances that
   * miss it. The triple browser has no filter for "lacks a property", so a
   * row lists those instances here, each linking to the triple browser on
   * that instance.
   *
   * These are counts, not a validation run: they say whether a value is
   * there, not whether it is valid.
   */
  let {
    datasetId,
    profiles,
    load = getProfileCompleteness,
  }: {
    datasetId: string;
    profiles: Profile[];
    /** Injected in tests. */
    load?: typeof getProfileCompleteness;
  } = $props();

  const PAGE = 20;

  type Counted = { loading: boolean; error: string; data: Completeness | null };
  let counted = $state<Record<string, Counted>>({});
  /** Open classes, by `profile|shape|class`. */
  let open = $state<Record<string, boolean>>({});

  type Listing = { loading: boolean; error: string; total: number; offset: number; items: MissingItem[] };
  /** The instance list on screen, by `profile|shape|class|path`. One at a time per row. */
  let listings = $state<Record<string, Listing>>({});

  const listed = $derived(profiles.filter((p) => !p.withheld));

  // One count per profile, one after the other: each is a scan of the data.
  $effect(() => {
    const list = listed;
    const dataset = datasetId;
    const ctl = new AbortController();
    untrack(() => {
      counted = Object.fromEntries(list.map((p) => [p.graph_iri, { loading: true, error: '', data: null }]));
      listings = {};
    });
    (async () => {
      for (const p of list) {
        try {
          const data = await load(dataset, p.graph_iri, { limit: 0, signal: ctl.signal });
          if (ctl.signal.aborted) return;
          counted[p.graph_iri] = { loading: false, error: '', data };
        } catch (e: any) {
          if (ctl.signal.aborted) return;
          counted[p.graph_iri] = { loading: false, error: e?.message || String(e), data: null };
        }
      }
    })();
    return () => ctl.abort();
  });

  const classKey = (profile: string, c: CompletenessClass) => `${profile}|${c.shape}|${c.class ?? ''}`;
  const className = (c: CompletenessClass) => c.label || shortenIRI(c.class ?? c.shape) || (c.class ?? c.shape);
  const missingCount = (c: CompletenessClass, p: CompletenessProperty) =>
    c.instances != null && p.filled != null ? Math.max(0, c.instances - p.filled) : 0;

  async function showMissing(profile: string, c: CompletenessClass, p: CompletenessProperty, offset = 0) {
    const key = `${classKey(profile, c)}|${p.path}`;
    listings[key] = { loading: true, error: '', total: listings[key]?.total ?? 0, offset, items: listings[key]?.items ?? [] };
    try {
      const page = await load(datasetId, profile, { class: c.class ?? undefined, path: p.path, limit: PAGE, offset });
      listings[key] = { loading: false, error: '', total: page.missing.total, offset: page.missing.offset, items: page.missing.items };
    } catch (e: any) {
      listings[key] = { loading: false, error: e?.message || String(e), total: 0, offset, items: [] };
    }
  }

  function hideMissing(profile: string, c: CompletenessClass, p: CompletenessProperty) {
    const next = { ...listings };
    delete next[`${classKey(profile, c)}|${p.path}`];
    listings = next;
  }

  const browseTo = (instance: string) =>
    `/browse?subject=${encodeURIComponent(instance)}&dataset=${encodeURIComponent(datasetId)}`;
</script>

{#snippet bar(share: number | null, label: string)}
  {#if share != null}
    <span class="pc-bar" role="img" aria-label={label}>
      <span class="pc-fill" class:full={share >= 1} style:width="{percent(share)}%"></span>
    </span>
    <span class="pc-pct">{percent(share)}%</span>
  {/if}
{/snippet}

<div class="pc">
  {#each listed as profile (profile.graph_iri)}
    {@const c = counted[profile.graph_iri]}
    <section class="pc-profile" data-profile={profile.graph_iri}>
      <h4 title={profile.graph_iri}>{profileName(profile)}</h4>
      {#if !c || c.loading}
        <p class="pc-note"><Loader2 size={12} class="animate-spin" /> {$t('system.loading')}</p>
      {:else if c.error}
        <p class="pc-note pc-error" role="alert"><CircleAlert size={12} /> {c.error}</p>
      {:else if c.data}
        {#if c.data.partial}
          <p class="pc-note">{$t('components.profiles.completeness.partial')}</p>
        {/if}
        {#if c.data.classes.length === 0}
          <p class="pc-note">{$t('components.profiles.completeness.noClasses')}</p>
        {/if}
        <ul class="pc-classes">
          {#each c.data.classes as cls (classKey(profile.graph_iri, cls))}
            {@const key = classKey(profile.graph_iri, cls)}
            {@const share = requiredShare(cls)}
            {@const panel = `pc-${key.replace(/[^A-Za-z0-9]+/g, '-')}`}
            <li class="pc-class">
              <button type="button" class="pc-row" aria-expanded={!!open[key]} aria-controls={panel}
                onclick={() => (open[key] = !open[key])}>
                {#if open[key]}<ChevronDown size={13} />{:else}<ChevronRight size={13} />{/if}
                <span class="pc-name" title={cls.class ?? cls.shape}>{className(cls)}</span>
                {#if cls.instances == null}
                  <span class="pc-count">{$t('components.profiles.completeness.notCounted')}</span>
                {:else if cls.instances === 0}
                  <span class="pc-count">{$t('components.profiles.completeness.noInstances')}</span>
                {:else}
                  {@render bar(share, $t('components.profiles.completeness.shareLabel', { values: { percent: share == null ? 0 : percent(share) } }))}
                  <span class="pc-count">
                    {#if share == null}
                      {$t('components.profiles.completeness.nothingRequired', { values: { count: cls.instances } })}
                    {:else}
                      {$t('components.profiles.completeness.completeOf', { values: { complete: cls.complete ?? 0, count: cls.instances } })}
                    {/if}
                  </span>
                {/if}
              </button>
              {#if open[key]}
                <div class="pc-detail" id={panel}>
                  <table class="pc-table">
                    <thead><tr>
                      <th scope="col">{$t('components.profiles.completeness.colProperty')}</th>
                      <th scope="col">{$t('components.profiles.completeness.colAsk')}</th>
                      <th scope="col">{$t('components.profiles.completeness.colFilled')}</th>
                      <th scope="col">{$t('components.profiles.completeness.colMissing')}</th>
                    </tr></thead>
                    <tbody>
                      {#each cls.properties as p (p.path)}
                        {@const gap = p.required ? missingCount(cls, p) : 0}
                        {@const lkey = `${key}|${p.path}`}
                        {@const listing = listings[lkey]}
                        <tr data-path={p.path}>
                          <td><span title={p.path}>{pathName(p)}</span></td>
                          <td><AskMark ask={askOfProperty(p)} words /></td>
                          <td class="pc-filled">
                            {#if p.filled == null || cls.instances == null}
                              <span class="pc-muted">{$t('components.profiles.completeness.notCounted')}</span>
                            {:else}
                              {@render bar(filledShare(cls, p), $t('components.profiles.completeness.filledLabel', { values: { filled: p.filled, count: cls.instances } }))}
                              <span class="pc-muted">{$t('components.profiles.completeness.filledOf', { values: { filled: p.filled, count: cls.instances } })}</span>
                            {/if}
                          </td>
                          <td>
                            {#if gap > 0}
                              <button type="button" class="pc-link" aria-expanded={!!listing}
                                onclick={() => (listing ? hideMissing(profile.graph_iri, cls, p) : showMissing(profile.graph_iri, cls, p))}>
                                {listing
                                  ? $t('components.profiles.completeness.hideMissing')
                                  : $t('components.profiles.completeness.showMissing', { values: { count: gap } })}
                              </button>
                            {:else if p.required && cls.instances}
                              <span class="pc-muted">{$t('components.profiles.completeness.noneMissing')}</span>
                            {:else}
                              <span class="pc-muted">—</span>
                            {/if}
                          </td>
                        </tr>
                        {#if listing}
                          <tr class="pc-listing">
                            <td colspan="4">
                              {#if listing.loading && listing.items.length === 0}
                                <span class="pc-note"><Loader2 size={12} class="animate-spin" /> {$t('system.loading')}</span>
                              {:else if listing.error}
                                <span class="pc-note pc-error" role="alert"><CircleAlert size={12} /> {listing.error}</span>
                              {:else}
                                <p class="pc-listing-head">
                                  {$t('components.profiles.completeness.missingHead', { values: { property: pathName(p), from: listing.total === 0 ? 0 : listing.offset + 1, to: listing.offset + listing.items.length, total: listing.total } })}
                                </p>
                                <ul class="pc-instances">
                                  {#each listing.items as item (item.instance)}
                                    <li>
                                      {#if item.instance.startsWith('_:')}
                                        <code>{item.instance}</code>
                                      {:else}
                                        <Link to={browseTo(item.instance)} class="pc-instance" title={item.instance}>{shortenIRI(item.instance) || item.instance}</Link>
                                      {/if}
                                    </li>
                                  {/each}
                                </ul>
                                {#if listing.total > PAGE}
                                  <div class="pc-pager">
                                    <button type="button" class="pc-link" disabled={listing.offset === 0 || listing.loading}
                                      onclick={() => showMissing(profile.graph_iri, cls, p, Math.max(0, listing.offset - PAGE))}>
                                      {$t('components.profiles.completeness.previous')}
                                    </button>
                                    <button type="button" class="pc-link" disabled={listing.offset + listing.items.length >= listing.total || listing.loading}
                                      onclick={() => showMissing(profile.graph_iri, cls, p, listing.offset + PAGE)}>
                                      {$t('components.profiles.completeness.next')}
                                    </button>
                                  </div>
                                {/if}
                              {/if}
                            </td>
                          </tr>
                        {/if}
                      {/each}
                    </tbody>
                  </table>
                </div>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
    </section>
  {/each}
  {#each profiles.filter((p) => p.withheld) as profile (profile.graph_iri)}
    <section class="pc-profile" data-profile={profile.graph_iri}>
      <h4 title={profile.graph_iri}>{profileName(profile)}</h4>
      <p class="pc-note">{$t('components.profiles.completeness.withheld')}</p>
    </section>
  {/each}
</div>

<style>
  .pc { display: flex; flex-direction: column; gap: 0.9rem; }
  .pc-profile h4 { margin: 0 0 0.3rem; font-size: 0.88rem; font-weight: 600; color: var(--ink-900); }
  .pc-note { display: inline-flex; align-items: center; gap: 0.35rem; margin: 0 0 0.3rem; font-size: 0.78rem; color: var(--ink-500); }
  .pc-error { color: var(--danger-500); }
  .pc-classes { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 0.2rem; }
  .pc-row { width: 100%; display: grid; grid-template-columns: auto minmax(7rem, 14rem) minmax(5rem, 1fr) 3rem minmax(9rem, auto); align-items: center; gap: 0.5rem; padding: 0.3rem 0.45rem; border: 1px solid transparent; border-radius: 8px; background: transparent; color: var(--ink-900); font: inherit; font-size: 0.82rem; text-align: left; cursor: pointer; }
  .pc-row:hover { background: var(--bg-soft); }
  .pc-row:focus-visible, .pc-link:focus-visible { outline: 2px solid var(--brand-500); outline-offset: 1px; }
  .pc-name { font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .pc-count { font-size: 0.74rem; color: var(--ink-500); text-align: right; grid-column: -2 / -1; }
  .pc-bar { display: inline-block; height: 0.5rem; min-width: 4rem; border-radius: 999px; background: var(--line-strong); overflow: hidden; vertical-align: middle; }
  .pc-row .pc-bar { display: block; width: 100%; }
  .pc-fill { display: block; height: 100%; background: var(--brand-500); border-radius: 999px; }
  .pc-fill.full { background: var(--success-500); }
  .pc-pct { font-size: 0.74rem; font-variant-numeric: tabular-nums; color: var(--ink-700); text-align: right; }
  .pc-detail { margin: 0.15rem 0 0.5rem 1.3rem; padding: 0.35rem 0.5rem; border: 1px solid var(--line-soft); border-radius: 8px; background: var(--bg-soft); overflow-x: auto; }
  .pc-table { width: 100%; border-collapse: collapse; font-size: 0.78rem; }
  .pc-table th { text-align: left; font-weight: 600; color: var(--ink-500); padding: 0.2rem 0.4rem; border-bottom: 1px solid var(--line-strong); }
  .pc-table td { padding: 0.25rem 0.4rem; border-bottom: 1px solid var(--line-soft); color: var(--ink-900); vertical-align: middle; }
  .pc-filled { white-space: nowrap; }
  .pc-filled .pc-bar { width: 5rem; margin-right: 0.3rem; }
  .pc-filled .pc-pct { margin-right: 0.4rem; }
  .pc-muted { color: var(--ink-500); font-size: 0.74rem; }
  .pc-link { background: none; border: none; padding: 0; font: inherit; color: var(--brand-600); cursor: pointer; text-align: left; }
  .pc-link:hover:not(:disabled) { text-decoration: underline; }
  .pc-link:disabled { color: var(--ink-400); cursor: default; }
  .pc-listing td { background: var(--bg-strong); }
  .pc-listing-head { margin: 0 0 0.25rem; font-size: 0.74rem; color: var(--ink-600); }
  .pc-instances { list-style: none; margin: 0; padding: 0; display: grid; grid-template-columns: repeat(auto-fill, minmax(14rem, 1fr)); gap: 0.15rem 0.8rem; }
  .pc-instances li { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  :global(.pc-instance) { color: var(--brand-600); text-decoration: none; font-family: var(--font-mono); font-size: 0.74rem; }
  :global(.pc-instance:hover) { text-decoration: underline; }
  .pc-pager { display: flex; gap: 1rem; margin-top: 0.35rem; font-size: 0.76rem; }

  @media (max-width: 640px) {
    .pc-row { grid-template-columns: auto 1fr 3rem; }
    .pc-row .pc-bar { grid-column: 2 / 3; }
    .pc-count { grid-column: 2 / -1; text-align: left; }
  }
</style>
