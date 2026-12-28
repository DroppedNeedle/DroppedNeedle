// Declarative keyboard shortcut reference catalog for ShortcutCheatSheetModal.
// Imported strictly by the lazy-loaded modal (and unit tests) so zero reference
// prose enters the signed-in Home static bundle.
import { canSee, navItems, type NavViewer } from '$lib/shell/navItems';
import { GO_TO_CHORDS } from '$lib/utils/keyboard';

export type ShortcutToken =
	{ readonly kind: 'key'; readonly text: string } | { readonly kind: 'sep'; readonly text: string };

export interface ShortcutItem {
	readonly id: string;
	readonly tokens: readonly ShortcutToken[];
	readonly label: string;
}

export interface PageShortcutContext {
	readonly id: string;
	readonly label: string;
	readonly hint?: string;
	readonly match: (pathname: string) => boolean;
	readonly items: readonly ShortcutItem[];
}

const k = (text: string): ShortcutToken => ({ kind: 'key', text });
const s = (text: string): ShortcutToken => ({ kind: 'sep', text });

export const GLOBAL_SHORTCUTS = {
	playback: [
		{ id: 'play-pause', tokens: [k('P'), s('or'), k('Space')], label: 'Play or pause' },
		{ id: 'prev-next', tokens: [k('['), s('/'), k(']')], label: 'Previous or next track' },
		{
			id: 'seek',
			tokens: [k('Shift'), s('+'), k('←'), s('/'), k('→')],
			label: 'Seek back or ahead 10s'
		},
		{
			id: 'volume',
			tokens: [k('Shift'), s('+'), k('↑'), s('/'), k('↓')],
			label: 'Volume up or down 5%'
		},
		{ id: 'mute', tokens: [k('M')], label: 'Mute or unmute' },
		{ id: 'drawer-queue', tokens: [k('Q')], label: 'Toggle Queue drawer' },
		{ id: 'drawer-lyrics', tokens: [k('L')], label: 'Toggle Lyrics drawer' },
		{ id: 'drawer-eq', tokens: [k('E')], label: 'Toggle Equalizer (EQ)' }
	] as readonly ShortcutItem[],
	searchAndReference: [
		{
			id: 'command-slip',
			tokens: [k('Cmd/Ctrl'), s('+'), k('K')],
			label: 'Open or close Command Slip'
		},
		{ id: 'quick-search', tokens: [k('/')], label: 'Quick jump and search' },
		{ id: 'shortcut-help', tokens: [k('?')], label: 'Show or hide keyboard shortcuts' },
		{ id: 'escape', tokens: [k('Esc')], label: 'Close dialog or cancel chord' }
	] as readonly ShortcutItem[]
} as const;

export const PAGE_SHORTCUTS: readonly PageShortcutContext[] = [
	{
		id: 'discover',
		label: 'Discover',
		hint: 'Weekly set counter',
		match: (pathname) => pathname === '/discover' || pathname === '/discover/',
		items: [
			{
				id: 'discover-step',
				tokens: [k('←'), s('/'), k('→')],
				label: 'Previous or next album pick'
			},
			{ id: 'discover-keep', tokens: [k('K')], label: 'Keep album' },
			{ id: 'discover-later', tokens: [k('L')], label: 'Save to Later pile' },
			{ id: 'discover-pass', tokens: [k('X')], label: 'Pass on pick' },
			{ id: 'discover-sample', tokens: [k('S')], label: 'Play or stop sample' }
		]
	},
	{
		id: 'sound',
		label: 'Sound Map',
		hint: 'When map canvas is focused',
		match: (pathname) => pathname === '/sound' || pathname.startsWith('/sound/'),
		items: [
			{
				id: 'sound-arrows',
				tokens: [k('←'), k('→'), k('↑'), k('↓')],
				label: 'Step between mapped albums'
			},
			{ id: 'sound-enter', tokens: [k('Enter')], label: 'Focus album inspector actions' },
			{ id: 'sound-esc', tokens: [k('Esc')], label: 'Close album jump search' }
		]
	},
	{
		id: 'preview-review',
		label: 'Preview Review',
		hint: 'Split review workspace',
		match: (pathname) => pathname.startsWith('/library/management/previews/'),
		items: [
			{ id: 'preview-next', tokens: [k('J'), s('/'), k('↓')], label: 'Next album in list' },
			{ id: 'preview-prev', tokens: [k('K'), s('/'), k('↑')], label: 'Previous album in list' },
			{ id: 'preview-toggle', tokens: [k('Space')], label: 'Include or skip ready album' },
			{ id: 'preview-inspect', tokens: [k('Enter')], label: 'Inspect track changes' }
		]
	},
	{
		id: 'playlists',
		label: 'Playlist',
		hint: 'While tracks are selected',
		match: (pathname) => {
			const seg = /^\/playlists\/([^/]+)\/?$/.exec(pathname)?.[1];
			return Boolean(seg && !['spotify', 'listenbrainz', 'smart'].includes(seg));
		},
		items: [
			{
				id: 'playlist-remove',
				tokens: [k('Del'), s('/'), k('Backspace')],
				label: 'Remove selected tracks'
			},
			{ id: 'playlist-clear', tokens: [k('Esc')], label: 'Clear track selection' }
		]
	}
];

/**
 * Builds the `g` chord destinations visible to `viewer` directly from
 * `GO_TO_CHORDS` and `navItems.ts` so the modal never drifts from live routing.
 */
export function getGoToShortcuts(viewer: NavViewer): ShortcutItem[] {
	const result: ShortcutItem[] = [];
	for (const [key, navId] of Object.entries(GO_TO_CHORDS)) {
		const item = navItems.find((entry) => entry.id === navId);
		if (!item?.href || !canSee(item, viewer)) continue;
		result.push({
			id: `goto-${navId}`,
			tokens: [k('G'), s('then'), k(key.toUpperCase())],
			label: item.label
		});
	}
	return result;
}

/** Matches the active route's local keyboard shortcuts, if any. */
export function getPageShortcuts(pathname: string): PageShortcutContext | null {
	return PAGE_SHORTCUTS.find((entry) => entry.match(pathname)) ?? null;
}
