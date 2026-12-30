import type { components } from '$lib/api/v3/openapi';

// The track and link shapes the player reads.
export type LocalTrackInfo = {
	track_file_id: string;
	/** Owning local library album id, when known. */
	album_id?: string | null;
	/** Linked MusicBrainz id of the album artist, preferred over the local id. */
	album_artist_mbid?: string | null;
	/** The album's artist, for a play that does not name one. */
	album_artist_id?: string | null;
	/** Server-selected cover of the track's local album, when resolved. */
	cover_url?: string | null;
	/** True when the server knows this track's album has no cover art. */
	art_missing?: boolean;
	title: string;
	track_number: number;
	disc_number?: number | null;
	duration_seconds?: number | null;
	size_bytes: number;
	format: string;
	bit_depth?: number | null;
	bitrate?: number | null;
	sample_rate?: number | null;
	channels?: number | null;
	date_added?: string | null;
};

export type YouTubeTrackLink = {
	album_id: string;
	track_number: number;
	disc_number?: number | null;
	track_name: string;
	video_id: string;
	artist_name: string;
	embed_url: string;
	created_at: string;
	album_name?: string;
	recording_mbid?: string | null;
};

export type TrackView = components['schemas']['TrackView'];

export type PlaybackState =
	'idle' | 'loading' | 'playing' | 'paused' | 'ended' | 'buffering' | 'error';

export type SourceType = 'youtube' | 'local' | 'jellyfin' | 'navidrome' | 'plex' | 'preview';

/** Sources that report plays, scrobbles and now-playing presence (never 30s previews). */
export type ReportableSource = Exclude<SourceType, 'preview'>;

/** Error code raised by `PreviewAudioSource` when no 30s preview can be resolved. */
export const PREVIEW_UNAVAILABLE = 'PREVIEW_UNAVAILABLE';

/** Active Queue DJ personality modes accepted by `POST /api/v3/sound/dj/picks`. */
export type QueueDjMode = components['schemas']['QueueDjMode'];

/** Full Queue DJ selector state, including `off`. */
export type QueueDjSelection = 'off' | QueueDjMode;

export type QueueOrigin = 'context' | 'manual';

/** What a playback was started from, as its event names it. */
export type PlayOrigin = components['schemas']['PlayOrigin'];

/** How a playback ended, as its event names it. */
export type PlayEnd = components['schemas']['PlayEnd'];

/** What a queue was started from: an album, a playlist, a station. */
export interface PlayedFrom {
	kind: PlayOrigin;
	/** The album, playlist or station it names, when it names one. */
	id?: string;
}

export interface PlaybackSource {
	readonly type: SourceType;

	load(info: {
		trackSourceId?: string;
		url?: string;
		token?: string;
		format?: string;
		duration?: number;
	}): Promise<void>;
	play(): void;
	pause(): void;
	seekTo(seconds: number): void;
	setVolume(level: number): void;
	getCurrentTime(): number;
	getDuration(): number;
	isLoaded?(seconds: number): boolean;
	dropPipe?(): void;
	isSeekable?(): boolean;
	destroy(): void;

	onStateChange(callback: (state: PlaybackState) => void): void;
	onReady(callback: () => void): void;
	onError(callback: (error: { code: string; message: string }) => void): void;
	onProgress(callback: (currentTime: number, duration: number) => void): void;
}

export interface NowPlaying {
	albumId: string;
	albumName: string;
	artistName: string;
	coverUrl: string | null;
	/** Raw remote cover URL (pre-proxy) so large displays reuse the browser-cached carousel image instead of cold-fetching covers. */
	coverRemoteUrl?: string | null;
	sourceType: SourceType;
	discNumber?: number;
	trackSourceId?: string;
	embedUrl?: string;
	trackName?: string;
	artistId?: string;
	format?: string;
	/** The playing file's bit depth, when the source reports one. */
	bitDepth?: number | null;
	/** The playing file's bitrate in kbps, when the source reports one. */
	bitRate?: number | null;
	/** The playing file's sample rate in Hz, when the source reports one. */
	sampleRate?: number | null;
	/** The playing file's channel count, when the source reports one. */
	audioChannels?: number | null;
	playlistTrackId?: string;
	/** 30s preview stream (radio preview tier): never scrobbled/reported, fades out. */
	isPreview?: boolean;
	/** MusicBrainz recording the playing source gave for this file. */
	recordingMbid?: string;
	/** What the playing queue was started from; unset reads `unknown`. */
	playedFrom?: PlayedFrom;
}

export type PlaybackMeta = {
	albumId: string;
	albumName: string;
	artistName: string;
	coverUrl: string | null;
	artistId?: string;
};

export interface AudioQuality {
	bitDepth?: number | null;
	bitRate?: number | null;
	sampleRate?: number | null;
	audioChannels?: number | null;
}

export interface QueueItem {
	/** Source-specific item identifier (Jellyfin item ID, local file ID, or YouTube video ID). */
	trackSourceId: string;
	trackName: string;
	artistName: string;
	trackNumber: number;
	discNumber?: number;
	albumId: string;
	albumName: string;
	coverUrl: string | null;
	/** Raw remote cover URL (pre-proxy) so large displays reuse the browser-cached carousel image instead of cold-fetching covers. */
	coverRemoteUrl?: string | null;
	sourceType: SourceType;
	artistId?: string;
	format?: string;
	/** This source's bit depth, when it reports one. */
	bitDepth?: number | null;
	/** This source's bitrate in kbps, when it reports one. */
	bitRate?: number | null;
	/** This source's sample rate in Hz, when it reports one. */
	sampleRate?: number | null;
	/** This source's channel count, when it reports one. */
	audioChannels?: number | null;
	availableSources?: SourceType[];
	sourceIds?: Partial<Record<SourceType, string>>;
	/** Each source's format for its file, when known, so a switch to another source carries its own. */
	sourceFormats?: Partial<Record<SourceType, string>>;
	/** Each source's audio quality metadata, kept per source so a source switch never leaks stale values. */
	sourceQuality?: Partial<Record<SourceType, AudioQuality>>;
	/** MusicBrainz recording each source gave for its file, kept per source. */
	recordingIds?: Partial<Record<SourceType, string>>;
	duration?: number;
	/** Plex ratingKey used for scrobble and now-playing calls. Streaming uses part_key in trackSourceId. */
	plexRatingKey?: string;
	queueOrigin?: QueueOrigin;
	/** Its number among all songs put in a queue on this page: the same song twice is two entries. */
	entry?: number;
	/** Stable unique identifier assigned when the item enters the queue. */
	entryId?: string;
	/** Stable playlist-level track identifier that survives source changes. */
	playlistTrackId?: string;
	/** 30s preview stream (radio or Scout preview tier): never scrobbled/reported, fades out. */
	isPreview?: boolean;
	/** What the queue this item joined was started from; unset reads `unknown`. */
	playedFrom?: PlayedFrom;
	/** Why a station put it there. */
	reason?: RadioReason | null;
	/** Queue DJ personality that inserted this item, when added by a Queue DJ. */
	djMode?: QueueDjMode;
	/** Short evidence-backed trace from a Queue DJ pick. */
	djTrace?: string;
	/** Batch id grouping items inserted in one atomic Queue DJ edit. */
	djBatchId?: string;
	/** Lazy track-preview lookup query resolved at play time by `PreviewAudioSource`. */
	discoverPreviewQuery?: { artist: string; title: string };
	/** Where a Scout or library track stands relative to the caller's library. */
	libraryPlace?: 'in_library' | 'on_server' | 'not_held';
	/** Owning local library album id for local tracks (disambiguating from a MusicBrainz release-group `albumId`). */
	localAlbumId?: string;
	/** True when the server knows this track's album has no cover art. */
	artMissing?: boolean;
}

/** Why a station put a track on: its line, and the seed track for one found by sound. */
export type RadioReason = components['schemas']['RadioReason'];
