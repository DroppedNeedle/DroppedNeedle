<!--
	Inline release notes and external links relayed by a connected media server.
	Rendered directly inside SourceAlbumModal's Album info tab (never as a
	nested Modal). External HTML goes through SafeHtml and external URLs go
	through outsideLink.
-->
<script lang="ts">
	import { ExternalLink } from 'lucide-svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import SafeHtml from '$lib/ui/SafeHtml.svelte';
	import { outsideLink } from '$lib/ui/outsideLink';
	import Button from '$lib/ui/Button.svelte';

	interface Props {
		title: string;
		notes?: string;
		imageUrl?: string;
		lastfmUrl?: string;
		musicbrainzId?: string;
		loading?: boolean;
		error?: string;
		onretry?: () => void;
		/** Optional visibility flag kept for callers that toggle the panel inline. */
		open?: boolean;
		/** Optional close hook kept for caller compatibility. */
		onclose?: () => void;
	}

	let {
		title,
		notes = '',
		imageUrl = '',
		lastfmUrl = '',
		musicbrainzId = '',
		loading = false,
		error = '',
		onretry,
		open = true,
		onclose
	}: Props = $props();

	// Relayed by the connected media server, so it is checked before it is linked.
	const lastfmLink = $derived(outsideLink(lastfmUrl));
	const musicbrainzUrl = $derived(
		musicbrainzId ? `https://musicbrainz.org/release-group/${musicbrainzId}` : ''
	);
</script>

{#if open}
	<div class="mp-panel space-y-4">
		{#if loading}
			<div class="space-y-2.5 py-2" role="status" aria-busy="true" aria-label="Loading album info">
				<div class="skeleton skeleton-shimmer h-4 w-full"></div>
				<div class="skeleton skeleton-shimmer h-4 w-11/12"></div>
				<div class="skeleton skeleton-shimmer h-4 w-4/5"></div>
				<div class="skeleton skeleton-shimmer h-4 w-2/3"></div>
			</div>
		{:else if error}
			<div
				role="alert"
				class="flex flex-wrap items-center justify-between gap-3 rounded-box border border-error/50 bg-error/10 p-3 text-sm text-base-content"
			>
				<span>{error}</span>
				{#if onretry}
					<Button variant="outline" size="xs" onclick={onretry}>Try again</Button>
				{/if}
			</div>
		{:else}
			<div class={imageUrl ? 'flex flex-col items-start gap-4 sm:flex-row' : ''}>
				{#if imageUrl}
					<div class="shrink-0 overflow-hidden rounded-lg border border-line bg-base-100">
						<AlbumImage
							customUrl={imageUrl}
							alt={title}
							size="full"
							rounded="none"
							className="aspect-square w-36 shrink-0"
						/>
					</div>
				{/if}

				<div class="min-w-0 flex-1">
					{#if notes}
						<!-- Last.fm wiki text relayed by Navidrome. Anyone can edit it. -->
						<SafeHtml html={notes} class="text-sm leading-relaxed text-base-content" />
					{:else}
						<p class="py-4 text-sm text-muted {imageUrl ? 'sm:py-2' : 'text-center'}">
							No notes available for this release.
						</p>
					{/if}
				</div>
			</div>

			{#if lastfmLink || musicbrainzUrl || onclose}
				<div class="flex flex-wrap items-center gap-2 pt-1">
					{#if lastfmLink}
						<Button
							variant="outline"
							size="xs"
							icon={ExternalLink}
							href={lastfmLink}
							target="_blank"
							rel="noopener noreferrer"
						>
							Last.fm
						</Button>
					{/if}
					{#if musicbrainzUrl}
						<Button
							variant="outline"
							size="xs"
							icon={ExternalLink}
							href={musicbrainzUrl}
							target="_blank"
							rel="noopener noreferrer"
						>
							MusicBrainz
						</Button>
					{/if}
					{#if onclose}
						<Button variant="ghost" size="xs" class="ml-auto" onclick={onclose}>Close</Button>
					{/if}
				</div>
			{/if}
		{/if}
	</div>
{/if}

<style>
	@media (pointer: coarse) {
		.mp-panel :global(.btn) {
			--size: 2.75rem;
			min-height: 2.75rem;
		}
	}
</style>
