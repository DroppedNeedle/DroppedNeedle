import { describe, expect, it } from 'vitest';

import {
	listeningSourceNotice,
	SCROBBLING_PLACE,
	type SectionSources
} from './listeningSourceNotice';

function section(overrides: Partial<SectionSources> = {}): SectionSources {
	return {
		source: 'listenbrainz',
		asked_source: 'listenbrainz',
		configured: true,
		unavailable_sources: [],
		needs_account: [],
		...overrides
	};
}

describe('listeningSourceNotice', () => {
	it('returns null when nothing is configured or when ListenBrainz answered cleanly', () => {
		expect(listeningSourceNotice([null, undefined])).toBeNull();
		expect(
			listeningSourceNotice([section({ configured: false, unavailable_sources: ['listenbrainz'] })])
		).toBeNull();
		expect(listeningSourceNotice([section(), section()])).toBeNull();
	});

	it('prioritizes unlinked account guidance over unavailable_sources', () => {
		expect(SCROBBLING_PLACE).toBe('Profile > Scrobbling');
		const notice = listeningSourceNotice([
			section({ needs_account: ['listenbrainz'] }),
			section({ unavailable_sources: ['listenbrainz'] })
		]);
		expect(notice).toBe(
			'Link ListenBrainz under Profile > Scrobbling to see popular songs and albums.'
		);
	});

	it('reports temporary unavailability cleanly when configured and linked', () => {
		const notice = listeningSourceNotice([section({ unavailable_sources: ['listenbrainz'] })]);
		expect(notice).toBe('ListenBrainz is temporarily unavailable. These lists may be out of date.');
		expect(notice).not.toContain('off');
	});
});
