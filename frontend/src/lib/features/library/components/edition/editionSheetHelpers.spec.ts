import { describe, expect, it } from 'vitest';
import type { components } from '$lib/api/v3/openapi';
import {
	buildLibraryGroups,
	buildRequestGroups,
	candidateMatchPercent,
	copyEditionFallback,
	filterEditionGroups,
	formatCandidatePenalties,
	type AlbumEditionItem
} from './editionSheetHelpers';
import type { EditionRequestPick } from './editionSheetState.svelte';

type EditionStatus = components['schemas']['EditionStatusView'];
type EditionPlan = components['schemas']['EditionPlanView'];
type SearchItem = components['schemas']['ReleaseEditionSearchResponse']['items'][number];

function edition(releaseMbid: string, overrides: Partial<AlbumEditionItem> = {}): AlbumEditionItem {
	return {
		release_mbid: releaseMbid,
		title: 'Rumours',
		disambiguation: null,
		date: '2011-05-01',
		country: 'US',
		media_formats: ['CD'],
		track_count: 11,
		is_owned: false,
		is_pinned: false,
		...overrides
	};
}

function baseStatus(overrides: Partial<EditionStatus> = {}): EditionStatus {
	return {
		album_id: 'album-1',
		candidates: [],
		disputed_tracks: [],
		edition_kind: 'release',
		files_by_itself: true,
		identifying: false,
		identity_revision: 1,
		keeps_own_tags: false,
		named_release_group_mbid: null,
		placing: null,
		reason: { code: 'SUPPORTED', message: 'Fits.', action: '' },
		release_group_mbid: 'group-1',
		release_mbid: 'rel-current',
		state: 'chosen',
		undo_available: false,
		writing: false,
		...overrides
	} as EditionStatus;
}

describe('editionSheetHelpers', () => {
	describe('formatCandidatePenalties', () => {
		it('maps known penalties, caps at 3, and formats unknown or blank names', () => {
			expect(formatCandidatePenalties(undefined)).toEqual([]);
			expect(formatCandidatePenalties([])).toEqual([]);
			expect(
				formatCandidatePenalties([
					{ name: 'track_length', share: 0.4 },
					{ name: 'custom_tag_mismatch', share: 0.3 },
					{ name: '   ', share: 0.2 },
					{ name: 'country', share: 0.1 }
				])
			).toEqual(['Track lengths differ', 'Custom tag mismatch', 'Minor difference']);
		});
	});

	describe('candidateMatchPercent', () => {
		it('converts distance to clamped integer percent', () => {
			expect(candidateMatchPercent(0)).toBe(100);
			expect(candidateMatchPercent(0.126)).toBe(87);
			expect(candidateMatchPercent(1)).toBe(0);
			expect(candidateMatchPercent(-0.2)).toBe(100);
			expect(candidateMatchPercent(1.5)).toBe(0);
		});
	});

	describe('copyEditionFallback', () => {
		it('formats date, country, formats and disambiguation from the edition map', () => {
			const map = new Map<string, AlbumEditionItem>([
				[
					'rel-1',
					edition('rel-1', {
						date: '2004-03-23',
						country: 'XW',
						media_formats: ['CD', 'CD'],
						disambiguation: '  Expanded Edition '
					})
				],
				['rel-empty', edition('rel-empty', { date: null, country: null, media_formats: [] })]
			]);
			expect(copyEditionFallback(map, null)).toBeNull();
			expect(copyEditionFallback(map, 'missing')).toBeNull();
			expect(copyEditionFallback(map, 'rel-empty')).toBeNull();
			expect(copyEditionFallback(map, 'rel-1')).toBe('2004 · Worldwide · 2×CD · Expanded Edition');
		});
	});

	describe('buildRequestGroups', () => {
		it('preserves server order when unpinned and floats pinned release to top', () => {
			const items = [
				edition('rel-a', { disambiguation: 'Standard' }),
				edition('rel-b', { disambiguation: 'Deluxe' })
			];
			const pickBase: EditionRequestPick = {
				release: 'rel-b',
				picked: false,
				requested: false,
				locked: false,
				albumTitle: 'Rumours',
				pick: async () => {}
			};

			const unpinned = buildRequestGroups(items, pickBase);
			expect(unpinned).toHaveLength(1);
			expect(unpinned[0].rows.map((row) => [row.release, row.current])).toEqual([
				['rel-a', false],
				['rel-b', false]
			]);

			const pinned = buildRequestGroups(items, { ...pickBase, picked: true });
			expect(pinned[0].rows.map((row) => [row.release, row.current])).toEqual([
				['rel-b', true],
				['rel-a', false]
			]);
		});
	});

	describe('buildLibraryGroups', () => {
		it('renders custom edition row when edition_kind is custom', () => {
			const groups = buildLibraryGroups({
				status: baseStatus({ edition_kind: 'custom', release_mbid: null }),
				copyTitle: 'Rumours',
				currentRelease: null,
				currentPlan: null,
				fileCount: 9,
				editions: [],
				namedEditions: [],
				pastedEditions: [],
				editionByRelease: new Map(),
				candidateByRelease: new Map(),
				fits: {},
				searchItems: []
			});
			expect(groups[0].rows).toEqual([
				{
					key: 'custom',
					release: null,
					name: 'Your own track list',
					facts: 'Kept as your files are · 9 tracks',
					fit: null,
					current: true,
					bestGuess: false
				}
			]);
		});

		it('deduplicates across sections, sorts editions newest-first, and uses fallback candidate facts', () => {
			const currentEd = edition('rel-cur', { date: '2001-01-01', disambiguation: 'Original' });
			const pastedNew = edition('rel-p2', { date: '2022-01-01', disambiguation: 'Pasted New' });
			const pastedOld = edition('rel-p1', { date: '1999-01-01', disambiguation: 'Pasted Old' });
			const otherEd = edition('rel-other', { date: '2015-01-01', disambiguation: 'Other' });
			const allEditions = [currentEd, pastedOld, pastedNew, otherEd];
			const editionByRelease = new Map(allEditions.map((item) => [item.release_mbid, item]));

			const candidateFallback = {
				release_mbid: 'rel-cand',
				album_title: 'Fallback Album',
				album_artist_name: 'Fleetwood Mac',
				disambiguation: null,
				release_date: null,
				country: null,
				media_formats: [],
				total_tracks: 0,
				matched_files: 8,
				distance: 0.15,
				penalties: [{ name: 'year', share: 0.15 }]
			} as unknown as EditionStatus['candidates'][number];

			const currentPlan = {
				release_mbid: 'rel-cur',
				edition: { track_count: 10, title: 'Rumours', formats: ['CD'] }
			} as unknown as EditionPlan;

			const searchItems: SearchItem[] = [
				{
					release_mbid: 'rel-other',
					title: 'Duplicate',
					artist_name: 'Fleetwood Mac'
				} as SearchItem,
				{
					release_mbid: 'rel-search',
					title: 'Rumours',
					disambiguation: 'Japan SHM-CD',
					artist_name: 'Fleetwood Mac',
					date: '2013-02-01',
					country: 'JP',
					media_formats: ['CD'],
					track_count: 12
				} as SearchItem
			];

			const groups = buildLibraryGroups({
				status: baseStatus({
					state: 'unconfirmed',
					release_mbid: 'rel-cur',
					candidates: [{ ...candidateFallback, release_mbid: 'rel-cur' }, candidateFallback]
				}),
				copyTitle: 'Rumours',
				currentRelease: 'rel-cur',
				currentPlan,
				fileCount: 10,
				editions: [currentEd, otherEd],
				namedEditions: [otherEd],
				pastedEditions: [pastedOld, pastedNew],
				editionByRelease,
				candidateByRelease: new Map([
					['rel-cur', { ...candidateFallback, release_mbid: 'rel-cur' }],
					['rel-cand', candidateFallback]
				]),
				fits: { 'rel-cur': 'Fits all 10 of your files' },
				searchItems
			});

			const byId = new Map(groups.map((group) => [group.id, group.rows]));
			expect(byId.get('current')?.[0]).toMatchObject({
				release: 'rel-cur',
				facts: '2001 · US · CD · 10 tracks',
				bestGuess: true,
				matchPercent: 85,
				penalties: ['Release year differs']
			});
			expect(byId.get('pasted')?.map((row) => row.release)).toEqual(['rel-p2', 'rel-p1']);
			expect(byId.get('closest')?.[0]).toMatchObject({
				release: 'rel-cand',
				name: 'Fallback Album',
				facts: 'Fleetwood Mac',
				fit: 'Fits 8 of your 10 files'
			});
			expect(byId.get('named')).toEqual([expect.objectContaining({ release: 'rel-other' })]);
			expect(byId.get('other')).toEqual([]);
			expect(byId.get('search')?.map((row) => [row.key, row.name])).toEqual([
				['search-rel-search', 'Rumours (Japan SHM-CD)']
			]);
		});
	});

	describe('filterEditionGroups', () => {
		it('filters by name/facts case-insensitively and flags hiddenByFilter', () => {
			const groups = buildRequestGroups(
				[
					edition('rel-1', { disambiguation: 'Deluxe Vinyl', country: 'UK' }),
					edition('rel-2', { disambiguation: 'Standard CD', country: 'US' })
				],
				{
					release: null,
					picked: false,
					requested: false,
					locked: false,
					albumTitle: 'Rumours',
					pick: async () => {}
				}
			);

			const unfiltered = filterEditionGroups(groups, '  ', 'rel-2');
			expect(unfiltered.allRows).toHaveLength(2);
			expect(unfiltered.visibleGroups[0].rows).toHaveLength(2);
			expect(unfiltered.hiddenByFilter).toBe(false);

			const filtered = filterEditionGroups(groups, 'vinyl', 'rel-2');
			expect(filtered.visibleGroups[0].rows.map((row) => row.release)).toEqual(['rel-1']);
			expect(filtered.hiddenByFilter).toBe(true);

			const filteredVisible = filterEditionGroups(groups, 'uk', 'rel-1');
			expect(filteredVisible.hiddenByFilter).toBe(false);
		});
	});
});
