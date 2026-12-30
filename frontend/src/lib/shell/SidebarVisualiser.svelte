<script lang="ts">
	import '$lib/features/player/components/now-playing.css';
	import { nowPlayingMerged } from '$lib/features/player/state/nowPlayingMerged.svelte';
	import { withBasePath } from '$lib/utils/basePath';

	const sourceHub: Record<string, string> = {
		jellyfin: withBasePath('/library/jellyfin'),
		navidrome: withBasePath('/library/navidrome'),
		plex: withBasePath('/library/plex')
	};
</script>

{#if nowPlayingMerged.primarySession && !nowPlayingMerged.primarySession._isLocal}
	{@const session = nowPlayingMerged.primarySession}
	{@const isPaused = session.is_paused}
	{@const href = sourceHub[session.source ?? ''] ?? null}
	<li>
		{#if href}
			<a
				{href}
				class="is-drawer-close:tooltip is-drawer-close:tooltip-right"
				data-tip="{session.track_name} - {session.artist_name}"
				aria-label="Now playing: {session.track_name} by {session.artist_name}"
			>
				<div
					class="now-playing-bars now-playing-bars--sm {isPaused ? 'now-playing-bars--paused' : ''}"
				>
					<span></span><span></span><span></span>
				</div>
				<span class="is-drawer-close:hidden truncate text-xs text-muted">
					{session.track_name}
				</span>
			</a>
		{:else}
			<span
				class="is-drawer-close:tooltip is-drawer-close:tooltip-right cursor-default"
				data-tip="{session.track_name} - {session.artist_name}"
				aria-label="Now playing: {session.track_name} by {session.artist_name}"
			>
				<div
					class="now-playing-bars now-playing-bars--sm {isPaused ? 'now-playing-bars--paused' : ''}"
				>
					<span></span><span></span><span></span>
				</div>
				<span class="is-drawer-close:hidden truncate text-xs text-muted">
					{session.track_name}
				</span>
			</span>
		{/if}
	</li>
{/if}
