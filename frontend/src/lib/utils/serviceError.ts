import { ApiError, splitErrorRef, TransportError } from '$lib/api/errors';
import { authStore } from '$lib/stores/authStore.svelte';

/** How a page explains a failed read: one plain reason and what to do. */
export interface ServiceErrorView {
	kind:
		| 'not_configured'
		| 'not_available'
		| 'provider_down'
		| 'rate_limited'
		| 'disk_full'
		| 'offline'
		| 'failed';
	title: string;
	message: string;
	/** Retrying right away can help (network blips, server errors). */
	canRetry: boolean;
	/** Where the person can fix it, when an admin setting is the cause. */
	settingsHref?: string;
	/** The ref a failed request answers with, shown apart from the message. */
	ref?: string;
}

/**
 * Names of the outside services, by the key the server reports them under:
 * an error's `details.provider`, a rate row's or cache source's name, and a
 * service health entry.
 */
export const PROVIDER_NAMES: Readonly<Record<string, string>> = {
	musicbrainz: 'MusicBrainz',
	brainzmash: 'BrainzMash',
	'musicbrainz-brainzmash': 'BrainzMash',
	'musicbrainz-mirror': 'MusicBrainz mirror',
	listenbrainz: 'ListenBrainz',
	lastfm: 'Last.fm',
	scrobble_server: 'The scrobble server',
	coverartarchive: 'Cover Art Archive',
	audiodb: 'TheAudioDB',
	'audiodb-premium': 'TheAudioDB premium',
	'audiodb-media': 'TheAudioDB images',
	acoustid: 'AcoustID',
	'wikimedia-api': 'Wikimedia',
	'wikimedia-media': 'Wikimedia images',
	discogs: 'Discogs',
	itunes: 'iTunes',
	deezer: 'Deezer',
	lrclib: 'LRCLIB',
	'lrclib-custom': 'LRCLIB',
	wikidata: 'Wikidata',
	youtube: 'YouTube',
	jambase: 'JamBase',
	ticketmaster: 'Ticketmaster',
	skiddle: 'Skiddle',
	geocoding: 'Open-Meteo',
	'open-meteo': 'Open-Meteo',
	github: 'GitHub',
	spotify: 'Spotify',
	plextv: 'Plex',
	newznab: 'Newznab',
	hibp: 'Have I Been Pwned',
	oidc: 'Your sign-in provider',
	purchase: 'Purchase links',
	plugins: 'Plugins',
	previews: 'Previews'
};

function detail(error: ApiError, key: string): unknown {
	const details = error.details;
	return details && typeof details === 'object' ? (details as Record<string, unknown>)[key] : null;
}

function providerName(error: ApiError): string {
	const key = detail(error, 'provider');
	if (typeof key !== 'string' || !key) return 'An outside service';
	return PROVIDER_NAMES[key] ?? key;
}

function waitPhrase(seconds: unknown): string {
	if (typeof seconds !== 'number' || !Number.isFinite(seconds) || seconds <= 0) {
		return 'Try again later.';
	}
	if (seconds < 120) {
		const whole = Math.ceil(seconds);
		return `Try again in ${whole} ${whole === 1 ? 'second' : 'seconds'}.`;
	}
	return `Try again in ${Math.ceil(seconds / 60)} minutes.`;
}

/**
 * The sentence for a 503 PROVIDER_UNAVAILABLE: which service is down and
 * when to try again, from `details.provider` and `details.retry_after`.
 * Null for any other error.
 */
export function providerUnavailableMessage(error: unknown): string | null {
	if (!(error instanceof ApiError) || error.code !== 'PROVIDER_UNAVAILABLE') return null;
	return `${providerName(error)} is not answering. ${waitPhrase(detail(error, 'retry_after'))}`;
}

/**
 * Turn a read error into the friendly state Home, Discover and genre pages
 * show. The server answers 409 NOT_CONFIGURED or PROVIDER_NOT_CONFIGURED
 * when a service needs setting up, 409 NOT_AVAILABLE when this version does
 * not have the feature, 503 PROVIDER_UNAVAILABLE when an outside service is
 * down, and 429 (RATE_LIMITED or QUOTA_EXCEEDED) when a usage limit is
 * spent.
 */
export function describeServiceError(error: unknown, what: string): ServiceErrorView {
	const serverMessage = error instanceof Error && error.message ? error.message : '';
	if (error instanceof TransportError) {
		return {
			kind: 'offline',
			title: "Can't reach DroppedNeedle",
			message: `${what} couldn't load because the server didn't answer. Check your connection.`,
			canRetry: true
		};
	}
	if (error instanceof ApiError) {
		const providerDown = providerUnavailableMessage(error);
		if (providerDown) {
			return {
				kind: 'provider_down',
				title: `${what} didn't load`,
				message: providerDown,
				canRetry: true
			};
		}
		if (error.status === 507 || error.code === 'DISK_FULL') {
			return {
				kind: 'disk_full',
				title: 'Server storage is full',
				message:
					serverMessage || `${what} couldn't finish because the server has run out of storage.`,
				canRetry: false
			};
		}
		if (
			error.status === 409 &&
			(error.code === 'NOT_CONFIGURED' || error.code === 'PROVIDER_NOT_CONFIGURED')
		) {
			if (!authStore.isAdmin) {
				return {
					kind: 'not_configured',
					title: 'Not set up yet',
					message: 'Ask an admin to connect this service.',
					canRetry: false
				};
			}
			return {
				kind: 'not_configured',
				title: 'Not set up yet',
				message: serverMessage || `${what} needs a service that hasn't been set up.`,
				canRetry: false,
				settingsHref: '/settings'
			};
		}
		if (error.status === 409 && error.code === 'NOT_AVAILABLE') {
			return {
				kind: 'not_available',
				title: 'Not available here',
				message: serverMessage || `${what} isn't available in this version of DroppedNeedle.`,
				canRetry: false
			};
		}
		if (error.status === 429) {
			return {
				kind: 'rate_limited',
				title: 'Limit reached for now',
				message:
					serverMessage || `${what} hit a usage limit. It resets on its own; try again later.`,
				canRetry: false
			};
		}
	}
	const { text, ref } = splitErrorRef(serverMessage);
	return {
		kind: 'failed',
		title: `${what} didn't load`,
		message: text || 'Something went wrong on the server.',
		canRetry: true,
		ref: ref ?? undefined
	};
}
