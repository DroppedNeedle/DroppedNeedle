// What Home's board needs to know about each widget to lay it out: its name,
// the widths it may take and how many rows, the same table the server checks
// a save against (`server/src/layouts/models.rs`). The gallery's words for
// each widget live in `arrange/catalog.ts`, which only arranging loads.
import { compactRows, placeGrid, type BoardItemMeta, type BoardWidth } from '$lib/ui/board/layout';
import type {
	BoardItem,
	BuiltinHomeWidget,
	CustomWidgetConfig,
	CustomWidgetKind,
	PageLayoutDocument,
	ResolvedBoardItem,
	ResolvedPageLayoutDocument,
	UnavailableReason
} from '../queries/layouts.svelte';
import { profileHref, settingsHref } from '$lib/features/settings/state/settingsPages';

const ALL_WIDTHS: readonly BoardWidth[] = ['quarter', 'half', 'three_quarter', 'full'];
const NON_FULL_WIDTHS: readonly BoardWidth[] = ['quarter', 'half', 'three_quarter'];

interface WidgetRule {
	title: string;
	allowedWidths: readonly BoardWidth[];
	maxRows: number;
}

const shelf = (title: string): WidgetRule => ({ title, allowedWidths: ALL_WIDTHS, maxRows: 3 });
const card = (title: string, allowedWidths = ALL_WIDTHS): WidgetRule => ({
	title,
	allowedWidths,
	maxRows: 1
});

export const BUILTIN_RULES: Record<BuiltinHomeWidget, WidgetRule> = {
	your_music_card: card('Your Music'),
	import_card: card('Drop to import', ['quarter', 'half']),
	now_playing_card: card('Now playing', ['half', 'three_quarter', 'full']),
	popular_albums: shelf('Popular Now'),
	trending_artists: shelf('Trending Artists'),
	discover_preview_card: card('Discover this week'),
	weekly_exploration: shelf('Weekly Exploration'),
	your_top_albums: shelf('Your Top Albums'),
	recently_played: shelf('Recently Played'),
	recently_added: shelf('Recently Added'),
	new_from_your_artists: {
		title: 'New from your artists',
		allowedWidths: ['half', 'three_quarter', 'full'],
		maxRows: 3
	},
	genre_list: shelf('Browse Genres'),
	favorite_artists: shelf('Favorite Artists'),
	library_artists: shelf('Library Artists'),
	library_albums: shelf('Library Albums'),
	latest_releases: shelf('Latest Releases'),
	anniversaries: shelf('Milestone Anniversaries'),
	listening_clock: card('Listening Clock', ['half', 'three_quarter', 'full'])
};

export const CUSTOM_RULES: Record<CustomWidgetKind, WidgetRule & { defaultWidth: BoardWidth }> = {
	playlist_shelf: { ...shelf('Pinned playlists'), defaultWidth: 'full' },
	smart_playlist_shelf: { ...shelf('Smart playlists'), defaultWidth: 'full' },
	library_shelf: { ...shelf('Library shelf'), defaultWidth: 'full' },
	artist_spotlight: { ...card('Artist spotlight'), defaultWidth: 'full' },
	genre_spotlight: { ...card('Genre spotlight', ['quarter', 'half']), defaultWidth: 'half' },
	shortcuts: { title: 'Quick links', allowedWidths: ALL_WIDTHS, maxRows: 2, defaultWidth: 'full' },
	stat_ticket: {
		...card('Stat ticket', ['quarter', 'half', 'three_quarter']),
		defaultWidth: 'half'
	},
	my_requests: { ...shelf('My requests'), defaultWidth: 'full' },
	admin_downloads: {
		title: 'Downloads',
		allowedWidths: ['quarter', 'half'],
		maxRows: 2,
		defaultWidth: 'half'
	}
};

/** At most this many widgets on a board, and of them this many custom ones. */
export const MAX_WIDGETS = 30;
export const MAX_CUSTOM_WIDGETS = 12;

/** One widget on Home's board: the board's view of it and the saved entry behind it. */
export interface HomeBoardItem extends BoardItemMeta {
	entry: ResolvedBoardItem;
}

/** Narrowed type for a resolved custom card spot on Home's board. */
export type CardSpotEntry = Extract<ResolvedBoardItem, { kind: 'card' }>;

/** Type guard for custom card spots so Svelte templates avoid bare DaisyUI class tokens. */
export function isCardSpot(entry: ResolvedBoardItem): entry is CardSpotEntry {
	return entry.kind === 'card';
}

export function ruleOf(
	entry: Pick<ResolvedBoardItem, 'kind'> & Partial<ResolvedBoardItem>
): WidgetRule {
	if (entry.kind === 'builtin') {
		return BUILTIN_RULES[(entry as { widget: BuiltinHomeWidget }).widget];
	}
	if (entry.kind === 'card') {
		const item = entry as Extract<ResolvedBoardItem, { kind: 'card' }>;
		const stockAllowsFull = item.card_stock !== 'paper' && item.card_stock !== 'torn';
		const declaredSizes = item.card_capabilities?.sizes;
		const baseWidths =
			declaredSizes && declaredSizes.length > 0
				? declaredSizes.filter((w) => stockAllowsFull || w !== 'full')
				: stockAllowsFull
					? ALL_WIDTHS
					: NON_FULL_WIDTHS;
		const validWidths = baseWidths.length > 0 ? baseWidths : NON_FULL_WIDTHS;
		const allowedWidths =
			item.width && !validWidths.includes(item.width)
				? ALL_WIDTHS.filter((w) => validWidths.includes(w) || w === item.width)
				: validWidths;
		const declaredRows = item.card_capabilities?.rows;
		const declaredMaxRows =
			declaredRows && declaredRows.length > 0 ? Math.min(Math.max(...declaredRows), 3) : 3;
		const maxRows = Math.min(Math.max(declaredMaxRows, item.rows ?? 1, 1), 3);
		return {
			title: item.card_title ?? 'Custom card',
			allowedWidths,
			maxRows
		};
	}
	return CUSTOM_RULES[(entry as { config: CustomWidgetConfig }).config.widget];
}

/** A custom widget's name: the title its maker gave it, else what it shows. */
export function customTitle(config: CustomWidgetConfig): string {
	if ('title' in config && config.title) return config.title;
	if (config.widget === 'genre_spotlight') return config.genre;
	if (config.widget === 'library_shelf') return `Library ${config.entity}`;
	return CUSTOM_RULES[config.widget].title;
}

export function titleOf(entry: ResolvedBoardItem): string {
	if (entry.kind === 'builtin') return BUILTIN_RULES[entry.widget].title;
	if (entry.kind === 'card') return entry.card_title ?? 'Custom card';
	return customTitle(entry.config);
}

const SOURCE_GONE: Partial<Record<CustomWidgetKind, string>> = {
	playlist_shelf: 'This playlist is gone',
	smart_playlist_shelf: 'This smart playlist is gone',
	artist_spotlight: 'This artist left the library'
};

/** Why a saved widget cannot show, and where that is put right, while arranging. */
export function unavailableText(
	entry: ResolvedBoardItem,
	reason: UnavailableReason | null | undefined,
	isAdmin: boolean
): Pick<BoardItemMeta, 'unavailableReason' | 'unavailableFix'> {
	switch (reason) {
		case 'service':
			if (entry.kind === 'builtin' && entry.widget === 'weekly_exploration') {
				return {
					unavailableReason: 'Needs a ListenBrainz link',
					unavailableFix: {
						label: 'Connect ListenBrainz',
						href: profileHref('my-listenbrainz')
					}
				};
			}
			return {
				unavailableReason: 'Needs a library',
				unavailableFix: isAdmin
					? { label: 'Settings', href: settingsHref('library-folders') }
					: undefined
			};
		case 'source_gone':
			return {
				unavailableReason:
					entry.kind === 'card'
						? 'This card was deleted'
						: (entry.kind === 'custom' && SOURCE_GONE[entry.config.widget]) || 'Its source is gone'
			};
		case 'role':
			return { unavailableReason: 'Not shown to everyone' };
		case 'plugin_off':
			return { unavailableReason: 'Its plugin is off' };
		case 'policy_off':
			return { unavailableReason: 'Code cards are turned off' };
		default:
			return {};
	}
}

/**
 * A widget this viewer's role cannot use: the server says so, and the drop
 * zone (curators) and the download queue (admins) are checked here too, for
 * a board drawn from the built-in default. It is kept in a layout, never shown.
 */
export function hiddenForRole(
	entry: ResolvedBoardItem,
	viewer: { isAdmin: boolean; isCurator: boolean }
): boolean {
	if (entry.unavailable_reason === 'role') return true;
	if (entry.kind === 'builtin') return entry.widget === 'import_card' && !viewer.isCurator;
	if (entry.kind === 'card') return false;
	return entry.config.widget === 'admin_downloads' && !viewer.isAdmin;
}

/** The board's view of a saved entry. */
export function toHomeItem(
	entry: ResolvedBoardItem,
	available: boolean,
	why: Pick<BoardItemMeta, 'unavailableReason' | 'unavailableFix'> = {}
): HomeBoardItem {
	const rule = ruleOf(entry);
	return {
		id: entry.id,
		title: titleOf(entry),
		width: entry.width,
		rows: Math.min(Math.max(entry.rows ?? 1, 1), rule.maxRows),
		allowedWidths: rule.allowedWidths,
		minRows: 1,
		maxRows: rule.maxRows,
		available,
		...why,
		editableCustom: entry.kind === 'custom',
		col: entry.col ?? null,
		row: entry.row ?? null,
		entry
	};
}

/** The saved form of a widget as the board now has it: its place, width and rows. */
export function toDocumentItem(
	item: Pick<HomeBoardItem, 'entry' | 'width' | 'rows' | 'col' | 'row'>
): BoardItem {
	const { entry } = item;
	const rows = ruleOf(entry).maxRows > 1 ? item.rows : null;
	const place = { col: item.col ?? null, row: item.row ?? null };
	if (entry.kind === 'builtin') {
		return {
			kind: 'builtin',
			id: entry.id,
			widget: entry.widget,
			width: item.width,
			rows,
			...place
		};
	}
	if (entry.kind === 'card') {
		return {
			kind: 'card',
			id: entry.id,
			card_id: entry.card_id,
			width: item.width,
			rows,
			settings: entry.settings,
			...place
		};
	}
	return { kind: 'custom', id: entry.id, config: entry.config, width: item.width, rows, ...place };
}

// Keys sorted and empty values left out, so two spellings of one widget match.
function canonical(value: unknown): unknown {
	if (Array.isArray(value)) return value.map(canonical);
	if (value === null || typeof value !== 'object') return value;
	return Object.fromEntries(
		Object.entries(value)
			.filter(([, field]) => field !== null && field !== undefined)
			.sort(([a], [b]) => a.localeCompare(b))
			.map(([name, field]) => [name, canonical(field)])
	);
}

/**
 * Whether two documents lay out the same board: one row is the same as rows
 * left out, and a board flowed with no places the same as one placed the
 * way it flows.
 */
export function sameDocument(a: PageLayoutDocument, b: PageLayoutDocument): boolean {
	const tidy = (doc: PageLayoutDocument) =>
		JSON.stringify(
			canonical({
				show: doc.show_year_in_review ?? true,
				hidden: [...(doc.hidden ?? [])].sort(),
				items: compactRows(placeGrid(doc.items)).map((item) => ({
					...item,
					rows: item.rows && item.rows > 1 ? item.rows : 1
				}))
			})
		);
	return tidy(a) === tidy(b);
}

const BUILTIN_ORDER = Object.keys(BUILTIN_RULES) as BuiltinHomeWidget[];

/**
 * The built-in default Home, as the server builds it: every built-in in
 * registry order at its default width, Your Music beside the drop zone on
 * the first row, then one widget a row, and the genres two rows tall.
 */
export function defaultHomeDocument(): ResolvedPageLayoutDocument {
	return {
		version: 1,
		show_year_in_review: true,
		hidden: [],
		items: placeGrid(
			BUILTIN_ORDER.map((widget) => ({
				kind: 'builtin' as const,
				id: `bi_${widget}`,
				widget,
				width:
					widget === 'your_music_card'
						? 'three_quarter'
						: widget === 'import_card'
							? 'quarter'
							: widget === 'listening_clock'
								? 'half'
								: 'full',
				rows: widget === 'genre_list' ? 2 : null,
				available: true,
				unavailable_reason: null
			}))
		)
	};
}

/** A resolved document as it is saved: no availability, rows left out when one. */
export function plainDocument(doc: ResolvedPageLayoutDocument): PageLayoutDocument {
	return {
		version: doc.version,
		show_year_in_review: doc.show_year_in_review,
		hidden: [...doc.hidden],
		items: doc.items.map((entry) =>
			toDocumentItem({
				entry,
				width: entry.width,
				rows: entry.rows ?? 1,
				col: entry.col,
				row: entry.row
			})
		)
	};
}
