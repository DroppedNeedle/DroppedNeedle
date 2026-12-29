import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import type { SpectrogramView } from '../spectrogramData';

/** Fetches an on-demand pure-Rust spectrogram for an indexed library track. */
export function fetchTrackSpectrogram(
	trackId: string,
	signal?: AbortSignal
): Promise<SpectrogramView> {
	return api.v3.GET(
		v3('/api/v3/library/tracks/{id}/spectrogram', {
			path: { id: trackId },
			query: { width: 240, height: 96 }
		}),
		{ signal }
	);
}

/** Fetches an on-demand pure-Rust spectrogram for a held download/upload file. */
export function fetchHeldSpectrogram(
	fileId: number,
	signal?: AbortSignal
): Promise<SpectrogramView> {
	return api.v3.GET(
		v3('/api/v3/held/files/{file_id}/spectrogram', {
			path: { file_id: fileId },
			query: { width: 240, height: 96 }
		}),
		{ signal }
	);
}

/** Fetches raw binary audio bytes through the typed API transport for Web Audio decoding. */
export async function fetchRawAudioBytes(path: string, signal?: AbortSignal): Promise<ArrayBuffer> {
	const res = await api.raw(path, { signal });
	if (!res.ok) {
		throw new Error('Could not stream audio file for comparison.');
	}
	return res.arrayBuffer();
}
