<script lang="ts">
  import { onDestroy } from 'svelte';
  import { t, locale } from 'svelte-i18n';
  import { invoke } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';
  import { open } from '@tauri-apps/plugin-dialog';
  import { readTextFile } from '@tauri-apps/plugin-fs';
  import { Upload, Loader2, CheckCircle2, AlertTriangle, RefreshCw } from 'lucide-svelte';
  import { settings } from '$lib/settings.svelte';
  import type { ImportPreview, ImportProgress, ImportReport, ImportRow } from '$lib/list-import';

  const PREVIEW_LIMIT = 6;
  const UNMATCHED_LIMIT = 8;
  const KNOWN_SOURCES = ['letterboxd', 'imdb', 'trakt', 'kinopoisk', 'anilist', 'myanimelist', 'generic'];

  let preview = $state<ImportPreview | null>(null);
  let report = $state<ImportReport | null>(null);
  let fileLabel = $state('');
  let reading = $state(false);
  let importing = $state(false);
  let error = $state('');
  let progress = $state<ImportProgress>({ done: 0, total: 0, current: '' });
  let unlisten: (() => void) | null = null;
  let destroyed = false;

  const previewRows = $derived<ImportRow[]>(preview ? preview.rows.slice(0, PREVIEW_LIMIT) : []);
  const statusChips = $derived.by(() => {
    if (!preview) return [] as { key: string; count: number }[];
    const c = preview.counts;
    return [
      { key: 'status.watching', count: c.watching },
      { key: 'status.completed', count: c.completed },
      { key: 'status.planned', count: c.planned },
      { key: 'status.on_hold', count: c.on_hold },
      { key: 'status.dropped', count: c.dropped }
    ].filter((chip) => chip.count > 0);
  });
  const notFoundCount = $derived(report ? Math.max(0, report.unmatched.length - report.failed) : 0);
  const shownUnmatched = $derived(report ? report.unmatched.slice(0, UNMATCHED_LIMIT) : []);
  const moreUnmatched = $derived(report ? Math.max(0, report.unmatched.length - UNMATCHED_LIMIT) : 0);
  const progressPct = $derived(
    progress.total > 0 ? Math.min(100, Math.round((progress.done / progress.total) * 100)) : 0
  );

  function typeLabel(type: string): string {
    if (type === 'movie') return $t('list_import.type_movie');
    if (type === 'tv') return $t('list_import.type_tv');
    if (type === 'anime') return $t('list_import.type_anime');
    return type;
  }

  function statusLabel(status: string | null): string {
    if (!status) return '—';
    return $t(`status.${status}`);
  }

  function sourceLabel(source: string): string {
    const token = KNOWN_SOURCES.includes(source) ? source : 'generic';
    return $t(`list_import.source_${token}`);
  }

  function formatRating(rating: number | null): string {
    if (rating == null) return '—';
    return Number.isInteger(rating) ? String(rating) : rating.toFixed(1).replace(/\.0$/, '');
  }

  function errText(e: unknown): string {
    if (typeof e === 'string') return e;
    if (e instanceof Error) return e.message;
    return String(e);
  }

  function stopListening() {
    if (unlisten) {
      unlisten();
      unlisten = null;
    }
  }

  onDestroy(() => {
    destroyed = true;
    stopListening();
  });

  async function chooseFile() {
    if (reading || importing) return;
    let selected: string | string[] | null = null;
    try {
      selected = await open({
        multiple: false,
        directory: false,
        filters: [{ name: $t('list_import.file_filter'), extensions: ['csv', 'tsv', 'xml', 'json'] }]
      });
    } catch (e) {
      error = $t('list_import.error_read', { values: { error: errText(e) } });
      return;
    }
    if (!selected) return;
    const path = typeof selected === 'string' ? selected : selected[0];
    if (!path) return;

    reading = true;
    error = '';
    preview = null;
    report = null;
    try {
      const content = await readTextFile(path);
      const fileName = path.split(/[\\/]/).pop() || path;
      const result = await invoke<ImportPreview>('import_list_preview', { fileName, content });
      preview = result;
      fileLabel = fileName;
      progress = { done: 0, total: result.total, current: '' };
    } catch (e) {
      error = $t('list_import.error_read', { values: { error: errText(e) } });
    } finally {
      reading = false;
    }
  }

  async function runImport() {
    if (!preview || importing || preview.total === 0) return;
    const rows = preview.rows;
    const total = rows.length;
    importing = true;
    report = null;
    error = '';
    progress = { done: 0, total, current: '' };
    stopListening();
    try {
      // Subscribe before invoking so no early progress events are missed.
      const off = await listen<ImportProgress>('list-import:progress', (event) => {
        if (event.payload && event.payload.total === total) {
          progress = event.payload;
        }
      });
      if (destroyed) {
        off();
        return;
      }
      unlisten = off;
      const result = await invoke<ImportReport>('import_list_apply', {
        rows,
        locale: $locale,
        apiKey: settings.tmdbKey || null
      });
      report = result;
      progress = { done: total, total, current: '' };
      window.dispatchEvent(new CustomEvent('35mm-data-changed'));
    } catch (e) {
      error = $t('list_import.error_apply', { values: { error: errText(e) } });
      // No success report and no data-changed event when the import failed.
    } finally {
      stopListening();
      importing = false;
    }
  }
</script>

<section class="bg-surface border border-border rounded-xl p-4 md:p-6">
  <h2 class="font-display text-base md:text-lg font-semibold mb-1 flex items-center gap-2">
    <Upload size={18} class="text-gold" />
    {$t('list_import.title')}
  </h2>
  <p class="text-xs md:text-sm text-zinc-400 mb-4">{$t('list_import.subtitle')}</p>

  <div class="rounded-lg bg-ink-light border border-border p-3 mb-4">
    <div class="text-[11px] uppercase tracking-wide text-zinc-500 mb-1">{$t('list_import.supported_title')}</div>
    <p class="text-xs text-zinc-300 leading-relaxed">{$t('list_import.supported_list')}</p>
    <p class="text-[11px] text-zinc-500 mt-1.5 leading-relaxed">{$t('list_import.supported_hint')}</p>
  </div>

  {#if !preview && !reading}
    <button
      onclick={chooseFile}
      disabled={reading || importing}
      class="w-full flex items-center justify-center gap-2 px-4 py-3 bg-gradient-to-b from-gold to-gold-dark hover:brightness-110 active:scale-[0.98] text-ink font-semibold rounded-lg text-sm md:text-base transition-all disabled:opacity-50 disabled:cursor-wait"
    >
      <Upload size={18} />
      {$t('list_import.button')}
    </button>
  {/if}

  {#if reading}
    <div class="flex items-center justify-center gap-2 px-4 py-3 text-sm text-zinc-400">
      <Loader2 size={18} class="animate-spin" />
      {$t('list_import.button_busy')}
    </div>
  {/if}

  {#if error}
    <div class="mt-3 p-3 rounded-lg bg-red-950/50 border border-red-800 text-sm text-red-200 break-words" role="alert">
      {error}
    </div>
  {/if}

  {#if preview}
    <div class="rounded-lg border border-border bg-ink-light p-3 md:p-4">
      <div class="text-sm text-zinc-200 font-medium break-words">
        {$t('list_import.detected', {
          values: { source: sourceLabel(preview.source), format: preview.format }
        })}
      </div>
      {#if fileLabel}
        <div class="text-[11px] text-zinc-500 font-mono truncate mt-0.5" title={fileLabel}>{fileLabel}</div>
      {/if}
      <div class="mt-2 flex flex-wrap gap-2 text-xs">
        <span class="px-2 py-0.5 rounded bg-surface border border-border text-zinc-300">
          {$t('list_import.count_movie', { values: { count: preview.counts.movie } })}
        </span>
        <span class="px-2 py-0.5 rounded bg-surface border border-border text-zinc-300">
          {$t('list_import.count_tv', { values: { count: preview.counts.tv } })}
        </span>
        <span class="px-2 py-0.5 rounded bg-surface border border-border text-zinc-300">
          {$t('list_import.count_anime', { values: { count: preview.counts.anime } })}
        </span>
      </div>
      {#if statusChips.length > 0}
        <div class="mt-2 flex flex-wrap gap-x-3 gap-y-0.5 text-xs text-zinc-400">
          {#each statusChips as chip (chip.key)}
            <span>{$t(chip.key)}: {chip.count}</span>
          {/each}
        </div>
      {/if}
      {#if preview.warnings.length > 0}
        <div class="mt-3 rounded-md bg-amber-950/30 border border-amber-800/60 p-2 text-xs text-amber-200">
          <div class="font-medium mb-1 flex items-center gap-1">
            <AlertTriangle size={12} />
            {$t('list_import.warnings')}
          </div>
          <ul class="list-disc pl-4 space-y-0.5">
            {#each preview.warnings as warning}
              <li class="break-words">{warning}</li>
            {/each}
          </ul>
        </div>
      {/if}
    </div>

    {#if preview.total === 0}
      <div class="mt-4 p-3 rounded-lg bg-amber-950/30 border border-amber-800/60 text-sm text-amber-200">
        {$t('list_import.empty')}
      </div>
    {:else if !report}
      <div class="mt-4">
        <div class="text-xs uppercase tracking-wide text-zinc-500 mb-2">{$t('list_import.preview_title')}</div>
        <div class="overflow-x-auto rounded-lg border border-border">
          <table class="w-full text-left text-xs">
            <thead class="bg-ink-light text-zinc-500">
              <tr>
                <th class="px-2.5 py-2 font-medium">{$t('list_import.col_title')}</th>
                <th class="px-2.5 py-2 font-medium">{$t('list_import.col_year')}</th>
                <th class="px-2.5 py-2 font-medium">{$t('list_import.col_type')}</th>
                <th class="px-2.5 py-2 font-medium">{$t('list_import.col_status')}</th>
                <th class="px-2.5 py-2 font-medium text-right">{$t('list_import.col_rating')}</th>
              </tr>
            </thead>
            <tbody>
              {#each previewRows as r (r.row_index + '-' + r.title)}
                <tr class="border-t border-border/60">
                  <td class="px-2.5 py-2 text-zinc-200 max-w-[16rem] truncate" title={r.title}>{r.title}</td>
                  <td class="px-2.5 py-2 text-zinc-400 whitespace-nowrap">{r.year ?? '—'}</td>
                  <td class="px-2.5 py-2 text-zinc-400 whitespace-nowrap">{typeLabel(r.media_type)}</td>
                  <td class="px-2.5 py-2 text-zinc-400 whitespace-nowrap">{statusLabel(r.status)}</td>
                  <td class="px-2.5 py-2 text-zinc-300 text-right whitespace-nowrap">{formatRating(r.rating)}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
        {#if preview.total > PREVIEW_LIMIT}
          <div class="text-[11px] text-zinc-500 mt-1.5">
            {$t('list_import.preview_more', { values: { count: preview.total - PREVIEW_LIMIT } })}
          </div>
        {/if}

        <p class="text-[11px] text-zinc-500 mt-3 leading-relaxed">{$t('list_import.network_hint')}</p>

        <div class="mt-3 flex flex-col sm:flex-row gap-2">
          <button
            onclick={runImport}
            disabled={importing}
            class="flex-1 flex items-center justify-center gap-2 px-4 py-2.5 bg-gradient-to-b from-gold to-gold-dark hover:brightness-110 active:scale-[0.98] text-ink font-semibold rounded-lg text-sm transition-all disabled:opacity-50 disabled:cursor-wait"
          >
            {#if importing}
              <Loader2 size={16} class="animate-spin" />
              {$t('list_import.importing')}
            {:else}
              <Upload size={16} />
              {$t('list_import.import_button', { values: { count: preview.total } })}
            {/if}
          </button>
          <button
            onclick={chooseFile}
            disabled={importing}
            class="px-4 py-2.5 rounded-lg bg-ink-light border border-border text-zinc-300 hover:border-gold hover:text-gold text-sm transition-all active:scale-[0.98] disabled:opacity-50"
          >
            {$t('list_import.change_file')}
          </button>
        </div>

        {#if importing}
          <div class="mt-3">
            <div class="flex items-center justify-between text-xs text-zinc-400 mb-1">
              <span>{$t('list_import.progress_label', { values: { done: progress.done, total: progress.total } })}</span>
              <span>{progressPct}%</span>
            </div>
            <div class="h-2 rounded-full bg-ink-light border border-border overflow-hidden">
              <div class="h-full bg-gradient-to-r from-gold to-gold-dark transition-all" style="width: {progressPct}%"></div>
            </div>
            {#if progress.current}
              <div class="text-[11px] text-zinc-500 mt-1 truncate">
                {$t('list_import.import_current', { values: { title: progress.current } })}
              </div>
            {/if}
          </div>
        {/if}
      </div>
    {/if}

    {#if report}
      <div class="mt-4">
        <div class="p-3 md:p-4 rounded-lg bg-emerald-950/30 border border-emerald-800/60">
          <div class="flex items-center gap-2 text-emerald-200 font-medium text-sm mb-3">
            <CheckCircle2 size={16} />
            {$t('list_import.report_title')}
          </div>
          <div class="grid grid-cols-2 sm:grid-cols-5 gap-2 text-center">
            <div class="rounded-lg bg-surface/60 border border-border p-2">
              <div class="text-lg font-semibold text-emerald-300">{report.added}</div>
              <div class="text-[11px] text-zinc-400">{$t('list_import.report_added')}</div>
            </div>
            <div class="rounded-lg bg-surface/60 border border-border p-2">
              <div class="text-lg font-semibold text-sky-300">{report.updated}</div>
              <div class="text-[11px] text-zinc-400">{$t('list_import.report_updated')}</div>
            </div>
            <div class="rounded-lg bg-surface/60 border border-border p-2">
              <div class="text-lg font-semibold text-zinc-300">{report.skipped}</div>
              <div class="text-[11px] text-zinc-400">{$t('list_import.report_skipped')}</div>
            </div>
            <div class="rounded-lg bg-surface/60 border border-border p-2">
              <div class="text-lg font-semibold text-amber-300">{notFoundCount}</div>
              <div class="text-[11px] text-zinc-400">{$t('list_import.report_not_found')}</div>
            </div>
            <div class="rounded-lg bg-surface/60 border border-border p-2">
              <div class="text-lg font-semibold text-red-300">{report.failed}</div>
              <div class="text-[11px] text-zinc-400">{$t('list_import.report_failed')}</div>
            </div>
          </div>
          {#if report.achievements_unlocked > 0}
            <div class="mt-3 text-xs text-gold">
              {$t('list_import.report_achievements', { values: { count: report.achievements_unlocked } })}
            </div>
          {/if}
          <p class="mt-2 text-[11px] text-zinc-500 leading-relaxed">{$t('list_import.report_note')}</p>
        </div>

        {#if report.unmatched.length > 0}
          <div class="mt-3 rounded-lg border border-border bg-ink-light p-3">
            <div class="text-xs uppercase tracking-wide text-zinc-500 mb-2">
              {$t('list_import.unmatched_title')} ({report.unmatched.length})
            </div>
            <ul class="space-y-1.5">
              {#each shownUnmatched as u (u.media_type + '|' + u.title + '|' + (u.year ?? '') + '|' + u.reason)}
                <li class="text-xs text-zinc-300">
                  <span class="font-medium text-zinc-200">{u.title}</span>{#if u.year}<span class="text-zinc-500"> ({u.year})</span>{/if}
                  <span class="text-zinc-500"> · {typeLabel(u.media_type)}</span>
                  <div class="text-[11px] text-zinc-500 break-words">{u.reason}</div>
                </li>
              {/each}
            </ul>
            {#if moreUnmatched > 0}
              <div class="text-[11px] text-zinc-500 mt-2">
                {$t('list_import.unmatched_more', { values: { count: moreUnmatched } })}
              </div>
            {/if}
          </div>
        {/if}

        <div class="mt-3">
          <button
            onclick={chooseFile}
            disabled={importing}
            class="flex items-center justify-center gap-2 w-full px-4 py-2.5 rounded-lg bg-ink-light border border-border text-zinc-300 hover:border-gold hover:text-gold transition-all active:scale-[0.98] text-sm disabled:opacity-50"
          >
            <RefreshCw size={16} />
            {$t('list_import.change_file')}
          </button>
        </div>
      </div>
    {/if}
  {/if}
</section>
