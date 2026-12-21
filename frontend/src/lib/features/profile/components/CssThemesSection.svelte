<!--
	The person's named CSS themes: snapshot the saved sheet under a name,
	then apply, rename or delete the snapshot. Applying replaces only the
	person's own CSS, through the appearance save; while the CSS editor
	holds unsaved edits it asks first, so a draft is never silently
	replaced. A theme is a snapshot: later edits to the current CSS never
	change it.
-->
<script lang="ts">
	import { Trash2 } from 'lucide-svelte';
	import { ApiError } from '$lib/api/errors';
	import {
		createApplyCssThemeMutation,
		createCssThemeMutation,
		createDeleteCssThemeMutation,
		createUpdateCssThemeMutation,
		getMyAppearanceQuery,
		getMyCssThemesQuery,
		type CssThemeSummary
	} from '$lib/features/profile/queries/appearance.svelte';
	import { customCssSaveError } from '$lib/stores/customCss.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import { hasUnsavedSettings } from '$lib/ui/settingsSection.svelte';

	const appearance = getMyAppearanceQuery();
	const themes = getMyCssThemesQuery();
	const createMutation = createCssThemeMutation();
	const updateMutation = createUpdateCssThemeMutation();
	const deleteMutation = createDeleteCssThemeMutation();
	const applyMutation = createApplyCssThemeMutation();

	const allowed = $derived(appearance.data?.site.allow_user_css ?? false);
	const currentCss = $derived(appearance.data?.custom_css.text ?? '');
	const canSaveCurrent = $derived(allowed && currentCss.trim() !== '');

	let createOpen = $state(false);
	let createName = $state('');
	let createError = $state<string | null>(null);
	let renameTarget = $state<CssThemeSummary | null>(null);
	let renameName = $state('');
	let renameError = $state<string | null>(null);
	let deleteTarget = $state<CssThemeSummary | null>(null);
	let blocked = $state<string | null>(null);

	/** A theme refusal worded for the screen, in the name field or a toast. */
	function themeError(error: unknown): string {
		if (error instanceof ApiError) {
			if (error.code === 'CSS_THEME_NAME_INVALID') {
				return 'That name is not allowed. Use 1 to 64 characters with no control characters.';
			}
			if (error.code === 'CSS_THEME_NAME_TAKEN') {
				return 'You already have a theme with that name.';
			}
			if (error.code === 'CSS_THEME_LIMIT_REACHED') {
				return 'You already have 50 CSS themes. Delete one first.';
			}
			if (error.code === 'CSS_THEME_EMPTY') {
				return 'Your current CSS is empty, so there is nothing to save as a theme.';
			}
			if (error.code === 'CSS_THEME_NOT_FOUND') {
				return 'That theme is not there any more.';
			}
			if (error.code.startsWith('CUSTOM_CSS_')) {
				return customCssSaveError(error);
			}
			return error.message || 'That did not work. Try again.';
		}
		return 'That did not work. Try again.';
	}

	function openCreate(): void {
		createName = '';
		createError = null;
		createOpen = true;
	}

	async function submitCreate(): Promise<void> {
		createError = null;
		try {
			await createMutation.mutateAsync({ name: createName, css: currentCss });
			createOpen = false;
			createName = '';
			toastStore.show({ message: 'CSS theme saved.', type: 'success' });
		} catch (error) {
			createError = themeError(error);
		}
	}

	function openRename(theme: CssThemeSummary): void {
		renameTarget = theme;
		renameName = theme.name;
		renameError = null;
	}

	async function submitRename(): Promise<void> {
		if (!renameTarget) return;
		renameError = null;
		try {
			await updateMutation.mutateAsync({ themeId: renameTarget.id, name: renameName });
			renameTarget = null;
			toastStore.show({ message: 'CSS theme renamed.', type: 'success' });
		} catch (error) {
			renameError = themeError(error);
		}
	}

	async function applyTheme(theme: CssThemeSummary): Promise<void> {
		blocked = null;
		if (hasUnsavedSettings()) {
			blocked = 'Save or cancel your unsaved CSS changes before applying a theme.';
			return;
		}
		try {
			await applyMutation.mutateAsync(theme.id);
			toastStore.show({ message: 'CSS theme applied.', type: 'success' });
		} catch (error) {
			toastStore.show({ message: themeError(error), type: 'error' });
		}
	}

	async function confirmDelete(): Promise<void> {
		if (!deleteTarget) return;
		await deleteMutation.mutateAsync(deleteTarget.id);
		deleteTarget = null;
		toastStore.show({ message: 'CSS theme deleted.', type: 'success' });
	}
</script>

<div class="flex flex-col gap-4">
	<div class="flex flex-wrap items-start justify-between gap-3">
		<p class="max-w-md text-sm text-muted">
			Named snapshots of your saved CSS. Applying one replaces your current CSS; it never changes
			the site CSS or the snapshot itself.
		</p>
		<Button variant="outline" size="sm" disabled={!canSaveCurrent} onclick={openCreate}>
			Save current CSS as theme
		</Button>
	</div>
	{#if appearance.data && !allowed}
		<p class="text-sm text-warning">
			Custom CSS is turned off on this server. You can rename or delete your themes, but you cannot
			save or apply them.
		</p>
	{/if}
	{#if blocked}
		<p class="text-sm text-warning" role="alert">{blocked}</p>
	{/if}
	<QueryBoundary query={themes} what="your CSS themes">
		{#snippet empty()}
			<p class="text-sm text-muted">No CSS themes yet.</p>
		{/snippet}
		{#snippet children(list)}
			<ul class="flex flex-col divide-y divide-line" aria-label="CSS themes">
				{#each list as theme (theme.id)}
					<li class="flex flex-wrap items-center gap-3 py-3">
						<span class="min-w-0 flex-1">
							<span class="block text-sm font-medium">{theme.name}</span>
							<span class="block text-xs text-muted">
								{theme.length.toLocaleString()} characters
							</span>
						</span>
						<Button
							size="sm"
							variant="outline"
							disabled={!allowed || applyMutation.isPending}
							aria-label="Apply {theme.name}"
							onclick={() => applyTheme(theme)}
						>
							Apply
						</Button>
						<Button
							size="sm"
							variant="ghost"
							aria-label="Rename {theme.name}"
							onclick={() => openRename(theme)}
						>
							Rename
						</Button>
						<Button
							size="sm"
							variant="danger-ghost"
							icon={Trash2}
							aria-label="Delete {theme.name}"
							onclick={() => (deleteTarget = theme)}
						>
							Delete
						</Button>
					</li>
				{/each}
			</ul>
		{/snippet}
	</QueryBoundary>
</div>

<Modal bind:open={createOpen} title="Save current CSS as a theme">
	<TextField
		label="Theme name"
		bind:value={createName}
		error={createError}
		placeholder="Midnight panels"
	/>
	{#snippet actions()}
		<Button variant="ghost" onclick={() => (createOpen = false)}>Cancel</Button>
		<Button
			variant="primary"
			loading={createMutation.isPending}
			disabled={!createName.trim()}
			onclick={submitCreate}
		>
			Save theme
		</Button>
	{/snippet}
</Modal>

<Modal
	bind:open={
		() => renameTarget !== null,
		(open) => {
			if (!open) renameTarget = null;
		}
	}
	title="Rename CSS theme"
>
	<TextField label="Theme name" bind:value={renameName} error={renameError} />
	{#snippet actions()}
		<Button variant="ghost" onclick={() => (renameTarget = null)}>Cancel</Button>
		<Button
			variant="primary"
			loading={updateMutation.isPending}
			disabled={!renameName.trim()}
			onclick={submitRename}
		>
			Save name
		</Button>
	{/snippet}
</Modal>

<ConfirmDialog
	bind:open={
		() => deleteTarget !== null,
		(open) => {
			if (!open) deleteTarget = null;
		}
	}
	title="Delete this CSS theme?"
	message={deleteTarget ? `Delete "${deleteTarget.name}"? Your current CSS stays as it is.` : ''}
	confirmLabel="Delete theme"
	tone="danger"
	pending={deleteMutation.isPending}
	onconfirm={confirmDelete}
/>
