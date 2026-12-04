<!--
	The person's smart playlists on the Playlists page, as rows like the
	page's other lists. With none saved, only the heading and its button
	show.
-->
<script lang="ts">
	import { Plus } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SectionHead from '$lib/ui/SectionHead.svelte';
	import { getSmartPlaylistsQuery } from '../queries/smart.svelte';
	import PlaylistRowSkeleton from './PlaylistRowSkeleton.svelte';
	import SmartPlaylistEditor from './SmartPlaylistEditor.svelte';
	import SmartPlaylistRow from './SmartPlaylistRow.svelte';

	const lists = getSmartPlaylistsQuery();
	let creating = $state(false);
</script>

<section aria-label="Smart playlists">
	<SectionHead title="Smart playlists">
		{#snippet chips()}
			{#if lists.data?.length}
				<span class="pl-smart-count">{lists.data.length}</span>
			{/if}
		{/snippet}
		{#snippet actions()}
			<Button
				variant="outline"
				size="sm"
				icon={Plus}
				class="max-sm:hidden"
				onclick={() => (creating = true)}
			>
				New smart playlist
			</Button>
			<IconButton
				variant="outline"
				size="sm"
				icon={Plus}
				label="New smart playlist"
				class="sm:hidden"
				onclick={() => (creating = true)}
			/>
		{/snippet}
	</SectionHead>
	<QueryBoundary query={lists} what="your smart playlists">
		{#snippet loading()}
			<div class="pl-smart-rows" role="status" aria-label="Loading smart playlists">
				<PlaylistRowSkeleton />
				<PlaylistRowSkeleton />
			</div>
		{/snippet}
		{#snippet children(items)}
			{#if items.length > 0}
				<div class="pl-smart-rows">
					{#each items as playlist (playlist.id)}
						<SmartPlaylistRow {playlist} />
					{/each}
				</div>
			{/if}
		{/snippet}
	</QueryBoundary>
</section>
{#if creating}
	<SmartPlaylistEditor onclose={() => (creating = false)} />
{/if}

<style>
	.pl-smart-count {
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 700;
		letter-spacing: 0.12em;
		color: var(--dn-muted);
	}

	/* the page's row grid: one across a phone, up to four on a wide screen */
	.pl-smart-rows {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 0.375rem 0.75rem;
	}
	@media (min-width: 768px) {
		.pl-smart-rows {
			grid-template-columns: repeat(2, minmax(0, 1fr));
		}
	}
	@media (min-width: 1100px) {
		.pl-smart-rows {
			grid-template-columns: repeat(3, minmax(0, 1fr));
		}
	}
	@media (min-width: 1400px) {
		.pl-smart-rows {
			grid-template-columns: repeat(4, minmax(0, 1fr));
		}
	}
</style>
