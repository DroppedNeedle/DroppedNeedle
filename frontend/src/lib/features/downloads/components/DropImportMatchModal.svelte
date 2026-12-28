<script lang="ts">
	import { untrack } from 'svelte';
	import { Check, Link2, Search } from 'lucide-svelte';

	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import ArtistImage from '$lib/media/ArtistImage.svelte';
	import {
		createMatchHeldMutation,
		getHeldResolveMbidQuery
	} from '$lib/features/downloads/queries/HeldQueries.svelte';
	import { getAlbumSearchQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
	import SearchNotice from '$lib/features/search/components/SearchNotice.svelte';
	import { getSearchStatusNotice } from '$lib/features/search/components/searchStatus';
	import { toV1Artist } from '$lib/features/search/queries/SearchV3Adapters';
	import { getSearchBucketV3Query } from '$lib/features/search/queries/SearchV3Queries.svelte';
	import type { Artist, SearchRemoteStatus } from '$lib/features/search/queries/types';
	import { ApiError } from '$lib/api/errors';
	import Button from '$lib/ui/Button.svelte';
	import Input from '$lib/ui/Input.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import Tabs, { type TabItem } from '$lib/ui/Tabs.svelte';

	import DropImportArtistReleases from './DropImportArtistReleases.svelte';
	import { describeTrackCountFit, extractMbidInput } from './mbidInput';

	// Curators pick the album a held entry's files belong to; the app pairs them.
	interface Props {
		entryId: number;
		/** The upload's or album's name, shown under the title. */
		name?: string;
		/** What the search starts with. */
		search: string;
		/** Known artist name, pre-seeding "Browse by artist". */
		artist?: string | null;
		fileCount: number;
		/** The album the entry is held under, refreshed after the match. */
		releaseGroupMbid?: string | null;
		onclose: () => void;
	}

	let {
		entryId,
		name,
		search,
		artist = null,
		fileCount,
		releaseGroupMbid = null,
		onclose
	}: Props = $props();

	let open = $state(true);

	type MatchTab = 'search' | 'artist';
	const TABS: TabItem<MatchTab>[] = [
		{ id: 'search', label: 'Search album' },
		{ id: 'artist', label: 'Browse by artist' }
	];
	let activeTab = $state<MatchTab>('search');

	// initial values only, by design - the modal is keyed to one entry
	let searchTerm = $state(untrack(() => search.replace(/[-_]/g, ' ').trim()));
	let artistTerm = $state(untrack(() => (artist ?? '').trim()));
	let selectedArtist = $state<Artist | null>(null);

	const DEBOUNCE_MS = 300;
	let searched = $state(untrack(() => searchTerm));
	$effect(() => {
		const typed = searchTerm;
		const timer = setTimeout(() => (searched = typed), DEBOUNCE_MS);
		return () => clearTimeout(timer);
	});

	let searchedArtist = $state(untrack(() => artistTerm));
	$effect(() => {
		const typed = artistTerm;
		const timer = setTimeout(() => (searchedArtist = typed), DEBOUNCE_MS);
		return () => clearTimeout(timer);
	});

	// Instant MusicBrainz URL / MBID paste detection from either input.
	const detectedMbid = $derived(extractMbidInput(activeTab === 'search' ? searchTerm : artistTerm));
	const resolveQuery = getHeldResolveMbidQuery(() => detectedMbid);

	// Pause free-text album search while resolving a pasted MBID/URL.
	const effectiveAlbumSearch = $derived(detectedMbid ? '' : searched);
	const searchQuery = getAlbumSearchQuery(() => effectiveAlbumSearch);

	const effectiveArtistSearch = $derived(
		activeTab === 'artist' && !selectedArtist && !detectedMbid ? searchedArtist : ''
	);
	const artistSearchQuery = getSearchBucketV3Query(
		() => 'artists',
		() => effectiveArtistSearch,
		() => 15
	);

	const match = createMatchHeldMutation();

	const results = $derived(searchQuery.data?.albums ?? []);
	const settled = $derived(
		!detectedMbid &&
			searchTerm.trim() === searched.trim() &&
			!searchQuery.isPending &&
			!searchQuery.isFetching
	);
	// A failed search answers only library albums, or none; say so instead of "No albums found".
	const remoteStatus: SearchRemoteStatus = $derived(
		searchQuery.isError ? 'error' : (searchQuery.data?.status ?? 'ok')
	);
	const statusNotice = $derived(
		settled && searched.trim().length >= 2
			? getSearchStatusNotice(remoteStatus, 'albums', false)
			: null
	);

	const artistResults = $derived((artistSearchQuery.data?.results ?? []).map(toV1Artist));
	const artistSettled = $derived(
		activeTab === 'artist' &&
			!selectedArtist &&
			!detectedMbid &&
			artistTerm.trim() === searchedArtist.trim() &&
			!artistSearchQuery.isPending &&
			!artistSearchQuery.isFetching
	);
	const artistRemoteStatus: SearchRemoteStatus = $derived(
		artistSearchQuery.isError ? 'error' : (artistSearchQuery.data?.status ?? 'ok')
	);
	const artistNotice = $derived(
		artistSettled && searchedArtist.trim().length >= 2
			? getSearchStatusNotice(artistRemoteStatus, 'artists', false)
			: null
	);

	const resolved = $derived(resolveQuery.data ?? null);
	const resolvedFit = $derived(
		resolved
			? describeTrackCountFit(
					fileCount,
					resolved.track_counts,
					resolved.matched_release_track_count
				)
			: null
	);
	const resolveNotFound = $derived(
		resolveQuery.error instanceof ApiError && resolveQuery.error.status === 404
	);

	const label = $derived(`${name || search} · ${fileCount} file${fileCount === 1 ? '' : 's'}`);
	const matchError = $derived(
		match.error instanceof Error && match.error.message ? match.error.message : 'Match failed'
	);

	async function pickMbid(mbid: string) {
		if (match.isPending) return;
		try {
			await match.mutateAsync({
				entryId,
				matchMbid: mbid,
				releaseGroupMbid
			});
			onclose();
		} catch {
			// the modal shows the failure inline; keep it open to retry
		}
	}
</script>

<Modal
	bind:open
	title="Match to an album"
	description={label}
	size="sheet"
	closeButton
	dismissible={!match.isPending}
	{onclose}
>
	<div class="p-4 md:h-full md:overflow-y-auto md:p-6">
		<Tabs
			tabs={TABS}
			selected={activeTab}
			onselect={(id) => (activeTab = id)}
			label="Match mode"
			idPrefix="drop-match"
			look="box"
		>
			{#if activeTab === 'search'}
				<div class="mt-3 relative">
					<Input
						label="Search for an album"
						icon={Search}
						placeholder="Album title, MBID, or MusicBrainz URL..."
						class="w-full"
						bind:value={searchTerm}
					/>
					{#if searchQuery.isFetching || resolveQuery.isFetching}
						<span
							class="loading loading-spinner loading-xs absolute top-1/2 right-3 -translate-y-1/2"
							aria-hidden="true"
						></span>
					{/if}
				</div>
			{:else if !selectedArtist}
				<div class="mt-3 relative">
					<Input
						label="Search for an artist"
						icon={Search}
						placeholder="Artist name, MBID, or MusicBrainz URL..."
						class="w-full"
						bind:value={artistTerm}
					/>
					{#if artistSearchQuery.isFetching || resolveQuery.isFetching}
						<span
							class="loading loading-spinner loading-xs absolute top-1/2 right-3 -translate-y-1/2"
							aria-hidden="true"
						></span>
					{/if}
				</div>
			{/if}

			{#if detectedMbid}
				<div class="mt-3">
					{#if resolveQuery.isPending}
						<div class="rounded-box border border-edge bg-base-200 p-3">
							<p class="flex items-center gap-2 text-sm text-muted">
								<span class="loading loading-spinner loading-xs" aria-hidden="true"></span>
								Looking up MusicBrainz ID...
							</p>
						</div>
					{:else if resolveQuery.isError}
						<div class="rounded-box border border-edge bg-base-200 p-3">
							<div class="flex flex-wrap items-center justify-between gap-2 text-sm" role="alert">
								<span class={resolveNotFound ? 'text-muted' : 'text-error'}>
									{resolveNotFound
										? 'No MusicBrainz album or release matched that ID.'
										: 'MusicBrainz could not answer right now. Try again in a moment.'}
								</span>
								{#if !resolveNotFound}
									<Button variant="outline" size="xs" onclick={() => void resolveQuery.refetch()}>
										Retry
									</Button>
								{/if}
							</div>
						</div>
					{:else if resolved}
						<div class="rounded-box border border-edge bg-base-200 p-4">
							<div class="flex flex-wrap items-start gap-3 sm:gap-4">
								<AlbumImage
									mbid={resolved.release_group_mbid}
									size="sm"
									rounded="sm"
									className="size-16 shrink-0"
									alt=""
								/>
								<div class="min-w-0 flex-1 space-y-1.5">
									<p
										class="flex items-center gap-1.5 font-mono text-xs tracking-wide text-muted uppercase"
									>
										<Link2 class="size-3.5 shrink-0" aria-hidden="true" />
										<span>
											{resolved.release_mbid ? 'MusicBrainz release' : 'MusicBrainz album'}
										</span>
									</p>
									<p class="text-base font-bold break-words text-base-content">
										{resolved.title}
									</p>
									<p class="text-xs text-muted">
										{[
											resolved.artist || 'Unknown artist',
											resolved.year ? String(resolved.year) : null,
											resolved.album_type,
											resolved.disambiguation
										]
											.filter(Boolean)
											.join(' · ')}
									</p>
									<div class="flex flex-wrap items-center gap-1.5 pt-0.5">
										{#if resolvedFit}
											<StatusChip tone={resolvedFit.tone} size="xs" wrap>
												<span class="min-w-0">{resolvedFit.label}</span>
											</StatusChip>
										{/if}
										{#each resolved.formats as format (format)}
											<StatusChip tone="neutral" size="xs">{format}</StatusChip>
										{/each}
										{#if resolved.in_library}
											<StatusChip tone="action" size="xs">In library</StatusChip>
										{/if}
									</div>
								</div>
							</div>
							<div class="mt-3 flex flex-wrap items-center gap-2 border-t border-line pt-3">
								<Button
									variant="primary"
									size="sm"
									icon={Check}
									loading={match.isPending}
									onclick={() => pickMbid(resolved.release_group_mbid)}
									disabled={match.isPending}
								>
									Match to this album
								</Button>
							</div>
						</div>
					{/if}
				</div>
			{:else if activeTab === 'search'}
				{#if statusNotice}
					<div class="mt-3">
						<SearchNotice notice={statusNotice} onretry={() => void searchQuery.refetch()} />
					</div>
				{/if}

				<div class="mt-3 space-y-1">
					{#each results as album (album.musicbrainz_id)}
						<button
							type="button"
							class="flex w-full items-center gap-3 rounded-lg p-2 text-left transition-colors hover:bg-neutral disabled:opacity-50"
							onclick={() => pickMbid(album.musicbrainz_id)}
							disabled={match.isPending}
						>
							<AlbumImage
								mbid={album.musicbrainz_id}
								size="xs"
								rounded="sm"
								className="h-10 w-10 shrink-0"
								alt=""
							/>
							<div class="min-w-0 flex-1">
								<p class="truncate text-sm font-medium">{album.title}</p>
								<p class="truncate text-xs text-muted">
									{[
										album.artist || 'Unknown artist',
										album.year ? String(album.year) : null,
										album.type_info
									]
										.filter(Boolean)
										.join(' · ')}
								</p>
							</div>
							{#if album.in_library}
								<StatusChip tone="action" size="xs">In library</StatusChip>
							{/if}
						</button>
					{:else}
						{#if settled && searched.trim().length >= 2 && remoteStatus === 'ok'}
							<p class="p-2 text-sm text-muted">No albums found - try another search.</p>
						{/if}
					{/each}
				</div>
			{:else if selectedArtist}
				<div class="mt-3">
					<DropImportArtistReleases
						artist={selectedArtist}
						disabled={match.isPending}
						onback={() => (selectedArtist = null)}
						onpick={pickMbid}
					/>
				</div>
			{:else}
				{#if artistNotice}
					<div class="mt-3">
						<SearchNotice notice={artistNotice} onretry={() => void artistSearchQuery.refetch()} />
					</div>
				{/if}

				<div class="mt-3 space-y-1">
					{#each artistResults as hit (hit.musicbrainz_id)}
						<button
							type="button"
							class="flex w-full items-center gap-3 rounded-lg p-2 text-left transition-colors hover:bg-neutral disabled:opacity-50"
							onclick={() => (selectedArtist = hit)}
							disabled={match.isPending}
						>
							<ArtistImage
								mbid={hit.musicbrainz_id}
								alt={hit.title}
								size="xs"
								className="size-10 shrink-0"
							/>
							<div class="min-w-0 flex-1">
								<p class="truncate text-sm font-medium text-base-content">{hit.title}</p>
								{#if hit.disambiguation || hit.type_info}
									<p class="truncate text-xs text-muted">
										{[hit.type_info, hit.disambiguation].filter(Boolean).join(' · ')}
									</p>
								{/if}
							</div>
						</button>
					{:else}
						{#if artistSettled && searchedArtist.trim().length >= 2 && artistRemoteStatus === 'ok'}
							<p class="p-2 text-sm text-muted">No artists found - try another search.</p>
						{/if}
					{/each}
				</div>
			{/if}
		</Tabs>

		{#if match.isPending}
			<p class="mt-3 text-sm text-muted">
				<span class="loading loading-spinner loading-xs" aria-hidden="true"></span>
				Importing your files...
			</p>
		{:else if match.isError}
			<div class="alert alert-error mt-3 text-sm" role="alert">
				<span>{matchError}</span>
			</div>
		{/if}
	</div>
</Modal>
