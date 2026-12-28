<script lang="ts">
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { getYouTubeLinksQuery } from '$lib/features/youtube/queries/youtube.svelte';
	import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
	import YouTubeIcon from '$lib/media/icons/YouTubeIcon.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import MediaTileSkeleton from '$lib/media/MediaTileSkeleton.svelte';
	import YouTubeLinkModal from '$lib/features/youtube/components/YouTubeLinkModal.svelte';
	import YouTubeDetailModal from '$lib/features/youtube/components/YouTubeDetailModal.svelte';
	import ContextMenu from '$lib/ui/ContextMenu.svelte';
	import type { MenuItem } from '$lib/ui/ContextMenu.svelte';
	import { queueMenuItems } from '$lib/features/player/state/queueMenu';
	import type { YouTubeLink } from '$lib/features/youtube/queries/types';
	import { Plus, Info, Play, Shuffle, ListMusic } from 'lucide-svelte';
	import LibraryFilterBar from '$lib/features/remote-library/components/LibraryFilterBar.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import CardTitle from '$lib/ui/CardTitle.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { count } from '$lib/utils/formatting';
	import {
		linkedItems,
		ytCardQuickPlay,
		ytCardQuickShuffle,
		ytCardAddToPlaylist
	} from '$lib/features/youtube/components/youtubeCardPlayback';

	const integrations = useIntegrationStatus();

	const linksQuery = getYouTubeLinksQuery();
	const links = $derived(linksQuery.data ?? []);
	const isEmpty = $derived(linksQuery.data !== undefined && links.length === 0);
	let searchQuery = $state('');
	let playingAlbumId = $state<string | null>(null);
	let shufflingAlbumId = $state<string | null>(null);

	let filteredLinks = $derived(
		searchQuery.trim()
			? links.filter((l) => {
					const q = searchQuery.trim().toLowerCase();
					return l.album_name.toLowerCase().includes(q) || l.artist_name.toLowerCase().includes(q);
				})
			: links
	);

	let editModalOpen = $state(false);
	let editingLink = $state<YouTubeLink | null>(null);

	let detailModalOpen = $state(false);
	let detailLink = $state<YouTubeLink | null>(null);
	let returnToDetailAfterEdit = $state<YouTubeLink | null>(null);

	function openAddModal(): void {
		editingLink = null;
		editModalOpen = true;
	}

	function openDetail(link: YouTubeLink): void {
		detailLink = link;
		detailModalOpen = true;
	}

	function handleDetailEdit(link: YouTubeLink): void {
		returnToDetailAfterEdit = link;
		detailModalOpen = false;
		editingLink = link;
		editModalOpen = true;
	}

	// The delete and save mutations keep the cached list in step.
	function handleDetailDelete(): void {
		detailLink = null;
	}

	function handleDetailClose(): void {
		detailLink = null;
	}

	function handleEditModalSave(link: YouTubeLink): void {
		if (returnToDetailAfterEdit) {
			detailLink = link;
			detailModalOpen = true;
			returnToDetailAfterEdit = null;
		}
		editingLink = null;
	}

	function handleEditModalClose(): void {
		if (returnToDetailAfterEdit) {
			const current = links.find((l) => l.album_id === returnToDetailAfterEdit!.album_id);
			if (current) {
				detailLink = current;
				detailModalOpen = true;
			}
			returnToDetailAfterEdit = null;
		}
		editingLink = null;
	}

	function getCardMenuItems(link: YouTubeLink): MenuItem[] {
		return [
			...queueMenuItems(() => linkedItems(link)),
			{
				label: 'Add to Playlist',
				icon: ListMusic,
				onclick: () => void ytCardAddToPlaylist(link)
			}
		];
	}

	async function quickPlay(link: YouTubeLink, e: Event): Promise<void> {
		e.stopPropagation();
		e.preventDefault();
		if (playingAlbumId === link.album_id) return;
		playingAlbumId = link.album_id;
		try {
			await ytCardQuickPlay(link);
		} finally {
			playingAlbumId = null;
		}
	}

	async function quickShuffle(link: YouTubeLink, e: Event): Promise<void> {
		e.stopPropagation();
		e.preventDefault();
		if (shufflingAlbumId === link.album_id) return;
		shufflingAlbumId = link.album_id;
		try {
			await ytCardQuickShuffle(link);
		} finally {
			shufflingAlbumId = null;
		}
	}
</script>

<svelte:head><title>YouTube Links - DroppedNeedle</title></svelte:head>

{#snippet headerActions()}
	<Button variant="primary" size="display-sm" icon={Plus} onclick={openAddModal}>Add link</Button>
{/snippet}

<div class="yt-head">
	<ListPageHeader
		title="YouTube Links"
		count={linksQuery.data ? count(links.length, 'link', 'links') : null}
		ticket="DN / CC 3.2 - YT"
		fitTitle
		backHref={withBasePath('/library')}
		backLabel="Back to library"
		backStyle="link"
		actions={isEmpty ? undefined : headerActions}
	>
		{#snippet mark()}
			<span class="yt-head__badge" aria-hidden="true">
				<YouTubeIcon class="yt-head__icon" />
			</span>
		{/snippet}
	</ListPageHeader>
</div>

<div class="px-4 pb-10 sm:px-6 lg:px-8">
	{#if !integrations.current.youtube}
		<Card variant="note" tone="warning" padding="sm" class="mb-6">
			<div class="flex items-start gap-2.5 text-sm text-base-content">
				<Info class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
				<p>
					{#if authStore.isAdmin}
						YouTube is not enabled. <a href={settingsHref('youtube')} class="link">
							Enable it in Settings
						</a> to use YouTube features.
					{:else}
						YouTube is not enabled. An admin can enable YouTube in Settings.
					{/if}
				</p>
			</div>
		</Card>
	{:else if !integrations.current.youtube_api}
		<Card variant="note" padding="sm" class="mb-6">
			<div class="flex items-start gap-2.5 text-sm text-base-content">
				<Info class="mt-0.5 size-4 shrink-0 text-primary" aria-hidden="true" />
				<p>
					{#if authStore.isAdmin}
						YouTube API is not configured. You can add links manually, or <a
							href={settingsHref('youtube')}
							class="link"
						>
							enable the API in Settings
						</a> for auto-generation.
					{:else}
						YouTube API is not configured. You can add links manually, or an admin can enable the
						API in Settings.
					{/if}
				</p>
			</div>
		</Card>
	{/if}

	<QueryBoundary query={linksQuery} what="YouTube links">
		{#snippet loading()}
			<div class="dn-list-grid">
				{#each Array(12) as _, i (`skeleton-${i}`)}
					<MediaTileSkeleton kind="album" />
				{/each}
			</div>
		{/snippet}
		{#snippet empty()}
			<EmptyState
				icon={YouTubeIcon}
				title="No saved YouTube links"
				description="Generate links from album pages or add one manually."
			>
				{#snippet actions()}
					<Button variant="primary" size="sm" icon={Plus} onclick={openAddModal}>Add link</Button>
				{/snippet}
			</EmptyState>
		{/snippet}
		<LibraryFilterBar
			bind:searchQuery
			placeholder="Search links"
			ariaLabel="Search YouTube links"
			resultCount={searchQuery.trim() ? filteredLinks.length : null}
		/>

		{#if filteredLinks.length === 0}
			<EmptyState
				icon={YouTubeIcon}
				title="No matching links"
				description="Try a different search term."
			/>
		{:else}
			<div class="dn-list-grid">
				{#each filteredLinks as link (link.album_id)}
					<Card
						variant="raised"
						padding="none"
						as="article"
						class="yt-card group relative isolate w-full transition-colors hover:border-edge hover:bg-neutral"
					>
						<div class="yt-card-art relative aspect-square overflow-hidden">
							<AlbumImage
								mbid={link.album_id}
								customUrl={link.cover_url}
								alt={link.album_name}
								size="full"
								requestSize={250}
								rounded="none"
								className="h-full w-full"
							/>
						</div>

						<div class="flex flex-1 flex-col gap-1.5 p-3">
							<CardTitle class="text-sm leading-snug">
								<button
									type="button"
									class="yt-card-trigger line-clamp-2 min-h-10 w-full cursor-pointer text-left after:absolute after:inset-0 after:z-10 after:content-[''] focus-visible:outline-none"
									aria-label="Open {link.album_name}"
									onclick={() => openDetail(link)}
								>
									{link.album_name}
								</button>
							</CardTitle>
							<p class="truncate text-xs text-muted">{link.artist_name}</p>
							{#if link.video_id || link.track_count > 0}
								<div
									class="mt-auto flex flex-wrap items-center gap-x-1.5 gap-y-1 pt-1 font-mono text-xs text-muted tabular-nums"
								>
									{#if link.video_id}
										<StatusChip tone="info" size="xs">Full video</StatusChip>
									{/if}
									{#if link.track_count > 0}
										<span>{count(link.track_count, 'track', 'tracks')}</span>
									{/if}
								</div>
							{/if}
						</div>

						<div class="yt-card-overlay">
							<div class="yt-card-menu absolute top-2 right-2">
								<ContextMenu
									items={getCardMenuItems(link)}
									position="end"
									size="xs"
									triggerVariant="neutral"
									label="More actions for {link.album_name}"
								/>
							</div>

							<div
								class="yt-card-play absolute right-2 bottom-2 flex items-center gap-1.5 opacity-0 transition-opacity group-focus-within:opacity-100 group-hover:opacity-100 [@media(hover:none)]:opacity-100"
							>
								<IconButton
									variant="neutral"
									size="sm"
									icon={Shuffle}
									label="Shuffle {link.album_name}"
									loading={shufflingAlbumId === link.album_id}
									onclick={(e) => quickShuffle(link, e)}
								/>
								<IconButton
									variant="primary"
									size="sm"
									icon={Play}
									label="Play {link.album_name}"
									class="[&_svg]:fill-current"
									loading={playingAlbumId === link.album_id}
									onclick={(e) => quickPlay(link, e)}
								/>
							</div>
						</div>
					</Card>
				{/each}
			</div>
		{/if}
	</QueryBoundary>
</div>

<YouTubeDetailModal
	bind:open={detailModalOpen}
	link={detailLink}
	onclose={handleDetailClose}
	onedit={handleDetailEdit}
	ondelete={handleDetailDelete}
/>

<YouTubeLinkModal
	bind:open={editModalOpen}
	editLink={editingLink}
	onclose={handleEditModalClose}
	onsave={handleEditModalSave}
/>

<style>
	.yt-head__badge {
		display: grid;
		place-items: center;
		width: 4.5rem;
		height: 4.5rem;
		margin-top: 1.5rem;
		border: 1px solid var(--dn-edge);
		border-radius: 999px;
		background: var(--color-base-200);
		color: var(--color-primary);
	}
	.yt-head__badge :global(.yt-head__icon) {
		width: 2.25rem;
		height: 2.25rem;
	}

	.yt-card-art {
		border-radius: calc(var(--radius-box) - 1px) calc(var(--radius-box) - 1px) 0 0;
	}

	.yt-card-overlay {
		position: absolute;
		inset: 0 0 auto 0;
		z-index: 20;
		aspect-ratio: 1;
		pointer-events: none;
	}
	.yt-card-overlay > * {
		pointer-events: auto;
	}

	:global(.yt-card) {
		isolation: isolate;
	}

	:global(.yt-card:has(.yt-card-trigger:focus-visible)) {
		outline: 2px solid var(--dn-focus);
		outline-offset: 2px;
	}

	@media (max-width: 1399px) {
		.yt-head__badge {
			width: 3.75rem;
			height: 3.75rem;
		}
		.yt-head__badge :global(.yt-head__icon) {
			width: 1.875rem;
			height: 1.875rem;
		}
	}

	@media (max-width: 767px) {
		.yt-head__badge {
			width: 2.75rem;
			height: 2.75rem;
			margin-top: 0;
		}
		.yt-head__badge :global(.yt-head__icon) {
			width: 1.5rem;
			height: 1.5rem;
		}
	}

	@media (pointer: coarse) {
		.yt-head :global(.dn-lph__backlink) {
			min-height: 2.75rem;
		}
		.yt-card-menu :global(summary) {
			--size: 2.75rem;
			width: 2.75rem;
			height: 2.75rem;
		}
		.yt-card-play :global(.btn) {
			--size: 2.75rem;
			min-width: 2.75rem;
			min-height: 2.75rem;
		}
	}
</style>
