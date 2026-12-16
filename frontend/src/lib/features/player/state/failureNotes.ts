/** What the player says about songs it could not play, in a toast. */
import { goto } from '$app/navigation';
import { REFUSAL_SAYS, type SaidRefusal } from '$lib/features/player/playback/streamRefusal';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { withBasePath } from '$lib/utils/basePath';
import { settingsPath } from '$lib/features/settings/state/settingsPages';

const CONNECT_APPS_SETTINGS = settingsPath('music-apps');

/** A song that failed, and why, as `whyFailed` words it. */
export interface Failure {
	track: string;
	why: string;
}

/** The format as a person reads it: `ALAC`, or "this format" when nobody named it. */
export function formatLabel(format: string | undefined): string {
	return format ? format.toUpperCase() : 'this format';
}

/** Why a song failed, to go after its name: no conversion for its format, the server's refusal, or neither. */
export function whyFailed(
	format: string | undefined,
	notConverting: boolean,
	refusal: SaidRefusal | null
): string {
	if (notConverting) return `this browser can't play ${formatLabel(format)}`;
	return refusal ? REFUSAL_SAYS[refusal] : "can't play it";
}

/** Playback stopped, as these failed in a row; the last one for `refusal`, if the server refused it. */
export function sayStopped(failed: Failure[], refusal: SaidRefusal | null): void {
	const { why } = failed[failed.length - 1];
	const named = failed.map((failure) => `"${failure.track}"`).join(', ');
	toastStore.notify(
		failed.some((failure) => failure.why !== why)
			? "Stopped after three tracks in a row couldn't play"
			: refusal
				? `Stopped: ${why}`
				: `Stopped: can't play ${named}`,
		'error'
	);
}

/** One song failed. With converting `off` the note says where to turn it on, to who can. */
export function sayFailed(message: string, type: 'warning' | 'error', off: boolean): void {
	if (!off || !authStore.isAdmin) {
		toastStore.notify(message, type);
		return;
	}
	const run = () => goto(withBasePath(CONNECT_APPS_SETTINGS));
	toastStore.show({ message, type, action: { label: 'Turn on transcoding', run } });
}
