<script lang="ts">
  import '../app.css';
  import '$lib/i18n';
  import { i18nReady, locales, type Locale } from '$lib/i18n';
  import { locale, t } from 'svelte-i18n';
  import { settings } from '$lib/settings.svelte';
  import { onMount } from 'svelte';
  import { invoke } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';
  import { getCurrentWindow } from '@tauri-apps/api/window';
  import { goto } from '$app/navigation';
  import { page } from '$app/state';

  import '@fontsource/inter/400.css';
  import '@fontsource/inter/500.css';
  import '@fontsource/inter/600.css';
  import '@fontsource/geist/600.css';
  import '@fontsource/geist/700.css';

  import {
    Film, Tv, Clapperboard, BookOpen, FolderHeart,
    Trophy, User, Settings, Search, Info, Loader2, Menu, X, Wifi,
    BarChart3, Dices
  } from 'lucide-svelte';

  import AboutModal from '$lib/components/AboutModal.svelte';
  import SupportModal from '$lib/components/SupportModal.svelte';
  import TitleBar from '$lib/components/TitleBar.svelte';
  import AchievementToast, { type ToastData } from '$lib/components/AchievementToast.svelte';
  import ZhVpnWarning from '$lib/components/ZhVpnWarning.svelte';

  let showAbout = $state(false);
  let showSupport = $state(false);
  let topSearch = $state('');
  let toastQueue: ToastData[] = $state([]);
  let translating = $state(false);
  let sidebarOpen = $state(false);
  let showZhVpnWarning = $state(false);
  let customTitlebar = $state(false);

  type SyncToast = {
    kind: 'done' | 'pairing';
    peer_name?: string;
    pushed?: number;
    pulled?: number;
  };
  let syncToast = $state<SyncToast | null>(null);
  let syncToastTimer: ReturnType<typeof setTimeout> | null = null;
  type PairRequest = { request_id: string; device_id: string; device_name: string };
  let pairRequests = $state<PairRequest[]>([]);
  let respondingPairId = $state<string | null>(null);

  const currentToast = $derived(toastQueue.length > 0 ? toastQueue[0] : null);

  function showSyncToast(data: SyncToast) {
    syncToast = data;
    if (syncToastTimer) clearTimeout(syncToastTimer);
    syncToastTimer = setTimeout(() => { syncToast = null; }, 5000);
  }

  async function respondPairRequest(req: PairRequest, accept: boolean) {
    if (respondingPairId) return;
    respondingPairId = req.request_id;
    try {
      await invoke('sync_respond_pair_request', { requestId: req.request_id, accept });
    } catch (e) {
      console.error('Pair request response failed:', e);
    } finally {
      pairRequests = pairRequests.filter((r) => r.request_id !== req.request_id);
      respondingPairId = null;
    }
  }

  function checkZhVpnWarning(loc: string) {
    if (loc !== 'zh-CN') return;
    if (localStorage.getItem('35mm-zh-vpn-warned') === '1') return;
    showZhVpnWarning = true;
  }

  onMount(() => {
    settings.init();

    // Windows: replace the stock Win32 titlebar with our black one. Native
    // decorations are removed only after the webview is alive, so a slow
    // start never leaves the user with an uncontrollable window.
    if ('__TAURI_INTERNALS__' in window && /Windows/i.test(navigator.userAgent)) {
      (async () => {
        try {
          const win = getCurrentWindow();
          await win.setDecorations(false);
          await win.setShadow(true);
          customTitlebar = true;
        } catch (e) {
          console.warn('Custom Windows titlebar unavailable, keeping native decorations:', e);
        }
      })();
    }

    const initLocale = localStorage.getItem('35mm-locale')
      || (navigator.language.toLowerCase().startsWith('zh') ? 'zh-CN' : '');
    checkZhVpnWarning(initLocale);

    const handleToast = (e: Event) => {
      const customEvent = e as CustomEvent<ToastData>;
      toastQueue = [...toastQueue, customEvent.detail];

      try {
        const audio = new Audio('/achivka.wav');
        audio.volume = 0.5;
        audio.play().catch((err) => {
          console.warn('Achievement sound failed:', err);
        });
      } catch (err) {
        console.warn('Achievement sound error:', err);
      }
    };
    window.addEventListener('achievement-toast', handleToast);

    let unlistenPeerDone: (() => void) | null = null;
    let unlistenAwaiting: (() => void) | null = null;
    let unlistenPairRequest: (() => void) | null = null;
    let unlistenPairResolved: (() => void) | null = null;

    (async () => {
      unlistenPeerDone = await listen<{ peer_name: string; pushed: number; pulled: number; duration_ms: number }>('sync:peer_done', (e) => {
        showSyncToast({
          kind: 'done',
          peer_name: e.payload.peer_name,
          pushed: e.payload.pushed,
          pulled: e.payload.pulled,
        });
      });
      unlistenAwaiting = await listen('sync:awaiting_pairing', () => {
        showSyncToast({ kind: 'pairing' });
      });
      // Входящий запрос на спаривание нужно подтвердить ИМЕННО на этом
      // устройстве. Без согласия пользователя чужой пир не добавится.
      unlistenPairRequest = await listen<PairRequest>('sync:pair_request', (e) => {
        if (!pairRequests.some((r) => r.request_id === e.payload.request_id)) {
          pairRequests = [...pairRequests, e.payload];
        }
      });
      unlistenPairResolved = await listen<{ request_id: string }>('sync:pair_request_resolved', (e) => {
        pairRequests = pairRequests.filter((r) => r.request_id !== e.payload.request_id);
      });
      try {
        const pending = await invoke<PairRequest[]>('sync_get_pending_pair_requests');
        pairRequests = pending ?? [];
      } catch (e) {
        console.warn('Pending pair requests unavailable:', e);
      }
    })();

    return () => {
      window.removeEventListener('achievement-toast', handleToast);
      if (unlistenPeerDone) unlistenPeerDone();
      if (unlistenAwaiting) unlistenAwaiting();
      if (unlistenPairRequest) unlistenPairRequest();
      if (unlistenPairResolved) unlistenPairResolved();
      if (syncToastTimer) clearTimeout(syncToastTimer);
    };
  });

  $effect(() => {
    if (page.url.pathname === '/search') {
      const q = page.url.searchParams.get('q');
      if (q !== null) topSearch = q;
    }
  });

  $effect(() => {
    page.url.pathname;
    sidebarOpen = false;
  });

  $effect(() => {
    const loc = $locale;
    if (!loc) return;
    document.documentElement.lang = loc;
    if (loc === 'zh-CN') {
      checkZhVpnWarning(loc);
    } else if (showZhVpnWarning) {
      showZhVpnWarning = false;
    }
  });

  const navItems = [
    { href: '/profile', key: 'nav.profile', icon: User },
    { href: '/library/movies', key: 'nav.movies', icon: Film },
    { href: '/library/tv', key: 'nav.tv', icon: Tv },
    { href: '/library/anime', key: 'nav.anime', icon: Clapperboard },
    { href: '/diary', key: 'nav.diary', icon: BookOpen },
    { href: '/collections', key: 'nav.collections', icon: FolderHeart },
    { href: '/achievements', key: 'nav.achievements', icon: Trophy },
    { href: '/roulette', key: 'nav.roulette', icon: Dices },
    { href: '/stats', key: 'nav.stats', icon: BarChart3 },
  ];

  async function changeLocale(l: Locale) {
    if (translating || l === $locale) return;
    locale.set(l);
    localStorage.setItem('35mm-locale', l);

    translating = true;
    try {
      await invoke('refresh_titles_language', {
        apiKey: settings.tmdbKey || null,
        locale: l,
      });
    } catch (e) {
      console.error('Failed to refresh titles:', e);
    }
    // Reload so every page re-reads the freshly localised titles from the DB.
    // (Library / title / anime / search pages no longer reload themselves on locale change.)
    window.location.reload();
  }

  function submitTopSearch() {
    const q = topSearch.trim();
    if (!q) return;
    if (page.url.pathname === '/search') {
      goto(`/search?q=${encodeURIComponent(q)}`, { replaceState: true, noScroll: true });
    } else {
      goto(`/search?q=${encodeURIComponent(q)}`);
    }
  }
</script>

<svelte:head>
  <title>{$t('app.name')}</title>
</svelte:head>

{#await i18nReady}
  <div class="min-h-screen bg-ink text-zinc-100 flex items-center justify-center">
    <span class="text-zinc-500">Loading...</span>
  </div>
{:then}
  <div class="h-screen bg-ink text-zinc-100 flex flex-col overflow-hidden">
    {#if customTitlebar}
      <TitleBar />
    {/if}
    <div class="flex-1 min-h-0 flex overflow-hidden">
    {#if sidebarOpen}
      <div
        class="fixed inset-0 z-40 bg-black/60 backdrop-blur-sm md:hidden"
        onclick={() => sidebarOpen = false}
        role="presentation"
      ></div>
    {/if}

    <aside
      class="fixed md:static inset-y-0 left-0 z-50 w-64 bg-ink-light border-r border-border flex flex-col transform transition-transform duration-300 ease-out
             {sidebarOpen ? 'translate-x-0' : '-translate-x-full'} md:translate-x-0
             pt-[env(safe-area-inset-top)] pb-[env(safe-area-inset-bottom)]"
    >
      <div class="p-6 border-b border-border flex items-center justify-between">
        <div>
          <h1 class="font-display text-2xl font-bold tracking-tight">
            35<span class="text-gold">mm</span> Club
          </h1>
          <p class="text-xs text-zinc-500 mt-1">{$t('app.tagline')}</p>
        </div>
        <button
          onclick={() => sidebarOpen = false}
          class="md:hidden text-zinc-400 hover:text-zinc-100"
          aria-label="Close menu"
        >
          <X size={22} />
        </button>
      </div>

      <nav class="flex-1 p-4 space-y-1 overflow-y-auto">
        {#each navItems as item}
          <a
            href={item.href}
            class="flex items-center gap-3 px-3 py-2 rounded-lg text-sm text-zinc-400 hover:text-zinc-100 hover:bg-surface transition-colors duration-200"
          >
            <svelte:component this={item.icon} size={18} />
            <span>{$t(item.key)}</span>
          </a>
        {/each}
      </nav>

      <div class="p-4 border-t border-border">
        <a
          href="/settings"
          class="flex items-center gap-3 px-3 py-2 rounded-lg text-sm text-zinc-400 hover:text-zinc-100 hover:bg-surface transition-colors duration-200"
        >
          <Settings size={18} />
          <span>{$t('nav.settings')}</span>
        </a>
      </div>
    </aside>

    <main class="flex-1 overflow-auto min-w-0 flex flex-col h-full">
      <header class="sticky top-0 z-10 bg-ink/80 backdrop-blur-sm border-b border-border px-3 md:px-8 py-3 md:py-4 pt-[max(0.75rem,env(safe-area-inset-top))]">
        <div class="flex items-center gap-2 md:gap-3">
          <button
            onclick={() => sidebarOpen = true}
            class="md:hidden w-9 h-9 flex items-center justify-center rounded-lg bg-surface border border-border text-zinc-400 hover:text-gold transition-colors shrink-0"
            aria-label="Open menu"
          >
            <Menu size={20} />
          </button>

          <div class="relative flex-1 min-w-0">
            <Search size={18} class="absolute left-3 top-1/2 -translate-y-1/2 text-zinc-500" />
            <input
              type="text"
              placeholder={$t('nav.search_placeholder')}
              bind:value={topSearch}
              onkeydown={(e) => e.key === 'Enter' && submitTopSearch()}
              class="w-full pl-10 pr-3 py-2 bg-surface border border-border rounded-lg text-sm text-zinc-100 placeholder-zinc-500 focus:border-gold focus:outline-none transition-colors"
            />
          </div>

          <div class="flex items-center gap-1.5 shrink-0">
            <div class="flex items-center gap-0.5 bg-surface border border-border rounded-lg p-0.5">
              {#each Object.entries(locales) as [code]}
                <button
                  onclick={() => changeLocale(code as Locale)}
                  disabled={translating}
                  class="px-2 py-1 rounded text-xs font-medium transition-colors disabled:opacity-50 {$locale === code ? 'bg-gold text-ink' : 'text-zinc-400 hover:text-zinc-100'}"
                >{code === 'zh-CN' ? '中文' : code.toUpperCase()}</button>
              {/each}
            </div>

            <button
              onclick={() => showAbout = true}
              class="w-9 h-9 flex items-center justify-center rounded-lg bg-surface border border-border text-zinc-400 hover:text-gold hover:border-gold/50 transition-colors"
            >
              <Info size={18} />
            </button>
          </div>
        </div>
      </header>

      <div class="p-4 md:p-8 pb-[max(1rem,env(safe-area-inset-bottom))] flex-1 overflow-y-auto">
        <slot />
      </div>
    </main>
    </div>
  </div>

  {#if showAbout}
    <AboutModal
      onClose={() => showAbout = false}
      onOpenSupport={() => { showAbout = false; showSupport = true; }}
    />
  {/if}

  {#if showSupport}
    <SupportModal onClose={() => showSupport = false} />
  {/if}

  {#if currentToast}
    <AchievementToast toast={currentToast} onClose={() => toastQueue = toastQueue.slice(1)} />
  {/if}

  {#if syncToast}
    <div class="fixed bottom-20 right-4 md:bottom-6 md:right-6 z-50 max-w-sm animate-in fade-in slide-in-from-bottom-2 duration-300">
      <div class="flex items-start gap-3 p-3.5 rounded-xl bg-surface border border-gold/40 shadow-2xl shadow-black/50">
        <div class="w-9 h-9 flex items-center justify-center rounded-lg bg-gradient-to-b from-gold to-gold-dark text-ink shrink-0">
          <Wifi size={18} />
        </div>
        <div class="flex-1 min-w-0">
          {#if syncToast.kind === 'done'}
            <div class="text-sm font-semibold text-zinc-100">{$t('settings.sync_toast_done')}</div>
            <div class="text-xs text-zinc-400 mt-0.5 truncate">
              {syncToast.peer_name}
              {#if syncToast.pushed !== undefined || syncToast.pulled !== undefined}
                · ↑{syncToast.pushed ?? 0} ↓{syncToast.pulled ?? 0}
              {/if}
            </div>
          {:else}
            <div class="text-sm font-semibold text-zinc-100">{$t('settings.sync_toast_pairing')}</div>
            <div class="text-xs text-zinc-400 mt-0.5">{$t('settings.sync_toast_pairing_hint')}</div>
          {/if}
        </div>
      </div>
    </div>
  {/if}

  {#if showZhVpnWarning}
    <ZhVpnWarning onClose={() => showZhVpnWarning = false} />
  {/if}

  {#if pairRequests.length > 0}
    <div class="fixed inset-0 z-[60] flex items-center justify-center p-5 bg-black/70 backdrop-blur-sm" role="presentation">
      <div
        class="w-full max-w-md rounded-2xl bg-surface border border-gold/40 shadow-2xl p-5 md:p-6"
        role="dialog"
        aria-modal="true"
        aria-labelledby="pair-request-title"
      >
        <div class="flex items-start gap-3 mb-4">
          <div class="w-10 h-10 rounded-xl bg-gradient-to-b from-gold to-gold-dark text-ink flex items-center justify-center shrink-0">
            <Wifi size={20} />
          </div>
          <div class="min-w-0">
            <h2 id="pair-request-title" class="font-display text-lg font-bold">{$t('settings.sync_pair_request_title')}</h2>
            <p class="text-xs md:text-sm text-zinc-400 mt-1">{$t('settings.sync_pair_request_body')}</p>
          </div>
        </div>
        <div class="space-y-2 mb-4">
          {#each pairRequests as req (req.request_id)}
            <div class="p-3 rounded-xl bg-ink-light border border-border">
              <div class="text-sm font-medium text-zinc-100 truncate">{req.device_name || req.device_id}</div>
              <div class="text-[10px] text-zinc-600 font-mono truncate mt-0.5">{req.device_id}</div>
              <div class="flex gap-2 mt-3">
                <button
                  type="button"
                  onclick={() => respondPairRequest(req, false)}
                  disabled={respondingPairId === req.request_id}
                  class="flex-1 px-3 py-2 rounded-lg border border-border text-sm text-zinc-300 hover:text-zinc-100 hover:border-zinc-500 transition-colors disabled:opacity-50"
                >
                  {$t('settings.sync_pair_request_decline')}
                </button>
                <button
                  type="button"
                  onclick={() => respondPairRequest(req, true)}
                  disabled={respondingPairId === req.request_id}
                  class="flex-1 px-3 py-2 rounded-lg bg-gradient-to-b from-gold to-gold-dark text-ink font-semibold text-sm hover:brightness-110 active:scale-[0.98] transition-all disabled:opacity-50"
                >
                  {$t('settings.sync_pair_request_accept')}
                </button>
              </div>
            </div>
          {/each}
        </div>
        <p class="text-[11px] text-zinc-500">{$t('settings.sync_pair_request_hint')}</p>
      </div>
    </div>
  {/if}
{/await}
