<script lang="ts">
  import { onMount } from 'svelte';
  import { goto } from '$app/navigation';
  import { t } from 'svelte-i18n';

  onMount(() => {
    goto('/profile', { replaceState: true });
  });
</script>

<div class="text-center text-zinc-500 py-20">{$t('common.loading')}</div>
