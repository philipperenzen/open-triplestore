<script lang="ts">
  import { t } from 'svelte-i18n';
  import { ShieldCheck, CornerDownRight, Check, X as XIcon, CircleAlert, Lock } from 'lucide-svelte';
  import { Link } from '../../lib/router/index.js';
  import { shortenIRI } from '../../lib/rdf-utils';
  import type { ValidationUnitRow } from '../../lib/validationReport';
  import { groupEffectiveShapes, profileName, unitOf, type Profile } from '../../lib/shaclProfiles';

  /** A shape graph record as the effective-shapes list gives it. */
  type ShapeGraph = { id: string; name: string; graph_iri: string; status?: string | null };

  /**
   * The shape graphs that apply to a dataset, with each requirement profile
   * under the base it restates instead of beside it, and with the result the
   * last validation run gave each of them. A profile is validated together
   * with its base, so its result is its own: "nothing was checked" is shown
   * as that, never as a pass.
   */
  let {
    shapes,
    boundIds,
    profiles,
    units = [],
    datasetId,
  }: {
    shapes: ShapeGraph[];
    /** The shape graphs bound to the dataset itself; the others come from its graphs. */
    boundIds: Set<string>;
    profiles: Profile[];
    /** The units of the report on screen, if there is one. */
    units?: ValidationUnitRow[] | null;
    datasetId: string;
  } = $props();

  const entries = $derived(groupEffectiveShapes(shapes, profiles));
</script>

{#snippet origin(s: ShapeGraph)}
  {#if boundIds.has(s.id)}
    <span class="es-badge es-dataset" title={$t('pages.datasetDetail.boundDirectlyTitle')}>{$t('pages.datasetDetail.datasetBadge')}</span>
  {:else}
    <span class="es-badge es-inherited" title={$t('pages.datasetDetail.inheritedFromGraphTitle')}>{$t('pages.datasetDetail.inheritedFromGraph')}</span>
  {/if}
  {#if s.status}<span class="es-badge es-status-{s.status}">{s.status}</span>{/if}
{/snippet}

{#snippet outcome(u: ValidationUnitRow | null)}
  {#if u}
    <span class="es-outcome es-{u.outcome}" data-outcome={u.outcome} title={u.note || undefined}>
      {#if u.outcome === 'conforms'}
        <Check size={12} /> {$t('components.profiles.effective.conforms')}
      {:else if u.outcome === 'does_not_conform'}
        <XIcon size={12} /> {$t('components.profiles.effective.doesNotConform', { values: { count: u.results_count } })}
      {:else if u.outcome === 'nothing_checked'}
        <CircleAlert size={12} /> {$t('components.profiles.effective.nothingChecked')}
      {:else}
        <Lock size={12} /> {$t('components.profiles.effective.withheld')}
      {/if}
    </span>
  {/if}
{/snippet}

<ul class="es-list">
  {#each entries as e, i (e.kind === 'graph' ? e.shape.id : `base:${i}`)}
    <li class="es-group">
      <div class="es-item">
        <ShieldCheck size={12} class="text-[var(--brand-500)]" />
        {#if e.kind === 'graph'}
          <Link to={`/shacl/shapes/${e.shape.id}`} class="es-name">{e.shape.name}</Link>
          {@render origin(e.shape)}
          {#if e.profiles.length > 0}<span class="es-badge es-base">{$t('components.profiles.effective.base')}</span>{/if}
          {@render outcome(unitOf(units, e.shape.graph_iri))}
        {:else if e.graphs.length > 0}
          <span class="es-plain" title={e.graphs.join('\n')}>{e.graphs.map((g) => shortenIRI(g) || g).join(', ')}</span>
          <span class="es-badge es-base">{$t('components.profiles.effective.base')}</span>
          <span class="es-badge es-elsewhere" title={$t('components.profiles.effective.elsewhereTitle')}>{$t('components.profiles.effective.elsewhere')}</span>
          {@render outcome(unitOf(units, e.graphs[0]))}
        {:else}
          <span class="es-plain es-muted">{$t('components.profiles.effective.baseWithheld')}</span>
        {/if}
      </div>
      {#if e.profiles.length > 0}
        <ul class="es-profiles" aria-label={$t('components.profiles.effective.profilesOn')}>
          {#each e.profiles as p (p.profile.graph_iri)}
            <li class="es-item" data-profile={p.profile.graph_iri}>
              <CornerDownRight size={12} class="es-turn" />
              {#if p.shape}
                <Link to={`/shacl/shapes/${p.shape.id}?dataset=${encodeURIComponent(datasetId)}`} class="es-name">{p.shape.name}</Link>
                {#if p.profile.title && p.profile.title !== p.shape.name}<span class="es-muted">{p.profile.title}</span>{/if}
              {:else}
                <span class="es-plain" title={p.profile.graph_iri}>{profileName(p.profile)}</span>
              {/if}
              <span class="es-badge es-profile">{$t('components.profiles.effective.profile')}</span>
              {#if p.shape}
                {@render origin(p.shape)}
              {:else if p.profile.source === 'model'}
                <span class="es-badge es-elsewhere" title={$t('components.profiles.effective.fromModelTitle')}>{$t('components.profiles.effective.fromModel')}</span>
              {/if}
              {@render outcome(unitOf(units, p.profile.graph_iri))}
            </li>
          {/each}
        </ul>
      {/if}
    </li>
  {/each}
</ul>

<style>
  .es-list { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 0.3rem; }
  .es-item { display: flex; flex-wrap: wrap; align-items: center; gap: 0.4rem; font-size: 0.8rem; }
  .es-profiles { list-style: none; margin: 0.25rem 0 0.15rem 0.45rem; padding: 0 0 0 0.6rem; border-left: 1px solid var(--line-strong); display: flex; flex-direction: column; gap: 0.25rem; }
  :global(.es-name) { font-weight: 600; color: var(--brand-600, #4f46e5); text-decoration: none; }
  :global(.es-name:hover) { text-decoration: underline; }
  :global(.es-turn) { color: var(--ink-400); }
  .es-plain { font-weight: 600; color: var(--ink-700); }
  .es-muted { font-weight: 400; color: var(--ink-500); }
  .es-badge { font-size: 0.62rem; padding: 0.05rem 0.35rem; border-radius: 4px; text-transform: capitalize; }
  .es-dataset { background: #e0e7ff; color: #3730a3; }
  .es-inherited { background: #dcfce7; color: #166534; }
  .es-status-draft { background: #f3f4f6; color: #6b7280; }
  .es-status-staged { background: #fef3c7; color: #92400e; }
  .es-status-published { background: #dcfce7; color: #166534; }
  .es-status-deprecated { background: #fee2e2; color: #991b1b; }
  .es-base { background: var(--bg-strong); color: var(--ink-600); border: 1px solid var(--line-strong); }
  .es-profile { background: var(--violet-100, #ede9fe); color: #6d28d9; }
  .es-elsewhere { background: var(--bg-strong); color: var(--ink-500); border: 1px dashed var(--line-strong); text-transform: none; }
  .es-outcome { display: inline-flex; align-items: center; gap: 0.25rem; font-size: 0.7rem; font-weight: 600; padding: 0.05rem 0.4rem; border-radius: 999px; margin-left: auto; }
  .es-conforms { background: var(--success-100, #d1fae5); color: #047857; }
  .es-does_not_conform { background: var(--danger-100, #fee2e2); color: #b91c1c; }
  .es-nothing_checked, .es-withheld { background: var(--warning-100, #fef3c7); color: #92400e; }

  :global(:is([data-theme="dark"], .dark)) .es-dataset { background: rgba(99, 102, 241, 0.2); color: #c7d2fe; }
  :global(:is([data-theme="dark"], .dark)) .es-inherited,
  :global(:is([data-theme="dark"], .dark)) .es-status-published { background: rgba(16, 185, 129, 0.18); color: #6ee7b7; }
  :global(:is([data-theme="dark"], .dark)) .es-status-draft { background: rgba(255, 255, 255, 0.08); color: var(--ink-600); }
  :global(:is([data-theme="dark"], .dark)) .es-status-staged { background: rgba(245, 158, 11, 0.18); color: #fcd34d; }
  :global(:is([data-theme="dark"], .dark)) .es-status-deprecated { background: rgba(220, 38, 38, 0.18); color: #fca5a5; }
  :global(:is([data-theme="dark"], .dark)) .es-profile { background: rgba(139, 92, 246, 0.2); color: #c4b5fd; }
  :global(:is([data-theme="dark"], .dark)) .es-conforms { color: #6ee7b7; }
  :global(:is([data-theme="dark"], .dark)) .es-does_not_conform { color: #fca5a5; }
  :global(:is([data-theme="dark"], .dark)) .es-nothing_checked,
  :global(:is([data-theme="dark"], .dark)) .es-withheld { color: #fcd34d; }
</style>
