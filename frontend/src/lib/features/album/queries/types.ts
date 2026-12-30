import type { components } from '$lib/api/v3/openapi';
import type { HeldEntry, HeldFile } from '$lib/features/downloads/queries/types';

type Schemas = components['schemas'];

/** An album card: a search hit, a shelf item or a library album. */
export type Album = {
	title: string;
	artist: string | null;
	artist_id?: string | null;
	year: number | null;
	musicbrainz_id: string;
	in_library: boolean;
	requested?: boolean;
	cover_url?: string | null;
	album_thumb_url?: string | null;
	type_info?: string | null;
	disambiguation?: string | null;
	track_count?: number | null;
	listen_count?: number | null;
	score?: number;
	local_id?: string | null;
	art_missing?: boolean;
	/** Where it stands in the caller's library, when the source says. */
	place?: Schemas['LibraryPlace'];
};

/** The provider behind an enrichment batch; `null` when none answered. */
export type EnrichmentSource = Schemas['ListenSource'] | null;

export type ReleaseGroup = Omit<Schemas['ReleaseItem'], 'title'> & { title: string };

export type ArtistInfoBasic = Omit<
	Schemas['ArtistInfo'],
	'albums' | 'singles' | 'eps' | 'source' | 'images'
> &
	Schemas['ArtistImages'];

export type ArtistReleases = Omit<
	Schemas['ArtistReleases'],
	'albums' | 'singles' | 'eps' | 'source'
> & {
	albums: ReleaseGroup[];
	singles: ReleaseGroup[];
	eps: ReleaseGroup[];
};

export type Track = Schemas['AlbumTrack'];

// The library's own album pages build one from a local album, which has no
// provider source or request state.
export type AlbumBasicInfo = Omit<
	Schemas['AlbumBasicInfo'],
	'requested' | 'service_status' | 'source'
> &
	Partial<Pick<Schemas['AlbumBasicInfo'], 'requested' | 'service_status'>>;

export type AlbumAboutResponse = Schemas['AlbumAboutResponse'];

export type AlbumTracksInfo = Schemas['AlbumTracksInfo'];

/** A held track with its quality tier against the upgrade cutoff. */
export type LibraryStatusTrack = Schemas['LibraryStatusTrack'];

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
	genre?: string | null;
	/** What removing this file sends back. Absent where the view offers no removal. */
	row_revision?: Schemas['TrackView']['row_revision'];
	/** Where the song stands in the caller's library, when the source says. */
	place?: Schemas['LibraryPlace'];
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
	dr_score?: number | null;
	effective_bit_depth?: number | null;
	bit_depth_padded?: boolean | null;
	flac_md5_status?: Schemas['FlacMd5Status'] | null;
	transcode_verdict?: Schemas['TranscodeVerdict'] | null;
	spectral_cutoff_hz?: number | null;
};

export type LocalAlbumMatch = {
	found: boolean;
	musicbrainz_id?: string | null;
	tracks: LocalTrackInfo[];
	total_size_bytes: number;
	primary_format?: string | null;
	/** The tracks whose recording is verified: only these have other copies to find. */
	verified_track_ids?: string[];
};

/** A held file with the entry it belongs to, as an album page's track row shows it. */
export interface HeldFileInEntry {
	entry: HeldEntry;
	file: HeldFile;
}
