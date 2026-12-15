<script lang="ts">
	import { Search } from 'lucide-svelte';
	import ArtistImage from '$lib/media/ArtistImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Input from '$lib/ui/Input.svelte';
	import NameTag from '$lib/ui/NameTag.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import {
		getLibraryArtistDetailQuery,
		getLibraryArtistSearchQuery
	} from '$lib/features/library/queries/LibraryQueries.svelte';
	import type { components } from '$lib/api/v3/openapi';
	import type { ArtistOption } from '$lib/features/library/state/rules/types';

	interface Props {
		artistId: string;
		selectedArtist?: ArtistOption | null;
		scope?: components['schemas']['ArtistListScope'];
		countKind?: 'tracks' | 'albums';
		error?: boolean;
		onselect: (artist: ArtistOption) => void;
		onclear: () => void;
	}

	let {
		artistId,
		selectedArtist = null,
		scope = 'all',
		countKind = 'tracks',
		error = false,
		onselect,
		onclear
	}: Props = $props();

	const DEBOUNCE_MS = 200;

	let searchText = $state('');
	let debouncedTerm = $state('');
	let timer: ReturnType<typeof setTimeout> | undefined;
	$effect(() => () => clearTimeout(timer));

	const detailQuery = getLibraryArtistDetailQuery(() =>
		!selectedArtist && artistId ? artistId : ''
	);
	const resolvedSelected = $derived<ArtistOption | null>(
		selectedArtist ??
			(detailQuery.data
				? {
						id: detailQuery.data.id,
						name: detailQuery.data.name,
						artist_mbid: detailQuery.data.artist_mbid,
						art_missing: detailQuery.data.art_missing,
						track_count: detailQuery.data.track_count,
						album_count: detailQuery.data.album_count
					}
				: null)
	);

	const searchQuery = getLibraryArtistSearchQuery(
		() => (artistId ? '' : debouncedTerm),
		() => scope
	);

	function handleInput() {
		clearTimeout(timer);
		const next = searchText.trim();
		if (!next) {
			debouncedTerm = '';
			return;
		}
		timer = setTimeout(() => {
			debouncedTerm = next;
		}, DEBOUNCE_MS);
	}

	function pick(artist: ArtistOption) {
		clearTimeout(timer);
		searchText = '';
		debouncedTerm = '';
		onselect(artist);
	}

	function formatCount(artist: { track_count: number; album_count: number }): string {
		if (countKind === 'albums') {
			return `${artist.album_count.toLocaleString()} ${artist.album_count === 1 ? 'album' : 'albums'}`;
		}
		return `${artist.track_count.toLocaleString()} ${artist.track_count === 1 ? 'track' : 'tracks'}`;
	}
</script>

{#if artistId}
	{@const displayName = resolvedSelected?.name ?? artistId}
	<div class="min-w-0">
		<NameTag surface="base" name={displayName} onremove={onclear}>
			{#snippet picture()}
				<ArtistImage
					mbid={resolvedSelected?.artist_mbid ?? ''}
					localId={resolvedSelected?.id ?? artistId}
					artMissing={resolvedSelected?.art_missing ?? true}
					alt={displayName}
					size="xs"
					className="h-7 w-7"
				/>
			{/snippet}
		</NameTag>
	</div>
{:else}
	<div class="min-w-0 space-y-1.5">
		<Input
			icon={Search}
			label="Search artists"
			placeholder="Search artists..."
			size="sm"
			class="w-full"
			{error}
			bind:value={searchText}
			oninput={handleInput}
		/>
		{#if debouncedTerm.length > 0}
			<div class="overflow-hidden rounded-box border border-line bg-base-100">
				<QueryBoundary query={searchQuery} what="artists">
					{#snippet loading()}
						<div class="space-y-1 p-2" role="status" aria-label="Loading artists">
							<div class="skeleton h-9 w-full"></div>
							<div class="skeleton h-9 w-full"></div>
						</div>
					{/snippet}
					{#snippet failed(_err, retry)}
						<div class="flex items-center justify-between gap-2 px-3 py-2 text-xs text-error">
							<span>Couldn't load artists.</span>
							<Button variant="outline" size="xs" onclick={retry}>Retry</Button>
						</div>
					{/snippet}
					{#snippet empty()}
						<p class="px-3 py-2.5 text-xs text-muted">No matching artists.</p>
					{/snippet}
					{#snippet children(data)}
						<ul class="max-h-56 divide-y divide-line/60 overflow-y-auto">
							{#each data.items as artist (artist.id)}
								<li>
									<button
										type="button"
										class="flex min-h-11 w-full cursor-pointer items-center justify-between gap-3 px-3 py-1.5 text-left transition-colors hover:bg-base-200 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-focus"
										onclick={() =>
											pick({
												id: artist.id,
												name: artist.name,
												artist_mbid: artist.artist_mbid,
												art_missing: artist.art_missing,
												track_count: artist.track_count,
												album_count: artist.album_count
											})}
									>
										<span class="flex min-w-0 items-center gap-2.5">
											<ArtistImage
												mbid={artist.artist_mbid ?? ''}
												localId={artist.id}
												artMissing={artist.art_missing}
												alt={artist.name}
												size="xs"
												className="h-7 w-7 shrink-0"
											/>
											<span class="truncate text-sm font-medium">{artist.name}</span>
										</span>
										<span class="shrink-0 font-mono text-xs tabular-nums text-muted">
											{formatCount(artist)}
										</span>
									</button>
								</li>
							{/each}
						</ul>
					{/snippet}
				</QueryBoundary>
			</div>
		{/if}
	</div>
{/if}
