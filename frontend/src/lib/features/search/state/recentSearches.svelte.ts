// Per-user recent search history backed by createUserChoice (account-isolated,
// resilient when storage is unavailable). Never invents default queries.
import { createUserChoice } from '$lib/stores/userChoice.svelte';

const MAX_RECENT_SEARCHES = 6;
const MIN_RECENT_QUERY_LENGTH = 2;

function normalizeRecentSearches(raw: string | null): string[] {
	if (!raw) return [];
	const parsed: unknown = JSON.parse(raw);
	if (!Array.isArray(parsed)) return [];
	const out: string[] = [];
	for (const entry of parsed) {
		if (typeof entry !== 'string') continue;
		const trimmed = entry.trim();
		if (trimmed.length < MIN_RECENT_QUERY_LENGTH) continue;
		const key = trimmed.toLowerCase();
		if (out.some((existing) => existing.toLowerCase() === key)) continue;
		out.push(trimmed);
		if (out.length >= MAX_RECENT_SEARCHES) break;
	}
	return out;
}

const recentChoice = createUserChoice<string[]>({
	keyPrefix: 'dn:recent-searches',
	fallback: [],
	parse: normalizeRecentSearches
});

export const recentSearches = {
	get items(): readonly string[] {
		return recentChoice.value;
	},

	record(query: string): void {
		const trimmed = query.trim();
		if (trimmed.length < MIN_RECENT_QUERY_LENGTH) return;
		const current = recentChoice.value;
		if (current[0] === trimmed) return;
		const key = trimmed.toLowerCase();
		const next = [trimmed, ...current.filter((item) => item.toLowerCase() !== key)].slice(
			0,
			MAX_RECENT_SEARCHES
		);
		recentChoice.set(next);
	},

	remove(query: string): void {
		const key = query.trim().toLowerCase();
		const current = recentChoice.value;
		const next = current.filter((item) => item.toLowerCase() !== key);
		if (next.length !== current.length) {
			recentChoice.set(next);
		}
	},

	clear(): void {
		if (recentChoice.value.length > 0) {
			recentChoice.set([]);
		}
	}
};
