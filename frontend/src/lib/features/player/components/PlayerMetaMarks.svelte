<!--
	The desktop player bar's track marks: heart and stars, audio quality,
	genre, and the scrobble state. Kept in its own small component so the
	bar stays under the monolith line ceiling.
-->
<script lang="ts">
	import { Check, CircleX, Clock } from 'lucide-svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import type { NowPlaying } from '../playback/types';
	import { playerStore } from '../state/player.svelte';
	import { scrobbleManager } from '../state/scrobble.svelte';
	import PlayerGenre from './PlayerGenre.svelte';
	import PlayerTrackMarks from './PlayerTrackMarks.svelte';
	import SignalPathBadge from './SignalPathBadge.svelte';

	interface Props {
		np: NowPlaying;
		isPreview: boolean;
	}

	let { np, isPreview }: Props = $props();
</script>

<div class="dn-player__marks flex items-center gap-1.5">
	<PlayerTrackMarks class="-ml-1.5 shrink-0" />
	<span class="inline-flex shrink-0">
		<SignalPathBadge
			codec={np.format}
			bitDepth={np.bitDepth}
			bitrate={np.bitRate}
			sampleRate={np.sampleRate}
			audioChannels={np.audioChannels}
			converted={playerStore.converting}
			sourceType={np.sourceType}
			{isPreview}
			compact
			side="above"
		/>
	</span>
	<span class="dn-player__genre hidden min-w-0 empty:hidden lg:inline-flex">
		<PlayerGenre />
	</span>
	{#if scrobbleManager.enabled && scrobbleManager.status !== 'idle'}
		<span class="inline-flex shrink-0" title={scrobbleManager.tooltip}>
			{#if scrobbleManager.status === 'scrobbled'}
				<StatusChip size="xs" tone="success" icon={Check}>
					<span class="dn-player__scrobble-label">Scrobbled</span>
				</StatusChip>
			{:else if scrobbleManager.status === 'error'}
				<StatusChip size="xs" tone="error" icon={CircleX}>
					<span class="dn-player__scrobble-label">Scrobble failed</span>
				</StatusChip>
			{:else}
				<StatusChip size="xs" icon={Clock}>
					<span class="dn-player__scrobble-label">Tracking</span>
				</StatusChip>
			{/if}
		</span>
	{/if}
</div>

<style>
	.dn-player__marks {
		order: -1;
		min-width: auto;
		flex-shrink: 1;
	}
	/* Show the scrobble word only on wide rows; tighter rows keep the icon,
	   tooltip and screen-reader text. Long queue text ellipsizes last. */
	@container player-meta (width < 31rem) {
		.dn-player__scrobble-label {
			position: absolute;
			width: 1px;
			height: 1px;
			padding: 0;
			margin: -1px;
			overflow: hidden;
			clip: rect(0, 0, 0, 0);
			white-space: nowrap;
			border: 0;
		}
	}
	.dn-player__genre {
		max-width: var(--dn-player-genre-max, 10rem);
	}
	:global(.dn-player__meta--genre-hidden) .dn-player__genre {
		display: none;
	}
	.dn-player__marks:not(:has(> :not(:empty))) {
		display: none;
	}
</style>
