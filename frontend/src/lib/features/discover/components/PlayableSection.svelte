<script lang="ts">
	import type { Snippet } from 'svelte';
	import { Download } from 'lucide-svelte';
	import HomeSection from '$lib/features/discover/components/HomeSection.svelte';
	import RadioPlayButton from '$lib/features/discover/components/RadioPlayButton.svelte';
	import DiscoveryBatchModal from '$lib/features/discover/components/DiscoveryBatchModal.svelte';
	import { readonlySet } from '$lib/utils/collections';
	import Button from '$lib/ui/Button.svelte';
	import type {
		RadioSeedItem,
		ChartSection as HomeSectionType
	} from '$lib/features/discover/queries/types';
	import { albumRows } from '$lib/features/discover/components/sectionRows';

	interface Props {
		section: HomeSectionType;
		headerLink?: string | null;
		/** stable section key for batch attribution ("daily_mixes", "fresh_releases", ...) */
		sectionKey?: string;
		downloadable?: boolean;
		/** Smaller tiles, for a shelf that shares its row. */
		compact?: boolean;
		stateLine?: Snippet;
	}

	let {
		section,
		headerLink = null,
		sectionKey = '',
		downloadable = true,
		compact = false,
		stateLine
	}: Props = $props();

	let batchModalOpen = $state(false);

	const albums = $derived(albumRows(section));
	const requestableCount = $derived(albums.filter((a) => a.musicbrainz_id && !a.in_library).length);
	const showDownloadAll = $derived(downloadable && requestableCount > 1);

	const seedItems = $derived.by(() => {
		const items: RadioSeedItem[] = [];
		const seen = readonlySet<string>();
		for (const item of albums) {
			const mbid = item.artist_id;
			if (!mbid || !item.musicbrainz_id || seen.has(item.musicbrainz_id)) continue;
			seen.add(item.musicbrainz_id);
			items.push({
				artist_mbid: mbid,
				artist_name: item.artist_name ?? '',
				album_mbid: item.musicbrainz_id,
				album_name: item.title
			});
		}
		return items;
	});
</script>

<HomeSection madeFrom="discover_shelf" {section} {headerLink} {compact} {stateLine}>
	{#snippet headerActions()}
		<div class="flex items-center gap-1">
			{#if seedItems.length > 0}
				<RadioPlayButton
					seed={{ seed_type: 'items', items: seedItems }}
					size="xs"
					variant="ghost"
					label="Play"
				/>
			{/if}
			{#if showDownloadAll}
				<Button
					variant="ghost"
					size="xs"
					icon={Download}
					title="Request every album in this section as a removable batch"
					onclick={() => (batchModalOpen = true)}
				>
					All
				</Button>
			{/if}
		</div>
	{/snippet}
</HomeSection>

{#if showDownloadAll}
	<DiscoveryBatchModal
		bind:open={batchModalOpen}
		sectionTitle={section.title}
		{sectionKey}
		{albums}
	/>
{/if}
