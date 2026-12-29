<!--
	3 zero-friction 1-click "Suggested Trips" slips for Sonic Journeys empty state.
	Computed straight from the caller's own 2D Sound Map + Now Playing and hydrated
	via one batched map/inspect request.
-->
<script lang="ts">
	import { ArrowRight, RefreshCw } from 'lucide-svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';

	export interface JourneyPickedTrack {
		id: string;
		title: string;
		artist_name: string;
		album_id: string;
		release_group_mbid?: string | null;
		cover_url?: string | null;
		art_missing?: boolean;
	}

	export interface HydratedSuggestedTrip {
		key: string;
		kind: 'now_playing' | 'crossing';
		fromRegion: string;
		toRegion: string;
		from: JourneyPickedTrack;
		to: JourneyPickedTrack;
	}

	interface Props {
		trips: readonly HydratedSuggestedTrip[];
		onpick: (trip: HydratedSuggestedTrip) => void;
		onshuffle?: () => void;
	}

	let { trips, onpick, onshuffle }: Props = $props();
</script>

<section class="space-y-3" aria-label="Suggested sonic journeys">
	<div class="flex flex-wrap items-center justify-between gap-2">
		<p class="font-mono text-xs font-semibold uppercase tracking-[0.1em] text-muted">
			Suggested trips
			<span aria-hidden="true">&nbsp;·&nbsp;</span>
			One-click crossings from your library
		</p>
		{#if onshuffle}
			<Button variant="ghost" size="xs" icon={RefreshCw} onclick={onshuffle}>
				Shuffle trips
			</Button>
		{/if}
	</div>

	<div class="grid grid-cols-1 gap-3 md:grid-cols-3">
		{#each trips as trip (trip.key)}
			<Card variant="bordered" padding="none" class="overflow-hidden">
				<button type="button" class="dn-trip-btn" onclick={() => onpick(trip)}>
					<span class="dn-trip-btn__kicker">
						<span>{trip.kind === 'now_playing' ? 'Now playing' : trip.fromRegion}</span>
						<ArrowRight class="size-3 shrink-0" aria-hidden="true" />
						<span class="sr-only"> to </span>
						<span>{trip.toRegion}</span>
					</span>

					<span class="dn-trip-btn__stops">
						<span class="dn-trip-btn__stop">
							<span class="size-10 shrink-0 overflow-hidden border border-line">
								<AlbumImage
									albumId={trip.from.album_id}
									mbid={trip.from.release_group_mbid ?? ''}
									customUrl={trip.from.cover_url ?? null}
									artMissing={trip.from.art_missing}
									alt={trip.from.title}
									size="xs"
									rounded="none"
									className="h-full w-full"
								/>
							</span>
							<span class="min-w-0 flex-1 text-left">
								<span class="block truncate text-sm font-semibold text-base-content">
									{trip.from.title}
								</span>
								<span class="block truncate text-xs text-muted">{trip.from.artist_name}</span>
							</span>
						</span>

						<span class="dn-trip-btn__rail" aria-hidden="true"></span>

						<span class="dn-trip-btn__stop">
							<span class="size-10 shrink-0 overflow-hidden border border-line">
								<AlbumImage
									albumId={trip.to.album_id}
									mbid={trip.to.release_group_mbid ?? ''}
									customUrl={trip.to.cover_url ?? null}
									artMissing={trip.to.art_missing}
									alt={trip.to.title}
									size="xs"
									rounded="none"
									className="h-full w-full"
								/>
							</span>
							<span class="min-w-0 flex-1 text-left">
								<span class="block truncate text-sm font-semibold text-base-content">
									{trip.to.title}
								</span>
								<span class="block truncate text-xs text-muted">{trip.to.artist_name}</span>
							</span>
						</span>
					</span>
				</button>
			</Card>
		{/each}
	</div>
</section>

<style>
	.dn-trip-btn {
		display: flex;
		width: 100%;
		height: 100%;
		flex-direction: column;
		gap: 0.625rem;
		padding: 0.75rem;
		text-align: left;
		color: inherit;
		background: transparent;
		cursor: pointer;
		transition: background-color 150ms;
	}
	.dn-trip-btn:hover {
		background-color: var(--color-neutral);
	}
	.dn-trip-btn:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: -2px;
	}
	.dn-trip-btn__kicker {
		display: inline-flex;
		align-items: center;
		gap: 0.375rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 700;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--color-secondary);
	}
	.dn-trip-btn__stops {
		display: flex;
		flex-direction: column;
		gap: 0.375rem;
		width: 100%;
	}
	.dn-trip-btn__stop {
		display: flex;
		align-items: center;
		gap: 0.625rem;
		min-width: 0;
	}
	.dn-trip-btn__rail {
		width: 1px;
		height: 0.625rem;
		margin-left: 1.25rem;
		background-color: var(--dn-line);
	}
</style>
