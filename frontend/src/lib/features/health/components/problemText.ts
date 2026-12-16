import { formatBytes } from '$lib/utils/formatting';
import { PROVIDER_NAMES } from '$lib/utils/serviceError';
import type { Problem, ProblemSeverity } from '../queries/problems.svelte';

/** What one row says and where it is fixed. */
export interface ProblemView {
	sentence: string;
	detail: string | null;
	/** In-app path of the page that fixes it, before the base path. */
	fixHref: string | null;
}

const CLIENTS: Record<string, string> = {
	slskd: 'slskd',
	sabnzbd: 'SABnzbd',
	nzbget: 'NZBGet',
	deemix: 'Deemix'
};

const settingsTab = (tab: string) => `/settings?tab=${tab}`;

/**
 * The page each stored settings section is edited on, by the key the server
 * names it with (each section's `KEY`). `_internal` holds the ids the app
 * mints for itself and no page edits it, so its row has no Fix. A gate in
 * `server/gates` fails when this list and the server's sections differ.
 */
const SECTION_FIX: Record<string, string | null> = {
	library_settings: settingsTab('library'),
	library_scan_schedule: settingsTab('library'),
	library_scan_filesystem_watcher: settingsTab('library'),
	library_import_folder: settingsTab('library'),
	library_sound_analysis: settingsTab('library'),
	lyrics_settings: settingsTab('library'),
	edition_preferences: settingsTab('editions'),
	download_client: settingsTab('download-client'),
	download_clients: settingsTab('download-client'),
	deemix: settingsTab('download-client'),
	download_policy: settingsTab('download-client'),
	source_priority: settingsTab('download-client'),
	wanted: settingsTab('download-client'),
	indexers: settingsTab('indexers'),
	usenet_search_backend: settingsTab('indexers'),
	prowlarr: settingsTab('indexers'),
	lidarr_import: settingsTab('lidarr-import'),
	connect_apps: settingsTab('connect-apps'),
	app_connect: settingsTab('connect-apps'),
	jellyfin_settings: settingsTab('jellyfin'),
	navidrome_settings: settingsTab('navidrome'),
	plex_settings: settingsTab('plex'),
	youtube_settings: settingsTab('youtube'),
	lastfm_settings: settingsTab('lastfm'),
	listenbrainz_settings: settingsTab('listenbrainz'),
	spotify_settings: settingsTab('spotify'),
	events: settingsTab('events'),
	get_it: settingsTab('get-it'),
	user_preferences: settingsTab('settings'),
	appearance: settingsTab('appearance'),
	personalization: settingsTab('personalization'),
	custom_cards: settingsTab('personalization'),
	musicbrainz_settings: settingsTab('musicbrainz'),
	backups: settingsTab('backups'),
	security_settings: settingsTab('security'),
	public_address: settingsTab('security'),
	oidc_settings: settingsTab('security'),
	plugins: settingsTab('plugins'),
	wrapped_settings: settingsTab('wrapped'),
	advanced_settings: settingsTab('advanced'),
	library_management: '/library/management?tab=rules',
	_internal: null
};

/** Short names for the background loops a person may see here. */
const LOOPS: Record<string, string> = {
	'database-backup': 'Nightly backup',
	'disk-watch': 'Free space watch',
	'acquire-import-folder': 'Import folder',
	'acquire-probe-refresh': 'Download client check'
};

const ROLES: Record<string, string> = {
	data: 'The data disk',
	config: 'The config disk',
	temp: 'The temp disk',
	imports: 'The imports disk',
	library: 'A library disk',
	recycle_bin: 'The recycle bin disk',
	downloads: 'A downloads disk',
	import_folder: 'The import folder disk'
};

const DISK_LOW_FIX: Record<string, string> = {
	data: settingsTab('backups'),
	library: settingsTab('library'),
	import_folder: settingsTab('library'),
	recycle_bin: '/library/management',
	downloads: settingsTab('download-client')
};

function diskDetail(problem: Problem): string | null {
	const disk = problem.disk;
	if (!disk) return null;
	const parts: string[] = [disk.path];
	if (disk.free_bytes != null) {
		const free = formatBytes(disk.free_bytes);
		const space =
			disk.total_bytes != null && disk.total_bytes > 0
				? `${free} free of ${formatBytes(disk.total_bytes)}`
				: `${free} free`;
		const fs =
			disk.filesystem && disk.filesystem !== 'other' && disk.filesystem !== 'unknown'
				? ` (${disk.filesystem})`
				: '';
		parts.push(`${space}${fs}`);
	}
	if (problem.kind === 'disk_low' && problem.subject === 'temp') {
		parts.push('Set TMPDIR to move it.');
	}
	return parts.join(' · ');
}

function client(subject: string | null | undefined): string {
	return (subject && CLIENTS[subject]) ?? subject ?? 'A download client';
}

/** A loop's name as a person reads it. */
export function loopLabel(name: string): string {
	return LOOPS[name] ?? name;
}

/** The sentence and the fix page for one problem. */
export function describeProblem(problem: Problem): ProblemView {
	const subject = problem.subject ?? null;
	switch (problem.kind) {
		case 'settings_unreadable':
			return {
				sentence: `Saved settings don't read (${subject ?? 'a section'}). Save them again.`,
				detail: null,
				fixHref: (subject && SECTION_FIX[subject]) ?? null
			};
		case 'loop_failing':
			return {
				sentence: `${loopLabel(subject ?? 'A background job')} keeps failing.`,
				detail: null,
				fixHref: settingsTab('diagnostics')
			};
		case 'download_client_down':
			return {
				sentence: `${client(subject)} isn't answering.`,
				detail: null,
				fixHref: settingsTab('download-client')
			};
		case 'download_folder_unusable':
			return {
				sentence: `${client(subject)}'s downloads folder can't be used.`,
				detail: null,
				fixHref: settingsTab('download-client')
			};
		case 'recycle_bin_unavailable':
			return {
				sentence: "The recycle bin can't be used. Removals wait.",
				detail: null,
				fixHref: '/library/management'
			};
		case 'import_folder_unusable':
			return {
				sentence: "The import folder can't be used.",
				detail: null,
				fixHref: settingsTab('library')
			};
		case 'publish_needs_attention':
			return {
				sentence: `${problem.count} file ${problem.count === 1 ? 'change needs' : 'changes need'} you.`,
				detail: null,
				fixHref: '/library/management'
			};
		case 'disk_nearly_full':
			return {
				sentence: 'The data disk is nearly full. Backups and uploads stop.',
				detail: diskDetail(problem),
				fixHref: settingsTab('backups')
			};
		case 'backup_failing':
			return {
				sentence:
					subject === 'BACKUP_NO_ROOM'
						? 'The nightly backup has no room.'
						: 'The nightly backup found the database damaged.',
				detail: null,
				fixHref: settingsTab('backups')
			};
		case 'jobs_failed':
			return {
				sentence:
					`${problem.count} ${subject ?? ''} ${problem.count === 1 ? 'job' : 'jobs'} failed today.`.replace(
						/\s+/g,
						' '
					),
				detail: null,
				fixHref: settingsTab('diagnostics')
			};
		case 'download_client_setup':
			return {
				sentence: `${client(subject)} is on but not set up.`,
				detail: null,
				fixHref: settingsTab('download-client')
			};
		case 'disk_low':
			return {
				sentence: `${(subject && ROLES[subject]) ?? 'A disk'} is running low.`,
				detail: diskDetail(problem),
				fixHref: (subject && DISK_LOW_FIX[subject]) ?? null
			};
		case 'backup_old':
			return {
				sentence: 'No nightly backup for two days.',
				detail: null,
				fixHref: settingsTab('backups')
			};
		case 'database_in_memory':
			return {
				sentence: 'The database is in memory. Nothing survives a restart.',
				detail: null,
				fixHref: settingsTab('backups')
			};
		case 'could_not_check':
			return {
				sentence:
					subject === 'folder_checks'
						? "Folder checks didn't answer in time."
						: subject === 'jobs'
							? "Failed jobs couldn't be counted."
							: `${(subject && ROLES[subject]) ?? 'A disk'} couldn't be checked.`,
				detail: diskDetail(problem),
				fixHref: settingsTab('diagnostics')
			};
		case 'provider_degraded':
			return {
				sentence: `${(subject && PROVIDER_NAMES[subject]) ?? subject ?? 'An outside service'} isn't answering.`,
				detail: null,
				fixHref: subject === 'musicbrainz' ? settingsTab('musicbrainz') : null
			};
	}
}

/** "for 3 h", "for 2 d": how long since `sinceAt` (unix ms). */
export function howLong(sinceAt: number | null | undefined, now: number): string | null {
	if (sinceAt == null) return null;
	const minutes = Math.max(0, Math.floor((now - sinceAt) / 60_000));
	if (minutes < 60) return `for ${Math.max(1, minutes)} min`;
	const hours = Math.floor(minutes / 60);
	if (hours < 48) return `for ${hours} h`;
	return `for ${Math.floor(hours / 24)} d`;
}

/** Counts by severity. */
export function countBySeverity(problems: Problem[]): Record<ProblemSeverity, number> {
	const counts: Record<ProblemSeverity, number> = { broken: 0, warning: 0, info: 0 };
	for (const problem of problems) counts[problem.severity] += 1;
	return counts;
}
