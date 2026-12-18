<script lang="ts">
	import { Bell, Clock, Download, Disc3, Check, LoaderCircle, Library } from 'lucide-svelte';
	import {
		discographyDownloadStore,
		type DiscographyRelease
	} from '$lib/features/downloads/state/discographyDownload.svelte';
	import { placeOf } from '$lib/features/library/state/place';
	import { batchDownloadStore } from '$lib/features/downloads/state/batchDownloadStatus.svelte';
	import {
		createRequestBatchMutation,
		type BatchAlbumItem
	} from '$lib/features/downloads/queries/DownloadMutations.svelte';
	import { getFollowStatusQuery } from '$lib/features/following/queries/FollowQueries.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';

	// The server has no Broadcast or Other section: it lists those primary
	// types under Albums, so the modal treats them as album-like.
	const ALBUM_LIKE_TYPES = ['Album', 'Broadcast', 'Other'];
	const isAlbumLike = (type: string | null | undefined) =>
		type == null || ALBUM_LIKE_TYPES.includes(type);

	let submitting = $state(false);
	let submitProgress = $state<{ done: number; total: number } | null>(null);
	let includeAlbums = $state(true);
	let includeEPs = $state(true);
	let includeSingles = $state(true);
	let followArtist = $state(false);
	let autoDownload = $state(false);

	const batchRequest = createRequestBatchMutation();
	const followStatusQuery = getFollowStatusQuery(
		() => discographyDownloadStore.artistId,
		() => discographyDownloadStore.open && !!discographyDownloadStore.artistId
	);

	const followStatusLoading = $derived(
		!!discographyDownloadStore.artistId && followStatusQuery.isPending
	);
	const alreadyFollowing = $derived(followStatusQuery.data?.followed ?? false);
	const alreadyAutoDownload = $derived(
		alreadyFollowing && (followStatusQuery.data?.auto_download ?? false)
	);
	const autoDownloadPending = $derived(
		alreadyAutoDownload && followStatusQuery.data?.auto_download_state === 'pending'
	);
	const autoDownloadDeclined = $derived(
		alreadyFollowing &&
			!alreadyAutoDownload &&
			(followStatusQuery.data?.auto_download_state === 'rejected' ||
				followStatusQuery.data?.auto_download_state === 'revoked')
	);

	$effect(() => {
		if (discographyDownloadStore.open) {
			void discographyDownloadStore.openSeq;
			const kind = discographyDownloadStore.initialKind;
			includeAlbums = !kind || kind === 'Album';
			includeEPs = !kind || kind === 'EP';
			includeSingles = !kind || kind === 'Single';
			followArtist = false;
			autoDownload = false;
			submitting = false;
			submitProgress = null;
		}
	});

	let filteredReleases = $derived.by(() => {
		const types = new Set<string>(); // eslint-disable-line svelte/prefer-svelte-reactivity
		if (includeAlbums) ALBUM_LIKE_TYPES.forEach((type) => types.add(type));
		if (includeEPs) types.add('EP');
		if (includeSingles) types.add('Single');
		// What the caller lacks: an album only on the server joins their library.
		return discographyDownloadStore.releases.filter(
			(r) => types.has(r.type ?? 'Album') && !mine(r) && !r.requested
		);
	});

	function mine(release: DiscographyRelease): boolean {
		const place = placeOf(release);
		return place === 'yours' || place === 'waiting';
	}

	let inLibraryCount = $derived(discographyDownloadStore.releases.filter(mine).length);
	let requestedCount = $derived(
		discographyDownloadStore.releases.filter((r) => r.requested && !r.in_library).length
	);
	let totalReleases = $derived(discographyDownloadStore.releases.length);

	let albumCount = $derived(
		discographyDownloadStore.releases.filter((r) => isAlbumLike(r.type)).length
	);
	let epCount = $derived(discographyDownloadStore.releases.filter((r) => r.type === 'EP').length);
	let singleCount = $derived(
		discographyDownloadStore.releases.filter((r) => r.type === 'Single').length
	);

	function handleClose() {
		discographyDownloadStore.close();
	}

	async function handleDownload() {
		if (filteredReleases.length === 0) return;
		const artistName = discographyDownloadStore.artistName;
		const artistId = discographyDownloadStore.artistId;
		const initiatingUserId = authStore.user?.id;
		submitting = true;

		const items: BatchAlbumItem[] = filteredReleases.map((r) => ({
			musicbrainz_id: r.id,
			artist_name: artistName,
			album_title: r.title,
			year: r.year ?? undefined,
			artist_mbid: artistId
		}));

		// Batch intake only builds FollowAsk when monitor_artist is true, so enabling
		// auto-download on an existing follow sends both flags.
		const monitorArtist = alreadyFollowing ? !alreadyAutoDownload && autoDownload : followArtist;
		const autoDownloadArtist = alreadyFollowing
			? !alreadyAutoDownload && autoDownload
			: followArtist && autoDownload;

		submitProgress = null;

		const result = await batchRequest
			.mutateAsync({
				items,
				monitorArtist,
				autoDownloadArtist,
				onProgress: (done, total) => {
					submitProgress = { done, total };
				}
			})
			.catch(() => null);
		// an in-flight batch that resolves after an account switch belongs to the prior
		// session - the shell already cleared the stores, do not re-add the old job (#155)
		if (result && authStore.user?.id === initiatingUserId) {
			const submittedIds =
				result.submittedIds ?? (result.success ? items.map((i) => i.musicbrainz_id) : []);
			if (submittedIds.length > 0) {
				batchDownloadStore.addJob(artistName, artistId, submittedIds);
			}
			if (result.success) {
				handleClose();
			}
		}

		submitting = false;
		submitProgress = null;
	}
</script>

<Modal
	open={discographyDownloadStore.open}
	title="Download Discography"
	description={discographyDownloadStore.artistName}
	icon={Download}
	dismissible={!submitting}
	closeButton
	onclose={handleClose}
>
	{#if discographyDownloadStore.open}
		{#if discographyDownloadStore.loading}
			<Card padding="md" class="mb-4">
				<div class="flex items-center gap-2.5 text-sm text-muted" role="status">
					<LoaderCircle class="h-4 w-4 shrink-0 animate-spin" aria-hidden="true" />
					<span>Loading full discography...</span>
				</div>
			</Card>
		{:else if discographyDownloadStore.error}
			<div class="alert alert-error mb-4 text-sm" role="alert">
				<span>{discographyDownloadStore.error}</span>
			</div>
		{:else}
			{#if discographyDownloadStore.warming}
				<Card variant="bordered" padding="sm" class="mb-4">
					<p class="text-xs text-muted" role="status">
						More releases are still loading in the background. Reopen shortly if anything is
						missing.
					</p>
				</Card>
			{/if}

			<div class="flex gap-2 flex-wrap mb-4">
				<div class="badge badge-ghost gap-1">
					<Disc3 class="h-3 w-3" />
					{totalReleases} total
				</div>
				{#if inLibraryCount > 0}
					<div class="badge badge-success gap-1">
						<Check class="h-3 w-3" />
						{inLibraryCount} in library
					</div>
				{/if}
				{#if requestedCount > 0}
					<div class="badge badge-info gap-1">
						<LoaderCircle class="h-3 w-3" />
						{requestedCount} requested
					</div>
				{/if}
			</div>

			<Card padding="sm" class="mb-4">
				<p class="text-xs font-medium text-muted uppercase tracking-wider">Include</p>
				<div class="flex flex-wrap gap-3">
					{#if albumCount > 0}
						<label class="label cursor-pointer gap-2 p-0">
							<input type="checkbox" class="checkbox checkbox-sm" bind:checked={includeAlbums} />
							<span class="text-sm">Albums ({albumCount})</span>
						</label>
					{/if}
					{#if epCount > 0}
						<label class="label cursor-pointer gap-2 p-0">
							<input type="checkbox" class="checkbox checkbox-sm" bind:checked={includeEPs} />
							<span class="text-sm">EPs ({epCount})</span>
						</label>
					{/if}
					{#if singleCount > 0}
						<label class="label cursor-pointer gap-2 p-0">
							<input type="checkbox" class="checkbox checkbox-sm" bind:checked={includeSingles} />
							<span class="text-sm">Singles ({singleCount})</span>
						</label>
					{/if}
				</div>
			</Card>

			{#if filteredReleases.length > 0}
				<div class="mb-4">
					<p class="text-xs font-medium text-muted uppercase tracking-wider mb-2">
						{filteredReleases.length} album{filteredReleases.length !== 1 ? 's' : ''} to request
					</p>
					<div
						class="grid grid-cols-[repeat(auto-fill,minmax(3.5rem,1fr))] gap-1.5 max-h-48 overflow-y-auto pr-1"
					>
						{#each filteredReleases.slice(0, 40) as release (release.id)}
							<div
								class="aspect-square rounded-lg overflow-hidden relative group"
								title={release.title}
							>
								<AlbumImage
									mbid={release.id}
									alt={release.title}
									size="sm"
									rounded="lg"
									className="w-full h-full"
								/>
								<div
									class="absolute inset-0 bg-black/60 opacity-0 group-hover:opacity-100 transition-opacity flex items-center justify-center"
								>
									<span
										class="text-[0.6rem] text-white text-center px-1 line-clamp-2 leading-tight"
									>
										{release.title}
									</span>
								</div>
							</div>
						{/each}
						{#if filteredReleases.length > 40}
							<div class="aspect-square rounded-lg bg-base-300 flex items-center justify-center">
								<span class="text-xs text-muted">+{filteredReleases.length - 40}</span>
							</div>
						{/if}
					</div>
				</div>
			{:else}
				<Card padding="md" class="text-center mb-4">
					<Library class="h-8 w-8 mx-auto text-base-content/30" />
					<p class="text-sm text-muted">
						{#if inLibraryCount === totalReleases}
							All releases are already in your library
						{:else}
							No releases to download with current filters
						{/if}
					</p>
				</Card>
			{/if}
		{/if}

		{#if !discographyDownloadStore.error}
			<Card padding="sm">
				<p class="font-mono text-xs uppercase tracking-wider text-muted">Following</p>
				{#if followStatusLoading}
					<p class="text-sm text-muted" role="status">Checking follow status...</p>
				{:else if alreadyFollowing}
					<div class="flex flex-wrap items-center gap-2 text-sm">
						<Bell
							class="h-3.5 w-3.5 shrink-0 text-primary"
							fill="currentColor"
							aria-hidden="true"
						/>
						<span>Following this artist</span>
						{#if alreadyAutoDownload}
							{#if autoDownloadPending}
								<StatusChip tone="warning" icon={Clock}>Pending admin approval</StatusChip>
							{:else}
								<StatusChip tone="success">Auto-download on</StatusChip>
							{/if}
						{/if}
					</div>
					{#if !alreadyAutoDownload}
						<div class="border-t border-line pt-2.5 pl-3">
							<ToggleRow
								label="Auto-download new releases"
								description={autoDownloadDeclined ? 'Approval declined' : undefined}
								bind:checked={autoDownload}
							/>
						</div>
					{/if}
				{:else}
					<ToggleRow label="Follow artist for new releases" bind:checked={followArtist} />
					{#if followArtist}
						<div class="border-t border-line pt-2.5 pl-3">
							<ToggleRow label="Auto-download new releases" bind:checked={autoDownload} />
						</div>
					{/if}
				{/if}
			</Card>
		{/if}
	{/if}

	{#snippet actions()}
		<Button variant="ghost" onclick={handleClose} disabled={submitting}>Cancel</Button>
		<Button
			variant="accent"
			icon={Download}
			loading={submitting}
			disabled={discographyDownloadStore.loading ||
				!!discographyDownloadStore.error ||
				filteredReleases.length === 0}
			onclick={handleDownload}
		>
			{#if submitting}
				{#if submitProgress && submitProgress.done < submitProgress.total}
					Requesting {submitProgress.done} of {submitProgress.total}...
				{:else}
					Requesting...
				{/if}
			{:else}
				Download {filteredReleases.length} Album{filteredReleases.length !== 1 ? 's' : ''}
			{/if}
		</Button>
	{/snippet}
</Modal>
