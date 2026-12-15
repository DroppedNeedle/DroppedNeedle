import {
	MAX_RULES_PER_GROUP,
	MAX_RULE_GROUP_QUERY_BYTES,
	normalizeTrackRule,
	serializeTrackRuleGroup,
	utf8ByteLength,
	validateTrackRule,
	type MembershipOperator,
	type RatingOperator,
	type RuleMatch,
	type TrackRule,
	type TrackRuleGroup
} from './types';

const RULE_MATCHES = new Set<RuleMatch>(['all', 'any']);
const RATING_OPS = new Set<RatingOperator>(['is', 'at_least', 'at_most', 'is_unrated']);
const MEMBERSHIP_OPS = new Set<MembershipOperator>(['is', 'is_not']);

function isRecord(value: unknown): value is Record<string, unknown> {
	return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function hasOnlyKeys(record: Record<string, unknown>, allowed: readonly string[]): boolean {
	const set = new Set(allowed);
	return Object.keys(record).every((key) => set.has(key));
}

function parseRule(raw: unknown): TrackRule | null {
	if (!isRecord(raw) || typeof raw.field !== 'string') return null;
	switch (raw.field) {
		case 'last_played': {
			if (!hasOnlyKeys(raw, ['field', 'op', 'value']) || typeof raw.value !== 'number') return null;
			const op = raw.op;
			if (op !== 'within' && op !== 'older_than') return null;
			const rule: TrackRule = { field: raw.field, op, value: raw.value };
			return validateTrackRule(rule) === null ? rule : null;
		}
		case 'plays':
		case 'year': {
			if (!hasOnlyKeys(raw, ['field', 'op', 'value']) || typeof raw.value !== 'number') return null;
			const op = raw.op;
			if (op !== 'is' && op !== 'at_least' && op !== 'at_most') return null;
			const rule: TrackRule = { field: raw.field, op, value: raw.value };
			return validateTrackRule(rule) === null ? rule : null;
		}
		case 'rating': {
			if (!hasOnlyKeys(raw, ['field', 'op', 'value'])) return null;
			if (typeof raw.op !== 'string' || !RATING_OPS.has(raw.op as RatingOperator)) return null;
			const op = raw.op as RatingOperator;
			if (op === 'is_unrated') {
				if (raw.value !== undefined && raw.value !== null) return null;
				return { field: 'rating', op };
			}
			if (typeof raw.value !== 'number') return null;
			const rule: TrackRule = { field: 'rating', op, value: raw.value };
			return validateTrackRule(rule) === null ? normalizeTrackRule(rule) : null;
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
			const rule: TrackRule = {
				field: 'artist',
				op: raw.op as MembershipOperator,
				artist_id: raw.artist_id
			};
			return validateTrackRule(rule) === null ? normalizeTrackRule(rule) : null;
		}
		case 'genre': {
			if (!hasOnlyKeys(raw, ['field', 'op', 'value'])) return null;
			if (typeof raw.op !== 'string' || !MEMBERSHIP_OPS.has(raw.op as MembershipOperator)) {
				return null;
			}
			if (typeof raw.value !== 'string') return null;
			const rule: TrackRule = {
				field: 'genre',
				op: raw.op as MembershipOperator,
				value: raw.value
			};
			return validateTrackRule(rule) === null ? normalizeTrackRule(rule) : null;
		}
		default:
			return null;
	}
}

/**
 * Defensively decode `?rules=` from a URL search parameter.
 * Malformed, unknown-field, invalid, or oversized (> 4096 bytes) values
 * return `null` silently without throwing or triggering navigation.
 */
export function parseTrackRuleGroupParam(raw: string | null): TrackRuleGroup | null {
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
		parsed.rules.length > MAX_RULES_PER_GROUP
	) {
		return null;
	}
	const rules: TrackRule[] = [];
	for (const entry of parsed.rules) {
		const rule = parseRule(entry);
		if (!rule) return null;
		rules.push(rule);
	}
	return { match: parsed.match as RuleMatch, rules };
}

/** Encode a validated rule group for `?rules=` or the API `rule_group` param. */
export function encodeTrackRuleGroupParam(group: TrackRuleGroup | null): string | null {
	if (!group || group.rules.length === 0) return null;
	const serialized = serializeTrackRuleGroup(group);
	return utf8ByteLength(serialized) <= MAX_RULE_GROUP_QUERY_BYTES ? serialized : null;
}
