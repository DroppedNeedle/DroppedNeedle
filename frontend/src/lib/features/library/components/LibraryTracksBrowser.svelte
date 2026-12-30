<script lang="ts">
	import { authStore } from '$lib/stores/authStore.svelte';
	import { MediaQuery } from 'svelte/reactivity';
	import { untrack, type Snippet } from 'svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { shouldFollowRowClick } from '$lib/utils/rowClick';
	import {
		getLibraryArtistDetailsQuery,
		getLibraryStatsQuery,
		getLibraryTrackBlocksQuery,
		getLibraryTrackLettersQuery
	} from '$lib/features/library/queries/LibraryQueries.svelte';
	import {
		libraryTrackParams,
		type LibraryTrackFilters,
		type LibraryTrackSort
	} from '$lib/features/library/queries/libraryTracks';
	import { createLibraryTrackQueue } from '$lib/features/library/queries/libraryTrackQueue.svelte';
	import {
		buildDiscoveryQueueFromLocal,
		withPlayedFrom
	} from '$lib/features/player/playback/queueHelpers';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { queueMenuItems, songNamed } from '$lib/features/player/state/queueMenu';
	import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
	import { soundTrackMenuItems } from '$lib/features/sound/state/soundMenu';
	import NowPlayingIndicator from '$lib/features/player/components/NowPlayingIndicator.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import ContextMenu from '$lib/ui/ContextMenu.svelte';
	import type { MenuItem } from '$lib/ui/ContextMenu.svelte';
	import { formatDurationSec } from '$lib/utils/formatting';
	import Button from '$lib/ui/Button.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import PlaceMark from '$lib/features/album/components/PlaceMark.svelte';
	import { mayPlay } from '$lib/features/library/state/place';
	import LibraryViewSwitch, { readView } from './LibraryViewSwitch.svelte';
	import NobodyEmpty from './NobodyEmpty.svelte';
	import SongPlaceActions from './SongPlaceActions.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';
	import LibraryFormatBadge from '$lib/features/library/components/LibraryFormatBadge.svelte';
	import FavoriteHeart from './FavoriteHeart.svelte';
	import LibraryColumns, { readColumns } from './LibraryColumns.svelte';
	import { formatDrBadge, trackHealthChip } from './audioHealthBadges';
	import ColumnHeading from '$lib/ui/ColumnHeading.svelte';
	import RatingStars from '$lib/ui/RatingStars.svelte';
	import { createSetFavoriteMutation } from '$lib/features/library/queries/FavoriteMutations.svelte';
	import {
		cachedTrackRatings,
		createSetRatingMutation,
		warmTrackRatings
	} from '$lib/features/library/queries/ratings.svelte';
	import Input from '$lib/ui/Input.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import ScrollRail from '$lib/ui/ScrollRail.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import VirtualRows, { type VirtualRange } from '$lib/ui/VirtualRows.svelte';
	import {
		Play,
		Shuffle,
		Radio,
		LoaderCircle,
		Music2,
		Search,
		SlidersHorizontal,
		X
	} from 'lucide-svelte';
	import ActiveRuleStrip from '$lib/features/library/components/rules/ActiveRuleStrip.svelte';
	import RuleFilterSheet from '$lib/features/library/components/rules/RuleFilterSheet.svelte';
	import type {
		AnyRuleGroup,
		ArtistOption,
		SmartPlaylistSeed,
		TrackRuleGroup
	} from '$lib/features/library/state/rules/types';
	import {
		encodeRuleGroupParam,
		parseTrackRuleGroupParam
	} from '$lib/features/library/state/rules/url';
	import { startRadio } from '$lib/features/player/playback/launchRadio';
	import type { PlayStatView, TrackView } from '$lib/features/library/queries/types';
	import LibraryFilterMenu, {
		type FormatMode,
		type RatingMode
	} from '$lib/features/library/components/LibraryFilterMenu.svelte';
	import {
		keepFilter,
		keptFilter,
		rememberFilters
	} from '$lib/features/library/state/rememberedFilters.svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';

	interface Props {
		mode: 'all' | 'favorites';
		tabs?: Snippet;
		restoreTop?: number | null;
		ontopchange?: (top: number) => void;
		onrestorehandled?: () => void;
		onSaveSmartPlaylist?: (seed: SmartPlaylistSeed) => void;
	}

	let {
		mode,
		tabs,
		restoreTop = null,
		ontopchange,
		onrestorehandled,
		onSaveSmartPlaylist
	}: Props = $props();

	// Rows are read in blocks by their position in the list.
	const BLOCK = 100;
	const ROW_PITCH = 65;
	const SEARCH_DEBOUNCE_MS = 300;

	const sortLabels = {
		recent: 'Recently added',
		oldest: 'Oldest added',
		title: 'Title A-Z',
		'title-desc': 'Title Z-A',
		artist: 'Artist A-Z',
		'artist-desc': 'Artist Z-A',
		album: 'Album A-Z',
		'album-desc': 'Album Z-A',
		'server-plays-desc': 'Most played on server',
		'server-plays': 'Least played on server'
	} satisfies Record<Exclude<LibraryTrackSort, 'hearted' | 'random'>, string>;
	const canSeeServerPlays = $derived(authStore.isAdmin);
	const validSorts = $derived(
		(Object.keys(sortLabels) as (keyof typeof sortLabels)[]).filter(
			(sort) => canSeeServerPlays || !sort.startsWith('server-plays')
		)
	);
	const columnLabels = {
		artist: 'Artist',
		album: 'Album',
		format: 'Format',
		dr: 'DR',
		health: 'Audio health',
		duration: 'Duration',
		position: 'Disc / track',
		rating: 'My rating',
		plays: 'My plays',
		serverPlays: 'Server plays',
		lastPlayed: 'Last played',
		added: 'Date added'
	};
	type Column = keyof typeof columnLabels;
	const labels = $derived.by((): Partial<Record<Column, string>> => {
		const out: Partial<Record<Column, string>> = { ...columnLabels };
		if (!canSeeServerPlays) delete out.serverPlays;
		return out;
	});
	const WIDE_COLUMNS = new Set<Column>(['artist', 'album']);
	const MONO_COLUMNS = new Set<Column>([
		'dr',
		'duration',
		'position',
		'plays',
		'serverPlays',
		'lastPlayed',
		'added'
	]);
	const columnSorts: Partial<Record<Column, readonly [LibraryTrackSort, LibraryTrackSort]>> = {
		artist: ['artist', 'artist-desc'],
		album: ['album', 'album-desc'],
		added: ['oldest', 'recent'],
		serverPlays: ['server-plays', 'server-plays-desc']
	};
	const columns = $derived(
		readColumns<Column>(page.url.searchParams.get('columns'), columnLabels, [
			'artist',
			'album',
			'format',
			'duration',
			'added'
		]).filter((column) => column !== 'serverPlays' || canSeeServerPlays)
	);
	const wide = new MediaQuery('min-width: 1024px');
	const compactColumns = $derived(
		columns.filter((column) => column !== 'artist' && column !== 'album' && column !== 'rating')
	);
	const hasCompactDetails = $derived(
		!wide.current && (compactColumns.length > 0 || columns.includes('rating'))
	);
	const tableColumns = $derived(
		[
			'minmax(12rem, 2fr)',
			...columns.map((column) =>
				column === 'rating'
					? '10.5rem'
					: WIDE_COLUMNS.has(column)
						? 'minmax(8rem, 1fr)'
						: 'minmax(5.5rem, 8rem)'
			),
			'2rem'
		].join(' ')
	);
	// Below this the table scrolls sideways in its box rather than crush a column.
	const tableMinimum = $derived(
		`${16 + columns.reduce((sum, column) => sum + (column === 'rating' ? 10.5 : WIDE_COLUMNS.has(column) ? 8.75 : 6.25), 0)}rem`
	);
	const date = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium' });

	const initialMode = untrack(() => mode);
	// Each list starts on the sort this browser last chose on it, read before the
	// first render so the first load uses it. All Tracks with Favourites only on keeps none.
	const sortList = initialMode === 'favorites' ? 'favorite-track-sort' : 'track-sort';
	let keptSort = $state(keptFilter(sortList, 'sort'));

	// Browse state lives in the url, as on the album and artist lists, so
	// it can be shared, survives back and forward, and is remembered.
	const browse = $derived.by(() => {
		const sp = page.url.searchParams;
		const favorites = mode === 'favorites' || sp.get('favorites') === '1';
		const valid = (sort: string | null): sort is LibraryTrackSort =>
			validSorts.some((each) => each === sort) || (favorites && sort === 'hearted');
		const rawSort = sp.get('sort');
		const kept = mode === 'favorites' || !favorites ? keptSort : null;
		return {
			q: sp.get('q') ?? '',
			sort: valid(rawSort) ? rawSort : valid(kept) ? kept : favorites ? 'hearted' : 'recent',
			favorites,
			formats: (sp.get('formats') ?? '')
				.split(',')
				.map((format) => format.trim().toLowerCase())
				.filter(Boolean),
			formatMode: (sp.get('format_mode') === 'without' ? 'without' : 'with') as FormatMode,
			rating: Math.min(5, Math.max(0, Number(sp.get('rating')) || 0)),
			ratingMode: (sp.get('rating_mode') === 'at_most' ? 'atMost' : 'atLeast') as RatingMode
		};
	});
	const ruleGroup = $derived(parseTrackRuleGroupParam(page.url.searchParams.get('rules')));
	const encodedRuleGroup = $derived(encodeRuleGroupParam(ruleGroup));
	let rulesOpen = $state(false);
	let pickedArtists = $state<Record<string, ArtistOption>>({});
	const missingRuleArtistIds = $derived.by(() => {
		if (!ruleGroup) return [];
		const ids: string[] = [];
		for (const rule of ruleGroup.rules) {
			if (
				rule.field === 'artist' &&
				!pickedArtists[rule.artist_id] &&
				!ids.includes(rule.artist_id)
			) {
				ids.push(rule.artist_id);
			}
		}
		return ids;
	});
	const ruleArtistDetails = getLibraryArtistDetailsQuery(() => missingRuleArtistIds);
	const artistCache = $derived.by(() => {
		const merged: Record<string, ArtistOption> = { ...pickedArtists };
		for (let i = 0; i < ruleArtistDetails.length; i += 1) {
			const artist = ruleArtistDetails[i]?.data;
			const requestedId = missingRuleArtistIds[i];
			if (artist) {
				const option: ArtistOption = {
					id: artist.id,
					name: artist.name,
					artist_mbid: artist.artist_mbid,
					art_missing: artist.art_missing,
					track_count: artist.track_count,
					album_count: artist.album_count
				};
				merged[artist.id] = option;
				if (requestedId) {
					merged[requestedId] = option;
				}
			}
		}
		return merged;
	});

	// Favourites are always the caller's own.
	const view = $derived(mode === 'all' ? readView(page.url.searchParams) : undefined);
	const filters = $derived<LibraryTrackFilters>({
		view,
		...(browse.formats.length ? { formats: browse.formats, formatMode: browse.formatMode } : {}),
		...(browse.rating > 0
			? {
					rating: browse.rating,
					ratingMode: browse.ratingMode === 'atMost' ? ('at_most' as const) : ('at_least' as const)
				}
			: {}),
		...(encodedRuleGroup ? { ruleGroup: encodedRuleGroup } : {})
	});
	const filtered = $derived(browse.formats.length > 0 || browse.rating > 0 || ruleGroup !== null);

	// Local edits win over the url term until back or forward re-syncs it.
	let searchQuery = $derived(browse.q);
	const statsQuery = getLibraryStatsQuery();
	// The tracks of each format, lowercased like the filter.
	const formatCounts = $derived.by(() => {
		const counts: Record<string, number> = {};
		for (const [format, count] of Object.entries(statsQuery.data?.format_breakdown ?? {})) {
			const key = format.toLowerCase();
			counts[key] = (counts[key] ?? 0) + count;
		}
		return Object.entries(counts)
			.sort(([a, countA], [b, countB]) => countB - countA || a.localeCompare(b))
			.map(([format, count]) => ({ format, album_count: count }));
	});
	rememberFilters(
		initialMode === 'favorites' ? 'favorite-tracks' : 'tracks',
		['formats', 'format_mode', 'rating', 'rating_mode', 'columns'],
		{ skipRestoreWhen: ['rules'] }
	);
	let searchTimeout: ReturnType<typeof setTimeout> | undefined;
	$effect(() => () => clearTimeout(searchTimeout));

	function setParams(updates: Record<string, string | null>): void {
		const url = new URL(page.url);
		for (const [key, value] of Object.entries(updates)) {
			if (!value) url.searchParams.delete(key);
			else url.searchParams.set(key, value);
		}
		void goto(url, { replaceState: true, keepFocus: true, noScroll: true });
	}

	const params = $derived(
		libraryTrackParams(BLOCK, browse.sort, browse.q, browse.favorites, filters)
	);
	// The orders by a name have a letter index.
	const named = $derived(params.sort != null && ['title', 'artist', 'album'].includes(params.sort));

	let range = $state<VirtualRange>({ start: 0, end: 0, top: 0 });
	// The blocks the mounted rows fall in, and always the first, which
	// carries the total.
	const offsets = $derived.by(() => {
		const out = [0];
		const last = Math.max(0, range.end - 1);
		for (let at = Math.floor(range.start / BLOCK) * BLOCK; at <= last; at += BLOCK) {
			if (at > 0) out.push(at);
		}
		return out;
	});
	const wantsPlayStats = $derived(columns.includes('plays') || columns.includes('lastPlayed'));
	const blockParams = $derived({
		...params,
		...(wantsPlayStats ? { includePlayStats: true } : {}),
		...(canSeeServerPlays ? { includeServerPlays: true } : {})
	});
	const blocks = getLibraryTrackBlocksQuery(
		() => blockParams,
		() => offsets
	);
	const ratingTrackIds = $derived(
		columns.includes('rating')
			? blocks.flatMap((block, i) =>
					offsets[i] + BLOCK > range.start ? (block.data?.items.map((track) => track.id) ?? []) : []
				)
			: []
	);
	const ratings = $derived(cachedTrackRatings(ratingTrackIds));
	$effect(() => {
		if (ratingTrackIds.length > 0) warmTrackRatings(ratingTrackIds);
	});
	const rate = createSetRatingMutation();
	const heart = createSetFavoriteMutation();
	const firstBlock = $derived(blocks[0]);
	const lettersQuery = getLibraryTrackLettersQuery(
		() => blockParams,
		() => named
	);
	const total = $derived(firstBlock?.data?.total ?? 0);

	function blockAt(index: number) {
		const at = Math.floor(index / BLOCK) * BLOCK;
		return blocks[offsets.indexOf(at)]?.data;
	}

	function trackAt(index: number): TrackView | undefined {
		return blockAt(index)?.items[index % BLOCK];
	}

	function playsAt(index: number, track: TrackView): PlayStatView | undefined {
		return blockAt(index)?.play_stats?.[track.id];
	}

	function serverPlaysAt(index: number, track: TrackView): number | undefined {
		const totals = blockAt(index)?.server_plays;
		return totals ? (totals[track.id] ?? 0) : undefined;
	}

	function counted(count: number, one: string, many: string): string {
		return `${count.toLocaleString()} ${count === 1 ? one : many}`;
	}

	// A column's text in the table, or with its own words on a narrow row,
	// where an unknown or empty value is left out.
	function cellText(
		column: Exclude<Column, 'format' | 'rating'>,
		track: TrackView,
		plays: PlayStatView | undefined,
		serverPlays: number | undefined
	): string {
		const table = wide.current;
		switch (column) {
			case 'artist':
				return track.artist_name;
			case 'album':
				return track.album_title;
			case 'duration':
				if (track.duration_seconds == null) return table ? 'Unknown' : '';
				return formatDurationSec(track.duration_seconds);
			case 'position':
				if (track.track_number == null) return '';
				if (table) return `${track.disc_number ?? 1} / ${track.track_number}`;
				return track.disc_number != null && track.disc_number > 1
					? `Disc ${track.disc_number}, track ${track.track_number}`
					: `Track ${track.track_number}`;
			case 'plays':
				if (!plays) return '';
				return table
					? plays.play_count.toLocaleString()
					: counted(plays.play_count, 'play', 'plays');
			case 'serverPlays':
				if (serverPlays === undefined) return '';
				return table
					? serverPlays.toLocaleString()
					: `Server plays ${serverPlays.toLocaleString()}`;
			case 'lastPlayed': {
				if (!plays) return '';
				if (plays.last_played == null) return table ? 'Never' : 'Never played';
				const played = date.format(plays.last_played * 1000);
				return table ? played : `Played ${played}`;
			}
			case 'added': {
				if (track.date_added == null) return table ? 'Unknown' : '';
				const added = date.format(track.date_added * 1000);
				return table ? added : `Added ${added}`;
			}
			case 'dr':
				return formatDrBadge(track.dr_score) ?? (table ? '-' : '');
			case 'health':
				return trackHealthChip(track)?.label ?? (table ? '-' : '');
		}
	}

	function compactEntries(
		track: TrackView,
		plays: PlayStatView | undefined,
		serverPlays: number | undefined
	): { column: Column; text: string }[] {
		const out: { column: Column; text: string }[] = [];
		for (const column of compactColumns) {
			if (column === 'format') {
				if (track.format?.trim()) out.push({ column, text: '' });
			} else {
				const text = cellText(column, track, plays, serverPlays);
				if (text) out.push({ column, text });
			}
		}
		return out;
	}

	let list = $state<VirtualRows>();

	// A new search, order or filter starts the list at the top.
	let shownList = '';
	$effect(() => {
		const key = JSON.stringify(params);
		if (shownList && key !== shownList) {
			untrack(() => {
				if (range.top > 0) list?.scrollToIndex(0);
			});
		}
		shownList = key;
	});

	// Back to the list lands on the row that was at the top.
	$effect(() => {
		if (restoreTop === null || total === 0 || !list) return;
		if (Math.abs(range.top - restoreTop) > 1) list.scrollToIndex(restoreTop);
		onrestorehandled?.();
	});

	const fromLibrary = (items: TrackView[]) =>
		withPlayedFrom(buildDiscoveryQueueFromLocal(items), { kind: 'library' });

	const queue = createLibraryTrackQueue({
		buildQueue: fromLibrary,
		playQueue: playerStore.playQueue,
		appendQueue: playerStore.appendQueueSilent,
		reshuffle: playerStore.regenerateShuffleOrder
	});
	$effect(() => () => queue.abort());

	function handleSearchInput() {
		clearTimeout(searchTimeout);
		searchTimeout = setTimeout(
			() => setParams({ q: searchQuery.trim() || null }),
			SEARCH_DEBOUNCE_MS
		);
	}

	function clearSearch() {
		searchQuery = '';
		clearTimeout(searchTimeout);
		setParams({ q: null });
	}

	function setSort(sort: LibraryTrackSort) {
		setParams({ sort });
		if (mode === 'favorites' || !browse.favorites) {
			keptSort = sort;
			keepFilter(sortList, { sort });
		}
	}

	function sortColumn(
		[ascending, descending]: readonly [LibraryTrackSort, LibraryTrackSort],
		newestFirst = false
	) {
		setSort(
			browse.sort === ascending
				? descending
				: browse.sort === descending || !newestFirst
					? ascending
					: descending
		);
	}

	function columnOrder([ascending, descending]: readonly [LibraryTrackSort, LibraryTrackSort]) {
		return browse.sort === ascending ? 'asc' : browse.sort === descending ? 'desc' : undefined;
	}

	function resetFilters() {
		setParams({
			formats: null,
			format_mode: null,
			rating: null,
			rating_mode: null,
			...(mode === 'all' ? { favorites: null } : {}),
			...(mode === 'all' && browse.favorites ? { sort: null } : {})
		});
	}

	function applyRules(next: AnyRuleGroup | null, artists: Record<string, ArtistOption>) {
		if (Object.keys(artists).length > 0) {
			pickedArtists = { ...pickedArtists, ...artists };
		}
		setParams({ rules: encodeRuleGroupParam(next) });
	}

	function removeRuleAt(index: number) {
		if (!ruleGroup) return;
		const remaining = ruleGroup.rules.filter((_, i) => i !== index);
		setParams({
			rules:
				remaining.length > 0
					? encodeRuleGroupParam({ match: ruleGroup.match, rules: remaining })
					: null
		});
	}

	function clearRules() {
		setParams({ rules: null });
	}

	function clearAllFilters() {
		searchQuery = '';
		clearTimeout(searchTimeout);
		setParams({
			q: null,
			rules: null,
			formats: null,
			format_mode: null,
			rating: null,
			rating_mode: null,
			...(mode === 'all' ? { favorites: null } : {}),
			...(mode === 'all' && browse.favorites ? { sort: null } : {})
		});
	}

	function handleTrackRowClick(event: MouseEvent, index: number, playable: boolean) {
		if (playable && shouldFollowRowClick(event)) playTrack(index);
	}

	const hasUnsavedToolbarFilters = $derived(
		Boolean(browse.q.trim()) || browse.formats.length > 0 || browse.rating > 0
	);

	function handleSaveSmartPlaylist(group: TrackRuleGroup, artists: Record<string, ArtistOption>) {
		if (!onSaveSmartPlaylist) return;
		onSaveSmartPlaylist({
			ruleGroup: group,
			artists,
			favoritesActive: browse.favorites,
			hasUnsavedToolbarFilters
		});
	}

	// Plays from the row's position in the list to the end.
	function playTrack(index: number) {
		void queue.playFrom(index, browse.sort, browse.q, browse.favorites, filters);
	}

	function playAll() {
		const first = firstBlock && !firstBlock.isPlaceholderData ? firstBlock.data : null;
		void queue.playAll(browse.sort, browse.q, first ?? null, browse.favorites, filters);
	}

	function shuffleAll() {
		void queue.shuffleAll(browse.q, browse.favorites, filters);
	}

	const integrations = useIntegrationStatus();
	let songPlace = $state<SongPlaceActions>();

	function getTrackMenuItems(track: TrackView): MenuItem[] {
		const place = songPlace?.items(track) ?? [];
		if (!mayPlay(track.place)) return place;
		return [
			...queueMenuItems(() => fromLibrary([track]), {
				library: true,
				say: songNamed(track.title)
			}),
			{
				label: 'Start radio',
				icon: Radio,
				onclick: () => void startRadio({ seed_type: 'track', seed_id: track.id })
			},
			...soundTrackMenuItems(track.id, integrations.current.sound_analysis, {
				title: track.title,
				artist_name: track.artist_name,
				album_id: track.album_id,
				album_title: track.album_title,
				art_missing: track.art_missing,
				duration_seconds: track.duration_seconds ?? null
			}),
			...place
		];
	}

	function isTrackPlaying(track: TrackView): boolean {
		return (
			playerStore.isPlaying &&
			playerStore.currentQueueItem?.trackSourceId === track.id &&
			playerStore.currentQueueItem?.sourceType === 'local'
		);
	}
</script>

{#snippet playButtons()}
	{#if queue.loading}
		<Button
			variant="primary"
			size="display"
			onclick={() => queue.abort()}
			aria-label="Stop loading tracks"
		>
			<LoaderCircle class="size-5 animate-spin motion-keep" aria-hidden="true" />
			{queue.progressText ?? 'Loading tracks'}
		</Button>
	{:else}
		<Button
			variant="primary"
			size="display"
			icon={Play}
			onclick={playAll}
			aria-label="Play all tracks"
		>
			Play All
		</Button>
		<Button
			variant="outline"
			size="display"
			icon={Shuffle}
			onclick={shuffleAll}
			aria-label="Shuffle all tracks"
		>
			Shuffle
		</Button>
	{/if}
{/snippet}

{#snippet trackCell(
	column: Column,
	track: TrackView,
	plays: PlayStatView | undefined,
	serverPlays: number | undefined
)}
	{#if column === 'format'}<LibraryFormatBadge
			format={track.format}
			bitrate={track.bit_rate}
			size="badge-xs"
		/>{:else if column === 'health'}{@const chip = trackHealthChip(track)}{#if chip}<StatusChip
				size="xs"
				tone={chip.tone}
			>
				{chip.label}
			</StatusChip>{:else}-{/if}{:else if column === 'rating'}<span
			class="inline-flex items-center"
		>
			<RatingStars
				quiet
				value={ratings.get(track.id) ?? 0}
				label={track.title}
				onchange={(rating) => rate.mutate({ kind: 'track', itemId: track.id, rating })}
			/>
			<FavoriteHeart
				quiet
				favorite={track.favorite ?? false}
				onchange={(favorited) => heart.mutate({ kind: 'track', itemId: track.id, favorited })}
			/>
		</span>{:else}{cellText(column, track, plays, serverPlays)}{/if}
{/snippet}

{#snippet row(track: TrackView, index: number)}
	{@const playing = isTrackPlaying(track)}
	{@const plays = playsAt(index, track)}
	{@const serverPlays = serverPlaysAt(index, track)}
	{@const compactItems = hasCompactDetails ? compactEntries(track, plays, serverPlays) : []}
	{@const playable = mayPlay(track.place)}
	{@const menuItems = getTrackMenuItems(track)}
	<div
		role="presentation"
		class="group grid items-center gap-3 px-3 transition-colors hover:[--dn-quiet-ink:currentColor] focus-within:[--dn-quiet-ink:currentColor] {hasCompactDetails
			? 'lt-row--compact'
			: 'h-16'} {playable ? 'cursor-pointer' : ''} {playing ? 'bg-selected' : 'hover:bg-neutral'}"
		style:grid-template-columns={wide.current ? tableColumns : 'minmax(0, 1fr) auto'}
		onclick={(event) => handleTrackRowClick(event, index, playable)}
	>
		<div role="cell" class="min-w-0">
			<button
				type="button"
				class="flex w-full min-w-0 cursor-pointer items-center gap-3 py-2 text-left disabled:cursor-default focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-focus"
				onclick={() => playTrack(index)}
				aria-label="Play {track.title}"
				disabled={!playable}
			>
				<span class="relative h-12 w-12 shrink-0">
					<AlbumImage
						albumId={track.album_id}
						mbid={track.release_group_mbid ?? ''}
						available={track.cover_available}
						artMissing={track.art_missing}
						alt={track.album_title}
						size="full"
						requestSize={250}
						rounded="md"
						className="h-12 w-12 ring-1 ring-base-content/10"
					/>
					<span
						class="absolute inset-0 flex items-center justify-center rounded-md bg-black/45 opacity-0 transition-opacity {playing
							? 'opacity-100'
							: playable
								? 'group-hover:opacity-100'
								: ''}"
					>
						{#if playing}
							<NowPlayingIndicator />
						{:else}
							<Play
								class="h-5 w-5 fill-current text-[var(--dn-paper-tile-content)]"
								aria-hidden="true"
							/>
						{/if}
					</span>
				</span>

				<span class="min-w-0 flex-1">
					<span class="flex min-w-0 items-center gap-2">
						<span
							class="truncate text-sm font-semibold {playing
								? 'text-title'
								: playable
									? ''
									: 'text-muted'}"
						>
							{track.title}
						</span>
					</span>
					{#if !wide.current || !columns.includes('artist') || !columns.includes('album')}
						<span class="block truncate font-mono text-xs text-muted">
							{[
								(!wide.current || !columns.includes('artist')) && track.artist_name,
								(!wide.current || !columns.includes('album')) && track.album_title
							]
								.filter(Boolean)
								.join(' · ')}
						</span>
					{/if}
					{#if view === 'server'}
						<PlaceMark place={track.place} quiet class="block" />
					{/if}
					{#if compactItems.length > 0}
						<span class="block truncate font-mono text-xs tabular-nums text-muted">
							{#each compactItems as entry, at (entry.column)}
								{#if at > 0}<span aria-hidden="true">
										&nbsp;·&nbsp;
									</span>{/if}{#if entry.column === 'format'}<span class="inline-flex align-middle">
										<LibraryFormatBadge
											format={track.format}
											bitrate={track.bit_rate}
											size="badge-xs"
										/>
									</span>{:else}{entry.text}{/if}
							{/each}
						</span>
					{/if}
				</span>
			</button>
			{#if !wide.current && columns.includes('rating')}
				<div class="pb-1 pl-14">
					<RatingStars
						quiet
						value={ratings.get(track.id) ?? 0}
						label={track.title}
						onchange={(rating) => rate.mutate({ kind: 'track', itemId: track.id, rating })}
					/>
				</div>
			{/if}
		</div>
		{#if wide.current}
			{#each columns as column (column)}
				<div
					role="cell"
					class={column === 'rating'
						? 'flex items-center'
						: `truncate text-xs text-muted ${MONO_COLUMNS.has(column) ? 'font-mono tabular-nums' : ''}`}
				>
					{@render trackCell(column, track, plays, serverPlays)}
				</div>
			{/each}
		{/if}
		<div
			role="cell"
			class="lt-row__actions flex shrink-0 items-center justify-end gap-1 transition-opacity {wide.current
				? '[@media(hover:hover)]:lg:opacity-0 group-focus-within:opacity-100 group-hover:opacity-100'
				: ''}"
		>
			{#if !wide.current && playable}
				<FavoriteHeart
					quiet
					favorite={track.favorite ?? false}
					class="lt-coarse-btn"
					onchange={(favorited) => heart.mutate({ kind: 'track', itemId: track.id, favorited })}
				/>
			{/if}
			{#if menuItems.length > 0}
				<div class="lt-coarse-menu">
					<ContextMenu
						items={menuItems}
						position="end"
						size="xs"
						label="More actions for {track.title}"
					/>
				</div>
			{/if}
		</div>
	</div>
{/snippet}

<ListPageHeader
	title={mode === 'favorites' ? 'Favourites' : 'All Tracks'}
	count={firstBlock?.data ? `${total.toLocaleString()} ${total === 1 ? 'track' : 'tracks'}` : null}
	ticket={mode === 'favorites' ? 'DN / CC 3.2 - FAV' : 'DN / CC 3.2 - TRK'}
	backHref={withBasePath('/library')}
	backLabel="Back to library"
	actions={total > 0 && !(view === 'server' && authStore.restricted) ? playButtons : undefined}
	below={mode === 'all' ? viewSwitch : undefined}
/>

{#snippet viewSwitch()}
	<LibraryViewSwitch value={view} onchange={(show) => setParams({ show })} />
{/snippet}

<div class="px-4 pb-10 sm:px-6 lg:px-8">
	{@render tabs?.()}

	<div class="dn-toolbar">
		<div class="dn-toolbar__grow">
			<Input
				icon={Search}
				label="Search tracks"
				placeholder="Search tracks..."
				class="w-full pr-12"
				bind:value={searchQuery}
				oninput={handleSearchInput}
			/>
			{#if searchQuery}
				<IconButton
					size="sm"
					icon={X}
					label="Clear search"
					class="absolute right-2 top-1/2 -translate-y-1/2"
					onclick={clearSearch}
				/>
			{/if}
		</div>
		<div class="ml-auto flex min-w-0 items-center gap-2 max-sm:gap-1.5">
			<SelectField
				bare
				label="Sort tracks"
				class="dn-toolbar__select min-w-0 max-sm:flex-1 max-sm:pe-7 max-sm:text-sm"
				options={[
					...(browse.favorites ? [{ value: 'hearted', label: 'Recently favourited' }] : []),
					...validSorts.map((sort) => ({ value: sort, label: sortLabels[sort] }))
				]}
				bind:value={() => browse.sort, (next) => setSort(next as LibraryTrackSort)}
			/>
			<LibraryColumns
				title="Track columns"
				{labels}
				selected={columns}
				onchange={(next) => setParams({ columns: next.join(',') || 'none' })}
			/>
			<LibraryFilterMenu
				{formatCounts}
				countLabel="tracks"
				formats={browse.formats}
				formatMode={browse.formatMode}
				onFormats={(next, formatMode) =>
					setParams({
						formats: next.length ? next.join(',') : null,
						format_mode: formatMode === 'without' && next.length ? 'without' : null
					})}
				rating={browse.rating}
				ratingMode={browse.ratingMode}
				onRating={(stars, ratingMode) =>
					setParams({
						rating: stars > 0 ? String(stars) : null,
						rating_mode: ratingMode === 'atMost' && stars > 0 ? 'at_most' : null
					})}
				favoritesOnly={mode === 'all' ? browse.favorites : undefined}
				onFavoritesOnly={mode === 'all'
					? (value) => setParams({ favorites: value ? '1' : null, sort: null })
					: undefined}
				onReset={resetFilters}
			/>
			<Button
				variant="outline"
				size="md"
				icon={SlidersHorizontal}
				class="relative overflow-visible"
				aria-label={ruleGroup ? `Smart filters, ${ruleGroup.rules.length} active` : 'Smart filters'}
				onclick={() => (rulesOpen = true)}
			>
				<span class="max-sm:sr-only">Rules</span>
				{#if ruleGroup}
					<StatusChip
						tone="action"
						size="xs"
						class="tabular-nums max-sm:absolute max-sm:-top-1.5 max-sm:-right-1.5"
					>
						{ruleGroup.rules.length}
					</StatusChip>
				{/if}
			</Button>
		</div>
	</div>

	{#if ruleGroup}
		<ActiveRuleStrip
			group={ruleGroup}
			{artistCache}
			onedit={() => (rulesOpen = true)}
			onremove={removeRuleAt}
			onclear={clearRules}
			onSaveSmartPlaylist={onSaveSmartPlaylist
				? () => handleSaveSmartPlaylist(ruleGroup, artistCache)
				: undefined}
		/>
	{/if}

	<QueryBoundary query={firstBlock} what="your tracks" isEmpty={(data) => data.items.length === 0}>
		{#snippet loading()}
			<div
				class="divide-y divide-line/60 overflow-hidden rounded-xl border border-line bg-base-200"
			>
				{#each Array(12) as _, i (i)}
					<div class="flex items-center gap-3 px-3 {hasCompactDetails ? 'h-20' : 'h-16'}">
						<div class="skeleton h-12 w-12 shrink-0 rounded-md"></div>
						<div class="flex-1 space-y-2">
							<div class="skeleton h-3.5 w-48"></div>
							<div class="skeleton h-3 w-32"></div>
						</div>
						<div class="skeleton h-3 w-10 shrink-0"></div>
					</div>
				{/each}
			</div>
		{/snippet}
		{#snippet empty()}
			{#if view === 'nobody' && !browse.q && !filtered}
				<NobodyEmpty />
			{:else}
				<EmptyState
					icon={Music2}
					title={browse.q || filtered
						? 'No matches'
						: browse.favorites
							? 'No favourite tracks yet'
							: 'No tracks yet'}
					description={browse.q || filtered
						? 'Try another search term or filter.'
						: browse.favorites
							? 'Tap the heart on a track to add it here.'
							: authStore.isAdmin
								? 'Scan your library to see tracks here.'
								: 'Tracks from albums you add show up here.'}
				>
					{#snippet actions()}
						{#if browse.q || filtered}
							<Button variant="outline" size="sm" onclick={clearAllFilters}>Clear filters</Button>
						{/if}
					{/snippet}
				</EmptyState>
			{/if}
		{/snippet}
		<div class="flex items-start gap-2">
			<div
				class="min-w-0 flex-1"
				class:overflow-x-auto={wide.current}
				role={wide.current ? 'region' : undefined}
				aria-label={wide.current ? 'Track columns' : undefined}
			>
				{#snippet tableHeader()}
					<div
						role="row"
						aria-rowindex={1}
						class="grid gap-3 rounded-t-xl border border-b-0 border-line bg-base-300 px-3 text-xs"
						style:grid-template-columns={tableColumns}
					>
						<ColumnHeading
							label="Track"
							order={columnOrder(['title', 'title-desc'])}
							onsort={() => sortColumn(['title', 'title-desc'])}
						/>
						{#each columns as column (column)}
							{@const sorts = columnSorts[column]}
							<ColumnHeading
								label={labels[column] ?? columnLabels[column]}
								order={sorts && columnOrder(sorts)}
								onsort={sorts
									? () => sortColumn(sorts, column === 'added' || column === 'serverPlays')
									: undefined}
							/>
						{/each}
						<div role="columnheader" aria-label="Actions"></div>
					</div>
				{/snippet}
				<VirtualRows
					bind:this={list}
					count={total}
					pitch={hasCompactDetails ? ROW_PITCH + 16 : ROW_PITCH}
					label={browse.favorites ? 'Favourite tracks' : 'All tracks'}
					header={wide.current ? tableHeader : undefined}
					minWidth={wide.current ? tableMinimum : undefined}
					class="divide-y divide-line/60 overflow-hidden border border-line bg-base-200 {wide.current
						? 'rounded-b-xl'
						: 'rounded-xl'}"
					onrange={(next) => {
						range = next;
						ontopchange?.(next.top);
					}}
				>
					{#snippet item(index)}
						{@const track = trackAt(index)}
						{#if track}
							{@render row(track, index)}
						{:else}
							<div
								role="cell"
								class="flex items-center gap-3 px-3 {hasCompactDetails ? 'h-20' : 'h-16'}"
								data-placeholder
								tabindex="-1"
								aria-busy="true"
								aria-label="Loading"
							>
								<div class="skeleton h-12 w-12 shrink-0 rounded-md"></div>
								<div class="flex-1 space-y-2">
									<div class="skeleton h-3.5 w-48 max-w-full"></div>
									<div class="skeleton h-3 w-32 max-w-full"></div>
								</div>
							</div>
						{/if}
					{/snippet}
				</VirtualRows>
			</div>
			<ScrollRail
				letters={named ? lettersQuery.data?.letters : null}
				{total}
				top={range.top}
				onjump={(position) => list?.scrollToIndex(position)}
			/>
		</div>
	</QueryBoundary>
</div>

<SongPlaceActions bind:this={songPlace} />

<RuleFilterSheet
	bind:open={rulesOpen}
	entity="tracks"
	activeGroup={ruleGroup}
	{artistCache}
	baseTrackParams={params}
	onapply={applyRules}
	onSaveSmartPlaylist={onSaveSmartPlaylist ? handleSaveSmartPlaylist : undefined}
/>

<style>
	.lt-row--compact {
		min-height: 5rem;
		padding-block: 0.25rem;
	}
	@media (pointer: coarse) {
		.lt-coarse-menu :global(summary),
		.lt-row__actions :global(.lt-coarse-btn) {
			width: 2.75rem;
			height: 2.75rem;
		}
	}
</style>
