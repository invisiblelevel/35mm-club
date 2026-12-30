<script lang="ts">
  import { t } from 'svelte-i18n';
  import { AlertTriangle } from 'lucide-svelte';

  interface Props {
    message: string;
    onRetry?: () => void;
  }

  let { message, onRetry }: Props = $props();
</script>

<div class="bg-surface border border-red-900/60 rounded-xl p-8 md:p-12 text-center" role="alert">
  <AlertTriangle size={40} class="mx-auto text-red-400 mb-3" />
  <h2 class="font-display text-lg md:text-xl font-semibold mb-2">{$t('common.error_title')}</h2>
  <pre class="text-xs md:text-sm text-red-200/80 whitespace-pre-wrap break-words max-w-xl mx-auto mb-5">{message}</pre>
  {#if onRetry}
    <button
      type="button"
      onclick={onRetry}
      class="inline-flex items-center gap-2 px-5 py-2.5 bg-gradient-to-b from-gold to-gold-dark hover:brightness-110 active:scale-[0.98] text-ink font-medium rounded-lg transition-all"
    >
      {$t('common.retry')}
    </button>
  {/if}
</div>
