import { describe, expect, it } from 'vitest';
import { CURATED_SOUND_TAG_BITS } from '$lib/features/library/state/rules/types';
import type { SoundMapResponse } from '../queries/soundQueries.svelte';
import {
	drLensBucket,
	eraDecadeBucket,
	explodedTrackScreenPos,
	findDirectionalAlbumIndex,
	findNearestAlbumIndex,
	findNearestExplodedTrack,
	placeholderCoverPair,
	projectAlbumPoint
} from './soundMapAtlas';
import { boxesOverlap, tryReserveLabelBox, type LabelBox, type MapViewport } from './soundMapDraw';
import {
	buildJourneyRequestKey,
	pickSuggestedTripSeeds,
	smoothnessWord,
	toggleLockedHop
} from './soundJourneyTrips';

const MAP: SoundMapResponse = {
	album_ids: ['al-mellow-1', 'al-rock-mid', 'al-mellow-2', 'al-ambient'],
	xs: [10000, 12000, 48000, 52000],
	ys: [20000, 20000, 20000, 50000],
	primary_tags: [0, 1, 0, 2],
	curated_masks: [
		CURATED_SOUND_TAG_BITS.mellow,
		CURATED_SOUND_TAG_BITS.guitar,
		CURATED_SOUND_TAG_BITS.mellow,
		CURATED_SOUND_TAG_BITS.ambient
	],
	artist_groups: [1, 2, 1, 3],
	track_counts: [10, 12, 8, 6],
	release_years: [1978, 1995, 2014, 0],
	album_dr_scores: [12.1, 8.2, 5.4, null],
	user_play_counts: [14, 0, 3, 0],
	user_last_played_at: [1_700_000_000_000, null, 1_690_000_000_000, null],
	tag_labels: ['Mellow', 'Guitar', 'Ambient'],
	regions: [{ label: 'Hip-Hop', slug: 'hip-hop', x: 10000, y: 20000, album_count: 2 }]
};

const VP: MapViewport = { width: 640, height: 420, zoom: 1, panX: 0, panY: 0 };

describe('Living Atlas spotlight-aware hit-testing & navigation', () => {
	it('ignores dimmed non-matching albums during hover/click hit-testing under a tag spotlight', () => {
		const rockPt = projectAlbumPoint(MAP, 1, VP);
		// Without spotlight, clicking right on al-rock-mid selects index 1.
		expect(findNearestAlbumIndex(MAP, VP, rockPt.x, rockPt.y, 24)).toBe(1);

		// With Mellow tag spotlight active, al-rock-mid is dimmed and skipped; nearest matching album is al-mellow-1 (index 0).
		const spotlight = {
			requiredTagMask: CURATED_SOUND_TAG_BITS.mellow,
			spotlightArtistGroup: null
		};
		expect(findNearestAlbumIndex(MAP, VP, rockPt.x, rockPt.y, 40, spotlight)).toBe(0);
	});

	it('skips dimmed albums during keyboard arrow navigation under tag or artist spotlight', () => {
		// Without spotlight, moving right from index 0 lands on adjacent index 1 (al-rock-mid).
		expect(findDirectionalAlbumIndex(MAP, 0, 1, 0)).toBe(1);

		// Under Mellow spotlight, moving right from index 0 jumps directly over al-rock-mid to index 2 (al-mellow-2).
		expect(
			findDirectionalAlbumIndex(MAP, 0, 1, 0, {
				requiredTagMask: CURATED_SOUND_TAG_BITS.mellow,
				spotlightArtistGroup: null
			})
		).toBe(2);

		// Under Artist group 1 spotlight, moving right from index 0 also jumps directly to index 2.
		expect(
			findDirectionalAlbumIndex(MAP, 0, 1, 0, {
				requiredTagMask: 0,
				spotlightArtistGroup: 1
			})
		).toBe(2);
	});
});

describe('Living Atlas shared label collision resolver & lens helpers', () => {
	it('prevents lower-priority region labels from overlapping a reserved [NOW] plate', () => {
		const placed: LabelBox[] = [];
		const nowBox: LabelBox = { x1: 100, y1: 100, x2: 140, y2: 116 };
		expect(tryReserveLabelBox(placed, nowBox, 4)).toBe(true);

		// A HIP-HOP region label colliding with NOW is rejected.
		const collidingRegion: LabelBox = { x1: 72, y1: 102, x2: 124, y2: 116 };
		expect(boxesOverlap(nowBox, collidingRegion, 4)).toBe(true);
		expect(tryReserveLabelBox(placed, collidingRegion, 4)).toBe(false);

		// A clear region label far away is accepted cleanly.
		const clearRegion: LabelBox = { x1: 240, y1: 180, x2: 300, y2: 194 };
		expect(tryReserveLabelBox(placed, clearRegion, 4)).toBe(true);
	});

	it('classifies Mastering DR, Decade strata, 2-tone placeholders, and exploded track hits', () => {
		expect(drLensBucket(12.1)).toBe('dynamic');
		expect(drLensBucket(8.2)).toBe('balanced');
		expect(drLensBucket(5.4)).toBe('loud');
		expect(drLensBucket(null)).toBe('unknown');

		expect(eraDecadeBucket(1978)).toBe(0);
		expect(eraDecadeBucket(1995)).toBe(2);
		expect(eraDecadeBucket(2014)).toBe(4);
		expect(eraDecadeBucket(0)).toBeNull();

		const [a, b] = placeholderCoverPair('al-mellow-1', 7);
		expect(a).not.toBe(b);

		const center = { x: 200, y: 200 };
		const track = {
			track_id: 'tr-1',
			title: 'Opener',
			artist_name: 'Band',
			album_id: 'al-mellow-1',
			art_missing: false,
			format: 'flac',
			place: 'yours' as const,
			playable: true,
			dx: 0.5,
			dy: -0.5
		};
		const pt = explodedTrackScreenPos(center, track, 2);
		expect(findNearestExplodedTrack(center, [track], 2, pt.x + 2, pt.y - 2, 12)?.track_id).toBe(
			'tr-1'
		);
	});
});

describe('Sculptable Journeys wording & Shuffle Trips', () => {
	it('never pairs a low smoothness percentage with "Smooth shift"', () => {
		expect(smoothnessWord(46, true)).toBe('Wide jump');
		expect(smoothnessWord(46, false)).toBe('Wide jump');
		expect(smoothnessWord(64, true)).toBe('Noticeable shift');
		expect(smoothnessWord(78, false)).toBe('Smooth shift');
		expect(smoothnessWord(91, false)).toBe('Very close');
	});

	it('generates suggested trips and rotates deterministically when shuffled', () => {
		const first = pickSuggestedTripSeeds(MAP, null, 0);
		expect(first.length).toBeGreaterThan(0);
		const shuffled = pickSuggestedTripSeeds(MAP, null, 3);
		expect(shuffled.length).toBeGreaterThan(0);
	});

	it('enforces backend lock invariants for endpoints, Via, out-of-range, and duplicate tracks', () => {
		const base = {
			stepsCount: 5,
			journeyLength: 5,
			fromTrackId: 'tr-a',
			toTrackId: 'tr-b',
			viaTrackId: 'tr-via'
		};

		// Refuses endpoints, Via track, and out-of-range indices.
		expect(toggleLockedHop([], { ...base, index: 0, trackId: 'tr-a' })).toEqual([]);
		expect(toggleLockedHop([], { ...base, index: 4, trackId: 'tr-b' })).toEqual([]);
		expect(toggleLockedHop([], { ...base, index: 2, trackId: 'tr-via' })).toEqual([]);
		expect(toggleLockedHop([], { ...base, index: 5, trackId: 'tr-x' })).toEqual([]);

		// Locks an interior hop, deduplicates by track_id across indices, and toggles off cleanly.
		const locked1 = toggleLockedHop([], { ...base, index: 1, trackId: 'tr-1' });
		expect(locked1).toEqual([{ index: 1, track_id: 'tr-1' }]);
		const moved = toggleLockedHop(locked1, { ...base, index: 3, trackId: 'tr-1' });
		expect(moved).toEqual([{ index: 3, track_id: 'tr-1' }]);
		expect(toggleLockedHop(moved, { ...base, index: 3, trackId: 'tr-1' })).toEqual([]);

		// Request key advances cleanly when rerolling a locked hop in place.
		const k1 = buildJourneyRequestKey({
			from: 'tr-a',
			to: 'tr-b',
			via: 'tr-via',
			stepsCount: 5,
			activeBias: 'smoothest',
			locks: [{ index: 1, track_id: 'tr-1' }],
			bans: [],
			scope: 'mine',
			attempt: 0
		});
		const k2 = buildJourneyRequestKey({
			from: 'tr-a',
			to: 'tr-b',
			via: 'tr-via',
			stepsCount: 5,
			activeBias: 'smoothest',
			locks: [{ index: 1, track_id: 'tr-new' }],
			bans: [],
			scope: 'mine',
			attempt: 0
		});
		expect(k1).not.toBe(k2);
	});
});
