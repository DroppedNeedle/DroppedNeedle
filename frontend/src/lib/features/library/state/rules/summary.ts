import {
	audioHealthRuleLabel,
	curatedSoundTagLabel,
	formatClock,
	type AnyRule,
	type AnyRuleGroup,
	type RuleEntity
} from './types';

function stars(value: number): string {
	return `${value} ${value === 1 ? 'star' : 'stars'}`;
}

/** Short plain-English label for one rule pill or chip. */
export function formatRule(
	rule: AnyRule,
	artistNames?: Readonly<Record<string, string>>,
	entity: RuleEntity = 'tracks'
): string {
	switch (rule.field) {
		case 'rating': {
			if (rule.op === 'is_unrated') return 'Unrated';
			const value = rule.value ?? 1;
			if (rule.op === 'at_least') return `${value}+ ${value === 1 ? 'star' : 'stars'}`;
			if (rule.op === 'at_most') return `Up to ${stars(value)}`;
			return stars(value);
		}
		case 'favorite':
			return rule.value ? 'Favourite' : 'Not favourite';
		case 'artist': {
			const name = artistNames?.[rule.artist_id]?.trim() || rule.artist_id;
			return rule.op === 'is_not' ? `Artist is not ${name}` : `Artist is ${name}`;
		}
		case 'genre':
			return rule.op === 'is_not' ? `Genre is not ${rule.value}` : `Genre is ${rule.value}`;
		case 'year': {
			const prefix = entity === 'albums' ? 'Release year' : 'Track year';
			if (rule.op === 'between') {
				return `${prefix} ${rule.min ?? ''}-${rule.max ?? ''}`;
			}
			const value = rule.value ?? '';
			if (rule.op === 'at_least') return `${prefix} ${value}+`;
			if (rule.op === 'at_most') return `${prefix} up to ${value}`;
			return `${prefix} ${value}`;
		}
		case 'play_count': {
			if (rule.op === 'between') {
				return `Played ${rule.min ?? 0}-${rule.max ?? 0} times`;
			}
			const v = rule.value ?? 0;
			const unit = v === 1 ? 'time' : 'times';
			if (rule.op === 'at_least') return `Played ${v}+ ${unit}`;
			if (rule.op === 'at_most') return v === 0 ? 'Played 0 times' : `Played up to ${v} ${unit}`;
			return `Played ${v} ${unit}`;
		}
		case 'last_played': {
			if (rule.op === 'never') return 'Never played';
			const d = rule.days ?? 1;
			const unit = d === 1 ? 'day' : 'days';
			if (rule.op === 'in_last') return `Played in last ${d} ${unit}`;
			return `Not played in ${d} ${unit}`;
		}
		case 'date_added': {
			const d = rule.days;
			const unit = d === 1 ? 'day' : 'days';
			if (rule.op === 'in_last') return `Added in the last ${d} ${unit}`;
			return `Added more than ${d} ${unit} ago`;
		}
		case 'artist_taste':
			return rule.op === 'is_not' ? 'Artist not in my taste' : 'Artist in my taste';
		case 'album_artist': {
			const name = artistNames?.[rule.artist_id]?.trim() || rule.artist_id;
			return rule.op === 'is_not' ? `Album artist is not ${name}` : `Album artist is ${name}`;
		}
		case 'duration': {
			if (rule.op === 'between') {
				return `Between ${formatClock(rule.min ?? 0)} and ${formatClock(rule.max ?? 0)}`;
			}
			const clock = formatClock(rule.value ?? 0);
			return rule.op === 'at_least' ? `At least ${clock}` : `At most ${clock}`;
		}
		case 'lossless':
			return rule.value ? 'Lossless' : 'Lossy';
		case 'sound_tag': {
			const label = curatedSoundTagLabel(rule.value);
			return rule.op === 'is_not' ? `Sound tag is not ${label}` : `Sound tag is ${label}`;
		}
		case 'dynamic_range': {
			if (rule.op === 'between') return `DR ${rule.min ?? ''}-${rule.max ?? ''}`;
			const v = rule.value ?? '';
			if (rule.op === 'at_least') return `DR ${v}+`;
			if (rule.op === 'at_most') return `DR up to ${v}`;
			return `DR ${v}`;
		}
		case 'loudness_range': {
			if (rule.op === 'between') return `LRA ${rule.min ?? ''}-${rule.max ?? ''} LU`;
			const v = rule.value ?? '';
			if (rule.op === 'at_least') return `LRA ${v}+ LU`;
			if (rule.op === 'at_most') return `LRA up to ${v} LU`;
			return `LRA ${v} LU`;
		}
		case 'true_peak': {
			if (rule.op === 'between') return `True peak ${rule.min ?? ''}-${rule.max ?? ''} dBTP`;
			const v = rule.value ?? '';
			if (rule.op === 'at_least') return `True peak ${v}+ dBTP`;
			if (rule.op === 'at_most') return `True peak up to ${v} dBTP`;
			return `True peak ${v} dBTP`;
		}
		case 'plr': {
			if (rule.op === 'between') return `PLR ${rule.min ?? ''}-${rule.max ?? ''} dB`;
			const v = rule.value ?? '';
			if (rule.op === 'at_least') return `PLR ${v}+ dB`;
			if (rule.op === 'at_most') return `PLR up to ${v} dB`;
			return `PLR ${v} dB`;
		}
		case 'audio_health':
			return `Audio health is ${audioHealthRuleLabel(rule.value)}`;
	}
}

function summarizeRules(
	match: AnyRuleGroup['match'],
	rules: AnyRule[],
	artistNames?: Readonly<Record<string, string>>,
	entity: RuleEntity = 'tracks'
): string {
	return rules
		.map((rule) => formatRule(rule, artistNames, entity))
		.join(match === 'any' ? ' or ' : ' - ');
}

/** Compact one-line summary for a multi-rule group (hyphens only). */
export function summarizeRuleGroup(
	group: AnyRuleGroup,
	artistNames?: Readonly<Record<string, string>>,
	entity: RuleEntity = 'tracks'
): string {
	const parts: string[] = [];
	if (group.rules.length > 0) {
		parts.push(summarizeRules(group.match, group.rules, artistNames, entity));
	}
	if ('groups' in group && group.groups) {
		for (const subgroup of group.groups) {
			if (subgroup.rules.length === 0) continue;
			parts.push(`(${summarizeRules(subgroup.match, subgroup.rules, artistNames, entity)})`);
		}
	}
	return parts.join(' · ');
}
