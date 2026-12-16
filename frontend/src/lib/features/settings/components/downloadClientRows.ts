// What a download client's folded row on Settings > Download Client says:
// its chip (Connected, Not reachable, Off, Not set up, or Needs you when
// something waits on the person) and its value line, from the reads the page
// makes anyway. The saved settings answer at once; the chip waits for the
// live status, which can be slow, and the value never does. Deemix's words are here too, as its form tells the same.
import type { DownloadClientConfig } from '$lib/features/downloads/queries/DownloadClientQueries.svelte';
import type {
	DeemixConnectionSettings,
	DeemixQuality,
	DeemixStatus,
	DeemixWarning,
	NzbgetConnectionSettings,
	SabnzbdConnectionSettings,
	UsenetClientTestResult
} from '$lib/features/downloads/queries/DownloadClientsQueries.svelte';
import type { components } from '$lib/api/v3/openapi';

type SlskdStatus = components['schemas']['SlskdStatusResponse'];

export interface ClientRow {
	/** Null while the client's live status is still being read. */
	chip: { label: string; tone: 'success' | 'warning' | 'neutral' } | null;
	/** The value line: what it is, then a quieter part. */
	value: string;
	quiet?: string;
}

const QUALITY: Record<DeemixQuality, string> = {
	flac: 'FLAC 16-bit',
	mp3_320: 'MP3 320',
	mp3_128: 'MP3 128'
};

const WARNING: Record<DeemixWarning, string> = {
	overwrite_off: 'Set Overwrite files to Yes in Deemix.',
	fallback_on: 'Deemix may lower quality. Turn off its fallback options.',
	single_user_off: "Keep Deemix's single-user mode on.",
	command_set: 'Deemix runs a command after downloads; it may move files DroppedNeedle needs.',
	mount_unusable: "Deemix's downloads folder is missing or not writable.",
	mount_overlaps: "Deemix's downloads folder overlaps another folder DroppedNeedle uses.",
	mapping_wrong: "Deemix's downloads aren't in the Downloads folder here. Check the mount.",
	quality_not_taken: "Your quality settings don't allow your Deezer account's quality."
};

/** The first thing to change in Deemix: the server's warnings come in a fixed order. */
export function deemixWarning(live: DeemixStatus | null | undefined): string | null {
	const first = live?.warnings[0];
	if (!first) return null;
	if (first === 'quality_not_taken' && live?.account_quality) {
		return `Your Deezer account gives ${QUALITY[live.account_quality]}; your quality settings don't allow it.`;
	}
	return WARNING[first];
}

export function deemixSummary(live: DeemixStatus): string {
	if (!live.reachable || !live.deezer_reachable || !live.signed_in) return live.message;
	const version = live.webui_version ? ` · v${live.webui_version}` : '';
	const account = live.account_quality ? ` · Deezer account: ${QUALITY[live.account_quality]}` : '';
	return `Connected${version}${account}`;
}

const NOT_SET_UP = { label: 'Not set up', tone: 'neutral' } as const;
const OFF = { label: 'Off', tone: 'neutral' } as const;
const CONNECTED = { label: 'Connected', tone: 'success' } as const;
const UNREACHABLE = { label: 'Not reachable', tone: 'warning' } as const;
const NEEDS_YOU = { label: 'Needs you', tone: 'warning' } as const;

export function slskdRow(
	config: DownloadClientConfig | undefined,
	status: SlskdStatus | undefined
): ClientRow | null {
	if (!config) return null;
	if (!config.url.trim()) return { chip: NOT_SET_UP, value: 'Soulseek' };
	if (!config.enabled) return { chip: OFF, value: 'Soulseek', quiet: config.url };
	if (!status) return { chip: null, value: 'Soulseek', quiet: config.url };
	if (!status.reachable) return { chip: UNREACHABLE, value: status.message || 'Not reachable' };
	if (status.mount && !status.mount.ok) {
		return { chip: NEEDS_YOU, value: "Can't reach slskd's downloads folder" };
	}
	return { chip: CONNECTED, value: 'Soulseek', quiet: status.version ? `v${status.version}` : '' };
}

export function usenetRow(
	config: SabnzbdConnectionSettings | NzbgetConnectionSettings | undefined,
	status: Pick<UsenetClientTestResult, 'valid' | 'version' | 'message'> | undefined,
	hasIndexer: boolean | null
): ClientRow | null {
	if (!config) return null;
	if (!config.url.trim()) return { chip: NOT_SET_UP, value: 'Usenet' };
	if (!config.enabled) return { chip: OFF, value: 'Usenet', quiet: config.url };
	if (hasIndexer === false)
		return { chip: NEEDS_YOU, value: 'Add an indexer: with none it stays idle' };
	if (!status) return { chip: null, value: 'Usenet', quiet: config.url };
	if (!status.valid) return { chip: UNREACHABLE, value: status.message || 'Not reachable' };
	return { chip: CONNECTED, value: 'Usenet', quiet: status.version ? `v${status.version}` : '' };
}

export function deemixRow(
	config: DeemixConnectionSettings | undefined,
	status: DeemixStatus | undefined
): ClientRow | null {
	if (!config) return null;
	if (!config.url.trim()) return { chip: NOT_SET_UP, value: 'Deezer' };
	if (!config.enabled) return { chip: OFF, value: 'Deezer', quiet: config.url };
	if (!status) return { chip: null, value: 'Deezer', quiet: config.url };
	if (!status.reachable) return { chip: UNREACHABLE, value: status.message || 'Not reachable' };
	const warning = deemixWarning(status);
	if (warning) return { chip: NEEDS_YOU, value: warning };
	if (!status.deezer_reachable || !status.signed_in) {
		return { chip: NEEDS_YOU, value: status.message };
	}
	return {
		chip: CONNECTED,
		value: 'Deezer',
		quiet: status.account_quality ? `${QUALITY[status.account_quality]} account` : ''
	};
}
