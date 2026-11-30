<script lang="ts">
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
	import {
		ChevronRight,
		FileText,
		FolderPlus,
		Plus,
		RefreshCw,
		Search,
		TriangleAlert,
		Upload
	} from 'lucide-svelte';
	import SpotifyIcon from '$lib/media/icons/SpotifyIcon.svelte';
	import MadeForYouShelf from '$lib/features/playlists/components/MadeForYouShelf.svelte';
	import PlaylistImport from '$lib/features/playlists/components/PlaylistImport.svelte';
	import PlaylistRow from '$lib/features/playlists/components/PlaylistRow.svelte';
	import FolderRow from '$lib/features/playlists/components/FolderRow.svelte';
	import {
		createDeletePlaylistFolderMutation,
		createPlaylistFolderMutation,
		createUpdatePlaylistFolderMutation,
		getPlaylistFoldersQuery
	} from '$lib/features/playlists/queries/folders.svelte';
	import {
		childFolders,
		filedAway,
		filedIn,
		trail
	} from '$lib/features/playlists/state/folderTree';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import PlaylistRowSkeleton from '$lib/features/playlists/components/PlaylistRowSkeleton.svelte';
	import RedactedPlaylistRow from '$lib/features/playlists/components/RedactedPlaylistRow.svelte';
	import { isMadeForYou } from '$lib/features/playlists/components/madeForYou';
	import Button from '$lib/ui/Button.svelte';
	import ContextMenu, { type MenuItem } from '$lib/ui/ContextMenu.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';
	import SectionHead from '$lib/ui/SectionHead.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';

	type Sort = 'recent' | 'name';

	const connectionsQuery = getConnectionsQuery();
	const spotifyLinked = $derived(
		connectionsQuery.data?.connections.some((c) => c.service === 'spotify') ?? false
	);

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
	const createFolder = createPlaylistFolderMutation();
	const updateFolder = createUpdatePlaylistFolderMutation();
	const deleteFolder = createDeletePlaylistFolderMutation();
	let folders = $derived(foldersQuery.data?.folders ?? []);
	let placements = $derived(foldersQuery.data?.placements ?? []);
	let openId = $derived(page.url.searchParams.get('folder'));
	let path = $derived(trail(folders, openId));
	let openFolder = $derived(path.at(-1) ?? null);
	let away = $derived(filedAway(placements));
	let byId = $derived(new Map(summaries.map((p) => [p.id, p])));
	let shownFolders = $derived(childFolders(folders, openFolder?.id ?? null));
	let filedHere = $derived(
		openFolder ? filedIn(placements, openFolder.id).flatMap((id) => byId.get(id) ?? []) : []
	);
	const itemCount = (id: string) =>
		childFolders(folders, id).length + filedIn(placements, id).filter((p) => byId.has(p)).length;

	function openAt(id: string | null) {
		void goto(withBasePath(id ? `/playlists?folder=${encodeURIComponent(id)}` : '/playlists'));
	}

	// One name field for a new folder and for a rename.
	let folderEdit = $state<{ id: string | null; name: string } | null>(null);
	let folderBusy = $derived(createFolder.isPending || updateFolder.isPending);

	async function saveFolder() {
		const edit = folderEdit;
		const name = edit?.name.trim();
		if (!edit || !name || folderBusy) return;
		try {
			if (edit.id) await updateFolder.mutateAsync({ id: edit.id, name });
			else await createFolder.mutateAsync({ name, parentId: openFolder?.id ?? null });
			folderEdit = null;
		} catch (_e) {
			toastStore.show({ message: "Couldn't save the folder", type: 'error' });
		}
	}

	let deleting = $state<{ id: string; name: string } | null>(null);
	let deleteOpen = $state(false);

	async function confirmDelete() {
		if (!deleting) return;
		try {
			await deleteFolder.mutateAsync(deleting.id);
			deleteOpen = false;
		} catch (_e) {
			toastStore.show({ message: "Couldn't delete the folder", type: 'error' });
		}
	}
	let errorMessage = $derived(
		query.isError
			? query.error instanceof Error
				? query.error.message
				: "Couldn't load playlists"
			: null
	);

	let search = $state('');
	let searchOpen = $state(false);
	let sort = $state<Sort>('recent');
	const SORTS: { value: Sort; label: string }[] = [
		{ value: 'recent', label: 'Recent' },
		{ value: 'name', label: 'A-Z' }
	];

	let shownPlaylists = $derived.by(() => {
		const needle = search.trim().toLocaleLowerCase();
		// A search looks through every playlist; otherwise the top leaves filed ones out.
		const found = needle
			? myPlaylists.filter((p) => p.name.toLocaleLowerCase().includes(needle))
			: myPlaylists.filter((p) => !away.has(p.id));
		return sort === 'name'
			? found.sort((a, b) => a.name.localeCompare(b.name, undefined, { sensitivity: 'base' }))
			: found.sort((a, b) => b.updated_at.localeCompare(a.updated_at));
	});

	let importOpen = $state(false);
	let importItems = $derived<MenuItem[]>([
		{ label: 'From a file', icon: FileText, onclick: () => (importOpen = true) },
		...(spotifyLinked
			? [
					{
						label: 'From Spotify',
						icon: SpotifyIcon,
						onclick: () => void goto(withBasePath('/playlists/spotify'))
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
		} catch (_e) {
			toastStore.show({ message: "Couldn't create the playlist", type: 'error' });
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
				<Button variant="primary" size="display" icon={Plus} onclick={() => (showNewInput = true)}>
					New playlist
				</Button>
				<Button
					variant="outline"
					size="display"
					icon={FolderPlus}
					onclick={() => (folderEdit = { id: null, name: '' })}
				>
					New folder
				</Button>
				<ContextMenu items={importItems} trigger="text" label="Import" textIcon={Upload} />
			</div>
		{/snippet}
	</ListPageHeader>
	<PlaylistImport bind:open={importOpen} />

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

		{#if folderEdit}
			<div class="pl-new">
				<Input
					label={folderEdit.id ? 'Folder name' : 'New folder name'}
					placeholder="Folder name..."
					class="min-w-0 flex-1"
					maxlength={200}
					bind:value={folderEdit.name}
					onkeydown={(e) => {
						if (e.key === 'Enter') void saveFolder();
						if (e.key === 'Escape') folderEdit = null;
					}}
				/>
				<div class="flex gap-2">
					<Button
						variant="primary"
						size="display-sm"
						loading={folderBusy}
						disabled={!folderEdit.name.trim()}
						onclick={() => void saveFolder()}
					>
						{folderEdit.id ? 'Rename' : 'Create'}
					</Button>
					<Button variant="ghost" size="display-sm" onclick={() => (folderEdit = null)}>
						Cancel
					</Button>
				</div>
			</div>
		{/if}

		{#if query.isLoading}
			<div class="pl-rows" aria-busy="true">
				{#each Array(8) as _, i (`skeleton-${i}`)}
					<PlaylistRowSkeleton />
				{/each}
			</div>
		{:else if errorMessage}
			<div
				role="alert"
				class="flex flex-wrap items-center gap-x-4 gap-y-2 rounded-box border border-error/60 bg-error/8 px-4 py-3"
			>
				<TriangleAlert class="size-5 shrink-0 text-error" aria-hidden="true" />
				<p class="min-w-0 flex-1 basis-56 text-sm">{errorMessage}</p>
				<Button
					variant="outline"
					size="display-sm"
					icon={RefreshCw}
					onclick={() => void query.refetch()}
				>
					Retry
				</Button>
			</div>
		{:else if openFolder}
			<nav aria-label="Folder" class="pl-trail">
				<button type="button" onclick={() => openAt(null)}>Playlists</button>
				{#each path as step (step.id)}
					<ChevronRight class="size-3.5 shrink-0" aria-hidden="true" />
					{#if step.id === openFolder.id}
						<span aria-current="page">{step.name}</span>
					{:else}
						<button type="button" onclick={() => openAt(step.id)}>{step.name}</button>
					{/if}
				{/each}
			</nav>
			<section aria-label={openFolder.name}>
				<SectionHead title={openFolder.name}>
					{#snippet chips()}
						<span class="pl-count">{shownFolders.length + filedHere.length}</span>
					{/snippet}
				</SectionHead>
				<div class="pl-rows">
					{#each shownFolders as folder (folder.id)}
						<FolderRow
							name={folder.name}
							count={itemCount(folder.id)}
							onopen={() => openAt(folder.id)}
							onrename={() => (folderEdit = { id: folder.id, name: folder.name })}
							ondelete={() => {
								deleting = { id: folder.id, name: folder.name };
								deleteOpen = true;
							}}
						/>
					{/each}
					{#each filedHere as playlist (playlist.id)}
						<PlaylistRow {playlist} />
					{/each}
					{#if shownFolders.length === 0 && filedHere.length === 0}
						<p class="pl-none">
							This folder is empty. Use Move to folder in a playlist's menu to file one here.
						</p>
					{/if}
				</div>
			</section>
		{:else}
			<MadeForYouShelf lists={madeForYou} />

			<section aria-label="Your playlists">
				<SectionHead title="Your playlists" wrap>
					{#snippet chips()}
						<span class="pl-count">{myPlaylists.length}</span>
					{/snippet}
					{#snippet actions()}
						{#if myPlaylists.length > 0}
							<div class="pl-tools">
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
										bind:value={search}
									/>
								</div>
								<SegmentedChoice label="Sort" look="caps" options={SORTS} bind:value={sort} />
							</div>
						{/if}
					{/snippet}
				</SectionHead>
				{#if searchOpen}
					<div class="mb-3 sm:hidden">
						<Input
							type="search"
							size="sm"
							label="Find a playlist"
							placeholder="Find a playlist"
							icon={Search}
							class="w-full"
							bind:value={search}
						/>
					</div>
				{/if}
				{#if myPlaylists.length === 0}
					<button type="button" class="pl-create" onclick={() => (showNewInput = true)}>
						<span class="pl-create__plus" aria-hidden="true"><Plus class="size-5" /></span>
						<span class="min-w-0">
							<span class="pl-create__title">Create your first playlist</span>
							<span class="pl-create__sub">No playlists yet</span>
						</span>
					</button>
				{:else}
					<div class="pl-rows">
						{#if !search.trim()}
							{#each shownFolders as folder (folder.id)}
								<FolderRow
									name={folder.name}
									count={itemCount(folder.id)}
									onopen={() => openAt(folder.id)}
									onrename={() => (folderEdit = { id: folder.id, name: folder.name })}
									ondelete={() => {
										deleting = { id: folder.id, name: folder.name };
										deleteOpen = true;
									}}
								/>
							{/each}
						{/if}
						{#each shownPlaylists as playlist (playlist.id)}
							<PlaylistRow {playlist} />
						{:else}
							{#if search.trim()}
								<p class="pl-none">No playlist matches "{search.trim()}"</p>
							{/if}
						{/each}
					</div>
				{/if}
			</section>

			{#if sharedAtTop.length > 0 || redactedPlaylists.length > 0}
				<section aria-label="Shared with you">
					<SectionHead title="Shared with you">
						{#snippet chips()}
							<span class="pl-count">{sharedAtTop.length + redactedPlaylists.length}</span>
						{/snippet}
					</SectionHead>
					<div class="pl-rows">
						{#each sharedAtTop as playlist (playlist.id)}
							<PlaylistRow {playlist} />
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

<ConfirmDialog
	bind:open={deleteOpen}
	title="Delete folder"
	message={deleting
		? `Delete "${deleting.name}"? Its folders move up a level, and its playlists stay as they are.`
		: ''}
	confirmLabel="Delete"
	tone="danger"
	pending={deleteFolder.isPending}
	onconfirm={() => void confirmDelete()}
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
	.pl-trail button:hover {
		color: var(--dn-title);
		text-decoration: underline;
	}
	.pl-trail [aria-current] {
		color: var(--color-base-content);
	}

	.pl-count {
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 700;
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
	.pl-create__sub {
		display: block;
		margin-top: 0.25rem;
		font-family: var(--font-mono);
		font-size: 0.625rem;
		font-weight: 700;
		letter-spacing: 0.12em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
</style>
