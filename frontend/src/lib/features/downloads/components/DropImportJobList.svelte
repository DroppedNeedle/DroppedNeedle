<script lang="ts">
	import {
		CircleCheckBig,
		CircleAlert,
		CircleQuestionMark,
		LoaderCircle,
		SkipForward
	} from 'lucide-svelte';
	import { untrack } from 'svelte';
	import { readonlyMap } from '$lib/utils/collections';
	import HeldEntryCard from '$lib/features/downloads/components/HeldEntryCard.svelte';
	import { getHeldEntriesInfiniteQuery } from '$lib/features/downloads/queries/HeldQueries.svelte';
	import { getDropImportJobsQuery } from '$lib/features/downloads/queries/import.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { formatLastUpdated } from '$lib/utils/formatting';
	import type { DropImportItemStatus } from '$lib/features/downloads/queries/import.svelte';
	import type { HeldEntry } from '$lib/features/downloads/queries/types';
	import Card from '$lib/ui/Card.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';

	interface Props {
		showAll?: boolean;
	}
	let { showAll = false }: Props = $props();

	const jobsQuery = getDropImportJobsQuery(
		() => authStore.isTrusted,
		() => showAll && authStore.isAdmin
	);
	const jobs = $derived(jobsQuery.data?.jobs ?? []);

	// An item waiting on a person is a held entry, shown with the queue's card.
	const reviewIds = $derived(
		jobs.flatMap((job) =>
			job.items.filter((item) => item.status === 'needs_review').map((item) => item.id)
		)
	);
	const heldQuery = getHeldEntriesInfiniteQuery(
		() => ({ all: showAll && authStore.isAdmin, limit: 200 }),
		() => authStore.isTrusted && reviewIds.length > 0
	);
	const entryByItem = $derived.by(() => {
		const byItem = readonlyMap<number, HeldEntry>();
		for (const page of heldQuery.data?.pages ?? []) {
			for (const entry of page.items) {
				if (entry.drop_item_id != null) byItem.set(entry.drop_item_id, entry);
			}
		}
		return byItem;
	});
	// An item that has just gone into review made a new entry: walk any extra
	// held pages first, then refetch once for each new set of items in review.
	let fetchedFor = '';
	$effect(() => {
		const key = reviewIds.join(',');
		const missing = reviewIds.some((id) => !entryByItem.has(id));
		const hasNext = heldQuery.hasNextPage;
		const fetchingNext = heldQuery.isFetchingNextPage;
		const ready = heldQuery.isSuccess;
		untrack(() => {
			if (!missing || !ready) return;
			if (hasNext) {
				if (!fetchingNext) void heldQuery.fetchNextPage();
				return;
			}
			if (key === fetchedFor) return;
			fetchedFor = key;
			void heldQuery.refetch();
		});
	});

	type Tone = 'neutral' | 'info' | 'success' | 'warning' | 'error';
	const badges: Record<DropImportItemStatus, { label: string; tone: Tone }> = {
		processing: { label: 'Identifying…', tone: 'info' },
		imported: { label: 'Imported', tone: 'success' },
		skipped: { label: 'Skipped', tone: 'neutral' },
		needs_review: { label: 'Needs a match', tone: 'warning' },
		failed: { label: 'Failed', tone: 'error' },
		discarded: { label: 'Discarded', tone: 'neutral' }
	};
</script>

<QueryBoundary query={jobsQuery} what="your imports" isEmpty={() => jobs.length === 0}>
	{#snippet loading()}
		<div class="space-y-3">
			<div class="skeleton h-16 w-full rounded-2xl"></div>
			<div class="skeleton h-16 w-full rounded-2xl"></div>
		</div>
	{/snippet}
	{#snippet empty()}
		<p class="dl-import-empty">Nothing imported yet. Drop a purchase above to get started.</p>
	{/snippet}
	<div class="space-y-3">
		{#each jobs as job (job.id)}
			<Card variant="bordered" padding="md">
				<div>
					<div class="flex flex-wrap items-center justify-between gap-2">
						<div class="min-w-0">
							<p class="truncate text-lg font-bold" title={job.upload_name}>
								{job.upload_name}
							</p>
							<p class="font-mono text-xs tracking-wide text-muted uppercase">
								{formatLastUpdated(new Date(job.created_at * 1000))}
								{#if showAll && job.user_id !== authStore.user?.id}
									· by {job.user_name}
								{/if}
							</p>
						</div>
						{#if job.status === 'processing'}
							<StatusChip tone="info">
								<LoaderCircle class="size-3 animate-spin motion-keep" aria-hidden="true" /> Working…
							</StatusChip>
						{:else if job.status === 'failed'}
							<span title={job.error ?? undefined}>
								<StatusChip tone="error">Failed</StatusChip>
							</span>
						{/if}
					</div>

					{#if job.error}
						<!-- a completed job carries notes here (a skipped corrupt archive),
						     a failed one carries the reason - only the latter is an error -->
						<p class="mt-2 text-xs {job.status === 'failed' ? 'text-error' : 'text-warning'}">
							{job.error}
						</p>
					{/if}

					{#if job.items.length}
						<ul class="mt-3 space-y-2">
							{#each job.items as item (item.id)}
								{@const badge = badges[item.status]}
								{@const entry =
									item.status === 'needs_review' ? entryByItem.get(item.id) : undefined}
								<li class="rounded-field border border-line bg-base-100 px-3 py-2.5">
									<div class="min-w-0">
										<div class="flex min-w-0 items-center gap-2">
											{#if item.status === 'imported'}
												<CircleCheckBig class="h-4 w-4 shrink-0 text-success" aria-hidden="true" />
											{:else if item.status === 'needs_review'}
												<CircleQuestionMark
													class="h-4 w-4 shrink-0 text-warning"
													aria-hidden="true"
												/>
											{:else if item.status === 'failed'}
												<CircleAlert class="h-4 w-4 shrink-0 text-error" aria-hidden="true" />
											{:else if item.status === 'skipped' || item.status === 'discarded'}
												<SkipForward class="h-4 w-4 shrink-0 text-muted" aria-hidden="true" />
											{:else}
												<LoaderCircle
													class="h-4 w-4 shrink-0 animate-spin motion-keep text-info"
													aria-hidden="true"
												/>
											{/if}
											<p class="grow-0 truncate text-sm font-medium">
												{#if item.album_title}
													{item.artist_name ? `${item.artist_name} - ` : ''}{item.album_title}
												{:else}
													{item.folder_name}
												{/if}
											</p>
											<StatusChip tone={badge.tone} size="xs">{badge.label}</StatusChip>
										</div>
										{#if item.detail && !entry}
											<p class="mt-0.5 truncate text-xs text-muted" title={item.detail}>
												{item.detail}
											</p>
										{/if}
										{#if item.reason_action && item.status !== 'imported' && !entry}
											<p
												class="mt-0.5 truncate text-xs text-muted"
												data-testid="drop-import-reason-action"
												title={item.reason_action}
											>
												{item.reason_action}
											</p>
										{/if}
									</div>
									{#if entry}
										<div class="mt-2">
											<HeldEntryCard {entry} name={item.folder_name} compact />
										</div>
									{/if}
								</li>
							{/each}
						</ul>
					{/if}
				</div>
			</Card>
		{/each}
	</div>
</QueryBoundary>

<style>
	.dl-import-empty {
		padding-block: 2rem;
		font-family: var(--font-mono);
		font-size: 0.875rem;
		letter-spacing: 0.08em;
		text-align: center;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
</style>
