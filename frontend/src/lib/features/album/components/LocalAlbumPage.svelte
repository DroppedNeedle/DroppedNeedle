<script lang="ts">
	import { createQuery } from '@tanstack/svelte-query';
	import { goto } from '$app/navigation';
	import {
		Disc3,
		FileUp,
		FolderCog,
		FolderTree,
		Image as ImageIcon,
		Link,
		Pencil,
		Play,
		Tags,
		Trash2
	} from 'lucide-svelte';
	import { createShareLink } from '$lib/features/profile/queries/shares.svelte';
	import ShareLinkModal from '$lib/features/profile/components/ShareLinkModal.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import NoFilesBadge from '$lib/features/library/components/NoFilesBadge.svelte';
	import LocalIdentityBadge from '$lib/features/library/components/LocalIdentityBadge.svelte';
	import ManagementHoldSection from '$lib/features/library-management/components/ManagementHoldSection.svelte';
	import RecycledRemovals from '$lib/features/library-management/components/RecycledRemovals.svelte';
	import AlbumHistory from '$lib/features/library/components/AlbumHistory.svelte';
	import SimilarAlbumsByEar from './SimilarAlbumsByEar.svelte';
	import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
	import AlbumRetagPairs from '$lib/features/library-management/components/AlbumRetagPairs.svelte';
	import EditionPlate from '$lib/features/library/components/edition/EditionPlate.svelte';
	import { editionSheet } from '$lib/features/library/components/edition/editionSheetState.svelte';
	import FoundOnDiscover from '$lib/features/discover/components/FoundOnDiscover.svelte';
	import AlbumGenreEditorModal from '$lib/features/library-management/components/AlbumGenreEditorModal.svelte';
	import AlbumGroupingDialog from '$lib/features/library-management/components/AlbumGroupingDialog.svelte';
	import SingleAlbumOrganizeModal from '$lib/features/library-management/components/SingleAlbumOrganizeModal.svelte';
	import LocalAlbumTrackList from '$lib/features/library/components/LocalAlbumTrackList.svelte';
	import TagEditor from '$lib/features/library/components/TagEditor.svelte';
	import LocalFilesIcon from '$lib/media/icons/LocalFilesIcon.svelte';
	import AlbumDownloadButton from './AlbumDownloadButton.svelte';
	import AlbumHero from './AlbumHero.svelte';
	import AlbumHeroSkeleton from './AlbumHeroSkeleton.svelte';
	import AlbumSourceBar from './AlbumSourceBar.svelte';
	import DeleteAlbumModal from './DeleteAlbumModal.svelte';
	import EmptyCopyNote from './EmptyCopyNote.svelte';
	import ForgetAlbumModal from './ForgetAlbumModal.svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import BackButton from '$lib/ui/BackButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ContextMenu, { type MenuItem } from '$lib/ui/ContextMenu.svelte';
	import PaperPanel from '$lib/ui/PaperPanel.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import ReceiptStrip from '$lib/ui/ReceiptStrip.svelte';
	import ServiceErrorState from '$lib/ui/ServiceErrorState.svelte';
	import LazySection from '$lib/ui/LazySection.svelte';
	import RatingStars from '$lib/ui/RatingStars.svelte';
	import { formatTotalDurationSec } from '$lib/utils/formatting';
	import {
		getRatingsQuery,
		ratingOf,
		createSetRatingMutation
	} from '$lib/features/library/queries/ratings.svelte';
	import FavoriteHeart from '$lib/features/library/components/FavoriteHeart.svelte';
	import GenreLinks from '$lib/features/genre/components/GenreLinks.svelte';
	import AlbumPlaceActions from './AlbumPlaceActions.svelte';
	import PlaceMark from './PlaceMark.svelte';
	import {
		albumIntegrityChip,
		drBadgeTone
	} from '$lib/features/library/components/audioHealthBadges';
	import { buildDrLogText } from '$lib/features/mastering/drLog';
	import { Copy } from 'lucide-svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import SongPlaceActions from '$lib/features/library/components/SongPlaceActions.svelte';
	import { mayPlay, songsToPlay } from '$lib/features/library/state/place';
	import { createSetFavoriteMutation } from '$lib/features/library/queries/FavoriteMutations.svelte';
	import { getDownloadAccessQuery } from '$lib/features/album/queries/DownloadAccessQuery.svelte';
	import { albumGenres } from '../state/albumGenres';
	import { createTrackPopularity } from '../state/trackPopularity.svelte';
	import TrackPopularityLegend from '$lib/media/TrackPopularityLegend.svelte';
	import {
		createUndoAutomaticEditionMutation,
		getAlbumEditionStatusQuery,
		getEditionPlanQuery
	} from '$lib/features/library/queries/EditionQueries.svelte';
	import {
		editionNote as noteOver,
		isIsrcCorrected,
		isTrackIdCorrected,
		notesByFile
	} from './albumEdition';
	import TrackCopiesDialog from './TrackCopiesDialog.svelte';
	import { getTrackContextMenuItems } from './albumPlaybackHandlers';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { createUserChoice } from '$lib/stores/userChoice.svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { getTrackLoudnessQueryOptions } from '$lib/features/player/queries/loudness';
	import { buildAlbumTechReceipt } from './albumTechReceipt';
	import {
		buildDiscoveryQueueFromLocal,
		withPlayedFrom
	} from '$lib/features/player/playback/queueHelpers';
	import {
		getLibraryAlbumCopiesQuery,
		getLibraryAlbumDetailQuery,
		getLibraryAlbumTracksQuery
	} from '$lib/features/library/queries/LibraryQueries.svelte';
	import { libraryCoverPath } from '$lib/features/library/queries/LocalV3Adapters';
	import type { AlbumBasicInfo, LocalTrackInfo } from '$lib/features/album/queries/types';
	import type { TrackView } from '$lib/features/library/queries/types';
	import { createLibraryContributionMutation } from '$lib/features/library/queries/LibraryContributionMutations.svelte';
	import {
		albumCoverRefreshToast,
		createRefreshAlbumCoverMutation
	} from '$lib/features/library/queries/LibraryMutations.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { artistHref, libraryAlbumHref } from '$lib/utils/entityRoutes';
	import { trackCountLabel } from '$lib/utils/trackCount';

	interface Props {
		albumId: string;
	}

	let { albumId }: Props = $props();
	const integrations = useIntegrationStatus();
	const albumQuery = getLibraryAlbumDetailQuery(() => albumId);
	const tracksQuery = getLibraryAlbumTracksQuery(() => albumId);
	const album = $derived(albumQuery.data);
	const tracks = $derived(tracksQuery.data?.items ?? []);
	const genres = $derived(albumGenres(tracks));
	const popularity = createTrackPopularity(() => tracks.map((track) => track.recording_mbid));
	// The track count is over files in the library: none means nothing to play.
	const hasFiles = $derived((album?.track_count ?? 0) > 0);
	const copiesQuery = getLibraryAlbumCopiesQuery(() =>
		album && !hasFiles && album.release_group_mbid && !album.guess_contradicted ? album.id : ''
	);
	const liveCopies = $derived(
		(copiesQuery.data?.items ?? []).filter((copy) => copy.track_count > 0)
	);
	const canForget = $derived(Boolean(album && !hasFiles && album.can_forget && authStore.isAdmin));
	const playable = $derived(mayPlay(album?.place));
	const playing = $derived(playable ? songsToPlay(tracks) : []);
	let placeMenu = $state<{ items: () => MenuItem[] } | null>(null);
	let songPlace = $state<SongPlaceActions>();
	// The download buttons follow the admin's "Library downloads" setting.
	const downloadAccessQuery = getDownloadAccessQuery(() => authStore.user?.id);
	const downloadAllowed = $derived(downloadAccessQuery.data?.allowed === true);
	const contributionMutation = createLibraryContributionMutation();
	const refreshCover = createRefreshAlbumCoverMutation();

	// One ratings read for the album and its tracks, once the tracks are in.
	const ratingsQuery = getRatingsQuery(() =>
		album && tracksQuery.isSuccess
			? { albumIds: [album.id], trackIds: tracks.map((track) => track.id) }
			: null
	);
	const rate = createSetRatingMutation();
	const heart = createSetFavoriteMutation();

	// The edition plan's word on single files, read under the plate's keys.
	// A copy with no files has no edition to read: only its Put back and
	// history stay on its page.
	const userId = () => authStore.user?.id;
	const editionAlbumId = $derived(hasFiles ? albumId : '');
	const editionStatusQuery = getAlbumEditionStatusQuery(userId, () => editionAlbumId);
	const editionStatus = $derived(
		editionStatusQuery.data?.album_id === editionAlbumId ? editionStatusQuery.data : undefined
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
	const automaticUndo = $derived(editionStatus?.automatic_undo ?? null);
	const automaticUndoStamp = $derived(
		automaticUndo
			? `${automaticUndo.expected_album_revision}:${automaticUndo.expected_identity_revision}`
			: null
	);
	const showAutomaticUndoPlate = $derived(
		Boolean(
			authStore.isAdmin &&
			hasFiles &&
			automaticUndo &&
			automaticUndoStamp &&
			dismissedAutomaticUndo.value[albumId] !== automaticUndoStamp
		)
	);

	function dismissAutomaticUndo(): void {
		if (!automaticUndoStamp) return;
		const nextEntries = Object.entries(dismissedAutomaticUndo.value).filter(
			([key]) => key !== albumId
		);
		nextEntries.push([albumId, automaticUndoStamp]);
		dismissedAutomaticUndo.set(
			Object.fromEntries(nextEntries.slice(-MAX_DISMISSED_AUTOMATIC_UNDO))
		);
	}

	async function handleUndoAutomaticEdition(): Promise<void> {
		if (!automaticUndo) return;
		try {
			await undoAutomaticEdition.mutateAsync({
				userId: authStore.user?.id,
				localId: albumId,
				rgMbid: album?.release_group_mbid ?? undefined,
				expectedAlbumRevision: automaticUndo.expected_album_revision,
				expectedIdentityRevision: automaticUndo.expected_identity_revision
			});
			toastStore.notify('Automatic match undone', 'success');
		} catch (error) {
			toastStore.fromError(error, 'Could not undo the automatic match.');
		}
	}
	const editionPlanQuery = getEditionPlanQuery(
		userId,
		() => editionAlbumId,
		() => null,
		() =>
			editionStatusQuery.data?.album_id === editionAlbumId &&
			editionStatusQuery.data.edition_kind === 'release'
	);
	const editionPlan = $derived(
		editionPlanQuery.data?.album_id === editionAlbumId ? editionPlanQuery.data : undefined
	);
	const fileNotes = $derived(editionPlan ? notesByFile(editionPlan) : undefined);
	const editionNote = $derived(
		noteOver(
			editionPlan?.files.filter(isTrackIdCorrected).length ?? 0,
			editionPlan?.files.filter(isIsrcCorrected).length ?? 0
		)
	);

	function play(shuffle: boolean): void {
		const queue = buildDiscoveryQueueFromLocal(playing);
		if (!queue.length) return;
		playerStore.playQueue(withPlayedFrom(queue, { kind: 'album', id: albumId }), 0, shuffle);
	}

	const shareLink = createShareLink();

	let tagEditorTrack = $state<TrackView | null>(null);
	let tagEditorOpen = $state(false);
	// The track whose other copies are shown, '' while none.
	let copiesTrackId = $state('');
	const verifiedTrackIds = $derived(new Set(tracksQuery.data?.verified_track_ids ?? []));

	function openTagEditor(track: TrackView): void {
		tagEditorTrack = track;
		tagEditorOpen = true;
	}

	// The shared builder's menu plus the admin-only tag editor: the native
	// track adapts to the provider shapes (the backend download param is the
	// file id, which is track.id on this path).
	function getLocalTrackMenuItems(track: TrackView): MenuItem[] {
		const albumForMenu: AlbumBasicInfo = {
			title: track.album_title,
			musicbrainz_id: track.release_group_mbid ?? track.album_id,
			artist_name: track.artist_name,
			artist_id: track.artist_id ?? '',
			in_library: true,
			place: album?.place ?? 'on_server'
		};
		const resolvedLocal: LocalTrackInfo = {
			track_file_id: track.id,
			album_id: track.album_id,
			cover_url: libraryCoverPath(track.album_id, track.art_missing),
			art_missing: track.art_missing,
			title: track.title,
			track_number: track.track_number,
			disc_number: track.disc_number,
			duration_seconds: track.duration_seconds,
			size_bytes: track.file_size_bytes,
			format: track.format,
			bit_depth: track.bit_depth ?? null,
			bitrate: track.bit_rate ?? null,
			sample_rate: track.sample_rate ?? null,
			channels: track.channels ?? null
		};
		const items = getTrackContextMenuItems(
			{ position: track.track_number, disc_number: track.disc_number, title: track.title },
			albumForMenu,
			playable && mayPlay(track.place) ? resolvedLocal : null,
			null,
			null,
			null,
			downloadAllowed,
			undefined,
			shareLink.can ? () => void shareLink.share('track', track.id) : undefined,
			verifiedTrackIds.has(track.id) ? () => (copiesTrackId = track.id) : undefined,
			integrations.current.sound_analysis,
			songPlace?.items(track)
		);
		if (authStore.isAdmin) {
			items.push({
				label: 'Edit tags',
				icon: Pencil,
				onclick: () => openTagEditor(track)
			});
		}
		return items;
	}

	const formatLabel = $derived.by(() => {
		const format = album?.format?.toLowerCase();
		if (!format) return null;
		return format === 'mixed' ? 'Mixed formats' : format.toUpperCase();
	});
	const firstTrackId = $derived(hasFiles ? (tracks[0]?.id ?? '') : '');
	const loudnessQuery = createQuery(() => ({
		...getTrackLoudnessQueryOptions(firstTrackId),
		enabled: Boolean(firstTrackId),
		retry: false
	}));
	const techReceiptParts = $derived(
		hasFiles ? buildAlbumTechReceipt(album, tracks, loudnessQuery.data) : []
	);

	let organization = $state<{
		start: (action: 'split' | 'merge' | 'move' | 'reset') => void;
	} | null>(null);
	let organizeFilesOpen = $state(false);
	let organizeFilesAlbumId = $state('');
	let organizeFilesAlbumTitle = $state('');
	let genreEditorOpen = $state(false);
	let genreEditorAlbumId = $state('');
	let genreEditorAlbumTitle = $state('');
	type CoverPickerComponent =
		typeof import('$lib/features/library/components/CuratorCoverPickerModal.svelte').default;
	let coverPickerOpen = $state(false);
	let CoverPickerModal = $state<CoverPickerComponent | null>(null);

	async function openCoverPicker(): Promise<void> {
		if (!authStore.isTrusted || !album) return;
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

	function openAlbumGenreEditor(targetAlbumId: string, title?: string): void {
		if (!authStore.isAdmin || !targetAlbumId) return;
		genreEditorAlbumId = targetAlbumId;
		genreEditorAlbumTitle = title ?? album?.title ?? '';
		genreEditorOpen = true;
	}
	let removeDialogOpen = $state(false);
	let forgetDialogOpen = $state(false);

	const keepsOwnTags = $derived(
		editionStatusQuery.data?.album_id === editionAlbumId &&
			editionStatusQuery.data.keeps_own_tags === true
	);
	const canManageFiles = $derived(Boolean(authStore.isAdmin && hasFiles && !keepsOwnTags));

	function openSingleAlbumOrganize(targetAlbumId: string, title?: string): void {
		if (!authStore.isAdmin || !targetAlbumId) return;
		organizeFilesAlbumId = targetAlbumId;
		organizeFilesAlbumTitle = title ?? album?.title ?? '';
		organizeFilesOpen = true;
	}

	async function handleRefreshCover(): Promise<void> {
		if (!album) return;
		try {
			const result = await refreshCover.mutateAsync({
				localAlbumId: album.id,
				bustMbids: [album.release_group_mbid, album.release_mbid]
			});
			toastStore.show(albumCoverRefreshToast(result));
		} catch (e) {
			toastStore.fromError(e, 'Cover refresh failed.');
		}
	}

	// The hero's menu: Album organization's four actions and Remove for an
	// album with files, for admins, and the MusicBrainz contribution for a
	// curator on a local-only album.
	const menuItems = $derived.by(() => {
		const items: MenuItem[] = [];
		if (shareLink.can && album && hasFiles) {
			const shared = album;
			items.push({
				label: 'Share link',
				icon: Link,
				onclick: () => void shareLink.share('album', shared.id)
			});
		}
		if (placeMenu) items.push(...placeMenu.items());
		if (authStore.isTrusted && album && hasFiles) {
			items.push({
				label: 'Choose cover...',
				icon: ImageIcon,
				onclick: () => void openCoverPicker()
			});
		}
		if (authStore.isAdmin) {
			if (album && Boolean(album.release_mbid || album.release_group_mbid)) {
				items.push({
					label: refreshCover.isPending ? 'Refreshing cover...' : 'Refresh cover',
					icon: ImageIcon,
					disabled: refreshCover.isPending,
					onclick: () => void handleRefreshCover()
				});
			}
			if (canManageFiles && album) {
				items.push(
					{
						label: 'Organize this album...',
						icon: FolderCog,
						onclick: () => openSingleAlbumOrganize(album.id, album.title)
					},
					{
						label: 'Edit genres...',
						icon: Tags,
						onclick: () => openAlbumGenreEditor(album.id, album.title)
					}
				);
			}
			items.push(
				{ label: 'Split album...', icon: FolderTree, onclick: () => organization?.start('split') },
				{
					label: 'Merge with another local album...',
					icon: FolderTree,
					onclick: () => organization?.start('merge')
				},
				{ label: 'Move tracks...', icon: FolderTree, onclick: () => organization?.start('move') },
				{
					label: 'Reset manual grouping...',
					icon: FolderTree,
					onclick: () => organization?.start('reset')
				}
			);
			if (hasFiles) {
				items.push({
					label: 'Remove from server...',
					icon: Trash2,
					className: 'text-error',
					onclick: () => (removeDialogOpen = true)
				});
			} else if (canForget) {
				items.push({
					label: 'Forget album...',
					icon: Trash2,
					className: 'text-error',
					onclick: () => (forgetDialogOpen = true)
				});
			}
		}
		if (authStore.isTrusted && album?.identity_state === 'local_only') {
			items.push({
				label: album.contribution_id ? 'Contribution in progress' : 'Contribute to MusicBrainz',
				icon: FileUp,
				disabled: contributionMutation.isPending,
				onclick: openContribution
			});
		}
		return items;
	});

	function openContribution(): void {
		if (!album) return;
		if (album.contribution_id) {
			void goto(withBasePath(`/library/contributions/${album.contribution_id}`));
			return;
		}
		contributionMutation.mutate(album.id);
	}

	// The mutation's effects refresh the caches; go back to the library.
	async function handleRemoved(): Promise<void> {
		removeDialogOpen = false;
		toastStore.show({ message: 'Removed from Library', type: 'success' });
		await goto(withBasePath('/library'));
	}

	async function handleForgotten(): Promise<void> {
		forgetDialogOpen = false;
		toastStore.show({ message: 'Album forgotten', type: 'success' });
		await goto(liveCopies[0] ? libraryAlbumHref(liveCopies[0]) : withBasePath('/library'));
	}
</script>

<svelte:head><title>{album?.title ?? 'Album'} - DroppedNeedle</title></svelte:head>

{#snippet back()}
	<BackButton fallback="/library/albums" />
{/snippet}

<div class="w-full">
	<QueryBoundary query={albumQuery} what="this album">
		{#snippet loading()}
			<AlbumHeroSkeleton tracks />
		{/snippet}
		{#snippet failed(error, retry)}
			<div class="dn-album-page">
				{@render back()}
				<div class="mt-4">
					<ServiceErrorState {error} what="this album" onretry={retry} />
				</div>
			</div>
		{/snippet}
		{#snippet children(loadedAlbum)}
			<AlbumHero
				eyebrow={loadedAlbum.is_compilation ? 'Compilation' : 'Album'}
				title={loadedAlbum.title}
				{back}
			>
				{#snippet cover()}
					<AlbumImage
						albumId={loadedAlbum.id}
						coverVersion={loadedAlbum.cover_version ?? undefined}
						mbid={loadedAlbum.release_group_mbid ?? ''}
						available={loadedAlbum.cover_available}
						artMissing={loadedAlbum.art_missing}
						alt={`Album cover for ${loadedAlbum.title} by ${loadedAlbum.artist_name || 'Unknown album artist'}`}
						size="full"
						requestSize={500}
						priority
						rounded="none"
						className="aspect-square w-full"
					/>
				{/snippet}

				{#snippet meta()}
					<a
						href={artistHref(loadedAlbum.artist_mbid ?? loadedAlbum.artist_id)}
						class="font-bold hover:underline"
					>
						{loadedAlbum.artist_name || 'Unknown album artist'}
					</a>
					<span class="text-muted" aria-hidden="true">•</span>
					<span>{loadedAlbum.year ?? 'Year unknown'}</span>
					<span class="text-muted" aria-hidden="true">•</span>
					<span>
						{trackCountLabel(loadedAlbum.track_count, null, loadedAlbum.mine_track_count)}
					</span>
					{#if loadedAlbum.total_duration_seconds}
						<span class="text-muted" aria-hidden="true">•</span>
						<span>{formatTotalDurationSec(loadedAlbum.total_duration_seconds)}</span>
					{/if}
					{#if hasFiles && formatLabel && techReceiptParts.length === 0}
						<span class="text-muted" aria-hidden="true">•</span>
						<span>{formatLabel}</span>
					{/if}
					<span class="flex items-center">
						<RatingStars
							size="md"
							value={ratingOf(ratingsQuery.data, 'album', loadedAlbum.id)}
							label={loadedAlbum.title}
							onchange={(rating) => rate.mutate({ kind: 'album', itemId: loadedAlbum.id, rating })}
						/>
						<FavoriteHeart
							size="md"
							favorite={loadedAlbum.favorite ?? false}
							onchange={(favorited) =>
								heart.mutate({ kind: 'album', itemId: loadedAlbum.id, favorited })}
						/>
					</span>
				{/snippet}

				{#snippet details()}
					{#if genres.length > 0}
						<GenreLinks {genres} />
					{/if}
					<div class="flex flex-wrap items-center gap-2">
						{#if !hasFiles}<NoFilesBadge />{/if}
						<LocalIdentityBadge
							state={loadedAlbum.identity_state}
							releaseMbid={loadedAlbum.release_mbid}
							subject="album"
							showDescription
						/>
					</div>
					{#if techReceiptParts.length > 0 || albumIntegrityChip(loadedAlbum.integrity_status)}
						{@const integrityChip = albumIntegrityChip(loadedAlbum.integrity_status)}
						{@const hasMeasuredDr = tracks.some((t) => t.dr_score != null)}
						<div class="flex flex-wrap items-center gap-2">
							{#if techReceiptParts.length > 0}
								<p class="dn-tech-receipt" aria-label="Audio specifications">
									{#each techReceiptParts as segment, idx (segment)}
										{#if idx > 0}<span aria-hidden="true">&nbsp;·&nbsp;</span>{/if}<span>
											{segment}
										</span>
									{/each}
								</p>
							{/if}
							{#if loadedAlbum.dr_score != null}
								<StatusChip size="xs" tone={drBadgeTone(loadedAlbum.dr_score)}>
									DR{Math.round(loadedAlbum.dr_score)}
								</StatusChip>
							{/if}
							{#if integrityChip}
								<StatusChip size="xs" tone={integrityChip.tone}>{integrityChip.label}</StatusChip>
							{/if}
							{#if hasMeasuredDr}
								<Button
									variant="ghost"
									size="xs"
									icon={Copy}
									onclick={async () => {
										const text = buildDrLogText(loadedAlbum, tracks);
										const writeText = navigator.clipboard?.writeText;
										if (!writeText) {
											toastStore.show({
												message: 'Clipboard unavailable in this browser.',
												type: 'error'
											});
											return;
										}
										try {
											await writeText.call(navigator.clipboard, text);
											toastStore.show({
												message: 'Copied DR.txt log to clipboard.',
												type: 'success'
											});
										} catch (err) {
											toastStore.fromError(err, 'Could not copy DR.txt log.');
										}
									}}
								>
									Copy DR.txt
								</Button>
							{/if}
						</div>
					{/if}
					{#if hasFiles || editionSheet.open}
						<EditionPlate
							copies={hasFiles ? [loadedAlbum] : []}
							onorganizefiles={canManageFiles
								? (targetId) => openSingleAlbumOrganize(targetId, loadedAlbum.title)
								: undefined}
						/>
					{/if}
					<FoundOnDiscover mbid={loadedAlbum.release_group_mbid} />
				{/snippet}

				{#snippet actions()}
					{#if hasFiles}
						{#if playable}
							<Button
								variant="primary"
								icon={Play}
								class="min-w-28 [&_svg]:fill-current"
								disabled={!playing.length}
								onclick={() => play(false)}
							>
								Play
							</Button>
						{/if}
						<AlbumPlaceActions
							bind:this={placeMenu}
							albumId={loadedAlbum.id}
							title={loadedAlbum.title}
							artist={loadedAlbum.artist_name}
							place={loadedAlbum.place}
							part={loadedAlbum.mine_track_count != null}
							songsHere={loadedAlbum.release_group_mbid &&
							(loadedAlbum.expected_track_count ?? 0) > loadedAlbum.track_count
								? tracks.map((track) => track.id)
								: []}
						/>
						{#if loadedAlbum.place === 'yours'}
							<PlaceMark place="yours" long size="md" />
							<AlbumDownloadButton
								albumId={loadedAlbum.id}
								mbid={null}
								totalSizeBytes={loadedAlbum.total_size_bytes}
								trackCount={tracks.length}
								{downloadAllowed}
							/>
						{/if}
					{:else if canForget}
						<Button
							variant="danger-outline"
							icon={Trash2}
							onclick={() => (forgetDialogOpen = true)}
						>
							Forget album
						</Button>
					{/if}
					{#if menuItems.length > 0}
						<ContextMenu items={menuItems} trigger="button" label="More album actions" />
					{/if}
				{/snippet}
			</AlbumHero>

			<div class="dn-album-page space-y-8 pt-0">
				{#if showAutomaticUndoPlate}
					<section aria-label="Automatic match">
						<ReceiptStrip>
							<p class="font-mono text-xs font-semibold tracking-widest text-muted uppercase">
								MATCHED AUTOMATICALLY
							</p>
							<p class="text-sm text-base-content">
								DroppedNeedle matched this album automatically. Undo restores its earlier match
								without touching your audio files on disk.
							</p>
							{#snippet link()}
								<div class="flex flex-wrap items-center gap-2">
									<AsyncButton
										variant="outline"
										size="sm"
										class="max-sm:min-h-11"
										pending={undoAutomaticEdition.isPending}
										pendingLabel="Undoing..."
										onclick={handleUndoAutomaticEdition}
									>
										Undo match
									</AsyncButton>
									<Button
										variant="ghost"
										size="sm"
										class="max-sm:min-h-11"
										disabled={undoAutomaticEdition.isPending}
										onclick={dismissAutomaticUndo}
									>
										Keep
									</Button>
								</div>
							{/snippet}
						</ReceiptStrip>
					</section>
				{/if}

				{#if !hasFiles && liveCopies.length > 0}
					<EmptyCopyNote
						copies={liveCopies}
						canForget={loadedAlbum.can_forget}
						onforget={() => (forgetDialogOpen = true)}
					/>
				{/if}

				<section class="space-y-3" aria-labelledby="local-tracks-title">
					<h2 id="local-tracks-title" class="text-2xl text-base-content sm:text-3xl">Tracks</h2>
					<QueryBoundary query={tracksQuery} what="tracks" isEmpty={() => tracks.length === 0}>
						{#snippet loading()}
							<PaperPanel>
								<ul class="divide-y divide-paper-border">
									{#each Array(8) as _, index (index)}
										<li class="flex items-center gap-4 px-4 py-3">
											<div class="skeleton h-4 w-6"></div>
											<div class="skeleton h-4 flex-1"></div>
											<div class="skeleton h-4 w-12"></div>
										</li>
									{/each}
								</ul>
							</PaperPanel>
						{/snippet}
						{#snippet empty()}
							<Card class="text-center text-muted">
								<Disc3 class="mx-auto h-8 w-8 text-muted" aria-hidden="true" />
								<p>No playable tracks are attached to this album.</p>
							</Card>
						{/snippet}
						{#if editionNote}
							<p class="text-sm text-info">{editionNote}</p>
						{/if}
						{#if loadedAlbum.place === 'waiting'}
							<p class="text-sm text-muted">Plays once an admin approves it.</p>
						{/if}
						<PaperPanel>
							{#snippet head()}
								{#if playable}
									<AlbumSourceBar
										sourceLabel="Local Files"
										sourceColor="var(--color-accent)"
										trackCount={playing.length}
										totalTracks={tracks.length}
										extraBadge={formatLabel}
										onPlayAll={() => play(false)}
										onShuffle={() => play(true)}
									>
										{#snippet icon()}
											<LocalFilesIcon class="h-5 w-5" />
										{/snippet}
									</AlbumSourceBar>
								{/if}
								<TrackPopularityLegend tiers={popularity.legend} />
							{/snippet}
							<LocalAlbumTrackList
								{tracks}
								popularRecordings={popularity.tiers}
								framed={false}
								{playable}
								notes={fileNotes}
								onAddSong={loadedAlbum.place === 'yours'
									? (trackId) => songPlace?.add(trackId)
									: undefined}
								getTrackMenuItems={getLocalTrackMenuItems}
								trackRatings={ratingsQuery.data?.tracks}
								onRateTrack={(trackId, rating) =>
									rate.mutate({ kind: 'track', itemId: trackId, rating })}
								onFavoriteTrack={(trackId, favorited) =>
									heart.mutate({ kind: 'track', itemId: trackId, favorited })}
							/>
						</PaperPanel>
					</QueryBoundary>
				</section>

				{#if authStore.isAdmin}
					<ManagementHoldSection album={loadedAlbum} />
				{/if}

				{#if authStore.isTrusted}
					<LazySection>
						<RecycledRemovals
							albumId={loadedAlbum.id}
							releaseGroupMbid={loadedAlbum.release_group_mbid}
						/>
					</LazySection>
				{/if}

				{#if authStore.isAdmin}
					<LazySection>
						<AlbumRetagPairs {albumId} />
					</LazySection>
				{/if}

				{#if integrations.current.sound_analysis}
					<LazySection key={loadedAlbum.id}>
						<SimilarAlbumsByEar albumId={loadedAlbum.id} />
					</LazySection>
				{/if}

				<LazySection>
					<AlbumHistory {albumId} />
				</LazySection>
			</div>

			{#if authStore.isTrusted && CoverPickerModal && coverPickerOpen}
				<CoverPickerModal
					bind:open={coverPickerOpen}
					albumId={loadedAlbum.id}
					albumTitle={loadedAlbum.title}
					artistName={loadedAlbum.artist_name || 'Unknown album artist'}
					releaseGroupMbid={loadedAlbum.release_group_mbid ?? null}
					releaseMbid={loadedAlbum.release_mbid ?? null}
					coverVersion={loadedAlbum.cover_version ?? undefined}
					onorganizefiles={canManageFiles
						? () => {
								coverPickerOpen = false;
								openSingleAlbumOrganize(loadedAlbum.id, loadedAlbum.title);
							}
						: undefined}
				/>
			{/if}
			{#if authStore.isAdmin}
				<AlbumGroupingDialog bind:this={organization} album={loadedAlbum} {tracks} />
				{#if organizeFilesAlbumId}
					<SingleAlbumOrganizeModal
						bind:open={organizeFilesOpen}
						albumId={organizeFilesAlbumId}
						albumTitle={organizeFilesAlbumTitle}
						hasMusicBrainzLink={Boolean(loadedAlbum.release_mbid || loadedAlbum.release_group_mbid)}
						releaseGroupMbid={loadedAlbum.release_group_mbid ?? null}
					/>
				{/if}
				{#if genreEditorAlbumId}
					<AlbumGenreEditorModal
						bind:open={genreEditorOpen}
						albumId={genreEditorAlbumId}
						albumTitle={genreEditorAlbumTitle}
					/>
				{/if}
			{/if}
			{#if removeDialogOpen}
				<DeleteAlbumModal
					albumTitle={loadedAlbum.title}
					artistName={loadedAlbum.artist_name}
					musicbrainzId={loadedAlbum.id}
					ondeleted={handleRemoved}
					onclose={() => (removeDialogOpen = false)}
				/>
			{/if}
			{#if forgetDialogOpen}
				<ForgetAlbumModal
					albumId={loadedAlbum.id}
					albumTitle={loadedAlbum.title}
					artistName={loadedAlbum.artist_name}
					expectedRevision={loadedAlbum.row_revision}
					expectedListingRevision={loadedAlbum.listing_revision}
					hasLiveCopy={liveCopies.length > 0}
					onforgotten={handleForgotten}
					onclose={() => (forgetDialogOpen = false)}
				/>
			{/if}
			<SongPlaceActions
				bind:this={songPlace}
				album={{ id: loadedAlbum.id, title: loadedAlbum.title, songs: tracks }}
			/>
			<ShareLinkModal link={shareLink} />
			{#if copiesTrackId}
				<TrackCopiesDialog trackId={copiesTrackId} onclose={() => (copiesTrackId = '')} />
			{/if}
			{#if authStore.isAdmin && tagEditorTrack}
				{#key tagEditorTrack.id}
					<TagEditor
						track={tagEditorTrack}
						albumTrackCount={loadedAlbum.track_count}
						bind:open={tagEditorOpen}
					/>
				{/key}
			{/if}
		{/snippet}
	</QueryBoundary>
</div>

<style>
	.dn-tech-receipt {
		display: inline-flex;
		flex-wrap: wrap;
		align-items: center;
		max-width: 100%;
		padding: 0.25rem 0.625rem;
		border: 1px solid var(--dn-edge);
		border-radius: var(--radius-field);
		background-color: var(--color-base-200);
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-variant-numeric: tabular-nums;
		letter-spacing: 0.04em;
		color: var(--dn-muted);
	}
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
