<script lang="ts">
	import '../../app.css';
	import { browser } from '$app/environment';
	import { beforeNavigate, afterNavigate, goto } from '$app/navigation';
	import { withoutBasePath } from '$lib/utils/basePath';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { hasStoredUserChoice } from '$lib/stores/userChoice.svelte';
	import { sidebarStore } from '$lib/stores/sidebar.svelte';
	import {
		applyAppearance,
		createSidebarSaver
	} from '$lib/features/profile/state/appearance.svelte';
	import { watchMusicBrainzSourceScope } from '$lib/queries/musicbrainz/sourceScope.svelte';
	import { libraryStore } from '$lib/stores/library';
	import { getIntegrationStatusQuery } from '$lib/features/home/queries/home.svelte';
	import { provideAlbumCardAccess } from '$lib/features/album/queries/albumCardAccess.svelte';
	import { getDownloadActivitySummaryQuery } from '$lib/features/downloads/queries/DownloadQueries.svelte';
	import {
		createDownloadActivityObservation,
		reconcileDownloadActivity,
		refreshAfterDownloadActivity
	} from '$lib/features/downloads/queries/downloadActivitySync';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { startQueueSync } from '$lib/features/player/state/queueSync.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { serviceStatusStore } from '$lib/stores/serviceStatus';
	import {
		resumeAudioEngine,
		setAudioDecks,
		setPreviewDeck,
		tryGetAudioEngine,
		unlockIdleDecks
	} from '$lib/features/player/playback/audioElement';
	import { deckSampler } from '$lib/features/discover/state/deckSampler.svelte';
	import {
		playlistModalState,
		registerPlaylistModal,
		resetPlaylistModal,
		unregisterPlaylistModal,
		type PlaylistModalHandle
	} from '$lib/features/playlists/state/playlistModal.svelte';
	import { readHosting } from '$lib/features/jam/queries/jam.svelte';
	import { jamDrawer } from '$lib/features/jam/state/jamDrawer.svelte';
	import { startJamFeed } from '$lib/features/jam/state/jamFeed.svelte';
	import {
		loadBatchDownloadIndicator,
		loadCacheSyncIndicator,
		loadDiscographyModal,
		loadJamDrawer,
		loadLibraryActivityStrip,
		loadLockScreen,
		loadMoreNavSheet,
		loadPlayer,
		loadPlaylistModal,
		loadPreviewWidget,
		loadSearchDialog,
		loadShortcutCheatSheetModal,
		loadSpeakerFeed,
		loadVersionOverlays
	} from '$lib/shell/lazyComponentLoaders';
	import { discographyDownloadStore } from '$lib/features/downloads/state/discographyDownload.svelte';
	import { batchDownloadStore } from '$lib/features/downloads/state/batchDownloadStatus.svelte';
	import { syncStatus } from '$lib/stores/syncStatus.svelte';
	import DegradedBanner from '$lib/shell/DegradedBanner.svelte';
	import Footer from '$lib/shell/Footer.svelte';
	import FritFrame from '$lib/ui/FritFrame.svelte';
	import { part } from '$lib/ui/parts';
	import Toaster from '$lib/ui/Toaster.svelte';
	import { onMount, onDestroy, untrack } from 'svelte';
	import { cancelPendingImages } from '$lib/media/lazyImage';
	import { nowPlayingStore } from '$lib/features/player/state/nowPlayingSessions.svelte';
	import { nowPlayingReporter } from '$lib/features/player/state/nowPlayingReporter.svelte';
	import { createNavigationProgressController } from '$lib/shell/navigationProgress';
	import type { Snippet } from 'svelte';
	import { serverEvents } from '$lib/queries/events/dispatcher';
	import { muxEventStream } from '$lib/queries/events/MuxEventStream';
	import { getLibraryActivityQuery } from '$lib/features/library-management/queries/LibraryActivityQueries.svelte';
	import TopBar from '$lib/shell/TopBar.svelte';
	import SidebarNav from '$lib/shell/SidebarNav.svelte';
	import BottomNav from '$lib/shell/BottomNav.svelte';
	import {
		handleGoToChordKey,
		matchCommandSlipShortcut,
		matchShortcutSheetToggle
	} from '$lib/shell/shellShortcuts';
	import { createGoToChordController } from '$lib/utils/keyboard';

	let { children }: { children: Snippet } = $props();

	// The player's two decks: one plays while the next track loads on the other,
	// plus one unrouted element for cross-origin 30s previews.
	let deckA = $state<HTMLAudioElement | undefined>(undefined);
	let deckB = $state<HTMLAudioElement | undefined>(undefined);
	let previewDeck = $state<HTMLAudioElement | undefined>(undefined);
	let playlistModalRef = $state<PlaylistModalHandle | undefined>(undefined);
	let showNavigationProgress = $state(false);
	let currentPath = $state(browser ? withoutBasePath(window.location.pathname) : '/');
	let versionUpdateAvailable = $state(false);
	let idleOverlaysReady = $state(false);
	let searchOpen = $state(false);
	let moreOpen = $state(false);
	let shortcutsOpen = $state(false);
	let goToChordActive = $state(false);
	const goToChord = createGoToChordController((active) => {
		goToChordActive = active;
	});
	// Desktop-only drawer binding: below md (768px) SidebarNav is hidden and
	// DaisyUI's `.drawer-toggle:checked` locks root scrolling with no toggle to uncheck it.
	const DESKTOP_SIDEBAR_QUERY = '(min-width: 768px)';
	let isDesktopSidebar = $state(
		browser && typeof window.matchMedia === 'function'
			? window.matchMedia(DESKTOP_SIDEBAR_QUERY).matches
			: false
	);
	// Only the Settings index has its own scrolling panes. The setup guide scrolls with the page.
	const isSettingsPane = $derived(currentPath === '/settings');
	// Working pages stay plain: Settings, Library Management and Downloads.
	const PLAIN_PAGES = /^\/(settings|library\/management|downloads)(\/|$)/;
	const framed = $derived(!PLAIN_PAGES.test(currentPath));

	// Session-wide reads: the sidebar, page gates and album cards use them.
	const integrationStatusQuery = getIntegrationStatusQuery();
	provideAlbumCardAccess();
	// Kept in the shell so download landing reconciliation still runs on mobile when SidebarNav is unmounted.
	const downloadActivityQuery = getDownloadActivitySummaryQuery();
	const libraryActivityQuery = getLibraryActivityQuery(() => authStore.user?.id);
	const downloadActivityObserved = createDownloadActivityObservation();
	let downloadActivityFromSse = false;
	$effect(() => {
		void downloadActivityQuery.dataUpdatedAt;
		const userId = authStore.user?.id ?? null;
		const actions = reconcileDownloadActivity(
			downloadActivityObserved,
			userId,
			downloadActivityQuery.data
		);
		const fromSse = downloadActivityFromSse;
		downloadActivityFromSse = false;
		for (const mbid of actions.landedMbids) libraryStore.addMbid(mbid);

		if (actions.refreshDetails && userId) {
			void refreshAfterDownloadActivity(userId, actions, { fromSse });
		}
	});
	const viewer = $derived({
		isAdmin: authStore.isAdmin,
		isCurator: authStore.isTrusted,
		soundAnalysisEnabled: integrationStatusQuery.data?.sound_analysis === true
	});
	// The account's theme, sidebar state, the site's CSS and the person's own, swapped when the account changes.
	applyAppearance();
	const saveSidebar = createSidebarSaver();

	$effect(() => {
		if (!browser || typeof window.matchMedia !== 'function') return;
		const mq = window.matchMedia(DESKTOP_SIDEBAR_QUERY);
		isDesktopSidebar = mq.matches;
		const onChange = (event: MediaQueryListEvent) => {
			isDesktopSidebar = event.matches;
		};
		mq.addEventListener('change', onChange);
		return () => mq.removeEventListener('change', onChange);
	});

	// A host's own queue showing for a moment is better than no player for long.
	const JAM_WAIT_MS = 1000;
	const NAV_PROGRESS_DELAY_MS = 120;
	const NAV_PROGRESS_MIN_VISIBLE_MS = 220;
	const navigationProgress = createNavigationProgressController({
		delayMs: NAV_PROGRESS_DELAY_MS,
		minVisibleMs: NAV_PROGRESS_MIN_VISIBLE_MS,
		onVisibleChange: (visible) => {
			showNavigationProgress = visible;
		}
	});

	beforeNavigate((navigation) => {
		goToChord.clear();
		const fromPath = navigation.from?.url.pathname;
		const toPath = navigation.to?.url.pathname;
		if (fromPath !== toPath) serviceStatusStore.clear();
		navigationProgress.start();
		cancelPendingImages();
	});

	afterNavigate(() => {
		if (browser) {
			currentPath = withoutBasePath(window.location.pathname);
		}
		navigationProgress.finish();
	});

	let mounted = true;
	let dspLoaded = false;

	function deferInit(fn: () => void): () => void {
		if ('requestIdleCallback' in window) {
			const id = window.requestIdleCallback(fn, { timeout: 2000 });
			return () => window.cancelIdleCallback(id);
		}
		const id = setTimeout(fn, 100);
		return () => clearTimeout(id);
	}

	const openSearch = () => (searchOpen = true);
	const openShortcuts = () => (shortcutsOpen = true);
	function handleShellKeydown(e: KeyboardEvent) {
		const slip = matchCommandSlipShortcut(e, searchOpen);
		const toggleHelp = !slip && matchShortcutSheetToggle(e, shortcutsOpen);
		if (slip || toggleHelp) {
			goToChord.clear();
			e.preventDefault();
			e.stopImmediatePropagation();
			if (slip) searchOpen = slip === 'open' ? true : !searchOpen;
			else shortcutsOpen = !shortcutsOpen;
			return;
		}
		const nav = handleGoToChordKey(e, goToChord, viewer);
		if (nav && nav !== 'handled') void goto(nav);
	}

	function replayDspToEngine(): void {
		if (
			!dspLoaded &&
			!tryGetAudioEngine()?.hasActiveDsp() &&
			!hasStoredUserChoice(
				[
					'droppedneedle_player_eq',
					'droppedneedle_player_autoeq',
					'droppedneedle_player_tilt',
					'droppedneedle_player_crossfeed'
				],
				['droppedneedle_eq_settings']
			)
		) {
			return;
		}
		dspLoaded = true;
		void import('$lib/features/player/state/replayDsp')
			.then(({ replayDsp }) => {
				if (mounted) replayDsp();
			})
			.catch((error: unknown) => {
				console.warn('Could not load DSP state', error);
			});
	}

	onMount(() => {
		if (deckA && deckB) {
			setAudioDecks([deckA, deckB]);
			replayDspToEngine();
		}
		if (previewDeck) {
			setPreviewDeck(previewDeck);
		}
		const cancelIdleOverlays = deferInit(() => {
			if (mounted) idleOverlaysReady = true;
		});

		const first = { once: true, capture: true };
		const dropResume = () => {
			document.removeEventListener('click', resumeAudioContext, first);
			document.removeEventListener('keydown', resumeAudioContext, first);
		};
		const resumeAudioContext = () => {
			void resumeAudioEngine();
			unlockIdleDecks();
			dropResume();
		};
		const clearChord = () => goToChord.clear();
		const onVis = () => {
			if (document.hidden) goToChord.clear();
		};
		// Before what was pressed hears of it: a deck it claims first stays locked.
		document.addEventListener('click', resumeAudioContext, first);
		document.addEventListener('keydown', resumeAudioContext, first);
		document.addEventListener('keydown', handleShellKeydown);
		window.addEventListener('blur', clearChord);
		document.addEventListener('visibilitychange', onVis);
		return () => {
			cancelIdleOverlays();
			dropResume();
			document.removeEventListener('keydown', handleShellKeydown);
			window.removeEventListener('blur', clearChord);
			document.removeEventListener('visibilitychange', onVis);
		};
	});

	function useLazy<T>(
		ready: () => boolean,
		load: () => Promise<T>,
		what?: string,
		onReset?: () => void
	): { current: T | null } {
		let current = $state.raw<T | null>(null);
		$effect(() => {
			if (current || !ready()) return;
			let cancelled = false;
			void load()
				.then((component) => {
					if (!cancelled) current = component;
				})
				.catch((error: unknown) => {
					if (cancelled) return;
					onReset?.();
					if (what) toastStore.fromError(error, `Could not load ${what}. Try again.`);
					else console.warn('Could not load shell widget', error);
				});
			return () => {
				cancelled = true;
			};
		});
		return {
			get current() {
				return current;
			},
			set current(next: T | null) {
				current = next;
			}
		};
	}

	const PlaylistModal = useLazy(
		() => playlistModalState.shouldMount,
		loadPlaylistModal,
		'the playlist dialog',
		resetPlaylistModal
	);
	const DiscographyModal = useLazy(
		() => discographyDownloadStore.open,
		loadDiscographyModal,
		'the discography dialog',
		() => discographyDownloadStore.close()
	);
	const JamDrawer = useLazy(
		() => jamDrawer.open,
		loadJamDrawer,
		'the Jam',
		() => (jamDrawer.open = false)
	);
	const SearchDialog = useLazy(
		() => searchOpen,
		loadSearchDialog,
		'search',
		() => (searchOpen = false)
	);
	const MoreNavSheet = useLazy(
		() => moreOpen,
		loadMoreNavSheet,
		'the navigation menu',
		() => (moreOpen = false)
	);
	const ShortcutCheatSheetModal = useLazy(
		() => shortcutsOpen,
		loadShortcutCheatSheetModal,
		'keyboard shortcuts',
		() => (shortcutsOpen = false)
	);

	const needsPlayer = $derived(
		Boolean(playerStore.isPlayerVisible || playerStore.nowPlaying || playerStore.queue?.length)
	);

	const Player = useLazy(() => needsPlayer, loadPlayer, 'the player bar');

	// One-sound rule enforced even before PreviewWidget's chunk finishes loading.
	let wasPlaying = false;
	$effect(() => {
		const playing = playerStore.isPlaying;
		if (playing && !wasPlaying && deckSampler.status !== 'idle') {
			deckSampler.stop();
		}
		wasPlaying = playing;
	});

	const PreviewWidget = useLazy(
		() => deckSampler.status !== 'idle',
		loadPreviewWidget,
		'the preview player'
	);
	const CacheSyncIndicator = useLazy(() => syncStatus.showIndicator, loadCacheSyncIndicator);
	const VersionOverlays = useLazy(() => idleOverlaysReady, loadVersionOverlays);
	const SpeakerFeed = useLazy(
		() => integrationStatusQuery.data?.speakers === true && idleOverlaysReady,
		loadSpeakerFeed
	);
	const BatchDownloadIndicator = useLazy(
		() => batchDownloadStore.hasActive,
		loadBatchDownloadIndicator
	);
	const hasLibraryActivity = $derived((libraryActivityQuery.data?.work_items.length ?? 0) > 0);
	const LibraryActivityStrip = useLazy(() => hasLibraryActivity, loadLibraryActivityStrip);

	const needsLockScreen = $derived(
		Boolean(authStore.user?.id) && (needsPlayer || deckSampler.status !== 'idle')
	);
	let stopLockScreen: (() => void) | null = null;
	$effect(() => {
		if (!needsLockScreen) {
			stopLockScreen?.();
			stopLockScreen = null;
			return;
		}
		if (stopLockScreen) return;
		let cancelled = false;
		void loadLockScreen()
			.then(({ startLockScreen }) => {
				if (!cancelled && !stopLockScreen) {
					stopLockScreen = startLockScreen(playerStore);
				}
			})
			.catch(() => undefined);
		return () => {
			cancelled = true;
		};
	});

	$effect(() => {
		if (!playlistModalRef) return;
		const ref = playlistModalRef;
		registerPlaylistModal(ref);
		return () => unregisterPlaylistModal(ref);
	});

	// auth-gated work must track the session reactively: an in-app login is a
	// goto() that never remounts this layout, so mount-time checks left integrations
	// disabled until hard refresh (#155). bodies run untracked so only the auth flag
	// re-triggers them - nowPlayingReporter.start() reads player $state and would
	// otherwise restart every service on each play/pause.
	$effect(() => {
		const sessionUserId = authStore.user?.id ?? null;
		untrack(() => {
			resetPlaylistModal();
			discographyDownloadStore.close();
			batchDownloadStore.clear();
			PlaylistModal.current = null;
			playlistModalRef = undefined;
			libraryStore.setSession(sessionUserId);
			if (deckA && deckB) replayDspToEngine();
		});
		if (sessionUserId) {
			const cancelDeferred = untrack(() => {
				let cancelled = false;
				const sameUser = () => !cancelled && authStore.user?.id === sessionUserId;
				const cancelIdle = deferInit(() => {
					if (!sameUser()) return;
					// A host's player shows the Jam instead. Their own queue waits for its end.
					void readHosting(JAM_WAIT_MS)
						.then((hosting) => {
							if (hosting || !sameUser()) return;
							void import('$lib/features/player/state/restoreSession')
								.then(({ restoreOwnQueue }) => {
									if (sameUser()) void restoreOwnQueue(true);
								})
								.catch((error: unknown) => {
									if (!cancelled) console.warn('Could not load restoreSession', error);
								});
						})
						.catch(() => undefined);
					void import('$lib/features/player/state/scrobble.svelte')
						.then(({ scrobbleManager }) => {
							if (sameUser()) void scrobbleManager.init();
						})
						.catch((error: unknown) => {
							if (!cancelled) console.warn('Could not load scrobbleManager', error);
						});
					syncStatus.connect();
				});
				return () => {
					cancelled = true;
					cancelIdle();
				};
			});
			return () => {
				cancelDeferred();
				syncStatus.disconnect();
			};
		} else {
			untrack(() => {
				syncStatus.disconnect();
			});
		}
	});
	$effect(() => {
		if (!authStore.user?.id) return;
		return watchMusicBrainzSourceScope();
	});

	$effect(() => {
		const sessionUserId = authStore.user?.id;
		if (!sessionUserId) return;
		const unsubDownloadsChanged = untrack(() =>
			serverEvents.on('downloads.changed', () => {
				downloadActivityFromSse = true;
			})
		);
		const stopQueueSync = untrack(() => startQueueSync(playerStore));
		const stopJamFeed = untrack(() => {
			serverEvents.start({
				userId: sessionUserId,
				// Their role can change while they are signed in.
				get isAdmin() {
					return authStore.isAdmin;
				}
			});
			return startJamFeed(sessionUserId);
		});
		untrack(() => {
			// presence is server-driven now (the backend polls upstream servers itself),
			// so it no longer waits on integration status
			nowPlayingStore.start();
			nowPlayingReporter.start();
			// The tab's single multiplexed stream; connect last so the
			// dispatcher starts on a disconnected stream and refreshes exactly
			// once via the first open instead of doubling with a direct
			// refresh. syncStatus connects deferred after this on purpose - its
			// seed/generation guard covers either order.
			muxEventStream.connect(sessionUserId);
		});
		return () => {
			unsubDownloadsChanged();
			stopQueueSync();
			stopJamFeed();
			downloadActivityFromSse = false;
			serverEvents.stop();
			nowPlayingStore.stop();
			nowPlayingReporter.stop();
			muxEventStream.disconnect();
		};
	});

	onDestroy(() => {
		mounted = false;
		goToChord.clear();
		stopLockScreen?.();
		stopLockScreen = null;
		setPreviewDeck(null);
		navigationProgress.cleanup();
		syncStatus.disconnect();
		muxEventStream.disconnect();
		resetPlaylistModal();
		discographyDownloadStore.close();
		batchDownloadStore.clear();
	});
</script>

<a
	href="#main-content"
	class="sr-only focus:not-sr-only focus:fixed focus:top-2 focus:left-2 focus:z-120 focus:rounded-field focus:bg-action focus:px-4 focus:py-2 focus:font-semibold focus:text-action-content"
>
	Skip to main content
</a>

{#if showNavigationProgress}
	<div class="fixed top-0 left-0 right-0 z-120 pointer-events-none">
		<progress class="progress dn-progress w-full h-1" aria-label="Loading page"></progress>
	</div>
{/if}

<div class="drawer md:drawer-open" data-part={part('shell')}>
	<input
		id="main-drawer"
		type="checkbox"
		class="drawer-toggle"
		aria-label={sidebarStore.expanded ? 'Collapse sidebar' : 'Expand sidebar'}
		aria-hidden={!isDesktopSidebar}
		tabindex={isDesktopSidebar ? undefined : -1}
		checked={isDesktopSidebar && sidebarStore.expanded}
		onchange={(event) => {
			if (isDesktopSidebar) saveSidebar(event.currentTarget.checked);
		}}
	/>

	<div
		class="drawer-content flex min-w-0 flex-col isolate"
		class:droppedneedle-pane-mode={isSettingsPane}
	>
		<TopBar onsearch={openSearch} />
		<DegradedBanner />
		{#if VersionOverlays.current}
			<VersionOverlays.current bind:updateAvailable={versionUpdateAvailable} />
		{/if}
		{#if LibraryActivityStrip.current}
			<LibraryActivityStrip.current activity={libraryActivityQuery.data} />
		{/if}

		<div
			class="droppedneedle-main-content flex-1"
			class:droppedneedle-player-visible={playerStore.isPlayerVisible}
			data-part={part('page')}
		>
			{#if framed}
				{#key currentPath}<FritFrame />{/key}
			{/if}
			<main id="main-content" tabindex="-1" class="flex min-h-0 min-w-0 flex-1 flex-col">
				{@render children()}
			</main>
			{#if !isSettingsPane}<Footer {framed} onshortcuts={openShortcuts} />{/if}
		</div>
	</div>

	{#if isDesktopSidebar}
		<SidebarNav
			{currentPath}
			{viewer}
			updateAvailable={versionUpdateAvailable}
			onsearch={openSearch}
			ontoggle={() => {
				if (isDesktopSidebar) saveSidebar(!sidebarStore.expanded);
			}}
		/>
	{/if}
</div>

<BottomNav
	{currentPath}
	{viewer}
	updateAvailable={versionUpdateAvailable}
	onsearch={openSearch}
	onmore={() => (moreOpen = true)}
/>
{#if MoreNavSheet.current}
	<MoreNavSheet.current
		bind:open={moreOpen}
		{currentPath}
		{viewer}
		updateAvailable={versionUpdateAvailable}
		onshortcuts={openShortcuts}
	/>
{/if}
{#if SearchDialog.current}
	<SearchDialog.current bind:open={searchOpen} {viewer} />
{/if}
{#if ShortcutCheatSheetModal.current}
	<ShortcutCheatSheetModal.current bind:open={shortcutsOpen} {viewer} />
{/if}
{#if goToChordActive}
	<div
		role="status"
		class="pointer-events-none fixed right-4 flex items-center gap-2 rounded-field border border-edge bg-base-200 px-3 py-1.5 font-mono text-xs"
		style:z-index={58}
		style:bottom={playerStore.isPlayerVisible
			? 'calc(var(--ms-bottom-nav-offset) + var(--ms-player-clearance) + 0.5rem)'
			: 'calc(var(--ms-bottom-nav-offset) + 0.75rem)'}
	>
		<kbd class="font-semibold text-primary">G</kbd>
		<span class="text-muted">Go to...</span>
	</div>
{/if}
<Toaster abovePlayer={playerStore.isPlayerVisible} />

{#if browser}
	<audio bind:this={deckA} preload="auto"></audio>
	<audio bind:this={deckB} preload="auto"></audio>
	<audio bind:this={previewDeck} preload="none"></audio>
{/if}

{#if Player.current}
	<Player.current />
{/if}
{#if PreviewWidget.current}
	<PreviewWidget.current />
{/if}
{#if CacheSyncIndicator.current}
	<CacheSyncIndicator.current />
{/if}
{#if BatchDownloadIndicator.current}
	<BatchDownloadIndicator.current />
{/if}
{#if DiscographyModal.current}
	<DiscographyModal.current />
{/if}
{#if PlaylistModal.current}
	<PlaylistModal.current bind:this={playlistModalRef} />
{/if}
{#if JamDrawer.current}
	<JamDrawer.current />
{/if}
{#if SpeakerFeed.current}
	<SpeakerFeed.current />
{/if}

<style>
	.dn-progress {
		color: var(--dn-action);
	}

	.droppedneedle-main-content {
		/* holds the dot frame, behind the page inside the column's own stacking context */
		position: relative;
		display: flex;
		flex-direction: column;
		/* fill at least the viewport below the topbar so a short page's footer still anchors to the bottom */
		min-height: calc(100dvh - 4rem - var(--ms-safe-top));
		max-width: 100vw;
		min-width: 0;
		overflow-x: clip;
		padding-bottom: calc(var(--ms-bottom-nav-offset) + var(--ms-page-bottom-gap));
	}

	/* The page inside the shell. Global, so a page's own rules keep winning. */
	:global(.droppedneedle-main-content > *) {
		min-width: 0;
	}

	:global(.droppedneedle-main-content :where(p, li, code, pre)) {
		max-width: 100%;
		overflow-wrap: anywhere;
	}

	:global(.droppedneedle-main-content :where(img, video, canvas, svg)) {
		max-width: 100%;
	}

	/* Page titles and big section headings use the display face, like modal
	   titles, always uppercase. Anton has one weight and is for big type
	   only, so an h2 set smaller than text-lg keeps the body face. */
	:global(
		.droppedneedle-main-content
			:is(h1, h2:is(.text-lg, .text-xl, .text-2xl, .text-3xl, .text-4xl, .text-5xl, .text-6xl))
	) {
		font-family: var(--font-display);
		font-weight: 400;
		letter-spacing: 0.01em;
		text-transform: uppercase;
	}

	/* a page's title is in the title colour (acid in dark, forest in light);
	   section headings stay in the text colour */
	:global(.droppedneedle-main-content h1:not(.alert *)) {
		color: var(--dn-title);
	}

	/* smaller structural labels go uppercase; content names keep their case via .hero-title */
	:global(.droppedneedle-main-content h2:not(.hero-title)) {
		text-transform: uppercase;
	}

	.droppedneedle-main-content.droppedneedle-player-visible {
		padding-bottom: calc(
			var(--ms-bottom-nav-offset) + var(--ms-player-clearance) + var(--ms-page-bottom-gap)
		);
	}

	/* Settings runs as a fixed two-pane app surface at desktop widths: the drawer
	   column locks to the viewport and the page's own panes scroll instead of the
	   document, so the shell stops emitting a third whole-page scrollbar. The
	   footer is omitted on this route, so main-content's fill-the-viewport
	   min-height would force a phantom document overflow; neutralize it and let
	   flexbox distribute the locked height instead. */
	@media (min-width: 1024px) {
		.drawer-content.droppedneedle-pane-mode {
			height: 100dvh;
			overflow: hidden;
		}

		.droppedneedle-pane-mode .droppedneedle-main-content {
			min-height: 0;
		}
	}

	@media (min-width: 768px) {
		.droppedneedle-main-content {
			padding-bottom: 0;
		}

		.droppedneedle-main-content.droppedneedle-player-visible {
			padding-bottom: var(--ms-player-clearance);
		}
	}
</style>
