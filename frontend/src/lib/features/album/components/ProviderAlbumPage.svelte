<script lang="ts">
	import { createQuery } from '@tanstack/svelte-query';
	import { mayPlay } from '$lib/features/library/state/place';
	import { tick, untrack } from 'svelte';
	import { readonlySet } from '$lib/utils/collections';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { Disc3, GitMerge, Music } from 'lucide-svelte';
	import { createShareLink } from '$lib/features/profile/queries/shares.svelte';
	import ShareLinkModal from '$lib/features/profile/components/ShareLinkModal.svelte';
	import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
	import BackButton from '$lib/ui/BackButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import SectionHead from '$lib/ui/SectionHead.svelte';
	import ServiceErrorState from '$lib/ui/ServiceErrorState.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import AlbumAboutCard from './AlbumAboutCard.svelte';
	import DeleteAlbumModal from '$lib/features/album/components/DeleteAlbumModal.svelte';
	import EmptyCopyNote from './EmptyCopyNote.svelte';
	import ForgetAlbumModal from './ForgetAlbumModal.svelte';
	import RemoveTrackFileDialog from './RemoveTrackFileDialog.svelte';
	import TrackCopiesDialog from './TrackCopiesDialog.svelte';
	import { ApiError } from '$lib/api/errors';
	import { albumGenres } from '../state/albumGenres';
	import { createAlbumPageState } from '../state/albumPageState.svelte';
	import { createTrackPopularity } from '../state/trackPopularity.svelte';
	import TrackPopularityLegend from '$lib/media/TrackPopularityLegend.svelte';
	import AlbumHeader from './AlbumHeader.svelte';
	import AlbumHeroSkeleton from './AlbumHeroSkeleton.svelte';
	import PaperPanel from '$lib/ui/PaperPanel.svelte';
	import LazySection from '$lib/ui/LazySection.svelte';
	import UnmatchedFilesSection from './UnmatchedFilesSection.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { createUserChoice } from '$lib/stores/userChoice.svelte';
	import { getTrackLoudnessQueryOptions } from '$lib/features/player/queries/loudness';
	import { createUndoAutomaticEditionMutation } from '$lib/features/library/queries/EditionQueries.svelte';
	import { buildAlbumTechReceipt } from './albumTechReceipt';
	import AlbumSourceBars from './AlbumSourceBars.svelte';
	import AlbumTrackList from './AlbumTrackList.svelte';
	import { editionNote as noteOver } from './albumEdition';
	import AlbumDiscovery from './AlbumDiscovery.svelte';
	import SimilarAlbumsByEar from './SimilarAlbumsByEar.svelte';
	import WhereToBuy from './WhereToBuy.svelte';
	import AlbumPluginDetails from './AlbumPluginDetails.svelte';
	import { albumCopyHref, albumHref } from '$lib/utils/entityRoutes';
	import { trackCountLabel } from '$lib/utils/trackCount';
	import LibraryFormatBadge from '$lib/features/library/components/LibraryFormatBadge.svelte';
	import {
		albumIntegrityChip,
		drBadgeTone,
		formatDrBadge
	} from '$lib/features/library/components/audioHealthBadges';
	import { buildDrLogText } from '$lib/features/mastering/drLog';
	import { formatCopyLabel } from '$lib/features/library/components/edition/editionCopy';
	import AlbumGenreEditorModal from '$lib/features/library-management/components/AlbumGenreEditorModal.svelte';
	import AlbumGroupingDialog from '$lib/features/library-management/components/AlbumGroupingDialog.svelte';
	import SingleAlbumOrganizeModal from '$lib/features/library-management/components/SingleAlbumOrganizeModal.svelte';
	import ManagementHoldSection from '$lib/features/library-management/components/ManagementHoldSection.svelte';
	import RecycledRemovals from '$lib/features/library-management/components/RecycledRemovals.svelte';
	import AlbumHistory from '$lib/features/library/components/AlbumHistory.svelte';
	import AlbumRetagPairs from '$lib/features/library-management/components/AlbumRetagPairs.svelte';
	import {
		getLibraryAlbumCopiesQuery,
		getLibraryAlbumDetailQuery,
		getLibraryAlbumStatusQuery
	} from '$lib/features/library/queries/LibraryQueries.svelte';
	import SongPlaceActions from '$lib/features/library/components/SongPlaceActions.svelte';
	import LocalAlbumPage from './LocalAlbumPage.svelte';
	import {
		getRatingsQuery,
		ratingOf,
		createSetRatingMutation
	} from '$lib/features/library/queries/ratings.svelte';
	import { createSetFavoriteMutation } from '$lib/features/library/queries/FavoriteMutations.svelte';
	import {
		createMarkLaterMutation,
		createRemoveLaterMutation,
		getLaterAlbumQuery
	} from '$lib/features/discover/queries/later.svelte';
	import type { AlbumBasicInfo } from '../queries/types';

	const integrations = useIntegrationStatus();

	// The outage fallback only needs the local id; the v3 album view the
	// route gate passes satisfies this, as does the v1 detail shape.
	interface Props {
		data: { albumId: string };
		localAlbum?: { id: string };
	}

	let { data, localAlbum }: Props = $props();

	const requestedCopyId = $derived(page.url.searchParams.get('copy')?.trim() || '');
	const targetStatusId = $derived(requestedCopyId || data.albumId);
	const albumState = createAlbumPageState(
		() => data.albumId,
		() => requestedCopyId
	);
	const popularity = createTrackPopularity(
		() =>
			albumState.renderedTrackSections.flatMap((section) =>
				section.items.map(({ track }) => track.recording_id)
			),
		() => albumState.tracksSettled
	);
	// The page is keyed by release group, but the library reads take local
	// album ids: when `?copy=` names one copy, status targets that copy; else
	// the group's status names the default local copy. A status that names no
	// album found no local album.
	const libraryStatusQuery = getLibraryAlbumStatusQuery(() => targetStatusId);
	const localAlbumId = $derived.by(() => {
		const statusAlbumId = libraryStatusQuery.data?.album_id;
		if (requestedCopyId) {
			if (statusAlbumId && statusAlbumId !== data.albumId) return statusAlbumId;
			if (libraryStatusQuery.isSuccess) return '';
			return requestedCopyId;
		}
		if (localAlbum) return localAlbum.id;
		return statusAlbumId && statusAlbumId !== data.albumId ? statusAlbumId : '';
	});
	const localAlbumQuery = getLibraryAlbumDetailQuery(() => localAlbumId);
	const localCopiesQuery = getLibraryAlbumCopiesQuery(() => localAlbumId);
	const fallbackAlbum = $derived(localAlbum ?? localAlbumQuery.data ?? null);
	// Active copy first so EditionPlate, EditionSheet and AlbumDownloadButton
	// always act on the copy being viewed.
	const localCopies = $derived(
		albumState.libraryInLibrary && localAlbumQuery.data
			? [localAlbumQuery.data, ...(localCopiesQuery.data?.items ?? [])].filter(
					(copy) => copy.track_count > 0
				)
			: []
	);
	// Stable order for the "Copies in your library" grid so switching copies
	// does not reorder the cards.
	const displayedCopies = $derived(
		[...localCopies].sort(
			(a, b) => (a.date_added ?? 0) - (b.date_added ?? 0) || a.id.localeCompare(b.id)
		)
	);
	const liveSiblings = $derived(
		(localCopiesQuery.data?.items ?? []).filter((copy) => copy.track_count > 0)
	);
	const activeCopyTracks = $derived(
		(libraryStatusQuery.data?.tracks ?? []).filter((track) => track.album_id === localAlbumId)
	);
	const openCopyEmpty = $derived(
		Boolean(localAlbumQuery.data && localAlbumQuery.data.track_count === 0)
	);
	const shareLink = createShareLink();
	// The track whose other copies are shown, '' while none.
	let copiesTrackId = $state('');
	const verifiedTrackIds = $derived(new Set(albumState.localMatch?.verified_track_ids ?? []));
	let songPlace = $state<SongPlaceActions>();
	// What a person can add alone when the copy is short of its edition.
	const songsHere = $derived.by(() => {
		const counts = albumState.editionCounts;
		const copy = localAlbumQuery.data;
		const short = counts
			? counts.kept < counts.total
			: (copy?.expected_track_count ?? 0) > (copy?.track_count ?? 0);
		return short ? activeCopyTracks.map((track) => track.id) : [];
	});
	// An album waiting for approval, or off a restricted person's library:
	// its local files neither play nor queue.
	const localPlays = $derived(mayPlay(albumState.libraryStatus?.place));
	const trackMenuItems: typeof albumState.getTrackContextMenuItems = (
		track,
		heldLocal,
		resolvedJellyfin,
		resolvedNavidrome = null,
		resolvedPlex = null
	) => {
		const resolvedLocal = localPlays && mayPlay(heldLocal?.place) ? heldLocal : null;
		return albumState.getTrackContextMenuItems(
			track,
			resolvedLocal,
			resolvedJellyfin,
			resolvedNavidrome,
			resolvedPlex,
			shareLink.can && resolvedLocal
				? () => void shareLink.share('track', resolvedLocal.track_file_id)
				: undefined,
			resolvedLocal && verifiedTrackIds.has(resolvedLocal.track_file_id)
				? () => (copiesTrackId = resolvedLocal.track_file_id)
				: undefined,
			heldLocal ? songPlace?.items({ ...heldLocal, id: heldLocal.track_file_id }) : undefined
		);
	};
	const canForgetEmpty = $derived(
		Boolean(authStore.isAdmin && openCopyEmpty && localAlbumQuery.data?.can_forget)
	);
	const keepsOwnTags = $derived(albumState.editionStatus?.keeps_own_tags === true);
	const canManageFiles = $derived(
		Boolean(authStore.isAdmin && localAlbumId && !openCopyEmpty && !keepsOwnTags)
	);
	const firstIndexedTrackId = $derived(
		localAlbumId && !openCopyEmpty ? (activeCopyTracks[0]?.id ?? '') : ''
	);
	const loudnessQuery = createQuery(() => ({
		...getTrackLoudnessQueryOptions(firstIndexedTrackId),
		enabled: Boolean(localAlbumId && !openCopyEmpty && firstIndexedTrackId),
		retry: false
	}));
	const techReceiptParts = $derived(
		localAlbumId && !openCopyEmpty
			? buildAlbumTechReceipt(localAlbumQuery.data, activeCopyTracks, loudnessQuery.data)
			: []
	);
	const undoAutomaticEdition = createUndoAutomaticEditionMutation();
	const MAX_DISMISSED_AUTOMATIC_UNDO = 200;
	const dismissedAutomaticUndo = createUserChoice<Record<string, string>>({
		keyPrefix: 'dn:automatic-undo-dismissed',
		fallback: {},
		parse(raw) {
			if (!raw) return {};
			const parsed: unknown = JSON.parse(raw);
			if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {};
			const out: Record<string, string> = {};
			for (const [key, value] of Object.entries(parsed)) {
				if (typeof value === 'string') out[key] = value;
			}
			return out;
		}
	});
	const automaticUndo = $derived(
		authStore.isAdmin ? (albumState.editionStatus?.automatic_undo ?? null) : null
	);
	const automaticUndoStamp = $derived(
		automaticUndo
			? `${automaticUndo.expected_album_revision}:${automaticUndo.expected_identity_revision}`
			: null
	);
	const showAutomaticUndoPlate = $derived(
		Boolean(
			authStore.isAdmin &&
			localAlbumId &&
			!openCopyEmpty &&
			automaticUndo &&
			automaticUndoStamp &&
			dismissedAutomaticUndo.value[localAlbumId] !== automaticUndoStamp
		)
	);

	function dismissAutomaticUndo(): void {
		if (!automaticUndoStamp || !localAlbumId) return;
		const nextEntries = Object.entries(dismissedAutomaticUndo.value).filter(
			([key]) => key !== localAlbumId
		);
		nextEntries.push([localAlbumId, automaticUndoStamp]);
		dismissedAutomaticUndo.set(
			Object.fromEntries(nextEntries.slice(-MAX_DISMISSED_AUTOMATIC_UNDO))
		);
	}

	async function handleUndoAutomaticEdition(): Promise<void> {
		if (!automaticUndo || !localAlbumId) return;
		try {
			await undoAutomaticEdition.mutateAsync({
				userId: authStore.user?.id,
				localId: localAlbumId,
				rgMbid: albumState.album?.musicbrainz_id ?? data.albumId,
				expectedAlbumRevision: automaticUndo.expected_album_revision,
				expectedIdentityRevision: automaticUndo.expected_identity_revision
			});
			toastStore.notify('Automatic match undone', 'success');
		} catch (error) {
			toastStore.fromError(error, 'Could not undo the automatic match.');
		}
	}

	type CoverPickerComponent =
		typeof import('$lib/features/library/components/CuratorCoverPickerModal.svelte').default;
	let coverPickerOpen = $state(false);
	let CoverPickerModal = $state.raw<CoverPickerComponent | null>(null);

	async function openCoverPicker(): Promise<void> {
		if (!authStore.isTrusted || !localAlbumId || openCopyEmpty) return;
		if (!CoverPickerModal) {
			try {
				CoverPickerModal = (
					await import('$lib/features/library/components/CuratorCoverPickerModal.svelte')
				).default;
			} catch (error) {
				toastStore.fromError(error, 'Could not open cover picker.');
				return;
			}
		}
		coverPickerOpen = true;
	}

	let organizeFilesOpen = $state(false);
	let organizeFilesAlbumId = $state('');
	let organizeFilesAlbumTitle = $state('');
	let genreEditorOpen = $state(false);
	let genreEditorAlbumId = $state('');
	let genreEditorAlbumTitle = $state('');
	let forgetDialogOpen = $state(false);
	type OrganizationAction = 'split' | 'merge' | 'move' | 'reset';
	let organizationMounted = $state(false);
	let organization = $state<{
		start: (action: OrganizationAction, preselectTargetId?: string | null) => void;
	} | null>(null);

	function openCopy(event: MouseEvent, href: string): void {
		if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || event.button !== 0) {
			return;
		}
		event.preventDefault();
		void goto(href, { replaceState: false, noScroll: true });
	}

	async function startOrganization(action: OrganizationAction): Promise<void> {
		if (!authStore.isAdmin || !localAlbumQuery.data) return;
		if (!organizationMounted) {
			organizationMounted = true;
			await tick();
		}
		organization?.start(action);
	}

	function openSingleAlbumOrganize(targetAlbumId: string, title?: string): void {
		if (!authStore.isAdmin || !targetAlbumId) return;
		organizeFilesAlbumId = targetAlbumId;
		organizeFilesAlbumTitle = title ?? albumState.album?.title ?? localAlbumQuery.data?.title ?? '';
		organizeFilesOpen = true;
	}

	function openAlbumGenreEditor(targetAlbumId: string, title?: string): void {
		if (!authStore.isAdmin || !targetAlbumId) return;
		genreEditorAlbumId = targetAlbumId;
		genreEditorAlbumTitle = title ?? albumState.album?.title ?? localAlbumQuery.data?.title ?? '';
		genreEditorOpen = true;
	}

	function handleOrganizationApplied(result: {
		action: OrganizationAction;
		targetAlbumId: string | null;
	}): void {
		const groupMbid = albumState.album?.musicbrainz_id ?? data.albumId;
		if (result.action === 'merge' && result.targetAlbumId) {
			const nextHref =
				liveSiblings.length <= 1
					? albumHref(groupMbid)
					: albumCopyHref(groupMbid, result.targetAlbumId);
			void goto(nextHref, { replaceState: true, noScroll: true });
		}
	}

	function handleCopyJoined(survivorId: string): void {
		const groupMbid = albumState.album?.musicbrainz_id ?? data.albumId;
		const nextHref =
			localCopies.length <= 2 ? albumHref(groupMbid) : albumCopyHref(groupMbid, survivorId);
		void goto(nextHref, { replaceState: true, noScroll: true });
	}

	function handleCopyDeleted(): void {
		albumState.handleDeleted();
		if (requestedCopyId) {
			const groupMbid = albumState.album?.musicbrainz_id ?? data.albumId;
			void goto(albumHref(groupMbid), { replaceState: true, noScroll: true });
		}
	}

	// Links from Duplicates can open the album page straight into the Merge dialog
	// (`?copy=<id>&merge=1`); strip the flag once opened so reloads stay clean.
	let mergeParamHandled = '';
	$effect(() => {
		if (!authStore.isAdmin || !localAlbumQuery.data || !libraryStatusQuery.isSuccess) return;
		if (page.url.searchParams.get('merge') !== '1') return;
		const key = `${data.albumId}:${localAlbumQuery.data.id}`;
		if (mergeParamHandled === key) return;
		mergeParamHandled = key;
		const nextUrl = new URL(untrack(() => page.url));
		nextUrl.searchParams.delete('merge');
		void goto(nextUrl, { replaceState: true, noScroll: true, keepFocus: true });
		void startOrganization('merge');
	});
	// One ratings read for the local album and the files behind its rows,
	// once the album status is in. Only a library album is rated.
	const ratingsQuery = getRatingsQuery(() =>
		localAlbumId && libraryStatusQuery.isSuccess
			? {
					albumIds: [localAlbumId],
					trackIds: (libraryStatusQuery.data?.tracks ?? []).map((track) => track.id)
				}
			: null
	);
	const rate = createSetRatingMutation();
	const heart = createSetFavoriteMutation();
	// Whether the album is on the Later pile, read only while the library
	// does not hold it.
	const owned = $derived(albumState.inLibrary || albumState.libraryInLibrary);
	const laterAlbum = getLaterAlbumQuery(() =>
		owned ? null : (albumState.album?.musicbrainz_id ?? null)
	);
	const markLater = createMarkLaterMutation();
	const removeLater = createRemoveLaterMutation();
	const onLaterPile = $derived((laterAlbum.data?.items.length ?? 0) > 0);
	function setLater(album: AlbumBasicInfo, later: boolean) {
		if (later) {
			markLater.mutate({
				mbid: album.musicbrainz_id,
				title: album.title,
				artist_name: album.artist_name,
				artist_mbid: album.artist_id || null
			});
		} else {
			removeLater.mutate(album.musicbrainz_id);
		}
	}
	const editionNote = $derived.by(() => {
		const rows = [...(albumState.editionRows?.values() ?? [])];
		return noteOver(
			rows.filter((row) => row.trackIdCorrected).length,
			rows.filter((row) => row.isrcCorrected).length
		);
	});
	const primaryError = $derived(albumState.primaryError);
	const albumNotFound = $derived(primaryError instanceof ApiError && primaryError.status === 404);
	const providerUnavailable = $derived.by(() => {
		if (!(primaryError instanceof ApiError)) return false;
		return primaryError.status === 0 || primaryError.status === 429 || primaryError.status >= 500;
	});

	// The hero's Play is the first source bar's Play All: local files first,
	// then the media servers in the bars' order.
	const heroPlay = $derived.by(() => {
		const current = integrations.current;
		const local = albumState.localMatchForPlayback;
		if (current.localfiles && local?.found && local.tracks.length > 0) {
			return albumState.localCallbacks.onPlayAll;
		}
		const servers = [
			[current.jellyfin, albumState.jellyfinMatch, albumState.jellyfinCallbacks],
			[current.navidrome, albumState.navidromeMatch, albumState.navidromeCallbacks],
			[current.plex, albumState.plexMatch, albumState.plexCallbacks]
		] as const;
		for (const [enabled, match, callbacks] of servers) {
			if (enabled && match?.found && match.tracks.length > 0) return callbacks.onPlayAll;
		}
		return undefined;
	});

	const knownAlbumTags = $derived.by(() => {
		const seen = readonlySet<string>();
		const unique: string[] = [];
		for (const tag of albumState.albumAbout?.tags ?? []) {
			const key = tag.toLowerCase();
			if (seen.has(key)) continue;
			seen.add(key);
			unique.push(tag);
		}
		return unique;
	});

	$effect(() => {
		const canonicalId = albumState.album?.musicbrainz_id;
		if (canonicalId && canonicalId !== data.albumId) {
			const search = untrack(() => page.url.search);
			void goto(`${albumHref(canonicalId)}${search}`, { replaceState: true });
		}
	});
</script>

<svelte:head>
	<title>{albumState.album?.title ?? localAlbumQuery.data?.title ?? 'Album'} - DroppedNeedle</title>
</svelte:head>

{#snippet back()}
	<BackButton />
{/snippet}

<div class="w-full">
	{#if albumNotFound}
		<div class="dn-album-page">
			{@render back()}
			<div class="py-12">
				<EmptyState
					icon={Disc3}
					title="Album not found"
					description="We couldn't find an album for that link."
				/>
			</div>
		</div>
	{:else if providerUnavailable && fallbackAlbum}
		<div class="dn-album-page pb-0">
			<Card variant="note" padding="sm">
				<p class="text-sm">
					MusicBrainz is unreachable right now, so this page is built from your local files. Some
					extras are hidden until it returns.
				</p>
			</Card>
		</div>
		<LocalAlbumPage albumId={fallbackAlbum.id} />
	{:else if providerUnavailable}
		<div class="dn-album-page">
			{@render back()}
			<ServiceErrorState
				error={primaryError}
				what="This album"
				onretry={() => void albumState.refreshAll()}
			/>
		</div>
	{:else if albumState.error || primaryError}
		<div class="dn-album-page">
			{@render back()}
			<ServiceErrorState
				error={primaryError ?? new Error(albumState.error ?? 'Error loading album')}
				what="This album"
				onretry={() => void albumState.refreshAll()}
			/>
		</div>
	{:else if albumState.loadingBasic || !albumState.album}
		<AlbumHeroSkeleton tracks />
	{:else if albumState.album}
		{@const album = albumState.album}
		<AlbumHeader
			{album}
			{back}
			tracksInfo={albumState.tracksInfo}
			loadingTracks={albumState.loadingTracks}
			inLibrary={albumState.inLibrary}
			isRequested={albumState.isRequested}
			liveRequest={albumState.liveRequest}
			requesting={albumState.requesting}
			refreshing={albumState.refreshing}
			headerDownloadTask={albumState.headerDownloadTask}
			heldFiles={albumState.headerHeldFiles}
			downloadClientConfigured={integrations.current.download_client}
			libraryInLibrary={albumState.libraryInLibrary}
			libraryStatusKnown={libraryStatusQuery.isSuccess}
			libraryTrackCount={albumState.libraryTrackCount}
			libraryBelowCutoff={albumState.libraryBelowCutoff}
			editionCounts={albumState.editionCounts}
			mbTrackCount={albumState.tracksInfo?.total_tracks ?? 0}
			releaseGroupMbid={album.musicbrainz_id}
			{localAlbumId}
			coverVersion={localAlbumQuery.data?.cover_version ?? undefined}
			place={albumState.libraryStatus?.place}
			{songsHere}
			{localCopies}
			noLocalFiles={openCopyEmpty}
			onshare={shareLink.can && localAlbumId && localAlbumQuery.data && !openCopyEmpty
				? () => void shareLink.share('album', localAlbumId)
				: undefined}
			onchoosecover={authStore.isTrusted && localAlbumId && !openCopyEmpty
				? () => void openCoverPicker()
				: undefined}
			onforget={canForgetEmpty ? () => (forgetDialogOpen = true) : undefined}
			onorganize={authStore.isAdmin && localAlbumQuery.data && !openCopyEmpty
				? (action) => void startOrganization(action)
				: undefined}
			onmanagefiles={canManageFiles
				? (targetId) => openSingleAlbumOrganize(targetId ?? localAlbumId, album.title)
				: undefined}
			oneditgenres={canManageFiles
				? (targetId) => openAlbumGenreEditor(targetId ?? localAlbumId, album.title)
				: undefined}
			oncopychange={handleCopyJoined}
			editionPick={albumState.editionPick}
			downloadAllowed={albumState.downloadAllowed}
			rating={ratingOf(ratingsQuery.data, 'album', localAlbumId)}
			onrate={localAlbumId
				? (rating) => rate.mutate({ kind: 'album', itemId: localAlbumId, rating })
				: undefined}
			favorite={localAlbumQuery.data?.favorite ?? false}
			onfavorite={localAlbumQuery.data
				? (favorited) => heart.mutate({ kind: 'album', itemId: localAlbumId, favorited })
				: undefined}
			onplay={heroPlay}
			later={onLaterPile}
			onlater={(later) => setLater(album, later)}
			laterPending={markLater.isPending || removeLater.isPending || laterAlbum.isFetching}
			formats={albumState.libraryInLibrary
				? (albumState.localMatch?.primary_format?.toUpperCase() ?? null)
				: null}
			genres={albumState.libraryInLibrary && !openCopyEmpty
				? albumGenres(albumState.localMatch?.tracks ?? [])
				: []}
			{techReceiptParts}
			integrityStatus={localAlbumId && !openCopyEmpty
				? (localAlbumQuery.data?.integrity_status ?? null)
				: null}
			oncopydrlog={localAlbumQuery.data && activeCopyTracks.some((t) => t.dr_score != null)
				? async () => {
						const localAlb = localAlbumQuery.data;
						if (!localAlb) return;
						const text = buildDrLogText(localAlb, activeCopyTracks);
						const writeText = navigator.clipboard?.writeText;
						if (!writeText) {
							toastStore.show({ message: 'Clipboard unavailable in this browser.', type: 'error' });
							return;
						}
						try {
							await writeText.call(navigator.clipboard, text);
							toastStore.show({ message: 'Copied DR.txt log to clipboard.', type: 'success' });
						} catch (err) {
							toastStore.fromError(err, 'Could not copy DR.txt log.');
						}
					}
				: undefined}
			automaticUndo={showAutomaticUndoPlate
				? {
						pending: undoAutomaticEdition.isPending,
						onundo: handleUndoAutomaticEdition,
						ondismiss: dismissAutomaticUndo
					}
				: null}
			onrequest={albumState.handleRequest}
			ondelete={albumState.handleDeleteClick}
			onrefresh={albumState.refreshAll}
			onartistclick={albumState.goToArtist}
		/>

		<div class="dn-album-page space-y-8 pt-0">
			{#if openCopyEmpty && liveSiblings.length > 0 && localAlbumQuery.data}
				<EmptyCopyNote
					copies={liveSiblings}
					canForget={localAlbumQuery.data.can_forget}
					onforget={() => (forgetDialogOpen = true)}
				/>
			{/if}

			{#if displayedCopies.length > 1}
				<section aria-label="Copies in your library">
					<SectionHead title="Copies in your library">
						{#snippet actions()}
							{#if authStore.isAdmin && localAlbumQuery.data}
								<Button
									variant="outline"
									size="sm"
									icon={GitMerge}
									onclick={() => void startOrganization('merge')}
								>
									Merge copies...
								</Button>
							{/if}
						{/snippet}
					</SectionHead>
					<p class="mb-4 max-w-2xl text-sm text-muted">
						More than one copy in your library matches this album. Choose the copy you want to open.
					</p>
					<div class="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
						{#each displayedCopies as localCopy (localCopy.id)}
							{@const isActive = localCopy.id === localAlbumId}
							{@const copyUrl = albumCopyHref(album.musicbrainz_id, localCopy.id)}
							<Card
								variant="bordered"
								padding="sm"
								selected={isActive}
								href={copyUrl}
								data-sveltekit-noscroll
								aria-current={isActive ? 'true' : undefined}
								aria-label={formatCopyLabel(localCopy)}
								onclick={(event) => openCopy(event, copyUrl)}
							>
								<div class="flex min-w-0 items-start gap-3">
									<div class="size-16 shrink-0 overflow-hidden rounded-lg">
										<AlbumImage
											albumId={localCopy.id}
											coverVersion={localCopy.cover_version ?? undefined}
											mbid={localCopy.release_group_mbid ?? album.musicbrainz_id}
											available={localCopy.cover_available}
											artMissing={localCopy.art_missing}
											alt={localCopy.title}
											size="full"
											requestSize={250}
											rounded="none"
											className="h-full w-full"
										/>
									</div>
									<div class="min-w-0 flex-1">
										<div class="flex flex-wrap items-center gap-1.5">
											<p class="truncate font-semibold">{localCopy.title}</p>
											{#if isActive}
												<StatusChip size="xs" tone="action">Viewing</StatusChip>
											{/if}
										</div>
										<div
											class="mt-1 flex flex-wrap items-center gap-1.5 font-mono text-xs text-muted"
										>
											<span>
												{trackCountLabel(
													localCopy.track_count,
													localCopy.expected_track_count,
													localCopy.mine_track_count
												)}
											</span>
											{#if localCopy.format}
												<LibraryFormatBadge
													format={localCopy.format}
													bitrate={localCopy.bit_rate}
												/>
											{/if}
											{#if formatDrBadge(localCopy.dr_score)}
												<StatusChip size="xs" tone={drBadgeTone(localCopy.dr_score)}>
													{formatDrBadge(localCopy.dr_score)}
												</StatusChip>
											{/if}
											{#if albumIntegrityChip(localCopy.integrity_status)}
												{@const copyIntegrity = albumIntegrityChip(localCopy.integrity_status)!}
												<StatusChip size="xs" tone={copyIntegrity.tone}>
													{copyIntegrity.label}
												</StatusChip>
											{/if}
										</div>
										{#if localCopy.edition_label}
											<p class="mt-1 truncate text-xs text-muted">{localCopy.edition_label}</p>
										{/if}
										{#if localCopy.sample_track_title}
											<p class="mt-0.5 truncate text-xs text-muted">
												{localCopy.sample_track_title}
											</p>
										{/if}
										{#if localCopy.folder_path}
											<p
												class="mt-1.5 truncate font-mono text-xs text-muted"
												title={localCopy.folder_path}
											>
												{localCopy.folder_path}
											</p>
										{/if}
									</div>
								</div>
							</Card>
						{/each}
					</div>
				</section>
			{/if}

			<LazySection minHeight="5rem">
				<WhereToBuy releaseGroupMbid={album.musicbrainz_id} enabled={!albumState.loadingTracks} />
			</LazySection>

			<section class="space-y-3" aria-labelledby="album-tracks-title">
				<h2 id="album-tracks-title" class="text-2xl text-base-content sm:text-3xl">Tracks</h2>
				{#if albumState.loadingTracks}
					<PaperPanel>
						<ul class="divide-y divide-paper-border" aria-busy="true">
							{#each Array(8) as _, i (`track-skeleton-${i}`)}
								<li class="flex items-center gap-4 px-4 py-3">
									<div class="skeleton h-4 w-6"></div>
									<div class="skeleton h-4 flex-1"></div>
									<div class="skeleton h-4 w-12"></div>
								</li>
							{/each}
						</ul>
					</PaperPanel>
				{:else if albumState.tracksInfo && albumState.tracksInfo.tracks.length > 0}
					{@const tracksInfo = albumState.tracksInfo}
					{#if editionNote}
						<p class="text-sm text-info">{editionNote}</p>
					{/if}
					{#if albumState.libraryStatus?.place === 'waiting'}
						<p class="text-sm text-muted">Plays once an admin approves it.</p>
					{/if}
					<PaperPanel>
						{#snippet head()}
							<AlbumSourceBars
								{album}
								{tracksInfo}
								trackLinks={albumState.trackLinks}
								albumLink={albumState.albumLink}
								jellyfinMatch={albumState.jellyfinMatch}
								localMatch={albumState.localMatchForPlayback}
								keptCount={albumState.editionCounts?.kept}
								navidromeMatch={albumState.navidromeMatch}
								plexMatch={albumState.plexMatch}
								loadingJellyfin={albumState.loadingJellyfin}
								loadingLocal={albumState.loadingLocal}
								loadingNavidrome={albumState.loadingNavidrome}
								loadingPlex={albumState.loadingPlex}
								youtubeEnabled={integrations.current.youtube}
								youtubeApiConfigured={integrations.current.youtube_api}
								jellyfinEnabled={integrations.current.jellyfin}
								localfilesEnabled={integrations.current.localfiles}
								navidromeEnabled={integrations.current.navidrome}
								plexEnabled={integrations.current.plex}
								jellyfinCallbacks={albumState.jellyfinCallbacks}
								localCallbacks={albumState.localCallbacks}
								localDownloadCallback={albumState.localDownloadCallback}
								navidromeCallbacks={albumState.navidromeCallbacks}
								plexCallbacks={albumState.plexCallbacks}
								onTrackLinksUpdate={albumState.handleTrackLinksUpdate}
								onAlbumLinkUpdate={albumState.handleAlbumLinkUpdate}
								onQuotaUpdate={albumState.handleQuotaUpdate}
							/>
							<TrackPopularityLegend tiers={popularity.legend} />
						{/snippet}
						<AlbumTrackList
							{album}
							renderedTrackSections={albumState.renderedTrackSections}
							trackLinkMap={albumState.trackLinkMap}
							jellyfinMatch={albumState.jellyfinMatch}
							localMatch={albumState.localMatch}
							navidromeMatch={albumState.navidromeMatch}
							plexMatch={albumState.plexMatch}
							jellyfinTrackMap={albumState.jellyfinTrackMap}
							localTrackMap={albumState.localTrackMap}
							navidromeTrackMap={albumState.navidromeTrackMap}
							plexTrackMap={albumState.plexTrackMap}
							jellyfinTracks={albumState.jellyfinTracks}
							localTracks={albumState.localTracks}
							navidromeTracks={albumState.navidromeTracks}
							plexTracks={albumState.plexTracks}
							trackLinks={albumState.trackLinks}
							popularRecordings={popularity.tiers}
							youtubeEnabled={integrations.current.youtube}
							youtubeApiConfigured={integrations.current.youtube_api}
							jellyfinEnabled={integrations.current.jellyfin}
							localfilesEnabled={integrations.current.localfiles && localPlays}
							navidromeEnabled={integrations.current.navidrome}
							plexEnabled={integrations.current.plex}
							libraryTracksByRecording={albumState.libraryTracksByRecording}
							libraryTracksByPosition={albumState.libraryTracksByPosition}
							heldByRecording={albumState.heldByRecording}
							heldByPosition={albumState.heldByPosition}
							trackDownloadTasks={albumState.trackDownloadTasks}
							editionRows={albumState.editionRows}
							videoDiscs={tracksInfo.video_discs ?? []}
							releaseGroupMbid={album.musicbrainz_id}
							releaseMbid={tracksInfo.selected_release_mbid}
							trackRatings={ratingsQuery.data?.tracks}
							onRateTrack={(trackId, rating) =>
								rate.mutate({ kind: 'track', itemId: trackId, rating })}
							onFavoriteTrack={(trackId, favorited) =>
								heart.mutate({ kind: 'track', itemId: trackId, favorited })}
							onPlaySourceTrack={albumState.playSourceTrack}
							onAddSong={albumState.libraryStatus?.place === 'yours'
								? (trackId) => songPlace?.add(trackId)
								: undefined}
							onTrackGenerated={albumState.handleTrackGenerated}
							onQuotaUpdate={albumState.handleQuotaUpdate}
							getTrackContextMenuItems={trackMenuItems}
						/>
					</PaperPanel>
				{:else if albumState.tracksError}
					<ServiceErrorState
						error={albumState.tracksError}
						what="The track list"
						onretry={albumState.retryTracks}
					/>
				{:else}
					<EmptyState
						icon={Music}
						title="No tracks available"
						description="No track listing was returned for this album."
					>
						{#snippet actions()}
							<Button variant="outline" size="sm" onclick={albumState.retryTracks}>Retry</Button>
						{/snippet}
					</EmptyState>
				{/if}
			</section>

			{#if albumState.tracksInfo && albumState.tracksInfo.tracks.length > 0}
				<UnmatchedFilesSection
					files={albumState.libraryUnmatchedFiles}
					albumMbid={album.musicbrainz_id}
					albumId={localAlbumId}
					canRemove={authStore.isTrusted}
				/>
			{/if}

			{#if authStore.isAdmin && localAlbumQuery.data}
				<ManagementHoldSection album={localAlbumQuery.data} />
			{/if}

			{#if authStore.isTrusted && localAlbumId}
				<LazySection>
					<RecycledRemovals
						albumId={localAlbumId}
						releaseGroupMbid={album.musicbrainz_id}
						onputback={() => void albumState.refreshAll()}
					/>
				</LazySection>
			{/if}

			{#if authStore.isAdmin && localAlbumId}
				<LazySection>
					<AlbumRetagPairs albumId={localAlbumId} />
				</LazySection>
			{/if}

			{#if localAlbumId && albumState.tracksInfo && albumState.tracksInfo.tracks.length > 0}
				<LazySection>
					<AlbumHistory albumId={localAlbumId} />
				</LazySection>
			{/if}

			<LazySection key={data.albumId} onshow={albumState.showAbout}>
				<AlbumAboutCard about={albumState.albumAbout} loading={albumState.loadingAbout} />
			</LazySection>

			<LazySection>
				<AlbumPluginDetails
					releaseGroupMbid={album.musicbrainz_id}
					hasNotes={Boolean(albumState.albumAbout?.summary?.trim())}
					knownTags={knownAlbumTags}
				/>
			</LazySection>

			{#if localAlbumId && integrations.current.sound_analysis}
				<LazySection key={localAlbumId}>
					<SimilarAlbumsByEar albumId={localAlbumId} />
				</LazySection>
			{/if}

			<LazySection minHeight="24rem" key={data.albumId} onshow={albumState.showDiscovery}>
				<AlbumDiscovery
					moreByArtist={albumState.moreByArtist}
					similarAlbums={albumState.similarAlbums}
					loadingDiscovery={albumState.loadingDiscovery}
					artistName={album.artist_name}
				/>
			</LazySection>
		</div>
	{:else}
		<div class="dn-album-page flex min-h-[50vh] items-center justify-center">
			<p class="text-muted">Album not found</p>
		</div>
	{/if}
</div>

{#if albumState.removeFileTarget}
	<RemoveTrackFileDialog
		trackTitle={albumState.removeFileTarget.title}
		removing={albumState.removeFilePending}
		forEveryone={albumState.removeFileForEveryone}
		onconfirm={albumState.confirmRemoveFile}
		onclose={albumState.closeRemoveFileDialog}
	/>
{/if}

<SongPlaceActions
	bind:this={songPlace}
	album={localAlbumQuery.data && {
		id: localAlbumQuery.data.id,
		title: localAlbumQuery.data.title,
		songs: activeCopyTracks
	}}
/>

<ShareLinkModal link={shareLink} />

{#if albumState.showDeleteModal && albumState.album}
	<DeleteAlbumModal
		albumTitle={albumState.album.title}
		artistName={albumState.album.artist_name}
		musicbrainzId={albumState.album.musicbrainz_id}
		albumId={localAlbumId || undefined}
		copyCount={localCopies.length || undefined}
		ondeleted={handleCopyDeleted}
		onclose={() => {
			albumState.showDeleteModal = false;
		}}
	/>
{/if}

{#if authStore.isTrusted && CoverPickerModal && coverPickerOpen && localAlbumId && albumState.album}
	{@const coverAlbum = albumState.album}
	<CoverPickerModal
		bind:open={coverPickerOpen}
		albumId={localAlbumId}
		albumTitle={coverAlbum.title}
		artistName={coverAlbum.artist_name || 'Unknown album artist'}
		releaseGroupMbid={coverAlbum.musicbrainz_id}
		releaseMbid={localAlbumQuery.data?.release_mbid ?? null}
		coverVersion={localAlbumQuery.data?.cover_version ?? undefined}
		onorganizefiles={canManageFiles
			? () => {
					coverPickerOpen = false;
					openSingleAlbumOrganize(localAlbumId, coverAlbum.title);
				}
			: undefined}
	/>
{/if}

{#if organizationMounted && authStore.isAdmin && localAlbumQuery.data}
	<AlbumGroupingDialog
		bind:this={organization}
		album={localAlbumQuery.data}
		tracks={activeCopyTracks}
		siblingCopies={displayedCopies}
		onapplied={handleOrganizationApplied}
	/>
{/if}

{#if authStore.isAdmin && organizeFilesAlbumId}
	<SingleAlbumOrganizeModal
		bind:open={organizeFilesOpen}
		albumId={organizeFilesAlbumId}
		albumTitle={organizeFilesAlbumTitle}
		hasMusicBrainzLink={Boolean(albumState.album?.musicbrainz_id)}
		releaseGroupMbid={albumState.album?.musicbrainz_id ?? null}
	/>
{/if}

{#if authStore.isAdmin && genreEditorAlbumId}
	<AlbumGenreEditorModal
		bind:open={genreEditorOpen}
		albumId={genreEditorAlbumId}
		albumTitle={genreEditorAlbumTitle}
	/>
{/if}

{#if copiesTrackId}
	<TrackCopiesDialog trackId={copiesTrackId} onclose={() => (copiesTrackId = '')} />
{/if}

{#if forgetDialogOpen && localAlbumQuery.data}
	<ForgetAlbumModal
		albumId={localAlbumQuery.data.id}
		albumTitle={localAlbumQuery.data.title}
		artistName={localAlbumQuery.data.artist_name}
		expectedRevision={localAlbumQuery.data.row_revision}
		expectedListingRevision={localAlbumQuery.data.listing_revision}
		hasLiveCopy={liveSiblings.length > 0}
		onforgotten={() => {
			forgetDialogOpen = false;
			toastStore.show({ message: 'Album forgotten', type: 'success' });
		}}
		onclose={() => {
			forgetDialogOpen = false;
		}}
	/>
{/if}

<style>
	.dn-album-page {
		width: 100%;
		max-width: 80rem;
		margin: 0 auto;
		padding: 1rem 1rem 2rem;
	}
	@media (min-width: 768px) {
		.dn-album-page {
			padding-inline: 1.5rem;
		}
	}
	@media (min-width: 1024px) {
		.dn-album-page {
			padding-inline: 2rem;
		}
	}
</style>
