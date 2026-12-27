<!--
	Station steering ("Found by sound", "More like this", "Not this") and
	station / Queue DJ Scout Keep controls. Shared between the desktop player
	bar's top-left perched tab (`layout="bar"`) and the mobile Now Playing
	sheet's inline steering card (`layout="sheet"`).
-->
<script lang="ts">
	import { Ban, Check, Download, Plus } from 'lucide-svelte';
	import {
		isStationItem,
		playingStation,
		steerRadio
	} from '$lib/features/player/playback/launchRadio';
	import { createKeepActions, keepTargetFor } from '$lib/features/player/state/keepTrack.svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { keepButtonLabel } from '$lib/features/player/state/playerBarHelpers';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Tape from '$lib/ui/Tape.svelte';

	interface Props {
		layout?: 'bar' | 'sheet';
	}

	let { layout = 'bar' }: Props = $props();

	const onStation = $derived(playingStation() !== null);
	const stationItem = $derived.by(() => {
		const item = onStation ? playerStore.currentQueueItem : null;
		return item && isStationItem(item) ? item : null;
	});
	const scoutItem = $derived.by(() => {
		if (stationItem) return null;
		const item = playerStore.currentQueueItem;
		return item?.djMode === 'scout' ? item : null;
	});
	const actionableItem = $derived(stationItem ?? scoutItem);
	const reason = $derived(stationItem?.reason ?? null);
	const bySound = $derived(!!reason?.seed_track_id);
	const steerable = $derived(stationItem?.sourceType === 'local' && !!stationItem.trackSourceId);
	const keepWhat = $derived(keepTargetFor(actionableItem, Boolean(scoutItem)));
	const keepActions = createKeepActions();
	const kept = $derived(keepActions.isKept(keepWhat));
	let steering = $state<'more_like' | 'not_this' | null>(null);

	const visible = $derived(
		Boolean(
			(stationItem && (bySound || reason || steerable || keepWhat)) || (scoutItem && keepWhat)
		)
	);

	async function steer(kind: 'more_like' | 'not_this'): Promise<void> {
		if (!stationItem || steering) return;
		steering = kind;
		try {
			await steerRadio(kind, stationItem);
		} finally {
			steering = null;
		}
	}

	function keep(): void {
		keepActions.trigger(actionableItem, keepWhat);
	}
</script>

{#if visible}
	{#if layout === 'bar'}
		<div class="dn-player__station">
			{#if stationItem && (bySound || reason)}
				<p class="dn-player__station-why">
					{#if bySound}
						<Tape look="embossed" size="sm">Found by sound</Tape>
					{/if}
					{#if reason}
						<span class="truncate" title={reason.line}>{reason.line}</span>
					{/if}
				</p>
			{:else if scoutItem?.djTrace}
				<p class="dn-player__station-why">
					<Tape look="embossed" size="sm">Scout</Tape>
					<span class="truncate" title={scoutItem.djTrace}>{scoutItem.djTrace}</span>
				</p>
			{/if}
			{#if steerable}
				<Button
					variant="neutral"
					size="xs"
					icon={Plus}
					loading={steering === 'more_like'}
					disabled={steering !== null}
					class="dn-player__tab"
					onclick={() => void steer('more_like')}
				>
					More like this
				</Button>
				<Button
					variant="neutral"
					size="xs"
					icon={Ban}
					loading={steering === 'not_this'}
					disabled={steering !== null}
					class="dn-player__tab"
					onclick={() => void steer('not_this')}
				>
					Not this
				</Button>
			{:else if keepWhat}
				<Button
					variant="primary"
					size="xs"
					icon={kept ? Check : keepWhat.addLocalAlbum ? Plus : Download}
					disabled={kept}
					class="dn-player__tab"
					onclick={keep}
				>
					{keepButtonLabel(Boolean(keepWhat.addLocalAlbum), kept, authStore.restricted)}
				</Button>
			{/if}
		</div>
	{:else}
		<div class="flex flex-col gap-2.5 rounded-box border border-edge bg-base-200 p-3">
			{#if stationItem && (bySound || reason)}
				<p class="flex flex-wrap items-center gap-1.5 text-xs text-muted">
					{#if bySound}<Tape look="embossed" size="sm">Found by sound</Tape>{/if}
					{#if reason}<span>{reason.line}</span>{/if}
				</p>
			{:else if scoutItem?.djTrace}
				<p class="flex flex-wrap items-center gap-1.5 text-xs text-muted">
					<Tape look="embossed" size="sm">Scout</Tape>
					<span>{scoutItem.djTrace}</span>
				</p>
			{/if}
			{#if steerable || keepWhat}
				<div class="flex flex-wrap gap-2">
					{#if steerable}
						<Button
							variant="neutral"
							size="sm"
							icon={Plus}
							loading={steering === 'more_like'}
							disabled={steering !== null}
							class="min-h-11 flex-1"
							onclick={() => void steer('more_like')}
						>
							More like this
						</Button>
						<Button
							variant="neutral"
							size="sm"
							icon={Ban}
							loading={steering === 'not_this'}
							disabled={steering !== null}
							class="min-h-11 flex-1"
							onclick={() => void steer('not_this')}
						>
							Not this
						</Button>
					{:else if keepWhat}
						<Button
							variant="primary"
							size="sm"
							icon={kept ? Check : keepWhat.addLocalAlbum ? Plus : Download}
							disabled={kept}
							class="min-h-11 w-full"
							onclick={keep}
						>
							{keepButtonLabel(Boolean(keepWhat.addLocalAlbum), kept, authStore.restricted)}
						</Button>
					{/if}
				</div>
			{/if}
		</div>
	{/if}
{/if}

<style>
	/* A station's line and its steering, perched on the bar's top-left edge
	   mirroring Close player on the top-right so the bar keeps its fixed height. */
	.dn-player__station {
		position: absolute;
		bottom: 100%;
		left: 1rem;
		display: flex;
		max-width: min(calc(100% - 11rem), 44rem);
	}
	.dn-player__station :global(.dn-player__tab) {
		flex: none;
		border-bottom-width: 0;
		border-bottom-right-radius: 0;
		border-bottom-left-radius: 0;
	}
	.dn-player__station :global(.dn-player__tab:is(:hover, :focus-visible)) {
		position: relative;
		z-index: 1;
	}
	.dn-player__station > :global(* + *) {
		margin-left: -1px;
	}
	.dn-player__station-why {
		display: flex;
		min-width: 0;
		height: var(--ms-player-tabs-height);
		align-items: center;
		gap: 0.375rem;
		margin: 0;
		padding: 0 0.5rem;
		border: 1px solid var(--dn-edge);
		border-bottom-width: 0;
		border-radius: var(--radius-field) var(--radius-field) 0 0;
		background: var(--color-base-200);
		font-size: 0.75rem;
		color: var(--dn-muted);
	}
	.dn-player__station-why :global(.dn-tape) {
		flex: none;
	}
</style>
