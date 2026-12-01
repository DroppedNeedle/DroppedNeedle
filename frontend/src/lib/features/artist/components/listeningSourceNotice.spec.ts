import { describe, expect, it } from 'vitest';
import { listeningSourceNotice, type SectionSources } from './listeningSourceNotice';

const answer = (overrides: Partial<SectionSources>): SectionSources => ({
	source: 'listenbrainz',
	asked_source: 'listenbrainz',
	unavailable_sources: [],
	needs_account: [],
	configured: true,
	...overrides
});

describe('listeningSourceNotice', () => {
	it('says when ListenBrainz is unavailable or needs an account, and nothing when all is well', () => {
		const cases: [SectionSources, (SectionSources | undefined)[], string | null][] = [
			[answer({}), [undefined], null],
			[answer({ configured: false, unavailable_sources: ['listenbrainz'] }), [], null],
			[
				answer({ unavailable_sources: ['listenbrainz'] }),
				[],
				'ListenBrainz is off or unavailable. These lists may be out of date.'
			],
			[
				answer({ needs_account: ['listenbrainz'] }),
				[answer({})],
				'Link ListenBrainz under Profile > Scrobbling & Discovery to see popular songs and albums.'
			]
		];
		for (const [first, rest, expected] of cases) {
			expect(listeningSourceNotice([first, ...rest]), expected ?? 'quiet').toBe(expected);
		}
	});
});
