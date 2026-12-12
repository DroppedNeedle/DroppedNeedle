import { ApiError } from '$lib/api/errors';
import { toastStore } from '$lib/stores/toast';
import { currentJam, declineJam, joinJam, sayJamFailed } from '../queries/jam.svelte';

/** The Jam's drawer, opened from the top bar. */
export const jamDrawer = $state({ open: false });

function sayInviteFailed(error: unknown, failed: string): void {
	// The read after any failed answer takes its card away.
	if (error instanceof ApiError && error.status === 404) {
		toastStore.notify('That invite is gone', 'info');
	} else {
		sayJamFailed(error, failed);
	}
}

/** Joins the Jam of an invite, unless they are in it already, and shows it, or says why not. */
export async function enterJam(jamId: string): Promise<void> {
	try {
		if (currentJam()?.id !== jamId) await joinJam(jamId);
		jamDrawer.open = true;
	} catch (error) {
		sayInviteFailed(error, "Couldn't join the Jam");
	}
}

/** Turns an invite down. */
export async function passJam(jamId: string): Promise<void> {
	try {
		await declineJam(jamId);
	} catch (error) {
		sayInviteFailed(error, "Couldn't turn it down");
	}
}
