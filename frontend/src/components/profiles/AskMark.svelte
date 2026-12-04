<script lang="ts">
  import { t } from 'svelte-i18n';
  import type { Ask } from '../../lib/shaclProfiles';

  /**
   * What a profile asks of one property: required, optional (relevant, not
   * required) or not asked. The shape of the mark says it, not only its
   * colour; the word is always there for a screen reader and, with `words`,
   * for everyone.
   */
  let { ask, words = false }: { ask: Ask; words?: boolean } = $props();

  const label = $derived(
    ask === 'required'
      ? $t('components.profiles.ask.required')
      : ask === 'optional'
        ? $t('components.profiles.ask.optional')
        : $t('components.profiles.ask.none'),
  );
</script>

<span class="ask ask-{ask}" class:words title={words ? undefined : label} data-ask={ask}>
  <span class="glyph" aria-hidden="true"></span>
  <span class={words ? 'word' : 'sr-only'}>{label}</span>
</span>

<style>
  .ask { display: inline-flex; align-items: center; gap: 0.35rem; font-size: 0.78rem; color: var(--ink-600); white-space: nowrap; }
  .glyph { width: 0.62rem; height: 0.62rem; border-radius: 999px; box-sizing: border-box; flex-shrink: 0; }
  .ask-required .glyph { background: var(--brand-600); border: 2px solid var(--brand-600); }
  .ask-optional .glyph { background: transparent; border: 2px solid var(--brand-600); }
  .ask-none .glyph { width: 0.55rem; height: 0; border-radius: 0; border-top: 2px solid var(--ink-300); }
  .ask-required { color: var(--ink-900); font-weight: 600; }
  .ask-none { color: var(--ink-400); }
  .sr-only { position: absolute; width: 1px; height: 1px; padding: 0; margin: -1px; overflow: hidden; clip: rect(0, 0, 0, 0); white-space: nowrap; border: 0; }
</style>
