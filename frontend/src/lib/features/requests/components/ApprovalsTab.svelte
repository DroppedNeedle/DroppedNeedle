<script lang="ts">
	import { SvelteMap } from 'svelte/reactivity';
	import { fade, fly } from '$lib/ui/motion';
	import { Check, ShieldCheck, X } from 'lucide-svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import {
		getApprovalBatchesQuery,
		getApprovalsQuery
	} from '$lib/features/requests/queries/RequestQueries.svelte';
	import {
		createApproveRequestMutation,
		createRejectRequestMutation
	} from '$lib/features/requests/queries/RequestMutations.svelte';
	import type { RequestItem, RequestKind } from '$lib/features/requests/queries/types';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import ApprovalBatchCard from './ApprovalBatchCard.svelte';
	import RequestRow from './RequestRow.svelte';
	import RequestsAlert from './RequestsAlert.svelte';
	import RequestsEmpty from './RequestsEmpty.svelte';
	import RequestSkeleton from './RequestSkeleton.svelte';
	import { formatScheduledLong } from '$lib/features/following/state/releaseDate';
	import { itemKind, itemRequestKey, requestKey } from './requestItems';

	interface Props {
		active: boolean;
		oncount?: (count: number) => void;
		/** What waits on the Auto-downloads tab, named when this tab is empty. */
		autoCount?: number;
		onopenauto?: () => void;
	}

	let { active, oncount, autoCount = 0, onopenauto }: Props = $props();

	// Fetched on every admin visit, not only on this tab, so its badge is live.
	const approvalsQuery = getApprovalsQuery(() => authStore.isAdmin);
	const batchesQuery = getApprovalBatchesQuery(() => authStore.isAdmin);
	const approvalItems = $derived<RequestItem[]>(approvalsQuery.data?.items ?? []);
	// One card per press and per person asking to add albums from the server.
	const cards = $derived([
		...(batchesQuery.data?.library_adds ?? []),
		...(batchesQuery.data?.cards ?? [])
	]);
	const approvalLoading = $derived(approvalsQuery.isPending || batchesQuery.isPending);
	const approvalError = $derived(
		approvalsQuery.isError || batchesQuery.isError ? "Couldn't load pending approvals" : null
	);
	const waiting = $derived(approvalItems.length + cards.length);

	// A card is one decision, so it counts once.
	$effect(() => oncount?.((approvalsQuery.data?.count ?? approvalItems.length) + cards.length));

	const approveRequestMutation = createApproveRequestMutation();
	const rejectRequestMutation = createRejectRequestMutation();
	const pendingActions = new SvelteMap<string, 'approve' | 'reject'>();

	async function handleApprove(mbid: string, requestKind: RequestKind) {
		const key = requestKey(mbid, requestKind);
		if (pendingActions.has(key)) return;
		pendingActions.set(key, 'approve');
		try {
			await approveRequestMutation.mutateAsync({ mbid, kind: requestKind });
		} catch {
			// the mutation already toasted the failure
		} finally {
			pendingActions.delete(key);
		}
	}

	async function handleReject(mbid: string, requestKind: RequestKind) {
		const key = requestKey(mbid, requestKind);
		if (pendingActions.has(key)) return;
		pendingActions.set(key, 'reject');
		try {
			await rejectRequestMutation.mutateAsync({ mbid, kind: requestKind });
		} catch {
			// the mutation already toasted the failure
		} finally {
			pendingActions.delete(key);
		}
	}
</script>

{#if active}
	<div in:fade={{ duration: 150 }}>
		{#if approvalError}
			<RequestsAlert
				message={approvalError}
				onretry={() => {
					void approvalsQuery.refetch();
					void batchesQuery.refetch();
				}}
			/>
		{/if}

		{#if approvalLoading && waiting === 0}
			<RequestSkeleton count={3} buttons={2} />
		{:else if waiting === 0}
			<RequestsEmpty
				icon={ShieldCheck}
				tone="success"
				title={autoCount > 0 ? 'No pending requests' : 'No pending approvals'}
			>
				{#if autoCount > 0}
					{autoCount} {autoCount === 1 ? 'waits' : 'wait'} in Auto-downloads.
				{:else}
					Requests from regular users will appear here for your review.
				{/if}
				{#snippet action()}
					{#if autoCount > 0 && onopenauto}
						<Button variant="primary" size="display-sm" class="mt-5" onclick={onopenauto}>
							Open Auto-downloads
						</Button>
					{/if}
				{/snippet}
			</RequestsEmpty>
		{:else}
			<div class="flex flex-col gap-4">
				{#each cards as card (card.id)}
					<ApprovalBatchCard {card} />
				{/each}
				{#each approvalItems as item, i (itemRequestKey(item))}
					{@const rowKey = itemRequestKey(item)}
					{@const rowPending = pendingActions.get(rowKey)}
					<div in:fly={{ y: 12, duration: 200, delay: i * 30 }}>
						<RequestRow>
							{#snippet cover()}
								<AlbumImage
									mbid={itemKind(item) === 'track'
										? (item.track_release_group_mbid ?? '')
										: item.musicbrainz_id}
									customUrl={null}
									alt={item.album_title}
									size="sm"
									rounded="none"
									className="w-full h-full"
								/>
							{/snippet}
							{#snippet aside()}
								<div class="flex flex-wrap justify-end gap-2.5">
									<Button
										variant="primary"
										size="display-sm"
										icon={Check}
										loading={rowPending === 'approve'}
										disabled={Boolean(rowPending)}
										onclick={() => void handleApprove(item.musicbrainz_id, itemKind(item))}
									>
										Approve
									</Button>
									<Button
										variant="danger-ghost"
										size="display-sm"
										icon={X}
										loading={rowPending === 'reject'}
										disabled={Boolean(rowPending)}
										onclick={() => void handleReject(item.musicbrainz_id, itemKind(item))}
									>
										Reject
									</Button>
								</div>
							{/snippet}
							{#if itemKind(item) === 'track'}
								<div class="flex min-w-0 items-center gap-2.5">
									<span class="rq-pill rq-pill--neutral rq-pill--outline">Track</span>
									<p class="rq-title">{item.track_title ?? 'Unknown track'}</p>
								</div>
								<p class="truncate text-sm text-muted">{item.album_title}</p>
							{:else}
								<p class="rq-title">{item.album_title}</p>
							{/if}
							<p class="rq-artist">{item.artist_name}</p>
							<p class="rq-meta mt-2">
								{#if item.year}
									<span>{item.year}</span>
								{/if}
								{#if item.scheduled_for}
									<span>Scheduled for {formatScheduledLong(item.scheduled_for)}</span>
								{/if}
								{#if item.requested_by_name}
									<span>Requested by {item.requested_by_name}</span>
								{/if}
							</p>
						</RequestRow>
					</div>
				{/each}
			</div>
		{/if}
	</div>
{/if}
