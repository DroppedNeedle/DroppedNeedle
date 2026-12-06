// The card library's own lines: Import, Place and Delete say things the
// same way wherever they show.

export const PASTED_NAME = 'Pasted card';
export const CARD_FILES = 'Pick a card file: .dncard.html or .dncard.json.';
export const IMPORT_HINT = 'Drop or choose a card file, or paste one.';

/** Each kind of card in a word, as its row and its tape on the board say it. */
export const KIND_WORDS = { code: 'Code card', visual: 'Studio card' } as const;

export const IMPORT_CUSTOM_OFF =
	'Code cards are off. This Studio card includes custom code blocks.';
export const IMPORT_CUSTOM_ADMIN_ONLY =
	'Code cards are admin-only here. This Studio card includes custom code blocks.';

/** The line under My cards, or Your cards while arranging the house layout. */
export function libraryLede(house: boolean): string {
	return house ? 'Placing one here makes a house copy.' : 'Taking a card off Home keeps it here.';
}

/** "Delete Gap Hunter?" */
export function deleteTitle(title: string | undefined): string {
	return `Delete ${title ?? 'this card'}?`;
}

const times = (count: number) => (count === 1 ? 'once' : count === 2 ? 'twice' : `${count} times`);

/** What the Place view says before a card goes on the board. */
export function placeIntro(args: { houseCopy: boolean; house: boolean; spots: number }): string {
	const lines: string[] = [];
	if (args.houseCopy) {
		lines.push("Places a house copy. Everyone sees it. Later edits to your card won't reach it.");
	}
	lines.push(
		args.spots > 0
			? `This card is on ${args.house ? 'the house layout' : 'Home'} ${times(args.spots)} already. Each spot has its own settings.`
			: 'Each spot has its own settings.'
	);
	return lines.join(' ');
}
