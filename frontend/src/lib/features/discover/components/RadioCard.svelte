<script lang="ts">
	import type {
		AlbumRef,
		ChartSection as HomeSectionType,
		RadioSeedKind
	} from '$lib/features/discover/queries/types';
	import { albumRows } from '$lib/features/discover/components/sectionRows';
	import HomeSection from '$lib/features/discover/components/HomeSection.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import ArtistImage from '$lib/media/ArtistImage.svelte';
	import {
		getDiscoverRadioV3Query,
		refreshDiscoverRadio
	} from '$lib/features/discover/queries/DiscoverV3Queries.svelte';
	import { ChevronDown, Radio, RefreshCw } from 'lucide-svelte';
	import CoverPlaceholder from '$lib/ui/CoverPlaceholder.svelte';
	import DiscoveryShelfActions from '$lib/features/discover/components/DiscoveryShelfActions.svelte';
	import { slide } from '$lib/ui/motion';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import Tape from '$lib/ui/Tape.svelte';
	import { readonlySet } from '$lib/utils/collections';

	interface Props {
		seedType: RadioSeedKind;
		seedId: string;
		initialSection?: HomeSectionType | null;
		soundSeeded?: boolean;
	}

	let { seedType, seedId, initialSection = null, soundSeeded = false }: Props = $props();

	let expanded = $state(false);
	const radioQuery = getDiscoverRadioV3Query(() => ({ seedType, seedId, enabled: expanded }));
	const freshSection = $derived(radioQuery.data);
	const section = $derived(
		freshSection?.items.length ? freshSection : (initialSection ?? freshSection)
	);

	const albumItems = $derived(albumRows(section));
	const uniqueAlbums = $derived.by(() => {
		const seen = readonlySet<string>();
		const picked: AlbumRef[] = [];
		for (const album of albumItems) {
			const key = album.musicbrainz_id || album.local_id || album.title;
			if (seen.has(key)) continue;
			seen.add(key);
			picked.push(album);
			if (picked.length === 3) break;
		}
		return picked;
	});
	const featuredAlbum = $derived(uniqueAlbums[0] ?? null);
	const albumCount = $derived(albumItems.length);
	const longTitle = $derived((section?.title.length ?? 0) > 28);

	function toggleExpanded() {
		expanded = !expanded;
	}

	async function handleRefresh() {
		await refreshDiscoverRadio(seedType, seedId);
	}
</script>

{#if section}
	<div class="w-full">
		<button
			type="button"
			class="group flex w-full flex-col gap-2.5 rounded-box border bg-base-200 p-3 text-left cursor-pointer
				transition-[background-color,border-color,transform] duration-150
				hover:bg-neutral motion-safe:hover:-translate-y-px xl:p-3.5
				{expanded ? 'border-action-edge' : soundSeeded ? 'border-secondary' : 'border-edge'}"
			onclick={toggleExpanded}
			aria-expanded={expanded}
			aria-label="{section.title} radio. {albumCount
				? `${albumCount} album${albumCount === 1 ? '' : 's'}.`
				: 'Tracks load when you press Play all.'} {expanded ? 'Collapse' : 'Expand'} to browse."
		>
			{#if soundSeeded}
				<div class="flex w-full items-center">
					<Tape look="embossed" class="w-fit">Found by sound</Tape>
				</div>
			{/if}

			<div class="flex w-full items-center gap-3 xl:gap-4">
				{#if uniqueAlbums.length >= 3}
					<div class="dn-radio-stack size-20 shrink-0 xl:size-24" data-art="stack">
						{#each uniqueAlbums as album, i (`${album.musicbrainz_id || album.local_id || album.title}-${i}`)}
							<div class="dn-radio-sleeve dn-radio-sleeve--{i} sleeve-shadow">
								<AlbumImage
									mbid={album.musicbrainz_id || ''}
									alt={album.title}
									size="full"
									requestSize={250}
									rounded="none"
									className="h-full w-full"
									customUrl={album.cover_url || null}
								/>
							</div>
						{/each}
					</div>
				{:else if featuredAlbum}
					<div
						class="relative size-20 shrink-0 overflow-hidden rounded-md border border-edge bg-base-300 sleeve-shadow xl:size-24"
						data-art="album"
					>
						<AlbumImage
							mbid={featuredAlbum.musicbrainz_id || ''}
							alt={featuredAlbum.title}
							size="full"
							requestSize={250}
							rounded="none"
							className="h-full w-full"
							customUrl={featuredAlbum.cover_url || null}
						/>
					</div>
				{:else if seedType === 'artist' && seedId}
					<div
						class="relative flex size-20 shrink-0 items-center justify-center xl:size-24"
						data-art="artist"
					>
						<ArtistImage
							mbid={seedId}
							alt={section.title}
							size="full"
							requestSize={250}
							rounded="full"
							className="aspect-square h-full w-full border border-edge"
						/>
					</div>
				{:else}
					<div
						class="relative size-20 shrink-0 overflow-hidden rounded-md border border-edge xl:size-24"
						data-art="placeholder"
					>
						<CoverPlaceholder id={seedId} name={section.title} />
					</div>
				{/if}

				<div class="flex min-w-0 flex-1 flex-col gap-1.5">
					<h3
						class="font-display uppercase text-base-content break-words {longTitle
							? 'text-base leading-snug'
							: 'text-lg leading-tight sm:text-xl'}"
					>
						{section.title}
					</h3>
					<p class="inline-flex items-center gap-1.5 font-mono text-xs tabular-nums text-muted">
						<Radio class="size-3.5 shrink-0" aria-hidden="true" />
						<span>
							{albumCount ? `${albumCount} album${albumCount === 1 ? '' : 's'}` : 'Ready to play'}
						</span>
					</p>
				</div>

				<span
					class="flex size-8 shrink-0 items-center justify-center rounded-full border transition-colors
						{expanded
						? 'border-action-edge bg-action text-action-content'
						: 'border-edge bg-base-300 text-base-content group-hover:border-action-edge group-hover:bg-action group-hover:text-action-content'}"
					aria-hidden="true"
				>
					<ChevronDown
						class="size-4 transition-transform duration-200 {expanded ? 'rotate-180' : ''}"
					/>
				</span>
			</div>
		</button>
	</div>

	{#if expanded}
		<div transition:slide={{ duration: 260 }} class="col-span-full overflow-hidden">
			<Card variant="bordered" padding="md" class="mt-3">
				<div class="mb-4 flex flex-wrap items-center justify-between gap-3">
					<p class="text-sm text-muted">
						{#if albumCount}
							Play the station, or download any albums you're missing.
						{:else if radioQuery.isFetching}
							Finding albums for this station...
						{:else}
							The complete track list is built when you press play.
						{/if}
					</p>
					<div class="flex items-center gap-2">
						<DiscoveryShelfActions
							{section}
							sectionKey="radio_sections"
							seed={{
								seed_type:
									seedType === 'genre' ? 'genre' : seedType === 'album' ? 'album' : 'artist',
								seed_id: seedId
							}}
						/>
						<Button
							variant="ghost"
							size="sm"
							icon={RefreshCw}
							loading={radioQuery.isFetching}
							onclick={handleRefresh}
						>
							Refresh
						</Button>
					</div>
				</div>
				{#if albumCount}<HomeSection
						madeFrom="discover_shelf"
						{section}
						showFallback={false}
					/>{/if}
			</Card>
		</div>
	{/if}
{/if}

<style>
	.dn-radio-stack {
		position: relative;
	}
	.dn-radio-sleeve {
		position: absolute;
		width: 76%;
		aspect-ratio: 1;
		overflow: hidden;
		border: 1px solid var(--dn-edge);
		border-radius: 0.25rem;
		background-color: var(--color-base-300);
	}
	.dn-radio-sleeve--2 {
		top: 0;
		right: 0;
		z-index: 1;
	}
	.dn-radio-sleeve--1 {
		top: 12%;
		right: 12%;
		z-index: 2;
	}
	.dn-radio-sleeve--0 {
		bottom: 0;
		left: 0;
		z-index: 3;
	}
</style>
