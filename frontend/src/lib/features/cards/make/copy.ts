// The Code card editor's own lines: its status messages and labels, in one
// place so the editor, the proof and the review say things the same way.

export const NEW_CARD_TITLE = 'New code card';
export const CODE_CARD_KIND_LABEL = 'Code card';
export const SAVE_CARD = 'Save card';
export const STALE_LINE = 'This card changed elsewhere. Reload it.';
export const RELOADED_LINE = 'Reloaded the card as it is saved now.';
export const OVER_LINE = 'The card is over 64 KB.';
export const OVER_EDITOR_LINE = 'The card is over 64 KB. Make it smaller to save it.';
export const DRAFT_STORAGE_LINE = 'The card keeps notes once it is saved.';
export const GONE_LINE = 'This card is gone. It may have been deleted elsewhere.';
export const OPEN_FAILED_LINE = "Couldn't open this card.";

const plural = (count: number, one: string, many: string) => `${count} ${count === 1 ? one : many}`;

/** After Run: "2 errors - see Console." or "Ran Random album. No errors." */
export function ranLine(name: string | null, errors: number): string {
	if (errors) return `${plural(errors, 'error', 'errors')} - see Console.`;
	return `Ran ${name ?? 'the card'}. No errors.`;
}

/** After Copy for agent. */
export function copiedBundleLine(kb: string, size: string, errors: number): string {
	return `Copied: skill, card code (${kb} KB), size ${size}, ${plural(errors, 'error', 'errors')}.`;
}

/** What Copy errors for agent puts on the clipboard. */
export function errorsForAgent(errors: readonly string[], code: string): string {
	return [
		'This DroppedNeedle Code card shows these errors:',
		...errors.map((line) => `- ${line}`),
		'',
		'```html',
		code,
		'```'
	].join('\n');
}

/** After Copy errors for agent. */
export function copiedErrorsLine(errors: number): string {
	return `Copied ${plural(errors, 'error', 'errors')} and the card code.`;
}
