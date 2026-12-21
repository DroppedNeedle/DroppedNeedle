<!--
	Playlists > Import > From ListenBrainz: the person's own ListenBrainz
	playlists, the ones they made and the ones they edit, each imported with
	one press. One imported before opens the playlist it became.
-->
<script lang="ts">
	import { goto } from '$app/navigation';
	import { ListMusic } from 'lucide-svelte';
	import { ApiError } from '$lib/api/errors';
	import {
		createImportListenBrainzPlaylistMutation,
		getListenBrainzPlaylistsQuery
	} from '$lib/features/playlists/queries/listenbrainz.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import PageHeader from '$lib/ui/PageHeader.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { providerUnavailableMessage } from '$lib/utils/serviceError';

	const playlists = getListenBrainzPlaylistsQuery();
	const importer = createImportListenBrainzPlaylistMutation();
	let importing = $state<string | null>(null);

	async function importOne(id: string, title: string) {
		if (importing) return;
		importing = id;
		try {
			const { playlist_id } = await importer.mutateAsync(id);
			await goto(withBasePath(`/playlists/${playlist_id}`));
		} catch (error) {
			toastStore.show({
				message:
					providerUnavailableMessage(error) ??
					(error instanceof ApiError && error.status === 400
						? error.message
						: `Couldn't import "${title}"`),
				type: 'error'
			});
		} finally {
			importing = null;
		}
	}
</script>

<svelte:head>
	<title>Import from ListenBrainz - DroppedNeedle</title>
</svelte:head>

<div class="min-h-[calc(100vh-200px)]">
	<PageHeader
		subtitle="Bring the playlists you made or edit on ListenBrainz into DroppedNeedle."
		backHref="/playlists"
		backLabel="Back to playlists"
	>
		{#snippet title()}Import from ListenBrainz{/snippet}
	</PageHeader>
	<div class="mx-auto max-w-3xl px-4 pb-12 sm:px-6 lg:px-8">
		<QueryBoundary
			query={playlists}
			what="your ListenBrainz playlists"
			isEmpty={(data) => data.playlists.length === 0}
		>
			{#snippet empty()}
				<EmptyState
					icon={ListMusic}
					title="No playlists on ListenBrainz yet"
					description="Playlists you make or edit on ListenBrainz show here."
					ctaLabel="Back to playlists"
					ctaHref="/playlists"
				/>
			{/snippet}
			{#snippet children(data)}
				<Card variant="paper" padding="none">
					<ul class="divide-y divide-base-300">
						{#each data.playlists as playlist (playlist.id)}
							{@const title = playlist.title || 'Untitled playlist'}
							<li class="flex items-center gap-4 px-4 py-3">
								<div class="min-w-0 flex-1">
									<p class="truncate font-semibold">{title}</p>
									<p class="truncate text-sm text-base-content/70">by {playlist.creator}</p>
								</div>
								{#if playlist.imported_as}
									<Button
										variant="outline"
										size="sm"
										href={withBasePath(`/playlists/${playlist.imported_as}`)}
									>
										Open
									</Button>
								{:else}
									<Button
										variant="primary"
										size="sm"
										loading={importing === playlist.id}
										disabled={importing !== null}
										onclick={() => void importOne(playlist.id, title)}
									>
										Import
									</Button>
								{/if}
							</li>
						{/each}
					</ul>
				</Card>
			{/snippet}
		</QueryBoundary>
	</div>
</div>
