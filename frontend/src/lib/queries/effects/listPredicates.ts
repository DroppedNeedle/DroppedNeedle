import type { QueryKey } from '@tanstack/svelte-query';

const LIBRARY_LIST_SEGMENTS = new Set([
	'albums',
	'album-count',
	'artist-count',
	'tracks',
	'track-count',
	'album-block',
	'artist-block',
	'track-block',
	'album-letters',
	'artist-letters',
	'track-letters'
]);

const TRACK_LIST_SEGMENTS = new Set(['tracks', 'track-count', 'track-block', 'track-letters']);

type RuleMetaField = 'favorite' | 'rating' | 'play_count' | 'last_played';

const MAX_RULE_GROUP_DEPTH = 16;

function groupHasField(node: unknown, fields: readonly RuleMetaField[], depth: number): boolean {
	if (depth > MAX_RULE_GROUP_DEPTH || typeof node !== 'object' || node === null) return false;
	const { rules, groups } = node as { rules?: unknown; groups?: unknown };
	if (
		Array.isArray(rules) &&
		rules.some(
			(rule) =>
				typeof rule === 'object' &&
				rule !== null &&
				fields.includes((rule as { field?: unknown }).field as RuleMetaField)
		)
	) {
		return true;
	}
	if (Array.isArray(groups)) {
		return groups.some((child) => groupHasField(child, fields, depth + 1));
	}
	return false;
}

function ruleGroupHasField(raw: unknown, ...fields: RuleMetaField[]): boolean {
	if (typeof raw !== 'string' || !raw) return false;
	try {
		return groupHasField(JSON.parse(raw), fields, 0);
	} catch {
		return false;
	}
}

export function isFavoritesListQuery(query: { queryKey: QueryKey }): boolean {
	const segment = query.queryKey[3];
	const params = query.queryKey[4];
	if (
		typeof segment !== 'string' ||
		!LIBRARY_LIST_SEGMENTS.has(segment) ||
		typeof params !== 'object' ||
		params === null
	) {
		return false;
	}
	const typed = params as { favorites?: unknown; ruleGroup?: unknown };
	return typed.favorites === true || ruleGroupHasField(typed.ruleGroup, 'favorite');
}

export function isRatingListQuery(query: { queryKey: QueryKey }): boolean {
	const segment = query.queryKey[3];
	const params = query.queryKey[4];
	if (
		typeof segment !== 'string' ||
		!LIBRARY_LIST_SEGMENTS.has(segment) ||
		typeof params !== 'object' ||
		params === null
	) {
		return false;
	}
	const typed = params as { rating?: unknown; ruleGroup?: unknown };
	return (
		(typeof typed.rating === 'number' && typed.rating > 0) ||
		ruleGroupHasField(typed.ruleGroup, 'rating')
	);
}

export function isHistoryListQuery(query: { queryKey: QueryKey }): boolean {
	const segment = query.queryKey[3];
	const params = query.queryKey[4];
	if (
		typeof segment !== 'string' ||
		!TRACK_LIST_SEGMENTS.has(segment) ||
		typeof params !== 'object' ||
		params === null
	) {
		return false;
	}
	const typed = params as { ruleGroup?: unknown };
	return ruleGroupHasField(typed.ruleGroup, 'play_count', 'last_played');
}
