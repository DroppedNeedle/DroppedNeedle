import type { components } from '$lib/api/v3/openapi';
import { count } from '$lib/utils/formatting';
import type { EditionGroup, EditionRow } from './EditionList.svelte';
import type { EditionRequestPick } from './editionSheetState.svelte';
import {
	editionExtraDetails,
	editionFactsLine,
	editionName,
	fitLine,
	type EditionFactsLike
} from './editionCopy';

export type AlbumEditionItem = components['schemas']['AlbumEditionItem'];
type EditionStatus = components['schemas']['EditionStatusView'];
type EditionPlan = components['schemas']['EditionPlanView'];
type EditionCandidate = EditionStatus['candidates'][number];
type ReleaseEditionSearchItem =
	components['schemas']['ReleaseEditionSearchResponse']['items'][number];

const PENALTY_LABELS: Record<string, string> = {
	album: 'Album title differs',
	artist: 'Artist name differs',
	tracks: 'Track titles or lengths differ',
	track_title: 'Track titles differ',
	track_length: 'Track lengths differ',
	track_count: 'Track count differs',
	missing_tracks: 'Missing tracks on this edition',
	unmatched_tracks: 'Extra files not on this edition',
	media: 'Media format differs',
	country: 'Country differs',
	year: 'Release year differs',
	label: 'Record label differs',
	catalognum: 'Catalog number differs'
};

export function formatCandidatePenalties(
	penalties: Array<{ name: string; share: number }> | undefined
): string[] {
	if (!penalties?.length) return [];
	return penalties.slice(0, 3).map((penalty) => {
		const mapped = PENALTY_LABELS[penalty.name];
		if (mapped) return mapped;
		const clean = penalty.name.replaceAll('_', ' ').trim();
		return clean ? clean.charAt(0).toUpperCase() + clean.slice(1) : 'Minor difference';
	});
}

export function candidateMatchPercent(distance: number): number {
	return Math.max(0, Math.min(100, Math.round((1 - distance) * 100)));
}

function factsOfItem(item: AlbumEditionItem): EditionFactsLike {
	return {
		title: item.title,
		disambiguation: item.disambiguation,
		date: item.date,
		country: item.country,
		formats: item.media_formats,
		track_count: item.track_count,
		label: item.label,
		catalog_number: item.catalog_number,
		barcode: item.barcode,
		packaging: item.packaging,
		status: item.status
	};
}

export function indexEditionsByRelease(
	...lists: readonly (readonly AlbumEditionItem[])[]
): ReadonlyMap<string, AlbumEditionItem> {
	const map = new Map<string, AlbumEditionItem>();
	for (const list of lists) {
		for (const item of list) map.set(item.release_mbid, item);
	}
	return map;
}

export function indexCandidatesByRelease(
	candidates: readonly EditionCandidate[] | undefined
): ReadonlyMap<string, EditionCandidate> {
	const map = new Map<string, EditionCandidate>();
	for (const candidate of candidates ?? []) {
		if (candidate.release_mbid) map.set(candidate.release_mbid, candidate);
	}
	return map;
}

export function factsOfEdition(
	editionByRelease: ReadonlyMap<string, AlbumEditionItem>,
	release: string
): EditionFactsLike | null {
	const item = editionByRelease.get(release);
	return item ? factsOfItem(item) : null;
}

export function copyEditionFallback(
	editionByRelease: ReadonlyMap<string, AlbumEditionItem>,
	releaseMbid: string | null | undefined
): string | null {
	if (!releaseMbid) return null;
	const facts = factsOfEdition(editionByRelease, releaseMbid);
	if (!facts) return null;
	const summary = editionFactsLine({
		date: facts.date,
		country: facts.country,
		formats: facts.formats
	});
	return [summary, facts.disambiguation?.trim()].filter(Boolean).join(' · ') || null;
}

/**
 * An album the library does not hold: editions in server preference order,
 * with a pinned edition floated to the top when one is set.
 */
export function buildRequestGroups(
	editions: readonly AlbumEditionItem[],
	pick: EditionRequestPick
): EditionGroup[] {
	const rows: EditionRow[] = editions.map((item) => {
		const facts = factsOfItem(item);
		return {
			key: item.release_mbid,
			release: item.release_mbid,
			name: editionName(facts),
			facts: editionFactsLine(facts),
			extraFacts: editionExtraDetails(facts),
			fit: null,
			current: Boolean(pick.picked && item.release_mbid === pick.release),
			bestGuess: false
		};
	});
	if (pick.picked) {
		rows.sort((a, b) => Number(b.current) - Number(a.current));
	}
	return [{ id: 'editions', label: 'Editions of this album', rows }];
}

export interface LibraryGroupsInput {
	status: EditionStatus | null;
	copyTitle?: string | null;
	currentRelease: string | null;
	currentPlan: EditionPlan | null;
	fileCount: number;
	editions: readonly AlbumEditionItem[];
	namedEditions: readonly AlbumEditionItem[];
	pastedEditions: readonly AlbumEditionItem[];
	editionByRelease: ReadonlyMap<string, AlbumEditionItem>;
	candidateByRelease: ReadonlyMap<string, EditionCandidate>;
	fits: Readonly<Record<string, string>>;
	searchItems: readonly ReleaseEditionSearchItem[];
}

export function buildLibraryGroups(input: LibraryGroupsInput): EditionGroup[] {
	const {
		status,
		copyTitle,
		currentRelease,
		currentPlan,
		fileCount,
		editions,
		namedEditions,
		pastedEditions,
		editionByRelease,
		candidateByRelease,
		fits,
		searchItems
	} = input;
	if (!status) return [];

	const current: EditionRow[] = [];
	if (status.edition_kind === 'custom') {
		current.push({
			key: 'custom',
			release: null,
			name: 'Your own track list',
			facts: `Kept as your files are · ${count(fileCount, 'track', 'tracks')}`,
			fit: null,
			current: true,
			bestGuess: false
		});
	} else if (currentRelease) {
		// The plan counts the edition's audio tracks; the edition list
		// counts every track, a video disc's too.
		const listed = factsOfEdition(editionByRelease, currentRelease);
		const facts = currentPlan
			? { ...(listed ?? currentPlan.edition), track_count: currentPlan.edition.track_count }
			: (listed ?? { title: copyTitle });
		const currentCandidate = candidateByRelease.get(currentRelease);
		current.push({
			key: currentRelease,
			release: currentRelease,
			name: editionName(facts),
			facts: editionFactsLine(facts),
			extraFacts: editionExtraDetails(facts),
			fit: fits[currentRelease] ?? null,
			matchPercent: currentCandidate ? candidateMatchPercent(currentCandidate.distance) : null,
			penalties: currentCandidate
				? formatCandidatePenalties(currentCandidate.penalties)
				: undefined,
			current: true,
			bestGuess: status.state === 'unconfirmed'
		});
	}

	const shown: (string | null)[] = current.map((row) => row.release);
	const editionRows = (items: readonly AlbumEditionItem[]): EditionRow[] =>
		[...items]
			.sort((a, b) => (b.date ?? '').localeCompare(a.date ?? ''))
			.filter((item) => !shown.includes(item.release_mbid))
			.map((item) => {
				shown.push(item.release_mbid);
				const facts = factsOfEdition(editionByRelease, item.release_mbid) ?? {};
				return {
					key: item.release_mbid,
					release: item.release_mbid,
					name: editionName(facts),
					facts: editionFactsLine(facts),
					extraFacts: editionExtraDetails(facts),
					fit: fits[item.release_mbid] ?? null,
					current: false,
					bestGuess: false
				};
			});

	const pasted = editionRows(pastedEditions);
	const closest: EditionRow[] = [];
	for (const candidate of status.candidates) {
		const release = candidate.release_mbid;
		if (!release || shown.includes(release)) continue;
		shown.push(release);
		const facts = factsOfEdition(editionByRelease, release) ?? {
			title: candidate.album_title,
			disambiguation: candidate.disambiguation,
			date: candidate.release_date,
			country: candidate.country,
			formats: candidate.media_formats,
			track_count: candidate.total_tracks
		};
		const factsSummary = editionFactsLine(facts);
		closest.push({
			key: release,
			release,
			name: editionName(facts),
			facts: factsSummary || candidate.album_artist_name,
			extraFacts: editionExtraDetails(facts),
			fit: fits[release] ?? fitLine(candidate.matched_files, fileCount),
			matchPercent: candidateMatchPercent(candidate.distance),
			penalties: formatCandidatePenalties(candidate.penalties),
			current: false,
			bestGuess: false
		});
	}
	const named = editionRows(namedEditions);
	const other = editionRows(editions);
	const found: EditionRow[] = searchItems
		.filter((item) => !shown.includes(item.release_mbid))
		.map((item) => {
			const searchFacts: EditionFactsLike = {
				date: item.date,
				country: item.country,
				formats: item.media_formats,
				track_count: item.track_count,
				label: item.label,
				catalog_number: item.catalogue_number,
				barcode: item.barcode,
				status: item.status
			};
			return {
				key: `search-${item.release_mbid}`,
				release: item.release_mbid,
				name: item.disambiguation ? `${item.title} (${item.disambiguation})` : item.title,
				facts: [item.artist_name, editionFactsLine(searchFacts)].filter(Boolean).join(' · '),
				extraFacts: editionExtraDetails(searchFacts),
				fit: fits[item.release_mbid] ?? null,
				current: false,
				bestGuess: false
			};
		});

	return [
		{ id: 'current', label: 'Yours now', rows: current },
		{ id: 'pasted', label: 'Editions of the album you pasted', rows: pasted },
		{ id: 'closest', label: 'Closest to your files', rows: closest },
		{ id: 'named', label: 'Editions of the album your files name', rows: named },
		{ id: 'other', label: 'Other editions of this album', rows: other },
		{ id: 'search', label: 'Search results', rows: found }
	];
}

export function filterEditionGroups(
	groups: readonly EditionGroup[],
	filter: string,
	selected: string | null
): { allRows: EditionRow[]; visibleGroups: EditionGroup[]; hiddenByFilter: boolean } {
	const allRows = groups.flatMap((item) => item.rows);
	const needle = filter.trim().toLowerCase();
	const visibleGroups = needle
		? groups.map((item) => ({
				...item,
				rows: item.rows.filter((row) => `${row.name} ${row.facts}`.toLowerCase().includes(needle))
			}))
		: [...groups];
	const hiddenByFilter =
		Boolean(needle && selected) &&
		allRows.some((row) => row.release === selected) &&
		!visibleGroups.some((item) => item.rows.some((row) => row.release === selected));
	return { allRows, visibleGroups, hiddenByFilter };
}
