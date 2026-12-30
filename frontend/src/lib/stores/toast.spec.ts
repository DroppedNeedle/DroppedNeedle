import { get } from 'svelte/store';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { ApiError, SessionExpiredError, TransportError } from '$lib/api/errors';
import { safeErrorMessage, toastStore } from './toast';

afterEach(() => {
	toastStore.hide();
	vi.useRealTimers();
	vi.restoreAllMocks();
});

describe('toastStore.fromError', () => {
	it('suppresses SessionExpiredError silently so no toast flashes during login redirect', () => {
		const spy = vi.spyOn(toastStore, 'show');
		toastStore.fromError(new SessionExpiredError(), "Couldn't save that");
		expect(spy).not.toHaveBeenCalled();
		expect(get(toastStore)).toBeNull();
	});

	it('prefers providerUnavailableMessage on 503 PROVIDER_UNAVAILABLE', () => {
		const error = new ApiError(503, 'Upstream down', 'PROVIDER_UNAVAILABLE', {
			provider: 'listenbrainz',
			retry_after: 45
		});
		toastStore.fromError(error, "Couldn't import playlist");
		expect(get(toastStore)).toMatchObject({
			type: 'error',
			message: 'ListenBrainz is not answering. Try again in 45 seconds.'
		});
	});

	it('shows the server message on 4xx ApiError and falls back when empty', () => {
		toastStore.fromError(
			new ApiError(409, 'Playlist name is already taken.', 'CONFLICT'),
			"Couldn't create playlist"
		);
		expect(get(toastStore)).toMatchObject({
			type: 'error',
			message: 'Playlist name is already taken.'
		});

		toastStore.fromError(new ApiError(400, '', 'INVALID_INPUT'), "Couldn't create playlist");
		expect(get(toastStore)).toMatchObject({
			type: 'error',
			message: "Couldn't create playlist"
		});

		toastStore.fromError(new ApiError(400, '   ', 'INVALID_INPUT'), "Couldn't create playlist");
		expect(get(toastStore)).toMatchObject({
			type: 'error',
			message: "Couldn't create playlist"
		});
	});

	it('preserves closed-list safe 5xx Unavailable server messages and scrubs unknown 5xx', () => {
		const safeCases: Array<[number, string, string]> = [
			[503, 'SERVER_BUSY', 'The server is busy. Try again in a moment.'],
			[502, 'REMOTE_UNAVAILABLE', 'Your media server did not answer or returned an error.'],
			[502, 'UPSTREAM_REFUSED', 'GitHub refused the request'],
			[503, 'UPSTREAM_RATE_LIMITED', 'GitHub is rate limiting this server, try again later'],
			[502, 'UPSTREAM_ERROR', 'GitHub could not be reached'],
			[502, 'UPSTREAM_UNREADABLE', 'GitHub sent an answer DroppedNeedle could not read.'],
			[
				503,
				'UPGRADE_REQUIRED',
				'DroppedNeedle needs its upgrade from v2. Open the web page to run it.'
			],
			[507, 'DISK_FULL', "The server's disk is full. An admin needs to free some space."],
			[502, 'CARD_FEED_UNAVAILABLE', 'The configured feed did not answer.']
		];
		for (const [status, code, message] of safeCases) {
			const error = new ApiError(status, message, code);
			toastStore.fromError(error, 'Action failed');
			expect(get(toastStore), code).toMatchObject({
				type: 'error',
				message
			});
			expect(safeErrorMessage(error, 'Action failed'), code).toBe(message);
		}

		// Whitespace-only message on a safe 5xx code still falls back cleanly.
		toastStore.fromError(new ApiError(503, '   ', 'SERVER_BUSY'), 'Action failed');
		expect(get(toastStore)).toMatchObject({ type: 'error', message: 'Action failed' });

		// Unknown/synthetic 5xx and raw proxy 502 stay on fallback.
		for (const error of [
			new ApiError(500, 'raw internal detail', 'UNKNOWN_5XX'),
			new ApiError(502, 'The server returned an unexpected error (HTTP 502).', '')
		]) {
			toastStore.fromError(error, 'Action failed');
			expect(get(toastStore)).toMatchObject({ type: 'error', message: 'Action failed' });
			expect(safeErrorMessage(error, 'Action failed')).toBe('Action failed');
		}
	});

	it('keeps fallback text on 5xx INTERNAL_ERROR, surfaces copyable ref, and holds for 10s', () => {
		vi.useFakeTimers();
		const errorId = '4f1c2a9e-7d3b-4c1a-9e2f-0123456789ab';
		const error = new ApiError(500, 'Internal server error (ref 4f1c2a9e)', 'INTERNAL_ERROR', {
			error_id: errorId
		});

		toastStore.fromError(error, "Couldn't delete the playlist");
		expect(get(toastStore)).toMatchObject({
			type: 'error',
			message: "Couldn't delete the playlist",
			ref: '4f1c2a9e'
		});

		vi.advanceTimersByTime(9_999);
		expect(get(toastStore)).not.toBeNull();
		vi.advanceTimersByTime(1);
		expect(get(toastStore)).toBeNull();
	});

	it('shows fallback without raw exception text for non-ref 5xx, TransportError, and plain Error', () => {
		for (const cause of [
			new ApiError(502, 'The server returned an unexpected error (HTTP 502).'),
			new TransportError('TRANSPORT_NETWORK', 'POST', '/api/v3/playlists'),
			new TypeError('Cannot read properties of undefined'),
			'opaque failure'
		]) {
			toastStore.fromError(cause, "Couldn't move the playlist");
			expect(get(toastStore)).toMatchObject({
				type: 'error',
				message: "Couldn't move the playlist"
			});
			expect(get(toastStore)?.ref).toBeUndefined();
		}
	});

	it('routes through toastStore.show and honors title, duration, and domain message override', () => {
		const spy = vi.spyOn(toastStore, 'show');
		const errorId = 'deadbeef-1111-2222-3333-444455556666';
		const internal = new ApiError(500, 'Internal server error', 'INTERNAL_ERROR', {
			error_id: errorId
		});

		toastStore.fromError(internal, 'Fallback', {
			title: 'Upload failed',
			duration: 8000,
			message: 'Custom hint.'
		});
		expect(spy).toHaveBeenCalledWith({
			title: 'Upload failed',
			duration: 8000,
			message: 'Custom hint. (ref deadbeef)',
			type: 'error'
		});
		expect(get(toastStore)).toMatchObject({
			title: 'Upload failed',
			message: 'Custom hint.',
			ref: 'deadbeef'
		});
	});
});
