<!-- ConfirmModal with its cancel event forwarded to a callback, for
     dialogFocusComponents.test.ts. -->
<script>
  import ConfirmModal from '../../../components/ConfirmModal.svelte';

  export let onCancel = () => {};
  export let loading = false;
</script>

<ConfirmModal title="Delete it?" {loading} on:cancel={onCancel} />
