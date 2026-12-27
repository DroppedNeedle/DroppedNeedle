import { expect, it } from 'vitest';

import { ApiError } from '$lib/api/errors';
import { describeServiceError } from './serviceError';

it('reads a not-configured answer as not set up, and names a service that is down and when to retry', () => {
	{
		// Shows a 409 PROVIDER_NOT_CONFIGURED read as not set up, with the server sentence.
		const sentence = 'Add a YouTube key in Settings to search videos.';
		const view = describeServiceError(
			new ApiError(409, sentence, 'PROVIDER_NOT_CONFIGURED'),
			'Discover'
		);

		expect(view.kind).toBe('not_configured');
		expect(view.title).toBe('Not set up yet');
		expect(view.message).toBe(sentence);
		expect(view.canRetry).toBe(false);
		expect(view.settingsHref).toBe('/settings');
	}

	{
		// Names the service that is down and when to try again.
		const error = new ApiError(
			503,
			'An outside service is not answering. Try again later.',
			'PROVIDER_UNAVAILABLE',
			{ error_id: 'req-1', provider: 'listenbrainz', retry_after: 30 }
		);
		const view = describeServiceError(error, 'Home');

		expect(view.kind).toBe('provider_down');
		expect(view.message).toBe('ListenBrainz is not answering. Try again in 30 seconds.');
		expect(view.canRetry).toBe(true);
	}
});

it("shows a server error's ref apart from its message", () => {
	const error = new ApiError(500, 'Internal server error (ref 4f1c2a9e)', 'INTERNAL_ERROR', {
		error_id: '4f1c2a9e-7d3b-4c1a-9e2f-0123456789ab'
	});
	const view = describeServiceError(error, 'Home');

	expect(view.kind).toBe('failed');
	expect(view.message).toBe('Internal server error');
	expect(view.ref).toBe('4f1c2a9e');
});
