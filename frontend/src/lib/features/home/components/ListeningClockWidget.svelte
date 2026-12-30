<!--
	Ultra-light Home board Listening Clock card (Built-in `listening_clock`).
	Stays slim for Home's bundle budget: shows the caller's current circadian
	slot, top sound tags / shift summary, 1-click "Play for Right Now" radio,
	and a direct "Open Sound" link. Only queries /api/v3/sound/clock when sound
	analysis is enabled.
-->
<script lang="ts">
	import { ArrowUpRight, Clock, Radio } from 'lucide-svelte';
	import { getApiUrl } from '$lib/api/api-utils';
	import type { components } from '$lib/api/v3/openapi';
	import { libraryCoverPath } from '$lib/features/library/queries/LocalV3Adapters';
	import type { QueueItem } from '$lib/features/player/playback/types';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { useIntegrationStatus } from '../queries/home.svelte';
	import {
		createHomeClockRightNowMutation,
		getHomeListeningClockQuery
	} from '../queries/listeningClock.svelte';

	type TimeSlot = components['schemas']['TimeSlot'];
	type SoundTrackItem = components['schemas']['SoundTrackItem'];

	const SLOT_INFO: Record<TimeSlot, { label: string; hours: string }> = {
		morning: { label: 'Morning', hours: '05:00 - 10:59' },
		afternoon: { label: 'Afternoon', hours: '11:00 - 16:59' },
		evening: { label: 'Evening', hours: '17:00 - 21:59' },
		late_night: { label: 'Late night', hours: '22:00 - 04:59' }
	};

	const integrations = useIntegrationStatus();
	const soundEnabled = $derived(Boolean(integrations.current.sound_analysis));

	const clockQuery = getHomeListeningClockQuery(() => soundEnabled);
	const rightNowMutation = createHomeClockRightNowMutation();
	const starting = $derived(rightNowMutation.isPending);

	function toQueueItem(track: SoundTrackItem): QueueItem {
		const coverPath = libraryCoverPath(track.album_id, track.art_missing);
		return {
			sourceType: 'local',
			trackSourceId: track.track_id,
			trackName: track.title,
			artistName: track.artist_name,
			artistId: track.artist_id ?? undefined,
			trackNumber: track.track_number ?? 0,
			discNumber: track.disc_number ?? 1,
			albumName: track.album_title ?? '',
			albumId: track.album_id,
			localAlbumId: track.album_id,
			coverUrl: coverPath ? getApiUrl(coverPath) : null,
			coverRemoteUrl: null,
			artMissing: track.art_missing,
			availableSources: ['local'],
			duration: track.duration_seconds ?? undefined,
			playedFrom: { kind: 'library' }
		};
	}

	async function playRightNow(timezone: string) {
		if (rightNowMutation.isPending) return;
		try {
			const res = await rightNowMutation.mutateAsync({ tz: timezone || null, limit: 25 });
			const playable = res.tracks.filter((t) => t.playable);
			if (playable.length === 0) {
				toastStore.show({
					message: 'Need at least 20 analysed plays before Right Now radio can run',
					type: 'info'
				});
				return;
			}
			playerStore.playQueue(playable.map(toQueueItem), 0, false);
			toastStore.show({
				message: `Playing ${SLOT_INFO[res.current_slot].label} radio (${playable.length} tracks)`,
				type: 'success'
			});
		} catch (error) {
			toastStore.fromError(error, "Couldn't start Right Now circadian radio");
		}
	}

	const soundHref = withBasePath('/sound?tab=clock');
</script>

<Card variant="bordered" padding="md" as="section" aria-label="Listening Clock">
	<div class="dn-home-clock">
		<div class="flex flex-wrap items-center justify-between gap-2">
			<span class="dn-home-clock__kicker">
				<Clock class="size-3.5 text-secondary" aria-hidden="true" />
				Listening clock
			</span>
			<Button variant="caps-link" size="xs" icon={ArrowUpRight} href={soundHref}>
				Open Sound
			</Button>
		</div>

		{#if !soundEnabled}
			<p class="text-sm text-muted">
				Turn on Sound Analysis in Settings to unlock your private time-of-day mixes and circadian
				radio.
			</p>
		{:else if clockQuery.isPending}
			<div class="space-y-2" role="status" aria-label="Loading listening clock">
				<div class="skeleton h-5 w-40"></div>
				<div class="skeleton h-4 w-3/4"></div>
			</div>
		{:else if clockQuery.data}
			{@const clock = clockQuery.data}
			{@const slotInfo = SLOT_INFO[clock.current_slot]}
			{@const activeSlot = clock.slots.find((s) => s.slot === clock.current_slot)}
			{@const canPlay = clock.status.state === 'ready' || clock.status.analysed_plays >= 20}
			<div class="space-y-2">
				<div class="flex flex-wrap items-baseline justify-between gap-2">
					<h2 class="text-lg font-bold text-base-content">{slotInfo.label}</h2>
					<span class="font-mono text-xs tabular-nums text-muted">{slotInfo.hours}</span>
				</div>
				{#if clock.status.state === 'ready' && clock.status.shift_summary}
					<p class="text-sm text-muted">{clock.status.shift_summary}</p>
				{:else if clock.status.state === 'steady'}
					<p class="text-sm text-muted">
						Steady taste across {clock.status.analysed_plays.toLocaleString()} analysed plays.
					</p>
				{:else if clock.status.state === 'collecting'}
					<p class="text-sm text-muted">
						Learning your day ({clock.status.analysed_plays.toLocaleString()} /
						{clock.status.needed_plays.toLocaleString()} analysed plays).
					</p>
				{/if}

				{#if activeSlot && activeSlot.top_tags.length > 0}
					<div class="flex flex-wrap gap-1.5">
						{#each activeSlot.top_tags.slice(0, 4) as tag (tag)}
							<StatusChip tone="sound" size="xs">{tag}</StatusChip>
						{/each}
					</div>
				{/if}
			</div>

			<div class="flex flex-wrap items-center gap-2 pt-1">
				<Button
					variant="primary"
					size="sm"
					icon={Radio}
					disabled={!canPlay}
					loading={starting}
					onclick={() => void playRightNow(clock.timezone)}
				>
					Play for Right Now
				</Button>
			</div>
		{:else if clockQuery.isError}
			<div class="flex flex-wrap items-center justify-between gap-2" role="alert">
				<p class="text-sm text-muted">Couldn't load your listening clock.</p>
				<Button variant="outline" size="xs" onclick={() => void clockQuery.refetch()}>
					Retry
				</Button>
			</div>
		{:else}
			<p class="text-sm text-muted">
				Your private listening clock is warming up. Open Sound to check analysis progress.
			</p>
		{/if}
	</div>
</Card>

<style>
	.dn-home-clock {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}
	.dn-home-clock__kicker {
		display: inline-flex;
		align-items: center;
		gap: 0.375rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 700;
		letter-spacing: 0.1em;
		text-transform: uppercase;
		color: var(--color-secondary);
	}
</style>
