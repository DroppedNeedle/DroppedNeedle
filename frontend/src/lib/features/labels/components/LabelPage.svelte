<script lang="ts">
	import { onDestroy } from 'svelte';
	import { Tag } from 'lucide-svelte';
	import { getLabelQuery, getLabelReleasesQuery } from '../queries/LabelQueries.svelte';
	import { createAddLabelAlbumsMutation } from '../queries/LabelMutations.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import ServiceErrorState from '$lib/ui/ServiceErrorState.svelte';
	import PlaceMark from '$lib/features/album/components/PlaceMark.svelte';
	import { withBasePath } from '$lib/utils/basePath';

	let { id }: { id: string } = $props();
	const label = getLabelQuery(() => id);
	const catalogue = getLabelReleasesQuery(() => id);
	const add = createAddLabelAlbumsMutation();
	const editions = $derived(catalogue.data?.pages.flatMap((page) => page.items) ?? []);
	const total = $derived(catalogue.data?.pages[0]?.total);
	let preparing = $state(false);
	let preparation = 0;
	let selection = $state<{ albumIds: string[]; userId: string; labelId: string } | null>(null);
	let confirmOpen = $state(false);
	const validSelection = $derived(
		selection?.userId === authStore.user?.id && selection?.labelId === id
	);

	function cancelPreparation() {
		preparation += 1;
		preparing = false;
	}
	onDestroy(cancelPreparation);

	async function prepareAdd() {
		const userId = authStore.user?.id;
		if (!userId) return;
		const labelId = id;
		const run = ++preparation;
		preparing = true;
		selection = null;
		try {
			let data = catalogue.data;
			let cursor = data?.pages.at(-1)?.next_cursor;
			const visited: string[] = [];
			while (cursor) {
				if (run !== preparation || id !== labelId || authStore.user?.id !== userId) return;
				if (visited.includes(cursor)) throw new Error('The catalogue repeated a page.');
				visited.push(cursor);
				const result = await catalogue.fetchNextPage();
				if (result.error) throw result.error;
				data = result.data;
				cursor = data?.pages.at(-1)?.next_cursor;
			}
			if (run !== preparation || id !== labelId || authStore.user?.id !== userId) return;
			const albumIds = [
				...new Set(
					(data?.pages.flatMap((page) => page.items) ?? [])
						.filter((release) => release.place === 'on_server' && release.local_album_id)
						.map((release) => release.local_album_id as string)
				)
			];
			if (!albumIds.length) {
				toastStore.show({
					message: 'No additional albums from this label are available on the server.',
					type: 'info'
				});
				return;
			}
			selection = { albumIds, userId, labelId };
			confirmOpen = true;
		} catch (error) {
			if (run === preparation)
				toastStore.fromError(error, 'Could not load the complete label catalogue. Try again.');
		} finally {
			if (run === preparation) preparing = false;
		}
	}

	async function confirmAdd() {
		if (!selection || !validSelection) return;
		await add.mutateAsync(selection);
		confirmOpen = false;
		selection = null;
	}
</script>

<svelte:head><title>{label.data?.name ?? 'Record label'} - DroppedNeedle</title></svelte:head>

<QueryBoundary query={label} what="this record label">
	{#snippet children(recordLabel)}
		<ListPageHeader
			title={recordLabel.name}
			eyebrow="Record label"
			fitTitle
			count={total == null ? null : `${total} release editions`}
			subtitle={[recordLabel.country, recordLabel.disambiguation].filter(Boolean).join(' · ')}
			lede="Browse releases across artists. Add matching editions already available on this server to your library."
			backHref={withBasePath('/search')}
			backLabel="Back to search"
		>
			{#snippet actions()}
				<Button
					variant="primary"
					disabled={!catalogue.data ||
						catalogue.isError ||
						catalogue.isFetchingNextPage ||
						preparing ||
						add.isPending}
					loading={preparing || add.isPending}
					onclick={prepareAdd}
				>
					Add all available to library
				</Button>
			{/snippet}
		</ListPageHeader>
	{/snippet}
</QueryBoundary>

<div class="space-y-5 px-4 pb-10 sm:px-6 lg:px-8">
	{#if preparing}
		<div role="status" class="flex flex-wrap items-center gap-3 font-mono text-sm">
			Loading catalogue: {editions.length}{total == null ? '' : ` of ${total}`} editions
			<Button variant="ghost" onclick={cancelPreparation}>Cancel</Button>
		</div>
	{/if}
	<QueryBoundary query={catalogue} what="label releases">
		{#if editions.length === 0}
			<EmptyState
				icon={Tag}
				title="No releases listed"
				description="The metadata provider has no releases listed for this label yet."
			/>
		{:else}
			<ul class="divide-y divide-line border-y border-line">
				{#each editions as release, index (`${release.release_mbid}:${index}`)}
					<li class="flex flex-wrap items-center justify-between gap-3 py-4">
						<div class="min-w-0 flex-1">
							{#if release.local_album_id || release.release_group_mbid}
								<a
									class="inline-flex min-h-11 items-center font-display text-2xl text-title hover:underline"
									href={withBasePath(
										`/album/${release.local_album_id ?? release.release_group_mbid}`
									)}
								>
									{release.title}
								</a>
							{:else}<span class="font-display text-2xl text-title">{release.title}</span>{/if}
							<p class="text-sm">{release.artist_name}</p>
							<p class="font-mono text-xs text-muted">
								{[
									release.date,
									release.release_type,
									release.country,
									...release.labels
										.filter((credit) => credit.id === (label.data?.id ?? id))
										.map((credit) => credit.catalog_number)
								]
									.filter(Boolean)
									.join(' · ')}
							</p>
						</div>
						{#if release.place === 'not_held'}<span class="font-mono text-xs text-muted">
								Not on server
							</span>{:else}<PlaceMark place={release.place} />{/if}
					</li>
				{/each}
			</ul>
			{#if catalogue.isFetchNextPageError}
				<ServiceErrorState
					error={catalogue.error}
					what="the next releases"
					onretry={() => catalogue.fetchNextPage()}
				/>
			{/if}
			{#if catalogue.hasNextPage}
				<Button
					disabled={preparing}
					loading={catalogue.isFetchingNextPage}
					onclick={() => catalogue.fetchNextPage()}
				>
					More releases
				</Button>
			{/if}
		{/if}
	</QueryBoundary>
</div>

<ConfirmDialog
	open={confirmOpen && validSelection}
	title="Add this label's available albums?"
	message={`${selection?.albumIds.length ?? 0} albums can be added from the server. Already-added albums and pending approvals are skipped. Missing audio stays outside your library.`}
	confirmLabel="Add to library"
	pending={add.isPending}
	canConfirm={validSelection}
	onconfirm={confirmAdd}
	oncancel={() => {
		confirmOpen = false;
		selection = null;
	}}
	onclose={() => {
		confirmOpen = false;
		selection = null;
	}}
/>
