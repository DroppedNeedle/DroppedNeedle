import type { components } from '$lib/api/v3/openapi';

export type RuleMatch = components['schemas']['RuleMatch'];
export type RatingOperator = components['schemas']['RatingOperator'];
export type MembershipOperator = components['schemas']['MembershipOperator'];
export type NumberRangeOperator = components['schemas']['NumberRangeOperator'];
export type RecencyOperator = components['schemas']['RecencyOperator'];
export type WindowOperator = components['schemas']['WindowOperator'];
export type DurationOperator = components['schemas']['DurationOperator'];
export type CuratedSoundTag = components['schemas']['CuratedSoundTag'];
export type AudioHealthRuleValue = components['schemas']['AudioHealthRuleValue'];
export type TrackRule = components['schemas']['TrackRule'];
export type TrackRuleGroup = components['schemas']['TrackRuleGroup'];
export type TrackRuleSubgroup = components['schemas']['TrackRuleSubgroup'];
export type AlbumRule = components['schemas']['AlbumRule'];
export type AlbumRuleGroup = components['schemas']['AlbumRuleGroup'];
export type ArtistRule = components['schemas']['ArtistRule'];
export type ArtistRuleGroup = components['schemas']['ArtistRuleGroup'];
export type SmartPlaylistSort = components['schemas']['SmartPlaylistSort'];
export type ListOrder = components['schemas']['ListOrder'];
export type NspImport = components['schemas']['NspImport'];

export type AnyRule = TrackRule | AlbumRule | ArtistRule;
export type AnyRuleGroup = TrackRuleGroup | AlbumRuleGroup | ArtistRuleGroup;

export type RuleEntity = 'tracks' | 'albums' | 'artists';

export const MAX_RULES_PER_GROUP = 8;
export const MAX_TRACK_RULES = 16;
export const MAX_RULE_GROUP_QUERY_BYTES = 4096;
export const MAX_GENRE_BYTES = 120;
export const MAX_ARTIST_ID_BYTES = 120;
export const MIN_YEAR = 1800;
export const MAX_YEAR = 2100;
export const MAX_PLAY_COUNT = 1_000_000;
export const MIN_RECENCY_DAYS = 1;
export const MAX_RECENCY_DAYS = 36_500;
export const MAX_DURATION_SECONDS = 86_400;
export const MIN_DR = 0;
export const MAX_DR = 60;
export const MIN_LRA = 0;
export const MAX_LRA = 100;
export const MIN_TRUE_PEAK = -60;
export const MAX_TRUE_PEAK = 12;
export const MIN_PLR = 0;
export const MAX_PLR = 60;

export const AUDIO_HEALTH_RULE_OPTIONS: readonly { value: AudioHealthRuleValue; label: string }[] =
	[
		{ value: 'verified_lossless', label: 'Verified lossless' },
		{ value: 'clean', label: 'Clean' },
		{ value: 'suspect_transcode', label: 'Suspect transcode' },
		{ value: 'corrupt_md5', label: 'Corrupt MD5' },
		{ value: 'padded_bit_depth', label: 'Padded 24-bit' }
	] as const;

export const AUDIO_HEALTH_RULE_LABELS: Readonly<Record<AudioHealthRuleValue, string>> =
	Object.fromEntries(AUDIO_HEALTH_RULE_OPTIONS.map((opt) => [opt.value, opt.label])) as Record<
		AudioHealthRuleValue,
		string
	>;

export function isAudioHealthRuleValue(value: string): value is AudioHealthRuleValue {
	return Object.prototype.hasOwnProperty.call(AUDIO_HEALTH_RULE_LABELS, value);
}

export function audioHealthRuleLabel(value: AudioHealthRuleValue): string {
	return AUDIO_HEALTH_RULE_LABELS[value] ?? value;
}

/**
 * The 14 curated sound tags in their exact backend bitmask order
 * (`server/library/src/sound/tags.rs::CuratedSoundTag::bit_index`).
 */
export const CURATED_SOUND_TAGS: readonly { value: CuratedSoundTag; label: string; bit: number }[] =
	[
		{ value: 'mellow', label: 'Mellow', bit: 1 << 0 },
		{ value: 'chill', label: 'Chill', bit: 1 << 1 },
		{ value: 'ambient', label: 'Ambient', bit: 1 << 2 },
		{ value: 'sad', label: 'Sad', bit: 1 << 3 },
		{ value: 'happy', label: 'Happy', bit: 1 << 4 },
		{ value: 'party', label: 'Party', bit: 1 << 5 },
		{ value: 'dance', label: 'Dance', bit: 1 << 6 },
		{ value: 'experimental', label: 'Experimental', bit: 1 << 7 },
		{ value: 'acoustic', label: 'Acoustic', bit: 1 << 8 },
		{ value: 'instrumental', label: 'Instrumental', bit: 1 << 9 },
		{ value: 'guitar', label: 'Guitar', bit: 1 << 10 },
		{ value: 'electronic', label: 'Electronic', bit: 1 << 11 },
		{ value: 'female_vocals', label: 'Female vocals', bit: 1 << 12 },
		{ value: 'male_vocals', label: 'Male vocals', bit: 1 << 13 }
	] as const;

export const CURATED_SOUND_TAG_LABELS: Readonly<Record<CuratedSoundTag, string>> =
	Object.fromEntries(CURATED_SOUND_TAGS.map((tag) => [tag.value, tag.label])) as Record<
		CuratedSoundTag,
		string
	>;

export const CURATED_SOUND_TAG_BITS: Readonly<Record<CuratedSoundTag, number>> = Object.fromEntries(
	CURATED_SOUND_TAGS.map((tag) => [tag.value, tag.bit])
) as Record<CuratedSoundTag, number>;

export function isCuratedSoundTag(value: string): value is CuratedSoundTag {
	return Object.prototype.hasOwnProperty.call(CURATED_SOUND_TAG_LABELS, value);
}

export function curatedSoundTagLabel(tag: CuratedSoundTag): string {
	return CURATED_SOUND_TAG_LABELS[tag] ?? tag;
}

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

/** One editable nested rule group in `RuleGroupEditor`, keyed by a stable client id. */
export interface RuleDraftGroup {
	id: string;
	match: RuleMatch;
	rows: RuleDraftRow[];
}

/** Seed passed from Tracks / Favourite Tracks / an imported `.nsp` when opening `SmartPlaylistEditor`. */
export interface SmartPlaylistSeed {
	ruleGroup: TrackRuleGroup;
	artists: Record<string, ArtistOption>;
	/** Active favourites scope (`/library/favorites/tracks` or `?favorites=1`). */
	favoritesActive: boolean;
	/** Non-rule toolbar filters (`q`, `formats`, `rating`) are active and will not be saved. */
	hasUnsavedToolbarFilters: boolean;
	/** Imported draft settings, when seeded from a `.nsp` file. */
	name?: string;
	sort?: SmartPlaylistSort;
	order?: ListOrder;
	limit?: number | null;
	importReport?: NspImport;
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

/** Maximum leaf rules allowed for one entity's group. */
export function maxRules(entity: RuleEntity): number {
	return entity === 'tracks' ? MAX_TRACK_RULES : MAX_RULES_PER_GROUP;
}

/** Total leaf rules in a group, nested subgroup leaves included. */
export function leafCount(group: AnyRuleGroup): number {
	let count = group.rules.length;
	if ('groups' in group && group.groups) {
		for (const subgroup of group.groups) count += subgroup.rules.length;
	}
	return count;
}

/** Format seconds as `m:ss` (minutes may exceed 59). */
export function formatClock(seconds: number): string {
	if (!Number.isFinite(seconds)) return '';
	const whole = Math.max(0, Math.round(seconds));
	const minutes = Math.floor(whole / 60);
	const rest = whole % 60;
	return `${minutes}:${String(rest).padStart(2, '0')}`;
}

/** Parse `m:ss` (or plain seconds) into seconds; null when unreadable. */
export function parseClock(raw: string): number | null {
	const text = raw.trim();
	if (!text) return null;
	const match = /^(\d+)(?::([0-5]?\d))?$/.exec(text);
	if (!match) return null;
	const minutes = Number(match[1]);
	const seconds = match[2] === undefined ? 0 : Number(match[2]);
	const total = match[2] === undefined ? minutes : minutes * 60 + seconds;
	return Number.isSafeInteger(total) ? total : null;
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
		case 'artist_taste':
			return { field: 'artist_taste', op: rule.op } as R;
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
		case 'date_added':
			return { field: 'date_added', op: rule.op, days: rule.days ?? 30 } as R;
		case 'album_artist':
			return { field: 'album_artist', op: rule.op, artist_id: rule.artist_id.trim() } as R;
		case 'duration':
			return (
				rule.op === 'between'
					? { field: 'duration', op: 'between', min: rule.min ?? null, max: rule.max ?? null }
					: { field: 'duration', op: rule.op, value: rule.value ?? null }
			) as R;
		case 'lossless':
			return { field: 'lossless', value: Boolean(rule.value) } as R;
		case 'sound_tag':
			return { field: 'sound_tag', op: rule.op, value: rule.value } as R;
		case 'dynamic_range':
		case 'loudness_range':
		case 'true_peak':
		case 'plr':
			return (
				rule.op === 'between'
					? { field: rule.field, op: 'between', min: rule.min ?? null, max: rule.max ?? null }
					: { field: rule.field, op: rule.op, value: rule.value ?? null }
			) as R;
		case 'audio_health':
			return { field: 'audio_health', value: rule.value } as R;
	}
}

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

function isDurationSecond(value: number | null | undefined, minAllowed: number): value is number {
	return (
		typeof value === 'number' &&
		Number.isInteger(value) &&
		value >= minAllowed &&
		value <= MAX_DURATION_SECONDS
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
		case 'artist_taste':
			return rule.op === 'is' || rule.op === 'is_not' ? null : 'Choose Yes or No.';
		case 'artist': {
			const id = rule.artist_id.trim();
			if (!id) return 'Choose an artist.';
			if (utf8ByteLength(id) > MAX_ARTIST_ID_BYTES) return 'Artist id is too long.';
			if (hasControlChars(id)) return 'Artist id contains invalid characters.';
			return null;
		}
		case 'album_artist': {
			const id = rule.artist_id.trim();
			if (!id) return 'Choose an album artist.';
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
		case 'date_added': {
			if (!isValidRecencyDays(rule.days)) {
				return 'Enter a number of days from 1 to 36,500.';
			}
			return null;
		}
		case 'duration': {
			if (rule.op === 'between') {
				if (!isDurationSecond(rule.min, 0)) return 'Enter a start length up to 1,440:00.';
				if (!isDurationSecond(rule.max, 0)) return 'Enter an end length up to 1,440:00.';
				if (rule.min > rule.max) return 'Start length must be at most end length.';
				return null;
			}
			const minAllowed = rule.op === 'at_least' ? 1 : 0;
			if (!isDurationSecond(rule.value, minAllowed)) {
				return rule.op === 'at_least'
					? 'Enter a length of at least 1 second.'
					: 'Enter a length up to 1,440:00.';
			}
			return null;
		}
		case 'lossless':
			return typeof rule.value === 'boolean' ? null : 'Choose Yes or No.';
		case 'sound_tag':
			return typeof rule.value === 'string' && isCuratedSoundTag(rule.value)
				? null
				: 'Choose a sound tag.';
		case 'dynamic_range':
		case 'loudness_range':
		case 'true_peak':
		case 'plr': {
			const bounds =
				rule.field === 'dynamic_range'
					? { min: MIN_DR, max: MAX_DR, label: 'DR', unit: 'DR' }
					: rule.field === 'loudness_range'
						? { min: MIN_LRA, max: MAX_LRA, label: 'LRA', unit: 'LU' }
						: rule.field === 'true_peak'
							? { min: MIN_TRUE_PEAK, max: MAX_TRUE_PEAK, label: 'True peak', unit: 'dBTP' }
							: { min: MIN_PLR, max: MAX_PLR, label: 'PLR', unit: 'dB' };
			const inRange = (v: number | null | undefined): v is number =>
				typeof v === 'number' && Number.isInteger(v) && v >= bounds.min && v <= bounds.max;
			if (rule.op === 'between') {
				if (!inRange(rule.min) || !inRange(rule.max)) {
					return `Enter whole ${bounds.unit} values from ${bounds.min} to ${bounds.max}.`;
				}
				if (rule.min > rule.max) {
					return `Minimum ${bounds.label} must be at most maximum ${bounds.label}.`;
				}
				return null;
			}
			if (!inRange(rule.value)) {
				return `Enter a whole number from ${bounds.min} to ${bounds.max} ${bounds.unit}.`;
			}
			return null;
		}
		case 'audio_health':
			return typeof rule.value === 'string' && isAudioHealthRuleValue(rule.value)
				? null
				: 'Choose an audio health state.';
	}
}

/** Default starter rule for a given field when switching fields or adding a rule. */
export function defaultRuleForField(field: AnyRule['field']): AnyRule {
	switch (field) {
		case 'rating':
			return { field: 'rating', op: 'at_least', value: 4 };
		case 'favorite':
			return { field: 'favorite', value: true };
		case 'artist':
			return { field: 'artist', op: 'is', artist_id: '' };
		case 'artist_taste':
			return { field: 'artist_taste', op: 'is' };
		case 'genre':
			return { field: 'genre', op: 'is', value: '' };
		case 'year':
			return { field: 'year', op: 'at_least', value: 2000 };
		case 'play_count':
			return { field: 'play_count', op: 'at_least', value: 1 };
		case 'last_played':
			return { field: 'last_played', op: 'not_in_last', days: 90 };
		case 'date_added':
			return { field: 'date_added', op: 'in_last', days: 30 };
		case 'album_artist':
			return { field: 'album_artist', op: 'is', artist_id: '' };
		case 'duration':
			return { field: 'duration', op: 'at_least', value: 180 };
		case 'lossless':
			return { field: 'lossless', value: true };
		case 'sound_tag':
			return { field: 'sound_tag', op: 'is', value: 'mellow' };
		case 'dynamic_range':
			return { field: 'dynamic_range', op: 'at_least', value: 11 };
		case 'loudness_range':
			return { field: 'loudness_range', op: 'at_least', value: 6 };
		case 'true_peak':
			return { field: 'true_peak', op: 'at_most', value: -1 };
		case 'plr':
			return { field: 'plr', op: 'at_least', value: 12 };
		case 'audio_health':
			return { field: 'audio_health', value: 'verified_lossless' };
	}
}

/** Deterministic JSON encoding for a validated rule group. */
export function serializeRuleGroup(group: AnyRuleGroup): string {
	const groups =
		'groups' in group && group.groups && group.groups.length > 0
			? group.groups.map((subgroup) => ({
					match: subgroup.match,
					rules: subgroup.rules.map(normalizeRule)
				}))
			: null;
	const serialized: Record<string, unknown> = {
		match: group.match,
		rules: group.rules.map(normalizeRule)
	};
	if (groups) serialized.groups = groups;
	return JSON.stringify(serialized);
}
