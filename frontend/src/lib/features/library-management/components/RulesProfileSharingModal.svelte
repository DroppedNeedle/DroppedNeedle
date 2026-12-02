<!--
	Export and import Library Management rule sets (.dnprofile files and DNLP2:
	text codes) without leaving the Rules tab.
-->
<script lang="ts">
	import { tick } from 'svelte';
	import {
		Check,
		Clipboard,
		Download,
		FileBraces,
		FileUp,
		Hash,
		PackageCheck,
		TriangleAlert
	} from 'lucide-svelte';

	import {
		createExportLibraryManagementProfileMutation,
		createImportLibraryManagementProfileMutation,
		createPreviewLibraryManagementProfileImportMutation
	} from '$lib/features/library-management/queries/LibraryManagementMutations.svelte';
	import type {
		LibraryManagementProfile,
		LibraryManagementProfileExportResponse,
		LibraryManagementProfileImportPreviewResponse,
		LibraryManagementProfileImportResponse
	} from '$lib/features/library-management/queries/types';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import Field from '$lib/ui/Field.svelte';
	import Input from '$lib/ui/Input.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import TextAreaField from '$lib/ui/TextAreaField.svelte';

	interface Props {
		shareProfile: LibraryManagementProfile | null;
		importOpen: boolean;
		settingsRevision: string;
		onshareclose: () => void;
		onimportclose: () => void;
		onimported: (result: LibraryManagementProfileImportResponse) => void;
	}

	let {
		shareProfile,
		importOpen,
		settingsRevision,
		onshareclose,
		onimportclose,
		onimported
	}: Props = $props();

	const exportProfile = createExportLibraryManagementProfileMutation();
	const previewImport = createPreviewLibraryManagementProfileImportMutation();
	const importProfile = createImportLibraryManagementProfileMutation();

	let shareOpen = $state(false);
	let shareResult = $state<LibraryManagementProfileExportResponse | null>(null);
	let shareError = $state('');
	let shareCopied = $state(false);
	let openedShareId = $state<string | null>(null);

	let importShown = $state(false);
	let fileInput = $state<HTMLInputElement>();
	let openedImport = $state(false);
	let importContent = $state('');
	let importFilename = $state('');
	let importPreview = $state<LibraryManagementProfileImportPreviewResponse | null>(null);
	let importName = $state('');
	let importError = $state('');
	let dragging = $state(false);

	$effect(() => {
		if (!shareProfile || shareProfile.id === openedShareId) return;
		openedShareId = shareProfile.id;
		void openShareDialog(shareProfile);
	});

	$effect(() => {
		if (!importOpen || openedImport) return;
		openedImport = true;
		resetImport();
		importShown = true;
	});

	async function openShareDialog(profile: LibraryManagementProfile): Promise<void> {
		shareResult = null;
		shareError = '';
		shareCopied = false;
		shareOpen = true;
		try {
			shareResult = await exportProfile.mutateAsync({
				profileId: profile.id,
				request: { expected_settings_revision: settingsRevision }
			});
		} catch (error) {
			shareError = error instanceof Error ? error.message : 'Could not export this rule set.';
		}
	}

	function finishShareDialog(): void {
		openedShareId = null;
		shareResult = null;
		shareError = '';
		shareCopied = false;
		onshareclose();
	}

	function closeShareDialog(): void {
		shareOpen = false;
		finishShareDialog();
	}

	function downloadProfile(): void {
		if (!shareResult) return;
		const blob = new Blob([shareResult.document], { type: shareResult.mime_type });
		const url = URL.createObjectURL(blob);
		const link = document.createElement('a');
		link.href = url;
		link.download = shareResult.filename;
		link.click();
		URL.revokeObjectURL(url);
		toastStore.show({ message: 'Rule set download started', type: 'success' });
	}

	async function copyShareCode(): Promise<void> {
		if (!shareResult) return;
		try {
			await navigator.clipboard.writeText(shareResult.share_code);
			shareCopied = true;
			toastStore.show({ message: 'Rule set code copied', type: 'success' });
		} catch {
			toastStore.show({
				message: 'Could not copy automatically. Select the code below instead.',
				type: 'error'
			});
		}
	}

	function resetImport(): void {
		importContent = '';
		importFilename = '';
		importPreview = null;
		importName = '';
		importError = '';
		dragging = false;
		if (fileInput) fileInput.value = '';
	}

	function finishImportDialog(): void {
		openedImport = false;
		resetImport();
		onimportclose();
	}

	function closeImportDialog(): void {
		importShown = false;
		finishImportDialog();
	}

	function updateContent(value: string, filename = ''): void {
		importContent = value;
		importFilename = filename;
		importPreview = null;
		importName = '';
		importError = '';
	}

	async function readFile(file: File): Promise<void> {
		updateContent('');
		if (file.size > 1_048_576) {
			importError = 'Rule set files must be 1 MiB or smaller.';
			return;
		}
		try {
			updateContent(await file.text(), file.name);
		} catch {
			updateContent('');
			importError = 'Could not read that rule set file.';
		}
	}

	async function chooseFile(event: Event): Promise<void> {
		const file = (event.currentTarget as HTMLInputElement).files?.[0];
		if (file) await readFile(file);
	}

	async function dropFile(event: DragEvent): Promise<void> {
		event.preventDefault();
		dragging = false;
		const file = event.dataTransfer?.files[0];
		if (file) await readFile(file);
	}

	async function reviewImport(): Promise<void> {
		if (!importContent.trim()) return;
		importError = '';
		try {
			importPreview = await previewImport.mutateAsync({
				content: importContent,
				expected_settings_revision: settingsRevision
			});
			importName = importPreview.profile.name;
		} catch (error) {
			importError = error instanceof Error ? error.message : 'Could not read this rule set.';
		}
	}

	async function confirmImport(): Promise<void> {
		if (!importPreview || !importName.trim()) return;
		importError = '';
		try {
			const result = await importProfile.mutateAsync({
				content: importContent,
				reviewed_bundle_hash: importPreview.bundle_hash,
				name: importName.trim(),
				expected_settings_revision: importPreview.settings_revision
			});
			closeImportDialog();
			await tick();
			onimported(result);
			toastStore.show({ message: 'Rule set imported', type: 'success' });
		} catch (error) {
			importError = error instanceof Error ? error.message : 'Could not import this rule set.';
		}
	}
</script>

<Modal
	bind:open={shareOpen}
	title="Export {shareProfile?.name ?? 'rule set'}"
	description="Includes the rule set and its naming and tagging scripts. Folder assignments and automation stay on this server."
	icon={FileBraces}
	size="lg"
	focusTitle
	dismissible={!exportProfile.isPending}
	onclose={finishShareDialog}
>
	<div class="space-y-4">
		{#if exportProfile.isPending}
			<div class="flex min-h-32 items-center justify-center gap-3 text-sm text-muted" role="status">
				<span class="loading loading-spinner loading-sm" aria-hidden="true"></span>
				Preparing saved rule set...
			</div>
		{:else if shareError}
			<div class="alert alert-error text-sm" role="alert">{shareError}</div>
		{:else if shareResult}
			<Card as="section" variant="bordered" padding="md">
				<div class="flex flex-wrap items-center justify-between gap-3">
					<div>
						<strong class="flex items-center gap-2 text-sm text-title">
							<PackageCheck class="size-4 text-primary" aria-hidden="true" />
							Rule set file
						</strong>
						<p class="mt-1 text-xs text-muted">
							Save or share {shareResult.filename}.
						</p>
					</div>
					<Button variant="primary" size="sm" icon={Download} onclick={downloadProfile}>
						Download .dnprofile
					</Button>
				</div>
			</Card>
			<Card as="section" variant="bordered" padding="md">
				<div class="flex flex-wrap items-start justify-between gap-3">
					<div>
						<strong class="text-sm text-title">Copyable text code</strong>
						<p class="mt-1 text-xs text-muted">Use this when you cannot attach a file.</p>
					</div>
					<Button variant="outline" size="sm" onclick={() => void copyShareCode()}>
						{#if shareCopied}
							<Check class="size-4" aria-hidden="true" />
							Code copied
						{:else}
							<Clipboard class="size-4" aria-hidden="true" />
							Copy code
						{/if}
					</Button>
				</div>
				<details class="mt-3">
					<summary class="cursor-pointer text-xs font-semibold text-muted">Show text code</summary>
					<div class="mt-2">
						<TextAreaField
							label="Rule set share code"
							mono
							readonly
							rows={4}
							value={shareResult.share_code}
						/>
					</div>
				</details>
			</Card>
			<p class="flex items-center gap-2 font-mono text-[11px] text-muted">
				<Hash class="size-3.5 shrink-0" aria-hidden="true" />
				<span class="truncate">Checksum: {shareResult.bundle_hash}</span>
			</p>
		{/if}
	</div>
	{#snippet actions()}
		<Button variant="ghost" disabled={exportProfile.isPending} onclick={closeShareDialog}>
			Close
		</Button>
	{/snippet}
</Modal>

<Modal
	bind:open={importShown}
	title="Import rule set"
	description="Check the summary, warnings, and bundled scripts before importing. Shared files aren't signed."
	icon={FileUp}
	size="xl"
	focusTitle
	dismissible={!previewImport.isPending && !importProfile.isPending}
	onclose={finishImportDialog}
>
	{#if !importPreview}
		<div class="grid gap-4 md:grid-cols-2">
			<section>
				<div
					role="region"
					aria-label="Drop a rule set file"
					class="flex min-h-44 w-full flex-col items-center justify-center rounded-box border border-dashed p-6 text-center transition-colors {dragging
						? 'border-primary bg-selected'
						: 'border-line bg-base-200/40 hover:border-edge'}"
					ondragover={(event) => {
						event.preventDefault();
						dragging = true;
					}}
					ondragleave={() => (dragging = false)}
					ondrop={(event) => void dropFile(event)}
				>
					<FileBraces class="size-7 text-primary" aria-hidden="true" />
					<strong class="mt-3 text-sm text-title">Drop a .dnprofile file here</strong>
					<small class="mt-1 text-xs text-muted">JSON or .dnprofile files up to 1 MiB</small>
					<Button variant="outline" size="sm" class="mt-3" onclick={() => fileInput?.click()}>
						Choose .dnprofile file
					</Button>
					{#if importFilename}
						<StatusChip size="xs" class="mt-3 max-w-full truncate">{importFilename}</StatusChip>
					{/if}
				</div>
				<input
					bind:this={fileInput}
					type="file"
					aria-label="Rule set file"
					accept=".dnprofile,application/json,application/vnd.droppedneedle.profile+json"
					class="hidden"
					onchange={(event) => void chooseFile(event)}
				/>
			</section>
			<section>
				<TextAreaField
					label="Or paste a text code"
					help="Codes begin with DNLP2:. Pasting a code replaces the selected file."
					mono
					rows={6}
					placeholder="DNLP2:..."
					value={importFilename ? '' : importContent}
					oninput={updateContent}
				/>
			</section>
		</div>
		{#if importError}
			<div class="alert alert-error mt-4 text-sm" role="alert">{importError}</div>
		{/if}
	{:else}
		<div class="space-y-4">
			<Card as="section" variant="bordered" padding="md">
				<div class="flex flex-wrap items-start justify-between gap-3">
					<div>
						<h3 class="font-semibold text-title">{importPreview.profile.name}</h3>
						<p class="mt-1 text-xs text-muted">
							{importPreview.profile.description || 'No description supplied.'}
						</p>
					</div>
					<StatusChip size="xs">Custom and inactive</StatusChip>
				</div>
				<div class="mt-3 flex flex-wrap gap-1.5">
					{#each importPreview.aspects as aspect (aspect)}
						<StatusChip size="xs">{aspect}</StatusChip>
					{/each}
				</div>
			</Card>

			{#if importPreview.warnings.length > 0}
				<section aria-labelledby="profile-import-warnings-title">
					<h3 id="profile-import-warnings-title" class="text-sm font-semibold text-title">
						Review these write behaviors
					</h3>
					<div class="mt-2 grid gap-2 sm:grid-cols-2">
						{#each importPreview.warnings as warning (warning.code)}
							<div
								class="rounded-box border p-3 text-xs {warning.severity === 'danger'
									? 'border-error/40 bg-error/5'
									: 'border-warning/40 bg-warning/5'}"
							>
								<strong class="flex items-center gap-1.5 text-title">
									<TriangleAlert
										class="size-3.5 shrink-0 {warning.severity === 'danger'
											? 'text-error'
											: 'text-warning'}"
										aria-hidden="true"
									/>
									{warning.title}
								</strong>
								<p class="mt-1 text-muted">{warning.message}</p>
							</div>
						{/each}
					</div>
				</section>
			{/if}

			<section class="grid gap-3 sm:grid-cols-2" aria-label="Bundled scripts">
				<div>
					<h3 class="text-sm font-semibold text-title">Naming scripts</h3>
					<div class="mt-2 space-y-2">
						{#each importPreview.naming_scripts as script (script.id)}
							<details class="rounded-box border border-line p-3">
								<summary class="cursor-pointer text-xs font-semibold text-title">
									{script.name}
								</summary>
								<pre
									class="mt-2 overflow-x-auto whitespace-pre-wrap rounded-field bg-base-200/70 p-3 font-mono text-[11px]"><code
										>{script.source}</code
									></pre>
							</details>
						{:else}
							<p class="text-xs text-muted">No custom naming scripts bundled.</p>
						{/each}
					</div>
				</div>
				<div>
					<h3 class="text-sm font-semibold text-title">Tagging scripts</h3>
					<div class="mt-2 space-y-2">
						{#each importPreview.tagging_scripts as script (script.id)}
							<details class="rounded-box border border-line p-3">
								<summary class="cursor-pointer text-xs font-semibold text-title">
									{script.name}
								</summary>
								<pre
									class="mt-2 overflow-x-auto whitespace-pre-wrap rounded-field bg-base-200/70 p-3 font-mono text-[11px]"><code
										>{script.source}</code
									></pre>
							</details>
						{:else}
							<p class="text-xs text-muted">No custom tagging scripts bundled.</p>
						{/each}
					</div>
				</div>
			</section>

			<p class="text-xs text-muted" role="note">
				Shared files aren't signed. Check the scripts above before adding this rule set.
			</p>

			<Field
				label="Imported rule set name"
				help="Saved without assigning it to any folder or enabling automation."
			>
				{#snippet children(control)}
					<Input
						{...control}
						label="Imported rule set name"
						class="w-full"
						maxlength={120}
						bind:value={importName}
					/>
				{/snippet}
			</Field>
			{#if importError}
				<div class="alert alert-error text-sm" role="alert">{importError}</div>
			{/if}
		</div>
	{/if}

	{#snippet actions()}
		{#if importPreview}
			<Button
				variant="ghost"
				class="mr-auto"
				disabled={importProfile.isPending}
				onclick={() => {
					importPreview = null;
					importName = '';
					importError = '';
				}}
			>
				Back
			</Button>
		{/if}
		<Button
			variant="ghost"
			disabled={previewImport.isPending || importProfile.isPending}
			onclick={closeImportDialog}
		>
			Cancel
		</Button>
		{#if importPreview}
			<Button
				variant="primary"
				loading={importProfile.isPending}
				disabled={!importName.trim()}
				onclick={() => void confirmImport()}
			>
				Import rule set
			</Button>
		{:else}
			<Button
				variant="primary"
				loading={previewImport.isPending}
				disabled={!importContent.trim()}
				onclick={() => void reviewImport()}
			>
				Review rule set
			</Button>
		{/if}
	{/snippet}
</Modal>
