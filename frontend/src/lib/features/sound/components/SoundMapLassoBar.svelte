<!--
	Lasso selection bar and expandable 1-click exclude manifest for the 2D Sound Map.
-->
<script lang="ts">
	import { ChevronDown, ChevronUp, ListPlus, Radio, X } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import SelectionBar from '$lib/ui/SelectionBar.svelte';
	import type { SoundMapAlbumDetail } from '../queries/soundQueries.svelte';

	interface Props {
		lassoIds: readonly string[];
		lassoTrackCount: number;
		showManifest: boolean;
		detailCache: ReadonlyMap<string, SoundMapAlbumDetail>;
		playBusy: boolean;
		saveBusy: boolean;
		ontogglemanifest: () => void;
		onplayradio: () => void;
		onsaveplaylist: () => void;
		onremovealbum: (albumId: string) => void;
		onclear: () => void;
	}

	let {
		lassoIds,
		lassoTrackCount,
		showManifest,
		detailCache,
		playBusy,
		saveBusy,
		ontogglemanifest,
		onplayradio,
		onsaveplaylist,
		onremovealbum,
		onclear
	}: Props = $props();
</script>

<div class="space-y-2">
	<SelectionBar
		count={lassoIds.length}
		statusText="{lassoIds.length.toLocaleString()} {lassoIds.length === 1
			? 'album'
			: 'albums'} · {lassoTrackCount.toLocaleString()} {lassoTrackCount === 1
			? 'track'
			: 'tracks'}"
		label="Lassoed albums"
		{onclear}
	>
		{#snippet actions()}
			<Button
				variant="ghost"
				size="sm"
				icon={showManifest ? ChevronUp : ChevronDown}
				aria-expanded={showManifest}
				onclick={ontogglemanifest}
			>
				Manifest
			</Button>
			<Button variant="primary" size="sm" icon={Radio} loading={playBusy} onclick={onplayradio}>
				Play radio
			</Button>
			<Button
				variant="outline"
				size="sm"
				icon={ListPlus}
				loading={saveBusy}
				onclick={onsaveplaylist}
			>
				Save playlist
			</Button>
		{/snippet}
	</SelectionBar>

	{#if showManifest}
		<Card variant="bordered" padding="sm" as="section" aria-label="Lasso manifest">
			<ul class="dn-lasso-manifest">
				{#each lassoIds.slice(0, 20) as albumId (albumId)}
					{@const item = detailCache.get(albumId)}
					<li class="dn-lasso-manifest__row">
						<div class="min-w-0 flex-1">
							<span class="block truncate text-xs font-semibold text-base-content">
								{item?.title ?? 'Album'}
							</span>
							{#if item?.artist_name}
								<span class="block truncate text-xs text-muted">{item.artist_name}</span>
							{/if}
						</div>
						<IconButton
							variant="ghost"
							size="xs"
							icon={X}
							label="Exclude {item?.title ?? 'album'} from lasso"
							onclick={() => onremovealbum(albumId)}
						/>
					</li>
				{/each}
			</ul>
			{#if lassoIds.length > 20}
				<p class="mt-2 font-mono text-xs text-muted">
					Showing first 20 of {lassoIds.length.toLocaleString()} lassoed albums.
				</p>
			{/if}
		</Card>
	{/if}
</div>

<style>
	.dn-lasso-manifest {
		margin: 0;
		padding: 0;
		list-style: none;
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(13rem, 1fr));
		gap: 0.375rem;
		max-height: 12rem;
		overflow-y: auto;
	}
	.dn-lasso-manifest__row {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		padding: 0.25rem 0.5rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-field);
		background-color: var(--color-base-200);
	}
</style>
