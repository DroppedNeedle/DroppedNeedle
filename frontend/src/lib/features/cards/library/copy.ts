// The card library's own lines: Import, Place and Delete say things the
// same way wherever they show.

export const PASTED_NAME = 'Pasted card';
export const ONLY_CODE_FILES = 'Only Code card files (.dncard.html) can be imported here.';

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
