<!--
	Playlists > Import > From ListenBrainz: the person's own ListenBrainz
	playlists, the ones they made and the ones they edit. Styled to match
	Import from Spotify: torn-paper ListenBrainz sticker, status card with
	Import all and Refresh, and a square MediaTile grid with 2x2 mosaics on
	imported playlists and in-place Re-import.
-->
<script lang="ts">
	import { goto } from '$app/navigation';
	import { useQueryClient } from '@tanstack/svelte-query';
	import {
		ArrowLeft,
		Check,
		CircleCheck,
		Download,
		ListMusic,
		LoaderCircle,
		RefreshCw,
		TriangleAlert,
		UserRound
	} from 'lucide-svelte';
	import { ApiError } from '$lib/api/errors';
	import { isRedactedPlaylist, type PlaylistSummary } from '$lib/api/playlists';
	import {
		createImportListenBrainzPlaylistMutation,
		getListenBrainzPlaylistsQuery
	} from '$lib/features/playlists/queries/listenbrainz.svelte';
	import { getPlaylistListV3Query } from '$lib/features/playlists/queries/PlaylistV3Queries.svelte';
	import { toPageList } from '$lib/features/playlists/queries/playlistV3Adapter';
	import { profileHref, settingsHref } from '$lib/features/settings/state/settingsPages';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import ListenBrainzIcon from '$lib/media/icons/ListenBrainzIcon.svelte';
	import MediaTile from '$lib/media/MediaTile.svelte';
	import MediaTileSkeleton from '$lib/media/MediaTileSkeleton.svelte';
	import PlaylistMosaic from '$lib/media/PlaylistMosaic.svelte';
	import { applyEffectsIn, playlistsChanged } from '$lib/queries/effects';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { providerUnavailableMessage } from '$lib/utils/serviceError';

	const queryClient = useQueryClient();
	const playlistsQuery = getListenBrainzPlaylistsQuery();
	const localPlaylistsQuery = getPlaylistListV3Query(() => authStore.isAuthenticated);
	const importer = createImportListenBrainzPlaylistMutation();

	let importing = $state<string | null>(null);
	let importingAll = $state(false);
	let importAllProgress = $state({ done: 0, total: 0 });

	const playlistList = $derived(playlistsQuery.data?.playlists ?? []);
	const unimportedCount = $derived(playlistList.filter((p) => !p.imported_as).length);
	const importedCount = $derived(playlistList.length - unimportedCount);

	const localById = $derived(
		new Map(
			toPageList(localPlaylistsQuery.data ?? [])
				.filter((p): p is PlaylistSummary => !isRedactedPlaylist(p))
				.map((p) => [p.id, p])
		)
	);

	const isInitialLoading = $derived(playlistsQuery.isPending && playlistsQuery.data === undefined);
	const hasFatalError = $derived(playlistsQuery.isError && playlistsQuery.data === undefined);
	const isListenBrainzOff = $derived(
		playlistsQuery.error instanceof ApiError &&
			playlistsQuery.error.status === 400 &&
			playlistsQuery.error.message.toLowerCase().includes('turned off')
	);
	const isListenBrainzUnlinked = $derived(
		playlistsQuery.error instanceof ApiError &&
			playlistsQuery.error.status === 400 &&
			!isListenBrainzOff
	);
	const isTokenRejected = $derived(
		playlistsQuery.error instanceof ApiError && playlistsQuery.error.status === 409
	);
	const isWarningError = $derived(isListenBrainzOff || isListenBrainzUnlinked || isTokenRejected);

	async function importOne(id: string, title: string, reimport: boolean) {
		if (importing || importingAll) return;
		importing = id;
		try {
			const { playlist_id } = await importer.mutateAsync({ id });
			if (reimport) {
				toastStore.show({
					message: `Re-imported "${title}"`,
					type: 'success'
				});
			} else {
				await goto(withBasePath(`/playlists/${playlist_id}`));
			}
		} catch (error) {
			const fallback = reimport
				? `"${title}" could not be re-imported`
				: `"${title}" could not be imported`;
			toastStore.show({
				message:
					providerUnavailableMessage(error) ??
					(error instanceof ApiError && (error.status === 400 || error.status === 409)
						? error.message
						: fallback),
				type: 'error'
			});
		} finally {
			importing = null;
		}
	}

	async function handleImportAll() {
		if (importing || importingAll) return;
		const unimported = playlistList.filter((p) => !p.imported_as);
		if (unimported.length === 0) return;

		importingAll = true;
		importAllProgress = { done: 0, total: unimported.length };
		let imported = 0;
		let failed = 0;
		let stopMessage: string | null = null;

		try {
			for (const playlist of unimported) {
				try {
					await importer.mutateAsync({ id: playlist.id, refresh: false });
					imported++;
				} catch (error) {
					failed++;
					if (
						error instanceof ApiError &&
						(error.status === 400 || error.status === 409 || error.status === 503)
					) {
						stopMessage =
							providerUnavailableMessage(error) ??
							(error.status === 400 || error.status === 409 ? error.message : null);
						break;
					}
				}
				importAllProgress = { done: importAllProgress.done + 1, total: unimported.length };
			}
			if (imported > 0) {
				await applyEffectsIn(queryClient, [playlistsChanged(authStore.user?.id)]);
			}
		} finally {
			importingAll = false;
		}

		if (failed === 0) {
			toastStore.show({
				message: `Imported ${imported} playlist${imported === 1 ? '' : 's'}`,
				type: 'success'
			});
		} else if (imported === 0) {
			toastStore.show({
				message: stopMessage ?? 'ListenBrainz playlists could not be imported',
				type: 'error'
			});
		} else {
			toastStore.show({
				message: stopMessage
					? `Imported ${imported} of ${unimported.length} playlists. ${stopMessage}`
					: `Imported ${imported} of ${unimported.length} playlists (${failed} failed)`,
				type: 'info'
			});
		}
	}
</script>

<svelte:head>
	<title>Import from ListenBrainz - DroppedNeedle</title>
</svelte:head>

<div class="space-y-10 px-4 pt-5 pb-10 sm:px-6 lg:px-8">
	<header class="lb-head">
		<div class="lb-head__title-row">
			<IconButton
				variant="outline"
				icon={ArrowLeft}
				label="Back to playlists"
				href={withBasePath('/playlists')}
			/>
			<div class="min-w-0">
				<h1 class="lb-head__title">Import from ListenBrainz</h1>
				<p class="lb-head__line">
					Bring the playlists you made or edit on ListenBrainz into DroppedNeedle.
				</p>
			</div>
		</div>

		<div class="lb-head__body">
			<div class="dn-decor lb-sticker" aria-hidden="true">
				<Card variant="torn" padding="none" class="lb-sticker__paper">
					<span class="lb-sticker__logo">
						<ListenBrainzIcon class="size-full" twoTone />
					</span>
				</Card>
			</div>

			<div class="lb-head__status">
				{#if isInitialLoading}
					<div class="lb-status" aria-busy="true">
						<div class="skeleton size-6 rounded-full"></div>
						<div class="flex flex-1 flex-col gap-2">
							<div class="skeleton h-4 w-40"></div>
							<div class="skeleton h-3 w-56"></div>
						</div>
					</div>
				{:else if hasFatalError}
					<div class="lb-status lb-status--{isWarningError ? 'warning' : 'error'}" role="alert">
						<TriangleAlert class="lb-status__icon" aria-hidden="true" />
						<p class="min-w-0 flex-1">
							{#if isListenBrainzOff}
								{authStore.isAdmin
									? 'ListenBrainz is turned off on this server. Turn it on in Settings to browse and import ListenBrainz playlists.'
									: 'ListenBrainz is turned off on this server. An admin can turn it on in Settings.'}
							{:else if isListenBrainzUnlinked}
								Connect ListenBrainz first. Link your account in Profile &gt; Scrobbling &gt;
								ListenBrainz.
							{:else if isTokenRejected}
								{playlistsQuery.error instanceof ApiError
									? playlistsQuery.error.message
									: 'ListenBrainz rejected your token. Check your ListenBrainz link in Profile.'}
							{:else}
								{providerUnavailableMessage(playlistsQuery.error) ??
									'Failed to load ListenBrainz playlists.'}
							{/if}
						</p>
					</div>
					<div class="flex flex-wrap items-center gap-2">
						{#if isListenBrainzOff}
							{#if authStore.isAdmin}
								<Button variant="primary" size="display" href={settingsHref('listenbrainz')}>
									Open settings
								</Button>
							{:else}
								<Button variant="outline" size="display" href={withBasePath('/playlists')}>
									Back to playlists
								</Button>
							{/if}
						{:else if isListenBrainzUnlinked}
							<Button
								variant="primary"
								size="display"
								icon={UserRound}
								href={profileHref('my-listenbrainz')}
							>
								Go to Profile
							</Button>
						{:else if isTokenRejected}
							<Button
								variant="primary"
								size="display"
								icon={UserRound}
								href={profileHref('my-listenbrainz')}
							>
								Go to Profile
							</Button>
							<Button
								variant="outline"
								size="display"
								icon={RefreshCw}
								onclick={() => void playlistsQuery.refetch()}
							>
								Retry
							</Button>
						{:else}
							<Button
								variant="primary"
								size="display"
								icon={RefreshCw}
								onclick={() => void playlistsQuery.refetch()}
							>
								Retry
							</Button>
						{/if}
					</div>
				{:else}
					<div class="lb-status lb-status--ok">
						<CircleCheck class="lb-status__icon" aria-hidden="true" />
						<div class="min-w-0 flex-1">
							<p class="font-semibold">ListenBrainz connected</p>
							<p class="lb-status__meta">
								{playlistList.length} playlist{playlistList.length === 1 ? '' : 's'}<span
									aria-hidden="true"
								>
									&nbsp;·&nbsp;
								</span>{importedCount} imported
							</p>
						</div>
					</div>
					{#if importingAll}
						<p class="lb-progress" role="status">
							<LoaderCircle class="size-5 animate-spin motion-keep" aria-hidden="true" />
							Importing {importAllProgress.done}/{importAllProgress.total}
						</p>
					{:else}
						<div class="flex flex-wrap items-center gap-2">
							{#if unimportedCount > 0}
								<Button
									variant="primary"
									size="display"
									icon={Download}
									onclick={() => void handleImportAll()}
									disabled={!!importing}
								>
									Import all ({unimportedCount})
								</Button>
							{/if}
							<Button
								variant="outline"
								size="display"
								icon={RefreshCw}
								loading={playlistsQuery.isFetching && !playlistsQuery.isPending}
								disabled={!!importing}
								onclick={() => void playlistsQuery.refetch()}
							>
								Refresh
							</Button>
						</div>
					{/if}
				{/if}
			</div>
		</div>
	</header>

	{#if isInitialLoading}
		<div class="dn-list-grid" aria-busy="true">
			{#each Array(12) as _, i (`skel-${i}`)}
				<MediaTileSkeleton />
			{/each}
		</div>
	{:else if playlistsQuery.isSuccess && playlistList.length === 0}
		<EmptyState
			icon={ListMusic}
			title="No playlists on ListenBrainz yet"
			description="Playlists you make or edit on ListenBrainz show here."
			ctaLabel="Back to playlists"
			ctaHref="/playlists"
		/>
	{:else if playlistList.length > 0}
		<section aria-label="ListenBrainz playlists">
			<div class="dn-list-grid">
				{#each playlistList as playlist (playlist.id)}
					{@const title = playlist.title || 'Untitled playlist'}
					{@const isBusy = importing === playlist.id}
					{@const local = playlist.imported_as
						? (localById.get(playlist.imported_as) ?? null)
						: null}
					<MediaTile
						{title}
						href={playlist.imported_as
							? withBasePath(`/playlists/${playlist.imported_as}`)
							: undefined}
					>
						{#snippet art()}
							{#if local}
								<PlaylistMosaic
									playlistId={local.id}
									coverUrls={local.cover_urls}
									customCoverUrl={local.custom_cover_url}
									size="w-full h-full"
									rounded="rounded-lg"
								/>
							{:else}
								<AlbumImage
									customUrl={null}
									mbid={playlist.id}
									alt={title}
									size="full"
									rounded="lg"
									artMissing
									className="h-full w-full"
								/>
							{/if}
						{/snippet}
						{#snippet meta()}
							{#if playlist.creator}
								by {playlist.creator}
							{:else}
								ListenBrainz
							{/if}
						{/snippet}
						{#snippet overlay()}
							{#if playlist.imported_as}
								{#if !isBusy}
									<span class="lb-badge" role="img" aria-label="Imported">
										<Check class="size-4" aria-hidden="true" />
									</span>
								{/if}
								<div class="lb-cover-actions lb-cover-actions--imported" class:is-busy={isBusy}>
									<Button
										variant="primary"
										size="display-sm"
										class="lb-view-link"
										href={withBasePath(`/playlists/${playlist.imported_as}`)}
									>
										View Playlist
									</Button>
									<Button
										variant="outline"
										size="sm"
										class="lb-reimport-btn"
										icon={RefreshCw}
										aria-label="Re-import {title}"
										loading={isBusy}
										onclick={() => void importOne(playlist.id, title, true)}
										disabled={!!importing || importingAll}
									>
										<span class="lb-reimport-label">Re-import</span>
									</Button>
								</div>
							{:else}
								<button
									type="button"
									class="lb-cover-actions lb-cover-actions--import"
									class:is-busy={isBusy}
									aria-label="Import {title}"
									onclick={() => void importOne(playlist.id, title, false)}
									disabled={!!importing || importingAll}
								>
									{#if isBusy}
										<LoaderCircle class="size-8 animate-spin motion-keep" aria-hidden="true" />
									{:else}
										<ListenBrainzIcon class="size-8 text-listenbrainz" />
										<span class="lb-import-label">Import</span>
									{/if}
								</button>
							{/if}
						{/snippet}
					</MediaTile>
				{/each}
			</div>
		</section>
	{/if}
</div>

<style>
	.lb-head__title-row {
		display: flex;
		align-items: flex-start;
		gap: 1rem;
	}
	.lb-head__title-row :global(.btn) {
		margin-top: 0.75rem;
		flex: none;
	}
	.lb-head__title {
		font-size: clamp(2.5rem, 1rem + 5vw, 6rem);
		line-height: 0.95;
		overflow-wrap: anywhere;
	}
	.lb-head__line {
		margin-top: 0.5rem;
		font-family: var(--font-mono);
		font-size: 0.875rem;
		font-weight: 600;
		letter-spacing: 0.14em;
		text-transform: uppercase;
	}

	.lb-head__body {
		display: flex;
		align-items: center;
		gap: 2.5rem;
		margin-top: 2rem;
	}

	/* the ListenBrainz mark printed on a torn scrap of paper, slightly askew */
	.lb-sticker {
		flex: none;
		width: 10rem;
		rotate: -5deg;
		filter: drop-shadow(0 10px 18px rgb(0 0 0 / 0.45));
	}
	.lb-sticker :global(.lb-sticker__paper),
	.lb-sticker :global(.card-body) {
		display: grid;
		aspect-ratio: 1;
		place-items: center;
	}
	.lb-sticker__logo {
		position: relative;
		display: block;
		width: 62%;
		aspect-ratio: 1;
		margin: auto;
	}

	.lb-head__status {
		display: flex;
		min-width: 0;
		max-width: 36rem;
		flex: 1;
		flex-direction: column;
		align-items: flex-start;
		gap: 1rem;
	}
	.lb-status {
		display: flex;
		width: 100%;
		align-items: center;
		gap: 0.875rem;
		padding: 0.875rem 1rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-box);
		background-color: var(--color-base-200);
	}
	.lb-status :global(.lb-status__icon) {
		width: 1.5rem;
		height: 1.5rem;
		flex: none;
	}
	.lb-status--ok {
		border-color: color-mix(in oklab, var(--color-success) 55%, var(--dn-line));
	}
	.lb-status--ok :global(.lb-status__icon) {
		color: var(--color-success);
	}
	.lb-status--warning {
		border-color: color-mix(in oklab, var(--color-warning) 60%, transparent);
		background-color: color-mix(in oklab, var(--color-warning) 8%, transparent);
	}
	.lb-status--warning :global(.lb-status__icon) {
		color: var(--color-warning);
	}
	.lb-status--error {
		border-color: color-mix(in oklab, var(--color-error) 60%, transparent);
		background-color: color-mix(in oklab, var(--color-error) 8%, transparent);
	}
	.lb-status--error :global(.lb-status__icon) {
		color: var(--color-error);
	}
	.lb-status__meta {
		margin-top: 0.125rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		font-variant-numeric: tabular-nums;
		letter-spacing: 0.1em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.lb-progress {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		font-family: var(--font-mono);
		font-size: 0.875rem;
		font-weight: 600;
		font-variant-numeric: tabular-nums;
		letter-spacing: 0.1em;
		text-transform: uppercase;
	}

	.lb-badge {
		position: absolute;
		top: 0.5rem;
		right: 0.5rem;
		display: grid;
		place-items: center;
		width: 1.75rem;
		height: 1.75rem;
		border-radius: 9999px;
		background-color: var(--dn-action);
		color: var(--dn-action-content);
		box-shadow: 0 2px 6px rgb(0 0 0 / 0.4);
		transition: opacity 150ms;
	}

	/* the cover's own buttons, shown on hover or focus */
	.lb-cover-actions {
		position: absolute;
		inset: 0;
		display: flex;
		flex-direction: column;
		align-items: center;
		justify-content: center;
		gap: 0.5rem;
		border-radius: 0.5rem;
		background-color: rgb(0 0 0 / 0.62);
		color: var(--dn-paper-tile-content);
		opacity: 0;
		pointer-events: none;
		transition: opacity 150ms;
	}
	:global(.group:hover) .lb-cover-actions,
	.lb-cover-actions:focus-within,
	.lb-cover-actions--import:focus-visible,
	.lb-cover-actions.is-busy {
		opacity: 1;
		pointer-events: auto;
	}
	:global(.group:hover) .lb-badge,
	:global(.group:focus-within) .lb-badge {
		opacity: 0;
	}
	.lb-cover-actions--import {
		cursor: pointer;
	}
	.lb-cover-actions--import:disabled {
		cursor: not-allowed;
	}
	.lb-import-label {
		font-family: var(--font-display);
		font-size: 1.125rem;
		letter-spacing: 0.04em;
		text-transform: uppercase;
	}

	@media (hover: none) {
		.lb-cover-actions--import {
			inset: auto 0.5rem 0.5rem auto;
			width: 2.75rem;
			height: 2.75rem;
			border-radius: 9999px;
			opacity: 1;
			pointer-events: auto;
		}
		.lb-cover-actions--import .lb-import-label {
			display: none;
		}
		.lb-cover-actions--import :global(svg) {
			width: 1.5rem;
			height: 1.5rem;
		}
		.lb-cover-actions--imported {
			inset: auto 0.5rem 0.5rem auto;
			background-color: transparent;
			opacity: 1;
			pointer-events: auto;
		}
		.lb-cover-actions--imported :global(.lb-view-link) {
			display: none;
		}
		.lb-cover-actions--imported :global(.lb-reimport-btn) {
			width: 2.75rem;
			height: 2.75rem;
			padding: 0;
			border-radius: 9999px;
		}
		.lb-cover-actions--imported .lb-reimport-label {
			display: none;
		}
	}

	@media (max-width: 639px) {
		.lb-head__body {
			gap: 1.25rem;
			margin-top: 1.25rem;
		}
		.lb-sticker {
			width: 6rem;
		}
		.lb-head__line {
			font-size: 0.75rem;
			letter-spacing: 0.1em;
		}
	}
	@media (max-width: 379px) {
		.lb-sticker {
			display: none;
		}
	}
</style>
