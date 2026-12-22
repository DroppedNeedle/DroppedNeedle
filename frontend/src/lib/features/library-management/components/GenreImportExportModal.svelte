<!--
	Modal for importing and exporting genre rules (JSON / YAML, beets
	genres-tree.yaml, or flat maps) and exporting a library genre template.
-->
<script lang="ts">
	import { Copy, Download, FileCode2, Upload } from 'lucide-svelte';

	import { ApiError } from '$lib/api/errors';
	import {
		createExportLibraryManagementGenreRulesMutation,
		createImportLibraryManagementGenreRulesMutation
	} from '$lib/features/library-management/queries/LibraryManagementMutations.svelte';
	import type {
		GenreExportFormat,
		GenreExportKind,
		GenreExportResponse,
		GenreImportFormat,
		GenreImportMode,
		GenreManagementSettings,
		GenreRulesImportResult
	} from '$lib/features/library-management/queries/types';
	import { toastStore } from '$lib/stores/toast';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import Tabs, { type TabItem } from '$lib/ui/Tabs.svelte';
	import TextAreaField from '$lib/ui/TextAreaField.svelte';

	type ModalTab = 'import' | 'export';

	interface Props {
		open: boolean;
		draftGenres: GenreManagementSettings;
		profileId: string | null;
		rootId: string | null;
		onimport: (parsed: GenreRulesImportResult, mode: 'replace' | 'merge') => void;
	}

	let { open = $bindable(false), draftGenres, profileId, rootId, onimport }: Props = $props();

	const importMutation = createImportLibraryManagementGenreRulesMutation();
	const exportMutation = createExportLibraryManagementGenreRulesMutation();

	let activeTab = $state<ModalTab>('import');
	let importMode = $state<GenreImportMode>('auto');
	let importText = $state('');
	let importError = $state('');
	let parsedResult = $state<GenreRulesImportResult | null>(null);
	let fileInput = $state<HTMLInputElement | null>(null);

	let exportKind = $state<GenreExportKind>('profile_rules');
	let exportFormat = $state<GenreExportFormat>('yaml');
	let exportResult = $state<GenreExportResponse | null>(null);
	let exportError = $state('');

	let wasOpen = false;
	$effect(() => {
		if (open && !wasOpen) {
			wasOpen = true;
			activeTab = 'import';
			importMode = 'auto';
			importText = '';
			importError = '';
			parsedResult = null;
			exportResult = null;
			exportError = '';
		} else if (!open && wasOpen) {
			wasOpen = false;
		}
	});

	const tabs: TabItem<ModalTab>[] = [
		{ id: 'import', label: 'Import' },
		{ id: 'export', label: 'Export' }
	];

	const importModeOptions: Array<{ value: GenreImportMode; label: string }> = [
		{ value: 'auto', label: 'Auto-detect (DroppedNeedle JSON/YAML, beets tree, flat maps)' },
		{ value: 'source_to_targets', label: 'Flat map: source -> target(s)' },
		{ value: 'group_to_sources', label: 'Flat map: target -> [sources]' }
	];

	const exportKindOptions: Array<{ value: GenreExportKind; label: string }> = [
		{ value: 'profile_rules', label: 'Current draft genre rules' },
		{ value: 'library_genres', label: 'Library genre list (template)' }
	];

	const exportFormatOptions: Array<{ value: GenreExportFormat; label: string }> = [
		{ value: 'yaml', label: 'YAML (.yaml)' },
		{ value: 'json', label: 'JSON (.json)' }
	];

	function importFormatLabel(format: GenreImportFormat): string {
		switch (format) {
			case 'droppedneedle_v1':
				return 'DroppedNeedle rules';
			case 'beets_tree':
				return 'beets genre tree';
			case 'flat_source_to_targets':
				return 'Source -> target map';
			case 'flat_group_to_sources':
				return 'Target -> sources map';
		}
	}

	function errorText(error: unknown, fallback: string): string {
		if (error instanceof ApiError && error.status >= 400 && error.status < 500) {
			return error.message;
		}
		return fallback;
	}

	async function handleFileChange(event: Event): Promise<void> {
		const target = event.currentTarget as HTMLInputElement;
		const file = target.files?.[0];
		if (!file) return;
		importText = await file.text();
		importError = '';
		parsedResult = null;
		target.value = '';
	}

	async function handleParse(): Promise<void> {
		if (!importText.trim()) return;
		importError = '';
		try {
			parsedResult = await importMutation.mutateAsync({
				content: importText,
				mode: importMode
			});
		} catch (error) {
			parsedResult = null;
			importError = errorText(error, 'Could not parse genre rules.');
		}
	}

	function applyImport(mode: 'replace' | 'merge'): void {
		if (!parsedResult) return;
		onimport(parsedResult, mode);
		open = false;
	}

	async function runExport(
		kind: GenreExportKind = exportKind,
		format: GenreExportFormat = exportFormat
	): Promise<void> {
		exportError = '';
		try {
			exportResult = await exportMutation.mutateAsync({
				kind,
				format,
				settings:
					kind === 'profile_rules'
						? structuredClone($state.snapshot(draftGenres) as GenreManagementSettings)
						: null,
				profile_id: profileId,
				root_id: rootId
			});
		} catch (error) {
			exportResult = null;
			exportError = errorText(error, 'Could not export genre rules.');
		}
	}

	function selectTab(next: ModalTab): void {
		activeTab = next;
		if (next === 'export' && !exportResult && !exportMutation.isPending) {
			void runExport();
		}
	}

	async function handleCopy(): Promise<void> {
		if (!exportResult) return;
		try {
			await navigator.clipboard.writeText(exportResult.content);
			toastStore.show({ message: 'Copied to clipboard', type: 'success' });
		} catch {
			toastStore.show({ message: 'Could not copy to clipboard', type: 'error' });
		}
	}

	function handleDownload(): void {
		if (!exportResult) return;
		const blob = new Blob([exportResult.content], { type: exportResult.content_type });
		const url = URL.createObjectURL(blob);
		const anchor = document.createElement('a');
		anchor.href = url;
		anchor.download = exportResult.filename;
		document.body.appendChild(anchor);
		anchor.click();
		anchor.remove();
		URL.revokeObjectURL(url);
	}
</script>

<Modal
	bind:open
	size="lg"
	title="Import or export genre rules"
	description="Bring in JSON, YAML, or a beets genre tree, or export your draft rules or library genre template."
	icon={FileCode2}
	iconTone="action"
	focusTitle
>
	<div class="space-y-4">
		<Tabs
			{tabs}
			selected={activeTab}
			onselect={selectTab}
			label="Import or export genre rules"
			idPrefix="genre-io"
			look="border"
		>
			{#if activeTab === 'import'}
				<div class="space-y-4 pt-4">
					<div class="flex flex-col gap-3 sm:flex-row sm:items-end">
						<div class="min-w-0 flex-1">
							<SelectField
								label="Input format"
								options={importModeOptions}
								bind:value={
									() => importMode,
									(next) => {
										importMode = next;
										parsedResult = null;
									}
								}
							/>
						</div>
						<div class="shrink-0">
							<input
								bind:this={fileInput}
								type="file"
								accept=".json,.yaml,.yml,.txt"
								class="sr-only"
								onchange={handleFileChange}
							/>
							<Button variant="outline" size="sm" icon={Upload} onclick={() => fileInput?.click()}>
								Choose file
							</Button>
						</div>
					</div>

					<TextAreaField
						label="Rules text (JSON or YAML)"
						rows={8}
						placeholder="Paste DroppedNeedle JSON/YAML, a beets genres-tree.yaml, or a genre map..."
						value={importText}
						oninput={(text) => {
							importText = text;
							importError = '';
							parsedResult = null;
						}}
					/>

					{#if importError}
						<p class="text-xs text-error" role="alert">{importError}</p>
					{/if}

					<div class="flex items-center justify-end">
						<AsyncButton
							variant="outline"
							size="sm"
							pending={importMutation.isPending}
							disabled={!importText.trim()}
							onclick={handleParse}
						>
							Parse and preview
						</AsyncButton>
					</div>

					{#if parsedResult}
						<Card variant="bordered" padding="md">
							<div class="space-y-2.5">
								<div class="flex flex-wrap items-center justify-between gap-2">
									<p class="text-sm font-semibold text-title">Ready to apply to draft</p>
									<StatusChip tone="info" size="xs">
										{importFormatLabel(parsedResult.detected_format)}
									</StatusChip>
								</div>
								<p class="font-mono text-xs text-muted tabular-nums">
									{parsedResult.aliases.length} mappings<span aria-hidden="true">
										&nbsp;·&nbsp;
									</span>{(parsedResult.denylist ?? []).length} blocked<span aria-hidden="true">
										&nbsp;·&nbsp;
									</span>{(parsedResult.allowlist ?? []).length} allowed
								</p>
								{#if parsedResult.warnings.length > 0}
									<ul class="space-y-1 text-xs text-warning">
										{#each parsedResult.warnings as warning (warning)}
											<li>{warning}</li>
										{/each}
									</ul>
								{/if}
							</div>
						</Card>
					{/if}
				</div>
			{:else}
				<div class="space-y-4 pt-4">
					<div class="grid gap-3 sm:grid-cols-2">
						<SelectField
							label="What to export"
							options={exportKindOptions}
							bind:value={
								() => exportKind,
								(next) => {
									exportKind = next;
									void runExport(next, exportFormat);
								}
							}
						/>
						<SelectField
							label="Format"
							options={exportFormatOptions}
							bind:value={
								() => exportFormat,
								(next) => {
									exportFormat = next;
									void runExport(exportKind, next);
								}
							}
						/>
					</div>

					{#if exportError}
						<p class="text-xs text-error" role="alert">{exportError}</p>
					{/if}

					{#if exportMutation.isPending && !exportResult}
						<div class="skeleton h-48 rounded-box"></div>
					{:else if exportResult}
						<div class="space-y-2">
							<div class="flex flex-wrap items-center justify-between gap-2">
								<span class="font-mono text-xs text-muted">{exportResult.filename}</span>
								<div class="flex items-center gap-2">
									<Button variant="outline" size="xs" icon={Copy} onclick={handleCopy}>Copy</Button>
									<Button variant="primary" size="xs" icon={Download} onclick={handleDownload}>
										Download
									</Button>
								</div>
							</div>
							<pre
								class="max-h-72 overflow-auto rounded-field border border-line bg-base-200 p-3 font-mono text-xs text-base-content">{exportResult.content}</pre>
						</div>
					{/if}
				</div>
			{/if}
		</Tabs>
	</div>

	{#snippet actions()}
		<div class="flex w-full flex-wrap items-center justify-end gap-2">
			<Button variant="ghost" size="sm" onclick={() => (open = false)}>Close</Button>
			{#if activeTab === 'import' && parsedResult}
				<Button variant="outline" size="sm" onclick={() => applyImport('merge')}>
					Merge into draft
				</Button>
				<Button variant="primary" size="sm" onclick={() => applyImport('replace')}>
					Replace draft rules
				</Button>
			{/if}
		</div>
	{/snippet}
</Modal>
