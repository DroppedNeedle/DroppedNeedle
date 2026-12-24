<script lang="ts">
	import { Check, Headphones, Search } from 'lucide-svelte';
	import type { AlbumRef, ArtistRef } from '$lib/features/discover/queries/types';
	import { formatListenCount } from '$lib/utils/formatting';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import ArtistImage from '$lib/media/ArtistImage.svelte';
	import AlbumCardOverlay from '$lib/features/album/components/AlbumCardOverlay.svelte';
	import Card from '$lib/ui/Card.svelte';
	import CardTitle from '$lib/ui/CardTitle.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';

	type ItemType = 'album' | 'artist';
	type TimeRangeCardVariant = 'featured' | 'overview' | 'expanded';

	interface Props {
		item: AlbumRef | ArtistRef;
		itemType: ItemType;
		href?: string | null;
		rank: number;
		variant: TimeRangeCardVariant;
		className: string;
		onFallbackClick: (item: AlbumRef | ArtistRef) => void;
	}

	let { item, itemType, href = null, rank, variant, className, onFallbackClick }: Props = $props();

	const itemName = $derived('title' in item ? item.title : item.name);
	const rankLabel = $derived(`#${String(rank).padStart(2, '0')}`);
	const longFeaturedTitle = $derived(itemName.length > 32);

	function isAlbum(_value: AlbumRef | ArtistRef): _value is AlbumRef {
		return itemType === 'album';
	}

	function handleCardClick() {
		onFallbackClick(item);
	}

	function handleSearchClick(event: Event) {
		event.stopPropagation();
		onFallbackClick(item);
	}
</script>

<Card
	variant="raised"
	padding="none"
	class="dn-tr-card group relative overflow-hidden transition duration-150 hover:bg-neutral motion-safe:hover:-translate-y-px {className}"
>
	{#if variant === 'featured'}
		<figure
			class="relative aspect-square w-full overflow-hidden bg-base-300 {itemType === 'artist'
				? 'flex items-center justify-center p-6'
				: ''}"
		>
			{#if itemType === 'album'}
				<AlbumImage
					mbid={item.musicbrainz_id || ''}
					alt={itemName}
					size="full"
					requestSize={500}
					rounded="none"
					className="h-full w-full"
					customUrl={(item as AlbumRef).cover_url || null}
				/>
				{#if isAlbum(item) && item.musicbrainz_id && item.in_library}
					<AlbumCardOverlay
						mbid={item.musicbrainz_id}
						albumName={itemName}
						artistName={(item as AlbumRef).artist_name || 'Unknown'}
						coverUrl={(item as AlbumRef).cover_url || null}
						artistId={(item as AlbumRef).artist_id ?? undefined}
					/>
				{/if}
			{:else}
				<ArtistImage
					mbid={item.musicbrainz_id || ''}
					alt={itemName}
					size="full"
					requestSize={250}
					rounded="full"
					className="aspect-square h-full w-full border border-edge"
					lazy={false}
				/>
			{/if}
		</figure>

		<div class="flex flex-col gap-2 border-t border-line p-4">
			<div class="flex flex-wrap items-center gap-1.5">
				<StatusChip tone="neutral" size="xs" class="font-mono tabular-nums">{rankLabel}</StatusChip>
				<StatusChip tone="neutral" size="xs">Most popular</StatusChip>
				{#if item.in_library}
					<StatusChip tone="action" size="xs" icon={Check}>In library</StatusChip>
				{/if}
			</div>

			<h3
				class="font-display uppercase text-base-content break-words {longFeaturedTitle
					? 'text-base leading-snug'
					: 'text-xl leading-tight sm:text-2xl'}"
			>
				{#if href}
					<a
						{href}
						class="dn-tr-card__primary text-left after:absolute after:inset-0 after:content-[''] focus-visible:outline-none"
					>
						{itemName}
					</a>
				{:else}
					<button
						type="button"
						class="dn-tr-card__primary cursor-pointer text-left after:absolute after:inset-0 after:content-[''] focus-visible:outline-none"
						onclick={handleCardClick}
					>
						{itemName}
					</button>
				{/if}
			</h3>

			{#if isAlbum(item) && item.artist_name}
				<p class="truncate text-sm text-muted">{item.artist_name}</p>
			{/if}

			{#if (item.listen_count !== null && item.listen_count !== undefined) || !item.musicbrainz_id}
				<div class="mt-1 flex items-center justify-between gap-2">
					{#if item.listen_count !== null && item.listen_count !== undefined}
						<p class="flex items-center gap-1.5 font-mono text-xs tabular-nums text-muted">
							<Headphones class="size-3.5 shrink-0" aria-hidden="true" />
							{formatListenCount(item.listen_count)}
						</p>
					{:else}
						<span></span>
					{/if}
					{#if !item.musicbrainz_id}
						<IconButton
							variant="neutral"
							size="sm"
							icon={Search}
							label={itemType === 'album' ? 'Search album' : 'Search artist'}
							class="relative z-10"
							onclick={handleSearchClick}
						/>
					{/if}
				</div>
			{/if}
		</div>
	{:else}
		{#if itemType === 'album'}
			<figure class="relative aspect-square w-full overflow-hidden bg-base-300">
				<AlbumImage
					mbid={item.musicbrainz_id || ''}
					alt={itemName}
					size="full"
					requestSize={250}
					rounded="none"
					className="h-full w-full"
					customUrl={(item as AlbumRef).cover_url || null}
				/>
				{#if item.musicbrainz_id && item.in_library}
					<AlbumCardOverlay
						mbid={item.musicbrainz_id}
						albumName={itemName}
						artistName={(item as AlbumRef).artist_name || 'Unknown'}
						coverUrl={(item as AlbumRef).cover_url || null}
						artistId={(item as AlbumRef).artist_id ?? undefined}
						size="sm"
					/>
				{/if}
			</figure>
		{:else}
			<figure
				class="relative flex aspect-square w-full items-center justify-center overflow-hidden bg-base-300 p-4"
			>
				<ArtistImage
					mbid={item.musicbrainz_id || ''}
					alt={itemName}
					size="full"
					requestSize={250}
					rounded="full"
					className="aspect-square h-full w-full border border-edge"
					lazy={variant === 'overview' ? false : undefined}
				/>
			</figure>
		{/if}

		<div
			class="flex flex-1 flex-col gap-1.5 border-t border-line {variant === 'expanded'
				? 'p-2.5 sm:p-3'
				: 'p-2.5'}"
		>
			<div class="flex items-center justify-between gap-1.5">
				<div class="flex min-w-0 items-center gap-1.5">
					<StatusChip tone="neutral" size="xs" class="font-mono tabular-nums">
						{rankLabel}
					</StatusChip>
					{#if item.in_library}
						<StatusChip tone="action" size="xs" icon={Check}>
							<span class="sr-only">In library</span>
						</StatusChip>
					{/if}
				</div>
				{#if !item.musicbrainz_id}
					<IconButton
						variant="neutral"
						size="xs"
						icon={Search}
						label={itemType === 'album' ? 'Search album' : 'Search artist'}
						class="relative z-10"
						onclick={handleSearchClick}
					/>
				{/if}
			</div>

			<CardTitle
				as="h3"
				class={variant === 'expanded'
					? 'line-clamp-2 text-xs leading-snug sm:text-sm'
					: 'line-clamp-2 text-xs leading-snug'}
			>
				{#if href}
					<a
						{href}
						class="dn-tr-card__primary text-left after:absolute after:inset-0 after:content-[''] focus-visible:outline-none"
					>
						{itemName}
					</a>
				{:else}
					<button
						type="button"
						class="dn-tr-card__primary cursor-pointer text-left after:absolute after:inset-0 after:content-[''] focus-visible:outline-none"
						onclick={handleCardClick}
					>
						{itemName}
					</button>
				{/if}
			</CardTitle>

			{#if isAlbum(item) && item.artist_name}
				<p class="line-clamp-1 text-xs text-muted">{item.artist_name}</p>
			{/if}

			{#if item.listen_count !== null && item.listen_count !== undefined}
				<p class="mt-auto font-mono text-xs tabular-nums text-muted">
					{formatListenCount(item.listen_count)}
				</p>
			{/if}
		</div>
	{/if}
</Card>

<style>
	:global(.dn-tr-card) {
		border-color: var(--dn-edge);
	}
	:global(.dn-tr-card:has(.dn-tr-card__primary:focus-visible)) {
		outline: 2px solid var(--dn-focus);
		outline-offset: 2px;
	}
</style>
