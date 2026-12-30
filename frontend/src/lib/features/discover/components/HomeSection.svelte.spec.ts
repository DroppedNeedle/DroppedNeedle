import { page } from 'vitest/browser';
import { describe, expect, it, onTestFinished } from 'vitest';

import type { ChartSection } from '$lib/features/discover/queries/types';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { HomeQueryKeyFactory } from '$lib/queries/featureKeys';
import { queryClient } from '$lib/queries/QueryClient';
import { fakeApi } from '$lib/test/api';
import { makeTrack, signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';

import HomeSectionPlayHarness from './HomeSectionPlayHarness.svelte';

const MBID = '00000000-0000-4000-8000-000000000118';
const ARTIST = 'artist-1180';

const albumSection = {
	title: 'Top picks',
	type: 'albums',
	items: [
		{
			kind: 'album',
			title: 'The Album',
			artist_name: 'The Artist',
			artist_id: ARTIST,
			cover_url: null,
			in_library: true,
			musicbrainz_id: MBID,
			requested: false,
			place: 'yours'
		}
	]
} as ChartSection;

describe('playing an album card from Home', () => {
	it('keeps the artist page on the queue', async () => {
		const user = signInAs('user');
		queryClient.setQueryData(HomeQueryKeyFactory.integrationStatus(user.id), {
			download_client: false,
			jellyfin: false,
			lastfm: false,
			library: false,
			listenbrainz: false,
			localfiles: true,
			navidrome: false,
			plex: false,
			sound_analysis: false,
			speakers: false,
			youtube: false,
			youtube_api: false
		});
		fakeApi({
			'GET /api/v3/download/access': { allowed: true },
			'GET /api/v3/library/tracks/{id}/loudness': {},
			'GET /api/v3/library/albums/match/{mbid}': {
				items: [makeTrack({ id: 'tf-1180', album_id: 'al-1180', artist_id: ARTIST })],
				verified_track_ids: [],
				limit: 500,
				offset: 0,
				total: 1
			}
		});

		await renderWithQuery(
			HomeSectionPlayHarness,
			{ section: albumSection },
			{ client: queryClient }
		);
		// Register after renderWithQuery and fakeApi so LIFO teardown stops
		// playback before query cancellation and fetch unstubbing.
		onTestFinished(() => playerStore.stop());
		await page.getByRole('button', { name: 'Play The Album' }).click();
		await expect.poll(() => playerStore.queue[0]?.artistId).toBe(ARTIST);
	});
});
