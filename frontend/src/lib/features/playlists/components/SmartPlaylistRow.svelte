<!--
	One smart playlist on the Playlists page, laid out like a playlist row:
	real matching album covers, the name, live track count, and rule summary.
	The whole row opens it; Play and Shuffle queue every song it matches, on
	hover and on keyboard focus.
-->
<script lang="ts">
	import { Play, Shuffle } from 'lucide-svelte';
	import { summarizeRuleGroup } from '$lib/features/library/state/rules/summary';
	import PlaylistMosaic from '$lib/media/PlaylistMosaic.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import type { SmartPlaylist } from '../queries/smart.svelte';
	import { createSmartQueue } from '../state/smartQueue.svelte';

	let { playlist }: { playlist: SmartPlaylist } = $props();

	const queue = createSmartQueue();
	$effect(() => () => queue.abort());

	const summary = $derived(summarizeRuleGroup(playlist.rule_group, playlist.artist_names));
</script>

<article class="pl-smart">
	<div class="pl-smart__art">
		<PlaylistMosaic
			playlistId={playlist.id}
			coverUrls={playlist.cover_urls}
			size="w-full h-full"
			rounded="rounded-none"
		/>
	</div>
	<a
		href={withBasePath('/playlists/smart/' + encodeURIComponent(playlist.id))}
		class="pl-smart__link"
	>
		<h3 class="pl-smart__name">{playlist.name}</h3>
		<p class="pl-smart__meta">
			{playlist.track_count.toLocaleString()}
			{playlist.track_count === 1 ? 'track' : 'tracks'}<span aria-hidden="true">
				&nbsp;·&nbsp;
			</span>{summary}
		</p>
	</a>
	<div class="pl-smart__actions">
		<IconButton
			variant="primary"
			size="sm"
			icon={Play}
			label="Play {playlist.name}"
			class="[&_svg]:fill-current"
			loading={queue.starting === 'play'}
			onclick={() => void queue.play(playlist.id)}
		/>
		<IconButton
			variant="neutral"
			size="sm"
			icon={Shuffle}
			label="Shuffle {playlist.name}"
			loading={queue.starting === 'shuffle'}
			onclick={() => void queue.shuffle(playlist.id)}
		/>
	</div>
</article>

<style>
	.pl-smart {
		position: relative;
		display: grid;
		grid-template-columns: 3.25rem minmax(0, 1fr) auto;
		align-items: center;
		gap: 0.75rem;
		min-width: 0;
		padding: 0.375rem;
		border: 1px solid transparent;
		border-radius: var(--radius-box);
		transition:
			background-color 150ms,
			border-color 150ms;
	}
	.pl-smart:hover,
	.pl-smart:focus-within {
		border-color: var(--dn-line);
		background-color: var(--color-base-200);
	}

	.pl-smart__art {
		width: 3.25rem;
		aspect-ratio: 1;
		overflow: hidden;
		border-radius: 0.375rem;
	}

	/* the link fills the row, so a click anywhere but a button opens it */
	.pl-smart__link {
		display: flex;
		min-width: 0;
		flex-direction: column;
		gap: 0.25rem;
	}
	.pl-smart__link::after {
		content: '';
		position: absolute;
		inset: 0;
		border-radius: var(--radius-box);
	}
	.pl-smart__link:focus-visible {
		outline: none;
	}
	.pl-smart__link:focus-visible::after {
		outline: 2px solid var(--dn-focus);
		outline-offset: 2px;
	}

	.pl-smart__name {
		overflow: hidden;
		font-size: 0.9375rem;
		font-weight: 600;
		line-height: 1.25;
		text-overflow: ellipsis;
		white-space: nowrap;
		color: var(--color-base-content);
	}

	.pl-smart__meta {
		overflow: hidden;
		font-family: var(--font-mono);
		font-size: 0.625rem;
		font-weight: 700;
		font-variant-numeric: tabular-nums;
		letter-spacing: 0.12em;
		text-overflow: ellipsis;
		text-transform: uppercase;
		white-space: nowrap;
		color: var(--dn-title);
	}

	.pl-smart__actions {
		position: relative;
		z-index: 1;
		display: flex;
		gap: 0.375rem;
		opacity: 0;
		transition: opacity 150ms;
	}
	.pl-smart:hover .pl-smart__actions,
	.pl-smart:focus-within .pl-smart__actions {
		opacity: 1;
	}
	/* a touch screen opens the playlist, where Play lives */
	@media (hover: none) {
		.pl-smart {
			grid-template-columns: 3.25rem minmax(0, 1fr);
		}
		.pl-smart__actions {
			display: none;
		}
	}
</style>
