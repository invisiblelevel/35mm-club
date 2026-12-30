<script module lang="ts">
  /** Duration of the eased spin; also used by the page for its safety timer. */
  export const ROULETTE_SPIN_MS = 4600;
</script>

<script lang="ts">
  import { Dices, RotateCw, Sparkles } from 'lucide-svelte';
  import { onMount } from 'svelte';

  export type WheelItem = {
    id: string;
    poster_url: string | null;
    title: string;
    year?: number | null;
  };

  export type WheelLabels = {
    spin: string;
    spinning: string;
    loading: string;
    again: string;
    winner: string;
    hint: string;
  };

  interface Props {
    /** Only real candidates. At most 8 are rendered. */
    items: WheelItem[];
    accent: string;
    labels: WheelLabels;
    loading?: boolean;
    spinDisabled?: boolean;
    onSpin: () => void;
    /** Called with the token passed to triggerSpin() once the wheel has landed. */
    onSpinEnd?: (token: number) => void;
  }

  let {
    items,
    accent,
    labels,
    loading = false,
    spinDisabled = false,
    onSpin,
    onSpinEnd
  }: Props = $props();

  const uid = $props.id();
  const SIZE = 460;
  const CENTER = SIZE / 2;
  const OUTER_R = 207;
  const HUB_R = 56;
  const MAX_SECTORS = 8;
  const FULL_TURNS = 5;

  /** Poster card width as a share of the wheel diameter, per number of sectors. */
  const CARD_WIDTHS = [0, 19, 20, 19, 18.2, 17.2, 16.7, 16.2, 15.65];
  /** Distance between the card's outer edge and the rim, in % of the diameter. */
  const CARD_TOP_MARGIN = 5.65;
  const CARD_RATIO = 1.5; // 2:3 portrait

  const SECTOR_TONES = [
    { inner: 26, middle: 46, glow: 76, outer: 34 },
    { inner: 34, middle: 56, glow: 82, outer: 42 },
    { inner: 22, middle: 40, glow: 68, outer: 30 },
    { inner: 30, middle: 51, glow: 79, outer: 38 }
  ];

  const shownItems = $derived(items.slice(0, MAX_SECTORS));
  const sectorCount = $derived(shownItems.length);
  const sectorAngle = $derived(360 / Math.max(1, sectorCount));

  let rotation = $state(0);
  let phase = $state<'idle' | 'spinning' | 'landed'>('idle');
  let landedIndex = $state(-1);
  let failedIds = $state<string[]>([]);

  const spinning = $derived(phase === 'spinning');
  const busy = $derived(spinning || loading);
  const activeWinner = $derived(
    phase === 'landed' && landedIndex >= 0 && landedIndex < sectorCount ? landedIndex : -1
  );
  const winnerItem = $derived(activeWinner >= 0 ? shownItems[activeWinner] : null);

  const cardWidth = $derived(CARD_WIDTHS[sectorCount] ?? 15.65);
  const frameStyle = $derived(
    `--card-w: ${cardWidth}%; --card-top: ${(CARD_TOP_MARGIN + cardWidth * CARD_RATIO * 0.5).toFixed(2)}%;`
  );

  const winnerArc = $derived(
    activeWinner >= 0 && sectorCount > 1
      ? {
          start: activeWinner * sectorAngle + 1.6,
          end: (activeWinner + 1) * sectorAngle - 1.6
        }
      : null
  );

  const sectorGradients = $derived(
    shownItems.map((_, i) => {
      const tone = SECTOR_TONES[i % SECTOR_TONES.length];
      return {
        inner: `color-mix(in srgb, ${accent} ${tone.inner}%, #070504)`,
        middle: `color-mix(in srgb, ${accent} ${tone.middle}%, #100a07)`,
        glow: `color-mix(in srgb, ${accent} ${tone.glow}%, #ffe6bd)`,
        outer: `color-mix(in srgb, ${accent} ${tone.outer}%, #120a06)`
      };
    })
  );

  const hubLabel = $derived(
    winnerItem
      ? `${labels.again}: ${winnerItem.title}`
      : spinning
        ? labels.spinning
        : loading
          ? labels.loading
          : labels.spin
  );

  const liveMessage = $derived(
    spinning
      ? labels.spinning
      : loading
        ? labels.loading
        : winnerItem
          ? `${labels.winner}: ${winnerItem.title}`
          : ''
  );

  // ---------------------------------------------------------------------------
  // Audio / motion helpers (kept outside reactive state; cleaned up on destroy)
  // ---------------------------------------------------------------------------
  let prefersReduced = false;
  let rafId: number | null = null;
  let settleTimer: ReturnType<typeof setTimeout> | null = null;
  let activeToken = -1;
  let destroyed = false;
  let audioCtx: AudioContext | null = null;
  let needleEl: HTMLDivElement | null = null;
  let needleAnim: Animation | null = null;
  let lastItemsSig = '';

  function initAudio() {
    if (audioCtx) return;
    try {
      const AudioCtor =
        window.AudioContext ??
        (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
      if (AudioCtor) audioCtx = new AudioCtor();
    } catch {
      audioCtx = null;
    }
  }

  function playTick(volume: number) {
    const ctx = audioCtx;
    if (!ctx || ctx.state !== 'running' || volume <= 0.001) return;
    try {
      const now = ctx.currentTime;
      const osc = ctx.createOscillator();
      const gain = ctx.createGain();
      osc.type = 'triangle';
      osc.frequency.setValueAtTime(1320, now);
      osc.frequency.exponentialRampToValueAtTime(760, now + 0.05);
      gain.gain.setValueAtTime(0.0001, now);
      gain.gain.exponentialRampToValueAtTime(volume, now + 0.005);
      gain.gain.exponentialRampToValueAtTime(0.0001, now + 0.065);
      osc.connect(gain);
      gain.connect(ctx.destination);
      osc.onended = () => {
        try {
          osc.disconnect();
          gain.disconnect();
        } catch {
          /* ignore */
        }
      };
      osc.start(now);
      osc.stop(now + 0.075);
    } catch {
      /* audio is optional */
    }
  }

  function stopAnimation() {
    if (rafId !== null) {
      cancelAnimationFrame(rafId);
      rafId = null;
    }
    if (settleTimer !== null) {
      clearTimeout(settleTimer);
      settleTimer = null;
    }
    if (needleAnim) {
      needleAnim.cancel();
      needleAnim = null;
    }
  }

  function kickNeedle(progress: number) {
    if (prefersReduced || !needleEl || typeof needleEl.animate !== 'function') return;
    const amp = 2.4 - 1.1 * progress;
    try {
      needleAnim?.cancel();
      needleAnim = needleEl.animate(
        [
          { transform: 'rotate(0deg)' },
          { transform: `rotate(${amp}deg)`, offset: 0.28 },
          { transform: `rotate(${-amp * 0.45}deg)`, offset: 0.64 },
          { transform: 'rotate(0deg)' }
        ],
        { duration: 170, easing: 'cubic-bezier(0.2, 0.8, 0.3, 1)' }
      );
    } catch {
      needleAnim = null;
    }
  }

  function finishSpin(token: number, index: number) {
    if (destroyed || activeToken !== token) return;
    if (rafId !== null) {
      cancelAnimationFrame(rafId);
      rafId = null;
    }
    if (settleTimer !== null) {
      clearTimeout(settleTimer);
      settleTimer = null;
    }
    if (needleAnim) {
      needleAnim.cancel();
      needleAnim = null;
    }
    landedIndex = index;
    phase = 'landed';
    onSpinEnd?.(token);
  }

  /**
   * Start a spin toward `index`. `token` is echoed back through onSpinEnd; a
   * newer token may supersede a still-running animation, but the same token
   * can never start twice.
   */
  export function triggerSpin(index: number, token: number): boolean {
    if (destroyed || shownItems.length === 0) return false;
    if (phase === 'spinning' && activeToken === token) return false;

    stopAnimation();

    const count = shownItems.length;
    const angle = 360 / count;
    const safeIndex = Math.min(Math.max(0, Math.floor(index)), count - 1);
    const center = safeIndex * angle + angle / 2;
    // Stay comfortably inside the winning sector so the needle always rests on it.
    // Capping the offset keeps the winning poster near 12 o'clock even with 1-3 huge sectors.
    const jitter = (Math.random() - 0.5) * Math.min(angle * 0.64, 24);
    const targetMod = (((360 - center + jitter) % 360) + 360) % 360;
    const currentMod = ((rotation % 360) + 360) % 360;
    let delta = targetMod - currentMod;
    if (delta < 0) delta += 360;
    delta += 360 * FULL_TURNS;

    const start = rotation;
    const target = start + delta;

    activeToken = token;
    landedIndex = -1;
    phase = 'spinning';

    if (prefersReduced) {
      // Respect the user's preference: land immediately, keep only a short status beat.
      rotation = target;
      settleTimer = setTimeout(() => {
        settleTimer = null;
        if (destroyed || activeToken !== token) return;
        finishSpin(token, safeIndex);
      }, 180);
      return true;
    }

    initAudio();
    if (audioCtx && audioCtx.state === 'suspended') {
      audioCtx.resume().catch(() => {});
    }

    const startedAt = performance.now();
    const duration = ROULETTE_SPIN_MS;
    let lastBoundary = Math.floor(start / angle);

    const frame = (now: number) => {
      if (destroyed || activeToken !== token) {
        rafId = null;
        return;
      }
      const rawElapsed = (now - startedAt) / duration;
      const elapsed = Math.min(1, Math.max(0, rawElapsed));

      if (prefersReduced) {
        rotation = target;
        rafId = null;
        finishSpin(token, safeIndex);
        return;
      }

      const eased = 1 - Math.pow(1 - elapsed, 4);
      const value = start + delta * eased;
      rotation = value;

      // A tick is a sector boundary physically passing under the fixed needle.
      const boundary = Math.floor((value + 0.0001) / angle);
      if (boundary !== lastBoundary) {
        lastBoundary = boundary;
        kickNeedle(elapsed);
        playTick(0.028 + 0.06 * (1 - elapsed));
      }

      if (elapsed < 1) {
        rafId = requestAnimationFrame(frame);
      } else {
        rotation = target;
        rafId = null;
        finishSpin(token, safeIndex);
      }
    };

    rafId = requestAnimationFrame(frame);
    return true;
  }

  /** Reset to the idle state and cancel any running spin. */
  export function resetRotation() {
    stopAnimation();
    activeToken = -1;
    rotation = 0;
    phase = 'idle';
    landedIndex = -1;
    failedIds = [];
  }

  function failPoster(id: string) {
    if (!failedIds.includes(id)) failedIds = [...failedIds, id];
  }

  $effect(() => {
    const signature = shownItems
      .map((item) => `${item.id}|${item.poster_url ?? ''}`)
      .join('~');
    if (signature !== lastItemsSig) {
      lastItemsSig = signature;
      failedIds = [];
    }
  });

  onMount(() => {
    let mq: MediaQueryList | null = null;
    const onMotionPreference = (event: MediaQueryListEvent) => {
      prefersReduced = event.matches;
    };
    if (typeof window.matchMedia === 'function') {
      mq = window.matchMedia('(prefers-reduced-motion: reduce)');
      prefersReduced = mq.matches;
      if (typeof mq.addEventListener === 'function') {
        mq.addEventListener('change', onMotionPreference);
      }
    }

    return () => {
      destroyed = true;
      if (mq && typeof mq.removeEventListener === 'function') {
        mq.removeEventListener('change', onMotionPreference);
      }
      stopAnimation();
      const ctx = audioCtx;
      audioCtx = null;
      if (ctx && ctx.state !== 'closed') ctx.close().catch(() => {});
    };
  });

  // ---------------------------------------------------------------------------
  // Geometry
  // ---------------------------------------------------------------------------
  function polarToCartesian(radius: number, angleDeg: number) {
    const rad = ((angleDeg - 90) * Math.PI) / 180;
    return { x: CENTER + radius * Math.cos(rad), y: CENTER + radius * Math.sin(rad) };
  }

  function sectorPath(startAngle: number, endAngle: number, radius = OUTER_R) {
    const start = polarToCartesian(radius, startAngle);
    const end = polarToCartesian(radius, endAngle);
    const largeArc = endAngle - startAngle > 180 ? 1 : 0;
    return `M ${CENTER} ${CENTER} L ${start.x.toFixed(2)} ${start.y.toFixed(2)} A ${radius} ${radius} 0 ${largeArc} 1 ${end.x.toFixed(2)} ${end.y.toFixed(2)} Z`;
  }

  function sectorPathFor(index: number) {
    const start = index * sectorAngle;
    return sectorPath(start, start + sectorAngle);
  }

  function arcPath(radius: number, startAngle: number, endAngle: number) {
    const start = polarToCartesian(radius, startAngle);
    const end = polarToCartesian(radius, endAngle);
    const largeArc = endAngle - startAngle > 180 ? 1 : 0;
    return `M ${start.x.toFixed(2)} ${start.y.toFixed(2)} A ${radius} ${radius} 0 ${largeArc} 1 ${end.x.toFixed(2)} ${end.y.toFixed(2)}`;
  }

  // Static rim detailing (fixed, non-rotating).
  const RIM_TICKS = Array.from({ length: 60 }, (_, i) => {
    const angle = i * 6;
    const major = i % 5 === 0;
    const from = polarToCartesian(major ? 209.3 : 210.4, angle);
    const to = polarToCartesian(212.6, angle);
    return { x1: from.x, y1: from.y, x2: to.x, y2: to.y, major };
  });
  const RIM_BULBS = Array.from({ length: 24 }, (_, i) => {
    const p = polarToCartesian(217.35, i * 15);
    return { cx: p.x, cy: p.y, i };
  });
</script>

<div class="roulette-wheel" class:is-spinning={spinning} style="--accent: {accent};">
  <div class="wheel-stage">
    <div class="wheel-glow" aria-hidden="true"></div>

    <div
      class="wheel-frame"
      class:is-spinning={spinning}
      class:has-winner={activeWinner >= 0}
      style={frameStyle}
    >
      <div class="wheel-bed" aria-hidden="true"></div>
      {#if sectorCount === 0}
        <svg class="wheel-bed-art" viewBox="0 0 {SIZE} {SIZE}" aria-hidden="true" focusable="false">
          <circle cx={CENTER} cy={CENTER} r="156" fill="none" stroke="#ffe2a8" stroke-opacity="0.13" stroke-width="1.2" stroke-dasharray="1.5 9" />
          <circle cx={CENTER} cy={CENTER} r="138" fill="none" stroke="#ffe2a8" stroke-opacity="0.08" stroke-width="1" />
          <circle cx={CENTER} cy={CENTER} r="108" fill="none" stroke="#ffe2a8" stroke-opacity="0.07" stroke-width="1" stroke-dasharray="3 12" />
        </svg>
      {/if}

      <!-- The clip wrapper hides the (invisible) corners of the rotating full-size
           card slots, so they can never widen the page while rotated. -->
      <div class="wheel-clip" aria-hidden="true">
      <div class="wheel-rotor" aria-hidden="true" style="transform: rotate({rotation}deg);">
        <svg class="wheel-sectors" viewBox="0 0 {SIZE} {SIZE}" aria-hidden="true" focusable="false">
          <defs>
            {#each sectorGradients as gradient, i (i)}
              {@const dir = polarToCartesian(OUTER_R, i * sectorAngle + sectorAngle / 2)}
              <linearGradient
                id={`${uid}-sector-${i}`}
                gradientUnits="userSpaceOnUse"
                x1={CENTER}
                y1={CENTER}
                x2={dir.x.toFixed(2)}
                y2={dir.y.toFixed(2)}
              >
                <stop offset="0" stop-color={gradient.inner} />
                <stop offset="0.4" stop-color={gradient.middle} />
                <stop offset="0.76" stop-color={gradient.glow} />
                <stop offset="1" stop-color={gradient.outer} />
              </linearGradient>
            {/each}
            <radialGradient id={`${uid}-shade`} cx="50%" cy="50%" r="50%">
              <stop offset="0.5" stop-color="#000000" stop-opacity="0" />
              <stop offset="0.86" stop-color="#070403" stop-opacity="0.16" />
              <stop offset="1" stop-color="#050302" stop-opacity="0.55" />
            </radialGradient>
          </defs>

          {#if sectorCount === 1}
            <circle cx={CENTER} cy={CENTER} r={OUTER_R} fill={`url(#${uid}-sector-0)`} />
          {:else if sectorCount > 1}
            {#each shownItems as _, i (i)}
              <path d={sectorPathFor(i)} fill={`url(#${uid}-sector-${i})`} />
            {/each}

            {#if activeWinner >= 0}
              <path class="winner-wash" d={sectorPathFor(activeWinner)} />
            {/if}

            {#each shownItems as _, i (i)}
              <path
                class="sector-dim"
                style="opacity: {activeWinner < 0 || activeWinner === i ? 0 : 0.46}"
                d={sectorPathFor(i)}
              />
            {/each}

            {#each shownItems as _, i (i)}
              {@const angle = i * sectorAngle}
              {@const near = polarToCartesian(HUB_R - 6, angle)}
              {@const far = polarToCartesian(OUTER_R - 2, angle)}
              <line
                x1={near.x.toFixed(2)}
                y1={near.y.toFixed(2)}
                x2={far.x.toFixed(2)}
                y2={far.y.toFixed(2)}
                stroke="#070504"
                stroke-opacity="0.6"
                stroke-width="3.2"
              />
              <line
                x1={near.x.toFixed(2)}
                y1={near.y.toFixed(2)}
                x2={far.x.toFixed(2)}
                y2={far.y.toFixed(2)}
                stroke="#fff1d2"
                stroke-opacity="0.34"
                stroke-width="1"
              />
            {/each}
          {/if}

          <circle
            class="wheel-shade"
            cx={CENTER}
            cy={CENTER}
            r={OUTER_R}
            fill={`url(#${uid}-shade)`}
          />
        </svg>

        {#each shownItems as item, i (item.id + ':' + i)}
          {@const centerAngle = i * sectorAngle + sectorAngle / 2}
          {@const isWinner = activeWinner === i}
          {@const isDimmed = activeWinner >= 0 && activeWinner !== i}
          <div class="card-slot" style="--a: {centerAngle}deg;">
            <div class="poster-card" class:is-winner={isWinner} class:is-dimmed={isDimmed}>
              {#if item.poster_url && !failedIds.includes(item.id)}
                <img
                  class="poster-img"
                  src={item.poster_url}
                  alt=""
                  draggable="false"
                  decoding="async"
                  onerror={() => failPoster(item.id)}
                />
              {:else}
                <div class="poster-fallback" aria-hidden="true">
                  <Dices size={22} />
                </div>
              {/if}
              <div class="poster-fade" aria-hidden="true"></div>
              <div class="poster-caption">
                <span class="poster-title">{item.title}</span>
                {#if item.year != null}
                  <span class="poster-year">{item.year}</span>
                {/if}
              </div>
            </div>
          </div>
        {/each}

        {#if activeWinner >= 0}
          <svg class="wheel-win" viewBox="0 0 {SIZE} {SIZE}" aria-hidden="true" focusable="false">
            {#if sectorCount === 1}
              <circle
                cx={CENTER}
                cy={CENTER}
                r={OUTER_R - 5}
                fill="none"
                stroke="#ffd98d"
                stroke-opacity="0.3"
                stroke-width="10"
              />
              <circle
                class="win-rim"
                cx={CENTER}
                cy={CENTER}
                r={OUTER_R - 5}
                fill="none"
                stroke="#ffedc0"
                stroke-width="2.2"
              />
            {:else if winnerArc}
              <path
                d={arcPath(OUTER_R - 5.2, winnerArc.start, winnerArc.end)}
                fill="none"
                stroke="#ffd98d"
                stroke-opacity="0.3"
                stroke-width="10"
                stroke-linecap="round"
              />
              <path
                class="win-rim"
                d={arcPath(OUTER_R - 5.2, winnerArc.start, winnerArc.end)}
                fill="none"
                stroke="#ffedc0"
                stroke-width="2.2"
                stroke-linecap="round"
              />
              <path
                d={arcPath(HUB_R + 10, winnerArc.start + 2.4, winnerArc.end - 2.4)}
                fill="none"
                stroke="#ffe9b5"
                stroke-opacity="0.5"
                stroke-width="1.6"
                stroke-linecap="round"
              />
            {/if}
          </svg>
        {/if}
      </div>
      </div>

      <div class="wheel-sheen" aria-hidden="true"></div>

      <!-- Fixed brass rim: gradient, bevels, ticks and marquee bulbs. -->
      <svg class="wheel-rim" viewBox="0 0 {SIZE} {SIZE}" aria-hidden="true" focusable="false">
        <defs>
          <linearGradient id={`${uid}-brass`} x1="0.08" y1="0" x2="0.92" y2="1">
            <stop offset="0" stop-color="#f9e2a0" />
            <stop offset="0.17" stop-color="#d7a34a" />
            <stop offset="0.36" stop-color="#8d5b1e" />
            <stop offset="0.54" stop-color="#f4d286" />
            <stop offset="0.7" stop-color="#b27f33" />
            <stop offset="0.86" stop-color="#6f4718" />
            <stop offset="1" stop-color="#ecd08a" />
          </linearGradient>
          <radialGradient id={`${uid}-bulb`} cx="36%" cy="32%" r="72%">
            <stop offset="0" stop-color="#fff8df" />
            <stop offset="0.45" stop-color="#ffd27a" />
            <stop offset="0.85" stop-color="#b47b2c" />
            <stop offset="1" stop-color="#6a4216" />
          </radialGradient>
        </defs>

        <circle
          cx={CENTER}
          cy={CENTER}
          r="215.5"
          fill="none"
          stroke={`url(#${uid}-brass)`}
          stroke-width="15"
        />
        <!-- bevels and inset highlights -->
        <circle cx={CENTER} cy={CENTER} r="223" fill="none" stroke="#241404" stroke-opacity="0.8" stroke-width="1.4" />
        <circle cx={CENTER} cy={CENTER} r="221.4" fill="none" stroke="#fff4d2" stroke-opacity="0.5" stroke-width="1" />
        <circle cx={CENTER} cy={CENTER} r="219.2" fill="none" stroke="#44280a" stroke-opacity="0.65" stroke-width="0.7" />
        <circle cx={CENTER} cy={CENTER} r="213.1" fill="none" stroke="#fff3cd" stroke-opacity="0.36" stroke-width="1" />
        <circle cx={CENTER} cy={CENTER} r="208.2" fill="none" stroke="#080502" stroke-opacity="0.92" stroke-width="2.4" />

        {#each RIM_TICKS as tick, i (i)}
          <line
            x1={tick.x1.toFixed(2)}
            y1={tick.y1.toFixed(2)}
            x2={tick.x2.toFixed(2)}
            y2={tick.y2.toFixed(2)}
            stroke={tick.major ? '#32200a' : '#3e280c'}
            stroke-opacity={tick.major ? 0.85 : 0.55}
            stroke-width={tick.major ? 1.3 : 0.75}
            stroke-linecap="round"
          />
        {/each}

        {#each RIM_BULBS as bulb, i (i)}
          <g style="--i: {bulb.i};">
            <circle cx={bulb.cx.toFixed(2)} cy={bulb.cy.toFixed(2)} r="3.5" fill="#1c1005" fill-opacity="0.68" />
            <circle
              class="bulb"
              cx={bulb.cx.toFixed(2)}
              cy={bulb.cy.toFixed(2)}
              r="2.15"
              fill={`url(#${uid}-bulb)`}
            />
          </g>
        {/each}
      </svg>

      <!-- Layered brass needle, fixed at 12 o'clock. -->
      <div class="needle" aria-hidden="true">
        <div class="needle-bounce" bind:this={needleEl}>
          <svg class="needle-svg" viewBox="0 0 64 70" aria-hidden="true" focusable="false">
            <defs>
              <linearGradient id={`${uid}-needle`} x1="0.1" y1="0" x2="0.9" y2="1">
                <stop offset="0" stop-color="#fff2c8" />
                <stop offset="0.3" stop-color="#e7b95e" />
                <stop offset="0.58" stop-color="#a8732c" />
                <stop offset="0.82" stop-color="#e8c170" />
                <stop offset="1" stop-color="#7f5320" />
              </linearGradient>
              <radialGradient id={`${uid}-boss`} cx="36%" cy="30%" r="78%">
                <stop offset="0" stop-color="#fff6d8" />
                <stop offset="0.4" stop-color="#efc571" />
                <stop offset="0.8" stop-color="#9a6a28" />
                <stop offset="1" stop-color="#573611" />
              </radialGradient>
            </defs>

            <circle cx="32" cy="17" r="15.5" fill="#1a1008" fill-opacity="0.85" />
            <circle cx="32" cy="17" r="15.5" fill="none" stroke="#ffebbe" stroke-opacity="0.35" stroke-width="1" />

            <path
              d="M32 68 L9.5 34 Q8 25 16.5 20.5 L32 8 L47.5 20.5 Q56 25 54.5 34 Z"
              fill="#2a1a0a"
              stroke="#150c04"
              stroke-width="1.5"
              stroke-linejoin="round"
            />
            <path
              d="M32 62.5 L14 34.2 Q13 28.5 19.5 25 L32 15.5 L44.5 25 Q51 28.5 50 34.2 Z"
              fill={`url(#${uid}-needle)`}
              stroke="#fff0cd"
              stroke-opacity="0.35"
              stroke-width="0.8"
              stroke-linejoin="round"
            />
            <path d="M32 62.5 L50 34.2 Q51 28.5 44.5 25 L32 15.5 Z" fill="#261406" fill-opacity="0.28" />
            <path
              d="M32 62.5 L14 34.2 Q13 28.5 19.5 25"
              fill="none"
              stroke="#fff8de"
              stroke-opacity="0.65"
              stroke-width="1.2"
              stroke-linecap="round"
            />
            <path d="M32 58 L32 19" fill="none" stroke="#fff5d7" stroke-opacity="0.4" stroke-width="1" />

            <circle cx="32" cy="20.5" r="11" fill={`url(#${uid}-boss)`} stroke="#3b240c" stroke-width="1.2" />
            <circle cx="32" cy="20.5" r="7.2" fill="none" stroke="#462a0a" stroke-opacity="0.55" stroke-width="1" />
            <circle cx="32" cy="20.5" r="2.6" fill="#3a240d" />
            <path
              d="M32 15.6 L33.1 19 L36.5 20.1 L33.1 21.2 L32 24.6 L30.9 21.2 L27.5 20.1 L30.9 19 Z"
              fill="#fff0c4"
              fill-opacity="0.9"
            />
          </svg>
        </div>
      </div>

      <!-- The hub doubles as a button: spin / loading / winner reveal. -->
      <button
        type="button"
        class="hub"
        onclick={onSpin}
        disabled={spinDisabled || busy}
        aria-label={hubLabel}
        title={winnerItem ? labels.again : undefined}
      >
        <span class="hub__face">
          {#if winnerItem}
            <span class="hub__eyebrow">
              <Sparkles size={10} strokeWidth={2.4} aria-hidden="true" />
              {labels.winner}
            </span>
            <span class="hub__winner">{winnerItem.title}</span>
            {#if winnerItem.year != null}
              <span class="hub__year">{winnerItem.year}</span>
            {/if}
          {:else if spinning}
            <span class="hub__icon hub__icon--spin" aria-hidden="true"><RotateCw size={20} /></span>
            <span class="hub__caption">{labels.spinning}</span>
          {:else if loading}
            <span class="hub__icon hub__icon--spin" aria-hidden="true"><RotateCw size={20} /></span>
            <span class="hub__caption">{labels.loading}</span>
          {:else if sectorCount === 0}
            <span class="hub__icon" aria-hidden="true"><Dices size={20} /></span>
            <span class="hub__caption hub__caption--cta">{labels.spin}</span>
          {:else}
            <span class="hub__icon" aria-hidden="true"><Dices size={20} /></span>
            <span class="hub__caption">{labels.hint}</span>
          {/if}
        </span>
      </button>
    </div>
  </div>

  <span class="sr-only" role="status" aria-live="polite">{liveMessage}</span>
</div>

<style>
  .roulette-wheel {
    width: 100%;
    display: flex;
    flex-direction: column;
    align-items: center;
  }

  .wheel-stage {
    position: relative;
    width: 100%;
    padding-top: 2.8%;
  }

  .wheel-glow {
    position: absolute;
    left: 2%;
    right: 2%;
    top: 4%;
    bottom: -4%;
    z-index: 0;
    border-radius: 50%;
    pointer-events: none;
    background: radial-gradient(
      circle at 50% 52%,
      color-mix(in srgb, var(--accent) 34%, transparent) 0%,
      color-mix(in srgb, var(--accent) 14%, transparent) 40%,
      transparent 70%
    );
    opacity: 0.7;
    transition: opacity 0.6s ease;
  }

  .roulette-wheel.is-spinning .wheel-glow {
    opacity: 1;
  }

  .wheel-frame {
    position: relative;
    z-index: 1;
    width: 100%;
    aspect-ratio: 1;
    container-type: inline-size;
    border-radius: 50%;
    box-shadow:
      0 34px 60px -28px rgba(0, 0, 0, 0.8),
      0 0 60px -18px color-mix(in srgb, var(--accent) 36%, transparent);
  }

  .wheel-bed {
    position: absolute;
    inset: 1.9%;
    z-index: 0;
    border-radius: 50%;
    background: radial-gradient(
      circle at 38% 28%,
      #352a1e 0%,
      #1d1610 42%,
      #0f0b08 78%,
      #080605 100%
    );
    box-shadow:
      inset 0 0 30px 8px rgba(0, 0, 0, 0.75),
      inset 0 0 0 2px rgba(255, 224, 164, 0.08);
  }

  .wheel-rotor {
    position: absolute;
    inset: 0;
    z-index: 1;
    pointer-events: none;
    will-change: transform;
  }

  .wheel-clip {
    position: absolute;
    inset: 0;
    z-index: 1;
    overflow: hidden;
    border-radius: 50%;
    pointer-events: none;
  }

  .wheel-bed-art {
    position: absolute;
    inset: 0;
    z-index: 0;
    width: 100%;
    height: 100%;
    display: block;
    pointer-events: none;
  }

  .wheel-sectors,
  .wheel-win,
  .wheel-rim {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    display: block;
  }

  .wheel-sectors {
    z-index: 0;
  }

  .sector-dim {
    fill: #060403;
    transition: opacity 0.55s ease;
  }

  .winner-wash {
    fill: #fff3d6;
    opacity: 0.08;
  }

  .wheel-shade {
    pointer-events: none;
  }

  .card-slot {
    position: absolute;
    inset: 0;
    z-index: 1;
    transform: rotate(var(--a));
  }

  .poster-card {
    position: absolute;
    left: 50%;
    top: var(--card-top);
    width: var(--card-w);
    aspect-ratio: 2 / 3;
    transform: translate(-50%, -50%);
    scale: 1;
    overflow: hidden;
    border-radius: 8px;
    border-radius: clamp(5px, 1.75cqw, 8.5px);
    border: 1px solid rgba(255, 232, 192, 0.42);
    background: linear-gradient(155deg, #3a2816 0%, #1a110a 55%, #080605 100%);
    box-shadow: 0 8px 12px -5px rgba(0, 0, 0, 0.8);
    box-shadow:
      0 1.4cqw 2.4cqw -1cqw rgba(0, 0, 0, 0.8),
      0 0 0 1px rgba(10, 6, 3, 0.55);
    transition:
      opacity 0.5s ease,
      filter 0.5s ease,
      scale 0.5s cubic-bezier(0.22, 0.9, 0.3, 1),
      border-color 0.4s ease,
      box-shadow 0.45s ease;
  }

  .poster-card.is-dimmed {
    opacity: 0.52;
    filter: saturate(0.72) brightness(0.78);
    scale: 0.96;
  }

  .poster-card.is-winner {
    border-color: #ffe4a8;
    scale: 1.075;
    box-shadow:
      0 0 0 1.5px rgba(255, 226, 160, 0.55),
      0 0 2.6cqw rgba(255, 205, 120, 0.6),
      0 1.4cqw 2.4cqw -1cqw rgba(0, 0, 0, 0.8);
    animation: winnerPop 0.7s cubic-bezier(0.34, 1.56, 0.64, 1) both;
  }

  @keyframes winnerPop {
    0% {
      scale: 0.94;
    }
    55% {
      scale: 1.14;
    }
    100% {
      scale: 1.075;
    }
  }

  .poster-img {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    display: block;
    object-fit: cover;
    user-select: none;
    -webkit-user-drag: none;
  }

  .poster-fallback {
    position: absolute;
    inset: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    color: rgba(255, 232, 196, 0.5);
    background: radial-gradient(
      circle at 35% 25%,
      color-mix(in srgb, var(--accent) 34%, #271a0e) 0%,
      #150e09 60%,
      #0a0705 100%
    );
  }

  .poster-fallback :global(svg) {
    width: 28%;
    height: auto;
    opacity: 0.7;
  }

  .poster-fade {
    position: absolute;
    inset: 0;
    pointer-events: none;
    background:
      linear-gradient(
        to top,
        rgba(5, 3, 2, 0.95) 0%,
        rgba(5, 3, 2, 0.74) 24%,
        rgba(5, 3, 2, 0.16) 48%,
        transparent 64%
      ),
      linear-gradient(135deg, rgba(255, 240, 210, 0.14) 0%, transparent 34%);
  }

  .poster-card.is-winner .poster-fade {
    background:
      linear-gradient(
        to top,
        rgba(5, 3, 2, 0.95) 0%,
        rgba(5, 3, 2, 0.68) 26%,
        transparent 58%
      ),
      linear-gradient(135deg, rgba(255, 238, 200, 0.22) 0%, transparent 42%);
  }

  .poster-caption {
    position: absolute;
    left: 0;
    right: 0;
    bottom: 0;
    padding: 0 6% 7%;
    display: flex;
    flex-direction: column;
    gap: 0.18em;
    pointer-events: none;
  }

  .poster-title {
    font-family: var(--font-sans, 'Inter', system-ui, sans-serif);
    font-weight: 600;
    font-size: 10px;
    font-size: clamp(8px, 2.25cqw, 10.5px);
    line-height: 1.16;
    color: #fff7e8;
    text-shadow: 0 1px 2px rgba(0, 0, 0, 0.9);
    display: -webkit-box;
    -webkit-box-orient: vertical;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    overflow: hidden;
    overflow-wrap: anywhere;
  }

  .poster-year {
    font-size: 7px;
    font-size: clamp(6.5px, 1.72cqw, 8px);
    font-weight: 600;
    line-height: 1.1;
    letter-spacing: 0.08em;
    color: rgba(255, 224, 170, 0.82);
  }

  @container (max-width: 360px) {
    .poster-year {
      display: none;
    }

    .poster-caption {
      padding-bottom: 6%;
    }
  }

  .wheel-win {
    z-index: 2;
    overflow: visible;
    pointer-events: none;
  }

  .win-rim {
    animation: winPulse 2.4s ease-in-out infinite;
  }

  @keyframes winPulse {
    0%,
    100% {
      opacity: 1;
    }
    50% {
      opacity: 0.62;
    }
  }

  .wheel-sheen {
    position: absolute;
    inset: 1.9%;
    z-index: 2;
    border-radius: 50%;
    overflow: hidden;
    pointer-events: none;
    background:
      radial-gradient(
        ellipse 60% 42% at 30% 10%,
        rgba(255, 244, 222, 0.2) 0%,
        rgba(255, 244, 222, 0.05) 46%,
        transparent 72%
      ),
      linear-gradient(
        118deg,
        transparent 38%,
        rgba(255, 255, 255, 0.055) 46%,
        rgba(255, 255, 255, 0.015) 52%,
        transparent 62%
      );
    box-shadow:
      inset 0 0 34px 8px rgba(0, 0, 0, 0.5),
      inset 0 2px 2px rgba(255, 240, 205, 0.18);
  }

  .wheel-rim {
    z-index: 3;
    pointer-events: none;
    filter: drop-shadow(0 6px 8px rgba(0, 0, 0, 0.35));
  }

  .bulb {
    opacity: 0.84;
  }

  .wheel-frame.is-spinning .bulb {
    animation: bulbChase 1.05s linear infinite;
    animation-delay: calc(var(--i) * -0.0875s);
  }

  @keyframes bulbChase {
    0%,
    100% {
      opacity: 0.35;
    }
    45% {
      opacity: 1;
    }
  }

  .needle {
    position: absolute;
    z-index: 4;
    left: 50%;
    top: -2.6%;
    width: 12%;
    transform: translateX(-50%);
    pointer-events: none;
  }

  .needle-bounce {
    width: 100%;
    transform-origin: 50% 20%;
    will-change: transform;
  }

  .needle-svg {
    display: block;
    width: 100%;
    height: auto;
    overflow: visible;
    filter:
      drop-shadow(0 6px 5px rgba(0, 0, 0, 0.6))
      drop-shadow(0 0 5px rgba(255, 190, 90, 0.28))
      drop-shadow(0 1px 0 rgba(255, 240, 200, 0.25));
  }

  .hub {
    position: absolute;
    left: 50%;
    top: 50%;
    z-index: 5;
    width: 27.2%;
    aspect-ratio: 1;
    transform: translate(-50%, -50%);
    scale: 1;
    display: grid;
    place-items: center;
    padding: 0;
    border: 0;
    border-radius: 50%;
    background: conic-gradient(
      from 210deg,
      #f8e3a6 0deg,
      #b07c36 55deg,
      #fbeab8 112deg,
      #7e5320 172deg,
      #e8c47c 236deg,
      #9b6b2e 292deg,
      #f8e3a6 360deg
    );
    box-shadow:
      0 1.4cqw 2.6cqw -1cqw rgba(0, 0, 0, 0.8),
      0 0 0 1px rgba(22, 12, 4, 0.85),
      0 0 2.4cqw rgba(255, 214, 140, 0.25);
    cursor: pointer;
    -webkit-tap-highlight-color: transparent;
    transition:
      filter 0.2s ease,
      scale 0.18s ease;
  }

  .hub:hover:not(:disabled) {
    filter: brightness(1.08);
  }

  .hub:active:not(:disabled) {
    scale: 0.965;
  }

  .hub:focus-visible {
    outline: 2px solid #ffe6ae;
    outline-offset: 2px;
  }

  .hub:disabled {
    cursor: progress;
  }

  .hub__face {
    width: 86.5%;
    height: 86.5%;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 0.16em;
    box-sizing: border-box;
    padding: 10px;
    padding: 2.2cqw 2.4cqw;
    border-radius: 50%;
    overflow: hidden;
    text-align: center;
    color: #fbe7b8;
    background: radial-gradient(
      circle at 34% 22%,
      #3a2c1d 0%,
      #221810 35%,
      #120d09 70%,
      #070504 100%
    );
    box-shadow:
      inset 0 0 0 1px rgba(255, 228, 170, 0.22),
      inset 0 2px 8px rgba(255, 220, 160, 0.08),
      inset 0 -6px 12px rgba(0, 0, 0, 0.6),
      0 0 0 1px rgba(28, 16, 5, 0.9);
  }

  .hub:hover:not(:disabled) .hub__face {
    box-shadow:
      inset 0 0 0 1px rgba(255, 232, 180, 0.34),
      inset 0 2px 8px rgba(255, 220, 160, 0.1),
      inset 0 -6px 12px rgba(0, 0, 0, 0.6),
      0 0 2.2cqw rgba(255, 210, 130, 0.28);
  }

  .hub__eyebrow {
    display: inline-flex;
    align-items: center;
    gap: 0.25em;
    white-space: nowrap;
    font-size: 8px;
    font-size: clamp(6.5px, 1.72cqw, 8.2px);
    font-weight: 700;
    line-height: 1;
    letter-spacing: 0.14em;
    text-transform: uppercase;
    color: #e8c683;
  }

  .hub__eyebrow :global(svg) {
    width: 1.25em;
    height: 1.25em;
    flex: none;
  }

  .hub__winner {
    font-family: var(--font-display, 'Geist', system-ui, sans-serif);
    font-weight: 700;
    font-size: 11px;
    font-size: clamp(9px, 2.5cqw, 12.2px);
    line-height: 1.12;
    color: #fff7e8;
    text-shadow: 0 1px 2px rgba(0, 0, 0, 0.8);
    display: -webkit-box;
    -webkit-box-orient: vertical;
    -webkit-line-clamp: 3;
    line-clamp: 3;
    overflow: hidden;
    overflow-wrap: anywhere;
  }

  .hub__year {
    font-size: 7px;
    font-size: clamp(6.5px, 1.7cqw, 8px);
    line-height: 1;
    letter-spacing: 0.12em;
    color: #d8b778;
  }

  .hub__icon {
    display: flex;
    color: #f4d593;
    filter: drop-shadow(0 2px 3px rgba(0, 0, 0, 0.5));
  }

  .hub__icon :global(svg) {
    width: 20px;
    width: clamp(16px, 4.4cqw, 22px);
    height: auto;
  }

  .hub__icon--spin :global(svg) {
    animation: hubSpin 1.4s linear infinite;
  }

  @keyframes hubSpin {
    to {
      transform: rotate(360deg);
    }
  }

  .hub__caption {
    font-family: var(--font-sans, 'Inter', system-ui, sans-serif);
    font-size: 10px;
    font-size: clamp(8px, 2.1cqw, 10px);
    font-weight: 600;
    line-height: 1.15;
    color: #ecd6a8;
    max-width: 100%;
    display: -webkit-box;
    -webkit-box-orient: vertical;
    -webkit-line-clamp: 3;
    line-clamp: 3;
    overflow: hidden;
    overflow-wrap: anywhere;
  }

  .hub__caption--cta {
    font-family: var(--font-display, 'Geist', system-ui, sans-serif);
    font-weight: 700;
    letter-spacing: 0.08em;
    text-transform: uppercase;
    color: #fff3d0;
  }

  :global([data-theme='light']) .wheel-frame {
    box-shadow:
      0 30px 50px -28px rgba(74, 45, 12, 0.45),
      0 0 50px -20px color-mix(in srgb, var(--accent) 28%, transparent);
  }

  @media (prefers-reduced-motion: reduce) {
    .wheel-frame.is-spinning .bulb,
    .win-rim,
    .hub__icon--spin :global(svg) {
      animation: none;
    }

    .poster-card {
      transition: none;
      animation: none !important;
    }

    .sector-dim,
    .wheel-glow {
      transition: none;
    }

    .needle-svg {
      filter: none;
    }
  }
</style>
