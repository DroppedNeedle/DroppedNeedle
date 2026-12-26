<!--
	The one place to see and change a library album's edition: the editions
	on the left, the selected one compared with the files on the right, and
	after a choice what happens next. It closes only when the person closes
	it. On a phone the list and the detail are two steps of one sheet.
	With `request`, for an album the library does not hold, it picks the
	edition a request gets: the same list, and the selected edition's tracks.
	Opened from another page (Check albums, a held download), its closing
	button says where it goes back to.
-->
<script lang="ts">
	import { onDestroy, tick, untrack } from 'svelte';
	import { ChevronLeft, ExternalLink } from 'lucide-svelte';
	import { coverPath } from '$lib/api/covers';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import { outsideLink } from '$lib/ui/outsideLink';
	import { count, formatDuration } from '$lib/utils/formatting';
	import Modal from '$lib/ui/Modal.svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
	import type { AlbumView } from '$lib/features/library/queries/types';
	import { FOR_EVERYONE } from '$lib/features/library/state/place';
	import { isOthersHaveIt } from '$lib/api/errors';
	import { createSetAlbumGroupingLockMutation } from '$lib/features/library/queries/LibraryCatalogMutations.svelte';
	import { getLibraryAlbumDetailQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
	import { getReleaseEditionSearchQuery } from '$lib/features/library/queries/LibraryEditionQueries.svelte';
	import {
		createAcquireEditionMutation,
		createChooseAlbumEditionMutation,
		createConfirmAlbumEditionMutation,
		getAlbumEditionStatusQuery,
		getAlbumEditionsQuery,
		getEditionPlanQuery,
		getEditionTracksQuery,
		createHandBackAlbumEditionMutation,
		createLeaveAlbumUnmanagedMutation,
		createMatchEditionFileMutation,
		createRemoveEditionExtrasMutation,
		createSealCustomEditionMutation,
		createUndoAlbumEditionMutation,
		createUnmatchEditionFileMutation,
		type EditionChoice
	} from '$lib/features/library/queries/EditionQueries.svelte';
	import {
		getAlbumRemovalsQuery,
		createPutBackRemovalMutation
	} from '$lib/features/library-management/queries/RemovalQueries.svelte';
	import EditionList, { type EditionGroup, type EditionRow } from './EditionList.svelte';
	import EditionListSkeleton from './EditionListSkeleton.svelte';
	import EditionDetail from './EditionDetail.svelte';
	import EditionDetailSkeleton from './EditionDetailSkeleton.svelte';
	import EditionNextSteps from './EditionNextSteps.svelte';
	import EditionFind from './EditionFind.svelte';
	import EditionNoneRight from './EditionNoneRight.svelte';
	import type { TracksOutcome } from './EditionTracks.svelte';
	import { editionSheet, type EditionRequestPick } from './editionSheetState.svelte';
	import {
		LEFT_UNMANAGED_NOTE,
		SHEET_DESCRIPTION,
		USED_ANYWAY,
		USE_ANYWAY,
		USE_ANYWAY_NOTE,
		editionExtraDetails,
		editionFactsLine,
		editionName,
		failureSentence,
		fitLine,
		fitsNoFile,
		formatCopyLabel,
		planFit,
		trulyMissing,
		type EditionFactsLike
	} from './editionCopy';

	const integrations = useIntegrationStatus();

	interface Props {
		open: boolean;
		/** The album's library copies; the first is the one the page shows. */
		copies: AlbumView[];
		/** The release group the page shows, empty on a local album's page. */
		groupMbid: string;
		/** `movedTo` is the release group a choice moved the album to, if it did. */
		onclose?: (movedTo: string | null) => void;
		/** Pick the edition to request instead, for an album with no copies. */
		request?: EditionRequestPick;
		/** Names the closing button when the sheet was opened from another page. */
		backLabel?: string | null;
		/** A person settled the edition: confirmed it or chose one. */
		onsettled?: () => void;
		/** Fired when an immediate join retires the open copy into a surviving copy. */
		oncopychange?: (survivorAlbumId: string) => void;
		/** Opens the manual Merge dialog for admins from a blocked-join callout. */
		onmerge?: () => void;
		/** Opens the single-album Organize modal for admins from Next steps on a manual folder. */
		onorganizefiles?: (albumId: string) => void;
		/** Optional escape hatch for preview/review flows: keep the files' own tags and just file them. */
		onUseLocalTags?: () => Promise<void> | void;
	}

	let {
		open = $bindable(false),
		copies,
		groupMbid,
		onclose,
		request,
		backLabel = null,
		onsettled,
		oncopychange,
		onmerge,
		onorganizefiles,
		onUseLocalTags
	}: Props = $props();

	const userId = () => authStore.user?.id;
	const canEdit = $derived(authStore.isTrusted);
	const isAdmin = $derived(authStore.isAdmin);

	let copyId = $state('');
	let selected = $state<string | null>(null);
	let initialisedFor = $state('');
	let step = $state<'list' | 'detail'>('list');
	let view = $state<'compare' | 'next' | 'handedBack'>('compare');
	let chosen = $state<{
		name: string;
		release: string;
		choice: EditionChoice;
		gaps: { missing: number; versions: number };
	} | null>(null);
	let movedTo = $state<string | null>(null);
	let filter = $state('');
	let findTitle = $state('');
	let findArtist = $state('');
	let searchArgs = $state<{ title: string; artist: string } | null>(null);
	// A release group link pasted into "Not listed?": its editions are listed.
	let pastedGroup = $state<string | null>(null);
	let actionError = $state<string | null>(null);
	let noneRight = $state<{ done: string | null; error: string | null }>({
		done: null,
		error: null
	});
	let fits = $state<Record<string, string>>({});
	let tracks = $state<TracksOutcome | null>(null);
	// "Make your copy this edition", for an edition that is not the current one.
	// Without a download source the download is held until one is saved.
	let getMissing = $state(true);
	let replaceVersions = $state(true);
	// "Any acquisition source is set up": slskd, Usenet or a plugin.
	const sourceReady = $derived(integrations.current.download_client);

	let wasOpen = false;
	$effect(() => {
		const isOpen = open;
		editionSheet.open = isOpen;
		if (isOpen && !wasOpen) untrack(reset);
		wasOpen = isOpen;
	});
	onDestroy(() => {
		if (open) editionSheet.open = false;
	});

	function reset(): void {
		copyId = copies[0]?.id ?? '';
		initialisedFor = '';
		selected = null;
		step = 'list';
		view = 'compare';
		chosen = null;
		movedTo = null;
		filter = '';
		findTitle = '';
		findArtist = '';
		searchArgs = null;
		pastedGroup = null;
		actionError = null;
		noneRight = { done: null, error: null };
		tracks = null;
		if (request) {
			selected = request.picked || request.requested ? request.release : null;
		}
	}

	const copy = $derived(copies.find((item) => item.id === copyId) ?? copies[0]);
	const statusQuery = getAlbumEditionStatusQuery(
		userId,
		() => copyId,
		() => open
	);
	const status = $derived(statusQuery.data?.album_id === copyId ? statusQuery.data : null);
	const albumQuery = getLibraryAlbumDetailQuery(() => (open ? copyId : ''));
	const hold = $derived(albumQuery.data?.management_hold ?? null);
	const group = $derived(status?.release_group_mbid ?? groupMbid);
	const currentRelease = $derived(
		status?.edition_kind === 'release' ? (status.release_mbid ?? null) : null
	);
	const currentPlanQuery = getEditionPlanQuery(
		userId,
		() => copyId,
		() => null,
		() => open && Boolean(currentRelease)
	);
	const currentPlan = $derived(
		currentPlanQuery.data?.release_mbid === currentRelease ? (currentPlanQuery.data ?? null) : null
	);
	const selectedIsCurrent = $derived(Boolean(selected) && selected === currentRelease);
	const selectedPlanQuery = getEditionPlanQuery(
		userId,
		() => copyId,
		() => (selectedIsCurrent ? null : selected),
		() => open && Boolean(selected)
	);
	const selectedPlan = $derived(
		selectedPlanQuery.data?.release_mbid === selected ? selectedPlanQuery.data : undefined
	);
	const editionsQuery = getAlbumEditionsQuery(
		userId,
		() => group,
		() => open && Boolean(group)
	);
	// The album the files' tags name, when the guess fits another: its
	// editions are listed too.
	const namedGroup = $derived(
		status?.named_release_group_mbid && status.named_release_group_mbid !== group
			? status.named_release_group_mbid
			: null
	);
	const namedEditionsQuery = getAlbumEditionsQuery(
		userId,
		() => namedGroup ?? '',
		() => open && Boolean(namedGroup)
	);
	const pastedEditionsQuery = getAlbumEditionsQuery(
		userId,
		() => pastedGroup ?? '',
		() => open && Boolean(pastedGroup) && pastedGroup !== group && pastedGroup !== namedGroup
	);
	const searchQuery = getReleaseEditionSearchQuery(
		userId,
		() => copyId,
		() => searchArgs?.title ?? '',
		() => searchArgs?.artist ?? '',
		() => open && canEdit && Boolean(searchArgs)
	);

	const choose = createChooseAlbumEditionMutation();
	const confirm = createConfirmAlbumEditionMutation();
	const handBack = createHandBackAlbumEditionMutation();
	const undo = createUndoAlbumEditionMutation();
	const removeExtras = createRemoveEditionExtrasMutation();
	const putBackFiles = createPutBackRemovalMutation();
	// The newest removal of extras from this copy that can be put back.
	const removalsQuery = getAlbumRemovalsQuery(() => (open && canEdit ? copyId : ''));
	const lastRemoval = $derived(
		(removalsQuery.data ?? []).find((removal) => removal.kind === 'extras' && !removal.held) ?? null
	);
	const acquire = createAcquireEditionMutation();
	const sealCustom = createSealCustomEditionMutation();
	const leaveUnmanaged = createLeaveAlbumUnmanagedMutation();
	const matchFile = createMatchEditionFileMutation();
	const unmatchFile = createUnmatchEditionFileMutation();
	const setGroupingLock = createSetAlbumGroupingLockMutation();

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

	function formatCandidatePenalties(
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

	function candidateMatchPercent(distance: number): number {
		return Math.max(0, Math.min(100, Math.round((1 - distance) * 100)));
	}

	const candidateByRelease = $derived(
		new Map(
			(status?.candidates ?? [])
				.filter((candidate): candidate is typeof candidate & { release_mbid: string } =>
					Boolean(candidate.release_mbid)
				)
				.map((candidate) => [candidate.release_mbid, candidate])
		)
	);

	const selectedCandidate = $derived(selected ? (candidateByRelease.get(selected) ?? null) : null);

	async function toggleGroupingLock(locked: boolean): Promise<void> {
		const album = albumQuery.data;
		if (!album) return;
		actionError = null;
		try {
			await setGroupingLock.mutateAsync({
				albumId: album.id,
				locked,
				expectedAlbumRevision: album.row_revision
			});
			await albumQuery.refetch();
			toastStore.show({
				message: locked
					? 'Track grouping locked. Rescans will keep these tracks together.'
					: 'Track grouping unlocked.',
				type: 'success'
			});
		} catch (error) {
			actionError = failureSentence(error, "Couldn't update track grouping lock.");
			toastStore.show({ message: actionError, type: 'error' });
			void albumQuery.refetch();
		}
	}

	async function handleUseLocalTags(): Promise<void> {
		if (!onUseLocalTags) return;
		actionError = null;
		try {
			await onUseLocalTags();
		} catch (error) {
			actionError = failureSentence(error, "Couldn't switch this album to local tags.");
		}
	}

	let skipCopyReset = false;

	// A new copy starts over on its own edition, unless an immediate join
	// switched copyId to the surviving copy while showing Next steps.
	$effect(() => {
		void copyId;
		untrack(() => {
			if (request) return;
			if (skipCopyReset) {
				skipCopyReset = false;
				return;
			}
			selected = null;
			view = 'compare';
			chosen = null;
			actionError = null;
			noneRight = { done: null, error: null };
			tracks = null;
		});
	});

	// Open on the album's own edition, else the closest candidate. The
	// search starts filled in with the album's own title and artist; a
	// local album has no editions to list, so it searches straight away.
	$effect(() => {
		if (!open || !status || initialisedFor === copyId) return;
		initialisedFor = copyId;
		selected =
			currentRelease ??
			status.candidates.find((candidate) => candidate.release_mbid)?.release_mbid ??
			null;
		if (copy) {
			findTitle = copy.title;
			findArtist = copy.artist_name;
			if (!group && canEdit) searchArgs = { title: copy.title, artist: copy.artist_name };
		}
	});

	// Remember each plan's fit, so a row keeps it after the selection moves on.
	$effect(() => {
		for (const plan of [currentPlan, selectedPlan]) {
			const fit = plan ? planFit(plan) : null;
			if (plan && fit && untrack(() => fits[plan.release_mbid]) !== fit) {
				fits[plan.release_mbid] = fit;
			}
		}
	});

	const fileCount = $derived(currentPlan?.files.length ?? copy?.track_count ?? 0);
	const editions = $derived(editionsQuery.data?.items ?? []);
	const namedEditions = $derived(namedGroup ? (namedEditionsQuery.data?.items ?? []) : []);
	const pastedEditions = $derived(pastedGroup ? (pastedEditionsQuery.data?.items ?? []) : []);
	const editionByRelease = $derived(
		new Map(
			[...editions, ...namedEditions, ...pastedEditions].map((item) => [item.release_mbid, item])
		)
	);

	function factsOf(release: string): EditionFactsLike | null {
		const item = editionByRelease.get(release);
		if (!item) return null;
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

	// An album the library does not hold: editions in server preference order,
	// with a pinned edition floated to the top when one is set.
	const requestGroups = $derived.by((): EditionGroup[] => {
		const pick = request;
		if (!pick) return [];
		const rows: EditionRow[] = editions.map((item) => {
			const facts = factsOf(item.release_mbid) ?? {};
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
	});

	// For a pending live request with no pinned release yet, start on the first
	// preference-sorted edition once the list arrives.
	$effect(() => {
		if (open && request?.requested && !selected && editions.length > 0) {
			selected = editions[0].release_mbid;
		}
	});

	const libraryGroups = $derived.by((): EditionGroup[] => {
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
			const listed = factsOf(currentRelease);
			const facts = currentPlan
				? { ...(listed ?? currentPlan.edition), track_count: currentPlan.edition.track_count }
				: (listed ?? { title: copy?.title });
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
		const editionRows = (items: typeof editions): EditionRow[] =>
			[...items]
				.sort((a, b) => (b.date ?? '').localeCompare(a.date ?? ''))
				.filter((item) => !shown.includes(item.release_mbid))
				.map((item) => {
					shown.push(item.release_mbid);
					const facts = factsOf(item.release_mbid) ?? {};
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
			const facts = factsOf(release) ?? {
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
		const found: EditionRow[] = (searchQuery.data?.items ?? [])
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
	});

	const groups = $derived(request ? requestGroups : libraryGroups);
	const allRows = $derived(groups.flatMap((item) => item.rows));
	const needle = $derived(filter.trim().toLowerCase());
	const visibleGroups = $derived(
		needle
			? groups.map((item) => ({
					...item,
					rows: item.rows.filter((row) => `${row.name} ${row.facts}`.toLowerCase().includes(needle))
				}))
			: groups
	);
	const hiddenByFilter = $derived(
		Boolean(needle && selected) &&
			allRows.some((row) => row.release === selected) &&
			!visibleGroups.some((item) => item.rows.some((row) => row.release === selected))
	);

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
		!canEdit || !selected || view !== 'compare'
			? null
			: selectedIsCurrent
				? status?.state === 'unconfirmed'
					? 'keep'
					: null
				: 'use'
	);

	function select(release: string): void {
		selected = release;
		actionError = null;
		getMissing = true;
		replaceVersions = true;
		view = 'compare';
		step = 'detail';
		void focusDetail();
	}

	// On a phone the detail replaces the list, so focus moves to its heading.
	async function focusDetail(): Promise<void> {
		if (!window.matchMedia('(max-width: 767px)').matches) return;
		await tick();
		const heading = document.getElementById('edition-detail-title');
		(heading ?? document.getElementById('edition-selected'))?.focus();
	}

	// "Use anyway": an edition none of the files fit becomes the album's,
	// with no file on it and nothing fetched. The sheet stays on it, where
	// each file is matched to its track by hand.
	async function useAnyway(): Promise<void> {
		const release = selected;
		if (!release) return;
		actionError = null;
		try {
			const choice = await choose.mutateAsync({
				userId: userId(),
				localId: copyId,
				rgMbid: group || undefined,
				releaseMbid: release,
				identityRevision: status?.identity_revision ?? 0,
				useAnyway: true
			});
			if (groupMbid && choice.release_group_mbid !== groupMbid) {
				movedTo = choice.release_group_mbid;
			}
			toastStore.show({ message: USED_ANYWAY, type: 'success' });
		} catch (error) {
			actionError = failureSentence(error, "This edition couldn't be chosen.");
		}
	}

	async function useEdition(): Promise<void> {
		const release = selected;
		if (!release) return;
		actionError = null;
		const plan = selectedPlan;
		const name = plan ? editionName(plan.edition) : 'the edition you chose';
		const gaps = {
			missing: plan ? trulyMissing(plan) : 0,
			versions: plan?.other_version_count ?? 0
		};
		// The download always asks for the missing tracks, so the
		// replacements need it on when there are any.
		const fetchTracks =
			(getMissing && gaps.missing > 0) ||
			(replaceVersions && gaps.versions > 0 && (getMissing || gaps.missing === 0));
		const replace = replaceVersions;
		try {
			const choice = await choose.mutateAsync({
				userId: userId(),
				localId: copyId,
				rgMbid: group || undefined,
				releaseMbid: release,
				identityRevision: status?.identity_revision ?? 0
			});
			const joinedInto = choice.album_id !== copyId ? choice.album_id : null;
			if (joinedInto) {
				skipCopyReset = true;
				initialisedFor = joinedInto;
				copyId = joinedInto;
				oncopychange?.(joinedInto);
			}
			chosen = { name, release, choice, gaps };
			tracks = null;
			if (groupMbid && choice.release_group_mbid !== groupMbid) {
				movedTo = choice.release_group_mbid;
			}
			view = 'next';
			step = 'detail';
			onsettled?.();
		} catch (error) {
			actionError = failureSentence(error, "This edition couldn't be chosen.");
			return;
		}
		if (fetchTracks) void acquireTracks(replace);
	}

	// Who acts, and the edition revision the sheet shows: a change made
	// since is refused rather than overwritten.
	function guarded(): { userId: string | null | undefined; identityRevision: number } {
		return { userId: userId(), identityRevision: status?.identity_revision ?? 0 };
	}

	async function keepEdition(): Promise<void> {
		actionError = null;
		try {
			const confirmed = await confirm.mutateAsync({
				...guarded(),
				localId: copyId,
				rgMbid: group || undefined
			});
			const joined = confirmed.album_id !== copyId;
			if (joined) {
				skipCopyReset = true;
				initialisedFor = confirmed.album_id;
				copyId = confirmed.album_id;
				oncopychange?.(confirmed.album_id);
			}
			toastStore.show({
				message: joined
					? `Confirmed ${copy?.title ?? 'this album'} and joined with your other copy.`
					: `Confirmed ${copy?.title ?? 'this album'}.`,
				type: 'success'
			});
			onsettled?.();
		} catch (error) {
			actionError = failureSentence(error, "This edition couldn't be kept.");
		}
	}

	async function letChoose(): Promise<void> {
		actionError = null;
		try {
			await handBack.mutateAsync({ ...guarded(), localId: copyId, rgMbid: group || undefined });
			view = 'handedBack';
			step = 'detail';
		} catch (error) {
			actionError = failureSentence(error, "DroppedNeedle couldn't look again.");
			step = 'detail';
		}
	}

	async function undoChange(): Promise<void> {
		actionError = null;
		try {
			await undo.mutateAsync({ ...guarded(), localId: copyId, rgMbid: group || undefined });
			chosen = null;
			movedTo = null;
			view = 'compare';
			initialisedFor = '';
			noneRight = { done: null, error: null };
		} catch (error) {
			actionError = failureSentence(error, "The change couldn't be undone.");
			step = 'detail';
		}
	}

	// The extras someone else has too, for an admin to remove for everyone.
	let everyonesExtras = $state<string[]>([]);
	let confirmEveryone = $state(false);

	async function moveExtras(trackIds: string[], forEveryone = false): Promise<void> {
		actionError = null;
		try {
			await removeExtras.mutateAsync({
				localId: copyId,
				trackIds,
				identityRevision: selectedPlan?.identity_revision ?? 0,
				forEveryone
			});
		} catch (error) {
			if (isOthersHaveIt(error) && authStore.isAdmin) {
				everyonesExtras = trackIds;
				confirmEveryone = true;
				return;
			}
			actionError = failureSentence(error, "The files couldn't be moved.");
		}
	}

	// A file matched to an edition track by hand, and its undo. A refusal
	// rejects, so the compare table shows it on the file's row.
	async function matchTrack(
		trackId: string,
		releaseTrackMbid: string,
		identityRevision: number
	): Promise<number> {
		const answer = await matchFile.mutateAsync({
			localId: copyId,
			trackId,
			releaseTrackMbid,
			identityRevision
		});
		return answer.identity_revision;
	}

	async function unmatchTrack(trackId: string): Promise<void> {
		await unmatchFile.mutateAsync({
			localId: copyId,
			trackId,
			identityRevision: selectedPlan?.identity_revision ?? 0
		});
	}

	async function putBack(): Promise<void> {
		if (!lastRemoval) return;
		actionError = null;
		try {
			const answer = await putBackFiles.mutateAsync({
				albumId: copyId,
				removalId: lastRemoval.id,
				releaseGroupMbid: group || null
			});
			if (answer.missing.length > 0) {
				actionError = `Not in the recycle bin as it was, so not put back: ${answer.missing.join(', ')}`;
			}
		} catch (error) {
			actionError = failureSentence(error, "The files couldn't be put back.");
		}
	}

	// One download for the album's missing tracks (and, with
	// `replaceVersions`, this edition's version of the tracks the files
	// hold in another one), checked against its edition. A refusal leaves
	// the choice as it is.
	async function acquireTracks(replace: boolean): Promise<void> {
		const albumGroup = tracksGroup;
		if (!albumGroup) return;
		tracks = { pending: true, message: null, error: null, replaceVersions: replace };
		try {
			const answer = await acquire.mutateAsync({
				mbid: albumGroup,
				copyId,
				replaceVersions: replace
			});
			tracks = { pending: false, message: answer.message, error: null, replaceVersions: replace };
		} catch (error) {
			tracks = {
				pending: false,
				message: null,
				error: failureSentence(error, "The missing tracks couldn't be requested."),
				replaceVersions: replace
			};
		}
	}

	// "None of these is right": the selected release's album to keep the
	// files under, as its plan names it.
	const customAlbum = $derived.by(() => {
		if (!selected) return null;
		const plan = selectedIsCurrent ? currentPlan : selectedPlan;
		return plan?.release_mbid === selected ? plan.title : null;
	});

	async function keepOwnTrackList(): Promise<void> {
		const release = selected;
		if (!release || !status) return;
		noneRight = { done: null, error: null };
		try {
			await sealCustom.mutateAsync({
				userId: userId(),
				localId: copyId,
				rgMbid: group || undefined,
				releaseMbid: release,
				identityRevision: status.identity_revision
			});
			noneRight = { done: 'Your own track list is the edition now.', error: null };
		} catch (error) {
			noneRight = {
				done: null,
				error: failureSentence(error, "Your track list couldn't be kept.")
			};
		}
	}

	async function leaveAlone(): Promise<void> {
		if (!status) return;
		noneRight = { done: null, error: null };
		try {
			await leaveUnmanaged.mutateAsync({
				userId: userId(),
				localId: copyId,
				rgMbid: group || undefined,
				identityRevision: status.identity_revision
			});
			noneRight = { done: 'This album is left unmanaged now.', error: null };
		} catch (error) {
			noneRight = {
				done: null,
				error: failureSentence(error, "The album couldn't be left unmanaged.")
			};
		}
	}

	function finish(): void {
		open = false;
		onclose?.(movedTo);
	}

	function copyEditionFallback(releaseMbid: string | null | undefined): string | null {
		if (!releaseMbid) return null;
		const facts = factsOf(releaseMbid);
		if (!facts) return null;
		const summary = editionFactsLine({
			date: facts.date,
			country: facts.country,
			formats: facts.formats
		});
		return [summary, facts.disambiguation?.trim()].filter(Boolean).join(' · ') || null;
	}

	const copyOptions = $derived(
		copies.map((item) => ({
			value: item.id,
			label: formatCopyLabel(item, copyEditionFallback(item.release_mbid))
		}))
	);
	const tracksGroup = $derived(chosen?.choice.release_group_mbid ?? group);

	const pickTracksQuery = getEditionTracksQuery(
		userId,
		() => group,
		() => (request ? selected : null),
		() => open && Boolean(request)
	);
	const canPick = $derived(
		Boolean(
			request && !request.locked && selected && (selected !== request.release || !request.picked)
		)
	);
	const canUseAnyEdition = $derived(
		Boolean(
			request &&
			!request.locked &&
			!request.requested &&
			(selected === null || (request.picked && selected === request.release && request.clear))
		)
	);
	const showRequestAction = $derived(canPick || canUseAnyEdition);

	function selectAnyEdition(): void {
		selected = null;
		actionError = null;
		view = 'compare';
		step = 'detail';
		void focusDetail();
	}

	function useAnyEdition(): void {
		request?.clear?.();
		finish();
	}

	async function pickEdition(): Promise<void> {
		const release = selected;
		if (!request || !release) return;
		actionError = null;
		try {
			await request.pick(release);
			finish();
		} catch (error) {
			actionError = failureSentence(error, "This edition couldn't be chosen.");
		}
	}
	const pickedName = $derived(currentPlan ? editionName(currentPlan.edition) : null);
</script>

<Modal
	bind:open
	size="sheet"
	title="Edition of {request?.albumTitle ?? copy?.title ?? 'this album'}"
	description={request
		? 'Automatic matching picks the best copy. Pin only for a specific tracklist or remaster.'
		: SHEET_DESCRIPTION}
	onclose={finish}
>
	{#if request}
		{@render requestBody(request)}
	{:else}
		<div class="flex flex-col md:h-full md:min-h-0">
			{#if copies.length > 1 || steppedBack || reasonShown}
				<div class="flex flex-col gap-2 px-4 pt-3 md:px-6">
					{#if copies.length > 1}
						<div class="max-w-2xl">
							<SelectField
								label="Which copy?"
								bind:value={copyId}
								options={copyOptions}
								class="truncate pr-9"
							/>
						</div>
					{/if}
					{#if steppedBack}
						<p class="alert alert-warning py-2 text-sm" role="note">{LEFT_UNMANAGED_NOTE}</p>
					{/if}
					{#if reasonShown}
						<p class="text-sm text-muted">
							{reasonShown}{#if disputed.length}
								Listen to {disputed.join(', ')}.{/if}
						</p>
					{/if}
				</div>
			{/if}

			<div
				class="grid flex-1 md:min-h-0 md:grid-cols-[minmax(0,2fr)_minmax(0,3fr)] md:divide-x md:divide-base-content/10"
			>
				<div
					class="flex-col gap-6 px-4 py-4 md:flex md:overflow-y-auto md:px-6 {step === 'detail'
						? 'hidden'
						: 'flex'}"
					aria-label="Editions"
					role="region"
				>
					<QueryBoundary query={statusQuery} what="the album's edition">
						{#snippet loading()}<EditionListSkeleton />{/snippet}
						<EditionList
							groups={visibleGroups}
							{selected}
							bind:filter
							showFilter={allRows.length > 6}
							onselect={select}
						/>
						{#if editionsQuery.isLoading}
							<EditionListSkeleton />
						{:else if editionsQuery.isError || namedEditionsQuery.isError || pastedEditionsQuery.isError}
							<p class="text-sm text-muted">
								{failureSentence(
									editionsQuery.error ?? namedEditionsQuery.error ?? pastedEditionsQuery.error,
									"The other editions can't be listed right now."
								)}
							</p>
						{/if}
						{#if searchQuery.isError}
							<p class="text-sm text-muted" role="alert">
								{failureSentence(searchQuery.error, "MusicBrainz couldn't be searched.")}
							</p>
						{:else if searchArgs && searchQuery.data && searchQuery.data.items.length === 0}
							<p class="text-sm text-muted">MusicBrainz found no releases for that.</p>
						{/if}
					</QueryBoundary>
					{#if canEdit}
						<EditionFind
							bind:title={findTitle}
							bind:artist={findArtist}
							searching={searchQuery.isFetching}
							onpaste={select}
							onpastegroup={(mbid) => (pastedGroup = mbid)}
							onsearch={() => (searchArgs = { title: findTitle.trim(), artist: findArtist.trim() })}
						/>
					{/if}
					{#if isAdmin && albumQuery.data}
						<div class="rounded-box border border-base-content/10 px-3 py-2.5">
							<ToggleRow
								label="Lock track grouping"
								description="Keep automatic rescans from splitting or regrouping this album."
								bind:checked={
									() => albumQuery.data?.grouping_locked ?? false,
									(next) => void toggleGroupingLock(next)
								}
								disabled={setGroupingLock.isPending}
							/>
						</div>
					{/if}
					{#if isAdmin && status}
						<EditionNoneRight
							album={customAlbum}
							canLeave={hold?.kind !== 'your_choice'}
							done={noneRight.done}
							error={noneRight.error}
							onkeep={keepOwnTrackList}
							onleave={leaveAlone}
						/>
					{/if}
					<div class="flex flex-wrap gap-2 md:hidden">
						{@render footerLinks()}
					</div>
				</div>

				<div
					id="edition-selected"
					class="flex-col gap-4 px-4 py-4 md:flex md:overflow-y-auto md:px-6 {step === 'list'
						? 'hidden'
						: 'flex'}"
					aria-label="Selected edition"
					role="region"
					tabindex="-1"
				>
					<Button
						variant="ghost"
						size="sm"
						icon={ChevronLeft}
						class="-ml-2 self-start md:hidden"
						onclick={() => (step = 'list')}
					>
						All editions
					</Button>
					{#if view === 'next' && chosen}
						<EditionNextSteps
							name={chosen.name}
							{status}
							plan={currentPlan?.release_mbid === chosen.release ? currentPlan : null}
							choice={chosen.choice}
							held={Boolean(hold)}
							error={actionError}
							onundo={undoChange}
							album={{ userId: userId(), localId: copyId, rgMbid: group || undefined }}
							group={tracksGroup}
							gaps={chosen.gaps}
							{sourceReady}
							{tracks}
							onacquire={acquireTracks}
							onmerge={onmerge
								? () => {
										finish();
										onmerge();
									}
								: undefined}
							onorganizefiles={onorganizefiles
								? () => {
										const targetId = copyId;
										open = false;
										onorganizefiles(targetId);
									}
								: undefined}
						/>
					{:else if view === 'handedBack'}
						<div class="flex flex-col items-start gap-3 text-sm" aria-live="polite">
							{#if status?.identifying}
								<p class="flex items-center gap-2">
									<span class="loading loading-spinner loading-xs" aria-hidden="true"></span>
									Looking for the edition that fits your files best...
								</p>
							{:else if pickedName}
								<p>DroppedNeedle picked {pickedName}.</p>
								<AsyncButton variant="ghost" size="sm" onclick={undoChange}>Undo</AsyncButton>
							{:else if status}
								<p>{status.reason.message}</p>
							{/if}
							{#if actionError}<p class="text-error" role="alert">{actionError}</p>{/if}
						</div>
					{:else if selected}
						<EditionDetail
							release={selected}
							query={{
								data: selectedPlan,
								isPending: selectedPlanQuery.isPending,
								isError: selectedPlanQuery.isError,
								error: selectedPlanQuery.error,
								refetch: selectedPlanQuery.refetch
							}}
							isCurrent={selectedIsCurrent}
							{hiddenByFilter}
							albumHasGroup={Boolean(group)}
							{canEdit}
							primary={primaryKind ? primaryAction : undefined}
							{actionError}
							putBackCount={lastRemoval?.files ?? null}
							onremoveextras={(trackIds) => moveExtras(trackIds)}
							onputback={putBack}
							{sourceReady}
							bind:getMissing
							bind:replaceVersions
							group={tracksGroup}
							{tracks}
							onacquire={acquireTracks}
							editionKind={status?.edition_kind ?? null}
							appPicked={status?.state === 'confirmed' || status?.state === 'unconfirmed'}
							trackDiffs={selectedCandidate?.track_diffs ?? []}
							onmatch={matchTrack}
							onunmatch={unmatchTrack}
						/>
					{:else if status}
						<p class="text-sm text-muted">Pick an edition to compare it with your files.</p>
						{#if actionError}<p class="text-sm text-error" role="alert">{actionError}</p>{/if}
					{/if}
					{#if step === 'detail'}
						<div class="flex flex-wrap gap-2 md:hidden">
							{@render footerLinks()}
						</div>
					{/if}
				</div>
			</div>
		</div>
	{/if}

	{#snippet actions()}
		{#if request}
			<div class="flex items-center gap-2">
				<div class="flex min-w-0 flex-1 flex-wrap items-center gap-2 md:hidden">
					{#if step === 'detail' && showRequestAction}
						{@render pickAction()}
					{/if}
				</div>
				<Button size="sm" class="ml-auto" onclick={finish}>Done</Button>
			</div>
		{:else}
			<div class="flex items-center gap-2">
				<div class="hidden flex-1 flex-wrap gap-2 md:flex">
					{@render footerLinks()}
				</div>
				<div class="flex min-w-0 flex-1 flex-wrap items-center gap-2 md:hidden">
					{#if step === 'detail' && primaryKind}
						{@render primaryAction()}
					{/if}
				</div>
				<Button size="sm" onclick={finish}>{backLabel ?? 'Done'}</Button>
			</div>
		{/if}
	{/snippet}
</Modal>

{#snippet requestBody(pick: EditionRequestPick)}
	<div
		class="grid flex-1 md:h-full md:min-h-0 md:grid-cols-[minmax(0,2fr)_minmax(0,3fr)] md:divide-x md:divide-line"
	>
		<div
			class="flex-col gap-4 px-4 py-4 md:flex md:overflow-y-auto md:px-6 {step === 'detail'
				? 'hidden'
				: 'flex'}"
			aria-label="Editions"
			role="region"
		>
			{#if !pick.requested}
				<button
					type="button"
					class="w-full rounded-box text-left transition-colors focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus motion-reduce:transition-none {selected ===
					null
						? 'border-2 border-primary bg-selected p-[11px]'
						: 'border border-line bg-base-200 p-3 hover:border-edge'}"
					aria-pressed={selected === null}
					onclick={selectAnyEdition}
				>
					<span class="flex flex-wrap items-center justify-between gap-2">
						<span class="text-sm font-semibold">Any edition (best match)</span>
						{#if selected === null}
							<StatusChip tone="action" size="xs">Default</StatusChip>
						{/if}
					</span>
					<span class="mt-0.5 block text-xs text-muted">Best official copy of this album</span>
				</button>
			{/if}
			<QueryBoundary query={editionsQuery} what="this album's editions">
				{#snippet loading()}<EditionListSkeleton />{/snippet}
				<EditionList
					groups={visibleGroups}
					{selected}
					bind:filter
					showFilter={allRows.length > 6}
					onselect={select}
					currentLabel={pick.requested ? 'Requested' : 'Pinned'}
				/>
			</QueryBoundary>
		</div>

		<div
			id="edition-selected"
			class="flex-col gap-4 px-4 py-4 md:flex md:overflow-y-auto md:px-6 {step === 'list'
				? 'hidden'
				: 'flex'}"
			aria-label="Selected edition"
			role="region"
			tabindex="-1"
		>
			<Button
				variant="ghost"
				size="sm"
				icon={ChevronLeft}
				class="-ml-2 self-start md:hidden"
				onclick={() => (step = 'list')}
			>
				All editions
			</Button>
			{#if selected === null && !pick.requested}
				<header class="space-y-1">
					<h3 id="edition-detail-title" class="text-lg font-bold" tabindex="-1">
						Any edition (best match)
					</h3>
					<p class="font-mono text-xs text-muted">
						Default<span aria-hidden="true">&nbsp;·&nbsp;</span>All official editions of
						{pick.albumTitle}
					</p>
				</header>
				<p class="text-sm text-muted">
					DroppedNeedle searches across official releases and picks the highest-quality complete
					copy matching your download settings.
				</p>
				{#if showRequestAction}
					<div class="hidden flex-wrap items-center gap-3 md:flex">
						{@render pickAction()}
					</div>
				{/if}
			{:else if selected}
				{@const facts = factsOf(selected)}
				{@const link = outsideLink(`https://musicbrainz.org/release/${selected}`)}
				<header class="flex items-start gap-4">
					<AlbumImage
						customUrl={coverPath('release', selected, 250)}
						alt=""
						size="full"
						className="h-20 w-20 shrink-0 rounded-box"
						retryOnError={false}
					/>
					<div class="min-w-0">
						<h3 id="edition-detail-title" class="text-lg font-bold" tabindex="-1">
							{editionName(facts ?? {})}
						</h3>
						{#if facts}
							<p class="font-mono text-xs text-muted tabular-nums">{editionFactsLine(facts)}</p>
						{/if}
						{#if link}
							<a
								class="link inline-flex items-center gap-1 text-xs text-muted"
								href={link}
								target="_blank"
								rel="noreferrer"
							>
								Open in MusicBrainz <ExternalLink class="h-3 w-3" aria-hidden="true" />
							</a>
						{/if}
					</div>
				</header>
				<QueryBoundary query={pickTracksQuery} what="this edition's tracks">
					{#snippet loading()}<EditionDetailSkeleton />{/snippet}
					{#snippet children(info)}
						{@const discs = new Set(info.tracks.map((track) => track.disc_number)).size}
						<ol class="flex flex-col text-sm" aria-label="Tracks">
							{#each info.tracks as track (`${track.disc_number}-${track.position}`)}
								<li class="flex items-baseline gap-3 border-b border-line py-1.5">
									<span class="w-8 shrink-0 text-right font-mono text-muted tabular-nums">
										{discs > 1 ? `${track.disc_number}-${track.position}` : track.position}
									</span>
									<span class="min-w-0 flex-1 truncate">{track.title}</span>
									<span class="shrink-0 font-mono text-muted tabular-nums">
										{formatDuration(track.length)}
									</span>
								</li>
							{/each}
						</ol>
					{/snippet}
				</QueryBoundary>
				{#if showRequestAction}
					<div class="hidden flex-wrap items-center gap-3 md:flex">
						{@render pickAction()}
					</div>
				{/if}
				{#if actionError}<p class="text-sm text-error" role="alert">{actionError}</p>{/if}
			{/if}
		</div>
	</div>
{/snippet}

<ConfirmDialog
	bind:open={confirmEveryone}
	title="Remove for everyone?"
	message={FOR_EVERYONE}
	confirmLabel="Remove for everyone"
	tone="danger"
	onconfirm={() => moveExtras(everyonesExtras, true)}
/>

{#snippet pickAction()}
	{#if selected === null && request && !request.requested}
		<Button variant="primary" size="sm" onclick={useAnyEdition}>Use any edition</Button>
	{:else if canPick}
		<AsyncButton variant="primary" size="sm" onclick={pickEdition}>
			{request?.requested ? 'Switch to this edition' : 'Pin this edition'}
		</AsyncButton>
	{:else if canUseAnyEdition}
		<Button variant="outline" size="sm" onclick={useAnyEdition}>Use any edition</Button>
	{/if}
{/snippet}

{#snippet primaryAction()}
	{#if primaryKind === 'keep'}
		<AsyncButton variant="primary" size="sm" pending={confirm.isPending} onclick={keepEdition}>
			That's right
		</AsyncButton>
	{:else if primaryKind === 'use'}
		{@const noneFit = selectedPlan ? fitsNoFile(selectedPlan) : false}
		{#if noneFit}
			<AsyncButton variant="outline" size="sm" pending={choose.isPending} onclick={useAnyway}>
				{USE_ANYWAY}
			</AsyncButton>
			<span class="hidden text-sm text-muted md:inline">{USE_ANYWAY_NOTE}</span>
		{:else}
			<AsyncButton
				variant="primary"
				size="sm"
				pending={choose.isPending}
				pendingLabel="Matching your files..."
				disabled={!selectedPlan}
				onclick={useEdition}
			>
				Use this edition
			</AsyncButton>
		{/if}
	{/if}
{/snippet}

{#snippet footerLinks()}
	{#if canEdit && onUseLocalTags && view === 'compare'}
		<AsyncButton variant="ghost" size="sm" onclick={handleUseLocalTags}>
			Keep my tags, just file it
		</AsyncButton>
	{/if}
	{#if canEdit && letChooseLabel && view !== 'handedBack'}
		<AsyncButton variant="ghost" size="sm" pending={handBack.isPending} onclick={letChoose}>
			{letChooseLabel}
		</AsyncButton>
	{/if}
	{#if canEdit && status?.undo_available && view === 'compare'}
		<AsyncButton variant="ghost" size="sm" pending={undo.isPending} onclick={undoChange}>
			Undo last change
		</AsyncButton>
	{/if}
{/snippet}
