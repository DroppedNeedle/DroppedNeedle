import type { components } from '$lib/api/v3/openapi';
import { formatBytes } from '$lib/utils/formatting';
import { PROVIDER_NAMES } from '$lib/utils/serviceError';
import {
	settingsPagePath,
	settingsPath,
	type SettingsBlockId
} from '$lib/features/settings/state/settingsPages';
import type { Problem } from '../queries/problems.svelte';

type DownloadClientIssue = components['schemas']['DownloadClientIssue'];

/** What one row says and where it is fixed. */
export interface ProblemView {
	sentence: string;
	detail: string | null;
	/** In-app path of the page that fixes it, before the base path. */
	fixHref: string | null;
}

// Each download client's name, by the block that sets it up.
const CLIENTS = {
	slskd: 'slskd',
	sabnzbd: 'SABnzbd',
	nzbget: 'NZBGet',
	deemix: 'Deemix'
} satisfies Partial<Record<SettingsBlockId, string>>;

const isClient = (subject: string | null | undefined): subject is keyof typeof CLIENTS =>
	!!subject && Object.hasOwn(CLIENTS, subject);
const DOWNLOADS = settingsPagePath('sources');
const BACKUPS = settingsPagePath('backups');

/**
 * The page each stored settings section is edited on, by the key the server
 * names it with (each section's `KEY`). `_internal` holds the ids the app
 * mints for itself and no page edits it, so its row has no Fix. A gate in
 * `server/gates` fails when this list and the server's sections differ.
 */
const SECTION_FIX: Record<string, string | null> = {
	library_settings: settingsPath('library-folders'),
	library_scan_schedule: settingsPath('scanning'),
	library_scan_filesystem_watcher: settingsPath('scanning'),
	library_import_folder: settingsPath('import-folder'),
	library_sound_analysis: settingsPath('sound-analysis'),
	lyrics_settings: settingsPath('online-lyrics'),
	edition_preferences: settingsPath('edition-choice'),
	download_client: settingsPath('slskd'),
	download_clients: settingsPath('sabnzbd'),
	deemix: settingsPath('deemix'),
	download_policy: settingsPath('quality'),
	source_priority: settingsPath('source-order'),
	wanted: settingsPath('failed-requests'),
	indexers: settingsPath('usenet-search'),
	usenet_search_backend: settingsPath('usenet-search'),
	prowlarr: settingsPath('usenet-search'),
	lidarr_import: settingsPath('lidarr-import'),
	notifications: settingsPath('notifications'),
	connect_apps: settingsPath('music-apps'),
	app_connect: settingsPath('sign-in-from-apps'),
	sonos_settings: settingsPath('sonos'),
	jellyfin_settings: settingsPath('jellyfin'),
	navidrome_settings: settingsPath('navidrome'),
	plex_settings: settingsPath('plex'),
	youtube_settings: settingsPath('youtube'),
	lastfm_settings: settingsPath('lastfm'),
	listenbrainz_settings: settingsPath('listenbrainz'),
	spotify_settings: settingsPath('spotify'),
	events: settingsPath('live-events'),
	get_it: settingsPath('buy-links'),
	user_preferences: settingsPath('release-types'),
	appearance: settingsPath('site-css'),
	personalization: settingsPath('home-layout'),
	custom_cards: settingsPath('code-cards'),
	musicbrainz_settings: settingsPath('musicbrainz-source'),
	backups: settingsPath('backup-schedule'),
	security_settings: settingsPagePath('sign-in'),
	new_accounts: settingsPath('new-accounts'),
	public_address: settingsPath('public-address'),
	oidc_settings: settingsPath('single-sign-on'),
	plugins: settingsPath('installed-plugins'),
	wrapped_settings: settingsPath('wrapped-api'),
	advanced_settings: settingsPath('artist-images'),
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
	data: BACKUPS,
	library: settingsPath('library-folders'),
	import_folder: settingsPath('import-folder'),
	recycle_bin: '/library/management',
	downloads: DOWNLOADS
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
	return isClient(subject) ? CLIENTS[subject] : (subject ?? 'A download client');
}

function clientFix(subject: string | null | undefined): string {
	return isClient(subject) ? settingsPath(subject) : DOWNLOADS;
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
				fixHref: settingsPath('diagnostics')
			};
		case 'download_client_down':
			return {
				sentence: `${client(subject)} isn't answering.`,
				detail: null,
				fixHref: clientFix(subject)
			};
		case 'download_folder_unusable':
			return {
				sentence: `${client(subject)}'s downloads folder can't be used.`,
				detail: null,
				fixHref: clientFix(subject)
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
				fixHref: settingsPath('import-folder')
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
				fixHref: BACKUPS
			};
		case 'backup_failing':
			return {
				sentence:
					subject === 'BACKUP_NO_ROOM'
						? 'The nightly backup has no room.'
						: 'The nightly backup found the database damaged.',
				detail: null,
				fixHref: BACKUPS
			};
		case 'jobs_failed':
			return {
				sentence:
					`${problem.count} ${subject ?? ''} ${problem.count === 1 ? 'job' : 'jobs'} failed today.`.replace(
						/\s+/g,
						' '
					),
				detail: null,
				fixHref: settingsPath('diagnostics')
			};
		case 'download_client_setup':
			return {
				sentence: `${client(subject)} is on but not set up.`,
				detail: null,
				fixHref: clientFix(subject)
			};
		case 'download_client_not_signed_in':
			return {
				sentence:
					subject === 'deemix'
						? "Deemix isn't signed in to Deezer. Sign in on Deemix's page."
						: `${client(subject)} isn't signed in.`,
				detail: null,
				fixHref: clientFix(subject)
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
				fixHref: settingsPath('backup-schedule')
			};
		case 'database_in_memory':
			return {
				sentence: 'The database is in memory. Nothing survives a restart.',
				detail: null,
				fixHref: BACKUPS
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
				fixHref: settingsPath('diagnostics')
			};
		case 'provider_degraded':
			return {
				sentence: `${(subject && PROVIDER_NAMES[subject]) ?? subject ?? 'An outside service'} isn't answering.`,
				detail: null,
				fixHref: subject === 'musicbrainz' ? settingsPath('musicbrainz-source') : null
			};
		case 'audio_health_attention':
			return {
				sentence: `${problem.count} ${problem.count === 1 ? 'track needs' : 'tracks need'} an audio health check.`,
				detail: null,
				fixHref: '/library/management?tab=audio-health'
			};
	}
}

const CLIENT_ISSUE_KINDS = {
	not_set_up: { kind: 'download_client_setup', severity: 'warning' },
	unreachable: { kind: 'download_client_down', severity: 'broken' },
	not_signed_in: { kind: 'download_client_not_signed_in', severity: 'broken' },
	folder_unusable: { kind: 'download_folder_unusable', severity: 'broken' }
} as const satisfies Record<
	DownloadClientIssue['kind'],
	{ kind: Problem['kind']; severity: Problem['severity'] }
>;

/** The sentence and Fix page for one blocking download client issue. */
export function describeDownloadClientIssue(issue: DownloadClientIssue): ProblemView {
	const mapped = CLIENT_ISSUE_KINDS[issue.kind];
	return describeProblem({
		kind: mapped.kind,
		severity: mapped.severity,
		subject: issue.client,
		count: 1,
		since_at: null,
		accept_folder: null,
		stale: false
	});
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
