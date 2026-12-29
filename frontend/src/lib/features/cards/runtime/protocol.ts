// Shared wire protocol between the host CodeCardFrame / bridge and the sealed
// sandboxed runtime shell (`frame/sdk.ts`). Kept dependency-free so esbuild can
// bundle `sdk.ts` standalone with zero framework or SvelteKit aliases.

export type CardBoardWidth = 'quarter' | 'half' | 'three_quarter' | 'full';
export type CardBoardLook = 'narrow' | 'medium' | 'wide' | 'full';
export type CodeCardSurface = 'plain' | 'bordered' | 'paper';
export type DnThemeName = 'dark' | 'light' | 'midnight';
export type DnThemeSurface = 'base' | 'paper';
export type CardSettingPrimitive = string | number | boolean;

export type CardErrorCode =
	'undeclared' | 'unavailable' | 'needs_click' | 'rate_limited' | 'too_big' | 'failed';

export interface CardRpcErrorPayload {
	code: CardErrorCode;
	message: string;
}

export interface DnSize {
	width: CardBoardWidth;
	rows: number;
	look: CardBoardLook;
	w: number;
	h: number;
	phone: boolean;
}

export interface DnTheme {
	name: DnThemeName;
	surface: DnThemeSurface;
	reduced_motion: boolean;
}

export type DnEntityRef =
	| {
			kind: 'album';
			id: string;
			art_missing?: boolean;
			release_group_mbid?: string | null;
			source?: string;
	  }
	| {
			kind: 'artist';
			id: string;
			art_missing?: boolean;
			mbid?: string | null;
			source?: string;
	  }
	| {
			kind: 'track';
			id: string;
			album_id?: string;
			source?: string;
	  }
	| {
			kind: 'playlist';
			id: string;
	  }
	| {
			kind: 'smart_playlist';
			id: string;
	  }
	| {
			kind: 'release_group';
			id: string;
	  }
	| {
			kind: 'release';
			id: string;
	  }
	| {
			kind: 'remote_image';
			source: string;
			id: string;
	  };

export interface DnPlayerTrack {
	id: string;
	title: string;
	artist: string;
	album: string;
	album_id: string | null;
	artist_id: string | null;
	cover_ref: DnEntityRef | null;
	duration: number;
	format: string | null;
	codec: string | null;
	bitDepth: number | null;
	sampleRate: number | null;
	channels: number | null;
	drScore: number | null;
	lufs: number | null;
	signalPathTier: string | null;
}

export interface DnPlayerState {
	playing: boolean;
	state: 'idle' | 'loading' | 'playing' | 'paused' | 'ended' | 'error';
	track: DnPlayerTrack | null;
	progress: number;
	duration: number;
	queue_length: number;
	queue_index: number;
	djMode: string | null;
}

export type DnCoverSize = 250 | 500;

export interface DnCoverResponse {
	mime: string;
	buffer: ArrayBuffer;
}

export type DnEventName = 'size' | 'theme' | 'visibility' | 'player';

export interface DnFontPayload {
	family: string;
	weight: string;
	style: string;
	unicodeRange?: string;
	buffer: ArrayBuffer;
}

export type CardRpcMethod =
	| 'read'
	| 'feed'
	| 'plugin.get'
	| 'plugin.post'
	| 'plugin.delete'
	| 'player.play'
	| 'player.queue'
	| 'player.toggle'
	| 'player.next'
	| 'player.previous'
	| 'player.seek'
	| 'open'
	| 'favorite'
	| 'rate'
	| 'storage.get'
	| 'storage.set'
	| 'storage.delete'
	| 'storage.list'
	| 'storage.clear'
	| 'cover';

export type HostToFrameMessage =
	| {
			type: 'dn:boot';
			html: string;
			size: DnSize;
			theme: DnTheme;
			tokens: Record<string, string>;
			settings: Record<string, CardSettingPrimitive>;
			spot: string;
			player: DnPlayerState;
			visible: boolean;
			fonts?: DnFontPayload[];
	  }
	| {
			type: 'dn:size';
			size: DnSize;
	  }
	| {
			type: 'dn:theme';
			theme: DnTheme;
			tokens: Record<string, string>;
	  }
	| {
			type: 'dn:visibility';
			visible: boolean;
	  }
	| {
			type: 'dn:player';
			player: DnPlayerState;
	  }
	| {
			type: 'dn:rpc:ok';
			id: number;
			result: unknown;
	  }
	| {
			type: 'dn:rpc:err';
			id: number;
			error: CardRpcErrorPayload;
	  };

export type FrameToHostMessage =
	| { type: 'dn:connected' }
	| { type: 'dn:ready'; hadError?: boolean }
	| { type: 'dn:rpc'; id: number; method: CardRpcMethod; params: unknown }
	| { type: 'dn:log'; args: string[] }
	| { type: 'dn:error'; message: string; stack?: string };

export const CARD_MAX_REQUEST_BYTES = 64 * 1024;
export const CARD_MAX_RESPONSE_BYTES = 512 * 1024;
export const CARD_MAX_COVER_BYTES = 2 * 1024 * 1024;
export const CARD_BOOT_TIMEOUT_MS = 5_000;
export const CARD_RPC_TIMEOUT_MS = 15_000;
export const CARD_MAX_CONCURRENT_RPCS = 4;
export const CARD_MAX_COVER_CACHE = 64;

export const EMPTY_PLAYER_STATE: DnPlayerState = {
	playing: false,
	state: 'idle',
	track: null,
	progress: 0,
	duration: 0,
	queue_length: 0,
	queue_index: 0,
	djMode: null
};
