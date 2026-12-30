<script lang="ts">
	import type { Snippet } from 'svelte';
	import '$lib/features/player/components/now-playing.css';
	import { Disc3 } from 'lucide-svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { nowPlayingMerged } from '$lib/features/player/state/nowPlayingMerged.svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import YouTubeIcon from '$lib/media/icons/YouTubeIcon.svelte';
	import JellyfinIcon from '$lib/media/icons/JellyfinIcon.svelte';
	import LocalFilesIcon from '$lib/media/icons/LocalFilesIcon.svelte';
	import NavidromeIcon from '$lib/media/icons/NavidromeIcon.svelte';
	import PlexIcon from '$lib/media/icons/PlexIcon.svelte';
	import SidebarServiceHint from '$lib/shell/SidebarServiceHint.svelte';
	import SidebarVisualiser from '$lib/shell/SidebarVisualiser.svelte';
	import { servicePath, within, type ServiceSource } from '$lib/shell/navItems';
	import { useServiceEntries } from '$lib/shell/serviceEntries.svelte';
	import { withBasePath } from '$lib/utils/basePath';

	interface Props {
		currentPath: string;
	}

	let { currentPath }: Props = $props();

	const services = useServiceEntries();

	/** The rail marks the service whose page is showing, so Library stays the way back. */
	function onService(source: ServiceSource): boolean {
		return within(servicePath(source))(currentPath);
	}

	const localPlaying = $derived(
		playerStore.isPlaying && playerStore.nowPlaying?.sourceType === 'local'
	);
	const jellyfinPlaying = $derived(nowPlayingMerged.isSourcePlaying('jellyfin'));
	const navidromePlaying = $derived(nowPlayingMerged.isSourcePlaying('navidrome'));
	const plexPlaying = $derived(nowPlayingMerged.isSourcePlaying('plex'));

	// An entry, or an admin's hint to set the service up.
	function showsEntry(key: ServiceSource): boolean {
		if (services.hasEntry(key)) return true;
		return !services.isHidden(key) && services.integrations.loaded && authStore.isAdmin;
	}

	const anyEntryVisible = $derived(
		(['youtube', 'jellyfin', 'navidrome', 'plex', 'localfiles'] as const).some(showsEntry)
	);
</script>

{#snippet serviceItem(
	key: Exclude<ServiceSource, 'localfiles'>,
	label: string,
	setting: 'youtube' | 'jellyfin' | 'navidrome' | 'plex',
	playing: boolean,
	icon: Snippet
)}
	{#if !services.isHidden(key)}
		{#if services.hasEntry(key)}
			<li>
				<a
					href={withBasePath(servicePath(key))}
					class="is-drawer-close:tooltip is-drawer-close:tooltip-right"
					class:menu-active={onService(key)}
					data-tip={label}
					aria-label={playing ? `${label} - Playing` : label}
					aria-current={onService(key) ? 'page' : undefined}
				>
					<div class="relative inline-flex">
						{@render icon()}
						{#if playing}
							<span
								class="absolute -top-0.5 -right-0.5 h-2 w-2 rounded-full bg-primary animate-pulse"
								aria-hidden="true"
							></span>
							<span class="sr-only">Playing on {label}</span>
						{/if}
					</div>
					<span class="is-drawer-close:hidden">{label}</span>
					{#if playing}
						<div
							class="now-playing-bars now-playing-bars--sm ml-auto is-drawer-close:hidden"
							aria-hidden="true"
						>
							<span></span><span></span><span></span>
						</div>
					{/if}
				</a>
			</li>
		{:else if services.integrations.loaded && authStore.isAdmin}
			<SidebarServiceHint {label} {setting} {icon} />
		{/if}
	{/if}
{/snippet}

{#snippet youtubeIcon()}<YouTubeIcon class="h-5 w-5 text-error" />{/snippet}
{#snippet jellyfinIcon()}<JellyfinIcon class="h-5 w-5 text-info" />{/snippet}
{#snippet navidromeIcon()}<NavidromeIcon class="h-5 w-5 text-primary" />{/snippet}
{#snippet plexIcon()}<PlexIcon class="h-5 w-5 text-[rgb(var(--brand-plex))]" />{/snippet}

{#if services.integrations.loaded && anyEntryVisible}
	<li class="dn-rail__rule" role="separator" aria-hidden="true"></li>
{/if}

{@render serviceItem('youtube', 'YouTube', 'youtube', false, youtubeIcon)}
{@render serviceItem('jellyfin', 'Jellyfin', 'jellyfin', jellyfinPlaying, jellyfinIcon)}
{@render serviceItem('navidrome', 'Navidrome', 'navidrome', navidromePlaying, navidromeIcon)}
{@render serviceItem('plex', 'Plex', 'plex', plexPlaying, plexIcon)}

{#if !services.isHidden('localfiles')}
	{#if services.hasEntry('localfiles')}
		<li>
			<a
				href={withBasePath(servicePath('localfiles'))}
				class="is-drawer-close:tooltip is-drawer-close:tooltip-right"
				class:menu-active={onService('localfiles')}
				data-tip="Local Files"
				aria-label={localPlaying ? 'Local Files - Playing' : 'Local Files'}
				aria-current={onService('localfiles') ? 'page' : undefined}
			>
				<div class="relative inline-flex">
					<LocalFilesIcon class="h-5 w-5 text-accent" />
					{#if localPlaying}
						<span class="absolute -top-1 -right-1" aria-hidden="true">
							<Disc3 class="vinyl-spin h-3 w-3 text-accent" />
						</span>
						<span class="sr-only">Playing local files</span>
					{/if}
				</div>
				<span class="is-drawer-close:hidden">Local Files</span>
			</a>
		</li>
	{:else if services.integrations.loaded && authStore.isAdmin}
		<SidebarServiceHint label="Local Files" setting="library-folders">
			{#snippet icon()}<LocalFilesIcon class="h-5 w-5 text-accent" />{/snippet}
		</SidebarServiceHint>
	{/if}
{/if}

{#if authStore.isAdmin}
	<SidebarVisualiser />
{/if}

<style>
	/* an active service's mark takes the fill's ink, whatever its brand colour */
	a:global(.menu-active) :global(svg) {
		color: inherit;
	}
</style>
