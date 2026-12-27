<!--
	Current playback source pill (Local, Jellyfin, Navidrome, Plex, YouTube, or
	30s Preview) plus the Open in YouTube action when a YouTube video plays.
	Shared by the desktop player bar (`layout="bar"`) and the mobile Now Playing
	sheet (`layout="sheet"`).
-->
<script lang="ts">
	import { AudioWaveform, ExternalLink } from 'lucide-svelte';
	import type { NowPlaying } from '$lib/features/player/playback/types';
	import { openInYouTube } from '$lib/features/player/state/playerBarHelpers';
	import JellyfinIcon from '$lib/media/icons/JellyfinIcon.svelte';
	import LocalFilesIcon from '$lib/media/icons/LocalFilesIcon.svelte';
	import NavidromeIcon from '$lib/media/icons/NavidromeIcon.svelte';
	import PlexIcon from '$lib/media/icons/PlexIcon.svelte';
	import YouTubeIcon from '$lib/media/icons/YouTubeIcon.svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';

	interface Props {
		nowPlaying: NowPlaying;
		format?: string;
		isPreview?: boolean;
		layout?: 'bar' | 'sheet';
	}

	let { nowPlaying, format = undefined, isPreview = false, layout = 'bar' }: Props = $props();

	const iconClass = $derived(layout === 'bar' ? 'size-4' : 'size-3.5');
	const nameClass = $derived(layout === 'bar' ? 'dn-source__name' : 'text-base-content');
</script>

{#if nowPlaying.sourceType === 'youtube'}
	<span class="dn-source dn-source--{layout} text-[var(--color-youtube)]">
		<YouTubeIcon class={iconClass} />
		<span class={nameClass}>YouTube</span>
	</span>
	{#if layout === 'bar'}
		<IconButton
			size="sm"
			icon={ExternalLink}
			label="Open in YouTube"
			onclick={() => openInYouTube(nowPlaying.trackSourceId)}
		/>
	{:else if nowPlaying.trackSourceId}
		<Button
			variant="outline"
			size="xs"
			icon={ExternalLink}
			class="max-md:min-h-11"
			onclick={() => openInYouTube(nowPlaying.trackSourceId)}
		>
			Open in YouTube
		</Button>
	{/if}
{:else if nowPlaying.sourceType === 'jellyfin'}
	<span class="dn-source dn-source--{layout} text-jellyfin">
		<JellyfinIcon class={iconClass} />
		<span class={nameClass}>Jellyfin</span>
	</span>
{:else if nowPlaying.sourceType === 'navidrome'}
	<span class="dn-source dn-source--{layout} text-navidrome">
		<NavidromeIcon class={iconClass} />
		<span class={nameClass}>Navidrome</span>
	</span>
{:else if nowPlaying.sourceType === 'plex'}
	<span class="dn-source dn-source--{layout} text-plex">
		<PlexIcon class={iconClass} />
		<span class={nameClass}>Plex</span>
	</span>
{:else if isPreview || nowPlaying.sourceType === 'preview'}
	<span class="dn-source dn-source--{layout} text-info">
		<AudioWaveform class={iconClass} aria-hidden="true" />
		<span class={nameClass}>{layout === 'bar' ? 'Preview' : '30s Preview'}</span>
	</span>
{:else if nowPlaying.sourceType === 'local'}
	<span class="dn-source dn-source--{layout} text-localfiles">
		<LocalFilesIcon class={iconClass} />
		<span class={nameClass}>Local</span>
		{#if layout === 'bar' && format}
			<span class={nameClass} aria-hidden="true">·</span>
			<span class="{nameClass} font-mono uppercase">{format}</span>
		{/if}
	</span>
{/if}

<style>
	.dn-source {
		display: inline-flex;
		align-items: center;
		gap: 0.375rem;
		border: 1px solid var(--dn-edge);
		border-radius: 999px;
		font-weight: 600;
		white-space: nowrap;
	}
	.dn-source--bar {
		height: 2rem;
		padding: 0 0.75rem;
		font-size: 0.8125rem;
	}
	.dn-source--sheet {
		height: 1.5rem;
		padding: 0 0.5rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
	}
	.dn-source__name {
		color: var(--color-base-content);
	}
	@media (width >= 48rem) and (width < 80rem) {
		.dn-source--bar {
			height: 1.75rem;
			padding: 0 0.5rem;
		}
		.dn-source__name {
			position: absolute;
			width: 1px;
			height: 1px;
			overflow: hidden;
			clip-path: inset(50%);
			white-space: nowrap;
		}
	}
</style>
