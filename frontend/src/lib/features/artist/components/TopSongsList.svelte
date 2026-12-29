<script lang="ts">
	import { profileHref } from '$lib/features/settings/state/settingsPages';
	import type { TopSong, ResolvedTrack } from '$lib/features/artist/queries/types';
	import type { QueueItem, SourceType } from '$lib/features/player/playback/types';
	import { getResolvedTracksQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
	import { getCoverUrl } from '$lib/utils/errorHandling';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import TrackRow from './TrackRow.svelte';

	interface Props {
		songs: TopSong[];
		loading?: boolean;
		configured?: boolean;
		/** The artist whose page this is, which a play from the list says it came from. */
		artistId?: string;
	}

	let { songs, loading = false, configured = true, artistId }: Props = $props();

	function resolveKey(rgMbid: string, disc: number, track: number): string {
		return `${rgMbid}|${disc}|${track}`;
	}

	// Resolving is best effort: a song that does not resolve plays from its preview.
	const resolveQuery = getResolvedTracksQuery(() =>
		songs
			.filter((s) => s.release_group_mbid && s.track_number != null)
			.map((s) => ({
				release_group_mbid: s.release_group_mbid,
				disc_number: s.disc_number ?? 1,
				track_number: s.track_number
			}))
	);
	const resolveMap = $derived<Record<string, ResolvedTrack>>(
		Object.fromEntries(
			(resolveQuery.data?.items ?? []).flatMap((item: ResolvedTrack) =>
				item.source && item.track_source_id && item.release_group_mbid && item.track_number != null
					? [[resolveKey(item.release_group_mbid, item.disc_number ?? 1, item.track_number), item]]
					: []
			)
		)
	);

	function getResolvedTrack(song: TopSong): ResolvedTrack | null {
		if (!song.release_group_mbid || song.track_number == null) return null;
		return (
			resolveMap[resolveKey(song.release_group_mbid, song.disc_number ?? 1, song.track_number)] ??
			null
		);
	}

	function buildQueueItems(startSong: TopSong): { items: QueueItem[]; startIndex: number } {
		const items: QueueItem[] = [];
		let startIndex = 0;

		for (const song of songs) {
			const resolved = getResolvedTrack(song);
			if (!resolved?.source || !resolved?.track_source_id) continue;

			if (song === startSong) startIndex = items.length;

			items.push({
				trackSourceId: resolved.track_source_id,
				trackName: song.title,
				artistName: song.artist_name,
				artistId: artistId || undefined,
				trackNumber: song.track_number ?? 0,
				albumId: song.release_group_mbid ?? '',
				albumName: song.release_name ?? '',
				coverUrl: getCoverUrl(null, song.release_group_mbid ?? ''),
				sourceType: resolved.source as SourceType,
				format: resolved.format ?? undefined,
				duration: resolved.duration ?? undefined,
				playedFrom: { kind: 'artist', id: artistId }
			});
		}

		return { items, startIndex };
	}

	function handlePlay(song: TopSong) {
		const { items, startIndex } = buildQueueItems(song);
		if (items.length > 0) {
			playerStore.playQueue(items, startIndex);
		}
	}
</script>

<div class="flex flex-col min-w-0">
	<h3 class="mb-3 font-mono text-xs font-semibold tracking-[0.14em] text-muted uppercase">
		Popular songs
	</h3>

	{#if loading}
		<div class="space-y-2">
			{#each Array(10) as _, i (`skeleton-${i}`)}
				<div class="flex items-center gap-3 p-2">
					<div class="skeleton w-6 h-4"></div>
					<div class="skeleton w-12 h-12 rounded"></div>
					<div class="flex-1 flex items-center gap-4">
						<div class="skeleton h-4 w-1/2"></div>
						<div class="skeleton h-3 w-1/3 ml-auto"></div>
					</div>
				</div>
			{/each}
		</div>
	{:else if !configured}
		<Card padding="md" class="flex-1 text-center">
			<div class="my-auto">
				<p class="text-muted text-sm">Connect a music service to see popular songs</p>
				<Button variant="primary" size="xs" href={profileHref('my-listenbrainz')} class="mt-2">
					Configure
				</Button>
			</div>
		</Card>
	{:else if songs.length === 0}
		<Card padding="md" class="flex-1 text-center">
			<p class="my-auto text-muted text-sm">No song data available</p>
		</Card>
	{:else}
		<div class="space-y-1">
			{#each songs as song, i (song.recording_mbid || `song-${i}`)}
				<TrackRow
					{song}
					position={i + 1}
					showPreview={true}
					resolvedTrack={getResolvedTrack(song)}
					onPlay={() => handlePlay(song)}
				/>
			{/each}
		</div>
	{/if}
</div>
