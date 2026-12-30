<script lang="ts">
  import { t, locale } from 'svelte-i18n';
  import { page } from '$app/state';
  import { onMount } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import { ArrowLeft, Star, Clock, Film, Check, Plus, Minus, FolderPlus, Repeat, Trash2 } from 'lucide-svelte';
  import Spinner from '$lib/components/Spinner.svelte';
  import LoadError from '$lib/components/LoadError.svelte';

  type AnimeDetails = {
    mal_id: number;
    title: string;
    title_original: string | null;
    description: string | null;
    cover_url: string | null;
    episodes: number | null;
    duration: number | null;
    average_score: number | null;
    format: string | null;
    status: string | null;
    genres: string[];
    studio: string | null;
    year: number | null;
  };

  type CollectionOption = {
    id: number;
    name: string;
    in_collection: boolean;
  };

  type RewatchEntry = {
    id: number;
    watched_at: string;
    rating: number | null;
    notes: string | null;
  };

  let details: AnimeDetails | null = $state(null);
  let loading = $state(true);
  let error = $state('');
  let watchedEpisodes = $state(0);
  let saving = $state(false);

  let userTitleId = $state<number | null>(null);
  let userRating = $state<number | null>(null);
  let hoverRating = $state(0);
  let rewatchCount = $state(0);

  let collections: CollectionOption[] = $state([]);
  let showCollectionPicker = $state(false);

  let rewatches: RewatchEntry[] = $state([]);
  let showRewatchModal = $state(false);
  let rewatchRating = $state(0);
  let rewatchNotes = $state('');
  let savingRewatch = $state(false);
  let showAllRewatches = $state(false);

  let coverSrc = $state<string | null>(null);
  let coverOriginal = $state<string | null>(null);

  const malId = $derived(Number(page.params.mal_id));

  async function cacheCover(url: string | null): Promise<string | null> {
    if (!url) return null;
    if (!url.startsWith('http')) return url;
    try {
      return await invoke<string>('cache_cover', { url });
    } catch (e) {
      return url;
    }
  }

  async function load() {
    loading = true;
    error = '';
    try {
      const [d, prog] = await Promise.all([
        invoke<AnimeDetails>('get_anime_details', { malId, locale: $locale }),
        invoke<number>('get_anime_progress', { malId }).catch(() => 0),
      ]);
      details = d;
      watchedEpisodes = prog;
      coverOriginal = d.cover_url;
      if (d.cover_url) {
        const cached = await cacheCover(d.cover_url);
        coverSrc = cached;
      } else {
        coverSrc = null;
      }
      await loadUserData();
    } catch (e) {
      error = String(e);
    } finally {
      loading = false;
    }
  }

  async function loadUserData() {
    try {
      const data = await invoke<{ user_title_id: number | null, status: string | null, rating: number | null, rewatch_count: number }>('get_user_title_data', {
        tmdbId: malId,
        typeField: 'anime'
      });
      userTitleId = data.user_title_id;
      userRating = data.rating;
      rewatchCount = data.rewatch_count ?? 0;
      await loadCollections();
      if (userTitleId) {
        await loadRewatches(userTitleId);
      }
    } catch (e) {
      console.error(e);
    }
  }

  async function loadCollections() {
    if (!userTitleId) {
      collections = [];
      return;
    }
    try {
      const all = await invoke<any[]>('get_collections');
      const userColls = await invoke<number[]>('get_user_collections_for_title', { userTitleId });
      collections = all.map(c => ({
        id: c.id,
        name: c.name,
        in_collection: userColls.includes(c.id)
      }));
    } catch (e) {
      console.error(e);
    }
  }

  async function loadRewatches(utid: number) {
    try {
      rewatches = await invoke<RewatchEntry[]>('get_rewatches', { userTitleId: utid });
    } catch (e) { console.error(e); }
  }

  async function toggleCollection(collId: number, currentlyIn: boolean) {
    if (!userTitleId) return;
    try {
      if (currentlyIn) {
        await invoke('remove_from_collection', { collectionId: collId, userTitleId });
      } else {
        await invoke('add_to_collection', { collectionId: collId, userTitleId });
      }
      await loadCollections();
    } catch (e) {
      console.error(e);
    }
  }

  async function setRating(r: number) {
    if (!userTitleId) return;
    try {
      const unlocked = await invoke<any[]>('update_rating', { userTitleId, rating: r });
      userRating = r;
      if (unlocked && unlocked.length > 0) {
        for (const ach of unlocked) {
          window.dispatchEvent(new CustomEvent('achievement-toast', { detail: ach }));
        }
      }
      window.dispatchEvent(new CustomEvent('35mm-data-changed'));
    } catch (e) {
      console.error(e);
    }
  }

  async function saveProgress(newCount: number) {
    if (!details || saving) return;
    if (newCount < 0) newCount = 0;
    if (details.episodes && newCount > details.episodes) newCount = details.episodes;

    saving = true;
    try {
      const unlocked = await invoke<any[]>('update_anime_progress', {
        malId,
        watched: newCount,
      });
      watchedEpisodes = newCount;
      if (unlocked && unlocked.length > 0) {
        for (const ach of unlocked) {
          window.dispatchEvent(new CustomEvent('achievement-toast', { detail: ach }));
        }
      }
      if (!userTitleId) {
        await loadUserData();
      }
      window.dispatchEvent(new CustomEvent('35mm-data-changed'));
    } catch (e) {
      console.error(e);
    } finally {
      saving = false;
    }
  }

  function incrementEpisode() {
    saveProgress(watchedEpisodes + 1);
  }

  function decrementEpisode() {
    if (watchedEpisodes > 0) {
      saveProgress(watchedEpisodes - 1);
    }
  }

  function openRewatchModal() {
    rewatchRating = userRating ?? 0;
    rewatchNotes = '';
    showRewatchModal = true;
  }

  async function saveRewatch() {
    if (!userTitleId || savingRewatch) return;
    savingRewatch = true;
    try {
      const unlocked = await invoke<any[]>('add_rewatch', {
        userTitleId,
        rating: rewatchRating > 0 ? rewatchRating : null,
        notes: rewatchNotes.trim() || null,
      });
      if (unlocked && unlocked.length > 0) {
        for (const ach of unlocked) window.dispatchEvent(new CustomEvent('achievement-toast', { detail: ach }));
      }
      showRewatchModal = false;
      await loadUserData();
      window.dispatchEvent(new CustomEvent('35mm-data-changed'));
    } catch (e) {
      console.error(e);
    } finally {
      savingRewatch = false;
    }
  }

  async function deleteRewatch(id: number) {
    if (!confirm($t('rewatch.delete_confirm'))) return;
    try {
      await invoke('delete_rewatch', { rewatchId: id });
      await loadUserData();
      window.dispatchEvent(new CustomEvent('35mm-data-changed'));
    } catch (e) {
      console.error(e);
    }
  }

  function formatDate(iso: string): string {
    try {
      const d = new Date(iso.replace(' ', 'T') + 'Z');
      return d.toLocaleDateString();
    } catch { return iso; }
  }

  function imgError(e: Event) {
    const img = e.currentTarget as HTMLImageElement;
    if (coverOriginal && img.src !== coverOriginal) {
      img.src = coverOriginal;
      return;
    }
    img.style.display = 'none';
  }

  onMount(load);

</script>

<div class="max-w-5xl mx-auto">
  <button onclick={() => history.back()} class="flex items-center gap-2 text-sm text-zinc-400 hover:text-gold transition-colors mb-4 md:mb-6">
    <ArrowLeft size={16} /> {$t('common.back')}
  </button>

  {#if loading}
    <div class="flex flex-col items-center justify-center py-20 gap-4">
      <Spinner size={48} />
      <p class="text-zinc-500">{$t('title_page.loading')}</p>
    </div>
  {:else if error}
    <LoadError message={error} onRetry={load} />
  {:else if details}
    <div class="relative rounded-2xl overflow-hidden mb-6 md:mb-8 bg-surface border border-border">
      <div class="relative flex flex-col md:flex-row gap-4 md:gap-8 p-4 md:p-8">
        {#if coverSrc}
          <img
            src={coverSrc}
            alt={details.title}
            loading="eager"
            decoding="sync"
            referrerpolicy="no-referrer"
            onerror={imgError}
            class="w-full md:w-56 h-48 md:h-84 object-cover rounded-xl shadow-2xl shrink-0"
          />
        {:else}
          <div class="w-full md:w-56 h-48 md:h-84 bg-ink-light rounded-xl flex items-center justify-center text-zinc-600 shrink-0"><Film size={48} /></div>
        {/if}

        <div class="flex-1 min-w-0 py-0 md:py-2">
          <h1 class="font-display text-2xl md:text-4xl font-bold mb-1 md:mb-2">{details.title}</h1>
          {#if details.title_original && details.title_original !== details.title}
            <p class="text-sm md:text-lg text-zinc-400 mb-3 md:mb-4">{details.title_original}</p>
          {/if}

          <div class="flex items-center gap-3 md:gap-4 text-sm text-zinc-400 mb-3 md:mb-4 flex-wrap">
            {#if details.year}<span>{details.year}</span>{/if}
            {#if details.episodes}<span>{details.episodes} {$t('title_page.episodes')}</span>{/if}
            {#if details.duration}<span class="flex items-center gap-1"><Clock size={14} /> {details.duration} {$t('title_page.minutes')}</span>{/if}
            {#if details.average_score}
              <span class="flex items-center gap-1 text-gold"><Star size={14} fill="currentColor" />{details.average_score.toFixed(1)}</span>
            {/if}
          </div>

          <div class="bg-ink-light border border-border rounded-xl p-3 md:p-4 mb-3 md:mb-4 max-w-md">
            <p class="text-xs text-zinc-500 uppercase tracking-wider mb-2">{$t('title_page.your_rating')}</p>
            {#if userTitleId}
              <div class="flex items-center gap-1 flex-wrap">
                {#each Array(10) as _, i}
                  {@const starValue = i + 1}
                  <div class="relative flex">
                    <button
                      onclick={() => setRating(starValue - 0.5)}
                      onmouseenter={() => hoverRating = starValue - 0.5}
                      onmouseleave={() => hoverRating = 0}
                      class="absolute left-0 top-0 w-1/2 h-full z-10"
                      aria-label={$t('title_page.rating_aria', { values: { value: starValue - 0.5 } })}
                    ></button>
                    <button
                      onclick={() => setRating(starValue)}
                      onmouseenter={() => hoverRating = starValue}
                      onmouseleave={() => hoverRating = 0}
                      class="absolute right-0 top-0 w-1/2 h-full z-10"
                      aria-label={$t('title_page.rating_aria', { values: { value: starValue } })}
                    ></button>

                    <div class="relative pointer-events-none">
                      <Star size={16} fill="none" style="color: #52525b" class="md:hidden" />
                      <Star size={20} fill="none" style="color: #52525b" class="hidden md:block" />
                      <div
                        class="absolute inset-0 overflow-hidden pointer-events-none"
                        style="width: {Math.min(1, Math.max(0, (hoverRating || userRating || 0) - (starValue - 1))) * 100}%"
                      >
                        <Star size={16} fill="currentColor" style="color: #ff9000" class="md:hidden" />
                        <Star size={20} fill="currentColor" style="color: #ff9000" class="hidden md:block" />
                      </div>
                    </div>
                  </div>
                {/each}
                <span class="ml-2 text-sm text-zinc-400 font-medium">{userRating ? userRating.toFixed(1) : '—'}</span>
              </div>
            {:else}
              <p class="text-sm text-zinc-500">{$t('title_page.add_to_rate')}</p>
            {/if}
          </div>

          {#if userTitleId}
            <div class="relative mb-3 md:mb-4">
              <div class="flex flex-col md:flex-row gap-2">
                <button
                  onclick={() => showCollectionPicker = !showCollectionPicker}
                  class="flex items-center justify-center gap-2 px-4 py-2.5 rounded-lg bg-ink-light border border-border text-zinc-300 hover:border-gold hover:text-gold active:scale-[0.98] transition-all text-sm w-full md:w-auto"
                >
                  <FolderPlus size={16} />
                  {$t('title_page.add_to_collection')}
                </button>
                <button
                  onclick={openRewatchModal}
                  class="flex items-center justify-center gap-2 px-4 py-2.5 rounded-lg bg-ink-light border border-border text-zinc-300 hover:border-gold hover:text-gold active:scale-[0.98] transition-all text-sm w-full md:w-auto"
                >
                  <Repeat size={16} />
                  {$t('rewatch.button')}
                </button>
              </div>
              {#if showCollectionPicker}
                <div class="absolute top-full mt-2 left-0 right-0 md:right-auto md:w-64 bg-surface border border-border rounded-xl shadow-2xl z-20 p-2 max-h-64 overflow-y-auto">
                  {#if collections.length === 0}
                    <p class="text-xs text-zinc-500 p-2">{$t('collections.empty_hint')}</p>
                  {:else}
                    {#each collections as coll}
                      <button
                        onclick={() => toggleCollection(coll.id, coll.in_collection)}
                        class="w-full flex items-center gap-2 px-3 py-2 rounded-lg hover:bg-ink-light text-sm text-left transition-colors active:scale-[0.99]"
                      >
                        <span class="text-lg">{coll.in_collection ? '✓' : '○'}</span>
                        <span class={coll.in_collection ? 'text-gold' : 'text-zinc-300'}>{coll.name}</span>
                      </button>
                    {/each}
                  {/if}
                </div>
              {/if}
            </div>

            {#if rewatchCount > 0}
              <div class="mb-3 md:mb-4 p-3 md:p-4 rounded-xl bg-surface/80 border border-gold/30">
                <div class="flex items-center justify-between gap-2">
                  <div class="flex items-center gap-2">
                    <Repeat size={16} class="text-gold" />
                    <p class="text-sm text-gold font-medium">{$t('rewatch.count', { values: { count: rewatchCount } })}</p>
                  </div>
                  {#if rewatches.length > 1}
                    <button
                      onclick={() => showAllRewatches = !showAllRewatches}
                      class="text-xs text-zinc-400 hover:text-gold transition-colors underline"
                    >
                      {showAllRewatches ? $t('rewatch.hide_list') : $t('rewatch.show_list')}
                    </button>
                  {/if}
                </div>

                {#if showAllRewatches}
                  <div class="mt-2 space-y-1 max-h-48 overflow-y-auto">
                    {#each rewatches as rw}
                      <div class="flex items-center gap-2 text-xs text-zinc-400">
                        <span class="text-zinc-500">{formatDate(rw.watched_at)}</span>
                        {#if rw.rating}
                          <span class="flex items-center gap-0.5 text-gold">
                            <Star size={10} fill="currentColor" />{rw.rating.toFixed(1)}
                          </span>
                        {/if}
                        {#if rw.notes}
                          <span class="text-zinc-500 truncate flex-1 min-w-0">· {rw.notes}</span>
                        {/if}
                        <button
                          type="button"
                          onclick={() => deleteRewatch(rw.id)}
                          class="ml-auto shrink-0 p-1 text-zinc-600 hover:text-red-400 transition-colors"
                          aria-label={$t('rewatch.delete_aria')}
                          title={$t('rewatch.delete_aria')}
                        >
                          <Trash2 size={12} />
                        </button>
                      </div>
                    {/each}
                  </div>
                {:else if rewatches.length > 0}
                  <div class="mt-1 flex items-center gap-2 text-xs text-zinc-500">
                    <span>{formatDate(rewatches[0].watched_at)}</span>
                    {#if rewatches[0].rating}
                      <span class="flex items-center gap-0.5 text-gold">
                        <Star size={10} fill="currentColor" />{rewatches[0].rating.toFixed(1)}
                      </span>
                    {/if}
                  </div>
                {/if}
              </div>
            {/if}
          {/if}

          {#if details.studio}
            <div class="mb-3 md:mb-4">
              <span class="text-xs uppercase tracking-wider text-zinc-500">{$t('title_page.studio')}</span>
              <p class="text-zinc-200 font-medium">{details.studio}</p>
            </div>
          {/if}

          {#if details.genres.length > 0}
            <div class="flex flex-wrap gap-2 mb-3 md:mb-4">
              {#each details.genres as genre}
                <span class="px-3 py-1 rounded-full bg-gold/10 border border-gold/30 text-xs text-gold">{genre}</span>
              {/each}
            </div>
          {/if}

          {#if details.description}
            <p class="text-zinc-400 leading-relaxed max-w-2xl line-clamp-4 text-sm">
              {@html details.description.replace(/<[^>]*>/g, '')}
            </p>
          {/if}
        </div>
      </div>
    </div>

    <div class="bg-surface border border-border rounded-xl p-4 md:p-6 mb-6 md:mb-8">
      <h2 class="font-display text-lg md:text-xl font-bold mb-3 md:mb-4">{$t('title_page.progress')}</h2>
      <div class="flex flex-col sm:flex-row items-center gap-3 md:gap-4">
        <div class="flex items-center gap-3 md:gap-4">
          <button
            onclick={decrementEpisode}
            disabled={watchedEpisodes === 0 || saving}
            class="w-11 h-11 md:w-10 md:h-10 rounded-lg bg-ink-light border border-border text-zinc-300 hover:border-gold hover:text-gold active:scale-[0.95] transition-all disabled:opacity-30"
          >
            <Minus size={18} class="mx-auto" />
          </button>
          <div class="text-center">
            <div class="flex items-center justify-center gap-1 text-2xl md:text-3xl font-bold">
              <input
                type="number"
                bind:value={watchedEpisodes}
                onchange={(e) => saveProgress(Number(e.currentTarget.value))}
                onkeydown={(e) => e.key === 'Enter' && saveProgress(Number(e.currentTarget.value))}
                class="w-20 md:w-24 bg-ink border border-border rounded-lg text-center text-gold focus:border-gold focus:outline-none [appearance:textfield] [&::-webkit-outer-spin-button]:appearance-none [&::-webkit-inner-spin-button]:appearance-none"
                min="0"
              />
              {#if details.episodes}
                <span class="text-zinc-500"> / {details.episodes}</span>
              {/if}
            </div>
            <div class="text-xs text-zinc-500 mt-1">{$t('title_page.watched')}</div>
          </div>
          <button
            onclick={incrementEpisode}
            disabled={saving}
            class="w-11 h-11 md:w-10 md:h-10 rounded-lg bg-ink-light border border-border text-zinc-300 hover:border-gold hover:text-gold active:scale-[0.95] transition-all disabled:opacity-30"
          >
            <Plus size={18} class="mx-auto" />
          </button>
        </div>

        {#if details.episodes && watchedEpisodes >= details.episodes}
          <div class="flex items-center gap-2 text-emerald-400 sm:ml-4">
            <Check size={20} />
            <span class="text-sm font-medium">{$t('title_page.fully_watched')}</span>
          </div>
        {/if}
      </div>
    </div>
  {/if}
</div>

<svelte:window onkeydown={(e) => e.key === 'Escape' && showRewatchModal && (showRewatchModal = false)} />

{#if showRewatchModal}
  <div class="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/70 backdrop-blur-sm" onclick={(e) => e.target === e.currentTarget && (showRewatchModal = false)} role="presentation">
    <div class="w-full max-w-md bg-surface border border-border rounded-2xl p-4 md:p-6" onclick={(e) => e.stopPropagation()} role="dialog" aria-modal="true" aria-labelledby="rewatch-modal-title" tabindex="-1">
      <h2 id="rewatch-modal-title" class="font-display text-lg md:text-xl font-bold mb-2">{$t('rewatch.modal_title')}</h2>
      <p class="text-sm text-zinc-400 mb-4">{$t('rewatch.modal_description')}</p>

      <div class="mb-4">
        <label class="block text-xs uppercase tracking-wider text-zinc-500 mb-2">{$t('rewatch.rating')}</label>
        <div class="flex items-center gap-1">
          {#each Array(10) as _, i}
            {@const val = i + 1}
            <button
              type="button"
              onclick={() => rewatchRating = rewatchRating === val ? 0 : val}
              class="text-2xl transition-transform active:scale-90"
            >
              <Star size={22} fill={rewatchRating >= val ? 'currentColor' : 'none'} class={rewatchRating >= val ? 'text-gold' : 'text-zinc-600'} />
            </button>
          {/each}
        </div>
      </div>

      <div class="mb-4">
        <label class="block text-xs uppercase tracking-wider text-zinc-500 mb-2">{$t('rewatch.notes')}</label>
        <textarea
          bind:value={rewatchNotes}
          rows="3"
          placeholder={$t('rewatch.notes_placeholder')}
          class="w-full px-3 py-2 bg-ink-light border border-border rounded-lg text-zinc-100 placeholder-zinc-500 focus:border-gold focus:outline-none resize-none text-sm"
        ></textarea>
      </div>

      <div class="flex flex-col-reverse sm:flex-row justify-end gap-2">
        <button onclick={() => showRewatchModal = false} class="px-4 py-2.5 text-sm text-zinc-400 hover:text-zinc-100 transition-colors">{$t('rewatch.cancel')}</button>
        <button
          onclick={saveRewatch}
          disabled={savingRewatch}
          class="px-4 py-2.5 bg-gradient-to-b from-gold to-gold-dark hover:brightness-110 active:scale-[0.98] text-ink font-medium rounded-lg text-sm transition-all disabled:opacity-50"
        >{savingRewatch ? $t('common.loading') : $t('rewatch.save')}</button>
      </div>
    </div>
  </div>
{/if}
