<script lang="ts">
  import AskMark from './AskMark.svelte';

  /** The three marks with their words, for under a table that shows only the marks. */
</script>

<p class="legend">
  <AskMark ask="required" words />
  <AskMark ask="optional" words />
  <AskMark ask="none" words />
</p>

<style>
  .legend { display: flex; flex-wrap: wrap; gap: 0.3rem 0.9rem; margin: 0.35rem 0 0; font-size: 0.72rem; }
</style>
