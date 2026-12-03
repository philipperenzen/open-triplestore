<script>
  import { t } from 'svelte-i18n';
  import { CircleAlert } from 'lucide-svelte';
  import { uncheckedProfiles } from '../lib/validationReport.js';
  import { shortenIRI } from '../lib/rdf-utils.js';

  /**
   * Names the requirement profiles of a validation report that checked
   * nothing (their shapes selected no node) or were not run (their base is
   * not the caller's to read). Without it such a profile reads as one the
   * data meets. Renders nothing for a report without such a profile.
   * @type {{ report: import('../lib/validationReport.js').ValidationReport }}
   */
  let { report } = $props();
  const profiles = $derived(report ? uncheckedProfiles(report) : []);
</script>

{#if profiles.length > 0}
  <ul class="unchecked-profiles" role="note">
    {#each profiles as u (u.shapes_graph)}
      <li>
        <CircleAlert size={14} />
        <span>
          <strong title={u.shapes_graph}>{u.title || shortenIRI(u.shapes_graph)}</strong>:
          {u.outcome === 'withheld'
            ? $t('components.uncheckedProfilesNote.withheld')
            : $t('components.uncheckedProfilesNote.nothingChecked')}
        </span>
      </li>
    {/each}
  </ul>
{/if}

<style>
  .unchecked-profiles { list-style: none; margin: 0.5rem 0; padding: 0; display: flex; flex-direction: column; gap: 0.3rem; }
  .unchecked-profiles li { display: flex; align-items: flex-start; gap: 0.45rem; padding: 0.45rem 0.7rem; border-radius: 8px; font-size: 0.8rem; line-height: 1.4; background: #fef3c7; color: #92400e; }
  .unchecked-profiles :global(svg) { flex-shrink: 0; margin-top: 0.1rem; }
  :global(:is([data-theme="dark"], .dark)) .unchecked-profiles li { background: rgba(217, 119, 6, 0.18); color: #fcd34d; }
</style>
