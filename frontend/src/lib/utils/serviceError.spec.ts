import { afterEach, expect, it } from 'vitest';

import { ApiError } from '$lib/api/errors';
import { authStore, type AuthUser } from '$lib/stores/authStore.svelte';
import { describeServiceError } from './serviceError';

function makeUser(role: AuthUser['role']): AuthUser {
	return {
		id: `user-${role}`,
		display_name: role,
		role,
		email: null,
		avatar_url: null,
		username: role,
		username_display: role,
		providers: []
	};
}

afterEach(() => {
	authStore.clear();
});

it('reads a not-configured answer as not set up, gates settingsHref on admin, and names a service that is down', () => {
	{
		// Admin sees the server sentence and a direct settingsHref.
		authStore.setUser(makeUser('admin'));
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
		// Non-admin gets plain guidance without an admin /settings link.
		authStore.setUser(makeUser('user'));
		const view = describeServiceError(
			new ApiError(
				409,
				'Add a YouTube key in Settings to search videos.',
				'PROVIDER_NOT_CONFIGURED'
			),
			'Discover'
		);

		expect(view.kind).toBe('not_configured');
		expect(view.title).toBe('Not set up yet');
		expect(view.message).toBe('Ask an admin to connect this service.');
		expect(view.canRetry).toBe(false);
		expect(view.settingsHref).toBeUndefined();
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

it('maps HTTP 507 and DISK_FULL to non-retryable disk_full', () => {
	const byStatus = describeServiceError(new ApiError(507, 'Out of space'), 'Downloads');
	expect(byStatus.kind).toBe('disk_full');
	expect(byStatus.title).toBe('Server storage is full');
	expect(byStatus.canRetry).toBe(false);

	const byCode = describeServiceError(new ApiError(500, '', 'DISK_FULL'), 'Library scan');
	expect(byCode.kind).toBe('disk_full');
	expect(byCode.title).toBe('Server storage is full');
	expect(byCode.canRetry).toBe(false);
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
