<script lang="ts">
	import { History, Info } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SectionHead from '$lib/ui/SectionHead.svelte';
	import StatRow from '$lib/ui/StatRow.svelte';
	import {
		getRemoteAnalyticsQuery,
		getRemoteHistoryQuery
	} from '$lib/features/remote-library/queries/RemoteQueries.svelte';
	import ListHeader from '$lib/features/remote-library/components/ListHeader.svelte';
	import { formatViewedAt } from '$lib/features/remote-library/components/history';
	import { count } from '$lib/utils/formatting';
	import type { PageData } from './$types';

	const PAGE_SIZE = 50;

	let { data }: { data: PageData } = $props();
	const remote = $derived(data.remote);

	let historyOffset = $state(0);

	const analyticsQuery = getRemoteAnalyticsQuery(() => remote.source);
	const historyQuery = getRemoteHistoryQuery(
		() => remote.source,
		() => ({ limit: PAGE_SIZE, offset: historyOffset })
	);

	const historyTotal = $derived(historyQuery.data?.total ?? 0);
	const currentPage = $derived(Math.floor(historyOffset / PAGE_SIZE) + 1);
	const totalPages = $derived(Math.max(1, Math.ceil(historyTotal / PAGE_SIZE)));
</script>

<svelte:head><title>{remote.label} Activity - DroppedNeedle</title></svelte:head>

<ListHeader {remote} kind="Activity" lede="Listening history and analytics from {remote.label}." />

<div class="space-y-8 px-4 pb-10 sm:px-6 lg:px-8">
	<QueryBoundary query={analyticsQuery} what="{remote.label} analytics">
		{#snippet loading()}
			<div class="space-y-6">
				<Card variant="bordered" padding="md">
					<div class="grid grid-cols-2 gap-4 sm:grid-cols-4">
						{#each Array(4) as _, i (i)}
							<div class="space-y-2">
								<div class="skeleton skeleton-shimmer h-7 w-20"></div>
								<div class="skeleton skeleton-shimmer h-3 w-24"></div>
							</div>
						{/each}
					</div>
				</Card>
				<div class="grid grid-cols-1 gap-6 md:grid-cols-3">
					{#each Array(3) as _, col (col)}
						<Card variant="bordered" padding="md">
							<div class="skeleton skeleton-shimmer mb-4 h-4 w-28"></div>
							<div class="space-y-3">
								{#each Array(5) as _, row (row)}
									<div class="flex items-center gap-3">
										<div class="skeleton skeleton-shimmer h-4 w-5 shrink-0"></div>
										<div class="skeleton skeleton-shimmer h-4 flex-1"></div>
										<div class="skeleton skeleton-shimmer h-4 w-10 shrink-0"></div>
									</div>
								{/each}
							</div>
						</Card>
					{/each}
				</div>
			</div>
		{/snippet}
		{#snippet children(analytics)}
			<div class="space-y-6">
				<Card variant="bordered" padding="md">
					<StatRow
						label="{remote.label} listening totals"
						phoneRows
						stats={[
							{
								label: 'Total listens',
								value: analytics.total_listens.toLocaleString(),
								accent: true
							},
							{
								label: 'Last 7 days',
								value: analytics.listens_last_7_days.toLocaleString()
							},
							{
								label: 'Last 30 days',
								value: analytics.listens_last_30_days.toLocaleString()
							},
							{
								label: 'Hours listened',
								value: analytics.total_hours.toLocaleString()
							}
						]}
					/>
				</Card>

				{#if !analytics.is_complete}
					<Card variant="note" padding="sm">
						<div class="flex items-start gap-2.5 text-sm text-base-content">
							<Info class="mt-0.5 size-4 shrink-0 text-primary" aria-hidden="true" />
							<p>
								These stats are based on {analytics.entries_analyzed.toLocaleString()} of {analytics.total_listens.toLocaleString()}
								total plays.
							</p>
						</div>
					</Card>
				{/if}

				<div class="grid grid-cols-1 gap-6 md:grid-cols-3">
					{#each [{ title: 'Top Artists', items: analytics.top_artists, subtitles: false }, { title: 'Top Albums', items: analytics.top_albums, subtitles: true }, { title: 'Top Tracks', items: analytics.top_tracks, subtitles: true }] as group (group.title)}
						{#if group.items.length > 0}
							<Card variant="bordered" padding="md" as="section">
								<h2
									class="mb-3 font-mono text-xs font-semibold tracking-widest text-muted uppercase"
								>
									{group.title}
								</h2>
								<ol class="divide-y divide-line">
									{#each group.items as item, i (`${group.title}-${i}-${item.name}`)}
										<li class="flex items-center gap-3 py-2.5 first:pt-0 last:pb-0">
											<span
												class="w-5 shrink-0 text-right font-mono text-xs text-muted tabular-nums"
											>
												{i + 1}
											</span>
											<div class="min-w-0 flex-1">
												<p class="truncate text-sm font-medium text-base-content">{item.name}</p>
												{#if group.subtitles && item.subtitle}
													<p class="truncate text-xs text-muted">{item.subtitle}</p>
												{/if}
											</div>
											<span class="shrink-0 font-mono text-xs text-muted tabular-nums">
												{count(item.play_count, 'play', 'plays')}
											</span>
										</li>
									{/each}
								</ol>
							</Card>
						{/if}
					{/each}
				</div>
			</div>
		{/snippet}
	</QueryBoundary>

	<section>
		<SectionHead title="Full listening history" as="h2" />
		<QueryBoundary query={historyQuery} what="Listening history">
			{#snippet loading()}
				<div class="rounded-box border border-line bg-base-200 p-4">
					<div class="flex flex-col gap-3">
						{#each Array(8) as _, i (i)}
							<div class="flex items-center gap-3 py-1">
								<div class="skeleton skeleton-shimmer h-4 flex-1"></div>
								<div class="skeleton skeleton-shimmer hidden h-4 w-32 md:block"></div>
								<div class="skeleton skeleton-shimmer hidden h-4 w-28 lg:block"></div>
								<div class="skeleton skeleton-shimmer h-4 w-20 shrink-0"></div>
							</div>
						{/each}
					</div>
				</div>
			{/snippet}
			{#snippet empty()}
				<EmptyState
					icon={History}
					title="No listening history yet"
					description="No listening history is available yet."
				/>
			{/snippet}
			{#snippet children(history)}
				<!-- Desktop table -->
				<div class="hidden overflow-hidden rounded-box border border-line bg-base-200 md:block">
					<table class="table table-sm w-full table-fixed">
						<thead>
							<tr
								class="border-b border-line font-mono text-xs tracking-wider text-muted uppercase"
							>
								<th scope="col" class="act-col-track">Track</th>
								<th scope="col" class="act-col-artist">Artist</th>
								<th scope="col" class="act-col-album">Album</th>
								<th scope="col" class="act-col-meta">When</th>
								<th scope="col" class="act-col-meta">Device</th>
							</tr>
						</thead>
						<tbody class="divide-y divide-line">
							{#each history.items as entry, idx (`${entry.id}-${entry.viewed_at}-${idx}`)}
								<tr>
									<td class="truncate font-medium text-base-content">{entry.track_title}</td>
									<td class="truncate text-muted">{entry.artist_name}</td>
									<td class="truncate text-muted">{entry.album_name}</td>
									<td class="truncate font-mono text-xs text-muted tabular-nums">
										{formatViewedAt(entry.viewed_at)}
									</td>
									<td class="truncate text-xs text-muted">{entry.device_name}</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>

				<!-- Narrow/phone stacked list (zero horizontal overflow at 390px) -->
				<ul class="divide-y divide-line rounded-box border border-line bg-base-200 md:hidden">
					{#each history.items as entry, idx (`${entry.id}-${entry.viewed_at}-${idx}`)}
						<li class="min-w-0 space-y-1 px-4 py-3">
							<p class="truncate text-sm font-medium text-base-content">{entry.track_title}</p>
							<p class="truncate text-xs text-muted">
								{entry.artist_name}{#if entry.album_name}<span aria-hidden="true">
										&nbsp;·&nbsp;
									</span>{entry.album_name}{/if}
							</p>
							<div
								class="flex flex-wrap items-center justify-between gap-x-3 gap-y-0.5 font-mono text-xs text-muted tabular-nums"
							>
								<span>{formatViewedAt(entry.viewed_at)}</span>
								{#if entry.device_name}
									<span class="truncate">{entry.device_name}</span>
								{/if}
							</div>
						</li>
					{/each}
				</ul>

				{#if historyTotal > PAGE_SIZE}
					<div class="act-pager mt-4 flex flex-wrap items-center justify-between gap-3">
						<Button
							variant="outline"
							size="sm"
							disabled={historyOffset === 0}
							onclick={() => (historyOffset = Math.max(0, historyOffset - PAGE_SIZE))}
						>
							Previous
						</Button>
						<span class="font-mono text-xs text-muted tabular-nums">
							Page {currentPage} of {totalPages}
							<span aria-hidden="true">&nbsp;·&nbsp;</span>
							{historyTotal.toLocaleString()} plays
						</span>
						<Button
							variant="outline"
							size="sm"
							disabled={historyOffset + PAGE_SIZE >= historyTotal}
							onclick={() => (historyOffset += PAGE_SIZE)}
						>
							Next
						</Button>
					</div>
				{/if}
			{/snippet}
		</QueryBoundary>
	</section>
</div>

<style>
	.act-col-track {
		width: 28%;
	}
	.act-col-artist {
		width: 20%;
	}
	.act-col-album {
		width: 22%;
	}
	.act-col-meta {
		width: 15%;
	}

	@media (pointer: coarse) {
		.act-pager :global(.btn) {
			--size: 2.75rem;
			min-width: 2.75rem;
			min-height: 2.75rem;
		}
	}
</style>
