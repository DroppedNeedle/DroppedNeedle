import { FOR_EVERYONE, mayPlay, songsToPlay } from '$lib/features/library/state/place';
import { untrack } from 'svelte';
import { SvelteMap, SvelteSet } from 'svelte/reactivity';
import { useQueryClient } from '@tanstack/svelte-query';
import type {
	AlbumBasicInfo,
	AlbumTracksInfo,
	LocalAlbumMatch,
	LocalTrackInfo,
	LibraryStatusTrack,
	HeldFileInEntry
} from '$lib/features/album/queries/types';
import type {
	YouTubeTrackLink,
	YouTubeLink,
	YouTubeQuotaStatus
} from '$lib/features/youtube/queries/types';
import type { LibraryAlbumStatus } from '$lib/features/library/queries/types';
import type { DownloadTask } from '$lib/features/downloads/queries/types';
import type { RemoteTrack } from '$lib/features/remote-library/queries/types';
import { libraryStore } from '$lib/stores/library';
import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
import { ApiError } from '$lib/api/errors';
import {
	compareDiscTrack,
	getDiscTrackKey,
	normalizeDiscNumber
} from '$lib/features/player/playback/queueHelpers';
import type { QueueItem } from '$lib/features/player/playback/types';
import { launchRemotePlayback } from '$lib/features/player/playback/launchRemotePlayback';
import { launchLocalPlayback } from '$lib/features/player/playback/launchLocalPlayback';
import type { MenuItem } from '$lib/ui/ContextMenu.svelte';
import { buildRenderedTrackSections, buildSortedTrackMap } from '../components/albumTrackResolvers';
import { createEventHandlers } from '../components/albumEventHandlers';
import {
	playSourceTrack as playSourceTrackImpl,
	getTrackContextMenuItems as getTrackContextMenuItemsImpl,
	buildLocalAlbumDownloadCallback,
	buildSourceCallbacks
} from '../components/albumPlaybackHandlers';
import { getLibraryAlbumStatusQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
import {
	editionFetchLive,
	getAlbumEditionStatusQuery,
	getEditionFetchQuery,
	getEditionPlanQuery,
	type EditionFetchTrackState,
	type EditionPlan
} from '$lib/features/library/queries/EditionQueries.svelte';
import {
	editionTrackRows,
	placeOnEdition,
	unmatchedFiles,
	type EditionTrackRow
} from '../components/albumEdition';
import { getAlbumDownloadsQuery } from '$lib/features/downloads/queries/DownloadQueries.svelte';
import { getHeldEntriesQuery } from '$lib/features/downloads/queries/HeldQueries.svelte';
import { isActiveDownloadStatus } from '$lib/features/downloads/queries/downloadStatus';
import { authStore } from '$lib/stores/authStore.svelte';
import { getDownloadAccessQuery } from '$lib/features/album/queries/DownloadAccessQuery.svelte';
import { createRemoveLibraryTrackMutation } from '$lib/features/library/queries/LibraryMutations.svelte';
import { toastStore } from '$lib/stores/toast';
import { isOthersHaveIt, isStaleRevision } from '$lib/api/errors';
import { getActiveRequestsQuery } from '$lib/features/requests/queries/RequestQueries.svelte';
import { createSwitchRequestedEditionMutation } from '$lib/features/library/queries/EditionQueries.svelte';
import type { EditionRequestPick } from '$lib/features/library/components/edition/editionSheetState.svelte';
import {
	getAlbumAboutQuery,
	getAlbumBasicQuery,
	getAlbumTracksQuery,
	getAlbumYouTubeLinkQuery,
	getAlbumYouTubeTrackLinksQuery,
	getMoreByArtistQuery,
	getSimilarAlbumsQuery
} from '$lib/features/album/queries/AlbumQueries.svelte';
import { AlbumQueryKeyFactory } from '$lib/features/album/queries/AlbumQueryKeyFactory';
import { createRefreshAlbumMutation } from '$lib/features/album/queries/AlbumMutations.svelte';
import {
	getLocalAlbumMatchQuery,
	getRemoteAlbumMatchQuery
} from '$lib/features/album/queries/albumMatch.svelte';
import { AlbumMatchKeyFactory } from '$lib/queries/featureKeys';
import { albumCopiesChanged, albumCopiesStale, applyEffectsIn } from '$lib/queries/effects';
import { setQueryDataWithPersister } from '$lib/queries/QueryClient';

/** An edition track row, with where the edition fetch is with it. */
export interface FetchedEditionRow extends EditionTrackRow {
	/** Set while a fetch that asked for the track runs, or after it failed. */
	fetchState: EditionFetchTrackState | null;
}

export interface SourceCallbacks {
	onPlayAll: () => void;
	onShuffle: () => void;
	/** The source's songs, for its queue items. */
	queueItems: () => QueueItem[];
	onAddAllToPlaylist: () => void;
}

/**
 * Build an `AlbumTracksInfo` view from a copy's own `EditionPlan` when that
 * copy's edition differs from the release group's default edition, avoiding any
 * extra MusicBrainz request.
 */
function tracksInfoFromEditionPlan(plan: EditionPlan): AlbumTracksInfo {
	const video = new Map(plan.edition.video_discs.map((disc) => [disc.disc_number, disc.format]));
	const tracks = plan.tracks.map((track) => ({
		disc_number: track.disc_number,
		position: track.position,
		title: track.title,
		length: track.length_ms ?? null,
		media_format:
			video.get(track.disc_number) ??
			plan.edition.formats[track.disc_number - 1] ??
			plan.edition.formats[0] ??
			null,
		recording_id: track.recording_mbid,
		release_track_id: track.release_track_mbid
	}));
	const lengths = tracks
		.map((track) => track.length)
		.filter((length): length is number => typeof length === 'number' && length > 0);
	return {
		tracks,
		total_tracks: plan.edition.track_count,
		video_discs: plan.edition.video_discs,
		total_length: lengths.length > 0 ? lengths.reduce((sum, len) => sum + len, 0) : null,
		selected_release_mbid: plan.release_mbid,
		label: plan.edition.label ?? null,
		country: plan.edition.country ?? null,
		barcode: plan.edition.barcode ?? null,
		pick_basis: 'owned'
	};
}

export function createAlbumPageState(
	albumIdGetter: () => string,
	selectedCopyIdGetter: () => string = () => ''
) {
	const client = useQueryClient();
	const userId = () => authStore.user?.id;
	const integrationStatus = useIntegrationStatus();
	const integrations = $derived(integrationStatus.current);
	let requesting = $state(false);
	let showDeleteModal = $state(false);
	let quota = $state<YouTubeQuotaStatus | null>(null);
	let playlistModalRef = $state<{ open: (tracks: QueueItem[]) => void } | null>(null);
	let externalRecheckTimers: ReturnType<typeof setTimeout>[] = [];
	// task ids we've watched go active this session, and the ones whose completion we've already
	// handled - so an already-finished download present on first load doesn't trigger a spurious refresh
	const seenActiveTaskIds = new SvelteSet<string>();
	const settledTaskIds = new SvelteSet<string>();

	const downloadClientConfigured = $derived(integrations.download_client);
	const requestedCopyId = $derived(selectedCopyIdGetter().trim());
	const targetLocalId = $derived(requestedCopyId || albumIdGetter());

	const basicQuery = getAlbumBasicQuery(userId, albumIdGetter);
	const album = $derived<AlbumBasicInfo | null>(basicQuery.data ?? null);
	const primaryError = $derived(basicQuery.error instanceof ApiError ? basicQuery.error : null);
	const error = $derived(basicQuery.isError && !album ? 'Error loading album' : null);
	const tracksQuery = getAlbumTracksQuery(userId, albumIdGetter);

	// The shelves and the about card sit below the fold: each reads once its
	// section has come near view, and again for each album it shows.
	let discoveryShownFor = $state<string | null>(null);
	let aboutShownFor = $state<string | null>(null);
	const showDiscovery = () => (discoveryShownFor = albumIdGetter());
	const showAbout = () => (aboutShownFor = albumIdGetter());

	// The shelves also wait for the tracklist, which the page shows first.
	const discoveryParams = () => ({
		albumId: albumIdGetter(),
		artistId: album?.artist_id ?? '',
		enabled: !tracksQuery.isPending && discoveryShownFor === albumIdGetter()
	});
	const moreByArtistQuery = getMoreByArtistQuery(userId, discoveryParams);
	const similarAlbumsQuery = getSimilarAlbumsQuery(userId, discoveryParams);
	const loadingDiscovery = $derived(
		!!album?.artist_id && (moreByArtistQuery.isPending || similarAlbumsQuery.isPending)
	);

	const aboutQuery = getAlbumAboutQuery(() =>
		aboutShownFor === albumIdGetter() ? albumIdGetter() : ''
	);

	// YouTube is read only while it is switched on.
	const youtubeAlbumId = () => (integrations.youtube ? albumIdGetter() : '');
	const youtubeLinkQuery = getAlbumYouTubeLinkQuery(youtubeAlbumId);
	const youtubeTrackLinksQuery = getAlbumYouTubeTrackLinksQuery(youtubeAlbumId);
	const trackLinks = $derived(youtubeTrackLinksQuery.data ?? []);

	// Jellyfin and the local library match on the id alone; Navidrome and Plex
	// also take the title and artist, so they wait for the header. When a
	// specific copy is selected (`?copy=`), local reads target that copy id.
	const localMatchQuery = getLocalAlbumMatchQuery(
		userId,
		() => targetLocalId,
		() => integrations.localfiles
	);
	const jellyfinMatchQuery = getRemoteAlbumMatchQuery(userId, () => ({
		source: 'jellyfin',
		mbid: albumIdGetter(),
		hints: {},
		enabled: integrations.jellyfin
	}));
	const namedHints = () => ({ title: album?.title, artist: album?.artist_name });
	const navidromeMatchQuery = getRemoteAlbumMatchQuery(userId, () => ({
		source: 'navidrome',
		mbid: albumIdGetter(),
		hints: namedHints(),
		enabled: integrations.navidrome && !!album
	}));
	const plexMatchQuery = getRemoteAlbumMatchQuery(userId, () => ({
		source: 'plex',
		mbid: albumIdGetter(),
		hints: namedHints(),
		enabled: integrations.plex && !!album
	}));
	const localMatch = $derived<LocalAlbumMatch | null>(localMatchQuery.data ?? null);
	// The download buttons follow the admin's "Library downloads" setting.
	const downloadAccessQuery = getDownloadAccessQuery(userId);
	const downloadAllowed = $derived(downloadAccessQuery.data?.allowed === true);
	const jellyfinMatch = $derived(jellyfinMatchQuery.data ?? null);
	const navidromeMatch = $derived(navidromeMatchQuery.data ?? null);
	const plexMatch = $derived(plexMatchQuery.data ?? null);

	const refresh = createRefreshAlbumMutation();

	// shared TanStack query so tag-edit/rescan mutations that invalidate album(mbid) refresh this overlay in place
	const libraryStatusQuery = getLibraryAlbumStatusQuery(() => targetLocalId);
	const libraryStatus = $derived<LibraryAlbumStatus | null>(libraryStatusQuery.data ?? null);

	const downloadsQuery = getAlbumDownloadsQuery(albumIdGetter, () => downloadClientConfigured);
	const albumDownloadTasks = $derived(downloadsQuery.data?.items ?? []);
	// what the header strip shows: any in-flight task (prefer a live downloading/processing one),
	// else the most recent attempt only if it's actionable (failed/partial -> retry). completed,
	// cancelled and settled (an upgrade that found nothing better) show nothing - the In-Library
	// badge takes over and we don't nag on old cancellations.
	const headerDownloadTask = $derived.by<DownloadTask | null>(() => {
		if (albumDownloadTasks.length === 0) return null;
		const inflight = albumDownloadTasks.filter((t) => isActiveDownloadStatus(t.status));
		if (inflight.length > 0) {
			const live = inflight.filter((t) => t.status === 'downloading' || t.status === 'processing');
			const pool = live.length > 0 ? live : inflight;
			return pool.reduce((best, t) => (t.created_at > best.created_at ? t : best), pool[0]);
		}
		const latest = albumDownloadTasks.reduce((best, t) =>
			t.created_at > best.created_at ? t : best
		);
		if (latest.reason?.kind === 'settled') return null;
		return latest.status === 'failed' || latest.status === 'partial' ? latest : null;
	});
	// per-recording active task for the track rows (most recent active wins)
	const trackDownloadTasks = $derived.by(() => {
		const m = new SvelteMap<string, DownloadTask>();
		for (const t of albumDownloadTasks) {
			if (!t.recording_mbid || !isActiveDownloadStatus(t.status)) continue;
			const existing = m.get(t.recording_mbid);
			if (!existing || t.created_at > existing.created_at) m.set(t.recording_mbid, t);
		}
		return m;
	});

	// when a task we watched go active later settles (completed/partial), refresh library status +
	// source matches once so the In-Library count and play bars update without a manual refresh
	$effect(() => {
		const tasks = albumDownloadTasks;
		untrack(() => {
			for (const t of tasks) {
				if (isActiveDownloadStatus(t.status)) {
					seenActiveTaskIds.add(t.id);
				} else if (
					(t.status === 'completed' || t.status === 'partial') &&
					seenActiveTaskIds.has(t.id) &&
					!settledTaskIds.has(t.id)
				) {
					settledTaskIds.add(t.id);
					// a fully-completed album flips to In-Library instantly (cover/card
					// badges read libraryStore, not TanStack); a partial leaves it to the
					// refetch so missing-track rows still render
					if (t.status === 'completed' && album?.musicbrainz_id) {
						libraryStore.addMbid(album.musicbrainz_id);
					}
					onDownloadSettled();
				}
			}
		});
	});

	const trackLinkMap = $derived.by(
		() => new SvelteMap(trackLinks.map((tl) => [getDiscTrackKey(tl), tl]))
	);
	const jellyfinTracks = $derived([...(jellyfinMatch?.tracks ?? [])].sort(compareDiscTrack));
	const navidromeTracks = $derived([...(navidromeMatch?.tracks ?? [])].sort(compareDiscTrack));
	const plexTracks = $derived([...(plexMatch?.tracks ?? [])].sort(compareDiscTrack));
	const jellyfinTrackMap = $derived(buildSortedTrackMap(jellyfinMatch?.tracks ?? []));
	const navidromeTrackMap = $derived(buildSortedTrackMap(navidromeMatch?.tracks ?? []));
	const plexTrackMap = $derived(buildSortedTrackMap(plexMatch?.tracks ?? []));
	const inLibrary = $derived(
		libraryStatus?.in_library ??
			(libraryStore.isInLibrary(album?.musicbrainz_id) || album?.in_library || false)
	);
	const isRequested = $derived(
		!!(album && !inLibrary && (album.requested || libraryStore.isRequested(album.musicbrainz_id)))
	);
	const libraryTracksByRecording = $derived.by(() => {
		const m = new SvelteMap<string, LibraryStatusTrack>();
		for (const t of libraryStatus?.tracks ?? []) {
			if (t.recording_mbid) m.set(t.recording_mbid, t);
		}
		return m;
	});
	// positional fallback (disc:track): downloaded files often lack a recording MBID, and the same song has different recording MBIDs across releases, so MBID-only matching misses in-library tracks
	const libraryTracksByPosition = $derived.by(() => {
		const m = new SvelteMap<string, LibraryStatusTrack>();
		for (const t of libraryStatus?.tracks ?? []) {
			m.set(getDiscTrackKey({ disc_number: t.disc_number, track_number: t.track_number }), t);
		}
		return m;
	});
	// tracks this album downloaded but couldn't auto-verify (held for "import anyway"),
	// keyed both ways so a track row can find its held candidate the same way owned files match;
	// asked whether or not a download source is on, as held files outlast one
	const heldQuery = getHeldEntriesQuery(
		() => ({ releaseGroupMbid: albumIdGetter(), all: authStore.isAdmin }),
		() => !!albumIdGetter()
	);
	const heldFiles = $derived(
		(heldQuery.data?.entries ?? []).flatMap((entry) =>
			entry.files.map((file): HeldFileInEntry => ({ entry, file }))
		)
	);
	const headerHeldFiles = $derived.by(() => {
		if (!headerDownloadTask) return [];
		return heldFiles
			.filter((held) => held.file.source_task_id === headerDownloadTask?.id)
			.map((held) => held.file);
	});
	const heldByRecording = $derived.by(() => {
		const m = new SvelteMap<string, HeldFileInEntry>();
		for (const held of heldFiles) {
			if (held.file.recording_mbid) m.set(held.file.recording_mbid, held);
		}
		return m;
	});
	const heldByPosition = $derived.by(() => {
		const m = new SvelteMap<string, HeldFileInEntry>();
		for (const held of heldFiles) {
			m.set(
				getDiscTrackKey({
					disc_number: held.file.disc_number,
					track_number: held.file.track_number
				}),
				held
			);
		}
		return m;
	});
	// A held file resolving (import or discard) shrinks the held set. Refetch
	// library status + source matches so a newly-owned track's play button appears in place,
	// without a manual refresh (mirrors the settled-download effect above).
	let lastHeldItemCount = -1;
	$effect(() => {
		const count = heldFiles.length;
		untrack(() => {
			if (lastHeldItemCount !== -1 && count < lastHeldItemCount) {
				void libraryStatusQuery.refetch();
				refreshSourcesAfterDownload();
			}
			lastHeldItemCount = count;
		});
	});

	const libraryInLibrary = $derived(libraryStatus?.in_library ?? false);
	const libraryTrackCount = $derived(libraryStatus?.track_count ?? 0);
	// any held track below the quality cutoff -> the header's curator "Upgrade quality" affordance
	const libraryBelowCutoff = $derived((libraryStatus?.tracks ?? []).some((t) => t.below_cutoff));

	// The local album that holds this release group, and its current edition's
	// plan: the same reads, under the same keys, as the edition plate, so the
	// track rows, the counts and the plate never disagree. A removed copy is
	// no copy here: its empty edition reads would fail and only its Put back
	// and history stay on its page.
	const localAlbumId = $derived(
		libraryInLibrary && libraryStatus?.album_id && libraryStatus.album_id !== albumIdGetter()
			? libraryStatus.album_id
			: ''
	);
	const editionStatusQuery = getAlbumEditionStatusQuery(userId, () => localAlbumId);
	const editionPlanQuery = getEditionPlanQuery(
		userId,
		() => localAlbumId,
		() => null,
		() =>
			editionStatusQuery.data?.album_id === localAlbumId &&
			editionStatusQuery.data.edition_kind === 'release'
	);
	const editionPlan = $derived(
		localAlbumId && editionPlanQuery.data?.album_id === localAlbumId ? editionPlanQuery.data : null
	);
	// When the selected copy holds a different edition than the release group's
	// default tracklist, build `tracksInfo` from its already-loaded edition plan
	// so the tracklist, counts and header facts match that copy with zero extra
	// MusicBrainz requests.
	const tracksInfo = $derived.by<AlbumTracksInfo | null>(() => {
		const base = tracksQuery.data ?? null;
		if (
			editionPlan &&
			editionPlan.tracks.length > 0 &&
			editionPlan.release_mbid !== base?.selected_release_mbid
		) {
			return tracksInfoFromEditionPlan(editionPlan);
		}
		return base;
	});
	// Whether `tracksInfo` is the tracklist the page will keep: the default
	// tracklist has settled, and so has the held copy's edition plan when the
	// copy holds an edition. Reads keyed on the tracklist wait for it, so
	// they never go out for the default edition first.
	const tracksSettled = $derived.by(() => {
		if (tracksQuery.isPending || libraryStatusQuery.isPending) return false;
		if (!localAlbumId) return true;
		if (editionStatusQuery.data?.album_id !== localAlbumId) return editionStatusQuery.isError;
		if (editionStatusQuery.data.edition_kind !== 'release') return true;
		return editionPlanQuery.data?.album_id === localAlbumId || editionPlanQuery.isError;
	});
	const tracksError = $derived(tracksQuery.isError && !tracksInfo);
	const renderedTrackSections = $derived(
		tracksInfo ? buildRenderedTrackSections(tracksInfo.tracks) : []
	);
	const libraryTracksById = $derived(
		new SvelteMap((libraryStatus?.tracks ?? []).map((track) => [track.id, track]))
	);
	// The edition's tracks a fetch asked for, while it runs or after it
	// failed: their rows say fetching, failed or held instead of missing.
	const editionFetchQuery = getEditionFetchQuery(
		userId,
		() => editionPlan?.release_group_mbid ?? '',
		() => localAlbumId,
		() => authStore.isTrusted
	);
	const fetchStates = $derived.by(() => {
		const edition = editionFetchQuery.data?.latest;
		if (!edition || !editionPlan || edition.release_mbid !== editionPlan.release_mbid) return null;
		if (!editionFetchLive(edition) && edition.state !== 'failed') return null;
		return new SvelteMap(
			edition.tracks.map((track) => [
				getDiscTrackKey({ disc_number: track.disc, position: track.position }),
				track.state
			])
		);
	});
	// The rows follow the plan only while the page lists the same edition.
	const editionRows = $derived.by((): Map<string, FetchedEditionRow> | null => {
		if (!editionPlan || editionPlan.release_mbid !== tracksInfo?.selected_release_mbid) return null;
		const rows = new SvelteMap<string, FetchedEditionRow>();
		for (const [key, row] of editionTrackRows(editionPlan, libraryTracksById)) {
			rows.set(key, { ...row, fetchState: fetchStates?.get(key) ?? null });
		}
		return rows;
	});
	// While the rows follow the plan, the local files are numbered by the
	// edition track each sits on, not by their tags, and a file the plan does
	// not place takes no row. Removal by id and the album download keep the
	// full list from localMatch.
	const localOnEdition = $derived(
		editionPlan && editionRows
			? placeOnEdition(editionPlan, localMatch?.tracks ?? [])
			: (localMatch?.tracks ?? [])
	);
	const localTracks = $derived([...localOnEdition].sort(compareDiscTrack));
	const localTrackMap = $derived(buildSortedTrackMap(localOnEdition));
	const editionCounts = $derived(
		editionPlan ? { kept: editionPlan.kept_count, total: editionPlan.edition.track_count } : null
	);
	const libraryUnmatchedFiles = $derived(
		editionPlan ? unmatchedFiles(editionPlan, libraryTracksById) : []
	);

	function clearExternalRecheck() {
		for (const t of externalRecheckTimers) clearTimeout(t);
		externalRecheckTimers = [];
	}

	function refreshSourcesAfterDownload(): void {
		const albumId = albumIdGetter();
		if (!albumId) return;
		void applyEffectsIn(client, [albumCopiesChanged(userId(), albumId)]);
	}

	// external servers (Jellyfin/Navidrome/Plex) index newly-imported files on their own schedule, so
	// re-check a couple of times after a download lands, then stop. Local Files is the native library
	// and is already fresh from the immediate refresh.
	function scheduleExternalSourceRecheck(): void {
		clearExternalRecheck();
		if (!integrations.jellyfin && !integrations.navidrome && !integrations.plex) return;
		for (const delay of [20_000, 50_000]) {
			externalRecheckTimers.push(setTimeout(() => refreshSourcesAfterDownload(), delay));
		}
	}

	function onDownloadSettled(): void {
		void libraryStatusQuery.refetch();
		refreshSourcesAfterDownload();
		scheduleExternalSourceRecheck();
	}

	async function refreshAll(): Promise<void> {
		const albumId = albumIdGetter();
		if (!albumId || refresh.isPending) return;
		await refresh.mutateAsync({ userId: userId(), albumId }).catch(() => undefined);
	}

	function setAlbum(next: AlbumBasicInfo): void {
		void setQueryDataWithPersister(
			AlbumQueryKeyFactory.basic(userId(), albumIdGetter()),
			next,
			undefined,
			client
		);
	}

	function handleDeleted(): void {
		showDeleteModal = false;
		if (album && !requestedCopyId) setAlbum({ ...album, in_library: false, requested: false });
		const localKey = AlbumMatchKeyFactory.local(userId(), targetLocalId);
		void setQueryDataWithPersister<LocalAlbumMatch>(
			localKey,
			{ found: false, musicbrainz_id: targetLocalId, tracks: [], total_size_bytes: 0 },
			undefined,
			client
		);
		toastStore.show({ message: 'Removed from Library', type: 'success' });
	}

	// A new album starts with a clean slate of page-only state.
	$effect(() => {
		const albumId = albumIdGetter();
		if (!albumId) return;
		untrack(() => {
			pickedRelease = null;
			quota = null;
			clearExternalRecheck();
			seenActiveTaskIds.clear();
			settledTaskIds.clear();
			lastHeldItemCount = -1;
		});
		return clearExternalRecheck;
	});

	// The edition a request gets on an album the library does not hold
	// (curators): their pick, else the catalog's; once requested, the live
	// request's, which a pick switches until its download starts. Only a
	// pick holds the request to its edition.
	let pickedRelease = $state<string | null>(null);
	const activeRequestsQuery = getActiveRequestsQuery(() => isRequested && authStore.isTrusted);
	const liveRequest = $derived(
		activeRequestsQuery.data?.items.find(
			(item) =>
				item.request_kind === 'album' && item.musicbrainz_id === album?.musicbrainz_id.toLowerCase()
		) ?? null
	);
	const switchEdition = createSwitchRequestedEditionMutation();
	function clearEditionPin(): void {
		if (!isRequested) pickedRelease = null;
	}
	const editionPick = $derived.by((): EditionRequestPick | null => {
		if (!album || inLibrary || libraryInLibrary || !authStore.isTrusted) return null;
		if (isRequested && !liveRequest) return null;
		const current = album;
		return {
			release: liveRequest
				? (liveRequest.release_mbid ?? tracksInfo?.selected_release_mbid ?? null)
				: (pickedRelease ?? tracksInfo?.selected_release_mbid ?? null),
			picked: liveRequest ? liveRequest.release_mbid != null : pickedRelease != null,
			requested: isRequested,
			locked: Boolean(liveRequest?.task_id),
			albumTitle: current.title,
			pick: async (release) => {
				if (!isRequested) {
					pickedRelease = release;
					return;
				}
				const answer = await switchEdition.mutateAsync({
					group: current.musicbrainz_id,
					release,
					artistName: current.artist_name ?? null,
					albumTitle: current.title
				});
				toastStore.show({
					message: answer.message,
					type: answer.status === 'downloading' ? 'info' : 'success'
				});
			},
			clear: !isRequested ? clearEditionPin : undefined
		};
	});

	const eventHandlers = createEventHandlers({
		getAlbum: () => album,
		setAlbum,
		// Only a pick is sent: the edition the page shows is the server's
		// preference, which it fills in itself.
		getSelectedRelease: () => pickedRelease,
		setTrackLinks: (tl) =>
			void setQueryDataWithPersister<YouTubeTrackLink[]>(
				AlbumQueryKeyFactory.youtubeTrackLinks(albumIdGetter()),
				tl,
				undefined,
				client
			),
		getTrackLinks: () => trackLinks,
		setAlbumLink: (l) =>
			void setQueryDataWithPersister<YouTubeLink | null>(
				AlbumQueryKeyFactory.youtubeLink(albumIdGetter()),
				l,
				undefined,
				client
			),
		setQuota: (q) => (quota = q),
		setRequesting: (v) => (requesting = v),
		getRequesting: () => requesting,
		setShowDeleteModal: (v) => (showDeleteModal = v),
		onRequestSuccess: () => {
			// the sources' copies are read again on the next visit
			void applyEffectsIn(client, [albumCopiesStale(userId(), albumIdGetter())]).catch(
				() => undefined
			);
			// pick up the freshly-created download task so the header strip + polling kick in
			void downloadsQuery.refetch();
		}
	});

	function retryTracks(): void {
		void tracksQuery.refetch();
	}

	// Playback follows the edition plan: a file it does not keep (a duplicate,
	// another version, an extra) plays individually from its own section, and
	// while the rows follow the plan the files carry the edition's numbering.
	// With no plan, or a plan that keeps nothing, every held file plays.
	const localPlayable = $derived.by(() => {
		// Waiting for approval, or theirs only to ask for: nothing plays yet.
		if (!mayPlay(libraryStatus?.place)) return null;
		if (localMatch && editionRows && localOnEdition.length > 0) {
			return { ...localMatch, tracks: localOnEdition };
		}
		const kept = new SvelteSet(
			editionPlan?.files.filter((file) => file.fate === 'keep').map((file) => file.local_track_id)
		);
		if (!localMatch || kept.size === 0) return localMatch;
		return {
			...localMatch,
			tracks: localMatch.tracks.filter((t) => kept.has(String(t.track_file_id)))
		};
	});
	// Of an album of theirs, the songs they have.
	const localMatchForPlayback = $derived(
		localPlayable && { ...localPlayable, tracks: songsToPlay(localPlayable.tracks) }
	);
	const localTracksForPlayback = $derived(localMatchForPlayback?.tracks ?? []);

	const tracksGetters = {
		jellyfin: () => jellyfinTracks,
		local: () => localTracksForPlayback,
		navidrome: () => navidromeTracks,
		plex: () => plexTracks
	};
	const albumGetter = () => album;
	const playlistRefGetter = () => playlistModalRef;

	function playSourceTrack(
		source: 'jellyfin' | 'local' | 'navidrome' | 'plex',
		trackPosition: number,
		discNumber: number,
		title: string
	): void {
		if (!album) return;
		const pressed = localPlayable?.tracks.find(
			(track) =>
				track.track_number === trackPosition &&
				normalizeDiscNumber(track.disc_number) === discNumber
		);
		playSourceTrackImpl(
			source,
			trackPosition,
			discNumber,
			title,
			album,
			jellyfinMatch,
			localPlayable && { ...localPlayable, tracks: songsToPlay(localPlayable.tracks, pressed) },
			navidromeMatch,
			plexMatch,
			tracksInfo?.tracks ?? []
		);
	}

	function getTrackContextMenuItems(
		track: { position: number; disc_number?: number | null; title: string },
		resolvedLocal: LocalTrackInfo | null,
		resolvedJellyfin: RemoteTrack | null,
		resolvedNavidrome: RemoteTrack | null = null,
		resolvedPlex: RemoteTrack | null = null,
		onShare?: () => void,
		onFindCopies?: () => void,
		placeItems?: MenuItem[]
	): MenuItem[] {
		if (!album) return [];
		return getTrackContextMenuItemsImpl(
			track,
			album,
			resolvedLocal,
			resolvedJellyfin,
			resolvedNavidrome,
			resolvedPlex,
			playlistModalRef,
			downloadAllowed,
			authStore.isTrusted
				? (fileId: string) => openRemoveFileDialog(fileId, track.title)
				: undefined,
			onShare,
			onFindCopies,
			integrations.sound_analysis,
			placeItems
		);
	}

	const removeTrack = createRemoveLibraryTrackMutation();
	let removeFileTarget = $state<{
		fileId: string;
		revision: number;
		albumMbid: string;
		albumCacheId: string;
		title: string;
	} | null>(null);
	let removeFileError = $state<string | null>(null);
	// Someone else has the song: an admin's next Remove takes it from everyone.
	let removeFileForEveryone = $state(false);

	// A route change must not leave the old dialog (and its stale ids) on screen.
	$effect(() => {
		const activeAlbumId = albumIdGetter();
		if (removeFileTarget && removeFileTarget.albumCacheId !== activeAlbumId) {
			removeFileTarget = null;
			removeFileError = null;
			removeFileForEveryone = false;
		}
	});

	function openRemoveFileDialog(fileId: string, title: string): void {
		const albumMbid = album?.musicbrainz_id ?? '';
		const albumCacheId = albumIdGetter();
		const revision = localMatch?.tracks.find((t) => t.track_file_id === fileId)?.row_revision;
		if (!albumMbid || !fileId || !albumCacheId || revision === undefined) return;
		removeFileError = null;
		removeFileForEveryone = false;
		removeFileTarget = { fileId, revision, albumMbid, albumCacheId, title };
	}

	function closeRemoveFileDialog(): void {
		if (removeTrack.isPending) return;
		removeFileTarget = null;
		removeFileError = null;
	}

	function confirmRemoveFile(): void {
		const target = removeFileTarget;
		if (!target || removeTrack.isPending) return;
		removeTrack.mutate(
			{
				fileId: target.fileId,
				expectedRevision: target.revision,
				albumMbid: target.albumMbid,
				forEveryone: removeFileForEveryone
			},
			{
				onSuccess: () => {
					removeFileTarget = null;
					removeFileError = null;
					toastStore.show({ message: 'File removed', type: 'success' });
				},
				onError: (error) => {
					if (isStaleRevision(error)) {
						// The list refreshes; removing again reads the new revision.
						removeFileTarget = null;
						removeFileError = null;
						toastStore.show({ message: error.message, type: 'error' });
						return;
					}
					if (isOthersHaveIt(error)) {
						removeFileForEveryone = authStore.isAdmin;
						removeFileError = authStore.isAdmin ? FOR_EVERYONE : error.message;
						return;
					}
					removeFileError = "Couldn't remove this file";
					toastStore.show({ message: "Couldn't remove this file", type: 'error' });
				}
			}
		);
	}

	const localDownloadCallback = $derived<{ callback: (() => void) | undefined }>({
		callback: buildLocalAlbumDownloadCallback(localMatch?.musicbrainz_id, downloadAllowed)
	});

	const jellyfinCallbacks: SourceCallbacks = buildSourceCallbacks(
		() => jellyfinMatch,
		launchRemotePlayback,
		'jellyfin',
		albumGetter,
		tracksGetters,
		() => tracksInfo?.tracks ?? [],
		playlistRefGetter
	);
	const localCallbacks: SourceCallbacks = buildSourceCallbacks(
		() => localMatchForPlayback,
		launchLocalPlayback,
		'local',
		albumGetter,
		tracksGetters,
		() => tracksInfo?.tracks ?? [],
		playlistRefGetter
	);
	const navidromeCallbacks: SourceCallbacks = buildSourceCallbacks(
		() => navidromeMatch,
		launchRemotePlayback,
		'navidrome',
		albumGetter,
		tracksGetters,
		() => tracksInfo?.tracks ?? [],
		playlistRefGetter
	);
	const plexCallbacks: SourceCallbacks = buildSourceCallbacks(
		() => plexMatch,
		launchRemotePlayback,
		'plex',
		albumGetter,
		tracksGetters,
		() => tracksInfo?.tracks ?? [],
		playlistRefGetter
	);

	return {
		get album() {
			return album;
		},
		get tracksInfo() {
			return tracksInfo;
		},
		get error() {
			return error;
		},
		get primaryError() {
			return primaryError;
		},
		get loadingBasic() {
			return basicQuery.isPending;
		},
		get tracksSettled() {
			return tracksSettled;
		},
		get loadingTracks() {
			return tracksQuery.isPending;
		},
		get tracksError() {
			return tracksError;
		},
		get requesting() {
			return requesting;
		},
		get showDeleteModal() {
			return showDeleteModal;
		},
		set showDeleteModal(v: boolean) {
			showDeleteModal = v;
		},
		get removeFileTarget() {
			return removeFileTarget;
		},
		get removeFilePending() {
			return removeTrack.isPending;
		},
		get removeFileError() {
			return removeFileError;
		},
		get removeFileForEveryone() {
			return removeFileForEveryone;
		},
		openRemoveFileDialog,
		closeRemoveFileDialog,
		confirmRemoveFile,
		get moreByArtist() {
			return moreByArtistQuery.data ?? null;
		},
		get similarAlbums() {
			return similarAlbumsQuery.data ?? null;
		},
		get loadingDiscovery() {
			return loadingDiscovery;
		},
		get trackLinks() {
			return trackLinks;
		},
		get albumLink() {
			return youtubeLinkQuery.data ?? null;
		},
		get quota() {
			return quota;
		},
		get jellyfinMatch() {
			return jellyfinMatch;
		},
		get localMatch() {
			return localMatch;
		},
		get navidromeMatch() {
			return navidromeMatch;
		},
		get plexMatch() {
			return plexMatch;
		},
		get loadingJellyfin() {
			return jellyfinMatchQuery.isLoading;
		},
		get loadingLocal() {
			return localMatchQuery.isLoading;
		},
		get loadingNavidrome() {
			return navidromeMatchQuery.isLoading;
		},
		get loadingPlex() {
			return plexMatchQuery.isLoading;
		},
		get albumAbout() {
			return aboutQuery.data ?? null;
		},
		get loadingAbout() {
			return aboutQuery.isPending;
		},
		showDiscovery,
		showAbout,
		get renderedTrackSections() {
			return renderedTrackSections;
		},
		get trackLinkMap() {
			return trackLinkMap;
		},
		get jellyfinTracks() {
			return jellyfinTracks;
		},
		get localTracks() {
			return localTracks;
		},
		get navidromeTracks() {
			return navidromeTracks;
		},
		get plexTracks() {
			return plexTracks;
		},
		get jellyfinTrackMap() {
			return jellyfinTrackMap;
		},
		get localTrackMap() {
			return localTrackMap;
		},
		get navidromeTrackMap() {
			return navidromeTrackMap;
		},
		get plexTrackMap() {
			return plexTrackMap;
		},
		get inLibrary() {
			return inLibrary;
		},
		get isRequested() {
			return isRequested;
		},
		get editionPick() {
			return editionPick;
		},
		get libraryStatus() {
			return libraryStatus;
		},
		get libraryTracksByRecording() {
			return libraryTracksByRecording;
		},
		get libraryTracksByPosition() {
			return libraryTracksByPosition;
		},
		get heldByRecording() {
			return heldByRecording;
		},
		get heldByPosition() {
			return heldByPosition;
		},
		get libraryInLibrary() {
			return libraryInLibrary;
		},
		get libraryTrackCount() {
			return libraryTrackCount;
		},
		get downloadAllowed() {
			return downloadAllowed;
		},
		get libraryBelowCutoff() {
			return libraryBelowCutoff;
		},
		get localMatchForPlayback() {
			return localMatchForPlayback;
		},
		get localAlbumId() {
			return localAlbumId;
		},
		get editionRows() {
			return editionRows;
		},
		get editionStatus() {
			return editionStatusQuery.data?.album_id === localAlbumId ? editionStatusQuery.data : null;
		},
		get editionCounts() {
			return editionCounts;
		},
		get libraryUnmatchedFiles() {
			return libraryUnmatchedFiles;
		},
		get refreshing() {
			return refresh.isPending;
		},
		get headerDownloadTask() {
			return headerDownloadTask;
		},
		get headerHeldFiles() {
			return headerHeldFiles;
		},
		get trackDownloadTasks() {
			return trackDownloadTasks;
		},
		get playlistModalRef() {
			return playlistModalRef;
		},
		set playlistModalRef(v) {
			playlistModalRef = v;
		},
		jellyfinCallbacks,
		localCallbacks,
		get localDownloadCallback() {
			return localDownloadCallback;
		},
		navidromeCallbacks,
		plexCallbacks,
		...eventHandlers,
		retryTracks,
		refreshAll,
		handleDeleted,
		playSourceTrack,
		getTrackContextMenuItems
	};
}
