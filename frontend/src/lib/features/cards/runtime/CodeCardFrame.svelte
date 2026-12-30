<!--
	Sandboxed opaque-origin iframe host for one Code Card. Loads the sealed
	runtime shell (`sandbox="allow-scripts"`, never `allow-same-origin`),
	performs a one-time MessageChannel handshake, syncs theme/size/visibility
	and (when declared) throttled player state, enforces a 5 s boot watchdog,
	and tears down the frame immediately if a second `load` event fires.
-->
<script lang="ts">
	import { onDestroy, untrack } from 'svelte';
	import Button from '$lib/ui/Button.svelte';
	import type { BoardLook, BoardWidth } from '$lib/ui/board/layout';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import type { CardCapabilities } from '../queries/cards.svelte';
	import { getTransferableCardFonts } from '../bridge/fonts';
	import {
		createCardBridgeHost,
		type CardBridgeDeps,
		type CardBridgeHost
	} from '../bridge/host.svelte';
	import { readPlayerSnapshot } from '../bridge/reads';
	import { buildDnSize, plateHeightCss } from './plate';
	import {
		CARD_BOOT_TIMEOUT_MS,
		EMPTY_PLAYER_STATE,
		type CardSettingPrimitive,
		type CodeCardSurface,
		type FrameToHostMessage,
		type HostToFrameMessage
	} from './protocol';
	import { cardSafeStart } from './safeStart.svelte';
	import {
		cardRuntimeUrl,
		collectHostTheme,
		FRAME_FAULT_NAVIGATION,
		FRAME_FAULT_TIMEOUT,
		FRAME_PAUSED_CRASH
	} from './theme';

	interface Props {
		cardId: string;
		spotId: string;
		title: string;
		html: string;
		stock: CodeCardSurface;
		width: BoardWidth;
		rows: number;
		look: BoardLook;
		capabilities: CardCapabilities;
		settings: Record<string, CardSettingPrimitive>;
		arranging?: boolean;
		eager?: boolean;
		runtimeUrl?: string;
		bootTimeoutMs?: number;
		bridgeDeps?: Partial<CardBridgeDeps>;
		/** A proof drawing the phone board on a wider screen says so here. */
		phone?: boolean;
		/** Changes when a proof switches its own theme, so the frame takes it. */
		themeKey?: string;
		/** Optional explicit host height CSS (e.g. "112px" for a custom Studio block). */
		heightCss?: string;
		/** Optional Console bucket key (defaults to `cardId`). */
		consoleId?: string;
		onready?: () => void;
		onfault?: (reason: string) => void;
	}

	let {
		cardId,
		spotId,
		title,
		html,
		stock,
		width,
		rows,
		look,
		capabilities,
		settings,
		arranging = false,
		eager = false,
		runtimeUrl,
		bootTimeoutMs = CARD_BOOT_TIMEOUT_MS,
		bridgeDeps,
		phone,
		themeKey = '',
		heightCss,
		consoleId,
		onready,
		onfault
	}: Props = $props();

	let containerEl = $state<HTMLDivElement | null>(null);
	let frameEl = $state<HTMLIFrameElement | null>(null);
	let shouldMount = $state(false);
	let visible = $state(true);
	let ready = $state(false);
	let fault = $state<string | null>(null);
	let pausedForCrash = $state(false);
	let reloadEpoch = $state(0);

	const effectiveRuntimeUrl = $derived(runtimeUrl ?? cardRuntimeUrl());
	const plateHeight = $derived(plateHeightCss(rows));
	const hostHeight = $derived(heightCss ?? plateHeight);
	const readsPlayerNow = $derived((capabilities.reads ?? []).includes('player.now'));
	const capsKey = $derived(JSON.stringify(capabilities));
	const contentRevisionKey = $derived(
		`${cardId}\0${consoleId ?? ''}\0${spotId}\0${html}\0${capsKey}`
	);
	const iframeKey = $derived(`${reloadEpoch}:${contentRevisionKey}`);

	let port: MessagePort | null = null;
	let bridge: CardBridgeHost | null = null;
	let portConnected = false;
	let bootSent = false;
	let loadCount = 0;
	let bootTimer: ReturnType<typeof setTimeout> | null = null;
	let lastPlayerPushAt = 0;
	let lastPlayerKey = '';
	let playerThrottleTimer: ReturnType<typeof setTimeout> | null = null;
	let activeBootSpotId: string | null = null;
	let seenContentKey = '';

	// Strictly scope click-gesture activation to THIS iframe: the browser's
	// transient user activation must be active AND this exact iframe must hold focus.
	function hasRecentHostGesture(): boolean {
		const nav = navigator as Navigator & { userActivation?: { isActive: boolean } };
		return (
			Boolean(nav.userActivation?.isActive) &&
			frameEl !== null &&
			document.activeElement === frameEl
		);
	}

	function clearBootTimer(): void {
		if (bootTimer !== null) {
			clearTimeout(bootTimer);
			bootTimer = null;
		}
	}

	function clearPlayerTimer(): void {
		if (playerThrottleTimer !== null) {
			clearTimeout(playerThrottleTimer);
			playerThrottleTimer = null;
		}
	}

	function postToFrame(msg: HostToFrameMessage, transfer?: Transferable[]): void {
		if (!port) return;
		if (transfer && transfer.length > 0) {
			port.postMessage(msg, transfer);
		} else {
			port.postMessage(msg);
		}
	}

	function teardownChannel(): void {
		clearBootTimer();
		clearPlayerTimer();
		if (port) {
			port.onmessage = null;
			port.close();
			port = null;
		}
		if (bridge) {
			bridge.destroy();
			bridge = null;
		}
		portConnected = false;
		bootSent = false;
		loadCount = 0;
	}

	function triggerFault(reason: string): void {
		if (activeBootSpotId) {
			cardSafeStart.cancelBoot(activeBootSpotId);
			activeBootSpotId = null;
		}
		teardownChannel();
		ready = false;
		fault = reason;
		onfault?.(reason);
	}

	// Layout size, not the painted one: a proof scales the plate down to fit,
	// and the card still lays out for its true board size.
	function currentSize() {
		const rect = containerEl
			? { width: containerEl.offsetWidth, height: containerEl.offsetHeight }
			: { width: 0, height: 0 };
		return buildDnSize({ width, rows, look, rect, phone });
	}

	async function sendBootPayload(targetPort: MessagePort): Promise<void> {
		const { theme, tokens } = collectHostTheme(containerEl, stock);
		const size = currentSize();
		const player = readsPlayerNow ? readPlayerSnapshot() : EMPTY_PLAYER_STATE;
		const { fonts, transfer } = await getTransferableCardFonts();
		if (port !== targetPort) return;
		const bootMsg: HostToFrameMessage = {
			type: 'dn:boot',
			html,
			size,
			theme,
			tokens,
			settings: { ...settings },
			spot: spotId,
			player,
			visible,
			fonts: fonts.length > 0 ? fonts : undefined
		};
		postToFrame(bootMsg, transfer);
	}

	function handleFrameLoad(): void {
		if (fault) return;
		loadCount += 1;
		if (loadCount > 1) {
			triggerFault(FRAME_FAULT_NAVIGATION);
		}
	}

	function reloadFrame(): void {
		fault = null;
		ready = false;
		pausedForCrash = false;
		reloadEpoch += 1;
	}

	/** Boots the card again from its current HTML, as Run does in the editor. */
	export function reload(): void {
		reloadFrame();
	}

	function resumeFromCrash(): void {
		cardSafeStart.resumeSpot(spotId);
		reloadFrame();
	}

	// Reload cleanly whenever `html` or `capabilities` props change (e.g. Studio Run).
	$effect(() => {
		const key = contentRevisionKey;
		untrack(() => {
			if (seenContentKey && seenContentKey !== key) {
				fault = null;
				ready = false;
				pausedForCrash = false;
				reloadEpoch += 1;
			}
			seenContentKey = key;
		});
	});

	// Lazy mount via IntersectionObserver plus live visibility tracking.
	$effect(() => {
		const isEager = eager;
		const el = containerEl;
		return untrack(() => {
			if (isEager) {
				shouldMount = true;
				visible = typeof document === 'undefined' ? true : !document.hidden;
			}
			if (!el || typeof IntersectionObserver === 'undefined') {
				shouldMount = true;
				return;
			}
			let intersecting = isEager;
			const updateVisibility = () => {
				const next = intersecting && !document.hidden;
				if (next !== visible) {
					visible = next;
					postToFrame({ type: 'dn:visibility', visible: next });
				}
			};
			const observer = new IntersectionObserver(
				(entries) => {
					const entry = entries.at(-1);
					if (!entry) return;
					if (entry.isIntersecting) shouldMount = true;
					intersecting = entry.isIntersecting;
					updateVisibility();
				},
				{ rootMargin: '200px' }
			);
			observer.observe(el);
			document.addEventListener('visibilitychange', updateVisibility);
			return () => {
				observer.disconnect();
				document.removeEventListener('visibilitychange', updateVisibility);
			};
		});
	});

	// Lifecycle for one iframe boot epoch (handshake + watchdog + bridge host).
	// Read only `reloadEpoch`, `iframeKey`, `shouldMount`, and `fault` reactively
	// so parent wrapper prop re-evaluations (e.g. theme/rows switches) never tear
	// down a live MessagePort without `{#key iframeKey}` also remounting the iframe.
	$effect(() => {
		const _epoch = reloadEpoch;
		const _frameKey = iframeKey;
		const mount = shouldMount;
		const hasFault = fault !== null;
		void _epoch;
		void _frameKey;

		if (!mount || hasFault) return;

		return untrack(() => {
			const currentCardId = cardId;
			const currentConsoleId = consoleId;
			const currentSpotId = spotId;
			const timeoutMs = bootTimeoutMs;
			const currentCaps = capabilities;
			if (!cardSafeStart.beginBoot(currentSpotId)) {
				pausedForCrash = true;
				return;
			}
			pausedForCrash = false;
			activeBootSpotId = currentSpotId;
			ready = false;
			teardownChannel();

			const hostBridge = createCardBridgeHost({
				cardId: currentCardId,
				consoleId: currentConsoleId,
				capabilities: currentCaps,
				hasRecentHostGesture,
				deps: bridgeDeps,
				onReady: () => {
					clearBootTimer();
					if (activeBootSpotId === currentSpotId) {
						cardSafeStart.markReady(currentSpotId);
						activeBootSpotId = null;
					}
					ready = true;
					onready?.();
				}
			});
			bridge = hostBridge;

			bootTimer = setTimeout(() => {
				if (!ready && !fault) {
					triggerFault(FRAME_FAULT_TIMEOUT);
				}
			}, timeoutMs);

			const onWindowMessage = (event: MessageEvent) => {
				if (portConnected || !frameEl) return;
				if (event.origin !== 'null') return;
				if (event.source !== frameEl.contentWindow) return;
				const data = event.data as { type?: string } | null;
				if (!data || data.type !== 'dn:hello') return;

				portConnected = true;
				bootSent = false;
				const channel = new MessageChannel();
				port = channel.port1;
				channel.port1.onmessage = (portEvent: MessageEvent<FrameToHostMessage>) => {
					const msg = portEvent.data;
					if (!msg || typeof msg !== 'object') return;
					if (msg.type === 'dn:connected') {
						if (bootSent) return;
						bootSent = true;
						void sendBootPayload(channel.port1);
						return;
					}
					hostBridge.handleMessage(msg, (reply, transfer) => {
						postToFrame(reply, transfer);
					});
				};
				channel.port1.start();
				frameEl.contentWindow?.postMessage({ type: 'dn:connect' }, '*', [channel.port2]);
			};

			window.addEventListener('message', onWindowMessage);
			return () => {
				window.removeEventListener('message', onWindowMessage);
				if (activeBootSpotId === currentSpotId) {
					cardSafeStart.cancelBoot(currentSpotId);
					activeBootSpotId = null;
				}
				teardownChannel();
			};
		});
	});

	// ResizeObserver pushes pixel and grid size updates into the frame.
	$effect(() => {
		const el = containerEl;
		const isReady = ready;
		const _w = width;
		const _r = rows;
		const _l = look;
		void _w;
		void _r;
		void _l;
		void phone;
		void hostHeight;
		if (!el || !isReady) return;

		return untrack(() => {
			let rafId = 0;
			const pushSize = () => {
				if (!ready || !port) return;
				postToFrame({ type: 'dn:size', size: currentSize() });
			};
			pushSize();

			if (typeof ResizeObserver === 'undefined') return;
			const observer = new ResizeObserver(() => {
				if (rafId) cancelAnimationFrame(rafId);
				rafId = requestAnimationFrame(pushSize);
			});
			observer.observe(el);
			return () => {
				if (rafId) cancelAnimationFrame(rafId);
				observer.disconnect();
			};
		});
	});

	// MutationObserver + prefers-reduced-motion sync theme and token changes live.
	$effect(() => {
		const surface = stock;
		const isReady = ready;
		void themeKey;
		if (!isReady || !port) return;
		return untrack(() => {
			const pushTheme = () => {
				if (!ready || !port) return;
				const { theme, tokens } = collectHostTheme(containerEl, surface);
				postToFrame({ type: 'dn:theme', theme, tokens });
			};
			pushTheme();
			const observer = new MutationObserver(pushTheme);
			observer.observe(document.documentElement, {
				attributes: true,
				attributeFilter: ['data-theme', 'class', 'style']
			});
			const motionQuery =
				typeof window !== 'undefined' && typeof window.matchMedia === 'function'
					? window.matchMedia('(prefers-reduced-motion: reduce)')
					: null;
			motionQuery?.addEventListener('change', pushTheme);
			return () => {
				observer.disconnect();
				motionQuery?.removeEventListener('change', pushTheme);
			};
		});
	});

	// Throttled 1 Hz live player state push ONLY when `player.now` is declared and visible.
	$effect(() => {
		const allowed = readsPlayerNow;
		const isReady = ready;
		const isVisible = visible;
		if (!allowed || !isReady || !isVisible || !port) return;

		const playingState = playerStore.playbackState;
		const np = playerStore.nowPlaying;
		const prog = playerStore.progress;
		const dur = playerStore.duration;
		const qLen = playerStore.queue.length;
		const qIdx = playerStore.currentIndex;
		void prog;
		void dur;

		untrack(() => {
			const key = `${playingState}:${np?.trackSourceId ?? ''}:${qIdx}:${qLen}`;
			const now = Date.now();

			const sendNow = () => {
				clearPlayerTimer();
				if (!ready || !visible || !port || !readsPlayerNow) return;
				lastPlayerPushAt = Date.now();
				lastPlayerKey = key;
				postToFrame({ type: 'dn:player', player: readPlayerSnapshot() });
			};

			if (key !== lastPlayerKey || now - lastPlayerPushAt >= 1000) {
				sendNow();
			} else if (playerThrottleTimer === null) {
				playerThrottleTimer = setTimeout(sendNow, 1000 - (now - lastPlayerPushAt));
			}
		});
	});

	onDestroy(() => {
		if (activeBootSpotId) {
			cardSafeStart.cancelBoot(activeBootSpotId);
			activeBootSpotId = null;
		}
		teardownChannel();
	});
</script>

<div bind:this={containerEl} class="dn-code-frame-host" style:height={hostHeight}>
	{#if pausedForCrash}
		<div class="dn-code-plate-state" role="status">
			<p class="dn-code-plate-title">{title}</p>
			<p class="dn-code-plate-note">{FRAME_PAUSED_CRASH}</p>
			<Button variant="caps-link" size="xs" onclick={resumeFromCrash}>Start</Button>
		</div>
	{:else if fault}
		<div class="dn-code-plate-state" role="alert">
			<p class="dn-code-plate-title">{title}</p>
			<p class="dn-code-plate-note">{fault}</p>
			<Button variant="caps-link" size="xs" onclick={reloadFrame}>Reload</Button>
		</div>
	{:else if shouldMount}
		{#if !ready}
			<div class="dn-code-skeleton" aria-busy="true" aria-label={title}>
				<div class="dn-code-skeleton-bar dn-code-skeleton-bar--short"></div>
				<div class="dn-code-skeleton-bar dn-code-skeleton-bar--wide"></div>
				<div class="dn-code-skeleton-bar dn-code-skeleton-bar--mid"></div>
			</div>
		{/if}
		{#key iframeKey}
			<iframe
				bind:this={frameEl}
				class="dn-code-iframe"
				class:dn-code-iframe--hidden={!ready}
				class:dn-code-iframe--inert={arranging}
				{title}
				src={effectiveRuntimeUrl}
				sandbox="allow-scripts"
				referrerpolicy="no-referrer"
				loading="lazy"
				onload={handleFrameLoad}
			></iframe>
		{/key}
	{:else}
		<div class="dn-code-skeleton" aria-hidden="true">
			<div class="dn-code-skeleton-bar dn-code-skeleton-bar--short"></div>
			<div class="dn-code-skeleton-bar dn-code-skeleton-bar--wide"></div>
		</div>
	{/if}
</div>

<style>
	.dn-code-frame-host {
		position: relative;
		width: 100%;
		overflow: hidden;
		border-radius: inherit;
	}

	.dn-code-iframe {
		display: block;
		width: 100%;
		height: 100%;
		border: 0;
		background: transparent;
	}

	.dn-code-iframe--hidden {
		position: absolute;
		inset: 0;
		opacity: 0;
		pointer-events: none;
	}

	.dn-code-iframe--inert {
		pointer-events: none;
	}

	.dn-code-plate-state {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		justify-content: center;
		gap: 0.5rem;
		height: 100%;
		padding: 1rem 1.25rem;
	}

	.dn-code-plate-title {
		margin: 0;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--dn-title, var(--color-base-content));
	}

	.dn-code-plate-note {
		margin: 0;
		font-size: 0.875rem;
		color: var(--dn-muted);
	}

	.dn-code-skeleton {
		display: flex;
		flex-direction: column;
		justify-content: center;
		gap: 0.75rem;
		height: 100%;
		padding: 1.25rem;
	}

	.dn-code-skeleton-bar {
		height: 0.875rem;
		border-radius: var(--radius-selector, 0.25rem);
		background: color-mix(in oklab, currentColor 10%, transparent);
	}

	.dn-code-skeleton-bar--short {
		width: 32%;
	}

	.dn-code-skeleton-bar--wide {
		width: 78%;
		height: 1.5rem;
	}

	.dn-code-skeleton-bar--mid {
		width: 54%;
	}
</style>
