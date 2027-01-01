<script lang="ts">
	import type { AlbumBasicInfo, AlbumTracksInfo } from '$lib/features/album/queries/types';
	import type { DownloadTask, HeldFile } from '$lib/features/downloads/queries/types';
	import type { AlbumView } from '$lib/features/library/queries/types';
	import type { RequestItem } from '$lib/features/requests/queries/types';
	import { createDispatchScheduledRequestMutation } from '$lib/features/requests/queries/RequestMutations.svelte';
	import {
		formatScheduledShort,
		isFutureReleaseDate
	} from '$lib/features/following/state/releaseDate';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import AlbumDownloadStatus from '$lib/features/downloads/components/AlbumDownloadStatus.svelte';
	import { formatTotalDuration, isValidMbid } from '$lib/utils/formatting';
	import type { Snippet } from 'svelte';
	import {
		CalendarClock,
		Check,
		Clock,
		Copy,
		Disc3,
		FolderCog,
		FolderSync,
		FolderTree,
		Image as ImageIcon,
		Link,
		Play,
		Plus,
		Radio,
		RefreshCw,
		Search,
		Square,
		Tags,
		Trash2,
		TrendingUp,
		TriangleAlert
	} from 'lucide-svelte';
	import { startRadio } from '$lib/features/player/playback/launchRadio';
	import {
		albumCoverRefreshToast,
		createRefreshAlbumCoverMutation,
		createRescanAlbumMutation
	} from '$lib/features/library/queries/LibraryMutations.svelte';
	import { createRequestUpgradeAlbumMutation } from '$lib/features/downloads/queries/UpgradeQueries.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { deckSampler } from '$lib/features/discover/state/deckSampler.svelte';
	import FoundOnDiscover from '$lib/features/discover/components/FoundOnDiscover.svelte';
	import GenreLinks from '$lib/features/genre/components/GenreLinks.svelte';
	import EditionPlate from '$lib/features/library/components/edition/EditionPlate.svelte';
	import NoFilesBadge from '$lib/features/library/components/NoFilesBadge.svelte';
	import {
		editionSheet,
		type EditionRequestPick
	} from '$lib/features/library/components/edition/editionSheetState.svelte';
	import AlbumDownloadButton from './AlbumDownloadButton.svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import ContextMenu, { type MenuItem } from '$lib/ui/ContextMenu.svelte';
	import RatingStars from '$lib/ui/RatingStars.svelte';
	import ReceiptStrip from '$lib/ui/ReceiptStrip.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import AlbumHero, { type AlbumFact } from './AlbumHero.svelte';
	import FavoriteHeart from '$lib/features/library/components/FavoriteHeart.svelte';
	import { getUnlinkedCopiesQuery } from '../queries/AlbumQueries.svelte';
	import UnlinkedCopyNote from './UnlinkedCopyNote.svelte';
	import AlbumPlaceActions from './AlbumPlaceActions.svelte';
	import PlaceMark from './PlaceMark.svelte';
	import { notMine } from '$lib/features/library/state/place';
	import { albumIntegrityChip } from '$lib/features/library/components/audioHealthBadges';
	import type { components } from '$lib/api/v3/openapi';
	import { trackCountLabel } from '$lib/utils/trackCount';

	interface Props {
		album: AlbumBasicInfo;
		tracksInfo: AlbumTracksInfo | null;
		loadingTracks: boolean;
		inLibrary: boolean;
		isRequested: boolean;
		/** Active request row for this album, when requested by the caller (or visible to admin). */
		liveRequest?: RequestItem | null;
		requesting: boolean;
		refreshing: boolean;
		headerDownloadTask: DownloadTask | null;
		heldFiles?: HeldFile[];
		downloadClientConfigured: boolean;

		libraryInLibrary?: boolean;
		/** Whether the library status answered; the unlinked copies wait for it. */
		libraryStatusKnown?: boolean;
		libraryTrackCount?: number;
		mbTrackCount?: number;
		libraryBelowCutoff?: boolean;
		/** The current edition's tracks a file sits on, out of all of them, once its plan is read. */
		editionCounts?: { kept: number; total: number } | null;
		releaseGroupMbid?: string;
		/** Local id of the active copy, used for per-copy rescan and organization actions. */
		localAlbumId?: string;
		/** Local cover artwork version for cache-busting `?v=` on the hero image. */
		coverVersion?: number;
		/** Where the active copy stands in the caller's library, once its status is read. */
		place?: components['schemas']['LibraryPlace'];
		/** The open copy's songs, by local track id, when it is short of its edition. */
		songsHere?: string[];
		localCopies?: AlbumView[];
		/** True when the open local copy has zero files, even when `localCopies` is filtered empty. */
		noLocalFiles?: boolean;
		/** Offered in the `...` menu after Start radio: a share link to the open local copy. */
		onshare?: () => void;
		/** Offered to curators/admins in the `...` menu on a live local copy to pick cover art. */
		onchoosecover?: () => void;
		/** Offered to admins in the `...` menu on an empty, forgettable local copy. */
		onforget?: () => void;
		/** Offered to admins in the `...` menu when a live local copy is open. */
		onorganize?: (action: 'split' | 'merge' | 'move' | 'reset') => void;
		/** Offered to admins in the `...` menu and Edition sheet to organize files & tags. */
		onmanagefiles?: (albumId?: string) => void;
		/** Offered to admins in the `...` menu to open the assisted album genre editor. */
		oneditgenres?: (albumId?: string) => void;
		/** Fired when an immediate join in the edition sheet switches to a surviving copy. */
		oncopychange?: (survivorAlbumId: string) => void;
		/** The edition a request gets, for a curator on an album the library does not hold. */
		editionPick?: EditionRequestPick | null;
		downloadAllowed?: boolean;
		/** The caller's rating of the local album, 0 when not rated. */
		rating?: number;
		/** Rate the local album, or clear it with 0. The stars show only with this. */
		onrate?: (rating: number) => void;
		/** Whether the caller favorited the local album. */
		favorite?: boolean;
		/** Heart or unheart the local album. The heart shows beside the stars. */
		onfavorite?: (favorite: boolean) => void;
		/** Plays the album from its first source with tracks; no Play without it. */
		onplay?: () => void;
		/** Whether the album is on the caller's Later pile. */
		later?: boolean;
		/** Put the album on the Later pile or take it off. The button shows only with this, on an album the library does not hold. */
		onlater?: (later: boolean) => void;
		/** A change to the Later pile is on its way. */
		laterPending?: boolean;
		/** The formats the files are in, e.g. "FLAC". */
		formats?: string | null;
		/** The genres its files are tagged with. */
		genres?: string[];
		/** Probed audio spec segments (format, bit depth / sample rate, LUFS, DR) for local copies. */
		techReceiptParts?: string[];
		/** Compact album mastering integrity status (`corrupt | suspect | padded | verified`). */
		integrityStatus?: components['schemas']['AlbumIntegrityStatus'] | null;
		/** Optional callback to copy a formatted DR.txt log to clipboard. */
		oncopydrlog?: () => void;
		/** Admin-only torn-paper revert strip for an automatic scan edition match. */
		automaticUndo?: {
			pending?: boolean;
			onundo: () => void;
			ondismiss: () => void;
		} | null;
		back?: Snippet;
		onrequest: () => void;
		ondelete: () => void;
		onrefresh: () => void;
		onartistclick: () => void;
	}

	let {
		album,
		tracksInfo,
		loadingTracks,
		inLibrary,
		isRequested,
		liveRequest = null,
		requesting,
		refreshing,
		headerDownloadTask,
		heldFiles = [],
		downloadClientConfigured,
		libraryInLibrary = false,
		libraryStatusKnown = false,
		libraryTrackCount = 0,
		mbTrackCount = 0,
		libraryBelowCutoff = false,
		editionCounts = null,
		releaseGroupMbid = '',
		localAlbumId = '',
		coverVersion = undefined,
		place,
		songsHere = [],
		localCopies = [],
		noLocalFiles = false,
		onshare,
		onchoosecover,
		onforget,
		onorganize,
		onmanagefiles,
		oneditgenres,
		oncopychange,
		editionPick = null,
		downloadAllowed = true,
		rating = 0,
		onrate,
		favorite = false,
		onfavorite,
		onplay,
		later = false,
		onlater,
		laterPending = false,
		formats = null,
		genres = [],
		techReceiptParts = [],
		integrityStatus = null,
		oncopydrlog,
		automaticUndo = null,
		back,
		onrequest,
		ondelete,
		onrefresh,
		onartistclick
	}: Props = $props();

	const headerSampling = $derived(
		deckSampler.activeKey === album?.musicbrainz_id && deckSampler.status !== 'idle'
	);
	const integrityChip = $derived(albumIntegrityChip(integrityStatus));

	function toggleHeaderSample() {
		if (headerSampling) {
			deckSampler.stop();
			return;
		}
		deckSampler.start(album.musicbrainz_id, album.artist_name, album.title, {
			albumMbid: album.musicbrainz_id,
			artistMbid: album.artist_id,
			coverUrl: album.cover_url
		});
	}

	const rescan = createRescanAlbumMutation();
	const refreshCover = createRefreshAlbumCoverMutation();
	const dispatchNow = createDispatchScheduledRequestMutation();
	// With the edition's plan read, "In Library" counts the edition's tracks a
	// file sits on: a file that sits on none reads "Unmatched files", never
	// owned. Before the plan is there, held files are counted.
	const libraryComplete = $derived(
		editionCounts
			? libraryInLibrary && editionCounts.kept >= editionCounts.total
			: libraryInLibrary && mbTrackCount > 0 && libraryTrackCount >= mbTrackCount
	);
	const libraryUnmatchedOnly = $derived(
		!!editionCounts && libraryInLibrary && libraryTrackCount > 0 && editionCounts.kept === 0
	);

	async function handleRescan() {
		try {
			await rescan.mutateAsync(localAlbumId || releaseGroupMbid);
			toastStore.show({ message: 'Rescan started.', type: 'success' });
		} catch (e) {
			toastStore.fromError(e, 'Rescan failed');
		}
	}

	async function handleRefreshCover() {
		try {
			const result = await refreshCover.mutateAsync({
				localAlbumId: localAlbumId || undefined,
				releaseGroupMbid: releaseGroupMbid || album.musicbrainz_id
			});
			toastStore.show(albumCoverRefreshToast(result));
		} catch (e) {
			toastStore.fromError(e, 'Cover refresh failed.');
		}
	}

	// Album quality upgrade (admin/trusted): fetch a
	// better copy of everything below the cutoff; replace is strictly-better-only.
	const upgrade = createRequestUpgradeAlbumMutation();
	let upgradeQueued = $state(false);
	async function handleUpgrade() {
		try {
			const result = await upgrade.mutateAsync({
				release_group_mbid: releaseGroupMbid || album.musicbrainz_id,
				artist_name: album.artist_name,
				album_title: album.title,
				year: album.year,
				artist_mbid: album.artist_id
			});
			if (result.status === 'queued') {
				upgradeQueued = true;
				toastStore.show({ message: 'Looking for a better copy of this album.', type: 'success' });
			} else {
				toastStore.show({ message: 'Already at or above the cutoff.', type: 'info' });
			}
		} catch (e) {
			toastStore.fromError(e, 'Upgrade failed');
		}
	}

	// SvelteKit reuses this component instance across album navigations, so the
	// per-album "queued" button state must reset when the album changes
	$effect(() => {
		void (releaseGroupMbid || album.musicbrainz_id);
		upgradeQueued = false;
	});

	// The edition plate shows for owned copies, while its sheet is open, or for
	// trusted users on unowned albums (showing "Any edition" lazily until pinned).
	const requestPick = $derived(authStore.isTrusted ? editionPick : null);
	const showPlate = $derived(localCopies.length > 0 || editionSheet.open || !!requestPick);

	const owned = $derived(inLibrary || libraryInLibrary);
	const isUpcoming = $derived(!owned && isFutureReleaseDate(album.release_date));
	const scheduledDate = $derived(liveRequest?.scheduled_for ?? null);
	const canDispatchNow = $derived(
		Boolean(
			scheduledDate &&
			liveRequest?.status === 'queued' &&
			(authStore.isAdmin || liveRequest.user_id === authStore.user?.id)
		)
	);
	// A copy of this name with no MusicBrainz match may be this album: point
	// at it before anyone fetches another.
	const unlinkedQuery = getUnlinkedCopiesQuery(() =>
		owned || !libraryStatusKnown ? null : { title: album.title, artist: album.artist_name }
	);
	const unlinkedCopies = $derived(
		owned || !libraryStatusKnown ? [] : (unlinkedQuery.data?.copies ?? [])
	);
	const canRemove = $derived(authStore.isAdmin && (owned || isRequested));
	// Held by the server but not in the caller's library: the place actions
	// stand where In Library would. Until the copy's status names it, the
	// release group's own place says which.
	const shownPlace = $derived(place ?? album.place);
	const otherPlace = $derived(owned && notMine(shownPlace));
	// The copy the place actions act on: the open one, else the one the header names.
	const placeAlbumId = $derived(localAlbumId || album.local_album_id || '');
	const activeCopy = $derived(
		localCopies.find((copy) => copy.id === placeAlbumId) ?? localCopies[0]
	);
	// How many songs of the open copy are theirs, when that is not all.
	const mineTrackCount = $derived(activeCopy?.mine_track_count);
	let placeMenu = $state<{ items: () => MenuItem[] } | null>(null);

	const facts = $derived.by(() => {
		const list: AlbumFact[] = [];
		if (tracksInfo?.labels?.length) {
			const unique = [...new Map(tracksInfo.labels.map((label) => [label.id, label])).values()];
			list.push({
				label: 'Label',
				value: unique.map((label) => label.name).join(' / '),
				links: unique.map((label) => ({ text: label.name, href: `/labels/${label.id}` }))
			});
		} else if (tracksInfo?.label) list.push({ label: 'Label', value: tracksInfo.label });
		if (tracksInfo?.country) list.push({ label: 'Country', value: tracksInfo.country });
		if (album.release_date) list.push({ label: 'Released', value: album.release_date });
		if (tracksInfo?.barcode) list.push({ label: 'Barcode', value: tracksInfo.barcode });
		return list;
	});

	const menuItems = $derived.by(() => {
		const items: MenuItem[] = [];
		if (album.musicbrainz_id) {
			items.push({
				label: 'Start radio',
				icon: Radio,
				onclick: () => void startRadio({ seed_type: 'album', seed_id: album.musicbrainz_id })
			});
		}
		if (onshare) {
			items.push({ label: 'Share link', icon: Link, onclick: onshare });
		}
		if (inLibrary || isRequested) {
			items.push({
				label: refreshing ? 'Refreshing...' : 'Refresh album status',
				icon: RefreshCw,
				disabled: refreshing,
				onclick: onrefresh
			});
		}
		if (onchoosecover) {
			items.push({
				label: 'Choose cover...',
				icon: ImageIcon,
				onclick: onchoosecover
			});
		}
		if (authStore.isAdmin && isValidMbid(releaseGroupMbid || album.musicbrainz_id)) {
			items.push({
				label: refreshCover.isPending ? 'Refreshing cover...' : 'Refresh cover',
				icon: ImageIcon,
				disabled: refreshCover.isPending,
				onclick: () => void handleRefreshCover()
			});
		}
		if (libraryInLibrary && authStore.isAdmin) {
			items.push({
				label: rescan.isPending ? 'Rescanning...' : 'Rescan',
				icon: FolderSync,
				disabled: rescan.isPending,
				onclick: () => void handleRescan()
			});
			if (onmanagefiles) {
				items.push({
					label: 'Organize this album...',
					icon: FolderCog,
					onclick: () => onmanagefiles()
				});
			}
			if (oneditgenres) {
				items.push({
					label: 'Edit genres...',
					icon: Tags,
					onclick: () => oneditgenres()
				});
			}
			if (onorganize) {
				items.push(
					{
						label: 'Merge with another album...',
						icon: FolderTree,
						onclick: () => onorganize('merge')
					},
					{
						label: 'Split album...',
						icon: FolderTree,
						onclick: () => onorganize('split')
					},
					{
						label: 'Move tracks...',
						icon: FolderTree,
						onclick: () => onorganize('move')
					},
					{
						label: 'Reset manual grouping...',
						icon: FolderTree,
						onclick: () => onorganize('reset')
					}
				);
			}
		}
		if (libraryInLibrary && authStore.isTrusted && libraryBelowCutoff && downloadClientConfigured) {
			items.push({
				label: upgradeQueued ? 'Upgrade queued' : 'Upgrade quality',
				icon: TrendingUp,
				disabled: upgrade.isPending || upgradeQueued,
				onclick: () => void handleUpgrade()
			});
		}
		if (placeMenu) items.push(...placeMenu.items());
		if (canRemove) {
			items.push({
				label: 'Remove from server...',
				icon: Trash2,
				className: 'text-error',
				onclick: ondelete
			});
		}
		if (onforget) {
			items.push({
				label: 'Forget album...',
				icon: Trash2,
				className: 'text-error',
				onclick: onforget
			});
		}
		return items;
	});
</script>

<AlbumHero
	eyebrow={album.type || 'Album'}
	title={album.title}
	note={album.disambiguation}
	{facts}
	{back}
>
	{#snippet cover()}
		<AlbumImage
			albumId={placeAlbumId || activeCopy?.id}
			{coverVersion}
			mbid={album.musicbrainz_id}
			customUrl={album.cover_url}
			remoteUrl={album.album_thumb_url ?? null}
			alt={`Album cover for ${album.title} by ${album.artist_name}`}
			size="full"
			requestSize={500}
			priority
			rounded="none"
			className="aspect-square w-full"
		/>
	{/snippet}

	{#snippet meta()}
		<button type="button" onclick={onartistclick} class="font-bold hover:underline">
			{album.artist_name}
		</button>
		{#if album.year}
			<span class="text-muted" aria-hidden="true">•</span>
			<span title="First released">{album.year}</span>
		{/if}
		{#if tracksInfo && tracksInfo.total_tracks > 0}
			<span class="text-muted" aria-hidden="true">•</span>
			<span>{tracksInfo.total_tracks} {tracksInfo.total_tracks === 1 ? 'track' : 'tracks'}</span>
		{:else if loadingTracks}
			<span class="text-muted" aria-hidden="true">•</span>
			<span class="skeleton inline-block h-4 w-16"></span>
		{/if}
		{#if tracksInfo?.total_length}
			<span class="text-muted" aria-hidden="true">•</span>
			<span>{formatTotalDuration(tracksInfo.total_length)}</span>
		{/if}
		{#if formats && techReceiptParts.length === 0}
			<span class="text-muted" aria-hidden="true">•</span>
			<span>{formats}</span>
		{/if}
		{#if onrate}
			<span class="flex items-center">
				<RatingStars size="md" value={rating} label={album.title} onchange={onrate} />
				{#if onfavorite}
					<FavoriteHeart size="md" {favorite} onchange={onfavorite} />
				{/if}
			</span>
		{/if}
	{/snippet}

	{#snippet details()}
		{#if genres.length > 0}
			<GenreLinks {genres} />
		{/if}
		{#if noLocalFiles || (localCopies.length > 0 && localCopies.every((copy) => copy.track_count === 0))}
			<NoFilesBadge />
		{/if}
		{#if techReceiptParts.length > 0 || integrityChip}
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
				{#if integrityChip}
					<StatusChip size="xs" tone={integrityChip.tone}>{integrityChip.label}</StatusChip>
				{/if}
				{#if oncopydrlog}
					<Button variant="ghost" size="xs" icon={Copy} onclick={oncopydrlog}>Copy DR.txt</Button>
				{/if}
			</div>
		{/if}
		{#if showPlate}
			<EditionPlate
				copies={localCopies}
				groupMbid={releaseGroupMbid || album.musicbrainz_id}
				request={requestPick ?? undefined}
				{oncopychange}
				onmerge={onorganize && localCopies.length > 1 ? () => onorganize('merge') : undefined}
				onorganizefiles={onmanagefiles ? (targetId) => onmanagefiles(targetId) : undefined}
			/>
		{/if}
		{#if unlinkedCopies.length > 0}
			<UnlinkedCopyNote copies={unlinkedCopies} />
		{/if}
		<FoundOnDiscover mbid={releaseGroupMbid || album.musicbrainz_id} />
	{/snippet}

	{#snippet actions()}
		{#if onplay}
			<Button variant="primary" icon={Play} class="min-w-28 [&_svg]:fill-current" onclick={onplay}>
				Play
			</Button>
		{/if}
		{#if otherPlace && placeAlbumId}
			<AlbumPlaceActions
				bind:this={placeMenu}
				albumId={placeAlbumId}
				title={album.title}
				artist={album.artist_name}
				place={shownPlace}
				{songsHere}
			/>
		{:else if otherPlace}
			<PlaceMark place={shownPlace} long size="md" />
		{:else if owned}
			{#if placeAlbumId}
				<AlbumPlaceActions
					bind:this={placeMenu}
					albumId={placeAlbumId}
					title={album.title}
					artist={album.artist_name}
					place="yours"
					part={mineTrackCount != null}
					{songsHere}
				/>
			{/if}
			{#if libraryUnmatchedOnly}
				<StatusChip tone="error" size="md" icon={TriangleAlert}>Unmatched files only</StatusChip>
			{:else if mineTrackCount != null && activeCopy}
				<StatusChip tone="action" size="md" icon={Check}>
					In your library<span aria-hidden="true">&nbsp;·&nbsp;</span>{trackCountLabel(
						activeCopy.track_count,
						null,
						mineTrackCount
					)}
				</StatusChip>
			{:else if libraryComplete || !editionCounts}
				<StatusChip tone="action" size="md" icon={Check}>In your library</StatusChip>
			{:else}
				<StatusChip tone="warning" size="md" icon={Check}>
					In your library<span aria-hidden="true">
						&nbsp;·&nbsp;
					</span>{editionCounts.kept}/{editionCounts.total}
				</StatusChip>
			{/if}
			<AlbumDownloadButton
				albumId={activeCopy?.id || null}
				mbid={activeCopy?.id ? null : releaseGroupMbid || album.musicbrainz_id || null}
				totalSizeBytes={activeCopy?.total_size_bytes ?? null}
				trackCount={libraryTrackCount}
				{downloadAllowed}
			/>
		{:else if isRequested}
			{#if !headerDownloadTask}
				{#if scheduledDate && liveRequest?.status === 'awaiting_approval'}
					<StatusChip tone="warning" size="md" icon={Clock}>
						<span class="min-w-0">
							Awaiting approval<span aria-hidden="true">&nbsp;·&nbsp;</span>{formatScheduledShort(
								scheduledDate
							)}
						</span>
					</StatusChip>
				{:else if scheduledDate}
					<StatusChip tone="info" size="md" icon={CalendarClock}>
						Scheduled for {formatScheduledShort(scheduledDate)}
					</StatusChip>
					{#if canDispatchNow}
						<Button
							variant="outline"
							size="md"
							icon={Search}
							loading={dispatchNow.isPending}
							disabled={dispatchNow.isPending}
							onclick={() => dispatchNow.mutate(album.musicbrainz_id)}
						>
							Search now anyway
						</Button>
					{/if}
				{:else}
					<StatusChip tone="warning" size="md" icon={Clock}>Requested</StatusChip>
				{/if}
			{/if}
		{:else}
			<Button
				variant={onplay || unlinkedCopies.length > 0 ? 'outline' : 'primary'}
				size="md"
				icon={isUpcoming ? CalendarClock : Plus}
				loading={requesting}
				class={onplay || unlinkedCopies.length > 0 ? undefined : 'max-sm:w-full'}
				onclick={() => onrequest()}
			>
				{requesting ? 'Requesting...' : isUpcoming ? 'Pre-request' : 'Add to Library'}
			</Button>
		{/if}
		{#if !inLibrary}
			<Button
				variant="outline"
				size="md"
				active={headerSampling}
				onclick={toggleHeaderSample}
				title="Hear 30-second samples of this album before you grab it"
			>
				{#if headerSampling && deckSampler.status === 'loading'}
					<span class="loading loading-spinner loading-sm"></span>
				{:else if headerSampling}
					<Square class="size-4" fill="currentColor" />
				{:else}
					<Disc3 class="size-4" />
				{/if}
				{headerSampling ? 'Stop sample' : 'Sample'}
			</Button>
		{/if}
		{#if onlater && !owned}
			<Button
				variant="outline"
				size="md"
				icon={later ? Check : Clock}
				active={later}
				aria-pressed={later}
				disabled={laterPending}
				title={later ? 'Take it off your Later pile' : 'Keep it on your Later pile for another day'}
				onclick={() => onlater(!later)}
			>
				{later ? 'On Later pile' : 'Later'}
			</Button>
		{/if}
		{#if menuItems.length > 0}
			<ContextMenu items={menuItems} trigger="button" label="More album actions" />
		{/if}
	{/snippet}

	{#snippet status()}
		{#if headerDownloadTask}
			<AlbumDownloadStatus task={headerDownloadTask} {heldFiles} />
		{/if}
	{/snippet}
</AlbumHero>

{#if automaticUndo}
	<div class="dn-album-header-strip">
		<section aria-label="Automatic match">
			<ReceiptStrip>
				<p class="font-mono text-xs font-semibold tracking-widest text-muted uppercase">
					MATCHED AUTOMATICALLY
				</p>
				<p class="text-sm text-base-content">
					DroppedNeedle matched this album automatically. Undo restores its earlier match without
					touching your audio files on disk.
				</p>
				{#snippet link()}
					<div class="flex flex-wrap items-center gap-2">
						<AsyncButton
							variant="outline"
							size="sm"
							class="min-h-11 sm:min-h-8"
							pending={Boolean(automaticUndo.pending)}
							pendingLabel="Undoing..."
							onclick={automaticUndo.onundo}
						>
							Undo match
						</AsyncButton>
						<Button
							variant="ghost"
							size="sm"
							class="min-h-11 sm:min-h-8"
							disabled={Boolean(automaticUndo.pending)}
							onclick={automaticUndo.ondismiss}
						>
							Keep
						</Button>
					</div>
				{/snippet}
			</ReceiptStrip>
		</section>
	</div>
{/if}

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
	.dn-album-header-strip {
		width: 100%;
		max-width: 80rem;
		margin: 0 auto;
		padding: 0 1rem 2rem;
	}
	@media (min-width: 768px) {
		.dn-album-header-strip {
			padding-inline: 1.5rem;
		}
	}
	@media (min-width: 1024px) {
		.dn-album-header-strip {
			padding-inline: 2rem;
		}
	}
</style>
