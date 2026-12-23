import type {
	ImportFailureReasonV3,
	PlaylistEntryStateV3,
	PlaylistRequestStateV3,
	TrackRequestFailureReasonV3
} from '$lib/features/playlists/queries/PlaylistV3Queries.svelte';
import type {
	PlaylistRequestResultV3,
	PlaylistTrackRequestResultV3
} from '$lib/features/playlists/queries/PlaylistV3Mutations.svelte';

type Tone = 'neutral' | 'info' | 'success' | 'warning' | 'error';

/** The chip each missing song's state shows; a requestable song shows none. */
export const ENTRY_CHIPS: Record<PlaylistEntryStateV3, { label: string; tone: Tone } | null> = {
	requestable: null,
	no_album_yet: { label: 'No album found yet', tone: 'neutral' },
	finding_album: { label: 'Finding album', tone: 'neutral' },
	awaiting_approval: { label: 'Waiting for approval', tone: 'warning' },
	downloading: { label: 'Downloading', tone: 'info' },
	awaiting_review: { label: 'Awaiting review', tone: 'warning' },
	album_in_library: { label: 'Album in library', tone: 'success' },
	rejected: { label: 'Rejected', tone: 'error' },
	queued: { label: 'Queued', tone: 'neutral' }
};

/** The one line a failed Spotify import shows, by why it failed. */
export const IMPORT_FAILURES: Record<ImportFailureReasonV3, string> = {
	not_linked: 'The Spotify import failed: link Spotify again in your profile.',
	unavailable: "The Spotify import failed: Spotify didn't answer.",
	forbidden:
		'The Spotify import failed: Spotify only lets this server read playlists you own or have joined.',
	rate_limited: 'The Spotify import failed: Spotify is limiting requests.',
	save_failed: "The Spotify import failed: the playlist couldn't be saved.",
	other: "The Spotify import didn't finish."
};

/** The one line a failed background song request shows, by why it failed. */
export const TRACK_JOB_FAILURES: Record<TrackRequestFailureReasonV3, string> = {
	unavailable: "Couldn't finish requesting songs: MusicBrainz didn't answer.",
	storage_full: "Couldn't request those songs: storage is full.",
	quota_exceeded: "Couldn't request those songs: your request quota is full.",
	other: "Couldn't finish requesting those songs."
};

/** The line the Spotify import shows while it runs or after it failed. */
export function importLine(state: PlaylistRequestStateV3 | undefined): string | null {
	const job = state?.import;
	if (!job) return null;
	return job.state === 'running' ? 'Importing from Spotify...' : IMPORT_FAILURES[job.reason];
}

/** The failure line a background song request shows when it did not finish. */
export function trackJobLine(state: PlaylistRequestStateV3 | undefined): string | null {
	const job = state?.track_request_job;
	if (!job || job.state !== 'failed') return null;
	return TRACK_JOB_FAILURES[job.reason];
}

const albums = (n: number) => `${n} ${n === 1 ? 'album' : 'albums'}`;
const songs = (n: number) => `${n} ${n === 1 ? 'song' : 'songs'}`;

/** What an album press filed and why it left the rest out, shortly. */
export function pressMessage(result: PlaylistRequestResultV3): string {
	const asked =
		result.requested > 0
			? `Asked for ${albums(result.requested)}${result.needs_approval ? ', waiting for approval' : ''}.`
			: 'Nothing new to ask for.';
	const left = [
		[result.in_library, 'in library'],
		[result.already_requested, 'already asked for'],
		[result.rejected_before, 'rejected before'],
		[result.over_cap, 'over the 200 limit'],
		[result.over_quota, 'over your quota']
	] as const;
	const skipped = left.filter(([n]) => n > 0).map(([n, why]) => `${n} ${why}`);
	return skipped.length > 0 ? `${asked} Left out: ${skipped.join(', ')}.` : asked;
}

/** What a song press filed (or queued) and why it left the rest out, shortly. */
export function trackPressMessage(result: PlaylistTrackRequestResultV3): string {
	if (result.state === 'queued') {
		return `Requesting ${songs(result.total)} in the background...`;
	}
	const asked =
		result.requested > 0
			? `Asked for ${songs(result.requested)}${result.needs_approval ? ', waiting for approval' : ''}.`
			: 'Nothing new to ask for.';
	const left = [
		[result.in_library, 'in library'],
		[result.already_requested, 'already asked for'],
		[result.rejected_before, 'rejected before'],
		[result.over_cap, 'over the 200 limit'],
		[result.over_quota, 'over your quota'],
		[result.unresolved, 'not matched on their album']
	] as const;
	const skipped = left.filter(([n]) => n > 0).map(([n, why]) => `${n} ${why}`);
	return skipped.length > 0 ? `${asked} Left out: ${skipped.join(', ')}.` : asked;
}
