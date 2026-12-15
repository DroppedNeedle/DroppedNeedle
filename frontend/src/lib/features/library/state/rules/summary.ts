import type { TrackRule, TrackRuleGroup } from './types';

function stars(value: number): string {
	return `${value} ${value === 1 ? 'star' : 'stars'}`;
}

/** Short plain-English label for one rule pill or chip. */
export function formatRule(
	rule: TrackRule,
	artistNames?: Readonly<Record<string, string>>
): string {
	switch (rule.field) {
		case 'rating': {
			if (rule.op === 'is_unrated') return 'Unrated';
			const value = rule.value ?? 1;
			if (rule.op === 'at_least') return `${value}+ ${value === 1 ? 'star' : 'stars'}`;
			if (rule.op === 'at_most') return `Up to ${stars(value)}`;
			return stars(value);
		}
		case 'last_played':
			return `${rule.op === 'within' ? 'Played' : 'Not played'} in the last ${rule.value} ${rule.value === 1 ? 'day' : 'days'}`;
		case 'plays':
			return `My plays ${rule.op.replace('_', ' ')} ${rule.value}`;
		case 'year':
			return `Released ${rule.op === 'at_most' ? 'by' : rule.op === 'at_least' ? 'from' : 'in'} ${rule.value}`;
		case 'favorite':
			return rule.value ? 'Favourite' : 'Not favourite';
		case 'artist': {
			const name = artistNames?.[rule.artist_id]?.trim() || rule.artist_id;
			return rule.op === 'is_not' ? `Artist is not ${name}` : `Artist is ${name}`;
		}
		case 'genre':
			return rule.op === 'is_not' ? `Genre is not ${rule.value}` : `Genre is ${rule.value}`;
	}
}

/** Compact one-line summary for a multi-rule group (hyphens only). */
export function summarizeRuleGroup(
	group: TrackRuleGroup,
	artistNames?: Readonly<Record<string, string>>
): string {
	const joiner = group.match === 'any' ? ' or ' : ' - ';
	return group.rules.map((rule) => formatRule(rule, artistNames)).join(joiner);
}
