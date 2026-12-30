<!--
	Drawer Queue tab while playing on a remote Sonos speaker: shows room status,
	volume control, and the shared QueueRows list with jump/reorder/remove.
-->
<script lang="ts">
	import { Speaker, Volume2, VolumeX } from 'lucide-svelte';
	import QueueRows from '$lib/features/player/components/QueueRows.svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import { speakersStore } from '../state/speakers.svelte';

	const session = $derived(speakersStore.session);
	const items = $derived(playerStore.queue);
	const current = $derived(session?.current_index ?? 0);
	const volume = $derived(session?.muted ? 0 : (session?.volume ?? 0));
</script>

<div class="flex min-h-0 flex-1 flex-col">
	{#if session}
		<div class="flex flex-col gap-2.5 border-b border-line bg-base-200 px-3.5 py-3">
			<div class="flex items-center justify-between gap-2">
				<div class="flex min-w-0 items-center gap-2">
					<Speaker class="size-4 shrink-0 text-primary" aria-hidden="true" />
					<span class="truncate text-sm font-semibold">{session.room_name}</span>
				</div>
				<span class="shrink-0 font-mono text-xs text-muted tabular-nums">
					48 kHz / {session.max_bit_depth}-bit max
				</span>
			</div>

			<div class="flex items-center gap-2">
				<IconButton
					size="xs"
					icon={session.muted || volume === 0 ? VolumeX : Volume2}
					label={session.muted ? 'Unmute speaker' : 'Mute speaker'}
					class="min-h-11 min-w-11 shrink-0"
					onclick={() => speakersStore.toggleMute()}
				/>
				<input
					type="range"
					class="dn-range min-w-0 flex-1"
					style:--fill="{volume}%"
					min="0"
					max="100"
					value={volume}
					aria-label="Sonos room volume"
					oninput={(event) => speakersStore.setVolume(Number(event.currentTarget.value))}
				/>
				<span class="w-9 text-right font-mono text-xs text-muted tabular-nums">{volume}%</span>
			</div>

			<div class="flex flex-wrap items-center gap-2">
				<Button
					variant="neutral"
					size="xs"
					class="min-h-11 max-w-full"
					disabled={speakersStore.busy}
					onclick={() => speakersStore.switchToBrowser()}
				>
					Play in this browser
				</Button>
				<Button
					variant="ghost"
					size="xs"
					class="min-h-11 max-w-full"
					disabled={speakersStore.busy}
					onclick={() => speakersStore.releaseControl()}
				>
					<span class="truncate">Let {session.room_name} play on by itself</span>
				</Button>
			</div>
		</div>
	{/if}

	<div class="min-h-0 flex-1">
		<QueueRows
			{items}
			{current}
			playing={Boolean(session?.playing)}
			label="Sonos speaker queue"
			keyOf={(pos) => items[pos]?.entryId ?? pos}
			onplay={(pos) => speakersStore.jumpTo(pos)}
			onmove={(from, to) => void speakersStore.moveTrack(from, to)}
			onremove={(pos) => void speakersStore.removeTrackAt(pos)}
			removable={(pos) => pos > current}
		/>
	</div>
</div>
