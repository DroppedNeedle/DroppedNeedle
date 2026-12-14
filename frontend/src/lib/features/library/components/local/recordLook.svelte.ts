// Whether the Listening Room's record takes its colour from the playing cover.
// Off at first; kept per user in this browser.
import { createUserChoice } from '$lib/stores/userChoice.svelte';

const choice = createUserChoice<boolean>({
	keyPrefix: 'droppedneedle_deck_record_colour',
	fallback: false,
	parse: (raw) => raw === 'true'
});

export const recordLook = {
	get coloured(): boolean {
		return choice.value;
	},

	toggle(): void {
		choice.set(!choice.value);
	}
};
