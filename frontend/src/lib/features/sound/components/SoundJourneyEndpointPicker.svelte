<!--
	Unified start/destination track picker for Sonic Journeys (reused for A and B).
	Handles debounced local library track search, popover outside-click/Escape dismiss,
	honest square cover display, and 1-click "Use now playing" shortcut.
-->
<script lang="ts">
	import { Search, X } from 'lucide-svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import { getSoundTrackSearchQuery, type SoundViewScope } from '../queries/soundQueries.svelte';
	import type { JourneyPickedTrack } from './SoundJourneySuggestedTrips.svelte';

	interface Props {
		view: SoundViewScope;
		heading: string;
		searchLabel: string;
		placeholder: string;
		matchesLabel: string;
		clearLabel: string;
		selected: JourneyPickedTrack | null;
		nowPlayingShortcut?: JourneyPickedTrack | null;
		onselect: (track: JourneyPickedTrack) => void;
		onclear: () => void;
	}

	let {
		view,
		heading,
		searchLabel,
		placeholder,
		matchesLabel,
		clearLabel,
		selected,
		nowPlayingShortcut = null,
		onselect,
		onclear
	}: Props = $props();

	const SEARCH_DEBOUNCE_MS = 220;

	let queryText = $state('');
	let debouncedText = $state('');
	let dismissed = $state(false);
	let boxEl = $state<HTMLDivElement | null>(null);

	$effect(() => {
		const raw = queryText;
		dismissed = false;
		const timer = setTimeout(() => (debouncedText = raw), SEARCH_DEBOUNCE_MS);
		return () => clearTimeout(timer);
	});

	const searchQuery = getSoundTrackSearchQuery(
		() => debouncedText,
		() => view
	);

	const showResults = $derived(
		!dismissed && debouncedText.trim().length >= 2 && Boolean(searchQuery.data)
	);

	$effect(() => {
		if (!showResults) return;
		const onPointerDown = (event: PointerEvent) => {
			if (boxEl && !boxEl.contains(event.target as Node)) {
				dismissed = true;
			}
		};
		const onKeyDown = (event: KeyboardEvent) => {
			if (event.key === 'Escape') dismissed = true;
		};
		window.addEventListener('pointerdown', onPointerDown);
		window.addEventListener('keydown', onKeyDown);
		return () => {
			window.removeEventListener('pointerdown', onPointerDown);
			window.removeEventListener('keydown', onKeyDown);
		};
	});

	function pick(track: JourneyPickedTrack) {
		queryText = '';
		debouncedText = '';
		dismissed = true;
		onselect(track);
	}
</script>

<div class="min-w-0 flex-1 space-y-2">
	<div class="flex items-center justify-between gap-2">
		<span class="font-mono text-xs font-semibold uppercase tracking-[0.12em] text-muted">
			{heading}
		</span>
		{#if nowPlayingShortcut}
			<Button variant="caps-link" size="xs" onclick={() => pick(nowPlayingShortcut)}>
				Use now playing
			</Button>
		{/if}
	</div>

	{#if selected}
		<div class="dn-journey-picked">
			<div class="size-10 shrink-0 overflow-hidden border border-line">
				<AlbumImage
					albumId={selected.album_id}
					mbid={selected.release_group_mbid ?? ''}
					customUrl={selected.cover_url ?? null}
					artMissing={selected.art_missing}
					alt={selected.title}
					size="xs"
					rounded="none"
					className="h-full w-full"
				/>
			</div>
			<div class="min-w-0 flex-1">
				<p class="truncate text-sm font-semibold">{selected.title}</p>
				{#if selected.artist_name}
					<p class="truncate text-xs text-muted">{selected.artist_name}</p>
				{/if}
			</div>
			<IconButton icon={X} size="sm" variant="ghost" label={clearLabel} onclick={onclear} />
		</div>
	{:else}
		<div class="relative" bind:this={boxEl}>
			<Input
				type="search"
				size="sm"
				icon={Search}
				label={searchLabel}
				{placeholder}
				bind:value={queryText}
				onfocus={() => (dismissed = false)}
			/>
			{#if showResults && searchQuery.data}
				<div class="dn-journey-popover" role="region" aria-label={matchesLabel}>
					<ul class="dn-journey-results">
						{#each searchQuery.data.items as track (track.id)}
							<li>
								<button
									type="button"
									class="dn-journey-result"
									onclick={() =>
										pick({
											id: track.id,
											title: track.title,
											artist_name: track.artist_name,
											album_id: track.album_id,
											art_missing: track.art_missing
										})}
								>
									<span class="truncate font-semibold">{track.title}</span>
									<span class="truncate text-xs text-muted">{track.artist_name}</span>
								</button>
							</li>
						{:else}
							<li class="px-3 py-2 text-xs text-muted">No matching tracks found.</li>
						{/each}
					</ul>
				</div>
			{/if}
		</div>
	{/if}
</div>

<style>
	.dn-journey-picked {
		display: flex;
		align-items: center;
		gap: 0.625rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-box);
		background-color: var(--color-base-100);
		padding: 0.375rem 0.5rem;
	}
	.dn-journey-popover {
		position: absolute;
		left: 0;
		right: 0;
		top: calc(100% + 0.25rem);
		z-index: 20;
		max-height: 15rem;
		overflow-y: auto;
		border: 1px solid var(--dn-edge);
		border-radius: var(--radius-box);
		background-color: var(--color-base-100);
	}
	.dn-journey-results {
		margin: 0;
		padding: 0.25rem;
		list-style: none;
	}
	.dn-journey-result {
		display: flex;
		width: 100%;
		flex-direction: column;
		align-items: flex-start;
		justify-content: center;
		padding: 0.375rem 0.5rem;
		border-radius: 0.25rem;
		text-align: left;
		cursor: pointer;
	}
	.dn-journey-result:hover {
		background-color: var(--color-base-200);
	}
	@media (pointer: coarse) {
		.dn-journey-result {
			min-height: 2.75rem;
		}
	}
</style>
