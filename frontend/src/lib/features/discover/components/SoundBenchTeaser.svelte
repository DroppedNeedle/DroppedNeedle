<!--
	Compact teaser on /discover pointing into the full /sound hub. Keeps the
	brushed-metal plate and embossed tape from the By Ear instrument without
	duplicating the full bench or stealing Discover's one acid-primary action.
-->
<script lang="ts">
	import type { Snippet } from 'svelte';
	import { AudioWaveform, ArrowUpRight } from 'lucide-svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Panel from '$lib/ui/Panel.svelte';
	import Tape from '$lib/ui/Tape.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import type { SoundBench as Bench } from '../queries/types';

	interface Props {
		bench: Bench;
		head?: Snippet;
	}

	let { bench, head }: Props = $props();

	const seed = $derived(bench.seed ?? null);
	const soundHref = $derived(
		seed
			? withBasePath(`/sound?tab=bench&seed=${encodeURIComponent(seed.track_id)}`)
			: withBasePath('/sound')
	);
</script>

{@render head?.()}
<Panel as="section" look="metal" padding="sm" class="dn-sound-teaser" aria-label="Sound hub">
	<Tape look="embossed" size="sm" class="dn-sound-teaser__tape">Found by sound</Tape>
	<div class="dn-sound-teaser__body">
		<div class="dn-sound-teaser__art">
			{#if seed}
				<AlbumImage
					albumId={seed.album_id}
					artMissing={seed.art_missing}
					alt={seed.album_title ?? seed.title}
					size="sm"
					rounded="none"
					className="h-full w-full"
				/>
			{:else}
				<div class="dn-sound-teaser__icon" aria-hidden="true">
					<AudioWaveform class="size-6" />
				</div>
			{/if}
		</div>
		<div class="min-w-0 flex-1">
			<p class="dn-sound-teaser__title">
				{#if seed}
					Tuned to {seed.title}
				{:else}
					Explore your library by sound
				{/if}
			</p>
			<p class="dn-sound-teaser__meta">
				{#if seed}
					{seed.artist_name}
					<span aria-hidden="true">&nbsp;·&nbsp;</span>
				{/if}
				Sound Map, Journeys, By Ear, Listening Clock and Sound Tags
			</p>
		</div>
		<Button variant="outline" size="sm" icon={ArrowUpRight} href={soundHref} class="shrink-0">
			Open Sound
		</Button>
	</div>
</Panel>

<style>
	:global(.dn-sound-teaser) {
		position: relative;
		margin-top: 0.75rem;
	}
	:global(.dn-sound-teaser__tape) {
		position: absolute;
		top: -0.75rem;
		right: 1.5rem;
	}
	.dn-sound-teaser__body {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.875rem;
		padding: 0.375rem 0.25rem;
	}
	.dn-sound-teaser__art {
		width: 3.5rem;
		height: 3.5rem;
		flex: none;
		overflow: hidden;
		border: 1px solid var(--dn-line);
		background-color: var(--color-base-200);
	}
	.dn-sound-teaser__icon {
		display: grid;
		place-items: center;
		width: 100%;
		height: 100%;
		color: var(--color-secondary);
	}
	.dn-sound-teaser__title {
		margin: 0;
		font-size: 0.9375rem;
		font-weight: 700;
		color: var(--color-base-content);
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.dn-sound-teaser__meta {
		margin: 0.2rem 0 0;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		letter-spacing: 0.06em;
		color: var(--dn-muted);
	}
</style>
