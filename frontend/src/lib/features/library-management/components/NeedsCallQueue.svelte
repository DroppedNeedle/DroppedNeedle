<script lang="ts">
	import { ArrowUpRight, RotateCcw, TriangleAlert } from 'lucide-svelte';

	import EditionSheet from '$lib/features/library/components/edition/EditionSheet.svelte';
	import { getWaitingAlbumsQuery } from '$lib/features/library/queries/EditionQueries.svelte';
	import type { AlbumView } from '$lib/features/library/queries/types';
	import {
		createHandBackAllLibraryAlbumsMutation,
		createHandBackLibraryAlbumMutation
	} from '$lib/features/library-management/queries/LibraryManagementMutations.svelte';
	import {
		getLibraryManagementAutomaticSkippedQuery,
		getLibraryManagementTakeoversQuery
	} from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import { getRetagPairsQuery } from '$lib/features/library-management/queries/LibraryRetagPairQueries.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { albumHref } from '$lib/utils/entityRoutes';
	import RetagPairCard from './RetagPairCard.svelte';

	interface Props {
		enabled?: boolean;
		/** Total albums needing attention from overview, if already loaded. */
		totalCount?: number | null;
	}

	let { enabled = true, totalCount = null }: Props = $props();

	const takeoversQuery = getLibraryManagementTakeoversQuery(
		() => authStore.user?.id,
		() => enabled && authStore.isAdmin
	);
	const skippedQuery = getLibraryManagementAutomaticSkippedQuery(
		() => authStore.user?.id,
		() => enabled && authStore.isAdmin
	);
	const retagPairsQuery = getRetagPairsQuery(() => enabled && authStore.isAdmin);
	const unconfirmedQuery = getWaitingAlbumsQuery(
		() => (enabled ? authStore.user?.id : undefined),
		() => 'unconfirmed',
		6
	);
	const unmatchedQuery = getWaitingAlbumsQuery(
		() => (enabled ? authStore.user?.id : undefined),
		() => 'unmatched',
		6
	);

	const handBackOne = createHandBackLibraryAlbumMutation();
	const handBackAll = createHandBackAllLibraryAlbumsMutation();

	let editionSheetOpen = $state(false);
	let resolveCopies = $state<AlbumView[]>([]);
	let resolveGroupMbid = $state('');
	let handingBackAlbumId = $state<string | null>(null);

	async function handleHandBackAll(): Promise<void> {
		try {
			await handBackAll.mutateAsync();
		} catch {
			// Mutation onError reports feedback.
		}
	}

	async function handleHandBackOne(albumId: string): Promise<void> {
		handingBackAlbumId = albumId;
		try {
			await handBackOne.mutateAsync({ albumId });
		} catch {
			// Mutation onError reports feedback.
		} finally {
			if (handingBackAlbumId === albumId) handingBackAlbumId = null;
		}
	}

	const takeovers = $derived(takeoversQuery.data?.items ?? []);
	const handingBackCount = $derived(takeoversQuery.data?.handing_back ?? 0);
	const skipped = $derived(skippedQuery.data?.items ?? []);
	const retagPairs = $derived(retagPairsQuery.data?.items ?? []);
	const unconfirmed = $derived(unconfirmedQuery.data?.pages.flatMap((page) => page.items) ?? []);
	const unmatched = $derived(unmatchedQuery.data?.pages.flatMap((page) => page.items) ?? []);

	const loadedItems = $derived(
		takeovers.length + skipped.length + retagPairs.length + unconfirmed.length + unmatched.length
	);
	const displayCount = $derived(
		totalCount !== null ? Math.max(totalCount, loadedItems) : loadedItems
	);

	const queueBoundary = $derived({
		data: loadedItems,
		isPending:
			takeoversQuery.isPending &&
			skippedQuery.isPending &&
			unconfirmedQuery.isPending &&
			unmatchedQuery.isPending,
		isError:
			takeoversQuery.isError ||
			skippedQuery.isError ||
			retagPairsQuery.isError ||
			unconfirmedQuery.isError ||
			unmatchedQuery.isError,
		error:
			takeoversQuery.error ??
			skippedQuery.error ??
			retagPairsQuery.error ??
			unconfirmedQuery.error ??
			unmatchedQuery.error,
		refetch: () =>
			Promise.all([
				takeoversQuery.refetch(),
				skippedQuery.refetch(),
				retagPairsQuery.refetch(),
				unconfirmedQuery.refetch(),
				unmatchedQuery.refetch()
			])
	});

	function openEditionSheet(
		albumId: string,
		title: string,
		artist: string,
		groupMbid: string | null,
		trackCount = 0
	): void {
		resolveCopies = [
			{
				id: albumId,
				title,
				artist_id: '',
				artist_name: artist,
				release_group_mbid: groupMbid,
				release_mbid: null,
				year: null,
				track_count: trackCount,
				total_duration_seconds: 0,
				total_size_bytes: 0,
				identity_state: 'local_only',
				guess_contradicted: false,
				is_compilation: false,
				favorite: false,
				cover_available: false,
				art_missing: false,
				format: null,
				date_added: null,
				contribution_id: null,
				contribution_state: null
			}
		];
		resolveGroupMbid = groupMbid ?? '';
		editionSheetOpen = true;
	}
</script>

{#if queueBoundary.isError || queueBoundary.isPending || displayCount > 0}
	<section class="space-y-4" aria-label="Albums needing your call">
		<div class="flex flex-wrap items-center justify-between gap-2">
			<div>
				<h2 class="font-display text-lg uppercase text-title">
					{displayCount > 0 ? `Needs your call (${displayCount})` : 'Needs your call'}
				</h2>
				<p class="text-xs text-muted">
					Albums paused until you confirm an edition, use the files as they are now, or resolve a
					hold.
				</p>
			</div>
			<Button
				variant="outline"
				size="xs"
				icon={ArrowUpRight}
				href={withBasePath('/library/review')}
			>
				Open Check albums
			</Button>
		</div>

		<QueryBoundary
			query={queueBoundary}
			what="albums needing your call"
			isEmpty={() => loadedItems === 0}
		>
			{#snippet loading()}
				<div class="space-y-2">
					<div class="skeleton h-16 w-full rounded-box"></div>
					<div class="skeleton h-16 w-full rounded-box"></div>
				</div>
			{/snippet}
			{#snippet empty()}
				<Card variant="bordered" padding="md">
					<p class="text-sm text-muted">
						Open <a class="link" href={withBasePath('/library/review')}>Check albums</a> to review albums
						waiting for an edition.
					</p>
				</Card>
			{/snippet}

			{#if takeovers.length > 0}
				<Card variant="bordered" padding="none">
					<div
						class="flex flex-wrap items-center justify-between gap-3 border-b border-base-content/10 px-4 py-3"
					>
						<div class="flex items-center gap-2">
							<TriangleAlert class="size-4 text-warning" aria-hidden="true" />
							<h3 class="text-sm font-semibold text-title">
								Changed outside DroppedNeedle ({takeovers.length})
							</h3>
						</div>
						<AsyncButton
							variant="outline"
							size="xs"
							icon={RotateCcw}
							pending={handBackAll.isPending || handingBackCount > 0}
							pendingLabel={handingBackCount > 0
								? `Handing back ${handingBackCount}...`
								: 'Handing back...'}
							onclick={handleHandBackAll}
						>
							Use files as they are now (all)
						</AsyncButton>
					</div>
					<ul class="divide-y divide-base-content/10">
						{#each takeovers as item (item.album_id)}
							<li class="flex flex-wrap items-center justify-between gap-3 px-4 py-2.5 text-sm">
								<div class="min-w-0 flex-1">
									<a
										class="block truncate font-medium text-title hover:underline"
										href={albumHref(item.album_id)}
									>
										{item.album_title}
									</a>
									<p class="truncate text-xs text-muted">
										{item.artist_name ?? 'Unknown artist'} · {item.cause === 'run_undone'
											? 'Left alone after Undo'
											: item.cause === 'retag_followed'
												? 'Retagged outside DroppedNeedle'
												: 'Files edited outside DroppedNeedle'}
									</p>
								</div>
								<AsyncButton
									variant="outline"
									size="xs"
									pending={handingBackAlbumId === item.album_id}
									onclick={() => handleHandBackOne(item.album_id)}
								>
									Use the files as they are now
								</AsyncButton>
							</li>
						{/each}
					</ul>
				</Card>
			{/if}

			{#if unconfirmed.length > 0 || unmatched.length > 0}
				{@const waitingEdition = [...unconfirmed, ...unmatched]}
				<Card variant="bordered" padding="none">
					<div
						class="flex flex-wrap items-center justify-between gap-3 border-b border-base-content/10 px-4 py-3"
					>
						<h3 class="text-sm font-semibold text-title">
							Waiting for an edition ({waitingEdition.length > 8
								? `8 of ${waitingEdition.length}`
								: waitingEdition.length})
						</h3>
						<Button variant="ghost" size="xs" href={withBasePath('/library/review')}>
							View all in Check albums
						</Button>
					</div>
					<ul class="divide-y divide-base-content/10">
						{#each waitingEdition.slice(0, 8) as waiting (waiting.album_id)}
							<li class="flex flex-wrap items-center justify-between gap-3 px-4 py-2.5 text-sm">
								<div class="min-w-0 flex-1">
									<div class="flex flex-wrap items-center gap-2">
										<span class="truncate font-medium text-title">{waiting.title}</span>
										<StatusChip size="xs" tone="warning">
											{waiting.state === 'unconfirmed' ? 'Best guess' : 'Unmatched'}
										</StatusChip>
									</div>
									<p class="truncate text-xs text-muted">
										{waiting.artist_name} · {waiting.reason.message}
									</p>
								</div>
								<Button
									variant="outline"
									size="xs"
									onclick={() =>
										openEditionSheet(
											waiting.album_id,
											waiting.title,
											waiting.artist_name,
											waiting.release_group_mbid ?? null,
											waiting.file_count
										)}
								>
									Resolve edition
								</Button>
							</li>
						{/each}
					</ul>
				</Card>
			{/if}

			{#if skipped.length > 0}
				<Card variant="bordered" padding="none">
					<div class="border-b border-base-content/10 px-4 py-3">
						<h3 class="text-sm font-semibold text-title">
							Skipped automatically ({skipped.length})
						</h3>
					</div>
					<ul class="divide-y divide-base-content/10">
						{#each skipped as item (item.album_id)}
							<li class="flex flex-wrap items-center justify-between gap-3 px-4 py-2.5 text-sm">
								<div class="min-w-0 flex-1">
									<a
										class="block truncate font-medium text-title hover:underline"
										href={albumHref(item.album_id)}
									>
										{item.album_title}
									</a>
									<p class="truncate text-xs text-muted">
										{item.artist_name ?? 'Unknown artist'} · {item.reason.message}
									</p>
								</div>
								<Button variant="ghost" size="xs" href={albumHref(item.album_id)}>
									Open album
								</Button>
							</li>
						{/each}
					</ul>
				</Card>
			{/if}

			{#if retagPairs.length > 0}
				<div class="space-y-2">
					<h3 class="text-sm font-semibold text-title">
						Retagged albums to join ({retagPairs.length})
					</h3>
					<div class="space-y-2">
						{#each retagPairs as pair (`${pair.old_album.id}-${pair.new_album.id}`)}
							<RetagPairCard {pair} />
						{/each}
					</div>
				</div>
			{/if}
		</QueryBoundary>
	</section>
{/if}

<EditionSheet
	bind:open={editionSheetOpen}
	copies={resolveCopies}
	groupMbid={resolveGroupMbid}
	backLabel="Back to Organize"
/>
