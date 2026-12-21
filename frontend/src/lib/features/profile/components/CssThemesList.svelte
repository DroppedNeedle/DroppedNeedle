<!--
	The Themes tab in the custom CSS rail: lists the person's named CSS
	snapshots with Apply and a menu for Update with current CSS, Rename, and
	Delete. Applying asks once if the editor has unsaved edits; Undo lives on
	the toast owned by CustomCssSection.
-->
<script lang="ts">
	import { Pencil, RefreshCw, Trash2 } from 'lucide-svelte';
	import {
		createDeleteCssThemeMutation,
		createUpdateCssThemeMutation,
		cssThemeError,
		type CssThemeSummary,
		type getMyCssThemesQuery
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
		draftText: string;
		dirty: boolean;
		allowed: boolean;
		refused: boolean;
		applying?: boolean;
		onapply: (theme: CssThemeSummary) => Promise<void>;
	}

	let { themes, draftText, dirty, allowed, refused, applying = false, onapply }: Props = $props();

	const renameFormId = $props.id();
	const updateMutation = createUpdateCssThemeMutation();
	const deleteMutation = createDeleteCssThemeMutation();

	let renameTarget = $state<CssThemeSummary | null>(null);
	let renameName = $state('');
	let renameError = $state<string | null>(null);
	let pendingApply = $state<CssThemeSummary | null>(null);
	let pendingUpdate = $state<CssThemeSummary | null>(null);
	let pendingDelete = $state<CssThemeSummary | null>(null);

	const renaming = $derived(updateMutation.isPending);
	const deleting = $derived(deleteMutation.isPending);
	const busy = $derived(applying || renaming || deleting);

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

	async function requestApply(theme: CssThemeSummary): Promise<void> {
		if (dirty) {
			pendingApply = theme;
			return;
		}
		try {
			await onapply(theme);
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
		await onapply(pendingApply);
		pendingApply = null;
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
	<p class="px-2 pb-2 text-xs text-muted">Rename and delete stay available.</p>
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
							</span>{formatRelativeTime(new Date(theme.updated_at))}
						</span>
					</span>
					<span class="flex shrink-0 items-center gap-1">
						<Button
							variant="ghost"
							size="sm"
							disabled={!allowed || busy}
							aria-label="Apply {theme.name}"
							onclick={() => void requestApply(theme)}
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
