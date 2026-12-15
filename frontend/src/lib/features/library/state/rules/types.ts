import type { components } from '$lib/api/v3/openapi';

export type RuleMatch = components['schemas']['RuleMatch'];
export type RatingOperator = components['schemas']['RatingOperator'];
export type MembershipOperator = components['schemas']['MembershipOperator'];
export type NumberRangeOperator = components['schemas']['NumberRangeOperator'];
export type RecencyOperator = components['schemas']['RecencyOperator'];
export type TrackRule = components['schemas']['TrackRule'];
export type TrackRuleGroup = components['schemas']['TrackRuleGroup'];
export type AlbumRule = components['schemas']['AlbumRule'];
export type AlbumRuleGroup = components['schemas']['AlbumRuleGroup'];
export type ArtistRule = components['schemas']['ArtistRule'];
export type ArtistRuleGroup = components['schemas']['ArtistRuleGroup'];

export type AnyRule = TrackRule | AlbumRule | ArtistRule;
export type AnyRuleGroup = TrackRuleGroup | AlbumRuleGroup | ArtistRuleGroup;

export type RuleEntity = 'tracks' | 'albums' | 'artists';

export const MAX_RULES_PER_GROUP = 8;
export const MAX_RULE_GROUP_QUERY_BYTES = 4096;
export const MAX_GENRE_BYTES = 120;
export const MAX_ARTIST_ID_BYTES = 120;
export const MIN_YEAR = 1800;
export const MAX_YEAR = 2100;
export const MAX_PLAY_COUNT = 1_000_000;
export const MIN_RECENCY_DAYS = 1;
export const MAX_RECENCY_DAYS = 36_500;

/** Display metadata for an artist selected in a rule or hydrated for an active rule pill. */
export interface ArtistOption {
	id: string;
	name: string;
	artist_mbid?: string | null;
	art_missing?: boolean;
	track_count?: number;
	album_count?: number;
}

/** One editable rule row in `RuleGroupEditor`, keyed by a stable client id. */
export interface RuleDraftRow {
	id: string;
	rule: AnyRule;
}

/** Seed passed from Tracks / Favourite Tracks when opening `SmartPlaylistEditor`. */
export interface SmartPlaylistSeed {
	ruleGroup: TrackRuleGroup;
	artists: Record<string, ArtistOption>;
	/** Active favourites scope (`/library/favorites/tracks` or `?favorites=1`). */
	favoritesActive: boolean;
	/** Non-rule toolbar filters (`q`, `formats`, `rating`) are active and will not be saved. */
	hasUnsavedToolbarFilters: boolean;
}

const encoder = new TextEncoder();

export function utf8ByteLength(value: string): number {
	return encoder.encode(value).length;
}

function hasControlChars(value: string): boolean {
	for (let i = 0; i < value.length; i++) {
		const code = value.charCodeAt(i);
		if (code < 0x20 || code === 0x7f) return true;
	}
	return false;
}

/** Normalize a rule before serializing to the URL or API. */
export function normalizeRule<R extends AnyRule>(rule: R): R {
	switch (rule.field) {
		case 'rating':
			return (
				rule.op === 'is_unrated'
					? { field: 'rating', op: 'is_unrated' }
					: { field: 'rating', op: rule.op, value: rule.value ?? 4 }
			) as R;
		case 'favorite':
			return { field: 'favorite', value: Boolean(rule.value) } as R;
		case 'artist':
			return { field: 'artist', op: rule.op, artist_id: rule.artist_id.trim() } as R;
		case 'genre':
			return { field: 'genre', op: rule.op, value: rule.value.trim() } as R;
		case 'year':
			return (
				rule.op === 'between'
					? { field: 'year', op: 'between', min: rule.min ?? null, max: rule.max ?? null }
					: { field: 'year', op: rule.op, value: rule.value ?? null }
			) as R;
		case 'play_count':
			return (
				rule.op === 'between'
					? { field: 'play_count', op: 'between', min: rule.min ?? null, max: rule.max ?? null }
					: { field: 'play_count', op: rule.op, value: rule.value ?? null }
			) as R;
		case 'last_played':
			return (
				rule.op === 'never'
					? { field: 'last_played', op: 'never' }
					: { field: 'last_played', op: rule.op, days: rule.days ?? null }
			) as R;
	}
}

export const normalizeTrackRule: (rule: TrackRule) => TrackRule = normalizeRule;

function isValidYear(value: number | null | undefined): value is number {
	return (
		typeof value === 'number' && Number.isInteger(value) && value >= MIN_YEAR && value <= MAX_YEAR
	);
}

function isValidPlayCount(value: number | null | undefined, minAllowed = 0): value is number {
	return (
		typeof value === 'number' &&
		Number.isInteger(value) &&
		value >= minAllowed &&
		value <= MAX_PLAY_COUNT
	);
}

function isValidRecencyDays(value: number | null | undefined): value is number {
	return (
		typeof value === 'number' &&
		Number.isInteger(value) &&
		value >= MIN_RECENCY_DAYS &&
		value <= MAX_RECENCY_DAYS
	);
}

/** Plain-English inline error for one rule, or `null` when valid. */
export function validateRule(rule: AnyRule): string | null {
	switch (rule.field) {
		case 'rating':
			if (rule.op === 'is_unrated') return null;
			if (
				typeof rule.value !== 'number' ||
				!Number.isInteger(rule.value) ||
				rule.value < 1 ||
				rule.value > 5
			) {
				return 'Pick a rating from 1 to 5 stars.';
			}
			return null;
		case 'favorite':
			return typeof rule.value === 'boolean' ? null : 'Choose Yes or No.';
		case 'artist': {
			const id = rule.artist_id.trim();
			if (!id) return 'Choose an artist.';
			if (utf8ByteLength(id) > MAX_ARTIST_ID_BYTES) return 'Artist id is too long.';
			if (hasControlChars(id)) return 'Artist id contains invalid characters.';
			return null;
		}
		case 'genre': {
			const value = rule.value.trim();
			if (!value) return 'Choose a genre.';
			if (utf8ByteLength(value) > MAX_GENRE_BYTES) {
				return `Genre must be at most ${MAX_GENRE_BYTES} bytes.`;
			}
			if (hasControlChars(value)) return 'Genre contains invalid characters.';
			return null;
		}
		case 'year': {
			if (rule.op === 'between') {
				if (!isValidYear(rule.min)) {
					return `Enter a start year between ${MIN_YEAR} and ${MAX_YEAR}.`;
				}
				if (!isValidYear(rule.max)) {
					return `Enter an end year between ${MIN_YEAR} and ${MAX_YEAR}.`;
				}
				if (rule.min > rule.max) {
					return `Start year must be ${rule.max} or earlier.`;
				}
				return null;
			}
			if (!isValidYear(rule.value)) {
				return `Enter a year between ${MIN_YEAR} and ${MAX_YEAR}.`;
			}
			return null;
		}
		case 'play_count': {
			if (rule.op === 'between') {
				if (!isValidPlayCount(rule.min) || !isValidPlayCount(rule.max)) {
					return 'Enter a whole number from 0 to 1,000,000.';
				}
				if (rule.min > rule.max) {
					return 'Minimum plays must be at most maximum plays.';
				}
				return null;
			}
			if (rule.op === 'at_least') {
				if (typeof rule.value !== 'number' || !Number.isInteger(rule.value)) {
					return 'Enter a whole number from 1 to 1,000,000.';
				}
				if (rule.value < 1) {
					return 'Enter a play count of at least 1.';
				}
				if (rule.value > MAX_PLAY_COUNT) {
					return 'Enter a whole number from 1 to 1,000,000.';
				}
				return null;
			}
			if (!isValidPlayCount(rule.value)) {
				return 'Enter a whole number from 0 to 1,000,000.';
			}
			return null;
		}
		case 'last_played': {
			if (rule.op === 'never') {
				return rule.days === undefined || rule.days === null
					? null
					: 'Enter a number of days from 1 to 36,500.';
			}
			if (!isValidRecencyDays(rule.days)) {
				return 'Enter a number of days from 1 to 36,500.';
			}
			return null;
		}
	}
}

export const validateTrackRule: (rule: TrackRule) => string | null = validateRule;

/** Default starter rule for a given field when switching fields or adding a rule. */
export function defaultRuleForField(field: AnyRule['field']): AnyRule {
	switch (field) {
		case 'rating':
			return { field: 'rating', op: 'at_least', value: 4 };
		case 'favorite':
			return { field: 'favorite', value: true };
		case 'artist':
			return { field: 'artist', op: 'is', artist_id: '' };
		case 'genre':
			return { field: 'genre', op: 'is', value: '' };
		case 'year':
			return { field: 'year', op: 'at_least', value: 2000 };
		case 'play_count':
			return { field: 'play_count', op: 'at_least', value: 1 };
		case 'last_played':
			return { field: 'last_played', op: 'not_in_last', days: 90 };
	}
}

/** Deterministic JSON encoding for a validated rule group. */
export function serializeRuleGroup(group: AnyRuleGroup): string {
	return JSON.stringify({
		match: group.match,
		rules: group.rules.map(normalizeRule)
	});
}

export const serializeTrackRuleGroup: (group: TrackRuleGroup) => string = serializeRuleGroup;
