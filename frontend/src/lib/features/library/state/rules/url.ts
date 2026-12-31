import {
	isAudioHealthRuleValue,
	isCuratedSoundTag,
	leafCount,
	maxRules,
	MAX_RULE_GROUP_QUERY_BYTES,
	normalizeRule,
	serializeRuleGroup,
	utf8ByteLength,
	validateRule,
	type AlbumRuleGroup,
	type AnyRule,
	type AnyRuleGroup,
	type ArtistRuleGroup,
	type DurationOperator,
	type MembershipOperator,
	type NumberRangeOperator,
	type RatingOperator,
	type RecencyOperator,
	type RuleEntity,
	type RuleMatch,
	type TrackRuleGroup,
	type WindowOperator
} from './types';

const RULE_MATCHES = new Set<RuleMatch>(['all', 'any']);
const RATING_OPS = new Set<RatingOperator>(['is', 'at_least', 'at_most', 'is_unrated']);
const MEMBERSHIP_OPS = new Set<MembershipOperator>(['is', 'is_not']);
const NUMBER_RANGE_OPS = new Set<NumberRangeOperator>(['is', 'at_least', 'at_most', 'between']);
const RECENCY_OPS = new Set<RecencyOperator>(['in_last', 'not_in_last', 'never']);
const WINDOW_OPS = new Set<WindowOperator>(['in_last', 'not_in_last']);
const DURATION_OPS = new Set<DurationOperator>(['at_least', 'at_most', 'between']);

const ALLOWED_FIELDS: Record<RuleEntity, ReadonlySet<AnyRule['field']>> = {
	tracks: new Set<AnyRule['field']>([
		'rating',
		'favorite',
		'artist',
		'genre',
		'year',
		'play_count',
		'last_played',
		'date_added',
		'album_artist',
		'artist_taste',
		'duration',
		'lossless',
		'sound_tag',
		'dynamic_range',
		'loudness_range',
		'true_peak',
		'plr',
		'audio_health'
	]),
	albums: new Set<AnyRule['field']>(['rating', 'favorite', 'artist', 'genre', 'year']),
	artists: new Set<AnyRule['field']>(['rating', 'favorite'])
};

function isRecord(value: unknown): value is Record<string, unknown> {
	return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function hasOnlyKeys(record: Record<string, unknown>, allowed: readonly string[]): boolean {
	const set = new Set(allowed);
	return Object.keys(record).every((key) => set.has(key));
}

function parseRule(raw: unknown, allowedFields: ReadonlySet<AnyRule['field']>): AnyRule | null {
	if (!isRecord(raw) || typeof raw.field !== 'string') return null;
	if (!allowedFields.has(raw.field as AnyRule['field'])) return null;
	switch (raw.field) {
		case 'rating': {
			if (!hasOnlyKeys(raw, ['field', 'op', 'value'])) return null;
			if (typeof raw.op !== 'string' || !RATING_OPS.has(raw.op as RatingOperator)) return null;
			const op = raw.op as RatingOperator;
			if (op === 'is_unrated') {
				if (raw.value !== undefined && raw.value !== null) return null;
				return { field: 'rating', op };
			}
			if (typeof raw.value !== 'number') return null;
			const rule: AnyRule = { field: 'rating', op, value: raw.value };
			return validateRule(rule) === null ? normalizeRule(rule) : null;
		}
		case 'favorite': {
			if (!hasOnlyKeys(raw, ['field', 'value'])) return null;
			if (typeof raw.value !== 'boolean') return null;
			return { field: 'favorite', value: raw.value };
		}
		case 'artist': {
			if (!hasOnlyKeys(raw, ['field', 'op', 'artist_id'])) return null;
			if (typeof raw.op !== 'string' || !MEMBERSHIP_OPS.has(raw.op as MembershipOperator)) {
				return null;
			}
			if (typeof raw.artist_id !== 'string') return null;
			const rule: AnyRule = {
				field: 'artist',
				op: raw.op as MembershipOperator,
				artist_id: raw.artist_id
			};
			return validateRule(rule) === null ? normalizeRule(rule) : null;
		}
		case 'genre': {
			if (!hasOnlyKeys(raw, ['field', 'op', 'value'])) return null;
			if (typeof raw.op !== 'string' || !MEMBERSHIP_OPS.has(raw.op as MembershipOperator)) {
				return null;
			}
			if (typeof raw.value !== 'string') return null;
			const rule: AnyRule = {
				field: 'genre',
				op: raw.op as MembershipOperator,
				value: raw.value
			};
			return validateRule(rule) === null ? normalizeRule(rule) : null;
		}
		case 'year':
		case 'play_count':
		case 'dynamic_range':
		case 'loudness_range':
		case 'true_peak':
		case 'plr': {
			if (!hasOnlyKeys(raw, ['field', 'op', 'value', 'min', 'max'])) return null;
			if (typeof raw.op !== 'string' || !NUMBER_RANGE_OPS.has(raw.op as NumberRangeOperator)) {
				return null;
			}
			const op = raw.op as NumberRangeOperator;
			if (op === 'between') {
				if (raw.value !== undefined && raw.value !== null) return null;
				if (typeof raw.min !== 'number' || typeof raw.max !== 'number') return null;
				const rule: AnyRule = {
					field: raw.field,
					op: 'between',
					min: raw.min,
					max: raw.max
				};
				return validateRule(rule) === null ? normalizeRule(rule) : null;
			}
			if (
				(raw.min !== undefined && raw.min !== null) ||
				(raw.max !== undefined && raw.max !== null)
			) {
				return null;
			}
			if (typeof raw.value !== 'number') return null;
			const rule: AnyRule = { field: raw.field, op, value: raw.value };
			return validateRule(rule) === null ? normalizeRule(rule) : null;
		}
		case 'last_played': {
			if (!hasOnlyKeys(raw, ['field', 'op', 'days'])) return null;
			if (typeof raw.op !== 'string' || !RECENCY_OPS.has(raw.op as RecencyOperator)) {
				return null;
			}
			const op = raw.op as RecencyOperator;
			if (op === 'never') {
				if (raw.days !== undefined && raw.days !== null) return null;
				return { field: 'last_played', op: 'never' };
			}
			if (typeof raw.days !== 'number') return null;
			const rule: AnyRule = { field: 'last_played', op, days: raw.days };
			return validateRule(rule) === null ? normalizeRule(rule) : null;
		}
		case 'date_added': {
			if (!hasOnlyKeys(raw, ['field', 'op', 'days'])) return null;
			if (typeof raw.op !== 'string' || !WINDOW_OPS.has(raw.op as WindowOperator)) return null;
			if (typeof raw.days !== 'number') return null;
			const rule: AnyRule = { field: 'date_added', op: raw.op as WindowOperator, days: raw.days };
			return validateRule(rule) === null ? normalizeRule(rule) : null;
		}
		case 'artist_taste': {
			if (!hasOnlyKeys(raw, ['field', 'op'])) return null;
			if (typeof raw.op !== 'string' || !MEMBERSHIP_OPS.has(raw.op as MembershipOperator)) {
				return null;
			}
			return { field: 'artist_taste', op: raw.op as MembershipOperator };
		}
		case 'album_artist': {
			if (!hasOnlyKeys(raw, ['field', 'op', 'artist_id'])) return null;
			if (typeof raw.op !== 'string' || !MEMBERSHIP_OPS.has(raw.op as MembershipOperator)) {
				return null;
			}
			if (typeof raw.artist_id !== 'string') return null;
			const rule: AnyRule = {
				field: 'album_artist',
				op: raw.op as MembershipOperator,
				artist_id: raw.artist_id
			};
			return validateRule(rule) === null ? normalizeRule(rule) : null;
		}
		case 'duration': {
			if (!hasOnlyKeys(raw, ['field', 'op', 'value', 'min', 'max'])) return null;
			if (typeof raw.op !== 'string' || !DURATION_OPS.has(raw.op as DurationOperator)) {
				return null;
			}
			const op = raw.op as DurationOperator;
			if (op === 'between') {
				if (raw.value !== undefined && raw.value !== null) return null;
				if (typeof raw.min !== 'number' || typeof raw.max !== 'number') return null;
				const rule: AnyRule = { field: 'duration', op: 'between', min: raw.min, max: raw.max };
				return validateRule(rule) === null ? normalizeRule(rule) : null;
			}
			if (
				(raw.min !== undefined && raw.min !== null) ||
				(raw.max !== undefined && raw.max !== null)
			) {
				return null;
			}
			if (typeof raw.value !== 'number') return null;
			const rule: AnyRule = { field: 'duration', op, value: raw.value };
			return validateRule(rule) === null ? normalizeRule(rule) : null;
		}
		case 'lossless': {
			if (!hasOnlyKeys(raw, ['field', 'value'])) return null;
			if (typeof raw.value !== 'boolean') return null;
			return { field: 'lossless', value: raw.value };
		}
		case 'sound_tag': {
			if (!hasOnlyKeys(raw, ['field', 'op', 'value'])) return null;
			if (typeof raw.op !== 'string' || !MEMBERSHIP_OPS.has(raw.op as MembershipOperator)) {
				return null;
			}
			if (typeof raw.value !== 'string' || !isCuratedSoundTag(raw.value)) return null;
			return {
				field: 'sound_tag',
				op: raw.op as MembershipOperator,
				value: raw.value
			};
		}
		case 'audio_health': {
			if (!hasOnlyKeys(raw, ['field', 'value'])) return null;
			if (typeof raw.value !== 'string' || !isAudioHealthRuleValue(raw.value)) return null;
			return { field: 'audio_health', value: raw.value };
		}
		default:
			return null;
	}
}

/**
 * Defensively decode `?rules=` from a URL search parameter for `entity`.
 * Malformed, unknown/disallowed-field, invalid, or oversized (> 4096 bytes)
 * values return `null` silently without throwing or triggering navigation.
 */
export function parseRuleGroupParam(raw: string | null, entity: 'tracks'): TrackRuleGroup | null;
export function parseRuleGroupParam(raw: string | null, entity: 'albums'): AlbumRuleGroup | null;
export function parseRuleGroupParam(raw: string | null, entity: 'artists'): ArtistRuleGroup | null;
export function parseRuleGroupParam(raw: string | null, entity: RuleEntity): AnyRuleGroup | null;
export function parseRuleGroupParam(raw: string | null, entity: RuleEntity): AnyRuleGroup | null {
	if (!raw || utf8ByteLength(raw) > MAX_RULE_GROUP_QUERY_BYTES) return null;
	let parsed: unknown;
	try {
		parsed = JSON.parse(raw);
	} catch {
		return null;
	}
	if (!isRecord(parsed) || !hasOnlyKeys(parsed, ['match', 'rules'])) return null;
	if (typeof parsed.match !== 'string' || !RULE_MATCHES.has(parsed.match as RuleMatch)) {
		return null;
	}
	if (
		!Array.isArray(parsed.rules) ||
		parsed.rules.length === 0 ||
		parsed.rules.length > maxRules(entity)
	) {
		return null;
	}
	const allowedFields = ALLOWED_FIELDS[entity];
	const rules: AnyRule[] = [];
	for (const entry of parsed.rules) {
		const rule = parseRule(entry, allowedFields);
		if (!rule) return null;
		rules.push(rule);
	}
	return { match: parsed.match as RuleMatch, rules } as AnyRuleGroup;
}

export function parseTrackRuleGroupParam(raw: string | null): TrackRuleGroup | null {
	return parseRuleGroupParam(raw, 'tracks');
}

/** Encode a validated rule group for `?rules=` or the API `rule_group` param. */
export function encodeRuleGroupParam(group: AnyRuleGroup | null): string | null {
	if (!group || leafCount(group) === 0) return null;
	const serialized = serializeRuleGroup(group);
	return utf8ByteLength(serialized) <= MAX_RULE_GROUP_QUERY_BYTES ? serialized : null;
}
