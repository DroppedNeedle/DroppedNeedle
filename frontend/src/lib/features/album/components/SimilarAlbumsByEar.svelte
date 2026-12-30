<!--
	Acoustically similar albums from the user's library, found by how the files
	sound. Works on both matched MusicBrainz album pages and unmatched local-only
	albums whenever sound analysis is on and the album has neighbours.
-->
<script lang="ts">
	import { AudioWaveform } from 'lucide-svelte';
	import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
	import { getSimilarAlbumsByEarQuery } from '$lib/features/sound/queries/soundQueries.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import MediaTile from '$lib/media/MediaTile.svelte';
	import Button from '$lib/ui/Button.svelte';
	import HorizontalCarousel from '$lib/ui/HorizontalCarousel.svelte';
	import SectionHead from '$lib/ui/SectionHead.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { albumHref, localAlbumHref } from '$lib/utils/entityRoutes';

	interface Props {
		albumId: string;
		enabled?: boolean;
	}

	let { albumId, enabled = true }: Props = $props();

	const integrations = useIntegrationStatus();
	const query = getSimilarAlbumsByEarQuery(
		() => albumId,
		() => 'mine',
		() => enabled && Boolean(albumId) && integrations.current.sound_analysis
	);

	const albums = $derived(query.data?.albums ?? []);
	const mapHref = $derived(withBasePath(`/sound?tab=map&album=${encodeURIComponent(albumId)}`));
	const CLOSENESS_LABEL = {
		very_close: 'Very close',
		close: 'Close',
		further: 'Nearby'
	} as const;
</script>

{#if integrations.current.sound_analysis && albums.length > 0}
	<section class="mb-8" aria-label="Similar albums by ear">
		<SectionHead title="Similar albums by ear">
			{#snippet chips()}
				<StatusChip tone="sound" icon={AudioWaveform}>By ear</StatusChip>
			{/snippet}
			{#snippet actions()}
				<Button variant="caps-link" size="sm" href={mapHref}>View on Map</Button>
			{/snippet}
		</SectionHead>
		<HorizontalCarousel>
			{#each albums as item (item.album_id)}
				{@const href = item.release_group_mbid
					? albumHref(item.release_group_mbid)
					: localAlbumHref(item.album_id)}
				<div class="w-36 shrink-0">
					<MediaTile title={item.title} {href}>
						{#snippet art()}
							<AlbumImage
								albumId={item.album_id}
								mbid={item.release_group_mbid ?? ''}
								artMissing={item.art_missing}
								alt={item.title}
								size="full"
								requestSize={250}
								rounded="none"
								className="h-full w-full"
							/>
						{/snippet}
						{#snippet meta()}
							<span class="flex min-w-0 items-baseline">
								<span class="min-w-0 truncate">{item.artist_name}</span>
								<span class="shrink-0" aria-hidden="true">&nbsp;·&nbsp;</span>
								<span class="shrink-0 text-secondary">{CLOSENESS_LABEL[item.closeness]}</span>
							</span>
						{/snippet}
					</MediaTile>
				</div>
			{/each}
		</HorizontalCarousel>
	</section>
{/if}
