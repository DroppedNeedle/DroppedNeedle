import type { NowPlaying, QueueItem } from '$lib/features/player/playback/types';

export function buildNowPlayingMetadata(item: QueueItem): NowPlaying {
	return {
		albumId: item.albumId,
		albumName: item.albumName,
		artistName: item.artistName,
		coverUrl: item.coverUrl,
		coverRemoteUrl: item.coverRemoteUrl,
		isPreview: item.isPreview || item.sourceType === 'preview',
		sourceType: item.sourceType,
		discNumber: item.discNumber,
		trackSourceId: item.trackSourceId,
		trackName: item.trackName,
		artistId: item.artistId,
		format: item.format,
		bitDepth: item.bitDepth,
		bitRate: item.bitRate,
		sampleRate: item.sampleRate,
		audioChannels: item.audioChannels,
		playlistTrackId: item.playlistTrackId,
		recordingMbid: item.recordingIds?.[item.sourceType],
		playedFrom: item.playedFrom
	};
}
