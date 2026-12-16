import { docsUrl } from '$lib/ui/docsUrl';
import type { MusicBrainzSourceMode } from '$lib/features/settings/queries/musicbrainz/types';

export type { MusicBrainzSourceMode } from '$lib/features/settings/queries/musicbrainz/types';

/** The guide for a source: running your own mirror, or choosing one. */
export function musicBrainzGuideHref(mode: MusicBrainzSourceMode): string {
	return docsUrl(
		mode === 'mirror' ? 'musicbrainz-mirror-selfhosting' : 'choose-a-musicbrainz-source'
	);
}

export const BRAINZMASH_ENDPOINT_URL = 'https://api.brainzmash.cc/ws/2';
/** Public sources use explicit provider-specific wire policies. */
export const OFFICIAL_RATE_MAX = 1;
export const BRAINZMASH_RATE_MAX = 10;
export const NON_OFFICIAL_RATE_MAX = 500;

export interface SourceBounds {
	rateMax: number;
	allowUnlimitedRate: boolean;
}

export function sourceBounds(mode: MusicBrainzSourceMode): SourceBounds {
	if (mode === 'brainzmash') {
		return {
			rateMax: BRAINZMASH_RATE_MAX,
			allowUnlimitedRate: false
		};
	}
	if (mode === 'official') {
		return {
			rateMax: OFFICIAL_RATE_MAX,
			allowUnlimitedRate: false
		};
	}
	return {
		rateMax: NON_OFFICIAL_RATE_MAX,
		allowUnlimitedRate: true
	};
}

export function displayVerifyMessage(
	message: string,
	source: MusicBrainzSourceMode | boolean
): string {
	const mode = typeof source === 'boolean' ? (source ? 'official' : 'mirror') : source;
	if (mode === 'official' || !/rate-limited/i.test(message)) return message;
	return mode === 'brainzmash'
		? 'Connected, but BrainzMash is busy (503). No other source is used instead.'
		: 'Connected, but the server is busy (503). A mirror often answers this while its search index builds; lowering the rate will not help.';
}

export interface SourceCardCopy {
	mode: MusicBrainzSourceMode;
	title: string;
	blurb: string;
}

export const MUSICBRAINZ_SOURCE_CARDS: SourceCardCopy[] = [
	{
		mode: 'brainzmash',
		title: 'BrainzMash (recommended)',
		blurb: 'Built in. Read-only, no account needed.'
	},
	{
		mode: 'official',
		title: 'Official',
		blurb: 'musicbrainz.org, at 1 request a second.'
	},
	{
		mode: 'mirror',
		title: 'Self-hosted mirror',
		blurb: 'Your own copy. Needs 8-16 GB of RAM and 100-350 GB of disk.'
	},
	{
		mode: 'community',
		title: 'Community server',
		blurb: "Someone else's server answers for you."
	}
];

/** Said whenever BrainzMash is chosen; the full disclosure is what a pending proposal asks consent to. */
export const BRAINZMASH_PRIVACY_LINE =
	'BrainzMash sees your searches. Some have shown on its public dashboard.';

export const BRAINZMASH_PRIVACY_DISCLOSURE =
	'BrainzMash receives MusicBrainz query terms and normal connection metadata. Recent search terms and partial network or location information have appeared on its public dashboard. Retention, redaction, and exact client-IP handling are unspecified.';

export const COMMUNITY_RISK_LINE =
	'Run by a volunteer who can see your searches and could return wrong data.';

export const COMMUNITY_CONFIRM_LABEL =
	'I understand the risks of routing identity data through a server I do not control.';

export const OFFICIAL_ENDPOINT_URL = 'https://musicbrainz.org/ws/2';
