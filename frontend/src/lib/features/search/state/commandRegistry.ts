// Command & music-link registry for the Crate Command Slip (Cmd/Ctrl+K and /).
// Builds role-filtered navigation entries from `navItems.ts` and
// `settingsPages.ts`, client-side theme/player actions, and pure URL-based
// recognition for Spotify, MusicBrainz, ListenBrainz, and YouTube links.
import { canSee, navItems, type NavViewer } from '$lib/shell/navItems';
import {
	PROFILE_SECTIONS,
	SETTINGS_GROUPS,
	SETTINGS_PAGES,
	profileHref,
	settingsPageHref,
	type ProfileBlockId,
	type ProfileSectionId,
	type SettingsBlockId,
	type SettingsPageId
} from '$lib/features/settings/state/settingsPages';
import { PROFILE_AREA } from '$lib/features/settings/components/profileSearch';
import { settingsArea } from '$lib/features/settings/components/settingsSearch';
import type { ThemePreference } from '$lib/stores/theme.svelte';
import { withBasePath } from '$lib/utils/basePath';
import { albumHref, artistHref } from '$lib/utils/entityRoutes';
import { isValidMbid } from '$lib/utils/formatting';

export type MusicLinkSource = 'spotify' | 'musicbrainz' | 'listenbrainz' | 'youtube';

export type MusicLinkKind =
	| 'track'
	| 'album'
	| 'artist'
	| 'playlist'
	| 'release-group'
	| 'release'
	| 'recording'
	| 'video'
	| 'link';

export interface DetectedMusicLink {
	source: MusicLinkSource;
	kind: MusicLinkKind;
	/** Primary title shown on the top action card. */
	label: string;
	/** Mono detail shown beneath the title (MBID or cleaned URL). */
	subtitle: string;
	/** Short action cue on the right of the card. */
	actionLabel: string;
	/** In-app href (already wrapped with `withBasePath`). */
	href: string;
	/** True when routing straight to an album or artist entity page. */
	direct: boolean;
}

export type CommandGroup = 'navigate' | 'action';

export type CommandActionId =
	| 'theme:dark'
	| 'theme:light'
	| 'theme:midnight'
	| 'player:toggle-play'
	| 'player:toggle-shuffle'
	| 'player:drawer-queue'
	| 'player:drawer-lyrics'
	| 'player:drawer-eq';

export type CommandIconKind = 'nav' | 'settings' | 'profile' | 'theme' | 'playback' | 'drawer';

export interface CommandEntry {
	id: string;
	group: CommandGroup;
	label: string;
	/** Short mono location crumb (e.g. "Page", "Settings / Library", "Theme"). */
	where: string;
	/** Lowercase searchable words. */
	keywords: string;
	/** In-app route (with base path) when `group === 'navigate'`. */
	href?: string;
	/** Client-side action id when `group === 'action'`. */
	actionId?: CommandActionId;
	/** Optional right-hand status badge (e.g. "Active", "Playing", "On"). */
	statusHint?: string;
	/** Included in the empty-state quick jumps list. */
	quickJump?: boolean;
	/** Priority bias (lower ranks higher among equal match tiers). */
	priority: number;
	iconKind: CommandIconKind;
}

export interface PlayerCommandState {
	/** True when a track or queue is loaded in `playerStore`. */
	hasTrack: boolean;
	/** True when audio is actively playing. */
	isPlaying: boolean;
	/** True when shuffle is active. */
	shuffleEnabled: boolean;
	/** True when a PlayerDrawer host (player bar or Listening Room) is mounted. */
	canOpenDrawer: boolean;
}

export interface CommandRegistryContext {
	viewer: NavViewer;
	theme: ThemePreference;
	player: PlayerCommandState;
	/** False when signed out; defaults to true inside the authenticated shell. */
	signedIn?: boolean;
}

const QUICK_JUMP_NAV_IDS = new Set([
	'home',
	'discover',
	'library',
	'playlists',
	'downloads',
	'settings'
]);

const MANAGEMENT_TABS: readonly {
	id: string;
	label: string;
	tab: string;
	keywords: string;
}[] = [
	{
		id: 'mgmt:rules',
		label: 'Rules',
		tab: 'rules',
		keywords: 'library management rules naming tags artwork automation presets'
	},
	{
		id: 'mgmt:genres',
		label: 'Genres',
		tab: 'genres',
		keywords: 'library management genres mapping catalog queue'
	},
	{
		id: 'mgmt:activity',
		label: 'Activity',
		tab: 'activity',
		keywords: 'library management activity history scans undo'
	}
];

function stripHttpProtocol(url: URL): string {
	const path = url.pathname === '/' ? '' : url.pathname;
	return `${url.hostname}${path}${url.search}`;
}

/**
 * Recognizes pasted Spotify, MusicBrainz, ListenBrainz, and YouTube URLs using
 * pure `new URL()` parsing (no regex backtracking, no network access).
 *
 * Note: `GET /api/v3/albums/{id}/basic` only accepts release-group MBIDs, so
 * MusicBrainz `/release/<uuid>` and `/recording/<uuid>` links route through
 * `/search?q=<uuid>`, while `/release-group/<uuid>` and `/artist/<uuid>`
 * navigate directly to their entity pages.
 */
export function detectMusicLink(raw: string): DetectedMusicLink | null {
	const trimmed = raw.trim();
	if (!trimmed || /\s/.test(trimmed)) return null;

	let url: URL;
	try {
		url = new URL(trimmed);
	} catch {
		return null;
	}

	if (url.protocol !== 'http:' && url.protocol !== 'https:') return null;

	const host = url.hostname.toLowerCase().replace(/^www\./, '');
	const segments = url.pathname.split('/').filter(Boolean);

	// Spotify: open.spotify.com/[intl-xx/]{track,album,artist,playlist}/<id>
	if (host === 'open.spotify.com') {
		const rest = segments[0]?.toLowerCase().startsWith('intl-') ? segments.slice(1) : segments;
		const kind = rest[0]?.toLowerCase();
		const id = rest[1]?.trim();
		if (!id) return null;

		if (kind === 'playlist') {
			return {
				source: 'spotify',
				kind: 'playlist',
				label: 'Import Spotify playlist',
				subtitle: stripHttpProtocol(url),
				actionLabel: 'Open import',
				href: withBasePath('/playlists/spotify'),
				direct: true
			};
		}

		if (kind === 'track' || kind === 'album' || kind === 'artist') {
			return {
				source: 'spotify',
				kind,
				label: `Search this Spotify ${kind}`,
				subtitle: stripHttpProtocol(url),
				actionLabel: 'Search link',
				href: withBasePath(`/search?q=${encodeURIComponent(trimmed)}`),
				direct: false
			};
		}
		return null;
	}

	// MusicBrainz: musicbrainz.org/{release-group,release,artist,recording}/<uuid>
	if (host === 'musicbrainz.org' || host === 'beta.musicbrainz.org') {
		const kind = segments[0]?.toLowerCase();
		const mbid = segments[1]?.trim();
		if (!mbid || !isValidMbid(mbid)) return null;
		const normalizedMbid = mbid.toLowerCase();

		if (kind === 'release-group') {
			return {
				source: 'musicbrainz',
				kind: 'release-group',
				label: 'Open MusicBrainz album',
				subtitle: normalizedMbid,
				actionLabel: 'Open album',
				href: albumHref(normalizedMbid),
				direct: true
			};
		}

		if (kind === 'artist') {
			return {
				source: 'musicbrainz',
				kind: 'artist',
				label: 'Open MusicBrainz artist',
				subtitle: normalizedMbid,
				actionLabel: 'Open artist',
				href: artistHref(normalizedMbid),
				direct: true
			};
		}

		if (kind === 'release') {
			return {
				source: 'musicbrainz',
				kind: 'release',
				label: 'Search MusicBrainz release',
				subtitle: normalizedMbid,
				actionLabel: 'Search release',
				href: withBasePath(`/search?q=${encodeURIComponent(normalizedMbid)}`),
				direct: false
			};
		}

		if (kind === 'recording') {
			return {
				source: 'musicbrainz',
				kind: 'recording',
				label: 'Search MusicBrainz recording',
				subtitle: normalizedMbid,
				actionLabel: 'Search recording',
				href: withBasePath(`/search?q=${encodeURIComponent(normalizedMbid)}`),
				direct: false
			};
		}

		return null;
	}

	// ListenBrainz: listenbrainz.org/<path>
	if (host === 'listenbrainz.org') {
		if (segments.length === 0) return null;
		return {
			source: 'listenbrainz',
			kind: 'link',
			label: 'Search this ListenBrainz link',
			subtitle: stripHttpProtocol(url),
			actionLabel: 'Search link',
			href: withBasePath(`/search?q=${encodeURIComponent(trimmed)}`),
			direct: false
		};
	}

	// YouTube: youtube.com/watch?v=... | music.youtube.com/watch?v=... | youtu.be/<id>
	if (host === 'youtu.be') {
		const id = segments[0]?.trim();
		if (!id) return null;
		return {
			source: 'youtube',
			kind: 'video',
			label: 'Search this YouTube link',
			subtitle: stripHttpProtocol(url),
			actionLabel: 'Search link',
			href: withBasePath(`/search?q=${encodeURIComponent(trimmed)}`),
			direct: false
		};
	}

	if (host === 'youtube.com' || host === 'm.youtube.com' || host === 'music.youtube.com') {
		const isWatch =
			segments[0]?.toLowerCase() === 'watch' && Boolean(url.searchParams.get('v')?.trim());
		if (!isWatch) return null;
		return {
			source: 'youtube',
			kind: 'video',
			label: 'Search this YouTube link',
			subtitle: stripHttpProtocol(url),
			actionLabel: 'Search link',
			href: withBasePath(`/search?q=${encodeURIComponent(trimmed)}`),
			direct: false
		};
	}

	return null;
}

/**
 * Builds the full role-filtered command list from `navItems.ts`,
 * `settingsPages.ts` (Settings pages/blocks strictly admin-gated, Profile
 * sections/blocks for all signed-in users), plus theme and playback actions.
 */
export function buildCommandEntries(ctx: CommandRegistryContext): CommandEntry[] {
	const { viewer, theme, player, signedIn = true } = ctx;
	const entries: CommandEntry[] = [];

	// 1. Primary navigation destinations from `navItems.ts`.
	for (const item of navItems) {
		if (!item.href || !canSee(item, viewer)) continue;
		entries.push({
			id: `nav:${item.id}`,
			group: 'navigate',
			label: item.label,
			where: 'Page',
			keywords: `${item.label} ${item.id.replaceAll('-', ' ')} page go to`.toLowerCase(),
			href: withBasePath(item.href),
			quickJump: QUICK_JUMP_NAV_IDS.has(item.id),
			priority: 0,
			iconKind: item.id === 'settings' ? 'settings' : 'nav'
		});
	}

	// Signed-in personal destinations that sit outside `navItems`.
	if (signedIn) {
		entries.push({
			id: 'nav:profile',
			group: 'navigate',
			label: 'Profile',
			where: 'Page',
			keywords: 'profile account preferences appearance scrobbling'.toLowerCase(),
			href: withBasePath('/profile'),
			quickJump: false,
			priority: 0,
			iconKind: 'profile'
		});
		entries.push({
			id: 'nav:your-year',
			group: 'navigate',
			label: 'Your year',
			where: 'Page',
			keywords: 'your year needle drop wrapped stats review listening'.toLowerCase(),
			href: withBasePath('/your-year'),
			quickJump: false,
			priority: 1,
			iconKind: 'nav'
		});
	}

	// Admin Library Management sub-tabs (`> rules`, `> genres`, `> activity`).
	if (viewer.isAdmin) {
		for (const tab of MANAGEMENT_TABS) {
			entries.push({
				id: tab.id,
				group: 'navigate',
				label: tab.label,
				where: 'Library Management',
				keywords: tab.keywords,
				href: withBasePath(`/library/management?tab=${tab.tab}`),
				quickJump: false,
				priority: 1,
				iconKind: 'settings'
			});
		}
	}

	// 2. Client-side actions: Theme switcher (always available).
	const themes: readonly { id: 'dark' | 'light' | 'midnight'; label: string; words: string }[] = [
		{ id: 'dark', label: 'Switch theme to Dark', words: 'theme dark mode acid black appearance' },
		{ id: 'light', label: 'Switch theme to Light', words: 'theme light mode paper day appearance' },
		{
			id: 'midnight',
			label: 'Switch theme to Midnight',
			words: 'theme midnight mode dark paper night appearance'
		}
	];
	for (const t of themes) {
		entries.push({
			id: `action:theme:${t.id}`,
			group: 'action',
			label: t.label,
			where: 'Theme',
			keywords: t.words,
			actionId: `theme:${t.id}`,
			statusHint: theme === t.id ? 'Active' : undefined,
			priority: 0,
			iconKind: 'theme'
		});
	}

	// 3. Playback actions: shown only when a track/queue is active (never breaks when idle).
	if (player.hasTrack) {
		entries.push({
			id: 'action:player:toggle-play',
			group: 'action',
			label: player.isPlaying ? 'Pause playback' : 'Resume playback',
			where: 'Player',
			keywords: 'play pause toggle playback music audio resume',
			actionId: 'player:toggle-play',
			statusHint: player.isPlaying ? 'Playing' : 'Paused',
			priority: 0,
			iconKind: 'playback'
		});
		entries.push({
			id: 'action:player:toggle-shuffle',
			group: 'action',
			label: player.shuffleEnabled ? 'Turn shuffle off' : 'Turn shuffle on',
			where: 'Player',
			keywords: 'shuffle random order queue playback toggle',
			actionId: 'player:toggle-shuffle',
			statusHint: player.shuffleEnabled ? 'On' : 'Off',
			priority: 0,
			iconKind: 'playback'
		});
	}

	// 4. PlayerDrawer tab actions: shown only when a drawer host is mounted.
	if (player.canOpenDrawer) {
		entries.push(
			{
				id: 'action:player:drawer-queue',
				group: 'action',
				label: 'Open Queue',
				where: 'Player drawer',
				keywords: 'queue up next tracks player drawer',
				actionId: 'player:drawer-queue',
				priority: 0,
				iconKind: 'drawer'
			},
			{
				id: 'action:player:drawer-lyrics',
				group: 'action',
				label: 'Open Lyrics',
				where: 'Player drawer',
				keywords: 'lyrics words song synced player drawer',
				actionId: 'player:drawer-lyrics',
				priority: 0,
				iconKind: 'drawer'
			},
			{
				id: 'action:player:drawer-eq',
				group: 'action',
				label: 'Open Equalizer (EQ)',
				where: 'Player drawer',
				keywords: 'eq equalizer bands sound audio player drawer',
				actionId: 'player:drawer-eq',
				priority: 0,
				iconKind: 'drawer'
			}
		);
	}

	// 5. Settings pages and blocks: strictly admin-gated.
	if (viewer.isAdmin) {
		for (const [pageId, page] of Object.entries(SETTINGS_PAGES) as [
			SettingsPageId,
			(typeof SETTINGS_PAGES)[SettingsPageId]
		][]) {
			const groupLabel = SETTINGS_GROUPS[page.group];
			entries.push({
				id: `settings-page:${pageId}`,
				group: 'navigate',
				label: page.label,
				where: `Settings / ${groupLabel}`,
				keywords:
					`${page.label} ${groupLabel} settings ${pageId.replaceAll('-', ' ')}`.toLowerCase(),
				href: settingsPageHref(pageId),
				priority: 2,
				iconKind: 'settings'
			});
		}

		const area = settingsArea(true);
		for (const [blockId, block] of Object.entries(area.blocks) as [
			SettingsBlockId,
			NonNullable<(typeof area.blocks)[SettingsBlockId]>
		][]) {
			if (!area.opens(blockId)) continue;
			const place = area.place(blockId);
			const subWords = (block.settings ?? [])
				.map(([label, words]) => `${label} ${words ?? ''}`)
				.join(' ');
			entries.push({
				id: `settings-block:${blockId}`,
				group: 'navigate',
				label: block.label,
				where: place.where,
				keywords:
					`${block.label} ${block.words ?? ''} ${place.page} ${place.words ?? ''} ${subWords}`.toLowerCase(),
				href: area.href(blockId),
				priority: 3,
				iconKind: 'settings'
			});
		}
	}

	// 6. Profile sections and blocks: available to all signed-in users.
	if (signedIn) {
		for (const [sectionId, section] of Object.entries(PROFILE_SECTIONS) as [
			ProfileSectionId,
			(typeof PROFILE_SECTIONS)[ProfileSectionId]
		][]) {
			entries.push({
				id: `profile-section:${sectionId}`,
				group: 'navigate',
				label: section.label,
				where: 'Profile',
				keywords: `${section.label} profile ${sectionId.replaceAll('-', ' ')}`.toLowerCase(),
				href: profileHref(sectionId),
				priority: 2,
				iconKind: 'profile'
			});
		}

		for (const [blockId, block] of Object.entries(PROFILE_AREA.blocks) as [
			ProfileBlockId,
			NonNullable<(typeof PROFILE_AREA.blocks)[ProfileBlockId]>
		][]) {
			const place = PROFILE_AREA.place(blockId);
			const subWords = (block.settings ?? [])
				.map(([label, words]) => `${label} ${words ?? ''}`)
				.join(' ');
			entries.push({
				id: `profile-block:${blockId}`,
				group: 'navigate',
				label: block.label,
				where: place.where,
				keywords:
					`${block.label} ${block.words ?? ''} ${place.page} ${place.words ?? ''} ${subWords}`.toLowerCase(),
				href: PROFILE_AREA.href(blockId),
				priority: 3,
				iconKind: 'profile'
			});
		}
	}

	return entries;
}

/** Empty-state quick jumps derived from the viewer's accessible navigation items. */
export function getQuickJumps(entries: readonly CommandEntry[]): CommandEntry[] {
	return entries.filter((entry) => entry.quickJump);
}

function wordsOf(text: string): string[] {
	return text
		.toLowerCase()
		.split(/[^\p{L}\p{N}]+/u)
		.filter(Boolean);
}

/** Ordered subsequence match score (lower is tighter), or null when not a subsequence. */
function subsequenceScore(needle: string, haystack: string): number | null {
	let pos = 0;
	let first = -1;
	let gaps = 0;
	for (let i = 0; i < needle.length; i += 1) {
		const idx = haystack.indexOf(needle[i], pos);
		if (idx === -1) return null;
		if (first === -1) first = idx;
		else gaps += idx - pos;
		pos = idx + 1;
	}
	return first * 2 + gaps;
}

export interface FilterCommandsOptions {
	/** When true (e.g. `>` mode), empty query returns actions and top destinations. */
	commandMode?: boolean;
	/** Maximum number of entries to return. */
	limit?: number;
}

/**
 * Ranks and filters commands using word-prefix, substring, and tight
 * subsequence fuzzy matching.
 */
export function filterCommands(
	entries: readonly CommandEntry[],
	rawQuery: string,
	options: FilterCommandsOptions = {}
): CommandEntry[] {
	const { commandMode = false, limit = 12 } = options;
	const stripped = rawQuery.trim().replace(/^>\s*/, '').trim();

	if (!stripped) {
		if (!commandMode) return [];
		const actions = entries.filter((entry) => entry.group === 'action');
		const topPages = entries.filter((entry) => entry.group === 'navigate' && entry.priority <= 1);
		return [...actions, ...topPages].slice(0, limit);
	}

	const phrase = stripped.toLowerCase();
	const typedWords = wordsOf(phrase);
	if (typedWords.length === 0) return [];

	const scored: { entry: CommandEntry; score: number }[] = [];

	for (const entry of entries) {
		const labelLower = entry.label.toLowerCase();
		const labelWords = wordsOf(labelLower);
		const allText = `${labelLower} ${entry.where.toLowerCase()} ${entry.keywords}`;
		const allWords = wordsOf(allText);

		let tier: number | null = null;
		let subPenalty = 0;

		if (labelLower.startsWith(phrase)) {
			tier = 0;
		} else if (typedWords.every((w) => labelWords.some((lw) => lw.startsWith(w)))) {
			tier = 1;
		} else if (labelLower.includes(phrase)) {
			tier = 2;
		} else if (typedWords.every((w) => allWords.some((aw) => aw.startsWith(w)))) {
			tier = 3;
		} else if (typedWords.every((w) => allText.includes(w))) {
			tier = 4;
		} else if (typedWords.length === 1 && phrase.length >= 2) {
			const sub = subsequenceScore(phrase, labelLower);
			if (sub !== null && sub <= 14) {
				tier = 5;
				subPenalty = sub * 0.01;
			}
		}

		if (tier === null) continue;

		// In `>` mode give actions a small lift; always respect entry priority.
		const actionBonus = commandMode && entry.group === 'action' ? -0.25 : 0;
		const score = tier * 10 + entry.priority + actionBonus + subPenalty;
		scored.push({ entry, score });
	}

	scored.sort((a, b) => a.score - b.score || a.entry.label.localeCompare(b.entry.label));
	return scored.slice(0, limit).map((item) => item.entry);
}
