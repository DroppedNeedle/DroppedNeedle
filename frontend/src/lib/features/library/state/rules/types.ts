import type { components } from '$lib/api/v3/openapi';

export type RuleMatch = components['schemas']['RuleMatch'];
export type RatingOperator = components['schemas']['RatingOperator'];
export type MembershipOperator = components['schemas']['MembershipOperator'];
export type TrackRule = components['schemas']['TrackRule'];
export type TrackRuleGroup = components['schemas']['TrackRuleGroup'];

export type RuleEntity = 'tracks' | 'albums' | 'artists';

export const MAX_RULES_PER_GROUP = 8;
export const MAX_RULE_GROUP_QUERY_BYTES = 4096;
export const MAX_GENRE_BYTES = 120;
export const MAX_ARTIST_ID_BYTES = 120;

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
	rule: TrackRule;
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
export function normalizeTrackRule(rule: TrackRule): TrackRule {
	switch (rule.field) {
		case 'plays':
		case 'last_played':
			return rule;
		case 'year':
			return { field: 'year', op: rule.op, value: rule.value };
		case 'rating':
			return rule.op === 'is_unrated'
				? { field: 'rating', op: 'is_unrated' }
				: { field: 'rating', op: rule.op, value: rule.value ?? 4 };
		case 'favorite':
			return { field: 'favorite', value: Boolean(rule.value) };
		case 'artist':
			return { field: 'artist', op: rule.op, artist_id: rule.artist_id.trim() };
		case 'genre':
			return { field: 'genre', op: rule.op, value: rule.value.trim() };
	}
}

/** Plain-English inline error for one rule, or `null` when valid. */
export function validateTrackRule(rule: TrackRule): string | null {
	switch (rule.field) {
		case 'plays':
			return Number.isInteger(rule.value) && rule.value >= 0 && rule.value <= 1000000
				? null
				: 'Enter a play count from 0 to 1000000.';
		case 'last_played':
			return Number.isInteger(rule.value) && rule.value >= 1 && rule.value <= 36500
				? null
				: 'Enter a number of days from 1 to 36500.';
		case 'year':
			return Number.isInteger(rule.value) && rule.value > 0 && rule.value <= 9999
				? null
				: 'Enter a year from 1 to 9999.';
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
			if (!value) return 'Enter a genre.';
			if (utf8ByteLength(value) > MAX_GENRE_BYTES) {
				return `Genre must be at most ${MAX_GENRE_BYTES} bytes.`;
			}
			if (hasControlChars(value)) return 'Genre contains invalid characters.';
			return null;
		}
	}
}

/** Default starter rule for a given field when switching fields or adding a rule. */
export function defaultRuleForField(field: TrackRule['field']): TrackRule {
	switch (field) {
		case 'plays':
			return { field: 'plays', op: 'at_least', value: 1 };
		case 'last_played':
			return { field: 'last_played', op: 'within', value: 30 };
		case 'year':
			return { field: 'year', op: 'is', value: new Date().getFullYear() };
		case 'rating':
			return { field: 'rating', op: 'at_least', value: 4 };
		case 'favorite':
			return { field: 'favorite', value: true };
		case 'artist':
			return { field: 'artist', op: 'is', artist_id: '' };
		case 'genre':
			return { field: 'genre', op: 'is', value: '' };
	}
}

/** Deterministic JSON encoding for a validated rule group. */
export function serializeTrackRuleGroup(group: TrackRuleGroup): string {
	return JSON.stringify({
		match: group.match,
		rules: group.rules.map(normalizeTrackRule)
	});
}
