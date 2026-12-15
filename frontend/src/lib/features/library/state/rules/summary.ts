import type { AnyRule, AnyRuleGroup, RuleEntity } from './types';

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
	}
}

/** Compact one-line summary for a multi-rule group (hyphens only). */
export function summarizeRuleGroup(
	group: AnyRuleGroup,
	artistNames?: Readonly<Record<string, string>>,
	entity: RuleEntity = 'tracks'
): string {
	const joiner = group.match === 'any' ? ' or ' : ' - ';
	return group.rules.map((rule) => formatRule(rule, artistNames, entity)).join(joiner);
}
