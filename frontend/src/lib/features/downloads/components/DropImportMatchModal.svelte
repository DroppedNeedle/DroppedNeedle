<script lang="ts">
	import { untrack } from 'svelte';
	import { Search } from 'lucide-svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import { createMatchHeldMutation } from '$lib/features/downloads/queries/HeldQueries.svelte';
	import { getAlbumSearchQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
	import type { Album } from '$lib/features/album/queries/types';
	import SearchNotice from '$lib/features/search/components/SearchNotice.svelte';
	import { getSearchStatusNotice } from '$lib/features/search/components/searchStatus';
	import type { SearchRemoteStatus } from '$lib/features/search/queries/types';
	import Input from '$lib/ui/Input.svelte';
	import Modal from '$lib/ui/Modal.svelte';

	// Curators pick the album a held entry's files belong to; the app pairs them.
	interface Props {
		entryId: number;
		/** The upload's or album's name, shown under the title. */
		name?: string;
		/** What the search starts with. */
		search: string;
		fileCount: number;
		/** The album the entry is held under, refreshed after the match. */
		releaseGroupMbid?: string | null;
		onclose: () => void;
	}
	let { entryId, name, search, fileCount, releaseGroupMbid = null, onclose }: Props = $props();

	let open = $state(true);
	// initial value only, by design - the modal is keyed to one entry
	let searchTerm = $state(untrack(() => search.replace(/[-_]/g, ' ').trim()));

	const DEBOUNCE_MS = 300;
	// The term the search runs on: it follows the input after a pause, so typing a
	// title does not send a MusicBrainz request per key.
	let searched = $state(untrack(() => searchTerm));
	$effect(() => {
		const typed = searchTerm;
		const timer = setTimeout(() => (searched = typed), DEBOUNCE_MS);
		return () => clearTimeout(timer);
	});

	const searchQuery = getAlbumSearchQuery(() => searched);
	const match = createMatchHeldMutation();
	const results = $derived(searchQuery.data?.albums ?? []);
	const settled = $derived(
		searchTerm.trim() === searched.trim() && !searchQuery.isPending && !searchQuery.isFetching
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
	const label = $derived(`${name || search} · ${fileCount} file${fileCount === 1 ? '' : 's'}`);
	const matchError = $derived(
		match.error instanceof Error && match.error.message ? match.error.message : 'Match failed'
	);

	async function pick(album: Album) {
		if (match.isPending) return;
		try {
			await match.mutateAsync({
				entryId,
				matchMbid: album.musicbrainz_id,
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
	size="lg"
	closeButton
	dismissible={!match.isPending}
	{onclose}
>
	<div class="relative">
		<Input
			label="Search for an album"
			icon={Search}
			placeholder="Search for the album…"
			class="w-full"
			bind:value={searchTerm}
		/>
		{#if searchQuery.isFetching}
			<span
				class="loading loading-spinner loading-xs absolute top-1/2 right-3 -translate-y-1/2"
				aria-hidden="true"
			></span>
		{/if}
	</div>

	{#if statusNotice}
		<div class="mt-3">
			<SearchNotice notice={statusNotice} onretry={() => void searchQuery.refetch()} />
		</div>
	{/if}

	<div class="mt-3 max-h-72 space-y-1 overflow-y-auto">
		{#each results as album (album.musicbrainz_id)}
			<button
				class="flex w-full items-center gap-3 rounded-lg p-2 text-left transition-colors hover:bg-base-200 disabled:opacity-50"
				onclick={() => pick(album)}
				disabled={match.isPending}
			>
				<AlbumImage
					mbid={album.musicbrainz_id}
					size="xs"
					rounded="sm"
					className="h-10 w-10 shrink-0"
					alt=""
				/>
				<div class="min-w-0">
					<p class="truncate text-sm font-medium">{album.title}</p>
					<p class="truncate text-xs text-muted">
						{album.artist || 'Unknown artist'}{album.year ? ` · ${album.year}` : ''}
					</p>
				</div>
			</button>
		{:else}
			{#if settled && searched.trim().length >= 2 && remoteStatus === 'ok'}
				<p class="p-2 text-sm text-muted">No albums found - try another search.</p>
			{/if}
		{/each}
	</div>

	{#if match.isPending}
		<p class="mt-3 text-sm text-muted">
			<span class="loading loading-spinner loading-xs"></span>
			Importing your files…
		</p>
	{:else if match.isError}
		<div class="alert alert-error mt-3 text-sm" role="alert">
			<span>{matchError}</span>
		</div>
	{/if}
</Modal>
