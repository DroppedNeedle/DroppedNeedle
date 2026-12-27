<!--
	Live numbers from the server, the jobs it runs, recent problems and the
	support bundle: the Diagnostics row on Settings > Health. Counts reset
	when the server restarts. It reads nothing until its row first opens, and
	polls every five seconds only while the row is open and the window shows.
-->
<script lang="ts">
	import { settingsPageIfAny } from './settingsPage.svelte';
	import { ArrowUpRight, Gauge, ListChecks } from 'lucide-svelte';

	import {
		getProviderStatsQuery,
		getQueueStatsQuery
	} from '$lib/features/settings/queries/diagnostics.svelte';
	import { formatBytes } from '$lib/utils/formatting';

	import {
		formatCount,
		groupCallRows,
		humanizeWireValue,
		isDiagnosticsPollingEnabled,
		providerLabel
	} from './diagnosticsDisplay';
	import Card from '$lib/ui/Card.svelte';
	import RecentProblemsCard from './RecentProblemsCard.svelte';
	import SupportBundleModal from './SupportBundleModal.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';

	// Document visibility is mirrored into state so both query `enabled`
	// flags flip without a remount and a hidden window stops issuing requests.
	let sectionVisible = $state(
		typeof document === 'undefined' || document.visibilityState === 'visible'
	);

	function handleVisibilityChange(): void {
		sectionVisible = document.visibilityState === 'visible';
	}

	const page = settingsPageIfAny();
	const showing = () => sectionVisible && (page?.isOpen('diagnostics') ?? true);
	const queueQuery = getQueueStatsQuery(() => isDiagnosticsPollingEnabled(showing()));
	const providerQuery = getProviderStatsQuery(() => isDiagnosticsPollingEnabled(showing()));

	const jobs = $derived(queueQuery.data?.jobs ?? []);
	const queues = $derived(queueQuery.data?.queues ?? []);

	function heartbeatText(at: number | null | undefined): string {
		if (!at) return 'never';
		return new Date(at).toLocaleTimeString();
	}
</script>

<svelte:window onvisibilitychange={handleVisibilityChange} />

<div class="flex flex-col gap-4">
	<Card variant="bordered" padding="md">
		<QueryBoundary query={providerQuery} what="provider stats">
			{#snippet loading()}
				<div class="skeleton h-40 w-full rounded-box"></div>
			{/snippet}
			{#snippet children(stats)}
				{@const callGroups = groupCallRows(stats.calls)}
				{@const limiters = [...stats.limiters].sort((a, b) =>
					providerLabel(a.source).localeCompare(providerLabel(b.source))
				)}
				<section class="mt-2 space-y-3" aria-label="Outbound provider calls">
					<div class="flex items-center gap-2">
						<ArrowUpRight class="h-4 w-4 text-muted" aria-hidden="true" />
						<h4 class="font-semibold">Outbound provider calls</h4>
					</div>
					{#if callGroups.length === 0}
						<p class="text-sm text-muted">No calls since the server started.</p>
					{:else}
						<div class="overflow-x-auto">
							<table class="table table-sm max-sm:[&_td]:px-2 max-sm:[&_th]:px-2">
								<thead>
									<tr>
										<th scope="col">Priority</th>
										<th scope="col">Outcome</th>
										<th scope="col" class="text-right">Calls</th>
										<th scope="col" class="text-right">Per min</th>
										<th scope="col" class="text-right">Body</th>
									</tr>
								</thead>
								{#each callGroups as group (group.source)}
									<tbody>
										<tr class="bg-base-300">
											<th scope="rowgroup" colspan="5">
												{group.label}
												<span class="font-normal tabular-nums text-muted">
													{formatCount(group.totalCalls)} calls
												</span>
											</th>
										</tr>
										{#each group.rows as row (row.key)}
											<tr>
												<td class="whitespace-nowrap">{row.priority}</td>
												<td class="whitespace-nowrap">{row.outcome}</td>
												<td class="text-right tabular-nums">{formatCount(row.calls)}</td>
												<td class="text-right tabular-nums">{formatCount(row.lastMinute)}</td>
												<td class="text-right whitespace-nowrap tabular-nums">
													{formatBytes(row.bodyBytes)}
												</td>
											</tr>
										{/each}
									</tbody>
								{/each}
							</table>
						</div>
						<p class="text-xs text-muted">Retries count as calls. Body excludes headers.</p>
					{/if}
				</section>

				<section class="space-y-3" aria-label="Rate limits">
					<div class="flex items-center gap-2">
						<Gauge class="h-4 w-4 text-muted" aria-hidden="true" />
						<h4 class="font-semibold">Rate limits</h4>
					</div>
					<div class="overflow-x-auto">
						<table class="table table-sm max-sm:[&_td]:px-2 max-sm:[&_th]:px-2">
							<thead>
								<tr>
									<th scope="col">Provider</th>
									<th scope="col" class="text-right">Per sec</th>
									<th scope="col" class="text-right">Burst</th>
									<th scope="col" class="text-right">Tokens left</th>
								</tr>
							</thead>
							<tbody>
								{#each limiters as limiter (limiter.source)}
									<tr>
										<td>{providerLabel(limiter.source)}</td>
										<td class="text-right tabular-nums">{limiter.per_second}</td>
										<td class="text-right tabular-nums">{formatCount(limiter.burst)}</td>
										<td class="text-right tabular-nums">{formatCount(limiter.remaining)}</td>
									</tr>
								{/each}
							</tbody>
						</table>
					</div>
				</section>
			{/snippet}
		</QueryBoundary>

		<QueryBoundary query={queueQuery} what="queue stats">
			{#snippet loading()}
				<div class="skeleton h-40 w-full rounded-box"></div>
			{/snippet}
			{#snippet children(queueData)}
				<section class="space-y-3" aria-label="Background jobs">
					<div class="flex items-center gap-2">
						<ListChecks class="h-4 w-4 text-muted" aria-hidden="true" />
						<h4 class="font-semibold">Background jobs</h4>
					</div>
					{#if jobs.length === 0}
						<p class="text-sm text-muted">No background jobs registered.</p>
					{:else}
						<div class="overflow-x-auto">
							<table class="table table-sm">
								<thead>
									<tr>
										<th scope="col">Job</th>
										<th scope="col">State</th>
										<th scope="col">Last heartbeat</th>
										<th scope="col">Last error</th>
									</tr>
								</thead>
								<tbody>
									{#each jobs as job (job.name)}
										<tr>
											<td>{humanizeWireValue(job.name)}</td>
											<td>{humanizeWireValue(job.state)}</td>
											<td class="tabular-nums">{heartbeatText(job.last_heartbeat_at)}</td>
											<td>{job.last_error ?? 'none'}</td>
										</tr>
									{/each}
								</tbody>
							</table>
						</div>
					{/if}
				</section>

				{#if queueData.checkpoint}
					{@const checkpoint = queueData.checkpoint}
					<section class="space-y-2" aria-label="Last checkpoint">
						<h4 class="font-semibold">Last checkpoint</h4>
						<p class="text-sm tabular-nums">
							{new Date(checkpoint.at_unix * 1000).toLocaleTimeString()}, {checkpoint.mode},
							write-ahead log {formatBytes(checkpoint.wal_file_bytes)}{checkpoint.busy
								? ', blocked by a lock'
								: ''}{checkpoint.suspended ? ', background work paused' : ''}
						</p>
						{#if checkpoint.error}
							<p class="text-sm text-error">Failed. The cause is in the server log.</p>
						{/if}
					</section>
				{/if}

				<section class="space-y-3" aria-label="Job queues">
					<h4 class="font-semibold">Job queues</h4>
					{#if queues.length === 0}
						<p class="text-sm text-muted">No queued work.</p>
					{:else}
						<div class="overflow-x-auto">
							<table class="table table-sm">
								<thead>
									<tr>
										<th scope="col">Kind</th>
										<th scope="col" class="text-right">Queued</th>
										<th scope="col" class="text-right">Running</th>
										<th scope="col" class="text-right">Failed</th>
									</tr>
								</thead>
								<tbody>
									{#each queues as queue (queue.kind)}
										<tr>
											<td>{humanizeWireValue(queue.kind)}</td>
											<td class="text-right tabular-nums">{formatCount(queue.queued)}</td>
											<td class="text-right tabular-nums">{formatCount(queue.running)}</td>
											<td class="text-right tabular-nums">{formatCount(queue.failed)}</td>
										</tr>
									{/each}
								</tbody>
							</table>
						</div>
					{/if}
				</section>
			{/snippet}
		</QueryBoundary>
	</Card>
	<RecentProblemsCard />
	<SupportBundleModal />
</div>
