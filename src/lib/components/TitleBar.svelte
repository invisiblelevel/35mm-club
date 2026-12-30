<script lang="ts">
  import { onMount } from 'svelte';
  import { getCurrentWindow, type Window as TauriWindow } from '@tauri-apps/api/window';

  // Only rendered on Windows inside Tauri (the layout decides that). The native
  // decoration has already been removed by the time this component shows up.
  let win = $state<TauriWindow | null>(null);
  let maximized = $state(false);

  onMount(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;

    (async () => {
      try {
        const w = getCurrentWindow();
        win = w;
        const state = await w.isMaximized();
        if (!disposed) maximized = state;
        unlisten = await w.onResized(async () => {
          try {
            const next = await w.isMaximized();
            if (!disposed) maximized = next;
          } catch {
            // Window may be closing.
          }
        });
      } catch (e) {
        console.warn('Titlebar window API unavailable:', e);
      }
    })();

    return () => {
      disposed = true;
      unlisten?.();
    };
  });

  async function minimize() {
    try { await win?.minimize(); } catch (e) { console.warn('minimize failed:', e); }
  }

  async function toggleMaximize() {
    try {
      await win?.toggleMaximize();
      if (win) maximized = await win.isMaximized();
    } catch (e) { console.warn('toggleMaximize failed:', e); }
  }

  async function close() {
    try { await win?.close(); } catch (e) { console.warn('close failed:', e); }
  }

  async function startResize(direction: Parameters<TauriWindow['startResizeDragging']>[0]) {
    try { await win?.startResizeDragging(direction); } catch {}
  }
</script>

<!-- The black custom Windows titlebar. Native title bar is removed in +layout.svelte only
     after this component is ready to replace it. -->
<div class="win-titlebar" data-tauri-drag-region role="presentation">
  <div class="win-titlebar-brand" data-tauri-drag-region>
    <span class="win-titlebar-mark" aria-hidden="true"></span>
    <span class="win-titlebar-wordmark" data-tauri-drag-region>35<span>mm</span> Club</span>
    <span class="win-titlebar-dragspace" data-tauri-drag-region></span>
  </div>

  <div class="win-titlebar-controls">
    <button type="button" class="win-titlebar-btn" onclick={minimize} aria-label="Minimize" title="Minimize">
      <svg width="11" height="11" viewBox="0 0 11 11" aria-hidden="true"><path d="M1 5.5h9" stroke="currentColor" stroke-width="1" fill="none"/></svg>
    </button>
    <button type="button" class="win-titlebar-btn" onclick={toggleMaximize} aria-label={maximized ? 'Restore' : 'Maximize'} title={maximized ? 'Restore' : 'Maximize'}>
      {#if maximized}
        <svg width="11" height="11" viewBox="0 0 11 11" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1">
          <rect x="1" y="3" width="7" height="7" rx="0.5"/>
          <path d="M3.2 3V1.5a.5.5 0 0 1 .5-.5h5.8a.5.5 0 0 1 .5.5v5.8a.5.5 0 0 1-.5.5H8"/>
        </svg>
      {:else}
        <svg width="11" height="11" viewBox="0 0 11 11" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1">
          <rect x="1" y="1" width="9" height="9" rx="0.5"/>
        </svg>
      {/if}
    </button>
    <button type="button" class="win-titlebar-btn win-titlebar-close" onclick={close} aria-label="Close" title="Close">
      <svg width="11" height="11" viewBox="0 0 11 11" aria-hidden="true"><path d="M1.5 1.5l8 8m0-8l-8 8" stroke="currentColor" stroke-width="1.05" fill="none"/></svg>
    </button>
  </div>
</div>

<!-- Invisible hit areas keep an undecorated window resizable. They start just below the titlebar. -->
<div class="win-resize win-resize-left" onpointerdown={(e) => { e.preventDefault(); startResize('West'); }} role="presentation"></div>
<div class="win-resize win-resize-right" onpointerdown={(e) => { e.preventDefault(); startResize('East'); }} role="presentation"></div>
<div class="win-resize win-resize-bottom" onpointerdown={(e) => { e.preventDefault(); startResize('South'); }} role="presentation"></div>
<div class="win-resize win-resize-bl" onpointerdown={(e) => { e.preventDefault(); startResize('SouthWest'); }} role="presentation"></div>
<div class="win-resize win-resize-br" onpointerdown={(e) => { e.preventDefault(); startResize('SouthEast'); }} role="presentation"></div>

<style>
  .win-titlebar {
    height: 34px;
    flex: 0 0 34px;
    display: flex;
    align-items: stretch;
    justify-content: space-between;
    background: #050505;
    border-bottom: 1px solid #242424;
    color: #a1a1aa;
    user-select: none;
    -webkit-user-select: none;
    position: relative;
    z-index: 80;
  }
  .win-titlebar::after {
    content: '';
    position: absolute;
    left: 0;
    right: 0;
    bottom: -1px;
    height: 1px;
    background: linear-gradient(90deg, transparent 0%, rgba(255, 144, 0, 0.45) 35%, rgba(255, 144, 0, 0.1) 100%);
    pointer-events: none;
  }
  .win-titlebar-brand {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
    padding-left: 12px;
    flex: 1 1 auto;
    cursor: default;
  }
  .win-titlebar-mark {
    width: 11px;
    height: 11px;
    border-radius: 50%;
    background: radial-gradient(circle at 35% 30%, #ffb347 0%, #ff9000 42%, #b45a00 100%);
    box-shadow: 0 0 8px rgba(255, 144, 0, 0.55), inset 0 0 0 2px rgba(0, 0, 0, 0.35);
    flex: none;
  }
  .win-titlebar-wordmark {
    font-family: var(--font-display), system-ui, sans-serif;
    font-size: 12px;
    font-weight: 600;
    letter-spacing: 0.01em;
    color: #d4d4d8;
    white-space: nowrap;
  }
  .win-titlebar-wordmark span {
    color: #ff9000;
  }
  .win-titlebar-dragspace {
    flex: 1 1 auto;
    min-width: 0;
    height: 100%;
  }
  .win-titlebar-controls {
    display: flex;
    align-items: stretch;
    flex: none;
  }
  .win-titlebar-btn {
    width: 46px;
    height: 100%;
    display: flex;
    align-items: center;
    justify-content: center;
    color: #a1a1aa;
    background: transparent;
    border: 0;
    padding: 0;
    cursor: default;
    transition: background-color 120ms ease, color 120ms ease;
  }
  .win-titlebar-btn:hover {
    background: rgba(255, 255, 255, 0.1);
    color: #fff;
  }
  .win-titlebar-btn:active {
    background: rgba(255, 255, 255, 0.16);
  }
  .win-titlebar-close:hover {
    background: #e81123;
    color: #fff;
  }
  .win-titlebar-close:active {
    background: #c50f1f;
    color: #fff;
  }
  .win-titlebar-btn:focus-visible {
    outline: 1px solid #ff9000;
    outline-offset: -2px;
  }
  .win-resize {
    position: fixed;
    z-index: 75;
    background: transparent;
  }
  .win-resize-left {
    left: 0;
    top: 34px;
    bottom: 8px;
    width: 5px;
    cursor: ew-resize;
  }
  .win-resize-right {
    right: 0;
    top: 34px;
    bottom: 8px;
    width: 5px;
    cursor: ew-resize;
  }
  .win-resize-bottom {
    left: 8px;
    right: 8px;
    bottom: 0;
    height: 5px;
    cursor: ns-resize;
  }
  .win-resize-bl {
    left: 0;
    bottom: 0;
    width: 10px;
    height: 10px;
    cursor: nesw-resize;
  }
  .win-resize-br {
    right: 0;
    bottom: 0;
    width: 10px;
    height: 10px;
    cursor: nwse-resize;
  }
</style>
