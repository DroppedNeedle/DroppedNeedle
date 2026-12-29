// The Add widgets sheet's words: each widget's group and one line on what it
// shows, and what a new custom widget starts as. Loaded only while arranging.
import type { BoardWidth } from '$lib/ui/board/layout';
import type {
	BuiltinHomeWidget,
	CustomWidgetConfig,
	CustomWidgetKind
} from '../queries/layouts.svelte';

export type GalleryGroup = 'music' | 'charts' | 'for_you' | 'library' | 'custom';

export const GALLERY_GROUPS: readonly { id: GalleryGroup; label: string }[] = [
	{ id: 'music', label: 'Your Music' },
	{ id: 'charts', label: 'Charts' },
	{ id: 'for_you', label: 'For You' },
	{ id: 'library', label: 'Library' },
	{ id: 'custom', label: 'Custom' }
];

export const BUILTIN_GALLERY: Record<BuiltinHomeWidget, { group: GalleryGroup; line: string }> = {
	your_music_card: {
		group: 'music',
		line: 'Your library in one card: listen, browse and organise.'
	},
	import_card: { group: 'music', line: 'Drop zips or audio files to add them to the library.' },
	now_playing_card: {
		group: 'music',
		line: 'What other people and devices are playing right now.'
	},
	popular_albums: { group: 'charts', line: 'Albums popular across your music source this week.' },
	trending_artists: {
		group: 'charts',
		line: 'Artists trending across your music source right now.'
	},
	discover_preview_card: { group: 'for_you', line: 'The next pick from your weekly set.' },
	weekly_exploration: { group: 'for_you', line: 'Your ListenBrainz weekly exploration playlist.' },
	your_top_albums: { group: 'for_you', line: 'What you played most this month.' },
	recently_played: { group: 'for_you', line: 'Your latest plays in DroppedNeedle.' },
	recently_added: { group: 'for_you', line: 'The newest imports in your library.' },
	new_from_your_artists: {
		group: 'for_you',
		line: 'New music from artists you play, own or follow.'
	},
	genre_list: { group: 'library', line: 'Genre tiles built from your library.' },
	favorite_artists: { group: 'library', line: 'Artists from your loved tracks.' },
	library_artists: { group: 'library', line: 'A shelf of artists from your library.' },
	library_albums: { group: 'library', line: 'A shelf of albums from your library.' },
	latest_releases: {
		group: 'library',
		line: 'Albums in your library, newest original release first.'
	},
	anniversaries: { group: 'library', line: 'Library albums turning 10, 20, 30 and on this year.' },
	listening_clock: {
		group: 'for_you',
		line: 'Your current time-of-day sound shift and one-click circadian radio.'
	}
};

export const CUSTOM_GALLERY: Record<CustomWidgetKind, string> = {
	playlist_shelf: 'Playlists you pick, a tap from Home.',
	smart_playlist_shelf: 'Your lists that fill themselves.',
	library_shelf: 'Library albums, artists or tracks, filtered and in your order.',
	artist_spotlight: 'One artist from your library, up front.',
	genre_spotlight: 'One genre as a big print tile.',
	shortcuts: 'The pages you open most.',
	stat_ticket: "Your library's numbers on a ticket.",
	my_requests: 'What you asked for, and where it is.',
	admin_downloads: 'The download queue at a glance. Admins only.'
};

export const CUSTOM_KINDS: readonly CustomWidgetKind[] = [
	'playlist_shelf',
	'smart_playlist_shelf',
	'library_shelf',
	'artist_spotlight',
	'genre_spotlight',
	'shortcuts',
	'stat_ticket',
	'my_requests',
	'admin_downloads'
];

/** What a new custom widget starts as, before the builder fills in its source. */
export function startingConfig(kind: CustomWidgetKind): CustomWidgetConfig {
	switch (kind) {
		case 'playlist_shelf':
			return { widget: kind, playlist_ids: [] };
		case 'smart_playlist_shelf':
			return { widget: kind, smart_playlist_ids: [] };
		case 'library_shelf':
			return { widget: kind, entity: 'albums', sort: 'recently_added' };
		case 'artist_spotlight':
			return { widget: kind, artist_id: '', show_gap: true };
		case 'genre_spotlight':
			return { widget: kind, genre: '' };
		case 'shortcuts':
			return { widget: kind, targets: ['library', 'playlists', 'discover', 'requests'] };
		case 'stat_ticket':
			return { widget: kind, metrics: ['albums', 'tracks'] };
		case 'my_requests':
			return { widget: kind };
		case 'admin_downloads':
			return { widget: kind };
	}
}

/** The sheet's title over a card's own views. */
/** After Open as code: where the new Code card is, and its Studio card when that was new too. */
export function ejectedLine(title: string, house: boolean, made: boolean): string {
	const where = house ? 'House cards' : 'My cards';
	return made
		? `Code card made from ${title}. Both are in ${where}.`
		: `Code card made from ${title}. It's in ${where}.`;
}

export const CARD_TITLES = {
	new: 'New code card',
	edit: 'Edit code card',
	studioNew: 'New studio card',
	studioEdit: 'Edit studio card',
	spot: 'Settings for this spot'
} as const;

/** Widths in plain figures, for tapes, cards and the builder. */
export const WIDTH_SHORT: Record<BoardWidth, string> = {
	quarter: '1/4',
	half: '1/2',
	three_quarter: '3/4',
	full: 'Full'
};
