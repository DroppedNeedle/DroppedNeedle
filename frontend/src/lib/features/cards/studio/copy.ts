// The Studio's own lines, kept in one place so its panes and the sheet's
// bar say things the same way.

export const STUDIO_TABS = [
	{ id: 'edit' as const, label: 'Inspector' },
	{ id: 'settings' as const, label: 'Card' }
];

export type StudioTab = (typeof STUDIO_TABS)[number]['id'];

export const NEEDS_TITLE = 'A card needs a title.';
export const START_LINE = 'Pick a card to start from.';
export const UNTITLED = 'Studio card';
export const EJECT_FAILED = "Couldn't make the Code card. Try again.";
export const EJECT_FAILED_SAVED = "Your card is saved. Couldn't make the Code card. Try again.";
export const PERSONAL_ON_HOUSE = 'Smart playlists are personal. House cards cannot read them.';

/** The description an Open as code copy is saved with. */
export const ejectedDescription = (title: string) => `Made from the Studio card ${title}.`;

export const BLOCK_ADDED_CARD_SOURCES = 'Added card sources to this block.';
export const blockReadsLimitLine = (max: number) => `A Studio card reads ${max} feeds at most.`;
export const blockPluginsLimitLine = (max: number) =>
	`A Studio card declares ${max} plugin routes at most.`;
export const blockFeedsLimitLine = (max: number) =>
	`A Studio card declares ${max} named feeds at most.`;
