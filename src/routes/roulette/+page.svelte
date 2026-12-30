<script lang="ts">
  import { t, locale } from 'svelte-i18n';
  import { onDestroy, onMount, tick } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import { goto } from '$app/navigation';
  import confetti from 'canvas-confetti';
  import {
    AlertCircle,
    ArrowUpRight,
    BookmarkPlus,
    CircleCheckBig,
    CirclePlay,
    Clapperboard,
    Clock,
    Dices,
    Film,
    History,
    ListVideo,
    LoaderCircle,
    RotateCw,
    Sparkles,
    Star,
    Trash2,
    Tv
  } from 'lucide-svelte';
  import PageHeader from '$lib/components/PageHeader.svelte';
  import RouletteWheel, {
    ROULETTE_SPIN_MS,
    type WheelItem,
    type WheelLabels
  } from '$lib/components/RouletteWheel.svelte';
  import { settings } from '$lib/settings.svelte';

  type MediaType = 'movie' | 'tv' | 'anime';
  type RollResult = {
    source: string;
    media_type: string;
    tmdb_id: number | null;
    mal_id: number | null;
    title: string;
    original_title: string | null;
    overview: string | null;
    poster_url: string | null;
    year: number | null;
    rating: number | null;
    runtime: number | null;
    episodes: number | null;
    format: string | null;
    genres: string[];
  };
  type HistoryItem = RollResult & { ts: number };
  type HistoryMap = Record<MediaType, HistoryItem[]>;
  type LibraryIds = { tmdbId: number; typeField: 'movie' | 'tv' | 'anime' };
  type UserTitleData = { user_title_id?: number | null } | null;

  const MAX_SECTORS = 8;
  const HISTORY_LIMIT = 10;
  const HISTORY_KEY = '35mm-roulette-history-v1';
  /** Hard fallback in case the wheel never reports its landing (e.g. throttled rAF). */
  const SAFETY_TIMEOUT_MS = ROULETTE_SPIN_MS + 2500;
  const MEDIA_TYPES: MediaType[] = ['movie', 'tv', 'anime'];

  const TABS: { type: MediaType; key: string; icon: typeof Film; accent: string }[] = [
    { type: 'movie', key: 'roulette.tab_movies', icon: Film, accent: '#ff9000' },
    { type: 'tv', key: 'roulette.tab_tv', icon: Tv, accent: '#3b82f6' },
    { type: 'anime', key: 'roulette.tab_anime', icon: Sparkles, accent: '#ec4899' }
  ];

  const SOURCE_KEYS: Record<string, string> = {
    tmdb: 'source_tmdb',
    shikimori: 'source_shikimori',
    bangumi: 'source_bangumi'
  };

  const MOTES = [
    { x: 13, y: 24, size: 3, duration: 17, drift: 20, delay: 1 },
    { x: 83, y: 15, size: 2, duration: 21, drift: -14, delay: 4 },
    { x: 73, y: 63, size: 2.5, duration: 19, drift: 16, delay: 7 },
    { x: 20, y: 72, size: 2, duration: 23, drift: -18, delay: 2 },
    { x: 93, y: 47, size: 3, duration: 15, drift: -10, delay: 6 },
    { x: 48, y: 7, size: 2, duration: 25, drift: 12, delay: 3 },
    { x: 5, y: 50, size: 2.5, duration: 20, drift: 14, delay: 9 }
  ];

  let activeTab = $state<MediaType>('movie');
  let loading = $state(false);
  let spinning = $state(false);
  let error = $state<string | null>(null);
  let result = $state<RollResult | null>(null);
  let wheelItems = $state<WheelItem[]>([]);
  let historyByTab = $state<HistoryMap>({ movie: [], tv: [], anime: [] });
  let posterCache = $state<Record<string, string>>({});
  let adding = $state(false);
  let added = $state(false);
  let addError = $state<string | null>(null);
  let inLibrary = $state<boolean | null>(null);
  let checkingLibrary = $state(false);
  let selectedHistoryTs = $state<number | null>(null);

  let wheelRef: RouletteWheel;

  // Non-reactive bookkeeping. Tokens make late async callbacks harmless.
  let pendingResult: RollResult | null = null;
  let spinSeq = 0;
  let safetyTimer: ReturnType<typeof setTimeout> | null = null;
  let librarySeq = 0;
  let confettiTimers: ReturnType<typeof setTimeout>[] = [];
  let winAudio: HTMLAudioElement | null = null;

  const accent = $derived(TABS.find((tab) => tab.type === activeTab)?.accent ?? '#ff9000');
  const history = $derived(historyByTab[activeTab]);
  const resultPoster = $derived(displayPoster(result));
  const wheelLabels: WheelLabels = $derived({
    spin: $t('roulette.spin'),
    spinning: $t('roulette.spinning'),
    loading: $t('roulette.loading'),
    again: $t('roulette.spin_again'),
    winner: $t('roulette.winner'),
    hint: $t('roulette.spin_hint')
  });
  const placeholderText = $derived(
    loading
      ? $t('roulette.loading')
      : spinning
        ? $t('roulette.spinning')
        : $t('roulette.empty_wheel')
  );

  // ---------------------------------------------------------------------------
  // Normalisation helpers (backend data + localStorage are both treated as unknown)
  // ---------------------------------------------------------------------------
  function toNumberOrNull(value: unknown): number | null {
    if (typeof value === 'number') return Number.isFinite(value) ? value : null;
    if (typeof value === 'string' && value.trim() !== '') {
      const parsed = Number(value);
      return Number.isFinite(parsed) ? parsed : null;
    }
    return null;
  }

  function toStringOrNull(value: unknown): string | null {
    if (typeof value !== 'string') return null;
    const trimmed = value.trim();
    return trimmed.length > 0 ? trimmed : null;
  }

  function isMediaType(value: unknown): value is MediaType {
    return value === 'movie' || value === 'tv' || value === 'anime';
  }

  function normalizeResult(raw: unknown, fallbackType?: MediaType): RollResult | null {
    if (!raw || typeof raw !== 'object') return null;
    const data = raw as Record<string, unknown>;
    const title = typeof data.title === 'string' ? data.title.trim() : '';
    if (!title) return null;

    const mediaType: MediaType = isMediaType(data.media_type)
      ? data.media_type
      : (fallbackType ?? 'movie');

    return {
      source: typeof data.source === 'string' ? data.source : '',
      media_type: mediaType,
      tmdb_id: toNumberOrNull(data.tmdb_id),
      mal_id: toNumberOrNull(data.mal_id),
      title,
      original_title: toStringOrNull(data.original_title),
      overview: toStringOrNull(data.overview),
      poster_url: toStringOrNull(data.poster_url),
      year: toNumberOrNull(data.year),
      rating: toNumberOrNull(data.rating),
      runtime: toNumberOrNull(data.runtime),
      episodes: toNumberOrNull(data.episodes),
      format: toStringOrNull(data.format),
      genres: Array.isArray(data.genres)
        ? data.genres.filter((genre): genre is string => typeof genre === 'string' && genre.trim() !== '')
        : []
    };
  }

  /** Stable identity for dedupe, poster caching and history. Anime is keyed by MAL id. */
  function itemKey(item: RollResult): string {
    const externalId =
      item.media_type === 'anime' ? (item.mal_id ?? item.tmdb_id) : (item.tmdb_id ?? item.mal_id);
    return `${item.media_type}:${externalId ?? item.title}`;
  }

  function libraryIdsOf(item: RollResult): LibraryIds | null {
    if (item.media_type === 'anime') {
      return item.mal_id != null ? { tmdbId: item.mal_id, typeField: 'anime' } : null;
    }
    if (item.tmdb_id == null) return null;
    return { tmdbId: item.tmdb_id, typeField: item.media_type === 'tv' ? 'tv' : 'movie' };
  }

  // ---------------------------------------------------------------------------
  // History persistence (per media tab, safe parse, capped at 10 entries)
  // ---------------------------------------------------------------------------
  function readHistory(raw: unknown): HistoryMap {
    const output: HistoryMap = { movie: [], tv: [], anime: [] };
    if (!raw || typeof raw !== 'object') return output;
    const root = raw as Record<string, unknown>;

    for (const type of MEDIA_TYPES) {
      const entries = root[type];
      if (!Array.isArray(entries)) continue;
      const seen = new Set<string>();
      const list: HistoryItem[] = [];

      for (const entry of entries) {
        if (!entry || typeof entry !== 'object') continue;
        const data = entry as Record<string, unknown>;
        const ts = toNumberOrNull(data.ts);
        if (ts == null) continue;

        const item = normalizeResult(data, type);
        if (!item) continue;
        item.media_type = type;
        // Never keep bulky data: URLs in localStorage; the original remote URL is what we store.
        if (item.poster_url?.startsWith('data:')) item.poster_url = null;

        const key = itemKey(item);
        if (seen.has(key)) continue;
        seen.add(key);
        list.push({ ...item, ts });
        if (list.length >= HISTORY_LIMIT) break;
      }
      output[type] = list;
    }
    return output;
  }

  function persistHistory() {
    try {
      localStorage.setItem(HISTORY_KEY, JSON.stringify(historyByTab));
    } catch (e) {
      console.warn('Roulette: could not persist history', e);
    }
  }

  function loadHistory() {
    let raw: unknown = null;
    try {
      const stored = localStorage.getItem(HISTORY_KEY);
      raw = stored ? JSON.parse(stored) : null;
    } catch {
      raw = null;
    }
    historyByTab = readHistory(raw);
    for (const entry of historyByTab[activeTab]) ensurePoster(entry);
  }

  function pushHistory(item: RollResult): number {
    const ts = Date.now();
    const key = itemKey(item);
    const entry: HistoryItem = {
      ...item,
      // Keep the ORIGINAL remote URL in history. Data URLs are display-only.
      poster_url: item.poster_url && !item.poster_url.startsWith('data:') ? item.poster_url : null,
      ts
    };
    const current = historyByTab[activeTab];
    const next = [entry, ...current.filter((h) => itemKey(h) !== key)].slice(0, HISTORY_LIMIT);
    historyByTab = { ...historyByTab, [activeTab]: next };
    persistHistory();
    return ts;
  }

  // ---------------------------------------------------------------------------
  // Posters: cache for display only, always keep the original URL for storage.
  // ---------------------------------------------------------------------------
  async function cachePoster(url: string | null): Promise<string | null> {
    if (!url) return null;
    if (url.startsWith('data:')) return url;
    try {
      return await invoke<string>('cache_cover', { url });
    } catch (e) {
      console.warn('Roulette: poster caching failed', e);
      return null;
    }
  }

  async function resolvePoster(item: RollResult): Promise<string | null> {
    const data = await cachePoster(item.poster_url);
    if (data) {
      posterCache = { ...posterCache, [itemKey(item)]: data };
    }
    return data;
  }

  async function preloadPosters(items: RollResult[]): Promise<string[]> {
    return Promise.all(items.map(async (item) => (await resolvePoster(item)) ?? ''));
  }

  function ensurePoster(item: RollResult) {
    const key = itemKey(item);
    if (posterCache[key]) return;
    if (!item.poster_url || item.poster_url.startsWith('data:')) return;
    void resolvePoster(item);
  }

  /** Cached data URL for display; falls back to the original remote URL while caching. */
  function displayPoster(item: RollResult | null): string | null {
    if (!item) return null;
    const cached = posterCache[itemKey(item)];
    if (cached) return cached;
    return item.poster_url ?? null;
  }

  // ---------------------------------------------------------------------------
  // Confetti / audio
  // ---------------------------------------------------------------------------
  function clearConfettiTimers() {
    for (const timer of confettiTimers) clearTimeout(timer);
    confettiTimers = [];
  }

  function triggerConfetti() {
    if (window.matchMedia?.('(prefers-reduced-motion: reduce)').matches) return;
    const colors = [accent, '#ffd37a', '#fff7e6', '#c9932e'];
    try {
      confetti({
        particleCount: 110,
        spread: 100,
        origin: { y: 0.45 },
        colors,
        zIndex: 9999,
        disableForReducedMotion: true,
        ticks: 200,
        gravity: 1.15,
        scalar: 1.1
      });
      confettiTimers.push(
        setTimeout(() => {
          confetti({
            particleCount: 55,
            angle: 60,
            spread: 55,
            origin: { x: 0, y: 0.6 },
            colors,
            zIndex: 9999,
            disableForReducedMotion: true
          });
          confetti({
            particleCount: 55,
            angle: 120,
            spread: 55,
            origin: { x: 1, y: 0.6 },
            colors,
            zIndex: 9999,
            disableForReducedMotion: true
          });
        }, 150)
      );
    } catch (e) {
      console.warn('Roulette: confetti failed', e);
    }
  }

  function playWinSound() {
    try {
      winAudio?.pause();
      winAudio = new Audio('/achivka.wav');
      winAudio.volume = 0.6;
      winAudio.play().catch(() => {});
    } catch {
      /* sound is optional */
    }
  }

  // ---------------------------------------------------------------------------
  // Library state
  // ---------------------------------------------------------------------------
  async function checkLibrary(item: RollResult, fallbackInLibrary = false) {
    const token = ++librarySeq;
    const ids = libraryIdsOf(item);
    if (!ids) {
      if (token === librarySeq) {
        checkingLibrary = false;
        inLibrary = false;
      }
      return;
    }

    checkingLibrary = true;
    inLibrary = null;
    try {
      const data = await invoke<UserTitleData>('get_user_title_data', {
        tmdbId: ids.tmdbId,
        typeField: ids.typeField
      });
      if (token !== librarySeq) return;
      inLibrary = data?.user_title_id != null;
    } catch (e) {
      if (token !== librarySeq) return;
      // Allow the user to try adding if the check itself failed; the backend dedupes.
      inLibrary = fallbackInLibrary;
      console.warn('Roulette: failed to check library state', e);
    } finally {
      if (token === librarySeq) checkingLibrary = false;
    }
  }

  /** Quiet re-check after a successful add, so we never flip the badge back on a hiccup. */
  async function refreshLibraryAfterAdd(item: RollResult) {
    const token = ++librarySeq;
    checkingLibrary = false;
    const ids = libraryIdsOf(item);
    if (!ids) return;
    try {
      const data = await invoke<UserTitleData>('get_user_title_data', {
        tmdbId: ids.tmdbId,
        typeField: ids.typeField
      });
      if (token !== librarySeq) return;
      if (data?.user_title_id != null) inLibrary = true;
    } catch {
      /* keep the optimistic in-library state after a successful add */
    }
  }

  function clearSafetyTimer() {
    if (safetyTimer !== null) {
      clearTimeout(safetyTimer);
      safetyTimer = null;
    }
  }

  // ---------------------------------------------------------------------------
  // Spin flow
  // ---------------------------------------------------------------------------
  function finalizeSpin(token: number) {
    if (token !== spinSeq) return;
    clearSafetyTimer();
    const landing = pendingResult;
    pendingResult = null;
    loading = false;
    spinning = false;
    if (!landing) return;

    result = landing;
    selectedHistoryTs = pushHistory(landing);
    added = false;
    addError = null;
    void checkLibrary(landing);
    triggerConfetti();
    playWinSound();
  }

  async function doSpin() {
    if (spinning || loading) return;

    clearSafetyTimer();
    clearConfettiTimers();
    error = null;
    addError = null;
    added = false;
    inLibrary = null;
    checkingLibrary = false;
    librarySeq++;
    result = null;
    selectedHistoryTs = null;
    pendingResult = null;
    wheelRef?.resetRotation();

    loading = true;
    spinning = true;
    const token = ++spinSeq;
    const requestTab = activeTab;
    const requestLocale = $locale ?? 'en';

    try {
      const raw = await invoke<RollResult[]>('roll_random_batch', {
        mediaType: requestTab,
        locale: requestLocale,
        // Respect the user's TMDB key (optional; backend falls back to its own key).
        userApiKey: settings.tmdbKey || null
      });
      if (token !== spinSeq) return;

      // Backend may return fewer than 8 entries or duplicates: keep only real,
      // unique titles, then cap at 8. Every sector on the wheel is a real item.
      const candidates: RollResult[] = [];
      const seen = new Set<string>();
      for (const entry of Array.isArray(raw) ? raw : []) {
        const item = normalizeResult(entry, requestTab);
        if (!item) continue;
        item.media_type = requestTab;
        const key = itemKey(item);
        if (seen.has(key)) continue;
        seen.add(key);
        candidates.push(item);
        if (candidates.length >= MAX_SECTORS) break;
      }
      if (candidates.length === 0) {
        throw new Error($t('roulette.error_empty'));
      }

      const displayUrls = await preloadPosters(candidates);
      if (token !== spinSeq) return;

      wheelItems = candidates.map((item, i) => ({
        id: itemKey(item),
        poster_url: displayUrls[i] || null,
        title: item.title,
        year: item.year
      }));

      const winIdx = Math.floor(Math.random() * candidates.length);
      pendingResult = candidates[winIdx];

      await tick();
      if (token !== spinSeq) return;

      loading = false;
      // Arm the fallback BEFORE starting the animation so a synchronous landing
      // or a missed callback can never leave the page stuck in "spinning".
      safetyTimer = setTimeout(() => {
        safetyTimer = null;
        if (token === spinSeq && spinning) finalizeSpin(token);
      }, SAFETY_TIMEOUT_MS);

      const started = wheelRef?.triggerSpin(winIdx, token);
      if (!started) {
        throw new Error($t('roulette.error'));
      }
    } catch (e) {
      if (token !== spinSeq) return;
      clearSafetyTimer();
      pendingResult = null;
      loading = false;
      spinning = false;
      error = e instanceof Error ? e.message : String(e);
      selectedHistoryTs = null;
      wheelItems = [];
      wheelRef?.resetRotation();
    }
  }

  // ---------------------------------------------------------------------------
  // Tabs
  // ---------------------------------------------------------------------------
  function switchTab(type: MediaType): boolean {
    if (type === activeTab) return true;
    if (spinning || loading) return false;

    activeTab = type;
    spinSeq++;
    pendingResult = null;
    clearSafetyTimer();
    loading = false;
    spinning = false;
    librarySeq++;
    result = null;
    error = null;
    addError = null;
    added = false;
    inLibrary = null;
    checkingLibrary = false;
    selectedHistoryTs = null;
    wheelItems = [];
    wheelRef?.resetRotation();

    for (const entry of historyByTab[type]) ensurePoster(entry);
    return true;
  }

  async function handleTabKeydown(event: KeyboardEvent, index: number) {
    let nextIndex: number | null = null;
    if (event.key === 'ArrowRight') nextIndex = (index + 1) % TABS.length;
    else if (event.key === 'ArrowLeft') nextIndex = (index - 1 + TABS.length) % TABS.length;
    else if (event.key === 'Home') nextIndex = 0;
    else if (event.key === 'End') nextIndex = TABS.length - 1;
    if (nextIndex === null) return;

    event.preventDefault();
    if (!switchTab(TABS[nextIndex].type)) return;
    await tick();
    const target = document.getElementById(`roulette-tab-${TABS[nextIndex].type}`);
    if (target instanceof HTMLElement) target.focus();
  }

  // ---------------------------------------------------------------------------
  // Result / history interactions
  // ---------------------------------------------------------------------------
  function selectHistory(entry: HistoryItem) {
    if (spinning || loading) return;
    wheelRef?.resetRotation();
    result = entry;
    selectedHistoryTs = entry.ts;
    added = false;
    addError = null;
    error = null;
    ensurePoster(entry);
    void checkLibrary(entry);
  }

  function clearHistory() {
    if (spinning || loading) return;
    historyByTab = { ...historyByTab, [activeTab]: [] };
    selectedHistoryTs = null;
    persistHistory();
  }

  function openCard(item: RollResult) {
    if (item.media_type === 'anime' && item.mal_id) goto(`/anime/${item.mal_id}`);
    else if (item.tmdb_id) goto(`/title/${item.tmdb_id}?type=${item.media_type}`);
  }

  /**
   * The backend must receive the ORIGINAL remote poster URL (never the cached
   * data: URL we use for display). Protocol-relative URLs are left intact for
   * the backend to normalise.
   */
  function cleanPosterPath(url: string | null): string | null {
    if (!url) return null;
    const value = url.trim();
    if (!value || value.startsWith('data:')) return null;
    if (value.startsWith('https://') || value.startsWith('http://') || value.startsWith('//')) {
      return value;
    }
    return null;
  }

  async function addToLibrary(item: RollResult, status: 'planned' | 'watching') {
    if (adding) return;
    adding = true;
    addError = null;
    const key = itemKey(item);

    try {
      if (item.media_type === 'anime') {
        if (item.mal_id == null) throw new Error($t('roulette.error_no_id'));
        await invoke('add_anime_to_library', {
          payload: {
            mal_id: item.mal_id,
            title: item.title,
            title_original: item.original_title,
            description: item.overview,
            cover_url: cleanPosterPath(item.poster_url),
            episodes: item.episodes,
            format: item.format,
            status,
            studio: null,
            year: item.year
          }
        });
      } else {
        if (item.tmdb_id == null) throw new Error($t('roulette.error_no_id'));
        await invoke('add_to_library', {
          payload: {
            tmdb_id: item.tmdb_id,
            type: item.media_type,
            title: item.title,
            original_title: item.original_title,
            year: item.year,
            poster_path: cleanPosterPath(item.poster_url),
            overview: item.overview,
            imdb_rating: item.rating,
            runtime: item.runtime,
            status,
            cast_ids: null,
            director_ids: null,
            producer_ids: null,
            production_company_ids: null,
            keyword_ids: null,
            collection_id: null,
            locale: $locale
          }
        });
      }

      window.dispatchEvent(new CustomEvent('35mm-data-changed'));

      // Only update the UI if the same result is still on screen.
      if (result && itemKey(result) === key) {
        added = true;
        inLibrary = true;
        checkingLibrary = false;
        void refreshLibraryAfterAdd(item);
      }
    } catch (e) {
      addError = e instanceof Error ? e.message : String(e);
      console.error('Roulette: add_to_library failed', e);
    } finally {
      adding = false;
    }
  }

  // ---------------------------------------------------------------------------
  // Formatting
  // ---------------------------------------------------------------------------
  function formatRating(rating: number | null): string {
    return rating == null ? '—' : rating.toFixed(1);
  }

  function formatRuntime(minutes: number | null): string | null {
    if (minutes == null || minutes <= 0) return null;
    const h = Math.floor(minutes / 60);
    const m = minutes % 60;
    const hoursUnit = $t('roulette.hours_short');
    const minutesUnit = $t('roulette.minutes_short');
    if (h === 0) return `${m} ${minutesUnit}`;
    if (m === 0) return `${h} ${hoursUnit}`;
    return `${h} ${hoursUnit} ${m} ${minutesUnit}`;
  }

  function formatFormat(format: string | null): string | null {
    if (!format) return null;
    const map: Record<string, string> = {
      tv: 'format_tv',
      movie: 'format_movie',
      ova: 'format_ova',
      ona: 'format_ona',
      special: 'format_special',
      music: 'format_music'
    };
    const key = map[format.toLowerCase()];
    return key ? $t(`roulette.${key}`) : format.toUpperCase();
  }

  function sourceLabel(source: string): string {
    const key = SOURCE_KEYS[source];
    return key ? $t(`roulette.${key}`) : source;
  }

  onMount(() => {
    loadHistory();
  });

  onDestroy(() => {
    // Invalidate every in-flight async task and release timers/sounds.
    spinSeq++;
    pendingResult = null;
    clearSafetyTimer();
    clearConfettiTimers();
    librarySeq++;
    if (winAudio) {
      winAudio.pause();
      winAudio = null;
    }
  });
</script>

<svelte:head><title>{$t('roulette.title')} — 35mm Club</title></svelte:head>

<div class="roulette-page relative mx-auto max-w-[1120px]" style="--accent: {accent};">
  <!-- Layered cinema atmosphere: spotlight, warm spill, vignette, grain, film strips, dust. -->
  <div class="roulette-atmo" aria-hidden="true">
    <div class="roulette-atmo__spot"></div>
    <div class="roulette-atmo__warm"></div>
    <div class="roulette-atmo__vignette"></div>
    <div class="roulette-atmo__grain"></div>
    <span class="film-strip film-strip--left"></span>
    <span class="film-strip film-strip--right"></span>
    {#each MOTES as mote, i (i)}
      <span
        class="mote"
        style="left: {mote.x}%; top: {mote.y}%; width: {mote.size}px; height: {mote.size}px; animation-duration: {mote.duration}s; animation-delay: -{mote.delay}s; --mote-drift: {mote.drift}px;"
      ></span>
    {/each}
  </div>

  <div class="relative z-[1]">
    <PageHeader title={$t('roulette.title')} subtitle={$t('roulette.subtitle')} icon={Dices} />

    <div class="mb-6 flex justify-center md:mb-7 lg:justify-start">
      <div class="roulette-tabs" role="tablist" aria-label={$t('roulette.tabs_label')}>
        {#each TABS as tab, i (tab.type)}
          <button
            type="button"
            role="tab"
            id={`roulette-tab-${tab.type}`}
            aria-selected={activeTab === tab.type}
            aria-controls="roulette-panel"
            aria-label={$t(tab.key)}
            tabindex={activeTab === tab.type ? 0 : -1}
            disabled={spinning || loading}
            class="roulette-tab"
            class:is-active={activeTab === tab.type}
            style="--tab-accent: {tab.accent};"
            onclick={() => switchTab(tab.type)}
            onkeydown={(event) => handleTabKeydown(event, i)}
          >
            <span class="roulette-tab__icon" aria-hidden="true">
              <tab.icon size={16} />
            </span>
            <span class="roulette-tab__label">{$t(tab.key)}</span>
          </button>
        {/each}
      </div>
    </div>

    <div
      id="roulette-panel"
      role="tabpanel"
      aria-labelledby={`roulette-tab-${activeTab}`}
    >
      <div class="grid grid-cols-1 gap-8 lg:grid-cols-[minmax(0,1fr)_minmax(360px,400px)] lg:items-start lg:gap-10">
        <!-- Wheel column -->
        <section class="flex min-w-0 flex-col items-center" aria-label={$t('roulette.title')}>
          <div class="w-full max-w-[520px]">
            <RouletteWheel
              bind:this={wheelRef}
              items={wheelItems}
              {accent}
              labels={wheelLabels}
              loading={loading}
              spinDisabled={spinning || loading}
              onSpin={doSpin}
              onSpinEnd={finalizeSpin}
            />

            <div class="mt-5 flex justify-center md:mt-6">
              <button
                type="button"
                class="spin-cta"
                onclick={doSpin}
                disabled={spinning || loading}
                aria-busy={spinning || loading}
              >
                {#if loading}
                  <LoaderCircle size={20} class="animate-spin" aria-hidden="true" />
                  <span>{$t('roulette.loading')}</span>
                {:else if spinning}
                  <RotateCw size={20} class="animate-spin" aria-hidden="true" />
                  <span>{$t('roulette.spinning')}</span>
                {:else if result}
                  <RotateCw size={20} aria-hidden="true" />
                  <span>{$t('roulette.spin_again')}</span>
                {:else}
                  <Dices size={20} aria-hidden="true" />
                  <span>{$t('roulette.spin')}</span>
                {/if}
              </button>
            </div>

            {#if error}
              <div class="error-box" role="alert">
                <AlertCircle size={18} class="mt-0.5 shrink-0" aria-hidden="true" />
                <div class="min-w-0 flex-1">
                  <div class="error-box__title">{$t('roulette.error')}</div>
                  <div class="error-box__detail">{error}</div>
                  <button
                    type="button"
                    class="error-box__retry"
                    onclick={doSpin}
                    disabled={spinning || loading}
                  >
                    <RotateCw size={13} aria-hidden="true" />
                    <span>{$t('roulette.error_retry')}</span>
                  </button>
                </div>
              </div>
            {/if}
          </div>
        </section>

        <!-- Result column (sticky on desktop) -->
        <aside class="min-w-0 lg:sticky lg:top-4 lg:self-start" aria-label={$t('roulette.result_title')}>
          {#if result}
            <article class="result-card">
              <div class="result-card__bar" aria-hidden="true"></div>
              <div class="result-card__head">
                <span class="result-card__eyebrow">
                  <Sparkles size={13} aria-hidden="true" />
                  <span>{$t('roulette.result_title')}</span>
                </span>
                {#if result.source}
                  <span class="result-card__source">{sourceLabel(result.source)}</span>
                {/if}
              </div>

              <div class="result-card__body">
                <div class="result-poster">
                  <span class="result-poster__fallback" aria-hidden="true"><Dices size={34} /></span>
                  {#if resultPoster}
                    {#key resultPoster}
                      <img
                        class="result-poster__img"
                        src={resultPoster}
                        alt={result.title}
                        referrerpolicy="no-referrer"
                        onerror={(event) => {
                          (event.currentTarget as HTMLImageElement).style.visibility = 'hidden';
                        }}
                      />
                    {/key}
                  {/if}
                  <span class="result-poster__gloss" aria-hidden="true"></span>
                </div>

                <div class="result-card__info">
                  <h2 class="result-card__title">{result.title}</h2>
                  {#if result.original_title && result.original_title !== result.title}
                    <p class="result-card__original">{result.original_title}</p>
                  {/if}

                  <div class="result-meta">
                    {#if result.year != null}
                      <span class="result-meta__item">{result.year}</span>
                    {/if}
                    {#if result.rating != null}
                      <span class="result-meta__item result-meta__item--rating">
                        <Star size={13} fill="currentColor" aria-hidden="true" />
                        {formatRating(result.rating)}
                      </span>
                    {/if}
                    {#if result.runtime != null && formatRuntime(result.runtime)}
                      <span class="result-meta__item">
                        <Clock size={13} aria-hidden="true" />
                        {formatRuntime(result.runtime)}
                      </span>
                    {/if}
                    {#if result.episodes != null && result.episodes > 0}
                      <span class="result-meta__item">
                        <ListVideo size={13} aria-hidden="true" />
                        {result.episodes} {$t('roulette.episodes_short')}
                      </span>
                    {/if}
                    {#if formatFormat(result.format)}
                      <span class="result-meta__pill">{formatFormat(result.format)}</span>
                    {/if}
                  </div>

                  {#if result.genres.length > 0}
                    <div class="genre-row">
                      {#each result.genres.slice(0, 5) as genre, i (i + ':' + genre)}
                        <span class="genre-chip">{genre}</span>
                      {/each}
                    </div>
                  {/if}
                </div>
              </div>

              {#if result.overview}
                <p class="result-overview" title={result.overview}>{result.overview}</p>
              {/if}

              {#if addError}
                <div class="add-error" role="alert">
                  <AlertCircle size={14} class="mt-0.5 shrink-0" aria-hidden="true" />
                  <span class="min-w-0 break-words">{addError}</span>
                </div>
              {/if}

              <div class="result-card__rule" aria-hidden="true"></div>

              <div class="result-actions">
                {#if checkingLibrary}
                  <span class="lib-chip lib-chip--checking">
                    <LoaderCircle size={16} class="animate-spin" aria-hidden="true" />
                    <span>{$t('roulette.checking_library')}</span>
                  </span>
                {:else if inLibrary || added}
                  <span class="lib-chip lib-chip--in">
                    <CircleCheckBig size={16} aria-hidden="true" />
                    <span>{$t(added ? 'roulette.added' : 'roulette.already_in_library')}</span>
                  </span>
                {:else}
                  <div class="result-actions__add" aria-busy={adding}>
                    <button
                      type="button"
                      class="btn-soft"
                      onclick={() => result && addToLibrary(result, 'planned')}
                      disabled={adding}
                    >
                      <BookmarkPlus size={16} aria-hidden="true" />
                      <span>{$t('roulette.add_planned')}</span>
                    </button>
                    <button
                      type="button"
                      class="btn-soft"
                      onclick={() => result && addToLibrary(result, 'watching')}
                      disabled={adding}
                    >
                      <CirclePlay size={16} aria-hidden="true" />
                      <span>{$t('roulette.add_watching')}</span>
                    </button>
                  </div>
                {/if}

                {#if result.media_type !== 'anime' || result.mal_id}
                  <button
                    type="button"
                    class="btn-primary"
                    onclick={() => result && openCard(result)}
                  >
                    <span>{$t('roulette.open_card')}</span>
                    <ArrowUpRight size={17} aria-hidden="true" />
                  </button>
                {/if}
              </div>
            </article>
          {:else}
            <div class="result-placeholder" class:is-busy={spinning || loading}>
              <span class="result-placeholder__reel" aria-hidden="true">
                {#if spinning || loading}
                  <LoaderCircle size={28} class="animate-spin" />
                {:else}
                  <Clapperboard size={28} />
                {/if}
              </span>
              <span class="result-placeholder__eyebrow">{$t('roulette.result_title')}</span>
              <p class="result-placeholder__text">{placeholderText}</p>
            </div>
          {/if}
        </aside>
      </div>

      <!-- Per-tab persistent history -->
      <section class="history-panel" aria-labelledby="roulette-history-title">
        <div class="history-head">
          <div class="history-title-wrap">
            <History size={15} aria-hidden="true" />
            <h2 id="roulette-history-title" class="history-title">{$t('roulette.history_title')}</h2>
          </div>
          {#if history.length > 0}
            <button
              type="button"
              class="history-clear"
              onclick={clearHistory}
              disabled={spinning || loading}
              aria-label={$t('roulette.history_clear_label')}
            >
              <Trash2 size={13} aria-hidden="true" />
              <span>{$t('roulette.history_clear')}</span>
            </button>
          {/if}
        </div>

        {#if history.length === 0}
          <p class="history-empty">{$t('roulette.history_empty')}</p>
        {:else}
          <div class="history-row">
            {#each history as entry (entry.ts + ':' + itemKey(entry))}
              <button
                type="button"
                class="history-item"
                class:is-active={selectedHistoryTs === entry.ts}
                onclick={() => selectHistory(entry)}
                disabled={spinning || loading}
                title={entry.title}
                aria-label={entry.title}
              >
                <span class="history-poster">
                  <span class="history-poster__fallback" aria-hidden="true"><Dices size={20} /></span>
                  {#if displayPoster(entry)}
                    {#key displayPoster(entry)}
                      <img
                        src={displayPoster(entry)}
                        alt=""
                        referrerpolicy="no-referrer"
                        onerror={(event) => {
                          (event.currentTarget as HTMLImageElement).style.visibility = 'hidden';
                        }}
                      />
                    {/key}
                  {/if}
                </span>
                <span class="history-name">{entry.title}</span>
                {#if entry.year != null}
                  <span class="history-year">{entry.year}</span>
                {/if}
              </button>
            {/each}
          </div>
        {/if}
      </section>
    </div>
  </div>
</div>

<style>
  .roulette-page {
    --accent-ink: color-mix(in srgb, var(--accent) 76%, #fff4dc);
    --accent-contrast: #1a1004;
    --accent-soft: color-mix(in srgb, var(--accent) 14%, transparent);
    --panel-bg: color-mix(in srgb, var(--color-surface) 88%, transparent);
    --panel-strong: color-mix(in srgb, var(--color-surface) 97%, var(--accent) 3%);
    --danger: #f87171;
    --danger-bg: rgba(248, 113, 113, 0.1);
    --danger-border: rgba(248, 113, 113, 0.32);
    --success: #4ade80;
    --success-bg: rgba(74, 222, 128, 0.1);
    --success-border: rgba(74, 222, 128, 0.32);
    --atmo-vignette: rgba(0, 0, 0, 0.52);
    --panel-shadow: 0 24px 48px -32px rgba(0, 0, 0, 0.7);
    --result-shadow:
      0 34px 64px -38px rgba(0, 0, 0, 0.85),
      0 0 56px -32px color-mix(in srgb, var(--accent) 55%, transparent);
  }

  :global([data-theme='light']) .roulette-page {
    --accent-ink: color-mix(in srgb, var(--accent) 46%, #201307);
    --accent-soft: color-mix(in srgb, var(--accent) 12%, transparent);
    --panel-bg: color-mix(in srgb, var(--color-surface) 90%, transparent);
    --danger: #b91c1c;
    --danger-bg: rgba(185, 28, 28, 0.07);
    --danger-border: rgba(185, 28, 28, 0.26);
    --success: #15803d;
    --success-bg: rgba(21, 128, 61, 0.08);
    --success-border: rgba(21, 128, 61, 0.26);
    --atmo-vignette: rgba(82, 54, 22, 0.1);
    --panel-shadow: 0 24px 44px -34px rgba(82, 54, 22, 0.4);
    --result-shadow:
      0 30px 55px -36px rgba(82, 54, 22, 0.45),
      0 0 50px -30px color-mix(in srgb, var(--accent) 35%, transparent);
  }

  /* ---------------------------------- Atmosphere --------------------------- */
  .roulette-atmo {
    position: absolute;
    inset: -0.5rem -0.5rem -0.75rem;
    z-index: 0;
    overflow: hidden;
    border-radius: 2.25rem;
    pointer-events: none;
  }

  .roulette-atmo__spot {
    position: absolute;
    inset: -25% -20% auto -20%;
    height: 125%;
    background: radial-gradient(
      ellipse 55% 52% at 36% 16%,
      color-mix(in srgb, var(--accent) 19%, transparent) 0%,
      transparent 66%
    );
  }

  .roulette-atmo__warm {
    position: absolute;
    inset: 0;
    background: radial-gradient(
      ellipse 42% 36% at 82% 15%,
      color-mix(in srgb, #f1c77a 12%, transparent) 0%,
      transparent 70%
    );
  }

  .roulette-atmo__vignette {
    position: absolute;
    inset: 0;
    background: radial-gradient(
      ellipse 115% 90% at 50% 40%,
      transparent 50%,
      var(--atmo-vignette) 100%
    );
  }

  .roulette-atmo__grain {
    position: absolute;
    inset: 0;
    opacity: 0.045;
    background-image: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 200 200'%3E%3Cfilter id='n'%3E%3CfeTurbulence type='fractalNoise' baseFrequency='0.9' numOctaves='3' stitchTiles='stitch'/%3E%3C/filter%3E%3Crect width='100%25' height='100%25' filter='url(%23n)'/%3E%3C/svg%3E");
    background-size: 180px 180px;
    mix-blend-mode: overlay;
  }

  .film-strip {
    display: none;
    position: absolute;
    top: 5%;
    bottom: 3%;
    width: 16px;
    opacity: 0.42;
    background-image: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='16' height='24' viewBox='0 0 16 24'%3E%3Crect width='16' height='24' rx='3' fill='%2323190f'/%3E%3Crect x='2.5' y='4' width='4.5' height='6' rx='1.3' fill='%23d9b16c' fill-opacity='.6'/%3E%3Crect x='9' y='4' width='4.5' height='6' rx='1.3' fill='%23d9b16c' fill-opacity='.6'/%3E%3Crect x='2.5' y='14' width='4.5' height='6' rx='1.3' fill='%23d9b16c' fill-opacity='.6'/%3E%3Crect x='9' y='14' width='4.5' height='6' rx='1.3' fill='%23d9b16c' fill-opacity='.6'/%3E%3C/svg%3E");
    background-repeat: repeat-y;
    background-size: 16px 24px;
    -webkit-mask-image: linear-gradient(to bottom, transparent, #000 10%, #000 90%, transparent);
    mask-image: linear-gradient(to bottom, transparent, #000 10%, #000 90%, transparent);
  }

  .film-strip--left {
    left: 0;
  }

  .film-strip--right {
    right: 0;
  }

  .mote {
    position: absolute;
    border-radius: 50%;
    background: radial-gradient(circle, rgba(255, 226, 170, 0.58) 0%, transparent 70%);
    opacity: 0.3;
    animation-name: moteDrift;
    animation-timing-function: ease-in-out;
    animation-iteration-count: infinite;
    animation-direction: alternate;
  }

  @keyframes moteDrift {
    from {
      transform: translate3d(0, 0, 0);
      opacity: 0.16;
    }
    to {
      transform: translate3d(var(--mote-drift, 12px), -22px, 0);
      opacity: 0.46;
    }
  }

  @media (min-width: 1320px) {
    .film-strip {
      display: block;
    }
  }

  /* ------------------------------------ Tabs ------------------------------- */
  .roulette-tabs {
    display: inline-flex;
    align-items: center;
    gap: 0.28rem;
    padding: 0.32rem;
    border-radius: 1rem;
    background: var(--panel-bg);
    border: 1px solid var(--color-border);
    box-shadow:
      var(--panel-shadow),
      inset 0 1px 0 rgba(255, 255, 255, 0.05);
    -webkit-backdrop-filter: blur(10px);
    backdrop-filter: blur(10px);
  }

  .roulette-tab {
    position: relative;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 0.5rem;
    min-height: 2.65rem;
    padding: 0.55rem 0.95rem;
    border: 0;
    border-radius: 0.78rem;
    background: transparent;
    color: var(--color-text-secondary);
    font-family: var(--font-sans, 'Inter', system-ui, sans-serif);
    font-size: 0.875rem;
    font-weight: 600;
    line-height: 1;
    cursor: pointer;
    -webkit-tap-highlight-color: transparent;
    transition:
      color 0.22s ease,
      background 0.22s ease,
      box-shadow 0.28s ease,
      transform 0.16s ease;
  }

  .roulette-tab:hover:not(:disabled):not(.is-active) {
    color: var(--color-text-primary);
    background: color-mix(in srgb, var(--color-text-primary) 7%, transparent);
  }

  .roulette-tab:active:not(:disabled) {
    transform: translateY(1px);
  }

  .roulette-tab:focus-visible {
    outline: 2px solid var(--tab-accent, var(--accent));
    outline-offset: 2px;
  }

  .roulette-tab.is-active {
    color: var(--accent-contrast);
    background: linear-gradient(
      180deg,
      color-mix(in srgb, var(--tab-accent) 80%, #fff 20%) 0%,
      var(--tab-accent) 44%,
      color-mix(in srgb, var(--tab-accent) 72%, #3a1e00) 100%
    );
    box-shadow:
      0 12px 24px -14px var(--tab-accent),
      inset 0 1px 0 rgba(255, 255, 255, 0.45);
  }

  .roulette-tab:disabled {
    opacity: 0.55;
    cursor: not-allowed;
  }

  .roulette-tab__icon {
    display: inline-flex;
  }

  .roulette-tab__label {
    display: none;
  }

  @media (min-width: 480px) {
    .roulette-tab {
      padding-inline: 1.1rem;
    }

    .roulette-tab__label {
      display: inline;
    }
  }

  /* ------------------------------- Spin button ----------------------------- */
  .spin-cta {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 0.6rem;
    max-width: 100%;
    min-height: 3.4rem;
    padding: 0.85rem clamp(1.4rem, 5vw, 2.4rem);
    border-radius: 999px;
    border: 1px solid color-mix(in srgb, var(--accent) 42%, #ffe8b0);
    background:
      linear-gradient(180deg, rgba(255, 250, 235, 0.5) 0%, transparent 34%),
      linear-gradient(
        180deg,
        color-mix(in srgb, var(--accent) 82%, #fff 18%) 0%,
        var(--accent) 48%,
        color-mix(in srgb, var(--accent) 70%, #1f1308) 100%
      );
    color: var(--accent-contrast);
    font-family: var(--font-display, 'Geist', system-ui, sans-serif);
    font-weight: 700;
    font-size: clamp(0.95rem, 2.8vw, 1.06rem);
    line-height: 1.15;
    letter-spacing: 0.035em;
    text-align: center;
    cursor: pointer;
    box-shadow:
      0 18px 36px -16px color-mix(in srgb, var(--accent) 60%, transparent),
      0 8px 22px -10px rgba(0, 0, 0, 0.65),
      inset 0 1px 0 rgba(255, 255, 255, 0.55),
      inset 0 -2px 4px rgba(60, 25, 0, 0.35);
    transition:
      transform 0.18s ease,
      filter 0.18s ease,
      box-shadow 0.25s ease;
  }

  .spin-cta:hover:not(:disabled) {
    filter: brightness(1.07);
    transform: translateY(-1px);
  }

  .spin-cta:active:not(:disabled) {
    transform: translateY(0) scale(0.98);
  }

  .spin-cta:focus-visible {
    outline: 2px solid var(--accent-ink);
    outline-offset: 3px;
  }

  .spin-cta:disabled {
    cursor: progress;
    filter: saturate(0.78);
    opacity: 0.92;
  }

  /* ---------------------------------- Errors ------------------------------- */
  .error-box {
    display: flex;
    align-items: flex-start;
    gap: 0.65rem;
    width: 100%;
    max-width: 30rem;
    margin: 1rem auto 0;
    padding: 0.85rem 0.95rem;
    border-radius: 0.9rem;
    background: var(--danger-bg);
    border: 1px solid var(--danger-border);
    color: var(--danger);
    font-size: 0.82rem;
    line-height: 1.4;
    text-align: left;
  }

  .error-box__title {
    font-weight: 700;
  }

  .error-box__detail {
    margin-top: 0.15rem;
    color: color-mix(in srgb, var(--danger) 82%, var(--color-text-secondary));
    overflow-wrap: anywhere;
  }

  .error-box__retry {
    display: inline-flex;
    align-items: center;
    gap: 0.35rem;
    margin-top: 0.55rem;
    padding: 0.35rem 0.65rem;
    border-radius: 0.55rem;
    border: 1px solid var(--danger-border);
    background: transparent;
    color: var(--danger);
    font: inherit;
    font-size: 0.76rem;
    font-weight: 600;
    cursor: pointer;
  }

  .error-box__retry:hover:not(:disabled) {
    background: color-mix(in srgb, var(--danger) 10%, transparent);
  }

  .error-box__retry:focus-visible {
    outline: 2px solid var(--danger);
    outline-offset: 2px;
  }

  .error-box__retry:disabled {
    opacity: 0.55;
    cursor: not-allowed;
  }

  /* ------------------------------ Result placeholder ----------------------- */
  .result-placeholder {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 0.9rem;
    min-height: 400px;
    padding: 2rem 1.5rem;
    border-radius: 1.5rem;
    border: 1px dashed color-mix(in srgb, var(--accent) 30%, var(--color-border));
    background:
      radial-gradient(120% 100% at 50% 0%, var(--accent-soft) 0%, transparent 55%),
      var(--color-surface);
    box-shadow: var(--panel-shadow);
    text-align: center;
  }

  .result-placeholder__reel {
    display: grid;
    place-items: center;
    width: 4.25rem;
    height: 4.25rem;
    border-radius: 50%;
    border: 1px solid color-mix(in srgb, var(--accent) 32%, var(--color-border));
    background: radial-gradient(
      circle at 35% 25%,
      color-mix(in srgb, var(--accent) 20%, var(--color-surface)) 0%,
      var(--color-surface) 75%
    );
    color: var(--accent-ink);
    box-shadow:
      0 0 0 6px color-mix(in srgb, var(--accent) 6%, transparent),
      0 14px 24px -16px rgba(0, 0, 0, 0.6);
  }

  .result-placeholder__eyebrow {
    font-family: var(--font-display, 'Geist', system-ui, sans-serif);
    font-size: 0.66rem;
    font-weight: 700;
    letter-spacing: 0.2em;
    text-transform: uppercase;
    color: var(--color-text-muted);
  }

  .result-placeholder__text {
    margin: 0;
    max-width: 17rem;
    font-size: 0.92rem;
    line-height: 1.45;
    color: var(--color-text-secondary);
    overflow-wrap: anywhere;
  }

  @media (max-width: 1023px) {
    .result-placeholder {
      min-height: 190px;
      padding: 1.5rem 1rem;
    }
  }

  /* -------------------------------- Result card ---------------------------- */
  .result-card {
    --pad-x: 1.3rem;
    position: relative;
    overflow: hidden;
    border-radius: 1.5rem;
    border: 1px solid color-mix(in srgb, var(--accent) 34%, var(--color-border));
    background:
      radial-gradient(120% 75% at 100% 0%, var(--accent-soft) 0%, transparent 55%),
      linear-gradient(180deg, var(--color-surface) 0%, var(--panel-strong) 100%);
    box-shadow:
      var(--result-shadow),
      inset 0 1px 0 rgba(255, 255, 255, 0.06);
    animation: resultIn 0.55s cubic-bezier(0.22, 0.9, 0.3, 1) both;
  }

  @keyframes resultIn {
    from {
      opacity: 0;
      transform: translateY(14px) scale(0.985);
    }
    to {
      opacity: 1;
      transform: translateY(0) scale(1);
    }
  }

  .result-card__bar {
    height: 3px;
    background: linear-gradient(
      90deg,
      transparent,
      var(--accent) 22%,
      #ffe9b8 50%,
      var(--accent) 78%,
      transparent
    );
    opacity: 0.9;
  }

  .result-card__head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.75rem;
    padding: 1.05rem var(--pad-x) 0;
  }

  .result-card__eyebrow {
    display: inline-flex;
    align-items: center;
    gap: 0.45rem;
    font-family: var(--font-display, 'Geist', system-ui, sans-serif);
    font-size: 0.7rem;
    font-weight: 700;
    letter-spacing: 0.16em;
    line-height: 1.2;
    text-transform: uppercase;
    color: var(--accent-ink);
  }

  .result-card__source {
    flex: none;
    padding: 0.3rem 0.55rem;
    border-radius: 999px;
    border: 1px solid var(--color-border);
    background: var(--panel-bg);
    color: var(--color-text-muted);
    font-size: 0.62rem;
    font-weight: 700;
    line-height: 1;
    letter-spacing: 0.1em;
    text-transform: uppercase;
  }

  .result-card__body {
    display: flex;
    align-items: flex-start;
    gap: 1.1rem;
    padding: 0.95rem var(--pad-x) 0;
  }

  .result-poster {
    position: relative;
    flex: 0 0 auto;
    width: clamp(104px, 34%, 140px);
    aspect-ratio: 2 / 3;
    overflow: hidden;
    border-radius: 0.95rem;
    border: 1px solid color-mix(in srgb, var(--accent) 36%, var(--color-border));
    background: radial-gradient(
      circle at 35% 25%,
      color-mix(in srgb, var(--accent) 28%, #2a1d12) 0%,
      #130d09 70%
    );
    box-shadow:
      0 20px 28px -18px rgba(0, 0, 0, 0.8),
      inset 0 0 0 1px rgba(255, 255, 255, 0.07);
  }

  .result-poster__fallback {
    position: absolute;
    inset: 0;
    display: grid;
    place-items: center;
    color: rgba(255, 232, 196, 0.45);
  }

  .result-poster__img {
    position: absolute;
    inset: 0;
    z-index: 1;
    display: block;
    width: 100%;
    height: 100%;
    object-fit: cover;
  }

  .result-poster__gloss {
    position: absolute;
    inset: 0;
    z-index: 2;
    pointer-events: none;
    background:
      linear-gradient(
        180deg,
        rgba(255, 255, 255, 0.12) 0%,
        transparent 30%,
        transparent 72%,
        rgba(0, 0, 0, 0.35) 100%
      ),
      linear-gradient(120deg, transparent 40%, rgba(255, 255, 255, 0.1) 48%, transparent 56%);
  }

  .result-card__info {
    display: flex;
    flex: 1;
    flex-direction: column;
    gap: 0.5rem;
    min-width: 0;
  }

  .result-card__title {
    margin: 0;
    display: -webkit-box;
    -webkit-box-orient: vertical;
    -webkit-line-clamp: 4;
    line-clamp: 4;
    overflow: hidden;
    overflow-wrap: anywhere;
    font-family: var(--font-display, 'Geist', system-ui, sans-serif);
    font-size: clamp(1.25rem, 2.2vw, 1.6rem);
    font-weight: 700;
    line-height: 1.12;
    letter-spacing: -0.01em;
    color: var(--accent-ink);
  }

  .result-card__original {
    margin: 0;
    overflow: hidden;
    font-size: 0.78rem;
    line-height: 1.25;
    color: var(--color-text-muted);
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .result-meta {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.35rem 0.75rem;
    margin-top: 0.15rem;
    font-size: 0.8rem;
    color: var(--color-text-secondary);
  }

  .result-meta__item {
    display: inline-flex;
    align-items: center;
    gap: 0.3rem;
    line-height: 1.2;
  }

  .result-meta__item--rating {
    color: var(--color-gold);
    font-weight: 600;
  }

  .result-meta__pill {
    padding: 0.16rem 0.45rem;
    border-radius: 0.4rem;
    border: 1px solid var(--color-border);
    background: var(--panel-bg);
    color: var(--color-text-secondary);
    font-size: 0.68rem;
    font-weight: 600;
    line-height: 1.2;
    letter-spacing: 0.04em;
  }

  .genre-row {
    display: flex;
    flex-wrap: wrap;
    gap: 0.3rem;
    margin-top: 0.1rem;
  }

  .genre-chip {
    padding: 0.25rem 0.55rem;
    border-radius: 999px;
    border: 1px solid color-mix(in srgb, var(--accent) 22%, var(--color-border));
    background: var(--accent-soft);
    color: var(--accent-ink);
    font-size: 0.68rem;
    line-height: 1.2;
  }

  .result-overview {
    margin: 0;
    padding: 0.95rem var(--pad-x) 0;
    display: -webkit-box;
    -webkit-box-orient: vertical;
    -webkit-line-clamp: 5;
    line-clamp: 5;
    overflow: hidden;
    font-size: 0.86rem;
    line-height: 1.55;
    color: var(--color-text-secondary);
    overflow-wrap: anywhere;
  }

  .add-error {
    display: flex;
    align-items: flex-start;
    gap: 0.5rem;
    margin: 0.95rem var(--pad-x) 0;
    padding: 0.65rem 0.8rem;
    border-radius: 0.75rem;
    background: var(--danger-bg);
    border: 1px solid var(--danger-border);
    color: var(--danger);
    font-size: 0.78rem;
    line-height: 1.4;
  }

  .result-card__rule {
    height: 1px;
    margin: 1.05rem var(--pad-x) 0;
    background: repeating-linear-gradient(
      90deg,
      color-mix(in srgb, var(--accent) 34%, var(--color-border)) 0 6px,
      transparent 6px 11px
    );
    opacity: 0.8;
  }

  .result-actions {
    display: flex;
    flex-direction: column;
    gap: 0.55rem;
    padding: 0.95rem var(--pad-x) 1.3rem;
  }

  .result-actions__add {
    display: flex;
    gap: 0.5rem;
  }

  .btn-soft {
    display: inline-flex;
    flex: 1;
    align-items: center;
    justify-content: center;
    gap: 0.4rem;
    min-height: 2.6rem;
    padding: 0.55rem 0.7rem;
    border-radius: 0.8rem;
    border: 1px solid var(--color-border);
    background: color-mix(in srgb, var(--color-surface) 88%, var(--accent) 4%);
    color: var(--color-text-primary);
    font-family: var(--font-sans, 'Inter', system-ui, sans-serif);
    font-size: 0.8rem;
    font-weight: 600;
    line-height: 1.2;
    cursor: pointer;
    transition:
      border-color 0.2s ease,
      color 0.2s ease,
      background 0.2s ease,
      transform 0.15s ease;
  }

  .btn-soft:hover:not(:disabled) {
    border-color: color-mix(in srgb, var(--accent) 55%, var(--color-border));
    background: var(--accent-soft);
    color: var(--accent-ink);
  }

  .btn-soft:active:not(:disabled) {
    transform: translateY(1px);
  }

  .btn-soft:disabled {
    opacity: 0.55;
    cursor: progress;
  }

  .btn-primary {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 0.45rem;
    min-height: 2.85rem;
    padding: 0.65rem 1rem;
    border-radius: 0.85rem;
    border: 1px solid color-mix(in srgb, var(--accent) 50%, #ffe8b0);
    background: linear-gradient(
      180deg,
      color-mix(in srgb, var(--accent) 80%, #fff 20%) 0%,
      var(--accent) 48%,
      color-mix(in srgb, var(--accent) 70%, #2a1600) 100%
    );
    color: var(--accent-contrast);
    font-family: var(--font-display, 'Geist', system-ui, sans-serif);
    font-size: 0.88rem;
    font-weight: 700;
    line-height: 1.2;
    letter-spacing: 0.02em;
    cursor: pointer;
    box-shadow:
      0 12px 24px -14px color-mix(in srgb, var(--accent) 70%, transparent),
      inset 0 1px 0 rgba(255, 255, 255, 0.4);
    transition:
      filter 0.18s ease,
      transform 0.15s ease;
  }

  .btn-primary:hover {
    filter: brightness(1.07);
  }

  .btn-primary:active {
    transform: translateY(1px);
  }

  .btn-soft:focus-visible,
  .btn-primary:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }

  .lib-chip {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 0.45rem;
    min-height: 2.6rem;
    padding: 0.55rem 0.8rem;
    border-radius: 0.8rem;
    font-size: 0.82rem;
    font-weight: 600;
    line-height: 1.2;
    text-align: center;
  }

  .lib-chip--checking {
    border: 1px solid var(--color-border);
    background: var(--panel-bg);
    color: var(--color-text-secondary);
  }

  .lib-chip--in {
    border: 1px solid var(--success-border);
    background: var(--success-bg);
    color: var(--success);
  }

  @media (max-width: 480px) {
    .result-card {
      --pad-x: 1rem;
    }

    .result-card__body {
      gap: 0.9rem;
    }

    .result-poster {
      width: 108px;
    }
  }

  /* --------------------------------- History ------------------------------- */
  .history-panel {
    margin-top: 2rem;
    padding: 1.1rem 1.2rem 1.15rem;
    border-radius: 1.4rem;
    border: 1px solid var(--color-border);
    background: var(--panel-bg);
    box-shadow: var(--panel-shadow);
  }

  @media (min-width: 1024px) {
    .history-panel {
      margin-top: 2.5rem;
      padding: 1.25rem 1.4rem 1.35rem;
    }
  }

  .history-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.75rem;
    margin-bottom: 0.85rem;
  }

  .history-title-wrap {
    display: flex;
    align-items: center;
    gap: 0.5rem;
    color: var(--color-text-secondary);
  }

  .history-title {
    margin: 0;
    font-family: var(--font-display, 'Geist', system-ui, sans-serif);
    font-size: 0.76rem;
    font-weight: 700;
    line-height: 1.2;
    letter-spacing: 0.14em;
    text-transform: uppercase;
    color: var(--color-text-secondary);
  }

  .history-clear {
    display: inline-flex;
    align-items: center;
    gap: 0.3rem;
    padding: 0.3rem 0.55rem;
    border-radius: 0.5rem;
    border: 1px solid transparent;
    background: transparent;
    color: var(--color-text-muted);
    font: inherit;
    font-size: 0.72rem;
    font-weight: 600;
    cursor: pointer;
    transition:
      color 0.2s ease,
      border-color 0.2s ease,
      background 0.2s ease;
  }

  .history-clear:hover:not(:disabled) {
    color: var(--danger);
    border-color: var(--danger-border);
    background: var(--danger-bg);
  }

  .history-clear:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }

  .history-clear:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }

  .history-empty {
    margin: 0;
    padding: 0.65rem 0 0.45rem;
    font-size: 0.82rem;
    color: var(--color-text-muted);
  }

  .history-row {
    display: grid;
    grid-auto-flow: column;
    grid-auto-columns: 96px;
    gap: 0.8rem;
    overflow-x: auto;
    padding: 0.15rem 0.15rem 0.55rem;
    scrollbar-width: thin;
  }

  @media (min-width: 640px) {
    .history-row {
      grid-auto-columns: 104px;
      gap: 0.9rem;
    }
  }

  .history-item {
    display: flex;
    flex-direction: column;
    gap: 0.35rem;
    padding: 0;
    border: 0;
    border-radius: 0.75rem;
    background: transparent;
    color: inherit;
    font: inherit;
    text-align: left;
    cursor: pointer;
    -webkit-tap-highlight-color: transparent;
  }

  .history-item:disabled {
    opacity: 0.6;
    cursor: not-allowed;
  }

  .history-poster {
    position: relative;
    display: block;
    width: 100%;
    aspect-ratio: 2 / 3;
    overflow: hidden;
    border-radius: 0.7rem;
    border: 1px solid var(--color-border);
    background: radial-gradient(
      circle at 35% 25%,
      color-mix(in srgb, var(--accent) 20%, #2a1d12) 0%,
      #130d09 70%
    );
    box-shadow: 0 10px 18px -12px rgba(0, 0, 0, 0.6);
    transition:
      border-color 0.2s ease,
      box-shadow 0.2s ease,
      transform 0.2s ease;
  }

  .history-item:hover:not(:disabled) .history-poster {
    border-color: color-mix(in srgb, var(--accent) 50%, var(--color-border));
    transform: translateY(-2px);
  }

  .history-item:focus-visible {
    outline: none;
  }

  .history-item:focus-visible .history-poster {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }

  .history-item.is-active .history-poster {
    border-color: var(--accent);
    box-shadow:
      0 0 0 1px var(--accent),
      0 0 22px -6px color-mix(in srgb, var(--accent) 60%, transparent);
  }

  .history-poster__fallback {
    position: absolute;
    inset: 0;
    display: grid;
    place-items: center;
    color: rgba(255, 232, 196, 0.4);
  }

  .history-poster img {
    position: absolute;
    inset: 0;
    z-index: 1;
    display: block;
    width: 100%;
    height: 100%;
    object-fit: cover;
  }

  .history-name {
    display: -webkit-box;
    -webkit-box-orient: vertical;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    overflow: hidden;
    overflow-wrap: anywhere;
    font-size: 0.72rem;
    font-weight: 600;
    line-height: 1.25;
    color: var(--color-text-secondary);
  }

  .history-year {
    font-size: 0.65rem;
    line-height: 1;
    letter-spacing: 0.06em;
    color: var(--color-text-muted);
  }

  /* ----------------------------- Reduced motion ---------------------------- */
  @media (prefers-reduced-motion: reduce) {
    .mote {
      animation: none;
      opacity: 0.2;
    }

    .result-card {
      animation: none;
    }

    .roulette-page :global(.animate-spin) {
      animation: none !important;
    }

    .spin-cta,
    .roulette-tab,
    .btn-soft,
    .btn-primary,
    .history-clear,
    .history-poster,
    .history-item {
      transition: none;
    }
  }
</style>
