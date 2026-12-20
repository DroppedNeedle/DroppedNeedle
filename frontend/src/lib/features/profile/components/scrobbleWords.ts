// What Profile's Scrobbling rows say about an account and the history kept:
// the health line from the scrobble status, the chip a closed row shows for
// it, and the line about the listening history.
import type { ServiceScrobbleStatus } from '$lib/features/profile/queries/scrobble-preferences.svelte';
import type { ListeningHistory } from '$lib/features/profile/queries/listening-history.svelte';
import type {
	MyScrobbleServer,
	ScrobblerProblem
} from '$lib/features/profile/queries/scrobble-servers.svelte';

/** The note under a linked server that could not check the token (404/405). */
export const SERVER_UNCHECKED_NOTE =
	"This server can't check tokens. Your first play will confirm it.";

/** What a delivery problem on a custom scrobble server means, in one line. */
export function serverProblemText(problem: ScrobblerProblem | null | undefined): string | null {
	switch (problem) {
		case 'token_refused':
			return 'Token rejected · add it again';
		case 'token_unreadable':
			return "Token can't be read after a key reset · add it again";
		case 'address_changed':
			return "The server's address changed · add your token again";
		case 'address_wrong':
			return 'The server address looks wrong';
		case 'unreachable':
			return 'Waiting · server unreachable';
		case 'rate_limited':
			return 'Waiting · rate limited';
		case 'page_answer':
			return 'Waiting · the server answered with a web page';
		case 'listen_refused':
			return 'The server refused the last play';
		default:
			return null;
	}
}

/** One custom server's status line, for its row and its switch description. */
export function serverStatusLine(
	server: Pick<
		MyScrobbleServer,
		'linked' | 'server_on' | 'scrobbling' | 'waiting' | 'last_sent_at' | 'problem'
	>
): string {
	if (!server.server_on) return 'Off on this server';
	if (!server.linked) return serverProblemText(server.problem) ?? 'Not linked';
	const parts = [server.scrobbling ? 'Scrobbling' : 'Not scrobbling'];
	const problem = serverProblemText(server.problem);
	if (problem) parts.push(problem);
	if (server.waiting > 0) {
		parts.push(`${server.waiting} ${server.waiting === 1 ? 'scrobble' : 'scrobbles'} waiting`);
	}
	if (!problem && server.last_sent_at != null) {
		parts.push(`Last sent ${checkedAgo(server.last_sent_at)}`);
	}
	return parts.join(' · ');
}

/** "5 minutes ago", from epoch seconds. */
export function checkedAgo(seconds: number): string {
	const minutes = Math.floor((Date.now() / 1000 - seconds) / 60);
	if (minutes < 1) return 'just now';
	if (minutes < 60) return `${minutes} ${minutes === 1 ? 'minute' : 'minutes'} ago`;
	const hours = Math.floor(minutes / 60);
	if (hours < 24) return `${hours} ${hours === 1 ? 'hour' : 'hours'} ago`;
	const days = Math.floor(hours / 24);
	return `${days} ${days === 1 ? 'day' : 'days'} ago`;
}

export interface Health {
	text: string;
	/** Needs the person: shown as a warning. */
	warn: boolean;
	/** The closed row's chip: words that carry the state. */
	chip: { label: string; tone: 'warning' | 'neutral' } | null;
}

/** The account's scrobble health, or null when there is nothing to say. */
export function scrobbleHealth(
	service: 'lastfm' | 'listenbrainz',
	status: ServiceScrobbleStatus | undefined
): Health | null {
	if (!status) return null;
	if (status.issue === 'session_disconnected') {
		return {
			text:
				service === 'lastfm'
					? 'Session disconnected · reconnect to scrobble'
					: 'Token rejected · reconnect to scrobble',
			warn: true,
			chip: { label: 'Reconnect', tone: 'warning' }
		};
	}
	const waitingLabel =
		status.waiting > 0
			? `${status.waiting} ${status.waiting === 1 ? 'scrobble' : 'scrobbles'} waiting`
			: null;
	if (status.issue === 'server_key_rejected' && waitingLabel) {
		return {
			text: `${waitingLabel} · server API key rejected`,
			warn: true,
			chip: { label: 'Not sending', tone: 'warning' }
		};
	}
	if (status.issue === 'daily_limit' && waitingLabel) {
		return {
			text: `${waitingLabel} · daily limit reached`,
			warn: false,
			chip: { label: 'Waiting', tone: 'neutral' }
		};
	}
	if (status.issue === 'retrying' && waitingLabel) {
		return {
			text: `${waitingLabel} · retrying`,
			warn: false,
			chip: { label: 'Waiting', tone: 'neutral' }
		};
	}
	const lastLabel =
		status.last_scrobbled_at != null
			? `Last scrobbled ${checkedAgo(status.last_scrobbled_at)}`
			: null;
	const text = [lastLabel, waitingLabel].filter(Boolean).join(' · ');
	return text ? { text, warn: false, chip: null } : null;
}

const fromExport = (history: ListeningHistory) => history.source === 'export';

/** Where the kept listening history stands, in one line. */
export function historyLine(history: ListeningHistory): string {
	if (history.state === 'pending' || history.state === 'exporting')
		return 'Importing your ListenBrainz history';
	if (history.state === 'importing')
		return fromExport(history) ? 'Importing your ListenBrainz history' : 'Reading your file';
	if (history.state === 'failed')
		return fromExport(history)
			? "Your ListenBrainz history couldn't be imported."
			: 'Your file could not be read.';
	if (history.state === 'forgotten') return 'Forgotten. Nothing is imported until you ask.';
	const count = history.imported_listens;
	if (count === 0) return 'Nothing imported yet.';
	const listens = `${count.toLocaleString()} ${count === 1 ? 'listen' : 'listens'} from ListenBrainz`;
	return history.account && history.last_synced_at
		? `${listens}, checked ${checkedAgo(history.last_synced_at)}`
		: listens;
}
