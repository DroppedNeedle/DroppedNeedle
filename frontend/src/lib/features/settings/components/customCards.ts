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

/** While code cards are off: what stays saved for when they are back on. */
export function keptLine(feeds: number | null, routes: number): string {
	const routeWords = `${routes} plugin ${routes === 1 ? 'route' : 'routes'}`;
	if (feeds === null) {
		return `${routeWords} ${routes === 1 ? 'is' : 'are'} kept for when code cards are back on.`;
	}
	const feedWords = `${feeds} ${feeds === 1 ? 'feed' : 'feeds'}`;
	return `${feedWords} and ${routeWords} are kept for when code cards are back on.`;
}

/** How a feed's last read went, in a chip's words and tone. */
export function feedHealth(
	feed: {
		last_status?: number | null;
		last_error?: string | null;
		last_fetched_at?: number | null;
	},
	now: number = Date.now()
): { tone: 'success' | 'error' | 'neutral'; text: string } {
	const status = feed.last_status ?? null;
	const answered = status !== null && status >= 200 && status < 300 && !feed.last_error;
	if (answered && feed.last_fetched_at) {
		const minutes = Math.floor((now - feed.last_fetched_at) / 60_000);
		const when =
			minutes < 1
				? 'just now'
				: minutes < 60
					? `${minutes} min ago`
					: minutes < 1440
						? `${Math.floor(minutes / 60)} h ago`
						: `${Math.floor(minutes / 1440)} d ago`;
		return { tone: 'success', text: `Answered ${when}` };
	}
	if (feed.last_error || status !== null) {
		return { tone: 'error', text: status !== null ? `Failing - ${status}` : 'Failing' };
	}
	return { tone: 'neutral', text: 'Not fetched yet' };
}

/** "5 min", "2 h", from a cache time in seconds. */
export function cacheText(seconds: number): string {
	const minutes = Math.round(seconds / 60);
	return minutes >= 60 && minutes % 60 === 0 ? `${minutes / 60} h` : `${minutes} min`;
}

/** "Answered · JSON · 1.2 KB · 4 fields", or why the test failed. */
export function testLine(result: {
	ok: boolean;
	format: 'json' | 'rss';
	byte_length?: number | null;
	field_names?: string[];
	item_count?: number | null;
	status_code?: number | null;
	error?: string | null;
}): string {
	if (!result.ok) {
		const reason = result.error ?? 'No answer';
		const code = result.status_code;
		return code && !reason.includes(String(code)) ? `${code} - ${reason}` : reason;
	}
	const parts = ['Answered', result.format.toUpperCase()];
	if (result.byte_length) parts.push(`${(result.byte_length / 1024).toFixed(1)} KB`);
	if (result.format === 'rss' && result.item_count != null) {
		parts.push(`${result.item_count} ${result.item_count === 1 ? 'item' : 'items'}`);
	} else if (result.field_names?.length) {
		parts.push(
			`${result.field_names.length} ${result.field_names.length === 1 ? 'field' : 'fields'}`
		);
	}
	return parts.join(' · ');
}

/** "Remove living-room-amp?" and what it does to the cards that read it. */
export function removeFeedLine(usedBy: number): string {
	if (!usedBy) return 'No code card reads it.';
	return `${usedBy} ${usedBy === 1 ? 'code card reads' : 'code cards read'} it. They will show their own empty state.`;
}

/** "2 cards", how many saved Code cards name a feed. */
export function usedByText(count: number): string {
	return `${count} ${count === 1 ? 'card' : 'cards'}`;
}

/** Card routes under their plugin, in the order the server lists them. */
export function routeGroups<T extends { plugin: string; display_name: string }>(
	routes: readonly T[]
): { plugin: string; name: string; routes: T[] }[] {
	const byPlugin = new Map<string, { plugin: string; name: string; routes: T[] }>();
	for (const route of routes) {
		const group = byPlugin.get(route.plugin) ?? {
			plugin: route.plugin,
			name: route.display_name,
			routes: []
		};
		group.routes.push(route);
		byPlugin.set(route.plugin, group);
	}
	return [...byPlugin.values()];
}
