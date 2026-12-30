import type { QueryKey } from '@tanstack/svelte-query';
import { CardQueryKeyFactory } from '$lib/queries/featureKeys';

export type UserId = string | null | undefined;

/**
 * One cached area a change refreshes: every query under `key` (only `key`
 * itself when `exact`), or under `[feature, ...parts]` in every scope.
 * `dropSaved` also removes the saved copies, for a change where painting the
 * old answer first would be wrong; `mark` only marks the queries stale, for a
 * page that refetches them itself; `favoritesLists` narrows a catalog sweep to
 * active `favorites: true` or favorite-rule list/letter/count queries;
 * `ratingLists` narrows a catalog sweep to active rating-filtered or
 * rating-rule list/letter/count queries; `historyLists` narrows a catalog
 * sweep to active track list/letter/count queries whose `ruleGroup` references
 * `play_count` or `last_played`.
 */
export type Sweep = { readonly dropSaved?: true } & (
	| {
			readonly key: QueryKey;
			readonly exact?: true;
			readonly mark?: true;
			readonly favoritesLists?: true;
			readonly ratingLists?: true;
			readonly historyLists?: true;
	  }
	| { readonly everyScope: readonly [feature: string, ...parts: string[]]; readonly mark?: true }
);

export const LIBRARY_MANAGEMENT = 'library-management';

// Card reads whose query key stays under `cards.read.<id>` because their
// params or response shape differ from any canonical feature query. Reads that
// reuse a canonical feature key refresh automatically with that feature.
export const LIBRARY_LIST_CARD_READS = [
	'library.albums',
	'library.artists',
	'library.tracks'
] as const;

export const LIBRARY_COUNT_CARD_READS = [
	...LIBRARY_LIST_CARD_READS,
	'library.genres',
	'library.decades',
	'library.formats'
] as const;

export const LIBRARY_CARD_READS = [...LIBRARY_COUNT_CARD_READS, 'library.artist_gap'] as const;

export const cardReads = (
	userId: UserId,
	reads: readonly string[],
	opts?: { readonly mark?: true }
): Sweep[] => reads.map((feed) => ({ key: CardQueryKeyFactory.read(userId, feed), ...opts }));

export const everyCardReads = (reads: readonly string[]): Sweep[] =>
	reads.map((feed) => ({ everyScope: [CardQueryKeyFactory.feature, 'read', feed] }));
