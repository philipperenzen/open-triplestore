<script lang="ts">
  import { t } from 'svelte-i18n';
  import { profileName, type Profile } from '../../lib/shaclProfiles';

  /**
   * Pick one requirement profile, or none. A native select: it is reachable
   * and operable from the keyboard as it stands.
   */
  let {
    profiles,
    value = '',
    onChange,
    id = 'profile-picker',
    label = '',
    none = '',
  }: {
    profiles: Profile[];
    /** The graph IRI of the picked profile; empty for none. */
    value?: string;
    onChange: (_graphIri: string) => void;
    id?: string;
    label?: string;
    /** The wording of the "no profile" choice. */
    none?: string;
  } = $props();
</script>

<div class="picker">
  <label for={id}>{label || $t('components.profiles.picker.label')}</label>
  <select {id} {value} onchange={(e) => onChange((e.currentTarget as HTMLSelectElement).value)}>
    <option value="">{none || $t('components.profiles.picker.none')}</option>
    {#each profiles as p (p.graph_iri)}
      <option value={p.graph_iri} disabled={p.withheld}>{profileName(p)}{p.version ? ` (${p.version})` : ''}</option>
    {/each}
  </select>
</div>

<style>
  .picker { display: flex; align-items: center; gap: 0.45rem; flex-wrap: wrap; font-size: 0.78rem; }
  label { color: var(--ink-600); font-weight: 600; }
  select { font: inherit; padding: 0.2rem 0.45rem; border-radius: 6px; border: 1px solid var(--line-strong); background: var(--bg-strong); color: var(--ink-900); max-width: 100%; }
  select:focus-visible { outline: 2px solid var(--brand-500); outline-offset: 1px; }
</style>
