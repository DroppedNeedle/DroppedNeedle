<!--
	The Themes tab in the custom CSS rail: switches between the person's own
	CSS snapshots (Mine) and themes other signed-in people have shared
	(Shared) inside one scrolling list. Mine offers Apply and a menu for
	Update with current CSS, Rename, Export, Share/Unshare, and Delete; Shared offers
	Apply and a menu with Fork as my theme. The header imports a portable
	theme package as a new private theme. Applying asks once if the editor
	has unsaved edits; Undo lives on the toast owned by CustomCssSection.
-->
<script lang="ts">
	import { useQueryClient } from '@tanstack/svelte-query';
	import {
		Download,
		EyeOff,
		GitFork,
		Pencil,
		RefreshCw,
		Share2,
		Trash2,
		TriangleAlert,
		Upload
	} from 'lucide-svelte';
	import {
		createDeleteCssThemeMutation,
		createForkSharedCssThemeMutation,
		createImportCssThemeMutation,
		createUpdateCssThemeMutation,
		cssThemeError,
		cssThemeRefusal,
		fetchMyCssTheme,
		type CssThemePackage,
		type CssThemeSummary,
		type getMyCssThemesQuery,
		type getSharedCssThemesQuery,
		type SharedCssThemeSummary
	} from '$lib/features/profile/queries/cssThemes.svelte';
	import {
		buildCssThemePackage,
		cssThemePackageFileName,
		MAX_CSS_THEME_PACKAGE_BYTES,
		parseCssThemePackage
	} from '$lib/features/profile/state/cssThemePackage';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import ContextMenu, { type MenuItem } from '$lib/ui/ContextMenu.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import { saveBlob } from '$lib/utils/blobDownload';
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
	const importFormId = `${renameFormId}-import`;
	const queryClient = useQueryClient();
	const updateMutation = createUpdateCssThemeMutation();
	const deleteMutation = createDeleteCssThemeMutation();
	const forkMutation = createForkSharedCssThemeMutation();
	const importMutation = createImportCssThemeMutation();

	let scope = $state<'mine' | 'shared'>('mine');
	let renameTarget = $state<CssThemeSummary | null>(null);
	let renameName = $state('');
	let renameError = $state<string | null>(null);
	let forkTarget = $state<SharedCssThemeSummary | null>(null);
	let forkName = $state('');
	let forkError = $state<string | null>(null);
	let packageInput = $state<HTMLInputElement | null>(null);
	let importTarget = $state<CssThemePackage | null>(null);
	let importName = $state('');
	let importError = $state<string | null>(null);
	let exportingId = $state<string | null>(null);
	let pendingApply = $state<{ name: string; run: () => Promise<void> } | null>(null);
	let pendingUpdate = $state<CssThemeSummary | null>(null);
	let pendingDelete = $state<CssThemeSummary | null>(null);

	const renaming = $derived(updateMutation.isPending);
	const deleting = $derived(deleteMutation.isPending);
	const forking = $derived(forkMutation.isPending);
	const importing = $derived(importMutation.isPending);
	const exporting = $derived(exportingId !== null);
	const busy = $derived(applying || renaming || deleting || forking || importing || exporting);
	const scopeOptions = $derived([
		{
			value: 'mine' as const,
			label: themes.data ? `Mine (${themes.data.length})` : 'Mine'
		},
		{
			value: 'shared' as const,
			label: sharedThemes.data ? `Shared (${sharedThemes.data.length})` : 'Shared'
		}
	]);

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
			const cause = error instanceof Error && error.cause ? error.cause : error;
			toastStore.fromError(cause, 'Could not apply the CSS theme. Try again.', {
				message: cssThemeRefusal(cause)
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
			toastStore.fromError(error, 'Could not save the CSS theme. Try again.', {
				message: cssThemeRefusal(error)
			});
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

	async function exportTheme(theme: CssThemeSummary): Promise<void> {
		if (exportingId) return;
		exportingId = theme.id;
		try {
			const detail = await fetchMyCssTheme(theme.id, queryClient);
			const pkg = buildCssThemePackage(detail);
			saveBlob(
				new Blob([JSON.stringify(pkg, null, 2)], { type: 'application/json' }),
				cssThemePackageFileName(detail.name)
			);
			toastStore.show({ message: `Exported "${detail.name}".`, type: 'success' });
		} catch (error) {
			toastStore.fromError(error, 'Could not export the CSS theme. Try again.', {
				message: cssThemeRefusal(error)
			});
		} finally {
			exportingId = null;
		}
	}

	async function importPackageFile(
		event: Event & { currentTarget: HTMLInputElement }
	): Promise<void> {
		const input = event.currentTarget;
		const file = input.files?.[0];
		input.value = '';
		if (!file) return;
		if (file.size > MAX_CSS_THEME_PACKAGE_BYTES) {
			toastStore.show({ message: 'That file is larger than 256 KB.', type: 'error' });
			return;
		}
		let parsed: CssThemePackage;
		try {
			parsed = parseCssThemePackage(await file.text());
		} catch (error) {
			toastStore.fromError(error, 'That file is not a CSS theme package.', {
				message: error instanceof Error && error.message ? error.message : undefined
			});
			return;
		}
		importTarget = parsed;
		importName = parsed.name;
		importError = null;
	}

	async function submitImport(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		if (!importTarget || importing || !importName.trim()) return;
		importError = null;
		try {
			// The hash covers the CSS only, so the name chosen here can
			// replace the package name without touching the package.
			const imported = await importMutation.mutateAsync({ ...importTarget, name: importName });
			importTarget = null;
			scope = 'mine';
			toastStore.show({ message: `Imported as "${imported.name}".`, type: 'success' });
		} catch (error) {
			importError = cssThemeError(error);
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
				label: 'Export',
				icon: Download,
				disabled: busy,
				onclick: () => void exportTheme(theme)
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

	function sharedMenuItems(theme: SharedCssThemeSummary): MenuItem[] {
		return [
			{
				label: 'Fork as my theme',
				icon: GitFork,
				disabled: !allowed || busy,
				onclick: () => openFork(theme)
			}
		];
	}
</script>

<div class="css-themes-head">
	<SegmentedChoice label="Theme list" size="xs" options={scopeOptions} bind:value={scope} />
	<input
		type="file"
		accept=".json,application/json"
		class="hidden"
		aria-label="Choose a CSS theme package file"
		bind:this={packageInput}
		onchange={importPackageFile}
	/>
	<Button
		variant="outline"
		size="xs"
		icon={Upload}
		disabled={!allowed || busy}
		onclick={() => packageInput?.click()}
	>
		Import package
	</Button>
</div>

{#if !allowed}
	<p class="px-2 pb-2 text-xs text-muted">
		{scope === 'mine'
			? 'Rename, sharing changes, export and delete stay available.'
			: 'Shared themes stay readable while custom CSS is turned off.'}
	</p>
{/if}

{#if scope === 'mine'}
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
							<span class="flex min-w-0 flex-wrap items-center gap-x-1.5 gap-y-0.5">
								<span class="max-w-full truncate text-sm" title={theme.name}>{theme.name}</span>
								{#if theme.disabled}
									<StatusChip size="xs" tone="warning" icon={TriangleAlert} class="shrink-0">
										Disabled
									</StatusChip>
								{/if}
							</span>
							<span class="block font-mono text-xs text-muted tabular-nums">
								{theme.length.toLocaleString()}
								{theme.length === 1 ? 'char' : 'chars'}<span aria-hidden="true">
									&nbsp;·&nbsp;
								</span>{formatRelativeTime(
									new Date(theme.updated_at)
								)}{#if theme.visibility === 'shared'}<span aria-hidden="true">
										&nbsp;·&nbsp;
									</span><span>Shared</span>{/if}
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
{:else}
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
							<span class="skeleton size-8 rounded-full"></span>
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
							<ContextMenu
								trigger="icon"
								size="sm"
								label="Actions for shared {theme.name}"
								items={sharedMenuItems(theme)}
							/>
						</span>
					</li>
				{/each}
			</ul>
		{/snippet}
	</QueryBoundary>
{/if}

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

<Modal
	bind:open={
		() => importTarget !== null,
		(open) => {
			if (!open) importTarget = null;
		}
	}
	title="Import CSS theme package"
	size="sm"
	dismissible={!importing}
	onclose={() => {
		importName = '';
		importError = null;
	}}
>
	<form id={importFormId} onsubmit={submitImport}>
		<TextField
			label="Theme name"
			bind:value={importName}
			maxlength={64}
			error={importError}
			disabled={importing}
		/>
	</form>
	{#snippet actions()}
		<Button variant="ghost" disabled={importing} onclick={() => (importTarget = null)}>
			Cancel
		</Button>
		<Button
			variant="primary"
			type="submit"
			form={importFormId}
			loading={importing}
			disabled={!importName.trim()}
		>
			Import theme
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
