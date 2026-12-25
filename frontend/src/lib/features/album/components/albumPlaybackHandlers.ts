import { v3 } from '$lib/api/v3/endpoint';
import type {
	AlbumBasicInfo,
	LocalAlbumMatch,
	LocalTrackInfo,
	Track
} from '$lib/features/album/queries/types';
import type { RemoteMatch, RemoteTrack } from '$lib/features/remote-library/queries/types';
import type { QueueItem, PlaybackMeta } from '$lib/features/player/playback/types';
import type { TrackMeta, TrackSourceData } from '$lib/features/player/playback/queueHelpers';
import {
	buildQueueItem,
	buildRemoteQueueItems,
	buildQueueItemsFromLocal,
	compareDiscTrack,
	getDiscTrackKey,
	normalizeDiscNumber
} from '$lib/features/player/playback/queueHelpers';
import { getCoverUrl } from '$lib/utils/errorHandling';
import { isValidMbid } from '$lib/utils/formatting';
import { launchRemotePlayback } from '$lib/features/player/playback/launchRemotePlayback';
import { launchLocalPlayback } from '$lib/features/player/playback/launchLocalPlayback';
import { queueMenuItems } from '$lib/features/player/state/queueMenu';
import type { MenuItem } from '$lib/ui/ContextMenu.svelte';
import { ListMusic, Download, Layers, Link, Radio, Trash2 } from 'lucide-svelte';
import { startRadio } from '$lib/features/player/playback/launchRadio';
import { soundTrackMenuItems } from '$lib/features/sound/state/soundMenu';
import {
	downloadAlbumArchive,
	downloadTrackFile
} from '$lib/features/album/components/downloadActions';
import type { SourceCallbacks } from '../state/albumPageState.svelte';

function getPlaybackMeta(album: AlbumBasicInfo): PlaybackMeta {
	return {
		albumId: album.musicbrainz_id,
		albumName: album.title,
		artistName: album.artist_name,
		coverUrl: getCoverUrl(album.cover_url ?? null, album.musicbrainz_id),
		artistId: album.artist_id
	};
}

function getTrackMeta(album: AlbumBasicInfo): TrackMeta {
	return {
		albumId: album.musicbrainz_id,
		albumName: album.title,
		artistName: album.artist_name,
		coverUrl: album.cover_url ?? null,
		artistId: album.artist_id
	};
}

type SourceTrack = {
	track_number?: number | null;
	disc_number?: number | null;
	title: string;
};

function withCanonicalTrackTitles<T extends SourceTrack>(
	tracks: T[],
	canonicalTracks: Track[]
): T[] {
	if (canonicalTracks.length === 0) return tracks;

	const titlesByPosition = new Map(
		canonicalTracks.map((track) => [getDiscTrackKey(track), track.title] as const)
	);
	const sourceKeys = tracks
		.filter(
			(track) => Number.isFinite(Number(track.track_number)) && Number(track.track_number) > 0
		)
		.map((track) => getDiscTrackKey(track));
	const numberingIsUnusable =
		sourceKeys.length < tracks.length || new Set(sourceKeys).size < sourceKeys.length;
	const orderedCanonicalTracks = [...canonicalTracks].sort(compareDiscTrack);

	return tracks.map((track, index) => {
		const canonicalTitle =
			titlesByPosition.get(getDiscTrackKey(track)) ??
			(numberingIsUnusable ? orderedCanonicalTracks[index]?.title : undefined);
		return canonicalTitle && canonicalTitle !== track.title
			? { ...track, title: canonicalTitle }
			: track;
	});
}

function playSource<T extends SourceTrack>(
	match: { tracks: T[] } | null,
	launcher: (tracks: T[], startIndex: number, shuffle: boolean, meta: PlaybackMeta) => void,
	album: AlbumBasicInfo,
	canonicalTracks: Track[],
	opts: {
		startTrack?: number;
		startDisc?: number;
		startTitle?: string;
		shuffle?: boolean;
	} = {}
): void {
	if (!match?.tracks.length) return;
	const orderedTracks = withCanonicalTrackTitles(
		[...match.tracks].sort(compareDiscTrack),
		canonicalTracks
	);
	let idx = 0;
	if (opts.startTrack !== undefined) {
		idx = orderedTracks.findIndex(
			(t) =>
				t.track_number === opts.startTrack &&
				normalizeDiscNumber(t.disc_number) === normalizeDiscNumber(opts.startDisc)
		);
		if (idx === -1 && opts.startTitle) {
			const lower = opts.startTitle.toLowerCase();
			const titleMatcher = (t: T) => {
				const tLower = t.title.toLowerCase();
				return tLower === lower || tLower.includes(lower) || lower.includes(tLower);
			};
			if (opts.startDisc !== undefined) {
				const targetDisc = normalizeDiscNumber(opts.startDisc);
				idx = orderedTracks.findIndex(
					(t) => normalizeDiscNumber(t.disc_number) === targetDisc && titleMatcher(t)
				);
			}
			if (idx === -1) idx = orderedTracks.findIndex(titleMatcher);
		}
		if (idx === -1) return;
	}
	launcher(orderedTracks, idx, opts.shuffle ?? false, getPlaybackMeta(album));
}

export function playSourceTrack(
	source: 'jellyfin' | 'local' | 'navidrome' | 'plex',
	trackPosition: number,
	discNumber: number,
	title: string,
	album: AlbumBasicInfo,
	jellyfinMatch: RemoteMatch | null,
	localMatch: LocalAlbumMatch | null,
	navidromeMatch: RemoteMatch | null,
	plexMatch: RemoteMatch | null,
	canonicalTracks: Track[]
): void {
	const opts = { startTrack: trackPosition, startDisc: discNumber, startTitle: title };
	if (source === 'jellyfin')
		playSource(jellyfinMatch, launchRemotePlayback, album, canonicalTracks, opts);
	else if (source === 'local')
		playSource(localMatch, launchLocalPlayback, album, canonicalTracks, opts);
	else if (source === 'plex')
		playSource(plexMatch, launchRemotePlayback, album, canonicalTracks, opts);
	else playSource(navidromeMatch, launchRemotePlayback, album, canonicalTracks, opts);
}

function buildTrackQueueItem(
	track: { position: number; disc_number?: number | null; title: string },
	album: AlbumBasicInfo,
	resolvedLocal: LocalTrackInfo | null,
	resolvedJellyfin: RemoteTrack | null,
	resolvedNavidrome: RemoteTrack | null = null,
	resolvedPlex: RemoteTrack | null = null
): QueueItem | null {
	const sourceData: TrackSourceData = {
		trackPosition: track.position,
		discNumber: normalizeDiscNumber(track.disc_number),
		trackTitle: track.title,
		trackLength:
			resolvedLocal?.duration_seconds ??
			resolvedNavidrome?.duration_secs ??
			resolvedJellyfin?.duration_secs ??
			resolvedPlex?.duration_secs ??
			undefined,
		localTrack: resolvedLocal,
		navidromeTrack: resolvedNavidrome,
		jellyfinTrack: resolvedJellyfin,
		plexTrack: resolvedPlex
	};
	return buildQueueItem(getTrackMeta(album), sourceData);
}

export function getTrackContextMenuItems(
	track: { position: number; disc_number?: number | null; title: string },
	album: AlbumBasicInfo,
	resolvedLocal: LocalTrackInfo | null,
	resolvedJellyfin: RemoteTrack | null,
	resolvedNavidrome: RemoteTrack | null,
	resolvedPlex: RemoteTrack | null,
	playlistModalRef: { open: (tracks: QueueItem[]) => void } | null,
	showDownload: boolean = true,
	onRemoveLocalFile?: (fileId: string) => void,
	onShare?: () => void,
	onFindCopies?: () => void,
	soundAnalysisEnabled?: boolean,
	placeItems: MenuItem[] = []
): MenuItem[] {
	const queueItem = buildTrackQueueItem(
		track,
		album,
		resolvedLocal,
		resolvedJellyfin,
		resolvedNavidrome,
		resolvedPlex
	);
	const hasSource = queueItem !== null;
	const items: MenuItem[] = [
		...queueMenuItems(() => (queueItem ? [queueItem] : []), {
			disabled: !hasSource,
			library: resolvedLocal !== null
		}),
		{
			label: 'Add to Playlist',
			icon: ListMusic,
			onclick: () => {
				if (queueItem) playlistModalRef?.open([queueItem]);
			},
			disabled: !hasSource
		}
	];
	if (resolvedLocal) {
		items.push({
			label: 'Start radio',
			icon: Radio,
			onclick: () => void startRadio({ seed_type: 'track', seed_id: resolvedLocal.track_file_id })
		});
		const localAlbumId = resolvedLocal.album_id?.trim() ?? '';
		const releaseGroupMbid =
			!localAlbumId && isValidMbid(album.musicbrainz_id) ? album.musicbrainz_id : null;
		const coverUrl = !localAlbumId
			? (resolvedLocal.cover_url ?? (releaseGroupMbid ? null : (album.cover_url ?? null)))
			: null;
		items.push(
			...soundTrackMenuItems(resolvedLocal.track_file_id, soundAnalysisEnabled, {
				title: track.title,
				artist_name: album.artist_name,
				album_id: localAlbumId,
				release_group_mbid: releaseGroupMbid,
				cover_url: coverUrl,
				album_title: album.title,
				art_missing: resolvedLocal.art_missing,
				duration_seconds: resolvedLocal.duration_seconds ?? null
			})
		);
		// Only a verified recording has copies to find, so the caller passes
		// this for those tracks alone.
		if (onFindCopies) {
			items.push({ label: 'Find other copies', icon: Layers, onclick: onFindCopies });
		}
	}
	if (resolvedLocal && showDownload) {
		items.push({
			label: 'Download',
			icon: Download,
			onclick: () =>
				void downloadTrackFile(
					v3('/api/v3/download/local/track/{id}', { path: { id: resolvedLocal.track_file_id } }),
					track.title
				)
		});
	}
	if (resolvedLocal && onShare) {
		items.push({
			label: 'Share link',
			icon: Link,
			onclick: onShare
		});
	}
	items.push(...placeItems);
	if (resolvedLocal && onRemoveLocalFile) {
		items.push({
			label: 'Remove file',
			icon: Trash2,
			className: 'text-error',
			onclick: () => onRemoveLocalFile(resolvedLocal.track_file_id)
		});
	}
	return items;
}

/**
 * Source-bar "Download Album" callback: undefined when there is no local match
 * or the viewer may not download (fail-open on a missing bit, like the header
 * button). Pure so the gating logic is unit-testable outside the page state.
 */
export function buildLocalAlbumDownloadCallback(
	mbid: string | null | undefined,
	downloadAllowed: boolean
): (() => void) | undefined {
	if (!mbid || !downloadAllowed) return undefined;
	const url = v3('/api/v3/download/local/album/mbid/{mbid}', { path: { mbid } });
	return () => void downloadAlbumArchive(url);
}

function getSourceQueueItems(
	source: 'jellyfin' | 'local' | 'navidrome' | 'plex',
	album: AlbumBasicInfo,
	jellyfinTracks: RemoteTrack[],
	localTracks: LocalTrackInfo[],
	navidromeTracks: RemoteTrack[],
	plexTracks: RemoteTrack[],
	canonicalTracks: Track[]
): QueueItem[] {
	const meta = getTrackMeta(album);
	if (source !== 'local') {
		const tracks = { jellyfin: jellyfinTracks, navidrome: navidromeTracks, plex: plexTracks }[
			source
		];
		return buildRemoteQueueItems(
			withCanonicalTrackTitles([...tracks].sort(compareDiscTrack), canonicalTracks),
			meta
		);
	}
	return buildQueueItemsFromLocal(
		withCanonicalTrackTitles([...localTracks].sort(compareDiscTrack), canonicalTracks),
		meta
	);
}

export function buildSourceCallbacks<
	TTrack extends SourceTrack,
	TMatch extends { tracks: TTrack[] } | null
>(
	matchGetter: () => TMatch,
	launcher: (
		tracks: TTrack[],
		startIndex: number | undefined,
		shuffle: boolean | undefined,
		meta: PlaybackMeta
	) => void,
	source: 'jellyfin' | 'local' | 'navidrome' | 'plex',
	albumGetter: () => AlbumBasicInfo | null,
	tracksGetters: {
		jellyfin: () => RemoteTrack[];
		local: () => LocalTrackInfo[];
		navidrome: () => RemoteTrack[];
		plex: () => RemoteTrack[];
	},
	canonicalTracksGetter: () => Track[],
	playlistModalRefGetter: () => { open: (tracks: QueueItem[]) => void } | null
): SourceCallbacks {
	function queueItems(): QueueItem[] {
		const a = albumGetter();
		if (!a) return [];
		return getSourceQueueItems(
			source,
			a,
			tracksGetters.jellyfin(),
			tracksGetters.local(),
			tracksGetters.navidrome(),
			tracksGetters.plex(),
			canonicalTracksGetter()
		);
	}
	return {
		onPlayAll: () => {
			const a = albumGetter();
			if (a) playSource(matchGetter(), launcher, a, canonicalTracksGetter());
		},
		onShuffle: () => {
			const a = albumGetter();
			if (a) playSource(matchGetter(), launcher, a, canonicalTracksGetter(), { shuffle: true });
		},
		queueItems,
		onAddAllToPlaylist: () => {
			const items = queueItems();
			if (items.length > 0) playlistModalRefGetter()?.open(items);
		}
	};
}
