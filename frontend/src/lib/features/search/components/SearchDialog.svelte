<!--
	Crate Command Slip (Cmd/Ctrl+K and /): unified keyboard-first quick jump
	for local library hits, catalog suggestions, pasted music links, role-gated
	pages/settings, and theme/player actions. Dynamically imported on first open
	so it stays out of the Home static bundle.
-->
<script lang="ts">
	import { goto } from '$app/navigation';
	import { untrack } from 'svelte';
	import {
		ArrowUpRight,
		ClipboardPaste,
		Compass,
		Link2,
		ListMusic,
		Palette,
		Play,
		Search,
		Settings,
		SlidersHorizontal,
		UserRound,
		X
	} from 'lucide-svelte';
	import PlaceMark from '$lib/features/album/components/PlaceMark.svelte';
	import { getLibrarySearchQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
	import {
		albumCoverUrl,
		matchTrackToQueueItem
	} from '$lib/features/library/queries/LocalV3Adapters';
	import { fetchLocalAlbumTracksV3 } from '$lib/features/library/queries/LocalV3Queries.svelte';
	import type { AlbumView, ArtistView, TrackView } from '$lib/features/library/queries/types';
	import {
		buildDiscoveryQueueFromLocal,
		withPlayedFrom
	} from '$lib/features/player/playback/queueHelpers';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { playerDrawer } from '$lib/features/player/state/playerDrawer.svelte';
	import { createThemeSaver } from '$lib/features/profile/state/appearance.svelte';
	import {
		imageMbid,
		isLocalOnlyRow,
		toSuggestResultsV1
	} from '$lib/features/search/queries/SearchV3Adapters';
	import { getSearchSuggestionsV3Query } from '$lib/features/search/queries/SearchV3Queries.svelte';
	import type { SearchRemoteStatus, SuggestResult } from '$lib/features/search/queries/types';
	import {
		buildCommandEntries,
		detectMusicLink,
		filterCommands,
		getQuickJumps,
		type CommandActionId,
		type CommandEntry,
		type DetectedMusicLink
	} from '$lib/features/search/state/commandRegistry';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import ArtistImage from '$lib/media/ArtistImage.svelte';
	import type { NavViewer } from '$lib/shell/navItems';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { themeStore } from '$lib/stores/theme.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { albumHref, artistHref, libraryAlbumHref } from '$lib/utils/entityRoutes';

	interface Props {
		open: boolean;
		viewer?: NavViewer;
	}

	let { open = $bindable(false), viewer }: Props = $props();

	type SlipSectionId = 'link' | 'library' | 'catalog' | 'goto' | 'actions';

	type SlipItem =
		| { kind: 'link'; id: string; section: 'link'; link: DetectedMusicLink }
		| { kind: 'local-artist'; id: string; section: 'library'; artist: ArtistView }
		| { kind: 'local-album'; id: string; section: 'library'; album: AlbumView }
		| { kind: 'local-track'; id: string; section: 'library'; track: TrackView }
		| { kind: 'catalog'; id: string; section: 'catalog'; result: SuggestResult }
		| { kind: 'command'; id: string; section: 'goto' | 'actions'; command: CommandEntry }
		| { kind: 'search-all'; id: string; section: 'catalog'; term: string };

	interface SlipSection {
		id: SlipSectionId;
		label: string;
		items: { item: SlipItem; index: number }[];
	}

	const SECTION_LABELS: Record<SlipSectionId, string> = {
		link: 'LINK DETECTED',
		library: 'IN YOUR LIBRARY',
		catalog: 'CATALOG',
		goto: 'GO TO',
		actions: 'ACTIONS'
	};

	const LOCAL_DEBOUNCE_MS = 180;
	const CATALOG_DEBOUNCE_MS = 350;
	const CATALOG_FETCH_LIMIT = 8;
	const CATALOG_DISPLAY_LIMIT = 5;

	const listboxId = 'command-slip-listbox';
	const optionId = (index: number) => `command-slip-option-${index}`;

	const saveTheme = createThemeSaver();

	let query = $state('');
	let localTerm = $state('');
	let catalogTerm = $state('');
	let activeIndex = $state(-1);
	let inputEl = $state<HTMLInputElement | null>(null);
	let listboxEl = $state<HTMLDivElement | null>(null);

	let localTimer: ReturnType<typeof setTimeout> | null = null;
	let catalogTimer: ReturnType<typeof setTimeout> | null = null;
	let lastPointerX = -1;
	let lastPointerY = -1;

	const canPaste = typeof navigator !== 'undefined' && Boolean(navigator.clipboard?.readText);

	const effectiveViewer = $derived<NavViewer>(
		viewer ?? {
			isAdmin: authStore.isAdmin,
			isCurator: authStore.isTrusted,
			soundAnalysisEnabled: false
		}
	);

	const playerState = $derived({
		hasTrack: Boolean(playerStore.nowPlaying || playerStore.queue.length > 0),
		isPlaying: playerStore.isPlaying,
		shuffleEnabled: playerStore.shuffleEnabled,
		canOpenDrawer: Boolean(
			(playerStore.isPlayerVisible && playerStore.nowPlaying && playerDrawer.hosted) ||
			playerDrawer.roomMounted
		)
	});

	const allCommands = $derived(
		buildCommandEntries({
			viewer: effectiveViewer,
			theme: themeStore.preference,
			player: playerState,
			signedIn: authStore.isAuthenticated || Boolean(authStore.user)
		})
	);

	const trimmed = $derived(query.trim());
	const isCommandMode = $derived(trimmed.startsWith('>'));
	const detectedLink = $derived(!isCommandMode ? detectMusicLink(trimmed) : null);
	const isTextSearch = $derived(open && !isCommandMode && !detectedLink && trimmed.length >= 2);

	const localQuery = getLibrarySearchQuery(() =>
		open && !isCommandMode && !detectedLink ? localTerm : ''
	);

	const catalogQuery = getSearchSuggestionsV3Query(
		() => catalogTerm,
		() => open && !isCommandMode && !detectedLink && catalogTerm.length >= 3,
		CATALOG_FETCH_LIMIT
	);

	const localResults = $derived(
		isTextSearch && localTerm === trimmed ? (localQuery.data ?? null) : null
	);

	const catalogSuggestions = $derived.by((): SuggestResult[] => {
		if (!isTextSearch || catalogTerm !== trimmed || trimmed.length < 3) return [];
		const raw = toSuggestResultsV1(catalogQuery.data?.results ?? []);
		const seenArtistIds = new Set(
			(localResults?.artists ?? [])
				.slice(0, 2)
				.flatMap((artist) => [artist.id, artist.artist_mbid ?? ''])
				.filter(Boolean)
				.map((id) => id.toLowerCase())
		);
		const seenAlbumIds = new Set(
			(localResults?.albums ?? [])
				.slice(0, 3)
				.flatMap((album) => [album.id, album.release_group_mbid ?? ''])
				.filter(Boolean)
				.map((id) => id.toLowerCase())
		);
		return raw
			.filter((row) => {
				const keys = [row.musicbrainz_id, row.local_id ?? '']
					.filter(Boolean)
					.map((id) => id.toLowerCase());
				const seen = row.type === 'artist' ? seenArtistIds : seenAlbumIds;
				return !keys.some((key) => seen.has(key));
			})
			.slice(0, CATALOG_DISPLAY_LIMIT);
	});

	const catalogStatus = $derived<SearchRemoteStatus>(
		catalogQuery.isError ? 'error' : (catalogQuery.data?.status ?? 'ok')
	);

	const waitingLocal = $derived(
		isTextSearch && (localTerm !== trimmed || (localTerm === trimmed && localQuery.isFetching))
	);
	const waitingCatalog = $derived(
		isTextSearch &&
			trimmed.length >= 3 &&
			(catalogTerm !== trimmed || (catalogTerm === trimmed && catalogQuery.isFetching))
	);
	const isLoading = $derived(waitingLocal || waitingCatalog);

	const slipModel = $derived.by((): { sections: SlipSection[]; flatItems: SlipItem[] } => {
		const rawSections: { id: SlipSectionId; items: SlipItem[] }[] = [];

		if (detectedLink) {
			rawSections.push({
				id: 'link',
				items: [{ kind: 'link', id: 'detected-link', section: 'link', link: detectedLink }]
			});
		} else if (isCommandMode) {
			const matched = filterCommands(allCommands, trimmed, { commandMode: true, limit: 16 });
			const actions = matched
				.filter((cmd) => cmd.group === 'action')
				.map<SlipItem>((command) => ({
					kind: 'command',
					id: command.id,
					section: 'actions',
					command
				}));
			const pages = matched
				.filter((cmd) => cmd.group === 'navigate')
				.map<SlipItem>((command) => ({
					kind: 'command',
					id: command.id,
					section: 'goto',
					command
				}));
			if (actions.length > 0) rawSections.push({ id: 'actions', items: actions });
			if (pages.length > 0) rawSections.push({ id: 'goto', items: pages });
		} else if (!trimmed) {
			const quickJumps = getQuickJumps(allCommands).map<SlipItem>((command) => ({
				kind: 'command',
				id: command.id,
				section: 'goto',
				command
			}));
			if (quickJumps.length > 0) rawSections.push({ id: 'goto', items: quickJumps });
		} else {
			const libraryItems: SlipItem[] = [];
			if (localResults) {
				for (const artist of localResults.artists.slice(0, 2)) {
					libraryItems.push({
						kind: 'local-artist',
						id: `local-artist:${artist.id}`,
						section: 'library',
						artist
					});
				}
				for (const album of localResults.albums.slice(0, 3)) {
					libraryItems.push({
						kind: 'local-album',
						id: `local-album:${album.id}`,
						section: 'library',
						album
					});
				}
				for (const track of localResults.tracks.slice(0, 3)) {
					libraryItems.push({
						kind: 'local-track',
						id: `local-track:${track.id}`,
						section: 'library',
						track
					});
				}
			}
			if (libraryItems.length > 0) rawSections.push({ id: 'library', items: libraryItems });

			const catalogItems: SlipItem[] = catalogSuggestions.map((result) => ({
				kind: 'catalog',
				id: `catalog:${result.type}:${result.musicbrainz_id}`,
				section: 'catalog',
				result
			}));
			if (trimmed.length >= 2) {
				catalogItems.push({
					kind: 'search-all',
					id: 'search-all',
					section: 'catalog',
					term: trimmed
				});
			}
			if (catalogItems.length > 0) rawSections.push({ id: 'catalog', items: catalogItems });

			const matchedCommands = filterCommands(allCommands, trimmed, { limit: 7 });
			const gotoItems = matchedCommands
				.filter((c) => c.group === 'navigate')
				.slice(0, 4)
				.map<SlipItem>((command) => ({
					kind: 'command',
					id: command.id,
					section: 'goto',
					command
				}));
			if (gotoItems.length > 0) rawSections.push({ id: 'goto', items: gotoItems });

			const actionItems = matchedCommands
				.filter((c) => c.group === 'action')
				.slice(0, 3)
				.map<SlipItem>((command) => ({
					kind: 'command',
					id: command.id,
					section: 'actions',
					command
				}));
			if (actionItems.length > 0) rawSections.push({ id: 'actions', items: actionItems });
		}

		// Flatten strictly in rendered section order so activeIndex always matches DOM order.
		const flatItems: SlipItem[] = [];
		const sections: SlipSection[] = [];
		for (const section of rawSections) {
			const indexed = section.items.map((item) => {
				const index = flatItems.length;
				flatItems.push(item);
				return { item, index };
			});
			sections.push({ id: section.id, label: SECTION_LABELS[section.id], items: indexed });
		}
		return { sections, flatItems };
	});

	const sections = $derived(slipModel.sections);
	const flatItems = $derived(slipModel.flatItems);
	const hasOptions = $derived(flatItems.length > 0);
	const showSkeleton = $derived(
		isTextSearch &&
			isLoading &&
			!flatItems.some((item) => item.kind !== 'search-all' && item.kind !== 'command')
	);
	const listboxRendered = $derived(!showSkeleton && hasOptions);
	const activeDescendant = $derived(
		listboxRendered && activeIndex >= 0 && activeIndex < flatItems.length
			? optionId(activeIndex)
			: undefined
	);

	function clearTimers(): void {
		if (localTimer) {
			clearTimeout(localTimer);
			localTimer = null;
		}
		if (catalogTimer) {
			clearTimeout(catalogTimer);
			catalogTimer = null;
		}
	}

	function scheduleSearch(nextRaw: string): void {
		clearTimers();
		const next = nextRaw.trim();
		const cmdMode = next.startsWith('>');
		const link = cmdMode ? null : detectMusicLink(next);

		if (!open || cmdMode || link || next.length < 2) {
			localTerm = '';
			catalogTerm = '';
			return;
		}

		localTimer = setTimeout(() => {
			localTerm = next;
		}, LOCAL_DEBOUNCE_MS);

		if (next.length >= 3) {
			catalogTimer = setTimeout(() => {
				catalogTerm = next;
			}, CATALOG_DEBOUNCE_MS);
		} else {
			catalogTerm = '';
		}
	}

	function resetQuery(): void {
		clearTimers();
		query = '';
		localTerm = '';
		catalogTerm = '';
		activeIndex = -1;
	}

	function closeSlip(): void {
		clearTimers();
		open = false;
	}

	function handleInput(): void {
		scheduleSearch(query);
		const next = query.trim();
		if (next.startsWith('>') || detectMusicLink(next)) {
			activeIndex = 0;
		} else {
			activeIndex = -1;
		}
	}

	async function pasteFromClipboard(): Promise<void> {
		let text: string;
		try {
			text = (await navigator.clipboard.readText()).trim();
		} catch {
			return;
		}
		if (!text) return;
		query = text;
		handleInput();
		inputEl?.focus();
	}

	function playLocalTrack(track: TrackView): void {
		playerStore.playQueue(
			withPlayedFrom(buildDiscoveryQueueFromLocal([track]), { kind: 'search' }),
			0,
			false
		);
	}

	async function playLocalAlbum(album: AlbumView): Promise<void> {
		try {
			const match = await fetchLocalAlbumTracksV3(album.id);
			const tracks = [...match.items].sort(
				(a, b) => a.disc_number - b.disc_number || a.track_number - b.track_number
			);
			if (tracks.length === 0) return;
			const cover = albumCoverUrl(album);
			const items = tracks.map((track) => ({
				...matchTrackToQueueItem(track, cover),
				playedFrom: { kind: 'album' as const, id: album.id }
			}));
			playerStore.playQueue(items, 0, false);
		} catch (error) {
			toastStore.fromError(error, "Couldn't play that album.");
		}
	}

	function runAction(actionId: CommandActionId): void {
		switch (actionId) {
			case 'theme:dark':
				saveTheme('dark');
				break;
			case 'theme:light':
				saveTheme('light');
				break;
			case 'theme:midnight':
				saveTheme('midnight');
				break;
			case 'player:toggle-play':
				if (playerState.hasTrack) playerStore.togglePlay();
				break;
			case 'player:toggle-shuffle':
				if (playerState.hasTrack) playerStore.toggleShuffle();
				break;
			case 'player:drawer-queue':
				if (playerState.canOpenDrawer) {
					playerDrawer.tab = 'queue';
					playerDrawer.open = true;
				}
				break;
			case 'player:drawer-lyrics':
				if (playerState.canOpenDrawer) {
					playerDrawer.tab = 'lyrics';
					playerDrawer.open = true;
				}
				break;
			case 'player:drawer-eq':
				if (playerState.canOpenDrawer) {
					playerDrawer.tab = 'eq';
					playerDrawer.open = true;
				}
				break;
		}
	}

	function executeItem(item: SlipItem, shiftKey = false): void {
		switch (item.kind) {
			case 'link':
				closeSlip();
				void goto(item.link.href);
				break;
			case 'local-artist':
				closeSlip();
				void goto(artistHref(item.artist.artist_mbid ?? item.artist.id));
				break;
			case 'local-album':
				if (shiftKey) {
					closeSlip();
					void playLocalAlbum(item.album);
				} else {
					closeSlip();
					void goto(libraryAlbumHref(item.album));
				}
				break;
			case 'local-track':
				playLocalTrack(item.track);
				closeSlip();
				break;
			case 'catalog':
				closeSlip();
				void goto(
					item.result.type === 'artist'
						? artistHref(item.result.musicbrainz_id)
						: albumHref(item.result.musicbrainz_id)
				);
				break;
			case 'command':
				if (item.command.href) {
					closeSlip();
					void goto(item.command.href);
				} else if (item.command.actionId) {
					runAction(item.command.actionId);
					closeSlip();
				}
				break;
			case 'search-all':
				closeSlip();
				void goto(withBasePath(`/search?q=${encodeURIComponent(item.term)}`));
				break;
		}
	}

	function handleOptionPointerMove(index: number, e: PointerEvent): void {
		if (e.clientX === lastPointerX && e.clientY === lastPointerY) return;
		lastPointerX = e.clientX;
		lastPointerY = e.clientY;
		activeIndex = index;
	}

	function scrollActiveIntoView(index: number): void {
		if (index < 0 || !listboxEl) return;
		const el = document.getElementById(optionId(index));
		el?.scrollIntoView({ block: 'nearest' });
	}

	function handleKeydown(e: KeyboardEvent): void {
		if (e.isComposing) return;

		if (e.key === 'Escape') {
			e.preventDefault();
			e.stopPropagation();
			if (query.length > 0) {
				resetQuery();
				inputEl?.focus();
			} else {
				closeSlip();
			}
			return;
		}

		if (e.key === 'ArrowDown') {
			if (!listboxRendered) return;
			e.preventDefault();
			activeIndex = activeIndex < flatItems.length - 1 ? activeIndex + 1 : 0;
			scrollActiveIntoView(activeIndex);
			return;
		}

		if (e.key === 'ArrowUp') {
			if (!listboxRendered) return;
			e.preventDefault();
			activeIndex = activeIndex > 0 ? activeIndex - 1 : flatItems.length - 1;
			scrollActiveIntoView(activeIndex);
			return;
		}

		if (e.key === 'Home') {
			if (!listboxRendered) return;
			e.preventDefault();
			activeIndex = 0;
			scrollActiveIntoView(0);
			return;
		}

		if (e.key === 'End') {
			if (!listboxRendered) return;
			e.preventDefault();
			activeIndex = flatItems.length - 1;
			scrollActiveIntoView(activeIndex);
			return;
		}

		if (e.key === 'Enter') {
			e.preventDefault();
			if (listboxRendered && activeIndex >= 0 && activeIndex < flatItems.length) {
				executeItem(flatItems[activeIndex], e.shiftKey);
				return;
			}
			if (listboxRendered && e.shiftKey) {
				const playable = flatItems.find(
					(item) => item.kind === 'local-album' || item.kind === 'local-track'
				);
				if (playable) {
					executeItem(playable, true);
					return;
				}
			}
			if (detectedLink) {
				executeItem({ kind: 'link', id: 'detected-link', section: 'link', link: detectedLink });
				return;
			}
			if (isCommandMode) {
				if (flatItems.length > 0) executeItem(flatItems[0]);
				return;
			}
			if (trimmed) {
				closeSlip();
				void goto(withBasePath(`/search?q=${encodeURIComponent(trimmed)}`));
			}
		}
	}

	// Keep activeIndex valid when results update, and auto-select item 0 for
	// pasted links and `>` command mode so a single Enter executes immediately.
	$effect(() => {
		const count = flatItems.length;
		const autoSelect = Boolean(detectedLink || isCommandMode);
		untrack(() => {
			if (count === 0) {
				activeIndex = -1;
			} else if (autoSelect && (activeIndex < 0 || activeIndex >= count)) {
				activeIndex = 0;
			} else if (activeIndex >= count) {
				activeIndex = count - 1;
			}
		});
	});

	// Focus the combobox when the slip opens and clear state when it closes.
	$effect(() => {
		if (!open) {
			untrack(() => {
				resetQuery();
			});
			return;
		}
		const frame = requestAnimationFrame(() => {
			inputEl?.focus();
		});
		return () => cancelAnimationFrame(frame);
	});

	$effect(() => () => clearTimers());
</script>

{#snippet commandIcon(kind: CommandEntry['iconKind'])}
	{#if kind === 'settings'}
		<Settings class="size-4 shrink-0 text-muted" aria-hidden="true" />
	{:else if kind === 'profile'}
		<UserRound class="size-4 shrink-0 text-muted" aria-hidden="true" />
	{:else if kind === 'theme'}
		<Palette class="size-4 shrink-0 text-muted" aria-hidden="true" />
	{:else if kind === 'playback'}
		<Play class="size-4 shrink-0 text-muted" aria-hidden="true" />
	{:else if kind === 'drawer'}
		<ListMusic class="size-4 shrink-0 text-muted" aria-hidden="true" />
	{:else}
		<Compass class="size-4 shrink-0 text-muted" aria-hidden="true" />
	{/if}
{/snippet}

<Modal bind:open title="Quick jump" size="lg" closeButton bottomSheet>
	<!-- svelte-ignore a11y_no_static_element_interactions -->
	<div class="flex flex-col gap-3" onkeydown={handleKeydown}>
		<!-- Input well: flat inset stock with visible edge in Dark, Light, and Midnight -->
		<div
			class="flex items-center gap-2 rounded-field border border-edge bg-base-100 px-3 py-1.5 focus-within:border-focus"
		>
			{#if isCommandMode}
				<SlidersHorizontal class="size-4 shrink-0 text-primary" aria-hidden="true" />
			{:else if detectedLink}
				<Link2 class="size-4 shrink-0 text-primary" aria-hidden="true" />
			{:else}
				<Search class="size-4 shrink-0 text-muted" aria-hidden="true" />
			{/if}
			<Input
				bind:ref={inputEl}
				bind:value={query}
				type="search"
				label="Search library, catalog, or type > for actions"
				placeholder="Search library, catalog, paste a link, or type > for actions"
				borderless
				autocomplete="off"
				spellcheck="false"
				role="combobox"
				aria-expanded={listboxRendered}
				aria-haspopup="listbox"
				aria-autocomplete="list"
				aria-controls={listboxRendered ? listboxId : undefined}
				aria-activedescendant={activeDescendant}
				oninput={handleInput}
				class="min-h-9 w-full text-sm text-base-content"
			/>
			{#if isLoading}
				<span class="loading loading-spinner loading-xs shrink-0 text-muted" aria-hidden="true"
				></span>
			{:else if query}
				<IconButton
					label="Clear search"
					icon={X}
					size="sm"
					shape="square"
					class="max-sm:min-h-11 max-sm:min-w-11"
					onclick={() => {
						resetQuery();
						inputEl?.focus();
					}}
				/>
			{:else if canPaste}
				<IconButton
					label="Paste a music link"
					icon={ClipboardPaste}
					size="sm"
					shape="square"
					class="max-sm:min-h-11 max-sm:min-w-11"
					onclick={pasteFromClipboard}
				/>
			{/if}
		</div>

		<!-- Results slip surface: solid inset stock with 1px line border for Midnight contrast -->
		<div
			bind:this={listboxEl}
			class="max-h-[min(56vh,26rem)] overflow-y-auto rounded-box border border-line bg-base-100 p-2"
		>
			{#if showSkeleton}
				<div class="space-y-1.5 p-1" role="status" aria-busy="true">
					<span class="sr-only">Searching library and catalog</span>
					{#each Array(3) as _, i (i)}
						<div class="flex min-h-11 items-center gap-3 rounded-field px-2.5 py-2">
							<div class="skeleton size-9 shrink-0 rounded-sm"></div>
							<div class="flex-1 space-y-1.5">
								<div class="skeleton h-3 w-2/5 rounded"></div>
								<div class="skeleton h-2.5 w-1/4 rounded"></div>
							</div>
						</div>
					{/each}
				</div>
			{:else if hasOptions}
				<div role="listbox" id={listboxId} aria-label="Quick jump results" class="space-y-2">
					{#each sections as section (section.id)}
						<div role="group" aria-label={section.label} class="space-y-1">
							<div
								role="presentation"
								class="px-2.5 pt-1.5 pb-0.5 font-mono text-[11px] font-semibold tracking-widest text-muted uppercase"
							>
								{section.label}
							</div>

							{#each section.items as { item, index } (item.id)}
								{@const active = index === activeIndex}
								<div
									role="option"
									id={optionId(index)}
									aria-selected={active}
									tabindex="-1"
									class={[
										'flex min-h-11 cursor-pointer items-center gap-3 rounded-field border px-2.5 py-2 transition-colors',
										active
											? 'border-action-edge bg-selected ring-1 ring-action-edge'
											: 'border-transparent hover:bg-base-300'
									]}
									onpointermove={(e) => handleOptionPointerMove(index, e)}
									onclick={(e) => executeItem(item, e.shiftKey)}
									onkeydown={(e) => {
										if (e.key === 'Enter' || e.key === ' ') {
											e.preventDefault();
											executeItem(item, e.shiftKey);
										}
									}}
								>
									{#if item.kind === 'link'}
										<span
											class="grid size-9 shrink-0 place-items-center rounded-field border border-action-edge bg-action text-action-content"
											aria-hidden="true"
										>
											<Link2 class="size-4" />
										</span>
										<div class="min-w-0 flex-1">
											<div class="truncate text-sm font-semibold text-base-content">
												{item.link.label}
											</div>
											<div class="truncate font-mono text-xs text-muted">
												{item.link.subtitle}
											</div>
										</div>
										<span
											class="shrink-0 rounded border border-edge bg-base-200 px-2 py-0.5 font-mono text-xs text-base-content"
										>
											{item.link.actionLabel}
										</span>
									{:else if item.kind === 'local-artist'}
										<div class="size-9 shrink-0 overflow-hidden rounded-full">
											<ArtistImage
												mbid={item.artist.artist_mbid ?? ''}
												localId={item.artist.id}
												alt={item.artist.name}
												size="xs"
												rounded="full"
												className="h-full w-full object-cover"
											/>
										</div>
										<div class="min-w-0 flex-1">
											<div class="truncate text-sm font-semibold text-base-content">
												{item.artist.name}
											</div>
											<div class="truncate font-mono text-xs text-muted">
												Artist<span aria-hidden="true">&nbsp;·&nbsp;</span>{item.artist.album_count}
												{item.artist.album_count === 1 ? 'album' : 'albums'}
											</div>
										</div>
										<StatusChip tone="action" size="xs">In library</StatusChip>
									{:else if item.kind === 'local-album'}
										<div class="size-9 shrink-0 overflow-hidden rounded-sm">
											<AlbumImage
												albumId={item.album.id}
												mbid={item.album.release_group_mbid ?? ''}
												available={item.album.cover_available}
												artMissing={item.album.art_missing}
												alt={item.album.title}
												size="xs"
												requestSize={250}
												rounded="sm"
												className="h-full w-full object-cover"
											/>
										</div>
										<div class="min-w-0 flex-1">
											<div class="truncate text-sm font-semibold text-base-content">
												{item.album.title}
											</div>
											<div class="truncate font-mono text-xs text-muted">
												{item.album.artist_name || 'Album'}{#if item.album.year}<span
														aria-hidden="true"
													>
														&nbsp;·&nbsp;
													</span>{item.album.year}{/if}
											</div>
										</div>
										<div class="flex shrink-0 items-center gap-1.5">
											{#if active}
												<span
													class="hidden rounded border border-edge bg-base-200 px-1.5 py-0.5 font-mono text-[11px] text-muted sm:inline"
												>
													⇧↵ play
												</span>
											{/if}
											<StatusChip tone="action" size="xs">In library</StatusChip>
										</div>
									{:else if item.kind === 'local-track'}
										<div class="size-9 shrink-0 overflow-hidden rounded-sm">
											<AlbumImage
												albumId={item.track.album_id}
												mbid={item.track.release_group_mbid ?? ''}
												available={item.track.cover_available}
												artMissing={item.track.art_missing}
												alt={item.track.album_title}
												size="xs"
												requestSize={250}
												rounded="sm"
												className="h-full w-full object-cover"
											/>
										</div>
										<div class="min-w-0 flex-1">
											<div class="truncate text-sm font-semibold text-base-content">
												{item.track.title}
											</div>
											<div class="truncate font-mono text-xs text-muted">
												{item.track.artist_name}{#if item.track.album_title}<span
														aria-hidden="true"
													>
														&nbsp;·&nbsp;
													</span>{item.track.album_title}{/if}
											</div>
										</div>
										<span
											class="inline-flex shrink-0 items-center gap-1 font-mono text-xs text-muted"
										>
											<Play class="size-3.5" aria-hidden="true" />
											<span>Play</span>
										</span>
									{:else if item.kind === 'catalog'}
										{#if item.result.type === 'artist'}
											<ArtistImage
												mbid={imageMbid(item.result)}
												alt={item.result.title}
												size="full"
												requestSize={250}
												lazy={false}
												rounded="full"
												available={!isLocalOnlyRow(item.result)}
												className="size-9 shrink-0"
											/>
										{:else}
											<AlbumImage
												mbid={imageMbid(item.result)}
												alt={item.result.title}
												size="full"
												requestSize={250}
												lazy={false}
												rounded="sm"
												available={!isLocalOnlyRow(item.result)}
												retryOnError={false}
												className="size-9 shrink-0"
											/>
										{/if}
										<div class="min-w-0 flex-1">
											<div class="truncate text-sm font-semibold text-base-content">
												{item.result.title}
											</div>
											<div class="truncate font-mono text-xs text-muted">
												{#if item.result.type === 'album' && item.result.artist}
													{item.result.artist}
												{:else if item.result.type === 'artist'}
													Artist
												{/if}
												{#if item.result.year}<span aria-hidden="true">&nbsp;·&nbsp;</span>{item
														.result.year}{/if}
											</div>
										</div>
										<div class="flex shrink-0 items-center gap-1.5">
											{#if item.result.type === 'album' && item.result.place && item.result.place !== 'yours'}
												<PlaceMark place={item.result.place} />
											{:else if item.result.in_library}
												<StatusChip tone="action" size="xs">In library</StatusChip>
											{/if}
											{#if item.result.requested}
												<StatusChip tone="info" size="xs">Requested</StatusChip>
											{/if}
										</div>
									{:else if item.kind === 'command'}
										<span
											class="grid size-8 shrink-0 place-items-center rounded-field border border-line bg-base-200"
											aria-hidden="true"
										>
											{@render commandIcon(item.command.iconKind)}
										</span>
										<div class="min-w-0 flex-1">
											<div class="truncate text-sm font-semibold text-base-content">
												{item.command.label}
											</div>
											<div class="truncate font-mono text-xs text-muted">
												{item.command.where}
											</div>
										</div>
										<div class="flex shrink-0 items-center gap-1.5">
											{#if item.command.statusHint}
												<StatusChip tone="neutral" size="xs">{item.command.statusHint}</StatusChip>
											{/if}
											{#if item.command.href}
												<ArrowUpRight class="size-4 text-muted" aria-hidden="true" />
											{/if}
										</div>
									{:else if item.kind === 'search-all'}
										<span
											class="grid size-8 shrink-0 place-items-center rounded-field border border-line bg-base-200"
											aria-hidden="true"
										>
											<Search class="size-4 text-muted" />
										</span>
										<div class="min-w-0 flex-1">
											<div class="truncate text-sm font-semibold text-base-content">
												Search everything for "{item.term}"
											</div>
											<div class="truncate font-mono text-xs text-muted">
												Full library and catalog results
											</div>
										</div>
										<ArrowUpRight class="size-4 shrink-0 text-muted" aria-hidden="true" />
									{/if}
								</div>
							{/each}
						</div>
					{/each}
				</div>
			{:else}
				<div class="px-4 py-6 text-center text-sm text-muted">
					{#if isCommandMode}
						No matching actions or destinations for "{trimmed.replace(/^>\s*/, '')}".
					{:else}
						No matches for "{trimmed}".
					{/if}
				</div>
			{/if}

			{#if !trimmed}
				<div
					class="mt-2 flex items-center gap-2 rounded-field border border-line bg-base-200 px-3 py-2 font-mono text-xs text-muted"
				>
					<Link2 class="size-3.5 shrink-0" aria-hidden="true" />
					<span class="min-w-0 flex-1 break-words">
						Paste a Spotify, YouTube, ListenBrainz, or MusicBrainz link
					</span>
				</div>
			{/if}

			{#if isTextSearch && trimmed.length >= 3 && !waitingCatalog && catalogStatus !== 'ok'}
				<div
					class="mt-2 flex items-center justify-between gap-3 rounded-field border border-line bg-base-200 px-3 py-2 text-xs text-muted"
					role="status"
				>
					<span>
						{catalogStatus === 'timeout'
							? 'Catalog suggestions took too long.'
							: 'Catalog suggestions are temporarily unavailable.'}
					</span>
					<Button
						size="sm"
						variant="outline"
						class="max-sm:min-h-11"
						onclick={() => catalogQuery.refetch()}
					>
						Retry
					</Button>
				</div>
			{/if}
		</div>

		<!-- Footer mono keycap legend -->
		<div
			class="hidden flex-wrap items-center gap-y-1 border-t border-line pt-2 font-mono text-xs text-muted sm:flex"
		>
			<span class="inline-flex items-center gap-1">
				<kbd
					class="rounded border border-edge bg-base-100 px-1.5 py-0.5 text-[11px] text-base-content"
				>
					↑↓
				</kbd>
				<span>navigate</span>
			</span>
			<span aria-hidden="true">&nbsp;·&nbsp;</span>
			<span class="inline-flex items-center gap-1">
				<kbd
					class="rounded border border-edge bg-base-100 px-1.5 py-0.5 text-[11px] text-base-content"
				>
					↵
				</kbd>
				<span>open</span>
			</span>
			<span aria-hidden="true">&nbsp;·&nbsp;</span>
			<span class="inline-flex items-center gap-1">
				<kbd
					class="rounded border border-edge bg-base-100 px-1.5 py-0.5 text-[11px] text-base-content"
				>
					⇧↵
				</kbd>
				<span>play</span>
			</span>
			<span aria-hidden="true">&nbsp;·&nbsp;</span>
			<span class="inline-flex items-center gap-1">
				<kbd
					class="rounded border border-edge bg-base-100 px-1.5 py-0.5 text-[11px] text-base-content"
				>
					&gt;
				</kbd>
				<span>actions</span>
			</span>
			<span aria-hidden="true">&nbsp;·&nbsp;</span>
			<span class="inline-flex items-center gap-1">
				<kbd
					class="rounded border border-edge bg-base-100 px-1.5 py-0.5 text-[11px] text-base-content"
				>
					esc
				</kbd>
				<span>close</span>
			</span>
		</div>
	</div>
</Modal>
