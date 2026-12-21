<!--
	The Themes tab in the custom CSS rail: lists the person's named CSS
	snapshots with Apply and a menu for Update with current CSS, Rename,
	Share, and Delete, then the themes people on this server have shared,
	with Apply and Fork. Applying asks once if the editor has unsaved edits;
	Undo lives on the toast owned by CustomCssSection.
-->
<script lang="ts">
	import { EyeOff, Pencil, RefreshCw, Share2, Trash2 } from 'lucide-svelte';
	import {
		createDeleteCssThemeMutation,
		createForkSharedCssThemeMutation,
		createUpdateCssThemeMutation,
		cssThemeError,
		type CssThemeSummary,
		type getMyCssThemesQuery,
		type getSharedCssThemesQuery,
		type SharedCssThemeSummary
	} from '$lib/features/profile/queries/cssThemes.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import ContextMenu, { type MenuItem } from '$lib/ui/ContextMenu.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import { formatRelativeTime } from '$lib/utils/formatting';

	interface Props {
		themes: ReturnType<typeof getMyCssThemesQuery>;
		sharedThemes: ReturnType<typeof getSharedCssThemesQuery>;
		draftText: string;
		dirty: boolean;
		allowed: boolean;
		refused: boolean;
		applying?: boolean;
		onapply: (theme: CssThemeSummary) => Promise<void>;
		onapplyshared: (theme: SharedCssThemeSummary) => Promise<void>;
	}

	let {
		themes,
		sharedThemes,
		draftText,
		dirty,
		allowed,
		refused,
		applying = false,
		onapply,
		onapplyshared
	}: Props = $props();

	const renameFormId = $props.id();
	const forkFormId = `${renameFormId}-fork`;
	const updateMutation = createUpdateCssThemeMutation();
	const deleteMutation = createDeleteCssThemeMutation();
	const forkMutation = createForkSharedCssThemeMutation();

	let renameTarget = $state<CssThemeSummary | null>(null);
	let renameName = $state('');
	let renameError = $state<string | null>(null);
	let forkTarget = $state<SharedCssThemeSummary | null>(null);
	let forkName = $state('');
	let forkError = $state<string | null>(null);
	let pendingApply = $state<{ name: string; run: () => Promise<void> } | null>(null);
	let pendingUpdate = $state<CssThemeSummary | null>(null);
	let pendingDelete = $state<CssThemeSummary | null>(null);

	const renaming = $derived(updateMutation.isPending);
	const deleting = $derived(deleteMutation.isPending);
	const forking = $derived(forkMutation.isPending);
	const busy = $derived(applying || renaming || deleting || forking);

	function openRename(theme: CssThemeSummary): void {
		renameTarget = theme;
		renameName = theme.name;
		renameError = null;
	}

	async function submitRename(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		if (!renameTarget || renaming || !renameName.trim()) return;
		renameError = null;
		try {
			const updated = await updateMutation.mutateAsync({
				themeId: renameTarget.id,
				name: renameName
			});
			renameTarget = null;
			toastStore.show({ message: `Renamed to "${updated.name}".`, type: 'success' });
		} catch (error) {
			renameError = cssThemeError(error);
		}
	}

	async function requestApply(name: string, run: () => Promise<void>): Promise<void> {
		if (dirty) {
			pendingApply = { name, run };
			return;
		}
		try {
			await run();
		} catch (error) {
			toastStore.show({
				message:
					error instanceof Error && error.message
						? error.message
						: 'Could not apply the CSS theme. Try again.',
				type: 'error'
			});
		}
	}

	async function confirmApply(): Promise<void> {
		if (!pendingApply) return;
		await pendingApply.run();
		pendingApply = null;
	}

	async function toggleShare(theme: CssThemeSummary): Promise<void> {
		const sharing = theme.visibility !== 'shared';
		try {
			const updated = await updateMutation.mutateAsync({
				themeId: theme.id,
				visibility: sharing ? 'shared' : 'private'
			});
			toastStore.show({
				message: sharing ? `Shared "${updated.name}".` : `Stopped sharing "${updated.name}".`,
				type: 'success'
			});
		} catch (error) {
			toastStore.show({ message: cssThemeError(error), type: 'error' });
		}
	}

	function openFork(theme: SharedCssThemeSummary): void {
		forkTarget = theme;
		forkName = theme.name;
		forkError = null;
	}

	async function submitFork(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		if (!forkTarget || forking || !forkName.trim()) return;
		forkError = null;
		try {
			const forked = await forkMutation.mutateAsync({
				themeId: forkTarget.id,
				name: forkName
			});
			forkTarget = null;
			toastStore.show({ message: `Forked as "${forked.name}".`, type: 'success' });
		} catch (error) {
			forkError = cssThemeError(error);
		}
	}

	async function confirmUpdate(): Promise<void> {
		if (!pendingUpdate) return;
		try {
			const updated = await updateMutation.mutateAsync({
				themeId: pendingUpdate.id,
				css: draftText
			});
			pendingUpdate = null;
			toastStore.show({ message: `Updated "${updated.name}".`, type: 'success' });
		} catch (error) {
			throw new Error(cssThemeError(error), { cause: error });
		}
	}

	async function confirmDelete(): Promise<void> {
		if (!pendingDelete) return;
		const target = pendingDelete;
		try {
			await deleteMutation.mutateAsync(target.id);
			pendingDelete = null;
			toastStore.show({ message: `Deleted "${target.name}".`, type: 'success' });
		} catch (error) {
			throw new Error(cssThemeError(error), { cause: error });
		}
	}

	function menuItems(theme: CssThemeSummary): MenuItem[] {
		return [
			{
				label: 'Update with current CSS',
				icon: RefreshCw,
				disabled: !allowed || !draftText.trim() || refused || busy,
				onclick: () => (pendingUpdate = theme)
			},
			{
				label: 'Rename',
				icon: Pencil,
				disabled: busy,
				onclick: () => openRename(theme)
			},
			{
				label: theme.visibility === 'shared' ? 'Unshare' : 'Share',
				icon: theme.visibility === 'shared' ? EyeOff : Share2,
				// An admin-disabled theme cannot be shared again; unsharing
				// it, like renaming, still works.
				disabled: busy || (theme.disabled && theme.visibility !== 'shared'),
				onclick: () => void toggleShare(theme)
			},
			{
				label: 'Delete',
				icon: Trash2,
				className: 'text-error',
				disabled: busy,
				onclick: () => (pendingDelete = theme)
			}
		];
	}
</script>

{#if !allowed}
	<p class="px-2 pb-2 text-xs text-muted">Rename, sharing changes and delete stay available.</p>
{/if}

<QueryBoundary query={themes} what="your CSS themes">
	{#snippet loading()}
		<ul class="css-rail-list" aria-label="Loading saved CSS themes">
			{#each [1, 2, 3] as row (row)}
				<li class="css-history-row" aria-hidden="true">
					<span class="min-w-0 flex-1 space-y-1.5">
						<span class="skeleton block h-4 w-28 rounded"></span>
						<span class="skeleton block h-3 w-20 rounded"></span>
					</span>
					<span class="flex shrink-0 items-center gap-1">
						<span class="skeleton h-8 w-16 rounded"></span>
						<span class="skeleton size-8 rounded-full"></span>
					</span>
				</li>
			{/each}
		</ul>
	{/snippet}
	{#snippet empty()}
		<p class="px-2 py-3 text-sm text-muted">
			No themes saved yet. Use Save as theme to keep a named copy of your CSS.
		</p>
	{/snippet}
	{#snippet children(list)}
		<ul class="css-rail-list" aria-label="Saved CSS themes">
			{#each list as theme (theme.id)}
				<li class="css-history-row">
					<span class="min-w-0 flex-1">
						<span class="block truncate text-sm" title={theme.name}>{theme.name}</span>
						<span class="block font-mono text-xs text-muted tabular-nums">
							{theme.length.toLocaleString()}
							{theme.length === 1 ? 'char' : 'chars'}<span aria-hidden="true">
								&nbsp;·&nbsp;
							</span>{formatRelativeTime(
								new Date(theme.updated_at)
							)}{#if theme.visibility === 'shared'}<span aria-hidden="true">
									&nbsp;·&nbsp;
								</span><span>Shared</span>{/if}{#if theme.disabled}<span aria-hidden="true">
									&nbsp;·&nbsp;
								</span><span class="text-warning">Disabled</span>{/if}
						</span>
					</span>
					<span class="flex shrink-0 items-center gap-1">
						<Button
							variant="ghost"
							size="sm"
							disabled={!allowed || busy}
							aria-label="Apply {theme.name}"
							onclick={() => void requestApply(theme.name, () => onapply(theme))}
						>
							Apply
						</Button>
						<ContextMenu
							trigger="icon"
							size="sm"
							label="Actions for {theme.name}"
							items={menuItems(theme)}
						/>
					</span>
				</li>
			{/each}
		</ul>
	{/snippet}
</QueryBoundary>

<section aria-label="Shared CSS themes" class="pt-3">
	<h3 class="px-2 pb-1 text-xs font-semibold tracking-wide text-muted uppercase">Shared themes</h3>
	<QueryBoundary query={sharedThemes} what="shared CSS themes">
		{#snippet loading()}
			<ul class="css-rail-list" aria-label="Loading shared CSS themes">
				{#each [1, 2] as row (row)}
					<li class="css-history-row" aria-hidden="true">
						<span class="min-w-0 flex-1 space-y-1.5">
							<span class="skeleton block h-4 w-28 rounded"></span>
							<span class="skeleton block h-3 w-20 rounded"></span>
						</span>
						<span class="flex shrink-0 items-center gap-1">
							<span class="skeleton h-8 w-16 rounded"></span>
							<span class="skeleton h-8 w-14 rounded"></span>
						</span>
					</li>
				{/each}
			</ul>
		{/snippet}
		{#snippet empty()}
			<p class="px-2 py-3 text-sm text-muted">No themes are shared on this server yet.</p>
		{/snippet}
		{#snippet children(list)}
			<ul class="css-rail-list" aria-label="Shared CSS themes">
				{#each list as theme (theme.id)}
					<li class="css-history-row">
						<span class="min-w-0 flex-1">
							<span class="block truncate text-sm" title={theme.name}>{theme.name}</span>
							<span class="block font-mono text-xs text-muted tabular-nums">
								{theme.owner_display_name}<span aria-hidden="true">
									&nbsp;·&nbsp;
								</span>{theme.length.toLocaleString()}
								{theme.length === 1 ? 'char' : 'chars'}<span aria-hidden="true">
									&nbsp;·&nbsp;
								</span>{formatRelativeTime(new Date(theme.updated_at))}
							</span>
						</span>
						<span class="flex shrink-0 items-center gap-1">
							<Button
								variant="ghost"
								size="sm"
								disabled={!allowed || busy}
								aria-label="Apply shared {theme.name}"
								onclick={() => void requestApply(theme.name, () => onapplyshared(theme))}
							>
								Apply
							</Button>
							<Button
								variant="ghost"
								size="sm"
								disabled={!allowed || busy}
								aria-label="Fork {theme.name}"
								onclick={() => openFork(theme)}
							>
								Fork
							</Button>
						</span>
					</li>
				{/each}
			</ul>
		{/snippet}
	</QueryBoundary>
</section>

<Modal
	bind:open={
		() => renameTarget !== null,
		(open) => {
			if (!open) renameTarget = null;
		}
	}
	title="Rename CSS theme"
	size="sm"
	dismissible={!renaming}
	onclose={() => {
		renameName = '';
		renameError = null;
	}}
>
	<form id={renameFormId} onsubmit={submitRename}>
		<TextField
			label="Theme name"
			bind:value={renameName}
			maxlength={64}
			error={renameError}
			disabled={renaming}
		/>
	</form>
	{#snippet actions()}
		<Button variant="ghost" disabled={renaming} onclick={() => (renameTarget = null)}>
			Cancel
		</Button>
		<Button
			variant="primary"
			type="submit"
			form={renameFormId}
			loading={renaming}
			disabled={!renameName.trim()}
		>
			Save name
		</Button>
	{/snippet}
</Modal>

<Modal
	bind:open={
		() => forkTarget !== null,
		(open) => {
			if (!open) forkTarget = null;
		}
	}
	title="Fork shared CSS theme"
	size="sm"
	dismissible={!forking}
	onclose={() => {
		forkName = '';
		forkError = null;
	}}
>
	<form id={forkFormId} onsubmit={submitFork}>
		<TextField
			label="Theme name"
			bind:value={forkName}
			maxlength={64}
			error={forkError}
			disabled={forking}
		/>
	</form>
	{#snippet actions()}
		<Button variant="ghost" disabled={forking} onclick={() => (forkTarget = null)}>Cancel</Button>
		<Button
			variant="primary"
			type="submit"
			form={forkFormId}
			loading={forking}
			disabled={!forkName.trim()}
		>
			Fork theme
		</Button>
	{/snippet}
</Modal>

<ConfirmDialog
	bind:open={
		() => pendingApply !== null,
		(open) => {
			if (!open) pendingApply = null;
		}
	}
	title="Discard unsaved CSS?"
	message={pendingApply
		? `Applying "${pendingApply.name}" replaces your unsaved edits in the editor.`
		: ''}
	confirmLabel="Discard and apply"
	tone="primary"
	pending={applying}
	onconfirm={confirmApply}
/>

<ConfirmDialog
	bind:open={
		() => pendingUpdate !== null,
		(open) => {
			if (!open) pendingUpdate = null;
		}
	}
	title="Update CSS theme?"
	message={pendingUpdate
		? `Replace "${pendingUpdate.name}" with the CSS currently in the editor?`
		: ''}
	confirmLabel="Update theme"
	tone="primary"
	pending={renaming}
	onconfirm={confirmUpdate}
/>

<ConfirmDialog
	bind:open={
		() => pendingDelete !== null,
		(open) => {
			if (!open) pendingDelete = null;
		}
	}
	title="Delete CSS theme?"
	message={pendingDelete
		? `Delete "${pendingDelete.name}"? Your current CSS and save history will not change.`
		: ''}
	confirmLabel="Delete"
	tone="danger"
	pending={deleting}
	onconfirm={confirmDelete}
/>
