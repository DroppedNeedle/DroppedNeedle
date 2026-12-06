// The words of the Custom cards section: the code card choices, the line of
// how many are placed where, and what saving a narrower choice would stop.
import type {
	CodeCardsPolicy,
	CustomCardUsageResponse
} from '$lib/features/cards/queries/cards.svelte';

export const CODE_CARD_POLICIES: { value: CodeCardsPolicy; label: string; description: string }[] =
	[
		{
			value: 'off',
			label: 'Off',
			description: 'No code card runs, house ones included. Cards stay in My cards.'
		},
		{
			value: 'admins_only',
			label: 'Admins only',
			description: 'Admins make code cards. Everyone sees the ones on the house layout.'
		},
		{
			value: 'all_users',
			label: 'Everyone',
			description: 'Anyone who arranges Home can paste one.'
		}
	];

const codeCards = (count: number) => `${count} code ${count === 1 ? 'card' : 'cards'}`;

/** "2 on admins' Homes", the non-zero places only; empty when none are placed. */
export function placedCounts(usage: CustomCardUsageResponse): string[] {
	return [
		usage.code_spots_admin_homes ? `${usage.code_spots_admin_homes} on admins' Homes` : '',
		usage.code_spots_member_homes ? `${usage.code_spots_member_homes} on members' Homes` : '',
		usage.code_spots_house ? `${usage.code_spots_house} on the house layout` : ''
	].filter(Boolean);
}

/** What saving `next` over `saved` would stop, or null when it stops nothing. */
export function policyConsequence(
	saved: CodeCardsPolicy,
	next: CodeCardsPolicy,
	usage: CustomCardUsageResponse
): string | null {
	if (next === saved) return null;
	if (next === 'off') {
		const total =
			usage.code_spots_admin_homes + usage.code_spots_member_homes + usage.code_spots_house;
		return total ? `Saving stops ${codeCards(total)}, house ones too.` : null;
	}
	if (next === 'admins_only' && saved === 'all_users' && usage.code_spots_member_homes) {
		return `Saving stops ${codeCards(usage.code_spots_member_homes)} on members' Homes. House cards keep running.`;
	}
	return null;
}
