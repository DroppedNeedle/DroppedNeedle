import type { AlbumView } from '$lib/features/library/queries/types';
import { getLibraryAlbumDetailQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
import { getReleaseEditionSearchQuery } from '$lib/features/library/queries/LibraryEditionQueries.svelte';
import {
	getAlbumEditionStatusQuery,
	getAlbumEditionsQuery,
	getEditionPlanQuery
} from '$lib/features/library/queries/EditionQueries.svelte';
import { getAlbumRemovalsQuery } from '$lib/features/library-management/queries/RemovalQueries.svelte';
import { editionName, formatCopyLabel } from './editionCopy';
import {
	buildLibraryGroups,
	copyEditionFallback,
	filterEditionGroups,
	indexCandidatesByRelease,
	indexEditionsByRelease
} from './editionSheetHelpers';

interface EditionCopyQueriesDeps {
	userId: () => string | undefined;
	open: () => boolean;
	copies: () => AlbumView[];
	groupMbid: () => string;
	copyId: () => string;
	selected: () => string | null;
	canEdit: () => boolean;
	searchArgs: () => { title: string; artist: string } | null;
	pastedGroup: () => string | null;
	filter: () => string;
	fits: () => Readonly<Record<string, string>>;
	view: () => 'compare' | 'next' | 'handedBack';
}

/**
 * Copy-mode queries and derived edition state.
 * Must be called synchronously at top level of component `<script>`.
 */
export function createEditionCopyQueries(deps: EditionCopyQueriesDeps) {
	const copy = $derived(
		deps.copies().find((item) => item.id === deps.copyId()) ?? deps.copies()[0]
	);
	const statusQuery = getAlbumEditionStatusQuery(deps.userId, deps.copyId, deps.open);
	const status = $derived(statusQuery.data?.album_id === deps.copyId() ? statusQuery.data : null);
	const albumQuery = getLibraryAlbumDetailQuery(() => (deps.open() ? deps.copyId() : ''));
	const hold = $derived(albumQuery.data?.management_hold ?? null);
	const group = $derived(status?.release_group_mbid ?? deps.groupMbid());
	const currentRelease = $derived(
		status?.edition_kind === 'release' ? (status.release_mbid ?? null) : null
	);
	const currentPlanQuery = getEditionPlanQuery(
		deps.userId,
		deps.copyId,
		() => null,
		() => deps.open() && Boolean(currentRelease)
	);
	const currentPlan = $derived(
		currentPlanQuery.data?.release_mbid === currentRelease ? (currentPlanQuery.data ?? null) : null
	);
	const selectedIsCurrent = $derived(
		Boolean(deps.selected()) && deps.selected() === currentRelease
	);
	const selectedPlanQuery = getEditionPlanQuery(
		deps.userId,
		deps.copyId,
		() => (selectedIsCurrent ? null : deps.selected()),
		() => deps.open() && Boolean(deps.selected())
	);
	const selectedPlan = $derived(
		selectedPlanQuery.data?.release_mbid === deps.selected() ? selectedPlanQuery.data : undefined
	);
	const editionsQuery = getAlbumEditionsQuery(
		deps.userId,
		() => group,
		() => deps.open() && Boolean(group)
	);
	// The album the files' tags name, when the guess fits another: its
	// editions are listed too.
	const namedGroup = $derived(
		status?.named_release_group_mbid && status.named_release_group_mbid !== group
			? status.named_release_group_mbid
			: null
	);
	const namedEditionsQuery = getAlbumEditionsQuery(
		deps.userId,
		() => namedGroup ?? '',
		() => deps.open() && Boolean(namedGroup)
	);
	const pastedEditionsQuery = getAlbumEditionsQuery(
		deps.userId,
		() => deps.pastedGroup() ?? '',
		() =>
			deps.open() &&
			Boolean(deps.pastedGroup()) &&
			deps.pastedGroup() !== group &&
			deps.pastedGroup() !== namedGroup
	);
	const searchQuery = getReleaseEditionSearchQuery(
		deps.userId,
		deps.copyId,
		() => deps.searchArgs()?.title ?? '',
		() => deps.searchArgs()?.artist ?? '',
		() => deps.open() && deps.canEdit() && Boolean(deps.searchArgs())
	);
	// The newest removal of extras from this copy that can be put back.
	const removalsQuery = getAlbumRemovalsQuery(() =>
		deps.open() && deps.canEdit() ? deps.copyId() : ''
	);
	const lastRemoval = $derived(
		(removalsQuery.data ?? []).find((removal) => removal.kind === 'extras' && !removal.held) ?? null
	);

	const candidateByRelease = $derived(indexCandidatesByRelease(status?.candidates));
	const selectedCandidate = $derived(
		deps.selected() ? (candidateByRelease.get(deps.selected()!) ?? null) : null
	);

	const fileCount = $derived(currentPlan?.files.length ?? copy?.track_count ?? 0);
	const editions = $derived(editionsQuery.data?.items ?? []);
	const namedEditions = $derived(namedGroup ? (namedEditionsQuery.data?.items ?? []) : []);
	const pastedEditions = $derived(
		deps.pastedGroup() ? (pastedEditionsQuery.data?.items ?? []) : []
	);
	const editionByRelease = $derived(
		indexEditionsByRelease(editions, namedEditions, pastedEditions)
	);

	const groups = $derived(
		buildLibraryGroups({
			status,
			copyTitle: copy?.title,
			currentRelease,
			currentPlan,
			fileCount,
			editions,
			namedEditions,
			pastedEditions,
			editionByRelease,
			candidateByRelease,
			fits: deps.fits(),
			searchItems: searchQuery.data?.items ?? []
		})
	);
	const filtered = $derived(filterEditionGroups(groups, deps.filter(), deps.selected()));

	const reasonShown = $derived(
		status && (status.state === 'unmatched' || status.state === 'unconfirmed')
			? status.reason.message
			: null
	);
	const disputed = $derived(status && status.state === 'unconfirmed' ? status.disputed_tracks : []);
	const steppedBack = $derived(Boolean(hold && hold.kind !== 'your_choice'));
	const keepsOwnTags = $derived(status?.reason.code === 'FOLDER_KEEPS_TAGS');
	const letChooseLabel = $derived(
		!status || keepsOwnTags
			? null
			: status.state === 'chosen'
				? 'Let DroppedNeedle choose'
				: status.state === 'unidentified' || status.state === 'unmatched'
					? 'Let DroppedNeedle look again'
					: null
	);
	const primaryKind = $derived(
		!deps.canEdit() || !deps.selected() || deps.view() !== 'compare'
			? null
			: selectedIsCurrent
				? status?.state === 'unconfirmed'
					? 'keep'
					: null
				: 'use'
	);
	// "None of these is right": the selected release's album to keep the
	// files under, as its plan names it.
	const customAlbum = $derived.by(() => {
		const selected = deps.selected();
		if (!selected) return null;
		const plan = selectedIsCurrent ? currentPlan : selectedPlan;
		return plan?.release_mbid === selected ? plan.title : null;
	});
	const copyOptions = $derived(
		deps.copies().map((item) => ({
			value: item.id,
			label: formatCopyLabel(item, copyEditionFallback(editionByRelease, item.release_mbid))
		}))
	);
	const pickedName = $derived(currentPlan ? editionName(currentPlan.edition) : null);

	return {
		statusQuery,
		albumQuery,
		selectedPlanQuery,
		editionsQuery,
		namedEditionsQuery,
		pastedEditionsQuery,
		searchQuery,
		get copy() {
			return copy;
		},
		get status() {
			return status;
		},
		get hold() {
			return hold;
		},
		get group() {
			return group;
		},
		get currentRelease() {
			return currentRelease;
		},
		get currentPlan() {
			return currentPlan;
		},
		get selectedIsCurrent() {
			return selectedIsCurrent;
		},
		get selectedPlan() {
			return selectedPlan;
		},
		get selectedCandidate() {
			return selectedCandidate;
		},
		get lastRemoval() {
			return lastRemoval;
		},
		get filtered() {
			return filtered;
		},
		get reasonShown() {
			return reasonShown;
		},
		get disputed() {
			return disputed;
		},
		get steppedBack() {
			return steppedBack;
		},
		get letChooseLabel() {
			return letChooseLabel;
		},
		get primaryKind() {
			return primaryKind;
		},
		get customAlbum() {
			return customAlbum;
		},
		get copyOptions() {
			return copyOptions;
		},
		get pickedName() {
			return pickedName;
		}
	};
}
