<script lang="ts">
	import { browser } from '$app/environment';
	import { goto } from '$app/navigation';
	import { onMount } from 'svelte';
	import { CalendarClock, Check, Clock, Disc3, Plus } from 'lucide-svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import MediaTile from '$lib/media/MediaTile.svelte';
	import MediaTileSkeleton from '$lib/media/MediaTileSkeleton.svelte';
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import Tabs, { type TabItem } from '$lib/ui/Tabs.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import Button from '$lib/ui/Button.svelte';
	import FollowEmpty from '$lib/features/following/components/FollowEmpty.svelte';
	import { getRecentReleasesQuery } from '$lib/features/following/queries/FollowQueries.svelte';
	import { createMarkNewReleasesSeenMutation } from '$lib/features/following/queries/FollowMutations.svelte';
	import {
		formatCalendarStamp,
		formatScheduledShort
	} from '$lib/features/following/state/releaseDate';
	import { createRequestAlbumMutation } from '$lib/features/downloads/queries/DownloadMutations.svelte';
	import { getActiveRequestsQuery } from '$lib/features/requests/queries/RequestQueries.svelte';
	import type { NewRelease } from '$lib/features/following/queries/types';
	import type { components } from '$lib/api/v3/openapi';
	import { withBasePath } from '$lib/utils/basePath';
	import { albumHref, artistHref } from '$lib/utils/entityRoutes';
	import { SvelteMap, SvelteSet, SvelteURL } from 'svelte/reactivity';

	type RequestStatus = components['schemas']['RequestStatus'];
	type ReleaseTab = 'released' | 'upcoming';
	type PeriodValue = '30' | '90' | '365';

	interface TileRequestState {
		status: RequestStatus;
		scheduledFor: string | null;
	}

	interface OptimisticRequestState extends TileRequestState {
		sinceUpdatedAt: number;
	}

	const PAGE = 48;
	const MAX_LIMIT = 480; // the backend caps the recent endpoint at 500
	const PERIODS: { value: PeriodValue; label: string }[] = [
		{ value: '30', label: 'Last 30 days' },
		{ value: '90', label: 'Last 90 days' },
		{ value: '365', label: 'Last year' }
	];

	function readInitialTab(): ReleaseTab {
		if (!browser) return 'released';
		const raw = new SvelteURL(window.location.href).searchParams.get('tab');
		return raw === 'upcoming' ? 'upcoming' : 'released';
	}

	function readInitialPeriod(): PeriodValue {
		if (!browser) return '30';
		const raw = new SvelteURL(window.location.href).searchParams.get('period');
		return raw === '90' || raw === '365' ? raw : '30';
	}

	function readInitialHideOwned(): boolean {
		if (!browser) return false;
		const raw = new SvelteURL(window.location.href).searchParams.get('hideOwned');
		return raw === '1' || raw === 'true';
	}

	let tab = $state<ReleaseTab>(readInitialTab());
	let limit = $state(PAGE);
	let period = $state<PeriodValue>(readInitialPeriod());
	let hideOwned = $state(readInitialHideOwned());

	function syncSearchParams(
		nextTab: ReleaseTab,
		nextPeriod: PeriodValue,
		nextHideOwned: boolean
	): void {
		if (!browser) return;
		const url = new SvelteURL(window.location.href);
		if (nextTab === 'upcoming') url.searchParams.set('tab', 'upcoming');
		else url.searchParams.delete('tab');
		if (nextPeriod === '30') url.searchParams.delete('period');
		else url.searchParams.set('period', nextPeriod);
		if (!nextHideOwned) url.searchParams.delete('hideOwned');
		else url.searchParams.set('hideOwned', '1');
		void goto(url, { replaceState: true, noScroll: true, keepFocus: true });
	}

	function selectTab(next: ReleaseTab): void {
		if (next === tab) return;
		tab = next;
		limit = PAGE;
		syncSearchParams(next, period, hideOwned);
	}

	// Released and Upcoming are local SQLite reads; fetching both keeps tab
	// switching instant and drives the Upcoming count badge.
	const releasedQuery = getRecentReleasesQuery(
		() => Number(period),
		() => (tab === 'released' ? limit : PAGE),
		() => !hideOwned,
		() => 'recent'
	);
	const upcomingQuery = getRecentReleasesQuery(
		() => 30,
		() => (tab === 'upcoming' ? limit : PAGE),
		() => !hideOwned,
		() => 'upcoming'
	);
	const activeQuery = $derived(tab === 'upcoming' ? upcomingQuery : releasedQuery);

	const tabs = $derived<TabItem<ReleaseTab>[]>([
		{ id: 'released', label: 'Released', icon: Disc3 },
		{
			id: 'upcoming',
			label: 'Upcoming',
			icon: CalendarClock,
			count:
				upcomingQuery.data && upcomingQuery.data.total > 0 ? upcomingQuery.data.total : undefined
		}
	]);

	// Persisted active requests so Scheduled / Awaiting approval / Requested
	// chips survive reloads and live SSE updates.
	const activeRequestsQuery = getActiveRequestsQuery(() => true);
	const activeRequestMap = $derived.by(() => {
		const map: Record<string, TileRequestState> = {};
		for (const item of activeRequestsQuery.data?.items ?? []) {
			if (item.request_kind === 'album') {
				map[item.musicbrainz_id.toLowerCase()] = {
					status: item.status,
					scheduledFor: item.scheduled_for ?? null
				};
			}
		}
		return map;
	});

	const request = createRequestAlbumMutation();
	const optimisticRequests = new SvelteMap<string, OptimisticRequestState>();
	const pendingRequests = new SvelteSet<string>();

	// visiting this page is what clears the sidebar new-releases badge
	const markSeen = createMarkNewReleasesSeenMutation();
	onMount(() => markSeen.mutate(undefined));

	function requestStateOf(mbid: string): TileRequestState | null {
		const key = mbid.toLowerCase();
		const live = activeRequestMap[key];
		if (live) return live;
		const optimistic = optimisticRequests.get(key);
		if (optimistic && activeRequestsQuery.dataUpdatedAt <= optimistic.sinceUpdatedAt) {
			return optimistic;
		}
		return null;
	}

	async function onRequest(item: NewRelease): Promise<void> {
		const key = item.release_group_mbid.toLowerCase();
		if (pendingRequests.has(key)) return;
		pendingRequests.add(key);
		const beforeUpdatedAt = activeRequestsQuery.dataUpdatedAt;
		try {
			const result = await request.mutateAsync({
				release_group_mbid: item.release_group_mbid,
				artist_name: item.artist_name,
				album_title: item.title,
				artist_mbid: item.artist_mbid,
				release_date: item.first_release_date ?? null,
				made_from: 'new_releases'
			});
			if (result.success) {
				optimisticRequests.set(key, {
					status: result.status,
					scheduledFor: result.scheduled_for ?? null,
					sinceUpdatedAt: beforeUpdatedAt
				});
			}
		} catch {
			// DownloadMutations already toasted the error
		} finally {
			pendingRequests.delete(key);
		}
	}
</script>

<svelte:head>
	<title>{tab === 'upcoming' ? 'Upcoming Releases' : 'New Releases'} - DroppedNeedle</title>
</svelte:head>

<div class="min-h-[calc(100vh-200px)]">
	<ListPageHeader
		title="New Releases"
		ticket="DN / CC 3.2 - ALB"
		backHref={withBasePath('/following')}
		backLabel="Back to Following"
	>
		{#snippet actions()}
			<div class="nr-controls">
				<label class="nr-hide">
					<span>Hide owned</span>
					<ToggleRow
						bare
						label="Hide owned"
						bind:checked={
							() => hideOwned,
							(next) => {
								hideOwned = next;
								syncSearchParams(tab, period, next);
							}
						}
					/>
				</label>
				{#if tab === 'released'}
					<div class="nr-period">
						<SelectField
							label="Time period"
							size="sm"
							options={PERIODS}
							bind:value={
								() => period,
								(next) => {
									period = next;
									syncSearchParams(tab, next, hideOwned);
								}
							}
						/>
					</div>
				{/if}
			</div>
		{/snippet}
	</ListPageHeader>

	<div class="px-4 pb-10 sm:px-6 lg:px-8">
		<Tabs
			{tabs}
			selected={tab}
			onselect={selectTab}
			look="border"
			idPrefix="new-releases"
			label="Release window"
			class="mb-6"
		>
			<QueryBoundary
				query={activeQuery}
				what={tab === 'upcoming' ? 'upcoming releases' : 'new releases'}
			>
				{#snippet loading()}
					<div
						class="dn-list-grid"
						aria-busy="true"
						aria-label={tab === 'upcoming' ? 'Loading upcoming releases' : 'Loading new releases'}
					>
						{#each Array(10) as _, i (i)}
							<MediaTileSkeleton />
						{/each}
					</div>
				{/snippet}
				{#snippet empty()}
					<div class="nr-empty">
						{#if tab === 'upcoming'}
							<FollowEmpty
								icon={CalendarClock}
								titleAs="h2"
								title={hideOwned ? 'Nothing left to pre-request' : 'Nothing on the horizon'}
								description={hideOwned
									? 'Every announced upcoming release is already in your library.'
									: 'When an artist you follow announces an upcoming release, it shows up here.'}
								ctaLabel="Your Artists"
								ctaHref={withBasePath('/following/artists')}
							/>
						{:else}
							<FollowEmpty
								icon={Disc3}
								titleAs="h2"
								title={hideOwned ? 'Nothing left to grab' : 'Nothing released in this period'}
								description={hideOwned
									? 'Every release from this period is already in your library.'
									: 'When an artist you follow puts out something new, it shows up here.'}
								ctaLabel="Your Artists"
								ctaHref={withBasePath('/following/artists')}
							/>
						{/if}
					</div>
				{/snippet}
				{#snippet children(data)}
					{@const items = data.items}
					{@const total = data.total}
					{@const primaryUpcomingMbid =
						tab === 'upcoming'
							? (items.find(
									(entry) => !entry.in_library && !requestStateOf(entry.release_group_mbid)
								)?.release_group_mbid ?? null)
							: null}
					<div class="dn-list-grid">
						{#each items as item (item.release_group_mbid)}
							{@const reqState = requestStateOf(item.release_group_mbid)}
							{@const isPending = pendingRequests.has(item.release_group_mbid.toLowerCase())}
							{@const schedShort = reqState?.scheduledFor
								? formatScheduledShort(reqState.scheduledFor)
								: null}
							<div class="nr-item">
								<MediaTile
									title={item.title}
									titleAs="h2"
									href={albumHref(item.release_group_mbid)}
									label="Open {item.title}"
								>
									{#snippet art()}
										<AlbumImage
											mbid={item.release_group_mbid}
											alt={item.title}
											size="full"
											requestSize={250}
											className="h-full w-full"
										/>
									{/snippet}
								</MediaTile>
								<div class="nr-item__foot">
									<a href={artistHref(item.artist_mbid)} class="nr-item__artist">
										{item.artist_name}
									</a>
									{#if tab === 'upcoming'}
										<div class="nr-stamp">
											{formatCalendarStamp(item.first_release_date)}
										</div>
										<div class="nr-item__row nr-item__row--upcoming">
											{#if item.in_library}
												<StatusChip tone="action" size="xs">In library</StatusChip>
											{:else if reqState?.status === 'awaiting_approval'}
												<div class="nr-item__status">
													<StatusChip tone="warning" size="xs" wrap icon={Clock}>
														Awaiting approval
													</StatusChip>
													{#if schedShort}
														<span class="nr-item__hold">Holds until {schedShort}</span>
													{/if}
												</div>
											{:else if reqState && schedShort}
												<StatusChip tone="info" size="xs" wrap icon={CalendarClock}>
													<span class="min-w-0">
														Scheduled<span aria-hidden="true">&nbsp;·&nbsp;</span>{schedShort}
													</span>
												</StatusChip>
											{:else if reqState}
												<StatusChip tone="neutral" size="xs" wrap icon={Check}>
													Requested
												</StatusChip>
											{:else}
												<Button
													variant={item.release_group_mbid === primaryUpcomingMbid
														? 'primary'
														: 'outline'}
													size="xs"
													icon={CalendarClock}
													loading={isPending}
													disabled={isPending}
													onclick={() => void onRequest(item)}
												>
													Pre-request
												</Button>
											{/if}
										</div>
									{:else}
										<div class="nr-item__row">
											<span class="nr-item__date">{item.first_release_date ?? ''}</span>
											{#if item.in_library}
												<StatusChip tone="action" size="xs">In library</StatusChip>
											{:else if reqState?.status === 'awaiting_approval'}
												<StatusChip tone="warning" size="xs" icon={Clock}>
													Awaiting approval
												</StatusChip>
											{:else if reqState}
												<Button variant="outline" size="xs" icon={Check} disabled>Requested</Button>
											{:else}
												<Button
													variant="outline"
													size="xs"
													icon={Plus}
													loading={isPending}
													disabled={isPending}
													onclick={() => void onRequest(item)}
												>
													Request
												</Button>
											{/if}
										</div>
									{/if}
								</div>
							</div>
						{/each}
					</div>

					{#if items.length < total && limit < MAX_LIMIT}
						<div class="mt-8 flex justify-center">
							<Button
								variant="outline"
								size="display-sm"
								disabled={activeQuery.isFetching}
								onclick={() => (limit = Math.min(limit + PAGE, MAX_LIMIT))}
							>
								{activeQuery.isFetching ? 'Loading...' : `Load more (${total - items.length} more)`}
							</Button>
						</div>
					{/if}
				{/snippet}
			</QueryBoundary>
		</Tabs>
	</div>
</div>

<style>
	.nr-controls {
		display: flex;
		align-items: flex-end;
		gap: 1.5rem;
	}
	.nr-hide {
		display: flex;
		align-items: center;
		gap: 0.75rem;
		min-height: 2rem;
		margin-bottom: 0.25rem;
		cursor: pointer;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 700;
		letter-spacing: 0.14em;
		text-transform: uppercase;
	}
	.nr-period {
		width: 11.5rem;
	}
	.nr-period :global(.fieldset) {
		padding: 0;
	}
	.nr-period :global(.fieldset-legend) {
		padding: 0 0 0.375rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 700;
		letter-spacing: 0.12em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}

	.nr-empty {
		max-width: 46rem;
		margin-inline: auto;
		padding-top: 0.5rem;
	}

	.nr-item {
		min-width: 0;
	}
	.nr-item__foot {
		padding: 0 0.25rem;
	}
	.nr-item__artist {
		display: block;
		overflow: hidden;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		color: var(--dn-muted);
		text-overflow: ellipsis;
		white-space: nowrap;
		transition: color 150ms;
	}
	.nr-item__artist:hover {
		color: var(--dn-title);
		text-decoration: underline;
	}
	.nr-stamp {
		margin-top: 0.4375rem;
		padding: 0.25rem 0.5rem;
		border: 1px solid var(--dn-edge);
		border-radius: 0.25rem;
		background-color: var(--color-base-300);
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.06em;
		text-transform: uppercase;
		font-variant-numeric: tabular-nums;
		color: var(--color-base-content);
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.nr-item__row {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.375rem 0.5rem;
		min-height: 1.5rem;
		margin-top: 0.5rem;
	}
	.nr-item__row--upcoming {
		justify-content: flex-start;
	}
	.nr-item__status {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		gap: 0.25rem;
	}
	.nr-item__hold {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		letter-spacing: 0.04em;
		font-variant-numeric: tabular-nums;
		color: var(--dn-muted);
	}
	.nr-item__date {
		white-space: nowrap;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		letter-spacing: 0.04em;
		color: var(--dn-muted);
		font-variant-numeric: tabular-nums;
	}

	@media (max-width: 767px) {
		.nr-controls {
			grid-column: 1 / -1;
			justify-content: space-between;
			gap: 1rem;
		}
		.nr-period {
			width: 10rem;
		}
		.nr-item__row :global(.btn) {
			min-height: 2.75rem;
		}
	}
</style>
