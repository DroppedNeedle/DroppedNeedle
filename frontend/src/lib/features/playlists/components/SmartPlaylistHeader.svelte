<!--
	The top of a smart playlist's page, the playlist hero: its matching albums'
	covers on a sleeve, a mono eyebrow, the name, wrapped rule chips, track
	count / limit / sort facts, then Play All, Shuffle and Edit rules. The "..."
	menu at the top right deletes it. The name is the page's only h1.
-->
<script lang="ts">
	import { ArrowLeft, ListFilter, Pencil, Play, Shuffle, Trash2 } from 'lucide-svelte';
	import { formatRule, summarizeRuleGroup } from '$lib/features/library/state/rules/summary';
	import { leafCount } from '$lib/features/library/state/rules/types';
	import PlaylistMosaic from '$lib/media/PlaylistMosaic.svelte';
	import Button from '$lib/ui/Button.svelte';
	import ContextMenu, { type MenuItem } from '$lib/ui/ContextMenu.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import VinylSleeve from '$lib/ui/VinylSleeve.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { formatSmartPlaylistSort, type SmartPlaylist } from '../queries/smart.svelte';

	interface Props {
		playlist: SmartPlaylist;
		coverUrls: string[];
		/** Matching tracks, once counted. */
		total: number | null;
		/** Which start is reading its first tracks. */
		starting: 'play' | 'shuffle' | null;
		onplay: () => void;
		onshuffle: () => void;
		onedit: () => void;
		ondelete: () => void;
	}

	let { playlist, coverUrls, total, starting, onplay, onshuffle, onedit, ondelete }: Props =
		$props();

	const menu = $derived<MenuItem[]>([
		{ label: 'Delete smart playlist', icon: Trash2, className: 'text-error', onclick: ondelete }
	]);

	// A long name steps down so it wraps to a few lines, never clips.
	const titleSize = $derived(
		playlist.name.length > 40 ? 'long' : playlist.name.length > 16 ? 'mid' : 'short'
	);

	const multiRule = $derived(leafCount(playlist.rule_group) > 1);
	const firstRule = $derived.by(() => {
		const top = playlist.rule_group.rules[0];
		if (top) return top;
		for (const group of playlist.rule_group.groups ?? []) {
			if (group.rules[0]) return group.rules[0];
		}
		return null;
	});
	const sortSummary = $derived(formatSmartPlaylistSort(playlist.sort, playlist.order));
</script>

<section class="sp-hero" aria-labelledby="smart-playlist-title">
	<div class="sp-hero__inner">
		<div class="sp-hero__top">
			<IconButton
				variant="outline"
				icon={ArrowLeft}
				label="Back to Playlists"
				href={withBasePath('/playlists')}
			/>
			<ContextMenu items={menu} position="end" trigger="button" label="Smart playlist actions" />
		</div>

		<div class="sp-hero__grid">
			<VinylSleeve class="sp-hero__sleeve">
				<PlaylistMosaic
					playlistId={playlist.id}
					{coverUrls}
					size="w-full aspect-square"
					rounded="rounded-none"
				/>
			</VinylSleeve>

			<div class="sp-hero__main">
				<p class="sp-hero__eyebrow">Smart playlist</p>
				<h1 id="smart-playlist-title" class="sp-hero__title" data-size={titleSize}>
					{playlist.name}
				</h1>

				<div class="sp-hero__rules">
					{#if multiRule}
						<StatusChip tone="neutral" size="sm" icon={ListFilter}>
							{playlist.rule_group.match === 'any' ? 'Match any' : 'Match all'}
						</StatusChip>
						{#each playlist.rule_group.rules as rule, index (`${rule.field}-${index}`)}
							<StatusChip tone="neutral" size="sm" wrap>
								{formatRule(rule, playlist.artist_names)}
							</StatusChip>
						{/each}
						{#each playlist.rule_group.groups ?? [] as group, groupIndex (`group-${groupIndex}`)}
							<StatusChip tone="neutral" size="sm" wrap>
								({summarizeRuleGroup(
									{ match: group.match, rules: group.rules },
									playlist.artist_names
								)})
							</StatusChip>
						{/each}
					{:else if firstRule}
						<StatusChip tone="neutral" size="sm" wrap icon={ListFilter}>
							{formatRule(firstRule, playlist.artist_names)}
						</StatusChip>
					{/if}
				</div>

				<p class="sp-hero__fact">
					{#if total !== null}
						{total.toLocaleString()}
						{total === 1 ? 'track' : 'tracks'}<span aria-hidden="true">&nbsp;·&nbsp;</span>
					{/if}
					{#if playlist.limit != null}
						Limit {playlist.limit.toLocaleString()}<span aria-hidden="true">&nbsp;·&nbsp;</span>
					{/if}
					{sortSummary}
				</p>

				<div class="sp-hero__actions">
					<Button
						variant="primary"
						size="display"
						icon={Play}
						class="[&_svg]:fill-current"
						loading={starting === 'play'}
						disabled={total === 0}
						onclick={onplay}
					>
						Play All
					</Button>
					<Button
						variant="outline"
						size="display"
						icon={Shuffle}
						loading={starting === 'shuffle'}
						disabled={total !== null && total < 2}
						onclick={onshuffle}
					>
						Shuffle
					</Button>
					<Button variant="outline" size="display" icon={Pencil} onclick={onedit}>
						Edit rules
					</Button>
				</div>
			</div>
		</div>
	</div>
</section>

<style>
	.sp-hero__inner {
		width: 100%;
		max-width: 80rem;
		margin: 0 auto;
		padding: 1rem 1rem 1.5rem;
	}

	.sp-hero__top {
		display: flex;
		align-items: center;
		justify-content: space-between;
		margin-bottom: 0.75rem;
	}

	.sp-hero__grid {
		display: grid;
		gap: 1.5rem;
		align-items: center;
	}
	.sp-hero__grid > :global(.sp-hero__sleeve) {
		justify-self: center;
		width: min(100%, 19rem);
	}

	.sp-hero__main {
		display: flex;
		min-width: 0;
		flex-direction: column;
		align-items: flex-start;
	}

	.sp-hero__eyebrow,
	.sp-hero__fact {
		font-family: var(--font-mono);
		font-size: 0.8125rem;
		font-weight: 600;
		font-variant-numeric: tabular-nums;
		letter-spacing: 0.14em;
		text-transform: uppercase;
	}
	.sp-hero__eyebrow {
		margin-bottom: 0.5rem;
		color: var(--dn-muted);
	}

	.sp-hero__title {
		max-width: 100%;
		font-size: clamp(2.75rem, 1.1rem + 4.3vw, 5.25rem);
		line-height: 0.92;
		overflow-wrap: break-word;
		hyphens: auto;
		text-wrap: balance;
	}
	.sp-hero__title[data-size='mid'] {
		font-size: clamp(2.25rem, 0.9rem + 3.3vw, 4rem);
	}
	.sp-hero__title[data-size='long'] {
		font-size: clamp(1.875rem, 0.85rem + 2.3vw, 2.875rem);
		line-height: 0.98;
	}

	.sp-hero__rules {
		display: flex;
		max-width: 100%;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem;
		margin-top: 1rem;
	}

	.sp-hero__fact {
		margin-top: 0.75rem;
		color: var(--dn-muted);
	}

	.sp-hero__actions {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.75rem;
		margin-top: 1.5rem;
	}

	@media (min-width: 480px) {
		.sp-hero__grid > :global(.sp-hero__sleeve) {
			width: min(100%, 24rem);
		}
	}

	@media (min-width: 768px) {
		.sp-hero__inner {
			padding: 1.25rem 1.5rem 2rem;
		}
		.sp-hero__grid {
			grid-template-columns: 17rem minmax(0, 1fr);
			gap: 2.25rem;
		}
		.sp-hero__grid > :global(.sp-hero__sleeve) {
			width: 100%;
		}
	}

	@media (min-width: 1024px) {
		.sp-hero__inner {
			padding: 1.5rem 2rem 2.25rem;
		}
		.sp-hero__grid {
			grid-template-columns: 21rem minmax(0, 1fr);
			gap: 3rem;
		}
	}

	@media (min-width: 1280px) {
		.sp-hero__grid {
			grid-template-columns: 24rem minmax(0, 1fr);
		}
	}
</style>
