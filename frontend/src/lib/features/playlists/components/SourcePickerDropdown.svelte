<script lang="ts">
	import { Check } from 'lucide-svelte';
	import { getSourceLabel, getSourceColor } from '$lib/utils/sources';
	import type { KitIcon } from '$lib/ui/Button.svelte';
	import Popover from '$lib/ui/Popover.svelte';
	import JellyfinIcon from '$lib/media/icons/JellyfinIcon.svelte';
	import LocalFilesIcon from '$lib/media/icons/LocalFilesIcon.svelte';
	import YouTubeIcon from '$lib/media/icons/YouTubeIcon.svelte';
	import NavidromeIcon from '$lib/media/icons/NavidromeIcon.svelte';
	import PlexIcon from '$lib/media/icons/PlexIcon.svelte';

	interface Props {
		currentSource: string;
		availableSources: string[];
		onchange: (source: string) => void;
	}

	let { currentSource, availableSources, onchange }: Props = $props();

	const SOURCE_ICONS: Record<string, KitIcon> = {
		jellyfin: JellyfinIcon,
		navidrome: NavidromeIcon,
		local: LocalFilesIcon,
		youtube: YouTubeIcon,
		plex: PlexIcon
	};

	const hasMultiple = $derived(availableSources.length > 1);
</script>

{#snippet sourceIcon(source: string, cls: string)}
	{@const Icon = SOURCE_ICONS[source]}
	{#if Icon}
		<Icon class={cls} aria-hidden="true" />
	{/if}
{/snippet}

{#if hasMultiple}
	<Popover
		label={getSourceLabel(currentSource)}
		title="Choose playback source"
		icon={SOURCE_ICONS[currentSource]}
		size="xs"
		variant="outline"
		caret
		align="end"
		padding="none"
		buttonClass="[@media(pointer:coarse)]:min-h-11"
		labelClass="max-sm:sr-only"
		class="shrink-0"
	>
		{#snippet children(close)}
			<ul class="menu p-1">
				{#each availableSources as source (source)}
					<li>
						<button
							type="button"
							class="flex items-center gap-2 text-sm [@media(pointer:coarse)]:min-h-11"
							style:color={getSourceColor(source)}
							onclick={(e) => {
								e.stopPropagation();
								close();
								onchange(source);
							}}
						>
							{@render sourceIcon(source, 'h-4 w-4')}
							<span class="flex-1 text-left">{getSourceLabel(source)}</span>
							{#if source === currentSource}
								<Check class="h-3.5 w-3.5" aria-hidden="true" />
							{/if}
						</button>
					</li>
				{/each}
			</ul>
		{/snippet}
	</Popover>
{:else}
	<span
		class="badge badge-sm gap-1.5 border-base-content/10 shrink-0"
		style:color={getSourceColor(currentSource)}
	>
		{@render sourceIcon(currentSource, 'h-3 w-3')}
		<span class="text-xs font-medium">{getSourceLabel(currentSource)}</span>
	</span>
{/if}
