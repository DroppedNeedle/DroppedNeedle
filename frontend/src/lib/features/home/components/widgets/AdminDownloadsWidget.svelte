<!--
	Downloads, for admins: the queue in one line (2 DOWNLOADING · 1 HELD ·
	1 FAILED) from the summary the nav badge reads, then the tasks moving now
	with their real progress, which follows the server's download events
	while Home is open. Four rows a row of widget, eight for two.
-->
<script lang="ts">
	import type { components } from '$lib/api/v3/openapi';
	import { getDownloadActivitySummaryQuery } from '$lib/features/downloads/queries/DownloadQueries.svelte';
	import { serverEvents } from '$lib/queries/events/dispatcher';
	import Button from '$lib/ui/Button.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SectionHead from '$lib/ui/SectionHead.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { getRecentDownloadsQuery } from '../../queries/widgetData.svelte';
	import { customTitle } from '../../state/widgets';
	import type { CustomWidgetProps } from './types';

	type Task = components['schemas']['DownloadTaskResponse'];

	let { config, look, rows }: CustomWidgetProps<'admin_downloads'> = $props();

	const summary = getDownloadActivitySummaryQuery();
	const tasks = getRecentDownloadsQuery();

	const MOVING: readonly Task['status'][] = ['downloading', 'processing', 'queued'];

	// Live percentages by task, from the events; the list's own figure until one comes.
	let live = $state<Record<string, number>>({});
	$effect(() =>
		serverEvents.on('download_progress', (progress) => {
			live = { ...live, [progress.task_id]: progress.progress_percent };
		})
	);

	const counts = $derived.by(() => {
		const data = summary.data;
		if (!data) return [];
		return [
			{ n: data.active_count, word: 'downloading' },
			{ n: data.held_count, word: 'held' },
			{ n: data.failed_count, word: 'failed' }
		].filter((entry) => entry.n > 0);
	});
	const percent = (task: Task) =>
		Math.round(Math.min(100, Math.max(0, live[task.id] ?? task.progress_percent)));
</script>

<section>
	<!-- Open Downloads is just below, so a narrow widget's head needs no See all -->
	<SectionHead
		title={customTitle(config)}
		href={look === 'narrow' ? null : withBasePath('/downloads')}
	/>
	<p class="dn-dl__line">
		{#if counts.length === 0}
			{summary.data ? 'Nothing in the queue' : ' '}
		{:else}
			{#each counts as entry, i (entry.word)}
				<span class="dn-dl__count">
					{#if i > 0}<span aria-hidden="true">·&nbsp;</span>{/if}{entry.n}&nbsp;{entry.word}
				</span>
			{/each}
		{/if}
	</p>
	<QueryBoundary query={tasks} what="the download queue">
		{#snippet loading()}
			<div class="skeleton skeleton-shimmer h-20 w-full"></div>
		{/snippet}
		{#snippet children(page)}
			{@const moving = page.items
				.filter((task) => MOVING.includes(task.status))
				.slice(0, rows > 1 ? 8 : 4)}
			{#if moving.length > 0}
				<ul class="dn-dl__rows">
					{#each moving as task (task.id)}
						{@const done = percent(task)}
						<li class="dn-dl__row">
							<span class="min-w-0">
								<span class="block truncate text-sm font-semibold">
									{task.track_title ?? task.album_title}
								</span>
								<span class="dn-dl__by">{task.artist_name}</span>
							</span>
							<span class="dn-dl__pct">{task.status === 'queued' ? 'Queued' : `${done}%`}</span>
							<span
								class="dn-dl__bar"
								role="progressbar"
								aria-label="{task.album_title} downloaded"
								aria-valuemin={0}
								aria-valuemax={100}
								aria-valuenow={done}
							>
								<span class="dn-dl__fill" style:width="{done}%"></span>
							</span>
						</li>
					{/each}
				</ul>
			{/if}
		{/snippet}
	</QueryBoundary>
	<Button variant="caps-link" size="sm" href={withBasePath('/downloads')} class="mt-3">
		Open Downloads
	</Button>
</section>

<style>
	/* each count stays whole; the line breaks between them */
	.dn-dl__line {
		display: flex;
		flex-wrap: wrap;
		gap: 0.125rem 0.5rem;
		min-height: 1.25rem;
		margin-bottom: 0.75rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.12em;
		text-transform: uppercase;
	}
	.dn-dl__count {
		white-space: nowrap;
	}
	.dn-dl__rows {
		display: grid;
		gap: 0.75rem;
	}
	.dn-dl__row {
		display: grid;
		grid-template-columns: minmax(0, 1fr) auto;
		align-items: end;
		gap: 0.25rem 0.75rem;
	}
	.dn-dl__by {
		display: block;
		overflow: hidden;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		color: var(--dn-muted);
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.dn-dl__pct {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-variant-numeric: tabular-nums;
		color: var(--dn-muted);
	}
	.dn-dl__bar {
		grid-column: 1 / -1;
		display: block;
		height: 0.25rem;
		overflow: hidden;
		border-radius: 9999px;
		background: var(--color-base-300);
	}
	/* the action's edge colour: acid on dark stock, forest on light, 3:1 on the track */
	.dn-dl__fill {
		display: block;
		height: 100%;
		background: var(--dn-action-edge);
	}
</style>
