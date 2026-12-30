import { ApiError } from '$lib/api/errors';
import { getSourceLabel } from '$lib/utils/sources';
import type {
	PlaylistSyncAttentionV3,
	PlaylistSyncV3,
	SyncFailureV3,
	SyncSourceV3
} from '$lib/features/playlists/queries/PlaylistV3Queries.svelte';

/** How a sync's line reads: done, still going, or needs attention. */
export type SyncTone = 'ok' | 'wait' | 'warn';

/** The one line the sync band shows, and whether it points to the Profile. */
export interface SyncLine {
	text: string;
	tone: SyncTone;
	profile: boolean;
}

/** Where each source is linked in the Profile. */
const LINKED_IN: Record<SyncSourceV3, string> = {
	spotify: 'Linked accounts',
	listenbrainz: 'Scrobbling'
};

/** The sentence for each reason a pass of `source`'s playlist failed. */
export function syncFailure(source: SyncSourceV3, failure: SyncFailureV3): string {
	const name = getSourceLabel(source);
	switch (failure) {
		case 'not_linked':
			return `${name} isn't connected. Connect it in Profile > ${LINKED_IN[source]}.`;
		case 'needs_reconnect':
			if (source === 'spotify') {
				return 'Reconnect Spotify in Profile > Linked accounts to sync Liked Songs.';
			}
			return `Reconnect ${name} in Profile > ${LINKED_IN[source]}.`;
		case 'playlist_gone':
			return `This playlist is no longer on your ${name} account.`;
		case 'unavailable':
			return `${name} couldn't be reached. Trying again later.`;
		case 'rate_limited':
			return `${name} asked to slow down. Trying again later.`;
		case 'save_failed':
			return "New songs couldn't be saved. Trying again later.";
	}
}

/** The same failures as an editor reads them: the link is the owner's. */
function editorFailure(source: SyncSourceV3, failure: SyncFailureV3): string | null {
	const name = getSourceLabel(source);
	if (failure === 'not_linked') return `The owner's ${name} isn't connected.`;
	if (failure === 'needs_reconnect') return `The owner needs to reconnect ${name}.`;
	return null;
}

/** The fixed sentence for each refusal the switch or a kept album can meet. */
const REFUSALS: Record<string, string> = {
	SPOTIFY_NOT_LINKED: "Spotify isn't connected. Connect it in Profile > Linked accounts.",
	SPOTIFY_RECONNECT_NEEDED: 'Reconnect Spotify in Profile > Linked accounts to sync Liked Songs.',
	SPOTIFY_OFF: 'Spotify is turned off on this server.',
	LISTENBRAINZ_NOT_LINKED: "ListenBrainz isn't connected. Connect it in Profile > Scrobbling.",
	LISTENBRAINZ_OFF: 'ListenBrainz is turned off on this server.',
	PLAYLIST_NOT_SYNCABLE: "This playlist didn't come from Spotify or ListenBrainz.",
	ALBUM_NOT_MOVED: "This song is already on Spotify's album.",
	ENTRY_CHANGED: 'This song changed since, so it stays as it is.'
};

/** Fixed refusal sentence when a sync change or kept album fails with a known code. */
export function refusalMessage(error: unknown): string | undefined {
	return error instanceof ApiError ? REFUSALS[error.code] : undefined;
}

/** The hour and minute a pass finished, in the viewer's time. */
function checkedAt(seconds: number): string {
	return new Date(seconds * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
}

/**
 * What the band says about a sync, most pressing first: its source off on the
 * server, a failed pass, requests an admin has not granted, a full quota or
 * storage, then how far it has got. Nothing while sync is off.
 */
export function syncLine(sync: PlaylistSyncV3, isOwner = true): SyncLine | null {
	const line = (text: string, tone: SyncTone, profile = false): SyncLine => ({
		text,
		tone,
		profile
	});
	if (!sync.source) return null;
	const name = getSourceLabel(sync.source);
	if (sync.source_off) return line(`${name} is turned off on this server.`, 'warn');
	if (!sync.enabled) return null;
	if (sync.failure) {
		const editor = isOwner ? null : editorFailure(sync.source, sync.failure);
		if (editor) return line(editor, 'warn');
		const profile = sync.failure === 'not_linked' || sync.failure === 'needs_reconnect';
		return line(syncFailure(sync.source, sync.failure), 'warn', profile);
	}
	switch (sync.grant) {
		case 'waiting':
			return line('Waiting for an admin to approve requests. New songs are still added.', 'wait');
		case 'rejected':
			return line(
				'An admin turned down requests for this playlist. New songs are still added.',
				'warn'
			);
		case 'revoked':
			return line(
				'An admin took back requests for this playlist. New songs are still added.',
				'warn'
			);
	}
	if (sync.hold === 'quota') {
		return line('Your request limit is full. Songs wait until there is room.', 'warn');
	}
	if (sync.hold === 'storage') {
		return line('Storage is full. Songs wait until there is room.', 'warn');
	}
	switch (sync.progress) {
		case 'starting':
			return line(`Checking ${name}...`, 'wait');
		case 'catching_up':
			return line(`Requesting missing songs: ${sync.songs_left} left.`, 'wait');
		default:
			return line(
				sync.checked_at ? `Up to date. Checked ${checkedAt(sync.checked_at)}.` : 'Up to date.',
				'ok'
			);
	}
}

/** Warning label and full tooltip for an inline `PlaylistSummary.sync_attention`. */
export function syncAttentionLine(
	attention: PlaylistSyncAttentionV3,
	source: SyncSourceV3
): {
	text: string;
	short: string;
} {
	const short = attention.stopped ? 'Sync stopped' : 'Sync held';
	switch (attention.kind) {
		case 'source_off':
			return { text: `${getSourceLabel(source)} is turned off on this server.`, short };
		case 'not_linked':
		case 'needs_reconnect':
		case 'playlist_gone':
		case 'unavailable':
		case 'rate_limited':
		case 'save_failed':
			return { text: syncFailure(source, attention.kind), short };
		case 'grant_rejected':
			return {
				text: 'An admin turned down requests for this playlist. New songs are still added.',
				short
			};
		case 'grant_revoked':
			return {
				text: 'An admin took back requests for this playlist. New songs are still added.',
				short
			};
		case 'hold_quota':
			return { text: 'Your request limit is full. Songs wait until there is room.', short };
		case 'hold_storage':
			return { text: 'Storage is full. Songs wait until there is room.', short };
	}
}
