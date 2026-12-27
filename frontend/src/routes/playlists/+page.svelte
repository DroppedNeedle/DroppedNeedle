<script lang="ts">
	import { browser } from '$app/environment';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import {
		isRedactedPlaylist,
		type PlaylistSummary,
		type RedactedPlaylist
	} from '$lib/api/playlists';
	import { toastStore } from '$lib/stores/toast';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { getConnectionsQuery } from '$lib/features/profile/queries/ConnectionsQuery.svelte';
	import { getPlaylistListV3Query } from '$lib/features/playlists/queries/PlaylistV3Queries.svelte';
	import { createPlaylistV3Mutation } from '$lib/features/playlists/queries/PlaylistV3Mutations.svelte';
	import { toPageList } from '$lib/features/playlists/queries/playlistV3Adapter';
	import { withBasePath } from '$lib/utils/basePath';
	import { ChevronRight, FileText, FolderPlus, Plus, Search, Upload } from 'lucide-svelte';
	import ListenBrainzIcon from '$lib/media/icons/ListenBrainzIcon.svelte';
	import NavidromeIcon from '$lib/media/icons/NavidromeIcon.svelte';
	import SpotifyIcon from '$lib/media/icons/SpotifyIcon.svelte';
	import MadeForYouShelf from '$lib/features/playlists/components/MadeForYouShelf.svelte';
	import SmartPlaylistShelf from '$lib/features/playlists/components/SmartPlaylistShelf.svelte';
	import PlaylistImport from '$lib/features/playlists/components/PlaylistImport.svelte';
	import NspImport from '$lib/features/playlists/components/NspImport.svelte';
	import PlaylistRow from '$lib/features/playlists/components/PlaylistRow.svelte';
	import FolderRow from '$lib/features/playlists/components/FolderRow.svelte';
	import FolderNameModal from '$lib/features/playlists/components/FolderNameModal.svelte';
	import MoveFolderModal from '$lib/features/playlists/components/MoveFolderModal.svelte';
	import {
		createDeletePlaylistFolderMutation,
		createMovePlaylistToFolderMutation,
		createUpdatePlaylistFolderMutation,
		getPlaylistFoldersQuery,
		type PlaylistFolderV3
	} from '$lib/features/playlists/queries/folders.svelte';
	import {
		childFolders,
		filedAway,
		filedIn,
		holds,
		trail
	} from '$lib/features/playlists/state/folderTree';
	import { filingSource, filingTarget } from '$lib/features/playlists/state/filingDrag';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import PlaylistRowSkeleton from '$lib/features/playlists/components/PlaylistRowSkeleton.svelte';
	import RedactedPlaylistRow from '$lib/features/playlists/components/RedactedPlaylistRow.svelte';
	import { canFile, isMadeForYou } from '$lib/features/playlists/components/madeForYou';
	import Button from '$lib/ui/Button.svelte';
	import ContextMenu, { type MenuItem } from '$lib/ui/ContextMenu.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';
	import SectionHead from '$lib/ui/SectionHead.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import ServiceErrorState from '$lib/ui/ServiceErrorState.svelte';

	type Sort = 'recent' | 'name';

	const connectionsQuery = getConnectionsQuery();
	const linked = (service: string) =>
		connectionsQuery.data?.connections.some((c) => c.service === service && c.enabled) ?? false;
	const spotifyLinked = $derived(linked('spotify'));
	const listenBrainzLinked = $derived(linked('listenbrainz'));

	const query = getPlaylistListV3Query(() => authStore.isAuthenticated);
	const createMutation = createPlaylistV3Mutation();

	let items = $derived(toPageList(query.data ?? []));
	let summaries = $derived(items.filter((p): p is PlaylistSummary => !isRedactedPlaylist(p)));
	let madeForYou = $derived(summaries.filter(isMadeForYou));
	let myPlaylists = $derived(summaries.filter((p) => p.is_owner && !isMadeForYou(p)));
	let sharedPlaylists = $derived(summaries.filter((p) => !p.is_owner));
	let sharedAtTop = $derived(sharedPlaylists.filter((p) => !away.has(p.id)));
	let redactedPlaylists = $derived(items.filter(isRedactedPlaylist) as RedactedPlaylist[]);

	// The person's own folders. `?folder=` names the one open; none is the top.
	const foldersQuery = getPlaylistFoldersQuery(() => authStore.isAuthenticated);
	const deleteFolder = createDeletePlaylistFolderMutation();
	let folders = $derived(foldersQuery.data?.folders ?? []);
	// Lists the app keeps never go in a folder, so none shows twice.
	let fileable = $derived(new Map(summaries.filter(canFile).map((p) => [p.id, p])));
	let placements = $derived(
		(foldersQuery.data?.placements ?? []).filter((p) => fileable.has(p.playlist_id))
	);
	let openId = $derived(page.url.searchParams.get('folder'));
	let path = $derived(trail(folders, openId));
	let openFolder = $derived(path.at(-1) ?? null);
	let away = $derived(filedAway(placements));
	let shownFolders = $derived(childFolders(folders, openFolder?.id ?? null));
	let filedHere = $derived(
		openFolder ? filedIn(placements, openFolder.id).flatMap((id) => fileable.get(id) ?? []) : []
	);
	const folderHref = (id: string | null) =>
		withBasePath(id ? `/playlists?folder=${encodeURIComponent(id)}` : '/playlists');

	let naming = $state<{ id: string; name: string } | null>(null);
	let nameOpen = $state(false);
	function newFolder() {
		naming = null;
		nameOpen = true;
	}

	let moving = $state<PlaylistFolderV3 | null>(null);
	let moveOpen = $state(false);

	let deleting = $state<{ id: string; name: string } | null>(null);
	let deleteOpen = $state(false);

	// What a mouse is dragging to file, and where it sits now (null: the top).
	type Dragged = { kind: 'playlist' | 'folder'; id: string; name: string; at: string | null };
	let dragged: Dragged | null = null;
	const movePlaylist = createMovePlaylistToFolderMutation();
	const moveFolder = createUpdatePlaylistFolderMutation();

	const dragPlaylist = (playlist: PlaylistSummary) =>
		filingSource(
			() => {
				const at =
					placements.find((p) => p.playlist_id === playlist.id && p.folder_id)?.folder_id ?? null;
				dragged = { kind: 'playlist', id: playlist.id, name: playlist.name, at };
			},
			() => (dragged = null)
		);
	const dragFolder = (folder: PlaylistFolderV3) =>
		filingSource(
			() =>
				(dragged = {
					kind: 'folder',
					id: folder.id,
					name: folder.name,
					at: folder.parent_id ?? null
				}),
			() => (dragged = null)
		);

	// A folder never goes into itself or a folder it holds, as in Move folder.
	function takes(target: string | null): boolean {
		if (!dragged || dragged.at === target) return false;
		return dragged.kind === 'playlist' || target === null || !holds(folders, dragged.id, target);
	}

	const dropInto = (target: string | null, label: string) =>
		filingTarget(
			() => takes(target),
			() => void fileInto(target, label)
		);

	async function fileInto(target: string | null, label: string) {
		const item = dragged;
		dragged = null;
		if (!item) return;
		try {
			if (item.kind === 'playlist') {
				await movePlaylist.mutateAsync({ playlistId: item.id, folderId: target });
			} else {
				await moveFolder.mutateAsync({ id: item.id, parentId: target });
			}
			toastStore.show({ message: `Moved "${item.name}" to ${label}`, type: 'success' });
		} catch (error) {
			toastStore.fromError(error, `Couldn't move "${item.name}"`);
		}
	}

	// An open folder needs the folders read too, or the page would show the top.
	let loading = $derived(query.isLoading || (openId !== null && foldersQuery.isPending));
	let loadError = $derived(
		query.isError
			? { error: query.error, what: 'Playlists' }
			: openId !== null && foldersQuery.isError
				? { error: foldersQuery.error, what: 'Your folders' }
				: null
	);
	function retry() {
		if (query.isError) void query.refetch();
		if (foldersQuery.isError) void foldersQuery.refetch();
	}

	let search = $state(page.url.searchParams.get('q') ?? '');
	let searchOpen = $state(Boolean(page.url.searchParams.get('q')));
	let sort = $state<Sort>(page.url.searchParams.get('sort') === 'name' ? 'name' : 'recent');
	const SORTS: { value: Sort; label: string }[] = [
		{ value: 'recent', label: 'Recent' },
		{ value: 'name', label: 'A-Z' }
	];

	function syncListUrl(patch: Record<string, string | null>) {
		if (!browser) return;
		const url = new URL(window.location.href);
		if (url.protocol !== 'http:' && url.protocol !== 'https:') return;
		for (const [key, value] of Object.entries(patch)) {
			if (!value) url.searchParams.delete(key);
			else url.searchParams.set(key, value);
		}
		window.history.replaceState(window.history.state, '', url);
	}

	function setSearch(next: string) {
		search = next;
		syncListUrl({ q: next.trim() || null });
	}

	function setSort(next: Sort) {
		sort = next;
		syncListUrl({ sort: next === 'recent' ? null : next });
	}

	let searching = $derived(search.trim() !== '');
	let shownPlaylists = $derived.by(() => {
		const needle = search.trim().toLocaleLowerCase();
		// A search looks through your playlists and the shared ones you filed,
		// wherever they are; otherwise the top leaves filed ones out.
		const found = needle
			? [...myPlaylists, ...sharedPlaylists.filter((p) => away.has(p.id))].filter((p) =>
					p.name.toLocaleLowerCase().includes(needle)
				)
			: myPlaylists.filter((p) => !away.has(p.id));
		return sort === 'name'
			? found.sort((a, b) => a.name.localeCompare(b.name, undefined, { sensitivity: 'base' }))
			: found.sort((a, b) => b.updated_at.localeCompare(a.updated_at));
	});
	let topFolders = $derived(searching ? [] : shownFolders);
	let hasOwn = $derived(myPlaylists.length > 0 || folders.length > 0 || away.size > 0);

	let importOpen = $state(false);
	let nspImport = $state<ReturnType<typeof NspImport> | null>(null);
	let importItems = $derived<MenuItem[]>([
		{ label: 'From a file', icon: FileText, onclick: () => (importOpen = true) },
		{ label: 'Navidrome smart playlist', icon: NavidromeIcon, onclick: () => nspImport?.pick() },
		...(spotifyLinked
			? [
					{
						label: 'From Spotify',
						icon: SpotifyIcon,
						onclick: () => void goto(withBasePath('/playlists/spotify'))
					}
				]
			: []),
		...(listenBrainzLinked
			? [
					{
						label: 'From ListenBrainz',
						icon: ListenBrainzIcon,
						onclick: () => void goto(withBasePath('/playlists/listenbrainz'))
					}
				]
			: [])
	]);

	let showNewInput = $state(false);
	let newName = $state('');
	let newNameInputEl = $state<HTMLInputElement | null>(null);

	$effect(() => {
		if (showNewInput && newNameInputEl) {
			newNameInputEl.focus();
		}
	});

	function cancelCreate() {
		showNewInput = false;
		newName = '';
	}

	async function handleCreate() {
		const trimmed = newName.trim();
		if (!trimmed || createMutation.isPending) return;
		try {
			const created = await createMutation.mutateAsync(trimmed);
			newName = '';
			showNewInput = false;
			await goto(withBasePath(`/playlists/${created.id}`));
		} catch (error) {
			toastStore.fromError(error, "Couldn't create the playlist");
		}
	}

	function handleCreateKeydown(e: KeyboardEvent) {
		if (e.key === 'Enter') void handleCreate();
		if (e.key === 'Escape') cancelCreate();
	}

	function handleDelete() {
		void query.refetch();
	}
</script>

<svelte:head>
	<title>Playlists - DroppedNeedle</title>
</svelte:head>

<div class="min-h-[calc(100vh-200px)]">
	<ListPageHeader title="Playlists" ticket="DN / CC 3.2">
		{#snippet actions()}
			<div class="pl-actions">
				<Button
					variant={showNewInput ? 'outline' : 'primary'}
					size="display"
					icon={Plus}
					onclick={() => (showNewInput = true)}
				>
					New playlist
				</Button>
				<ContextMenu items={importItems} trigger="text" label="Import" textIcon={Upload} />
			</div>
		{/snippet}
	</ListPageHeader>
	<PlaylistImport bind:open={importOpen} />
	<NspImport bind:this={nspImport} />

	<div class="space-y-9 px-4 pb-10 sm:px-6 lg:px-8">
		{#if showNewInput}
			<div class="pl-new">
				<Input
					label="Playlist name"
					placeholder="Playlist name..."
					class="min-w-0 flex-1"
					bind:ref={newNameInputEl}
					bind:value={newName}
					onkeydown={handleCreateKeydown}
				/>
				<div class="flex gap-2">
					<Button
						variant="primary"
						size="display-sm"
						loading={createMutation.isPending}
						disabled={!newName.trim()}
						onclick={() => void handleCreate()}
					>
						Create
					</Button>
					<Button variant="ghost" size="display-sm" onclick={cancelCreate}>Cancel</Button>
				</div>
			</div>
		{/if}

		{#if loading}
			<div class="pl-rows" role="status" aria-label="Loading playlists" aria-busy="true">
				{#each Array(8) as _, i (`skeleton-${i}`)}
					<PlaylistRowSkeleton />
				{/each}
			</div>
		{:else if loadError}
			<ServiceErrorState error={loadError.error} what={loadError.what} onretry={retry} />
		{:else if openFolder}
			<nav aria-label="Folder" class="pl-trail">
				<a href={folderHref(null)} {@attach dropInto(null, 'the top level')}>Your playlists</a>
				{#each path as step (step.id)}
					<ChevronRight class="size-3.5 shrink-0" aria-hidden="true" />
					{#if step.id === openFolder.id}
						<span aria-current="page">{step.name}</span>
					{:else}
						<a href={folderHref(step.id)} {@attach dropInto(step.id, step.name)}>{step.name}</a>
					{/if}
				{/each}
			</nav>
			<section aria-label={openFolder.name}>
				<SectionHead title={openFolder.name} wrap>
					{#snippet chips()}
						<span class="pl-count">{shownFolders.length + filedHere.length}</span>
					{/snippet}
					{#snippet actions()}
						{@render newFolderButton()}
					{/snippet}
				</SectionHead>
				<div class="pl-rows">
					{#each shownFolders as folder (folder.id)}
						{@render folderRow(folder)}
					{/each}
					{#each filedHere as playlist (playlist.id)}
						<PlaylistRow {playlist} source={dragPlaylist(playlist)} />
					{/each}
					{#if shownFolders.length === 0 && filedHere.length === 0}
						<p class="pl-none">
							Nothing here yet. Drag playlists onto this folder, or file one from its menu.
						</p>
					{/if}
				</div>
			</section>
		{:else}
			<MadeForYouShelf lists={madeForYou} />

			<section aria-label="Your playlists">
				<SectionHead title="Your playlists" wrap>
					{#snippet chips()}
						<span class="pl-count">{topFolders.length + shownPlaylists.length}</span>
					{/snippet}
					{#snippet actions()}
						<div class="pl-tools">
							{@render newFolderButton()}
							{#if hasOwn}
								<IconButton
									variant={searchOpen ? 'neutral' : 'ghost'}
									size="sm"
									icon={Search}
									label="Find a playlist"
									class="sm:hidden"
									aria-expanded={searchOpen}
									onclick={() => (searchOpen = !searchOpen)}
								/>
								<div class="pl-search hidden sm:block">
									<Input
										type="search"
										size="sm"
										label="Find a playlist"
										placeholder="Find a playlist"
										icon={Search}
										bind:value={() => search, setSearch}
									/>
								</div>
								<SegmentedChoice
									label="Sort"
									look="caps"
									size="sm"
									options={SORTS}
									bind:value={() => sort, setSort}
								/>
							{/if}
						</div>
					{/snippet}
				</SectionHead>
				{#if searchOpen && hasOwn}
					<div class="mb-3 sm:hidden">
						<Input
							type="search"
							size="sm"
							label="Find a playlist"
							placeholder="Find a playlist"
							icon={Search}
							class="w-full"
							bind:value={() => search, setSearch}
						/>
					</div>
				{/if}
				{#if !hasOwn}
					<button type="button" class="pl-create" onclick={() => (showNewInput = true)}>
						<span class="pl-create__plus" aria-hidden="true"><Plus class="size-5" /></span>
						<span class="min-w-0">
							<span class="pl-create__title">Create your first playlist</span>
						</span>
					</button>
				{:else}
					<div class="pl-rows">
						{#each topFolders as folder (folder.id)}
							{@render folderRow(folder)}
						{/each}
						{#each shownPlaylists as playlist (playlist.id)}
							<PlaylistRow
								{playlist}
								source={canFile(playlist) ? dragPlaylist(playlist) : undefined}
							/>
						{:else}
							{#if searching}
								<p class="pl-none">No playlist matches "{search.trim()}"</p>
							{/if}
						{/each}
					</div>
				{/if}
			</section>

			{#if authStore.user}
				{#key authStore.user.id}
					<SmartPlaylistShelf />
				{/key}
			{/if}

			{#if sharedAtTop.length > 0 || redactedPlaylists.length > 0}
				<section aria-label="Shared with you">
					<SectionHead title="Shared with you">
						{#snippet chips()}
							<span class="pl-count">{sharedAtTop.length + redactedPlaylists.length}</span>
						{/snippet}
					</SectionHead>
					<div class="pl-rows">
						{#each sharedAtTop as playlist (playlist.id)}
							<PlaylistRow
								{playlist}
								source={canFile(playlist) ? dragPlaylist(playlist) : undefined}
							/>
						{/each}
						{#each redactedPlaylists as playlist (playlist.id)}
							<RedactedPlaylistRow {playlist} ondelete={handleDelete} />
						{/each}
					</div>
				</section>
			{/if}
		{/if}
	</div>
</div>

{#snippet newFolderButton()}
	<Button variant="outline" size="sm" icon={FolderPlus} class="max-sm:hidden" onclick={newFolder}>
		New folder
	</Button>
	<IconButton
		variant="outline"
		size="sm"
		icon={FolderPlus}
		label="New folder"
		class="sm:hidden"
		onclick={newFolder}
	/>
{/snippet}

{#snippet folderRow(folder: PlaylistFolderV3)}
	<FolderRow
		name={folder.name}
		href={folderHref(folder.id)}
		folders={childFolders(folders, folder.id).length}
		playlists={filedIn(placements, folder.id).length}
		onrename={() => {
			naming = { id: folder.id, name: folder.name };
			nameOpen = true;
		}}
		onmove={() => {
			moving = folder;
			moveOpen = true;
		}}
		ondelete={() => {
			deleting = { id: folder.id, name: folder.name };
			deleteOpen = true;
		}}
		source={dragFolder(folder)}
		target={dropInto(folder.id, folder.name)}
	/>
{/snippet}

<FolderNameModal bind:open={nameOpen} folder={naming} parentId={openFolder?.id ?? null} />
<MoveFolderModal bind:open={moveOpen} folder={moving} {folders} />

<ConfirmDialog
	bind:open={deleteOpen}
	title="Delete folder"
	message={deleting
		? `Delete "${deleting.name}"? Its folders move up a level and its playlists go back to the top.`
		: ''}
	confirmLabel="Delete"
	tone="danger"
	pending={deleteFolder.isPending}
	onconfirm={() => (deleting ? deleteFolder.mutateAsync(deleting.id) : undefined)}
/>

<style>
	.pl-actions {
		display: flex;
		flex-wrap: wrap;
		gap: 0.625rem;
	}

	.pl-new {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.75rem;
		max-width: 44rem;
	}

	.pl-trail {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.375rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 700;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.pl-trail a {
		color: var(--dn-title);
		text-decoration: underline;
		text-underline-offset: 3px;
	}
	.pl-trail a:hover {
		text-decoration-thickness: 2px;
	}
	.pl-trail a:global([data-drop-over]) {
		outline: 2px solid var(--dn-focus);
		outline-offset: 2px;
	}
	.pl-trail [aria-current] {
		color: var(--color-base-content);
	}

	.pl-count {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 700;
		font-variant-numeric: tabular-nums;
		letter-spacing: 0.12em;
		color: var(--dn-muted);
	}

	.pl-tools {
		display: flex;
		align-items: center;
		gap: 0.5rem;
	}
	.pl-search {
		width: 16rem;
	}

	/* small rows: one across a phone, up to four on a wide screen */
	.pl-rows {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 0.375rem 0.75rem;
	}
	@media (min-width: 768px) {
		.pl-rows {
			grid-template-columns: repeat(2, minmax(0, 1fr));
		}
	}
	@media (min-width: 1100px) {
		.pl-rows {
			grid-template-columns: repeat(3, minmax(0, 1fr));
		}
	}
	@media (min-width: 1400px) {
		.pl-rows {
			grid-template-columns: repeat(4, minmax(0, 1fr));
		}
	}

	.pl-none {
		grid-column: 1 / -1;
		padding: 0.75rem 0.375rem;
		font-size: 0.875rem;
		color: var(--dn-muted);
	}

	/* the first playlist's place: a dashed row that opens the name field */
	.pl-create {
		display: flex;
		align-items: center;
		gap: 0.75rem;
		width: 100%;
		max-width: 24rem;
		padding: 0.375rem;
		border: 2px dashed var(--dn-edge);
		border-radius: var(--radius-box);
		color: var(--color-base-content);
		text-align: left;
		transition:
			border-color 150ms,
			background-color 150ms;
	}
	.pl-create:hover {
		border-color: var(--dn-title);
		background-color: color-mix(in oklab, var(--dn-title) 6%, transparent);
	}
	.pl-create__plus {
		display: grid;
		flex: none;
		place-items: center;
		width: 3.25rem;
		aspect-ratio: 1;
		border: 1px solid var(--dn-line);
		border-radius: 0.375rem;
		color: var(--dn-title);
	}
	.pl-create__title {
		display: block;
		font-size: 0.9375rem;
		font-weight: 600;
	}
</style>
