import { AlbumMatchKeyFactory } from '$lib/queries/featureKeys';

import type { RemoteMatchHints } from '$lib/queries/remotes/params';
import type { RemoteMatch, RemoteSource } from '$lib/features/remote-library/queries/types';
import { remoteQuery } from '$lib/queries/remotes/params';
import { createQuery } from '@tanstack/svelte-query';
import type { Getter } from 'runed';
import { api } from '$lib/api/client';
import { ApiError } from '$lib/api/errors';
import { v3 } from '$lib/api/v3/endpoint';
import type { LocalAlbumMatch, LocalTrackInfo } from '$lib/features/album/queries/types';
import type { components } from '$lib/api/v3/openapi';
import { libraryCoverPath } from '$lib/features/library/queries/LocalV3Adapters';

type UserId = string | null | undefined;

// "Which copy of this MusicBrainz album does each source hold": the local
// catalog and each remote source answer through v3. The local answer is
// adapted into the match shape the album page, album cards and artist radio
// read; a remote answer is the contract's match view.

const localMatchUrl = (mbid: string) =>
	v3('/api/v3/library/albums/match/{mbid}', { path: { mbid }, query: { limit: 1000 } });

function toLocalTrack(track: components['schemas']['TrackView']): LocalTrackInfo {
	return {
		track_file_id: track.id,
		album_id: track.album_id,
		album_artist_mbid: track.album_artist_mbid,
		album_artist_id: track.album_artist_id,
		cover_url: libraryCoverPath(track.album_id, track.art_missing),
		art_missing: track.art_missing,
		genre: track.genre,
		row_revision: track.row_revision,
		place: track.place,
		title: track.title,
		track_number: track.track_number,
		disc_number: track.disc_number,
		duration_seconds: track.duration_seconds ?? null,
		size_bytes: track.file_size_bytes,
		format: track.format,
		bit_depth: track.bit_depth ?? null,
		bitrate: track.bit_rate ?? null,
		sample_rate: track.sample_rate ?? null,
		channels: track.channels ?? null,
		dr_score: track.dr_score ?? null,
		effective_bit_depth: track.effective_bit_depth ?? null,
		bit_depth_padded: track.bit_depth_padded ?? null,
		flac_md5_status: track.flac_md5_status ?? null,
		transcode_verdict: track.transcode_verdict ?? null,
		spectral_cutoff_hz: track.spectral_cutoff_hz ?? null
	};
}

function mostCommonFormat(tracks: LocalTrackInfo[]): string | null {
	const counts = new Map<string, number>(); // eslint-disable-line svelte/prefer-svelte-reactivity
	for (const track of tracks) counts.set(track.format, (counts.get(track.format) ?? 0) + 1);
	let best: string | null = null;
	for (const [format, count] of counts) if (!best || count > (counts.get(best) ?? 0)) best = format;
	return best;
}

export async function fetchLocalAlbumMatch(
	mbid: string,
	signal?: AbortSignal
): Promise<LocalAlbumMatch> {
	try {
		const page = await api.v3.GET(localMatchUrl(mbid), {
			signal
		});
		const tracks = page.items.map(toLocalTrack);
		return {
			found: tracks.length > 0,
			musicbrainz_id: mbid,
			tracks,
			total_size_bytes: tracks.reduce((sum, track) => sum + track.size_bytes, 0),
			primary_format: mostCommonFormat(tracks),
			verified_track_ids: page.verified_track_ids
		};
	} catch (error) {
		if (error instanceof ApiError && error.status === 404) {
			return { found: false, musicbrainz_id: mbid, tracks: [], total_size_bytes: 0 };
		}
		throw error;
	}
}

/** A remote source's copy of the album. Jellyfin matches on the MusicBrainz id alone. */
export function fetchRemoteAlbumMatch(
	source: RemoteSource,
	mbid: string,
	hints: RemoteMatchHints,
	signal?: AbortSignal
): Promise<RemoteMatch> {
	return api.v3.GET(
		v3('/api/v3/remotes/{source}/match', {
			path: { source },
			query: remoteQuery({ mbid, ...(source === 'jellyfin' ? {} : hints) })
		}),
		{ signal }
	);
}

export const getLocalAlbumMatchQuery = (
	getUserId: Getter<UserId>,
	getMbid: Getter<string>,
	getEnabled: Getter<boolean>
) =>
	createQuery(() => {
		const mbid = getMbid();
		return {
			queryKey: AlbumMatchKeyFactory.local(getUserId(), mbid),
			enabled: getEnabled() && !!mbid,
			queryFn: ({ signal }: { signal: AbortSignal }) => fetchLocalAlbumMatch(mbid, signal)
		};
	});

export const getRemoteAlbumMatchQuery = (
	getUserId: Getter<UserId>,
	getParams: Getter<{
		source: RemoteSource;
		mbid: string;
		hints: RemoteMatchHints;
		enabled: boolean;
	}>
) =>
	createQuery(() => {
		const { source, mbid, hints, enabled } = getParams();
		return {
			queryKey: AlbumMatchKeyFactory.remote(getUserId(), source, mbid, hints),
			enabled: enabled && !!mbid,
			queryFn: ({ signal }: { signal: AbortSignal }) =>
				fetchRemoteAlbumMatch(source, mbid, hints, signal)
		};
	});
