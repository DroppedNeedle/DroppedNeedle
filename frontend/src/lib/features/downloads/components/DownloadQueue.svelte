<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { tick } from 'svelte';
	import { Download, RotateCcw, Square, Trash2 } from 'lucide-svelte';

	import EmptyState from '$lib/ui/EmptyState.svelte';
	import {
		createClearFinishedMutation,
		createRetryAllFailedMutation,
		createStopAllRetriesMutation
	} from '$lib/features/downloads/queries/DownloadMutations.svelte';
	import { getDownloadsQuery } from '$lib/features/downloads/queries/DownloadQueries.svelte';
	import { getHeldEntriesInfiniteQuery } from '$lib/features/downloads/queries/HeldQueries.svelte';
	import {
		createClearQuarantineMutation,
		getQuarantineQuery
	} from '$lib/features/downloads/queries/QuarantineQueries.svelte';
	import {
		bucketSections,
		collapseRetryChains,
		indexLiveTwins,
		isSettled,
		liveTwinFromIndex
	} from '$lib/features/downloads/queries/downloadStatus';
	import { parseHeldEntryId } from '$lib/features/downloads/queries/heldFilters';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import { dedupeById } from '$lib/utils/dedupe';

	import DownloadClientBanner from './DownloadClientBanner.svelte';
	import DownloadItem from './DownloadItem.svelte';
	import HeldSection from './HeldSection.svelte';
	import NowPressingHero from './NowPressingHero.svelte';
	import QuarantinePanel from './QuarantinePanel.svelte';
	import QueueSectionHead from './QueueSectionHead.svelte';
	import WantedCard from './WantedCard.svelte';

	const query = getDownloadsQuery();
	const pages = $derived(query.data?.pages ?? []);
	const allItems = $derived(dedupeById(pages.flatMap((page) => page.items)));
	const latestPage = $derived(pages.at(-1));
	const clientIssues = $derived(latestPage?.client_issues ?? []);
	const sourcesPaused = $derived(latestPage?.sources_paused ?? false);
	const retryLadderMinutes = $derived(latestPage?.retry_ladder_minutes ?? []);
	const totalTasks = $derived(latestPage?.total ?? allItems.length);
	const isAdmin = $derived(authStore.isAdmin);
	const quarantineQuery = getQuarantineQuery(() => isAdmin);
	// Every download and upload whose files wait for a decision, one entry each;
	// a ?held=<id> deep link narrows the list to that entry.
	const heldEntryId = $derived(parseHeldEntryId(page.url.searchParams.get('held')));
	const heldQuery = getHeldEntriesInfiniteQuery(() => ({ all: isAdmin, entryId: heldEntryId }));
	const heldPages = $derived(heldQuery.data?.pages ?? []);
	const held = $derived(dedupeById(heldPages.flatMap((page) => page.items)));
	const heldTotal = $derived(heldPages[0]?.total ?? held.length);
	const heldLoading = $derived(heldQuery.isPending);
	const heldTaskIds = $derived(
		new Set(
			held.flatMap((entry) =>
				entry.files.flatMap((file) => (file.source_task_id ? [file.source_task_id] : []))
			)
		)
	);
	// A download that grabbed the wrong edition can hunt again from its entry.
	const verdictTaskIds = $derived(
		new Set(allItems.filter((task) => task.wrong_product_verdict_at != null).map((task) => task.id))
	);
	function verdictTaskOf(entry: (typeof held)[number]): string | null {
		if (entry.origin !== 'download') return null;
		return (
			entry.files.find((file) => file.source_task_id && verdictTaskIds.has(file.source_task_id))
				?.source_task_id ?? null
		);
	}

	const clear = createClearFinishedMutation();
	const stopAll = createStopAllRetriesMutation();
	const retryAll = createRetryAllFailedMutation();
	const clearQuarantine = createClearQuarantineMutation();

	// collapse auto-retry chains so each album is one row (latest attempt), then group into
	// the dashboard's stacked sections
	const tasks = $derived(
		collapseRetryChains(allItems).filter(
			(task) => !heldTaskIds.has(task.id) && !(heldEntryId != null && task.held_for_review)
		)
	);
	const sections = $derived(bucketSections(tasks));
	const liveTwins = $derived(indexLiveTwins(tasks));

	const hero = $derived(sections.now_spinning[0] ?? null);
	const spinningRest = $derived(sections.now_spinning.slice(1));
	const quarantineCount = $derived(
		isAdmin
			? (quarantineQuery.data?.pages.at(-1)?.total ??
					quarantineQuery.data?.pages.reduce((sum, page) => sum + page.items.length, 0) ??
					0)
			: 0
	);
	// "nothing at all" - no downloads, nothing held for review, and (for admins) nothing quarantined
	const isEmpty = $derived(
		tasks.length === 0 &&
			heldTotal === 0 &&
			quarantineCount === 0 &&
			heldEntryId == null &&
			!heldLoading &&
			!heldQuery.isError
	);

	function clearHeldFilter() {
		const url = new URL(page.url);
		url.searchParams.delete('held');
		if (url.href !== page.url.href) {
			void goto(url, { replaceState: true, noScroll: true, keepFocus: true });
		}
	}

	// History = everything terminal. Split the counts so the header is honest about how it went:
	// a download the app stopped because nothing was left to do is neither.
	const crateCount = $derived(
		sections.history.filter((t) => t.status === 'completed' || t.status === 'partial').length
	);
	const missedCount = $derived(
		sections.history.filter(
			(t) => t.status === 'failed' || (t.status === 'cancelled' && !isSettled(t))
		).length
	);
	const hasFailed = $derived(sections.history.some((t) => t.status === 'failed'));
	const historyLabel = $derived(
		[
			crateCount > 0 ? `${crateCount} in your crate` : null,
			missedCount > 0 ? `${missedCount} didn't make it` : null
		]
			.filter(Boolean)
			.join(' · ')
	);

	type PulseItem = {
		id: string;
		n: number;
		label: string;
		tone: 'live' | 'quiet' | 'done';
		opensHistory?: boolean;
	};

	const pulse = $derived(
		(
			[
				{ id: 'queue-spinning', n: sections.now_spinning.length, label: 'spinning', tone: 'live' },
				{ id: 'queue-hunting', n: sections.wanted.length, label: 'still hunting', tone: 'quiet' },
				{ id: 'queue-needs-you', n: sections.needs_you.length, label: 'needs you', tone: 'quiet' },
				{ id: 'queue-to-decide', n: heldTotal, label: 'to decide', tone: 'quiet' },
				{ id: 'queue-cueing', n: sections.cueing.length, label: 'cueing up', tone: 'quiet' },
				{
					id: 'queue-history',
					n: crateCount,
					label: 'in your crate',
					tone: 'done',
					opensHistory: true
				}
			] satisfies PulseItem[]
		).filter((p) => p.n > 0)
	);

	let historyOpen = $state(false);
	let quarantineOpen = $state(false);
	let clearQuarantineOpen = $state(false);

	async function jumpTo(event: MouseEvent, item: PulseItem) {
		event.preventDefault();
		if (item.opensHistory && !historyOpen) {
			historyOpen = true;
			await tick();
		}
		const target = document.getElementById(item.id);
		if (!target) return;
		const still = matchMedia('(prefers-reduced-motion: reduce)').matches;
		target.scrollIntoView({ behavior: still ? 'auto' : 'smooth', block: 'start' });
		history.replaceState(history.state, '', `#${item.id}`);
	}
</script>

<div class="space-y-9">
	{#if query.isLoading}
		<div class="space-y-4" aria-busy="true">
			<div class="skeleton h-5 w-80 max-w-full rounded"></div>
			<div class="skeleton h-44 w-full rounded-box"></div>
			<div class="skeleton h-24 w-full rounded-box"></div>
			<div class="skeleton h-24 w-full rounded-box"></div>
		</div>
	{:else if query.isError && !query.data}
		<div class="alert alert-error flex flex-wrap items-center justify-between gap-3" role="alert">
			<span>Couldn't load your downloads.</span>
			<Button variant="outline" size="xs" onclick={() => void query.refetch()}>Retry</Button>
		</div>
	{:else}
		<DownloadClientBanner issues={clientIssues} paused={sourcesPaused} />
		{#if isEmpty}
			<EmptyState
				icon={Download}
				title="Nothing on the turntable"
				description="Request an album and you'll watch it search, download, and land in your library here."
				ctaLabel="Browse Library"
				ctaHref="/library/albums"
			/>
		{:else}
			{#if pulse.length > 0}
				<nav class="dl-pulse" aria-label="Jump to queue section">
					{#each pulse as p, i (p.id)}
						{#if i > 0}<span class="dl-pulse__dot" aria-hidden="true">·</span>{/if}
						<a
							href="#{p.id}"
							class="dl-pulse__part"
							data-tone={p.tone}
							onclick={(e) => jumpTo(e, p)}
						>
							<span class="dl-pulse__text"><span class="dl-pulse__n">{p.n}</span> {p.label}</span>
						</a>
					{/each}
				</nav>
			{/if}

			<!-- NOW SPINNING -->
			{#if sections.now_spinning.length > 0}
				<section id="queue-spinning" class="scroll-mt-24">
					<QueueSectionHead title="Now spinning" count={sections.now_spinning.length} />
					<div class="space-y-3">
						{#if hero}<NowPressingHero task={hero} />{/if}
						{#each spinningRest as task (task.id)}
							<DownloadItem {task} />
						{/each}
					</div>
				</section>
			{/if}

			<!-- STILL HUNTING (auto-retry ladder; "Wanted" is the requests page's word) -->
			{#if sections.wanted.length > 0}
				<section id="queue-hunting" class="scroll-mt-24">
					<QueueSectionHead
						title="Still hunting"
						aside="auto-retrying"
						count={sections.wanted.length}
					>
						{#snippet actions()}
							<Button
								variant="outline"
								size="sm"
								icon={Square}
								onclick={() => stopAll.mutate()}
								disabled={stopAll.isPending}
								title="Stop auto-retrying every still-hunting album - they won't be watched for later either"
							>
								Stop all
							</Button>
						{/snippet}
					</QueueSectionHead>
					<div class="space-y-3">
						{#each sections.wanted as task (task.id)}
							<WantedCard {task} {retryLadderMinutes} />
						{/each}
					</div>
				</section>
			{/if}

			<!-- NEEDS YOU -->
			{#if sections.needs_you.length > 0}
				<section id="queue-needs-you" class="scroll-mt-24">
					<QueueSectionHead
						title="Needs you"
						aside="pick a release"
						count={sections.needs_you.length}
					/>
					<div class="space-y-3">
						{#each sections.needs_you as task (task.id)}
							<DownloadItem {task} />
						{/each}
					</div>
				</section>
			{/if}

			<!-- HELD: files waiting for a decision -->
			{#if held.length > 0 || heldEntryId != null || heldLoading || heldQuery.isError}
				<HeldSection
					id="queue-to-decide"
					entries={held}
					total={heldTotal}
					hasMore={heldQuery.hasNextPage}
					loadingMore={heldQuery.isFetchingNextPage}
					loadMoreError={heldQuery.isFetchNextPageError}
					onloadmore={() => void heldQuery.fetchNextPage()}
					retryTaskOf={verdictTaskOf}
					{heldEntryId}
					loading={heldLoading}
					error={heldQuery.isError}
					onretry={() => void heldQuery.refetch()}
					onshowall={clearHeldFilter}
				/>
			{/if}

			<!-- CUEING UP -->
			{#if sections.cueing.length > 0}
				<section id="queue-cueing" class="scroll-mt-24">
					<QueueSectionHead title="Cueing up" count={sections.cueing.length} />
					<div class="space-y-3">
						{#each sections.cueing as task (task.id)}
							<DownloadItem {task} />
						{/each}
					</div>
				</section>
			{/if}

			<!-- HISTORY and QUARANTINE: collapsed until opened -->
			{#if sections.history.length > 0 || quarantineCount > 0}
				<div class={historyOpen || quarantineOpen ? 'space-y-9' : 'space-y-4'}>
					{#if sections.history.length > 0}
						<section id="queue-history" class="scroll-mt-24">
							<QueueSectionHead
								title="History"
								note={historyLabel}
								open={historyOpen}
								ontoggle={() => (historyOpen = !historyOpen)}
							>
								{#snippet actions()}
									{#if historyOpen}
										{#if hasFailed}
											<Button
												variant="outline"
												size="sm"
												icon={RotateCcw}
												onclick={() => retryAll.mutate()}
												disabled={retryAll.isPending}
												title="Retry every failed download"
											>
												Retry all failed
											</Button>
										{/if}
										<Button
											variant="ghost"
											size="sm"
											icon={Trash2}
											onclick={() => clear.mutate()}
											disabled={clear.isPending}
											title="Hide finished, stopped and failed downloads"
										>
											Clear
										</Button>
									{/if}
								{/snippet}
							</QueueSectionHead>
							{#if historyOpen}
								<div class="space-y-3">
									{#each sections.history as task (task.id)}
										<DownloadItem
											{task}
											liveTaskId={liveTwinFromIndex(task, liveTwins)?.id ?? null}
										/>
									{/each}
								</div>
							{/if}
						</section>
					{/if}

					<!-- admins only -->
					{#if quarantineCount > 0}
						<section>
							<QueueSectionHead
								title="Quarantine"
								count={quarantineCount}
								open={quarantineOpen}
								ontoggle={() => (quarantineOpen = !quarantineOpen)}
							>
								{#snippet actions()}
									{#if quarantineOpen}
										<Button
											variant="ghost"
											size="sm"
											icon={Trash2}
											class="max-sm:min-h-11"
											onclick={() => (clearQuarantineOpen = true)}
											disabled={clearQuarantine.isPending}
											title="Remove every entry so blocked sources can be tried again"
										>
											Clear all
										</Button>
									{/if}
								{/snippet}
							</QueueSectionHead>
							{#if quarantineOpen}<QuarantinePanel />{/if}
						</section>
					{/if}
				</div>
			{/if}
		{/if}
		{#if query.hasNextPage || query.isFetchNextPageError}
			<div class="flex flex-col items-center gap-2 pt-2">
				{#if totalTasks > allItems.length}
					<p class="font-mono text-xs text-muted">
						{allItems.length} of {totalTasks} downloads loaded
					</p>
				{/if}
				{#if query.isFetchNextPageError}
					<p role="alert" class="text-sm text-error">Couldn't load more downloads - try again.</p>
				{/if}
				<Button
					variant="outline"
					class="max-sm:min-h-11"
					loading={query.isFetchingNextPage}
					loadingLabel="Loading downloads..."
					onclick={() => void query.fetchNextPage()}
				>
					Load more downloads
				</Button>
			</div>
		{/if}
	{/if}
</div>

<ConfirmDialog
	bind:open={clearQuarantineOpen}
	title="Clear the quarantine?"
	message="Every blocked source can be picked again."
	confirmLabel="Clear all"
	tone="danger"
	pending={clearQuarantine.isPending}
	onconfirm={() => clearQuarantine.mutateAsync()}
/>

<style>
	.dl-pulse {
		display: flex;
		flex-wrap: wrap;
		align-items: baseline;
		gap: 0.25rem 1rem;
		font-family: var(--font-mono);
		font-size: 1.125rem;
		font-weight: 600;
		letter-spacing: 0.14em;
		text-transform: uppercase;
		color: var(--color-base-content);
	}
	.dl-pulse__dot {
		color: var(--dn-muted);
		user-select: none;
	}
	.dl-pulse__part {
		display: inline-flex;
		align-items: baseline;
		white-space: nowrap;
		color: inherit;
		border-radius: 3px;
		padding: 0.125rem 0.0625rem;
		text-decoration: none;
		cursor: pointer;
	}
	.dl-pulse__text {
		text-decoration: underline;
		text-decoration-color: transparent;
		text-underline-offset: 0.3em;
		text-decoration-thickness: 1.5px;
		transition: text-decoration-color 140ms ease;
	}
	.dl-pulse__part:hover .dl-pulse__text,
	.dl-pulse__part:focus-visible .dl-pulse__text {
		text-decoration-color: currentColor;
	}
	.dl-pulse__part:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: 3px;
	}
	.dl-pulse__part[data-tone='live'],
	.dl-pulse__n {
		color: var(--dn-title);
	}
	.dl-pulse__part[data-tone='quiet'] .dl-pulse__n {
		color: var(--color-base-content);
	}
	@media (max-width: 639px) {
		.dl-pulse {
			align-items: center;
			gap: 0.125rem 0.625rem;
			font-size: 0.8125rem;
			letter-spacing: 0.08em;
		}
		.dl-pulse__part {
			align-items: center;
			min-height: 2.75rem;
		}
	}
</style>
