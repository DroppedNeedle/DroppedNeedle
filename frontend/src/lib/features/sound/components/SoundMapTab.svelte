<!--
	Tab 1 of /sound: Interactive 2D Sound Map.
	Lazy-loads SoundMapCanvas.svelte on mount so <canvas> stays off Home's static bundle.
	Coordinates Pan / Lasso / Pin A-B modes, Tag Spotlight, Artist Footprint Spotlight,
	quick-jump album search, Print Inspection Slip, Lasso SelectionBar, and plotted journeys.
-->
<script lang="ts">
	import { Compass, Headphones, Play, Route, Search, Square, X } from 'lucide-svelte';
	import { untrack, type Component } from 'svelte';
	import { SvelteMap } from 'svelte/reactivity';
	import { readonlyMap, readonlySet } from '$lib/utils/collections';
	import { goto } from '$app/navigation';
	import {
		CURATED_SOUND_TAGS,
		curatedSoundTagLabel,
		isCuratedSoundTag
	} from '$lib/features/library/state/rules/types';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { withBasePath } from '$lib/utils/basePath';
	import {
		createBuildSoundJourneyMutation,
		createFetchSoundMapTracksMutation,
		createInspectSoundMapMutation,
		createSaveSoundPlaylistMutation,
		getSoundAlbumSearchQuery,
		getSoundMapAlbumTracksQuery,
		getSoundMapQuery,
		getSoundTasteDriftQuery,
		soundTrackToQueueItem,
		type CuratedSoundTag,
		type JourneyResponse,
		type SoundMapAlbumDetail,
		type SoundMapAlbumTrackPoint,
		type SoundViewScope,
		type TasteDriftEra
	} from '../queries/soundQueries.svelte';
	import { soundNeedleDrop } from '../state/needleDrop.svelte';
	import type { MapInteractionMode } from './SoundMapCanvas.svelte';
	import { surveyorCoord, type MapLens } from './soundMapAtlas';
	import SoundMapInspector from './SoundMapInspector.svelte';
	import SoundMapLassoBar from './SoundMapLassoBar.svelte';

	type MapCanvasComponent = Component<{
		map: import('../queries/soundQueries.svelte').SoundMapResponse;
		albumIndexById?: ReadonlyMap<string, number>;
		mode: MapInteractionMode;
		lens?: MapLens;
		selectedAlbumId: string | null;
		spotlightTags: readonly CuratedSoundTag[];
		spotlightArtistGroup: number | null;
		lassoAlbumIds: ReadonlySet<string>;
		pinAAlbumId: string | null;
		pinBAlbumId: string | null;
		journeyAlbumIds: readonly string[];
		driftEras?: readonly TasteDriftEra[];
		explodedAlbumId?: string | null;
		explodedTracks?: readonly SoundMapAlbumTrackPoint[];
		auditioningTrackId?: string | null;
		auditioningTitle?: string | null;
		auditionProgress?: number;
		detailByAlbumId: ReadonlyMap<string, SoundMapAlbumDetail>;
		focusAlbumRequest: { albumId: string; seq: number } | null;
		onselectalbum: (albumId: string) => void;
		onselectexplodedtrack?: (track: SoundMapAlbumTrackPoint) => void;
		onneedledropstart?: (target: { albumId: string; track?: SoundMapAlbumTrackPoint }) => void;
		onneedledropstop?: () => void;
		onpinclick: (albumId: string) => void;
		onlassoselect: (albumIds: string[], totalTracks: number) => void;
		onrequestlabels: (albumIds: string[]) => void;
		ontagschange: (tags: CuratedSoundTag[]) => void;
		onfocusinspector: () => void;
	}>;

	interface Props {
		view: SoundViewScope;
		spotlightTags: CuratedSoundTag[];
		initialAlbumId: string;
		initialTrackId?: string;
		initialShowDrift?: boolean;
		journeyFromId: string;
		journeyToId: string;
		journeySteps: number;
		enabled: boolean;
		ontagschange: (tags: CuratedSoundTag[]) => void;
		onalbumchange: (albumId: string) => void;
		onopenjourney: (from: string, to: string, steps: number) => void;
		onclearroute: () => void;
		/** Optional override for tests verifying chunk-load retry fallback. */
		loadCanvas?: () => Promise<MapCanvasComponent>;
	}

	const defaultLoadCanvas = () =>
		import('./SoundMapCanvas.svelte').then((mod) => mod.default as MapCanvasComponent);

	let {
		view,
		spotlightTags,
		initialAlbumId,
		initialTrackId = '',
		initialShowDrift = false,
		journeyFromId,
		journeyToId,
		journeySteps,
		enabled,
		ontagschange,
		onalbumchange,
		onopenjourney,
		onclearroute,
		loadCanvas = defaultLoadCanvas
	}: Props = $props();

	const MODE_OPTIONS: { value: MapInteractionMode; label: string }[] = [
		{ value: 'pan', label: 'Pan' },
		{ value: 'lasso', label: 'Lasso' },
		{ value: 'pin', label: 'Pin A-B' }
	];

	const LENS_OPTIONS: { value: MapLens; label: string }[] = [
		{ value: 'terrain', label: 'Terrain' },
		{ value: 'footprint', label: 'My Footprint' },
		{ value: 'dr', label: 'Mastering DR' },
		{ value: 'era', label: 'Decades' }
	];

	const TAG_FILTER_OPTIONS = [
		{ value: '', label: 'All sounds' },
		...CURATED_SOUND_TAGS.map((tag) => ({ value: tag.value, label: tag.label }))
	];

	const mapQuery = getSoundMapQuery(
		() => view,
		() => enabled
	);
	const inspectMutation = createInspectSoundMapMutation();
	const tracksMutation = createFetchSoundMapTracksMutation();
	const journeyMutation = createBuildSoundJourneyMutation();
	const savePlaylistMutation = createSaveSoundPlaylistMutation();

	let MapCanvas = $state<MapCanvasComponent | null>(null);
	let canvasLoadFailed = $state(false);
	let canvasAttempt = $state(0);
	$effect(() => {
		void canvasAttempt;
		if (!enabled || MapCanvas) return;
		let cancelled = false;
		canvasLoadFailed = false;
		void loadCanvas()
			.then((component) => {
				if (!cancelled) MapCanvas = component;
			})
			.catch(() => {
				if (!cancelled) canvasLoadFailed = true;
			});
		return () => {
			cancelled = true;
		};
	});

	let mode = $state<MapInteractionMode>('pan');
	let lens = $state<MapLens>('terrain');
	let showDriftTrail = $state(false);
	let selectedAlbumId = $state<string | null>(null);
	let explodedAlbumId = $state<string | null>(null);
	let highlightedTrackId = $state<string | null>(null);
	let spotlightArtistGroup = $state<number | null>(null);
	let lassoIds = $state.raw<string[]>([]);
	let lassoTrackCount = $state(0);
	let showLassoManifest = $state(false);
	let mobileSheetOpen = $state(false);
	let pinA = $state<{ albumId: string; trackId: string } | null>(null);
	let pinB = $state<{ albumId: string; trackId: string } | null>(null);
	let plottedJourney = $state.raw<JourneyResponse | null>(null);
	let focusSeq = $state(0);
	let focusAlbumRequest = $state<{ albumId: string; seq: number } | null>(null);
	let inspectorWrapEl = $state<HTMLDivElement | null>(null);

	// Honor deep-link `?drift=1` from Listening Clock "View trail on Atlas".
	$effect(() => {
		if (initialShowDrift) {
			showDriftTrail = true;
		}
	});

	// Stop needle-drop audition if the Sound Map tab becomes hidden or unmounts.
	$effect(() => {
		if (!enabled) {
			soundNeedleDrop.stop();
		}
		return () => {
			soundNeedleDrop.stop();
		};
	});

	const driftQuery = getSoundTasteDriftQuery(
		() => null,
		() => enabled && showDriftTrail
	);
	const driftEras = $derived(showDriftTrail ? (driftQuery.data?.eras ?? []) : []);

	const explodedTracksQuery = getSoundMapAlbumTracksQuery(
		() => explodedAlbumId ?? '',
		() => view,
		() => enabled && Boolean(explodedAlbumId)
	);
	const explodedTracks = $derived(
		explodedAlbumId && explodedTracksQuery.data?.album_id === explodedAlbumId
			? explodedTracksQuery.data.tracks
			: []
	);

	// Client-side inspection cache (cleared when view changes).
	const detailCache = new SvelteMap<string, SoundMapAlbumDetail>();
	const lassoSet = $derived(readonlySet(lassoIds));
	const albumIndexById = $derived.by(() => {
		const idx = readonlyMap<string, number>();
		const ids = mapQuery.data?.album_ids ?? [];
		for (let i = 0; i < ids.length; i++) {
			idx.set(ids[i], i);
		}
		return idx;
	});

	// Quick-jump album search
	let albumSearch = $state('');
	let debouncedAlbumSearch = $state('');
	let searchDismissed = $state(false);
	let searchBoxEl = $state<HTMLDivElement | null>(null);
	$effect(() => {
		const raw = albumSearch;
		searchDismissed = false;
		const timer = setTimeout(() => (debouncedAlbumSearch = raw), 220);
		return () => clearTimeout(timer);
	});
	const albumSearchQuery = getSoundAlbumSearchQuery(
		() => debouncedAlbumSearch,
		() => view
	);
	const showJumpPopover = $derived(
		!searchDismissed && debouncedAlbumSearch.trim().length >= 2 && Boolean(albumSearchQuery.data)
	);

	$effect(() => {
		if (!showJumpPopover) return;
		const onPointerDown = (event: PointerEvent) => {
			if (searchBoxEl && !searchBoxEl.contains(event.target as Node)) {
				searchDismissed = true;
			}
		};
		const onKeyDown = (event: KeyboardEvent) => {
			if (event.key === 'Escape') searchDismissed = true;
		};
		window.addEventListener('pointerdown', onPointerDown);
		window.addEventListener('keydown', onKeyDown);
		return () => {
			window.removeEventListener('pointerdown', onPointerDown);
			window.removeEventListener('keydown', onKeyDown);
		};
	});

	// Reset view-scoped caches when scope toggles.
	let prevView: SoundViewScope | null = null;
	let pendingViewSync = $state(false);
	$effect(() => {
		const cur = view;
		if (prevView !== null && prevView !== cur) {
			untrack(() => {
				routeGeneration += 1;
				detailCache.clear();
				lassoIds = [];
				lassoTrackCount = 0;
				showLassoManifest = false;
				explodedAlbumId = null;
				spotlightArtistGroup = null;
				soundNeedleDrop.stop();
				if (!journeyFromId && !journeyToId) {
					plottedJourney = null;
					pinA = null;
					pinB = null;
					lastPlottedKey = '';
				}
				pendingViewSync = selectedAlbumId !== null;
			});
		}
		prevView = cur;
	});

	// Re-inspect selectedAlbumId once the new view's map settles, or clear if absent.
	$effect(() => {
		if (!pendingViewSync || mapQuery.isPlaceholderData) return;
		const mapData = mapQuery.data;
		if (!mapData) return;
		pendingViewSync = false;
		untrack(() => {
			const id = selectedAlbumId;
			if (!id) return;
			if (albumIndexById.has(id)) {
				void ensureInspected([id]);
			} else {
				selectedAlbumId = null;
				highlightedTrackId = null;
				handledInitialKey = '';
				onalbumchange('');
			}
		});
	});

	async function ensureInspected(ids: string[]): Promise<SoundMapAlbumDetail[]> {
		const reqView = view;
		const missing = ids.filter((id) => Boolean(id) && !detailCache.has(id)).slice(0, 20);
		if (missing.length > 0) {
			try {
				const res = await inspectMutation.mutateAsync({ albumIds: missing, view: reqView });
				if (reqView !== view) return [];
				for (const item of res.albums) detailCache.set(item.album_id, item);
			} catch {
				// Quietly keep what we already cached.
			}
		}
		if (reqView !== view) return [];
		return ids
			.map((id) => detailCache.get(id))
			.filter((item): item is SoundMapAlbumDetail => Boolean(item));
	}

	async function selectAlbum(
		albumId: string,
		focusOnMap = false,
		targetTrackId: string | null = null
	) {
		pendingViewSync = false;
		const sameAlbum = selectedAlbumId === albumId;
		selectedAlbumId = albumId;
		if (targetTrackId) {
			highlightedTrackId = targetTrackId;
		} else if (!sameAlbum) {
			highlightedTrackId = null;
		}
		if (!sameAlbum && explodedAlbumId && explodedAlbumId !== albumId) {
			explodedAlbumId = null;
		}
		handledInitialKey = `${albumId}|${highlightedTrackId ?? ''}`;
		onalbumchange(albumId);
		if (focusOnMap) {
			focusSeq += 1;
			focusAlbumRequest = { albumId, seq: focusSeq };
		}
		await ensureInspected([albumId]);
	}

	// Handle deep-linked `?album=<id>` (and optional `&track=<id>`) once the map is loaded.
	let handledInitialKey = '';
	$effect(() => {
		const mapData = mapQuery.data;
		const key = `${initialAlbumId}|${initialTrackId}`;
		if (!enabled || !mapData || !initialAlbumId || key === handledInitialKey) return;
		if (!albumIndexById.has(initialAlbumId)) return;
		handledInitialKey = key;
		untrack(() => {
			void selectAlbum(initialAlbumId, true, initialTrackId || null);
		});
	});

	// Handle deep-linked `?from=<A>&to=<B>&steps=<N>` from Journeys "Plot on Map".
	let lastPlottedKey = '';
	$effect(() => {
		if (!enabled || !journeyFromId || !journeyToId || journeyFromId === journeyToId) return;
		const key = `${journeyFromId}|${journeyToId}|${journeySteps}|${view}`;
		if (key === lastPlottedKey) return;
		lastPlottedKey = key;
		untrack(() => {
			void runJourney(journeyFromId, journeyToId, journeySteps);
		});
	});

	let routeGeneration = 0;

	async function runJourney(fromTrackId: string, toTrackId: string, steps: number) {
		const reqView = view;
		const gen = ++routeGeneration;
		lassoIds = [];
		lassoTrackCount = 0;
		try {
			const res = await journeyMutation.mutateAsync({
				fromTrackId,
				toTrackId,
				steps,
				view: reqView
			});
			if (gen !== routeGeneration || reqView !== view) return;
			plottedJourney = res;
			const first = res.steps[0];
			const last = res.steps.at(-1);
			if (first) pinA = { albumId: first.album_id, trackId: first.track_id };
			if (last) pinB = { albumId: last.album_id, trackId: last.track_id };
		} catch (error) {
			if (gen !== routeGeneration || reqView !== view) return;
			plottedJourney = null;
			toastStore.fromError(error, "Couldn't plot a journey between those points");
		}
	}

	async function handlePinClick(albumId: string) {
		pendingViewSync = false;
		const [detail] = await ensureInspected([albumId]);
		if (selectedAlbumId !== albumId) highlightedTrackId = null;
		selectedAlbumId = albumId;
		if (!detail?.sample_track_id) {
			toastStore.show({ message: 'That album has no analysed seed track yet', type: 'info' });
			return;
		}
		lassoIds = [];
		lassoTrackCount = 0;
		if (!pinA || (pinA && pinB)) {
			routeGeneration += 1;
			pinA = { albumId: detail.album_id, trackId: detail.sample_track_id };
			pinB = null;
			plottedJourney = null;
			lastPlottedKey = '';
			if (journeyFromId || journeyToId) onclearroute();
			return;
		}
		if (pinA.trackId === detail.sample_track_id) return;
		pinB = { albumId: detail.album_id, trackId: detail.sample_track_id };
		await runJourney(pinA.trackId, pinB.trackId, journeySteps);
	}

	function pinFromInspector(slot: 'a' | 'b', album: SoundMapAlbumDetail) {
		if (!album.sample_track_id) return;
		lassoIds = [];
		lassoTrackCount = 0;
		mode = 'pin';
		if (journeyFromId || journeyToId) {
			lastPlottedKey = '';
			onclearroute();
		}
		if (slot === 'a') {
			pinA = { albumId: album.album_id, trackId: album.sample_track_id };
			if (pinB && pinB.trackId !== album.sample_track_id) {
				void runJourney(pinA.trackId, pinB.trackId, journeySteps);
			} else {
				routeGeneration += 1;
				plottedJourney = null;
			}
		} else {
			pinB = { albumId: album.album_id, trackId: album.sample_track_id };
			if (pinA && pinA.trackId !== album.sample_track_id) {
				void runJourney(pinA.trackId, pinB.trackId, journeySteps);
			} else {
				routeGeneration += 1;
				plottedJourney = null;
			}
		}
	}

	function toggleArtistSpread(album: SoundMapAlbumDetail) {
		const mapData = mapQuery.data;
		if (!mapData) return;
		const idx = albumIndexById.get(album.album_id);
		if (idx === undefined) return;
		const group = mapData.artist_groups[idx];
		const nextGroup = spotlightArtistGroup === group ? null : group;
		spotlightArtistGroup = nextGroup;
		if (nextGroup !== null) {
			const artistAlbumIds: string[] = [];
			for (let i = 0; i < mapData.album_ids.length && artistAlbumIds.length < 20; i++) {
				if (mapData.artist_groups[i] === nextGroup) {
					artistAlbumIds.push(mapData.album_ids[i]);
				}
			}
			if (artistAlbumIds.length > 0) {
				void ensureInspected(artistAlbumIds);
			}
		}
	}

	function toggleInspectorTag(tag: CuratedSoundTag) {
		if (spotlightTags.includes(tag)) {
			ontagschange(spotlightTags.filter((item) => item !== tag));
		} else {
			ontagschange([tag]);
		}
	}

	function tuneAlbumInByEar(album: SoundMapAlbumDetail) {
		if (!album.sample_track_id) return;
		const state: App.PageState = {
			soundSeedTrack: {
				id: album.sample_track_id,
				title: '',
				artist_name: album.artist_name,
				album_id: album.album_id,
				album_title: album.title,
				art_missing: album.art_missing
			}
		};
		void goto(withBasePath(`/sound?tab=bench&seed=${encodeURIComponent(album.sample_track_id)}`), {
			state
		});
	}

	async function playAlbumFromInspector(album: SoundMapAlbumDetail) {
		try {
			const res = await tracksMutation.mutateAsync({
				albumIds: [album.album_id],
				view,
				limit: 50,
				shuffle: false
			});
			const playable = res.tracks.filter((t) => t.playable);
			if (playable.length === 0) {
				toastStore.show({ message: 'No playable tracks on that album', type: 'info' });
				return;
			}
			playerStore.playQueue(playable.map(soundTrackToQueueItem), 0, false);
		} catch (error) {
			toastStore.fromError(error, "Couldn't play that album");
		}
	}

	async function playLassoRadio() {
		if (lassoIds.length === 0) return;
		try {
			const res = await tracksMutation.mutateAsync({
				albumIds: lassoIds,
				view,
				limit: 60,
				shuffle: true
			});
			const playable = res.tracks.filter((t) => t.playable);
			if (playable.length === 0) {
				toastStore.show({ message: 'No playable tracks in this lasso', type: 'info' });
				return;
			}
			playerStore.playQueue(playable.map(soundTrackToQueueItem), 0, false);
		} catch (error) {
			toastStore.fromError(error, "Couldn't gather tracks for this lasso");
		}
	}

	async function saveLassoPlaylist() {
		if (lassoIds.length === 0 || savePlaylistMutation.isPending) return;
		try {
			const res = await tracksMutation.mutateAsync({
				albumIds: lassoIds,
				view,
				limit: 80,
				shuffle: false
			});
			const playable = res.tracks.filter((t) => t.playable);
			if (playable.length === 0) {
				toastStore.show({ message: 'No playable tracks to save', type: 'info' });
				return;
			}
			const label = `Sound Map (${lassoIds.length} ${lassoIds.length === 1 ? 'album' : 'albums'})`;
			const created = await savePlaylistMutation.mutateAsync({ name: label, tracks: playable });
			toastStore.show({ message: `Saved "${created.name}"`, type: 'success' });
			void goto(withBasePath(`/playlists/${created.id}`));
		} catch (error) {
			toastStore.fromError(error, "Couldn't save playlist from this lasso");
		}
	}

	function playPlottedJourney() {
		if (!plottedJourney) return;
		const playable = plottedJourney.steps.filter((s) => s.playable);
		if (playable.length === 0) return;
		playerStore.playQueue(playable.map(soundTrackToQueueItem), 0, false);
	}

	function clearRoute() {
		routeGeneration += 1;
		pinA = null;
		pinB = null;
		plottedJourney = null;
		lastPlottedKey = '';
		onclearroute();
	}

	function handleLassoSelect(ids: string[], tracks: number) {
		if (ids.length > 0 && (plottedJourney || pinA || pinB)) {
			clearRoute();
		}
		lassoIds = ids;
		lassoTrackCount = tracks;
		showLassoManifest = false;
		if (ids.length > 0) {
			void ensureInspected(ids.slice(0, 20));
		}
	}

	function removeLassoAlbum(albumId: string) {
		const mapData = mapQuery.data;
		const next = lassoIds.filter((id) => id !== albumId);
		lassoIds = next;
		if (mapData) {
			let tracks = 0;
			for (const id of next) {
				const idx = albumIndexById.get(id);
				if (idx !== undefined) tracks += mapData.track_counts[idx] ?? 0;
			}
			lassoTrackCount = tracks;
		}
		if (next.length === 0) {
			showLassoManifest = false;
		}
	}

	function toggleExplodeAlbum(album: SoundMapAlbumDetail) {
		if (explodedAlbumId === album.album_id) {
			explodedAlbumId = null;
		} else {
			explodedAlbumId = album.album_id;
			focusSeq += 1;
			focusAlbumRequest = { albumId: album.album_id, seq: focusSeq };
		}
	}

	function playExplodedTrack(track: SoundMapAlbumTrackPoint) {
		if (!track.playable) return;
		const playable = explodedTracks.filter((t) => t.playable);
		const startIdx = Math.max(
			0,
			playable.findIndex((t) => t.track_id === track.track_id)
		);
		playerStore.playQueue(playable.map(soundTrackToQueueItem), startIdx, false);
	}

	async function startNeedleDrop(target: { albumId: string; track?: SoundMapAlbumTrackPoint }) {
		if (target.track) {
			if (!target.track.playable) return;
			soundNeedleDrop.start({
				trackId: target.track.track_id,
				title: target.track.title,
				artistName: target.track.artist_name,
				albumId: target.track.album_id,
				durationSeconds: target.track.duration_seconds
			});
			return;
		}
		const [detail] = await ensureInspected([target.albumId]);
		if (!detail?.playable || !detail.sample_track_id) return;
		soundNeedleDrop.start({
			trackId: detail.sample_track_id,
			title: detail.title,
			artistName: detail.artist_name,
			albumId: detail.album_id
		});
	}

	function toggleNeedleDropFromInspector(target: {
		album: SoundMapAlbumDetail;
		track?: SoundMapAlbumTrackPoint;
	}) {
		const targetTrackId = target.track?.track_id ?? target.album.sample_track_id;
		if (!targetTrackId) return;
		if (soundNeedleDrop.active?.trackId === targetTrackId) {
			soundNeedleDrop.stop();
			return;
		}
		if (target.track) {
			soundNeedleDrop.start({
				trackId: target.track.track_id,
				title: target.track.title,
				artistName: target.track.artist_name,
				albumId: target.track.album_id,
				durationSeconds: target.track.duration_seconds
			});
			return;
		}
		soundNeedleDrop.start({
			trackId: targetTrackId,
			title: target.album.title,
			artistName: target.album.artist_name,
			albumId: target.album.album_id
		});
	}

	function focusInspector() {
		const button = inspectorWrapEl?.querySelector<HTMLElement>('button, a');
		button?.focus();
	}

	const inspectedAlbum = $derived(
		selectedAlbumId ? (detailCache.get(selectedAlbumId) ?? null) : null
	);
	const selectedCoordinate = $derived.by<string | null>(() => {
		if (!selectedAlbumId || !mapQuery.data) return null;
		const idx = albumIndexById.get(selectedAlbumId);
		if (idx === undefined) return null;
		return surveyorCoord(mapQuery.data.xs[idx], mapQuery.data.ys[idx]);
	});
	const hasBannerPrimary = $derived(
		lassoIds.length > 0 || Boolean(plottedJourney && plottedJourney.steps.length > 0)
	);
	const selectedArtistSpreadActive = $derived.by(() => {
		if (spotlightArtistGroup === null || !selectedAlbumId || !mapQuery.data) return false;
		const idx = albumIndexById.get(selectedAlbumId);
		return idx !== undefined && mapQuery.data.artist_groups[idx] === spotlightArtistGroup;
	});
	const journeyAlbumIds = $derived(plottedJourney?.steps.map((s) => s.album_id) ?? []);
</script>

<div class="space-y-4">
	<!-- Map toolbar -->
	<div class="dn-map-toolbar">
		<SegmentedChoice
			label="Map mode"
			size="sm"
			options={MODE_OPTIONS}
			value={mode}
			onchange={(next) => (mode = next)}
		/>

		<div class="flex-1 basis-36 sm:w-44 sm:flex-none">
			<SelectField
				label="Tag spotlight"
				bare
				size="sm"
				class="w-full"
				options={TAG_FILTER_OPTIONS}
				bind:value={
					() => (spotlightTags.length === 1 ? spotlightTags[0] : ''),
					(raw) => ontagschange(raw && isCuratedSoundTag(raw) ? [raw] : [])
				}
			/>
		</div>

		<div class="relative flex-1 basis-44 sm:max-w-64" bind:this={searchBoxEl}>
			<Input
				type="search"
				size="sm"
				icon={Search}
				label="Find album on map"
				placeholder="Find album..."
				bind:value={albumSearch}
				onfocus={() => (searchDismissed = false)}
			/>
			{#if showJumpPopover && albumSearchQuery.data}
				{@const hits = albumSearchQuery.data.items.filter((a) => albumIndexById.has(a.id))}
				<div class="dn-map-jump-popover" role="region" aria-label="Mapped album matches">
					<ul class="dn-map-jump-list">
						{#each hits as item (item.id)}
							<li>
								<button
									type="button"
									class="dn-map-jump-item"
									onclick={() => {
										albumSearch = '';
										debouncedAlbumSearch = '';
										searchDismissed = true;
										void selectAlbum(item.id, true);
									}}
								>
									<span class="truncate font-semibold">{item.title}</span>
									<span class="truncate text-xs text-muted">{item.artist_name}</span>
								</button>
							</li>
						{:else}
							<li class="px-3 py-2 text-xs text-muted">No mapped album matches that search.</li>
						{/each}
					</ul>
				</div>
			{/if}
		</div>

		{#if spotlightTags.length > 1}
			<Button variant="outline" size="sm" icon={X} onclick={() => ontagschange([])}>
				{spotlightTags.map(curatedSoundTagLabel).join(' + ')}
			</Button>
		{/if}

		{#if spotlightArtistGroup !== null}
			<Button variant="outline" size="sm" icon={X} onclick={() => (spotlightArtistGroup = null)}>
				Clear artist spread
			</Button>
		{/if}
	</div>

	<!-- Living Atlas Lens switcher + private Taste-Drift Trail overlay -->
	<div class="dn-map-lensbar" role="region" aria-label="Living Atlas lenses">
		<SegmentedChoice
			label="Map lens"
			size="xs"
			options={LENS_OPTIONS}
			value={lens}
			onchange={(next) => (lens = next)}
		/>
		<Button
			variant="outline"
			size="xs"
			icon={Compass}
			active={showDriftTrail}
			aria-pressed={showDriftTrail}
			loading={showDriftTrail && driftQuery.isPending}
			onclick={() => (showDriftTrail = !showDriftTrail)}
		>
			{showDriftTrail ? 'Hide Taste-Drift trail' : 'Taste-Drift trail'}
		</Button>
	</div>

	<QueryBoundary
		query={mapQuery}
		what="the 2D Sound Map"
		isEmpty={(data) => data.album_ids.length === 0}
	>
		{#snippet children(mapData)}
			{#if lassoIds.length > 0}
				<SoundMapLassoBar
					{lassoIds}
					{lassoTrackCount}
					showManifest={showLassoManifest}
					{detailCache}
					playBusy={tracksMutation.isPending}
					saveBusy={savePlaylistMutation.isPending}
					ontogglemanifest={() => (showLassoManifest = !showLassoManifest)}
					onplayradio={() => void playLassoRadio()}
					onsaveplaylist={() => void saveLassoPlaylist()}
					onremovealbum={removeLassoAlbum}
					onclear={() => {
						lassoIds = [];
						lassoTrackCount = 0;
						showLassoManifest = false;
					}}
				/>
			{/if}

			{#if plottedJourney && plottedJourney.steps.length > 0}
				<Card variant="bordered" padding="sm" as="section" aria-label="Plotted sonic journey">
					<div class="flex flex-wrap items-center justify-between gap-2">
						<p class="font-mono text-xs uppercase tracking-[0.08em] text-base-content">
							Route plotted
							<span aria-hidden="true">&nbsp;·&nbsp;</span>
							{plottedJourney.steps.length} stops
							{#if plottedJourney.avg_smoothness_pct != null}
								<span aria-hidden="true">&nbsp;·&nbsp;</span>
								{plottedJourney.avg_smoothness_pct}% avg match
							{/if}
						</p>
						<div class="flex flex-wrap items-center gap-2">
							<Button variant="primary" size="sm" icon={Play} onclick={playPlottedJourney}>
								Play journey
							</Button>
							{#if pinA && pinB}
								<Button
									variant="outline"
									size="sm"
									icon={Route}
									onclick={() =>
										onopenjourney(pinA!.trackId, pinB!.trackId, plottedJourney!.requested_steps)}
								>
									Open in Journeys
								</Button>
							{/if}
							<Button variant="ghost" size="sm" icon={X} onclick={clearRoute}>Clear</Button>
						</div>
					</div>
				</Card>
			{/if}

			<div class="dn-map-grid">
				<div class="min-w-0">
					{#if MapCanvas}
						<MapCanvas
							map={mapData}
							{albumIndexById}
							{mode}
							{lens}
							{selectedAlbumId}
							{spotlightTags}
							{spotlightArtistGroup}
							lassoAlbumIds={lassoSet}
							pinAAlbumId={pinA?.albumId ?? null}
							pinBAlbumId={pinB?.albumId ?? null}
							{journeyAlbumIds}
							{driftEras}
							{explodedAlbumId}
							{explodedTracks}
							auditioningTrackId={soundNeedleDrop.active?.trackId ?? null}
							auditioningTitle={soundNeedleDrop.active?.title ?? null}
							auditionProgress={soundNeedleDrop.progress}
							detailByAlbumId={detailCache}
							{focusAlbumRequest}
							onselectalbum={(id) => void selectAlbum(id, false)}
							onselectexplodedtrack={playExplodedTrack}
							onneedledropstart={(target) => void startNeedleDrop(target)}
							onneedledropstop={() => soundNeedleDrop.stop()}
							onpinclick={(id) => void handlePinClick(id)}
							onlassoselect={handleLassoSelect}
							onrequestlabels={(ids) => void ensureInspected(ids)}
							{ontagschange}
							onfocusinspector={focusInspector}
						/>
					{:else if canvasLoadFailed}
						<div
							class="flex h-[26rem] flex-col items-center justify-center gap-3 rounded-box border border-line bg-base-200 px-4 text-center lg:h-[34rem]"
							role="alert"
						>
							<p class="text-sm text-base-content">Couldn't load the Sound Map canvas.</p>
							<Button variant="caps-link" size="xs" onclick={() => (canvasAttempt += 1)}>
								Try again
							</Button>
						</div>
					{:else}
						<div
							class="flex h-[26rem] flex-col justify-between rounded-box border border-line bg-base-200 p-5 lg:h-[34rem]"
							role="status"
							aria-busy="true"
							aria-label="Loading Sound Map"
						>
							<div class="flex items-center justify-between gap-3">
								<div class="skeleton h-4 w-32 rounded"></div>
								<div class="flex gap-2">
									<div class="skeleton size-7 rounded"></div>
									<div class="skeleton size-7 rounded"></div>
								</div>
							</div>
							<div class="grid flex-1 grid-cols-3 place-items-center gap-6 py-8">
								<div class="skeleton size-16 rounded-full"></div>
								<div class="skeleton size-24 rounded-full"></div>
								<div class="skeleton size-14 rounded-full"></div>
							</div>
							<div class="flex items-center justify-between gap-3">
								<div class="skeleton h-3 w-40 rounded"></div>
								<div class="skeleton h-3 w-24 rounded"></div>
							</div>
							<span class="sr-only">Loading Sound Map</span>
						</div>
					{/if}
				</div>

				<!-- Mobile floating peek slip (390px phone): keeps canvas usable with 1-tap sheet expand -->
				{#if inspectedAlbum}
					<div class="dn-map-mobile-peek lg:hidden" role="region" aria-label="Selected album peek">
						<div class="size-11 shrink-0 overflow-hidden border border-paper-border">
							<AlbumImage
								albumId={inspectedAlbum.album_id}
								artMissing={inspectedAlbum.art_missing}
								alt={inspectedAlbum.title}
								size="xs"
								rounded="none"
								className="h-full w-full"
							/>
						</div>
						<div class="min-w-0 flex-1">
							<p class="truncate text-sm font-bold">{inspectedAlbum.title}</p>
							<p class="truncate text-xs text-muted">{inspectedAlbum.artist_name}</p>
						</div>
						<div class="flex shrink-0 items-center gap-1.5">
							{#if inspectedAlbum.playable && inspectedAlbum.sample_track_id}
								{@const peekingAudition =
									soundNeedleDrop.active?.trackId === inspectedAlbum.sample_track_id}
								<IconButton
									variant="ghost"
									size="sm"
									icon={peekingAudition ? Square : Headphones}
									label={peekingAudition ? 'Stop preview' : '10s preview'}
									active={peekingAudition}
									onclick={() => toggleNeedleDropFromInspector({ album: inspectedAlbum })}
								/>
							{/if}
							<Button
								variant={hasBannerPrimary ? 'outline' : 'primary'}
								size="xs"
								icon={Play}
								disabled={!inspectedAlbum.playable}
								loading={tracksMutation.isPending}
								onclick={() => void playAlbumFromInspector(inspectedAlbum)}
							>
								Play
							</Button>
							<Button
								variant="outline"
								size="xs"
								onclick={() => (mobileSheetOpen = true)}
							>
								Inspect
							</Button>
						</div>
					</div>
				{/if}

				<div class="hidden min-w-0 lg:block" bind:this={inspectorWrapEl}>
					<SoundMapInspector
						album={inspectedAlbum}
						loading={inspectMutation.isPending && Boolean(selectedAlbumId)}
						coordinate={selectedCoordinate}
						{spotlightTags}
						{highlightedTrackId}
						playingAlbumId={playerStore.currentQueueItem?.localAlbumId ||
							playerStore.currentQueueItem?.albumId ||
							null}
						pinAAlbumId={pinA?.albumId ?? null}
						pinBAlbumId={pinB?.albumId ?? null}
						artistSpreadActive={selectedArtistSpreadActive}
						playingBusy={tracksMutation.isPending}
						demotePlay={hasBannerPrimary}
						tracksExploded={Boolean(inspectedAlbum && explodedAlbumId === inspectedAlbum.album_id)}
						{explodedTracks}
						explodedTracksLoading={explodedTracksQuery.isPending}
						auditioningTrackId={soundNeedleDrop.active?.trackId ?? null}
						onplay={(album) => void playAlbumFromInspector(album)}
						onpina={(album) => pinFromInspector('a', album)}
						onpinb={(album) => pinFromInspector('b', album)}
						ontoggleartistspread={toggleArtistSpread}
						ontoggleexplode={toggleExplodeAlbum}
						onauditiontoggle={toggleNeedleDropFromInspector}
						ontoggletag={toggleInspectorTag}
						ontunebyear={tuneAlbumInByEar}
					/>
				</div>
			</div>

			<Modal
				bind:open={mobileSheetOpen}
				title={inspectedAlbum?.title ?? 'Album inspection'}
				size="sheet"
			>
				<SoundMapInspector
					album={inspectedAlbum}
					loading={inspectMutation.isPending && Boolean(selectedAlbumId)}
					coordinate={selectedCoordinate}
					{spotlightTags}
					{highlightedTrackId}
					playingAlbumId={playerStore.currentQueueItem?.localAlbumId ||
						playerStore.currentQueueItem?.albumId ||
						null}
					pinAAlbumId={pinA?.albumId ?? null}
					pinBAlbumId={pinB?.albumId ?? null}
					artistSpreadActive={selectedArtistSpreadActive}
					playingBusy={tracksMutation.isPending}
					demotePlay={hasBannerPrimary}
					tracksExploded={Boolean(inspectedAlbum && explodedAlbumId === inspectedAlbum.album_id)}
					{explodedTracks}
					explodedTracksLoading={explodedTracksQuery.isPending}
					auditioningTrackId={soundNeedleDrop.active?.trackId ?? null}
					onplay={(album) => {
						mobileSheetOpen = false;
						void playAlbumFromInspector(album);
					}}
					onpina={(album) => {
						mobileSheetOpen = false;
						pinFromInspector('a', album);
					}}
					onpinb={(album) => {
						mobileSheetOpen = false;
						pinFromInspector('b', album);
					}}
					ontoggleartistspread={toggleArtistSpread}
					ontoggleexplode={toggleExplodeAlbum}
					onauditiontoggle={toggleNeedleDropFromInspector}
					ontoggletag={toggleInspectorTag}
					ontunebyear={(album) => {
						mobileSheetOpen = false;
						tuneAlbumInByEar(album);
					}}
				/>
			</Modal>
		{/snippet}
		{#snippet empty()}
			<Card variant="note" padding="md">
				<p class="text-sm text-muted">
					No mapped albums in this view yet. Try switching to On the server or wait for more albums
					to finish analysis.
				</p>
			</Card>
		{/snippet}
	</QueryBoundary>
</div>

<style>
	.dn-map-toolbar {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.625rem;
	}
	.dn-map-lensbar {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem;
	}
	.dn-map-mobile-peek {
		position: sticky;
		bottom: calc(var(--ms-player-clearance, 0px) + var(--ms-bottom-nav-offset, 0px) + 0.5rem);
		z-index: 15;
		display: flex;
		align-items: center;
		gap: 0.625rem;
		padding: 0.5rem 0.625rem;
		border: 1px solid var(--dn-edge);
		border-radius: var(--radius-box);
		background-color: var(--color-base-100);
	}
	.dn-map-grid {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 1rem;
		align-items: start;
	}
	@media (min-width: 1024px) {
		.dn-map-grid {
			grid-template-columns: minmax(0, 1fr) 21rem;
		}
	}
	.dn-map-jump-popover {
		position: absolute;
		left: 0;
		right: 0;
		top: calc(100% + 0.25rem);
		z-index: 25;
		max-height: 14rem;
		overflow-y: auto;
		border: 1px solid var(--dn-edge);
		border-radius: var(--radius-box);
		background-color: var(--color-base-100);
	}
	.dn-map-jump-list {
		margin: 0;
		padding: 0.25rem;
		list-style: none;
	}
	.dn-map-jump-item {
		display: flex;
		width: 100%;
		flex-direction: column;
		align-items: flex-start;
		justify-content: center;
		padding: 0.375rem 0.5rem;
		border-radius: 0.25rem;
		text-align: left;
		cursor: pointer;
	}
	.dn-map-jump-item:hover {
		background-color: var(--color-base-200);
	}
	@media (pointer: coarse) {
		.dn-map-jump-item {
			min-height: 2.75rem;
		}
	}
</style>
