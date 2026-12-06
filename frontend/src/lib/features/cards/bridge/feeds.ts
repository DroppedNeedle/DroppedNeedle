// Host-side bridge handler for `dn.feed(slug)`.
// Fetches admin-configured named read-only feeds through TanStack Query and
// maps hidden/missing/upstream refusals to uniform `CardBridgeError` codes.

import { api } from '$lib/api/client';
import { ApiError } from '$lib/api/errors';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { queryClient } from '$lib/queries/QueryClient';
import { CardQueryKeyFactory } from '$lib/queries/featureKeys';
import { STALE_LIVE } from '$lib/queries/staleTime';
import { authStore } from '$lib/stores/authStore.svelte';
import { CardBridgeError } from './errors';

export type CardFeedDataResponse = components['schemas']['CardFeedDataResponse'];

const FEED_SLUG_RE = /^[a-z0-9][a-z0-9-]{0,47}$/;
const UNIFORM_FEED_UNAVAILABLE = 'This feed is not available.';

function mapFeedError(err: unknown): never {
	if (err instanceof CardBridgeError) throw err;
	if (err instanceof ApiError) {
		if (err.status === 403 || err.status === 404) {
			throw new CardBridgeError('unavailable', UNIFORM_FEED_UNAVAILABLE);
		}
		if (err.status === 502 || err.status === 503) {
			throw new CardBridgeError('unavailable', 'This feed did not answer. Try again later.');
		}
		if (err.status === 422 && err.code === 'FEED_TOO_LARGE') {
			throw new CardBridgeError('too_big', err.message || 'This feed response is too large.');
		}
		if (err.status === 422) {
			throw new CardBridgeError('failed', err.message || 'This feed could not be read.');
		}
		if (err.status === 429) {
			throw new CardBridgeError('rate_limited', err.message || 'Too many feed requests.');
		}
		throw new CardBridgeError('failed', err.message || 'Feed request failed.');
	}
	throw new CardBridgeError(
		'failed',
		err instanceof Error ? err.message || 'Feed request failed.' : 'Feed request failed.'
	);
}

export async function handleCardFeedRpc(slug: string): Promise<CardFeedDataResponse> {
	if (typeof slug !== 'string' || !FEED_SLUG_RE.test(slug)) {
		throw new CardBridgeError('unavailable', UNIFORM_FEED_UNAVAILABLE);
	}
	const uid = authStore.user?.id;
	try {
		return await queryClient.fetchQuery({
			queryKey: CardQueryKeyFactory.feedData(uid, slug),
			staleTime: STALE_LIVE,
			queryFn: ({ signal }) =>
				api.v3.GET(v3('/api/v3/custom-cards/feeds/{slug}/data', { path: { slug } }), { signal })
		});
	} catch (err) {
		mapFeedError(err);
	}
}
