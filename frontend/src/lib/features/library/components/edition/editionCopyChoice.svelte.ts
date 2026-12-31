// The two switches in "Make your copy this edition", kept per person in this
// browser. Both start on; turning one off keeps it off for the next edition
// pick, the next visit and the next album.
import { createUserChoice, type UserChoice } from '$lib/stores/userChoice.svelte';

interface EditionCopyChoice {
	getMissing: boolean;
	replaceVersions: boolean;
}

const DEFAULTS: EditionCopyChoice = { getMissing: true, replaceVersions: true };

function parseChoice(raw: string | null): EditionCopyChoice {
	const parsed: unknown = raw ? JSON.parse(raw) : null;
	const value = parsed && typeof parsed === 'object' ? (parsed as Partial<EditionCopyChoice>) : {};
	return {
		getMissing: value.getMissing !== false,
		replaceVersions: value.replaceVersions !== false
	};
}

export function createEditionCopyChoice(): UserChoice<EditionCopyChoice> {
	return createUserChoice<EditionCopyChoice>({
		keyPrefix: 'droppedneedle_edition_copy',
		fallback: DEFAULTS,
		parse: parseChoice
	});
}
