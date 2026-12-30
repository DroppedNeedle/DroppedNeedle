import { ConnectAppsQueryKeyFactory } from '$lib/queries/featureKeys';
import type { components } from '$lib/api/v3/openapi';
import { v3 } from '$lib/api/v3/endpoint';
import { api } from '$lib/api/client';
import { queryOptions } from '@tanstack/svelte-query';

export type Conversion = components['schemas']['Conversion'];
export type EffectiveTranscodeBitrates = components['schemas']['EffectiveTranscodeBitrates'];

// A song waits for this before it loads, so it never hangs on a server that is gone.
const READ_TIMEOUT_MS = 5_000;

/** Whether the server converts a track the browser cannot play. The player reads it. */
export const getPlaybackConversionQueryOptions = () =>
	queryOptions({
		queryKey: ConnectAppsQueryKeyFactory.conversion(),
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/playback/conversion'), { signal, timeoutMs: READ_TIMEOUT_MS }),
		// Offline it fails at once; by default it would wait for the network, and the song with it.
		networkMode: 'always'
	});
