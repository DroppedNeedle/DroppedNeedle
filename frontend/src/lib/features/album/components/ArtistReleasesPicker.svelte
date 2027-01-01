<!--
	Private artist discography picker for AlbumMatchModal: filter releases by
	type or title and pick one.
-->
<script lang="ts">
	import { ArrowLeft, Search } from 'lucide-svelte';

	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import ArtistImage from '$lib/media/ArtistImage.svelte';
	import type { ReleaseGroup } from '$lib/features/album/queries/types';
	import { getArtistReleasesInfiniteQuery } from '$lib/features/artist/queries/ArtistQueries.svelte';
	import type { Artist } from '$lib/features/search/queries/types';
	import Button from '$lib/ui/Button.svelte';
	import Input from '$lib/ui/Input.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';

	interface Props {
		artist: Artist;
		disabled: boolean;
		onback: () => void;
		onpick: (releaseGroupMbid: string) => void;
	}

	let { artist, disabled, onback, onpick }: Props = $props();

	const releasesQuery = getArtistReleasesInfiniteQuery(() => artist.musicbrainz_id);

	type Bucket = 'all' | 'albums' | 'eps' | 'singles';
	let bucket = $state<Bucket>('all');
	let filterText = $state('');

	function dedupe(items: ReleaseGroup[]): ReleaseGroup[] {
		const seen: Record<string, true> = Object.create(null);
		const out: ReleaseGroup[] = [];
		for (const item of items) {
			if (!seen[item.id]) {
				seen[item.id] = true;
				out.push(item);
			}
		}
		return out;
	}

	const albums = $derived(dedupe((releasesQuery.data?.pages ?? []).flatMap((p) => p.albums)));
	const eps = $derived(dedupe((releasesQuery.data?.pages ?? []).flatMap((p) => p.eps)));
	const singles = $derived(dedupe((releasesQuery.data?.pages ?? []).flatMap((p) => p.singles)));
	const allReleases = $derived(dedupe([...albums, ...eps, ...singles]));

	const bucketCounts = $derived(
		[
			{ id: 'all' as const, label: 'All', count: allReleases.length },
			{ id: 'albums' as const, label: 'Albums', count: albums.length },
			{ id: 'eps' as const, label: 'EPs', count: eps.length },
			{ id: 'singles' as const, label: 'Singles', count: singles.length }
		].filter((entry) => entry.id === 'all' || entry.count > 0)
	);

	const visible = $derived.by(() => {
		const source =
			bucket === 'albums'
				? albums
				: bucket === 'eps'
					? eps
					: bucket === 'singles'
						? singles
						: allReleases;
		const needle = filterText.trim().toLowerCase();
		if (!needle) return source;
		return source.filter((item) => item.title.toLowerCase().includes(needle));
	});

	function releaseYear(item: ReleaseGroup): string | null {
		if (item.year) return String(item.year);
		const prefix = item.first_release_date?.slice(0, 4);
		return prefix && /^\d{4}$/.test(prefix) ? prefix : null;
	}
</script>

<div class="space-y-3">
	<div
		class="flex flex-wrap items-center justify-between gap-2 rounded-field border border-edge bg-base-200 p-2.5"
	>
		<div class="flex min-w-0 items-center gap-2.5">
			<ArtistImage
				mbid={artist.musicbrainz_id}
				alt={artist.title}
				size="xs"
				className="size-9 shrink-0"
			/>
			<div class="min-w-0">
				<p class="truncate text-sm font-semibold text-base-content">{artist.title}</p>
				{#if artist.disambiguation}
					<p class="truncate text-xs text-muted">{artist.disambiguation}</p>
				{/if}
			</div>
		</div>
		<Button variant="ghost" size="xs" icon={ArrowLeft} onclick={onback} {disabled}>
			Change artist
		</Button>
	</div>

	{#if bucketCounts.length > 2}
		<div class="flex flex-wrap items-center gap-1.5" role="group" aria-label="Filter release type">
			{#each bucketCounts as item (item.id)}
				<Button
					variant={bucket === item.id ? 'primary' : 'outline'}
					size="xs"
					pill
					aria-pressed={bucket === item.id}
					onclick={() => (bucket = item.id)}
				>
					{item.label} ({item.count})
				</Button>
			{/each}
		</div>
	{/if}

	{#if allReleases.length > 6}
		<Input
			label="Filter releases by title"
			icon={Search}
			placeholder="Filter releases..."
			class="w-full"
			bind:value={filterText}
		/>
	{/if}

	{#if releasesQuery.isPending}
		<p class="p-2 text-sm text-muted">
			<span class="loading loading-spinner loading-xs mr-1.5" aria-hidden="true"></span>
			Loading discography...
		</p>
	{:else if releasesQuery.isError}
		<div
			class="flex flex-wrap items-center justify-between gap-2 rounded-field border border-error p-3 text-sm text-error"
			role="alert"
		>
			<span>Could not load releases for {artist.title}.</span>
			<Button variant="outline" size="xs" onclick={() => void releasesQuery.refetch()}>
				Retry
			</Button>
		</div>
	{:else}
		<div class="space-y-1">
			{#each visible as release (release.id)}
				{@const year = releaseYear(release)}
				<button
					type="button"
					class="flex w-full items-center gap-3 rounded-lg p-2 text-left transition-colors hover:bg-neutral disabled:cursor-wait disabled:text-muted"
					onclick={() => onpick(release.id)}
					{disabled}
				>
					<AlbumImage
						mbid={release.id}
						size="xs"
						rounded="sm"
						className="h-10 w-10 shrink-0"
						alt=""
					/>
					<div class="min-w-0 flex-1">
						<p class="truncate text-sm font-medium text-base-content">{release.title}</p>
						<p class="truncate text-xs text-muted">
							{[release.type, year].filter(Boolean).join(' · ') || 'Release'}
						</p>
					</div>
					{#if release.in_library}
						<StatusChip tone="action" size="xs">In library</StatusChip>
					{/if}
				</button>
			{:else}
				<p class="p-2 text-sm text-muted">
					{filterText.trim()
						? 'No releases match that filter.'
						: 'No releases found for this artist.'}
				</p>
			{/each}
		</div>

		{#if releasesQuery.hasNextPage}
			<div class="flex justify-center pt-1">
				<Button
					variant="outline"
					size="sm"
					loading={releasesQuery.isFetchingNextPage}
					loadingLabel="Loading..."
					onclick={() => void releasesQuery.fetchNextPage()}
					{disabled}
				>
					Load more releases
				</Button>
			</div>
		{/if}
	{/if}
</div>
