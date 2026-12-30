import type { PlaybackSource, SourceType } from './types';
import type { StreamRefusal } from './streamRefusal';
import { NativeAudioSource, type LiveTranscode } from './NativeAudioSource';
import { claimDeck, claimPreviewElement } from './audioElement';
import { YOUTUBE_PLAYER_ELEMENT_ID } from '$lib/constants';

export type NativeSourceOptions = {
	url: string;
	seekable: boolean;
	/** Set when the url is a live transcode, which cannot seek or report a length itself. */
	transcode?: LiveTranscode;
	/** Asks the server why it refused the address the element failed on. */
	whyRefused?: (url: string) => Promise<StreamRefusal | null>;
};

export type PreviewSourceOptions = {
	query: { artist: string; title: string };
	url?: string;
};

type YouTubeSourceCtor = (typeof import('./YouTubePlaybackSource'))['YouTubePlaybackSource'];
type PreviewSourceCtor = (typeof import('./PreviewAudioSource'))['PreviewAudioSource'];

let YouTubeCtor: YouTubeSourceCtor | null = null;
let PreviewCtor: PreviewSourceCtor | null = null;

/**
 * Lazily loads the optional YouTube or Preview source implementation on demand
 * so neither lands in signed-in Home's static bundle, while keeping
 * `createPlaybackSource` synchronous once loaded.
 */
export async function ensureSourceModule(type: SourceType): Promise<void> {
	if (type === 'youtube' && !YouTubeCtor) {
		YouTubeCtor = (await import('./YouTubePlaybackSource')).YouTubePlaybackSource;
	} else if (type === 'preview' && !PreviewCtor) {
		PreviewCtor = (await import('./PreviewAudioSource')).PreviewAudioSource;
	}
}

export function createPlaybackSource(
	type: SourceType,
	opts?: NativeSourceOptions | PreviewSourceOptions
): PlaybackSource {
	switch (type) {
		case 'youtube':
			if (!YouTubeCtor) {
				throw new Error('YouTube playback source module was not loaded before construction');
			}
			return new YouTubeCtor(YOUTUBE_PLAYER_ELEMENT_ID);
		case 'preview':
			if (!PreviewCtor) {
				throw new Error('Preview playback source module was not loaded before construction');
			}
			if (!opts || !('query' in opts)) {
				throw new Error('A preview playback source requires a query');
			}
			return new PreviewCtor({ ...opts, deck: claimPreviewElement() });
		case 'jellyfin':
		case 'local':
		case 'navidrome':
		case 'plex':
			if (!opts || !('url' in opts) || typeof opts.url !== 'string' || !('seekable' in opts)) {
				throw new Error(`A ${type} playback source requires url and seekable options`);
			}
			// A native source plays on a free deck, which it holds until destroyed.
			return new NativeAudioSource(type, { ...opts, deck: claimDeck() });
		default: {
			const _exhaustive: never = type;
			throw new Error(`Unknown source type: ${_exhaustive}`);
		}
	}
}
