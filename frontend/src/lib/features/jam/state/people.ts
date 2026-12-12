/** Asking people to a Jam: what the start sheet and the people sheet share. */
import { toastStore } from '$lib/stores/toast';

export type Invitee = { id: string; display_name: string };

/** The host and those invited included. */
export const MOST_PEOPLE = 20;
export const CROWD_TEXT = 'A Jam takes 20 people';
export const NONE_TEXT =
	'No one by that name. People show up once they save a display name in their Profile.';

export function sayInvited(asked: Invitee[]): void {
	if (asked.length === 0) return;
	const who = asked.length === 1 ? asked[0].display_name : `${asked.length} people`;
	toastStore.notify(`Invited ${who}`, 'success');
}
