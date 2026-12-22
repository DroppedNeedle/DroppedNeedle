<!--
	Library Management > Genres > Album queue sub-tab. Keyset-paged list of
	albums needing genre review (untagged, unmapped, mixed tracks, overridden,
	or all) with search and quick Edit genres / Save & next stepping.
-->
<script lang="ts">
	import { ArrowRight, Search, Tags } from 'lucide-svelte';

	import { getLibraryManagementGenreAlbumsQuery } from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import type {
		GenreAlbumQueueFilter,
		GenreCleanupAlbumRow
	} from '$lib/features/library-management/queries/types';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import Input from '$lib/ui/Input.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { localAlbumHref } from '$lib/utils/entityRoutes';
	import AlbumGenreEditorModal from './AlbumGenreEditorModal.svelte';

	interface Props {
		profileId: string | null;
		rootId: string | null;
	}

	let { profileId, rootId }: Props = $props();

	let filter = $state<GenreAlbumQueueFilter>('needs_review');
	let search = $state('');
	let editorOpen = $state(false);
	let editingAlbumId = $state('');
	let editingAlbumTitle = $state('');
	let queuedNext = $state<{ id: string; title: string } | null>(null);
	let savedEditingIndex = $state(-1);

	const filterOptions: Array<{ value: GenreAlbumQueueFilter; label: string }> = [
		{ value: 'needs_review', label: 'Needs review' },
		{ value: 'untagged', label: 'Untagged' },
		{ value: 'unmapped', label: 'Unmapped' },
		{ value: 'mixed', label: 'Mixed tracks' },
		{ value: 'overridden', label: 'Overridden' },
		{ value: 'all', label: 'All albums' }
	];

	const queueQuery = getLibraryManagementGenreAlbumsQuery(
		() => authStore.user?.id,
		() => ({
			filter,
			search,
			rootId,
			profileId,
			limit: 50
		})
	);

	const albums = $derived<GenreCleanupAlbumRow[]>(
		queueQuery.data?.pages.flatMap((page) => page.items) ?? []
	);

	const editingIndex = $derived(
		editingAlbumId ? albums.findIndex((row) => row.local_album_id === editingAlbumId) : -1
	);
	const nextAlbum = $derived(
		editingIndex >= 0 && editingIndex + 1 < albums.length ? albums[editingIndex + 1] : null
	);

	function openEditor(row: GenreCleanupAlbumRow): void {
		editingAlbumId = row.local_album_id;
		editingAlbumTitle = row.title;
		queuedNext = null;
		savedEditingIndex = -1;
		editorOpen = true;
	}

	function handleBeforeSave(): void {
		const idx = albums.findIndex((row) => row.local_album_id === editingAlbumId);
		savedEditingIndex = idx;
		const next = idx >= 0 && idx + 1 < albums.length ? albums[idx + 1] : null;
		queuedNext = next ? { id: next.local_album_id, title: next.title } : null;
	}

	function handleSaved(_result: unknown, advanceNext: boolean): void {
		if (!advanceNext) {
			queuedNext = null;
			savedEditingIndex = -1;
			editorOpen = false;
			return;
		}
		// Mutation invalidation may already have removed the saved album from a
		// filtered queue, so prefer the snapshotted neighbor before falling back
		// to the album that shifted into its slot.
		const target =
			queuedNext ??
			(nextAlbum ? { id: nextAlbum.local_album_id, title: nextAlbum.title } : null) ??
			(savedEditingIndex >= 0 && albums.length > 0
				? (() => {
						const fallback = albums[Math.min(savedEditingIndex, albums.length - 1)];
						return fallback && fallback.local_album_id !== editingAlbumId
							? { id: fallback.local_album_id, title: fallback.title }
							: null;
					})()
				: null);
		queuedNext = null;
		savedEditingIndex = -1;
		if (target) {
			editingAlbumId = target.id;
			editingAlbumTitle = target.title;
			editorOpen = true;
		} else {
			editorOpen = false;
		}
	}
</script>

<div class="space-y-4">
	<Card variant="bordered" padding="none">
		<div
			class="flex flex-col gap-3 border-b border-line p-4 sm:flex-row sm:items-center sm:justify-between"
		>
			<div class="grid flex-1 gap-3 sm:grid-cols-[13rem_minmax(0,1fr)]">
				<SelectField
					label="Queue filter"
					bare
					size="sm"
					class="w-full"
					options={filterOptions}
					bind:value={filter}
				/>
				<Input
					label="Search albums"
					size="sm"
					class="w-full"
					placeholder="Filter by album title or artist..."
					icon={Search}
					bind:value={search}
				/>
			</div>
			<p class="text-xs text-muted tabular-nums">
				{albums.length}
				{albums.length === 1 ? 'album' : 'albums'} loaded
			</p>
		</div>

		<QueryBoundary
			query={queueQuery}
			what="album genre queue"
			isEmpty={(data) => data.pages.every((page) => page.items.length === 0)}
		>
			{#snippet loading()}
				<div class="space-y-2 p-4">
					<div class="skeleton h-14 rounded-field"></div>
					<div class="skeleton h-14 rounded-field"></div>
					<div class="skeleton h-14 rounded-field"></div>
				</div>
			{/snippet}

			{#snippet empty()}
				<div class="p-6">
					<EmptyState
						icon={Tags}
						title="No albums match this filter"
						description="Try switching the queue filter or clearing the search box."
					/>
				</div>
			{/snippet}

			{#snippet children(_data)}
				<ul class="divide-y divide-line">
					{#each albums as row (row.local_album_id)}
						<li
							class="flex flex-col gap-3 px-4 py-3 sm:flex-row sm:items-center sm:justify-between"
						>
							<div class="flex min-w-0 items-center gap-3">
								<AlbumImage
									albumId={row.local_album_id}
									alt={row.title}
									size="xs"
									source="local"
									artMissing={!row.has_cover}
								/>
								<div class="min-w-0">
									<div class="flex flex-wrap items-center gap-1.5">
										<a
											href={localAlbumHref(row.local_album_id)}
											class="truncate text-sm font-semibold text-title hover:underline"
										>
											{row.title}
										</a>
										{#if row.untagged}
											<StatusChip tone="warning" size="xs">Untagged</StatusChip>
										{/if}
										{#if row.mixed_across_tracks}
											<StatusChip tone="warning" size="xs">Mixed tracks</StatusChip>
										{/if}
										{#if row.unmapped_genres.length > 0}
											<StatusChip tone="neutral" size="xs">
												{row.unmapped_genres.length} unmapped
											</StatusChip>
										{/if}
										{#if row.has_album_override}
											<StatusChip tone="info" size="xs">Override</StatusChip>
										{:else if row.track_override_count > 0}
											<StatusChip tone="info" size="xs">
												{row.track_override_count} track
												{row.track_override_count === 1 ? 'override' : 'overrides'}
											</StatusChip>
										{/if}
									</div>
									<p class="truncate text-xs text-muted">
										{row.album_artist_name ?? 'Unknown artist'}
										{#if row.year}
											<span aria-hidden="true">&nbsp;·&nbsp;</span>{row.year}
										{/if}
										<span aria-hidden="true">&nbsp;·&nbsp;</span>{row.track_count}
										{row.track_count === 1 ? 'track' : 'tracks'}
										{#if row.current_genres.length > 0}
											<span aria-hidden="true">&nbsp;·&nbsp;</span>{row.current_genres.join(', ')}
										{/if}
									</p>
									{#if row.proposed_genres.length > 0}
										<div class="mt-1 flex flex-wrap items-center gap-1.5 text-xs">
											<ArrowRight class="size-3 shrink-0 text-muted" aria-hidden="true" />
											<span class="sr-only">Proposed genres:</span>
											{#each row.proposed_genres as genre (genre)}
												<StatusChip tone="info" size="xs" wrap class="max-w-full break-words">
													{genre}
												</StatusChip>
											{/each}
										</div>
									{/if}
									{#if row.excluded_by_limit.length > 0}
										<p class="mt-0.5 text-xs text-muted">
											Excluded by limit: {row.excluded_by_limit.join(', ')}
										</p>
									{/if}
								</div>
							</div>

							<div class="shrink-0">
								<Button variant="outline" size="xs" icon={Tags} onclick={() => openEditor(row)}>
									Edit genres
								</Button>
							</div>
						</li>
					{/each}
				</ul>

				{#if queueQuery.hasNextPage}
					<div class="flex justify-center border-t border-line p-3">
						<AsyncButton
							variant="outline"
							size="sm"
							pending={queueQuery.isFetchingNextPage}
							onclick={() => queueQuery.fetchNextPage()}
						>
							Load more
						</AsyncButton>
					</div>
				{/if}
			{/snippet}
		</QueryBoundary>
	</Card>
</div>

{#if editingAlbumId}
	<AlbumGenreEditorModal
		bind:open={editorOpen}
		albumId={editingAlbumId}
		albumTitle={editingAlbumTitle}
		hasNext={Boolean(nextAlbum)}
		onbeforesave={handleBeforeSave}
		onsaved={handleSaved}
	/>
{/if}
