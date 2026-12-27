<!--
	Customize sheet > Naming tab: ordered path rules editor with live preview,
	naming script selector/workbench, and sidecars & path compatibility card.
-->
<script lang="ts">
	import { Copy, Plus } from 'lucide-svelte';

	import type { getNamingRulesPreviewQuery } from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import type {
		ManagementScriptSettings,
		OrganizationManagementSettings
	} from '$lib/features/library-management/queries/types';
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import Field from '$lib/ui/Field.svelte';
	import Input from '$lib/ui/Input.svelte';
	import NumberField from '$lib/ui/NumberField.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import TextAreaField from '$lib/ui/TextAreaField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { createUuid } from '$lib/utils/uuid';
	import PathRulesEditor, { type PathRuleSessions } from './PathRulesEditor.svelte';
	import ScriptWorkbench from './ScriptWorkbench.svelte';
	import { lines } from './managementProfileLists';

	interface Props {
		organization: OrganizationManagementSettings;
		namingScripts: ManagementScriptSettings[];
		pathRuleSessions: PathRuleSessions;
		editingNamingScriptId: string;
		namingPreview: ReturnType<typeof getNamingRulesPreviewQuery>;
	}

	let {
		organization = $bindable(),
		namingScripts = $bindable(),
		pathRuleSessions = $bindable(),
		editingNamingScriptId = $bindable(''),
		namingPreview
	}: Props = $props();

	const namingScriptOptions = $derived(
		namingScripts.map((script) => ({ value: script.id, label: script.name }))
	);
	const currentNamingScript = $derived(
		namingScripts.find((script) => script.id === editingNamingScriptId) ?? null
	);

	function updateNamingScript(
		patch: Partial<Pick<ManagementScriptSettings, 'name' | 'source'>>
	): void {
		if (!currentNamingScript) return;
		namingScripts = namingScripts.map((script) =>
			script.id === currentNamingScript.id ? { ...script, ...patch } : script
		);
	}

	function addNamingScript(duplicate: boolean): void {
		const source =
			duplicate && currentNamingScript
				? currentNamingScript.source
				: '{albumartist}/{album}{conditional(is_empty(year), "", concat(" (", year, ")"))}/{track:02d} - {title}.{ext}';
		const created: ManagementScriptSettings = {
			id: createUuid(),
			name:
				duplicate && currentNamingScript ? `${currentNamingScript.name} copy` : 'New naming script',
			source,
			revision: '',
			preset_origin: null,
			preset_version: null
		};
		namingScripts = [...namingScripts, created];
		editingNamingScriptId = created.id;
	}
</script>

<div class="space-y-5 pt-4">
	<PathRulesEditor
		bind:organization
		bind:sessions={pathRuleSessions}
		{namingScriptOptions}
		preview={namingPreview}
	/>

	<Card as="section" variant="bordered" padding="md">
		<h3 class="text-sm font-semibold">Naming scripts</h3>
		<p class="mt-0.5 text-xs text-muted">Edit the scripts used by your rules and defaults.</p>
		<div class="mt-3 space-y-3">
			<div class="flex flex-col gap-2 sm:flex-row sm:items-end">
				<div class="min-w-0 flex-1">
					<SelectField
						label="Edit naming script"
						size="sm"
						options={namingScriptOptions}
						bind:value={editingNamingScriptId}
					/>
				</div>
				<div class="flex shrink-0 items-center gap-2">
					<Button variant="outline" size="sm" icon={Plus} onclick={() => addNamingScript(false)}>
						New
					</Button>
					<Button
						variant="outline"
						size="sm"
						icon={Copy}
						disabled={!currentNamingScript}
						onclick={() => addNamingScript(true)}
					>
						Duplicate
					</Button>
				</div>
			</div>
			{#if currentNamingScript}
				<TextField
					label="Script name"
					error={currentNamingScript.name.trim() ? null : 'The script needs a name.'}
					bind:value={() => currentNamingScript.name, (name) => updateNamingScript({ name })}
				/>
				{#key currentNamingScript.id}
					<ScriptWorkbench
						kind="naming"
						label="Naming script source"
						rows={2}
						value={currentNamingScript.source}
						oninput={(source) => updateNamingScript({ source })}
					/>
				{/key}
			{/if}
		</div>
	</Card>

	<Card as="section" variant="bordered" padding="md">
		<h3 class="text-sm font-semibold">Sidecars and path compatibility</h3>
		<div class="mt-3 space-y-4">
			<ToggleRow
				label="Move sidecar files with albums"
				description="Moves matching cover images, cue sheets, rip logs, and lyrics files."
				bind:checked={organization.move_sidecars}
			/>
			<TextAreaField
				label="Sidecar filename patterns (one per line)"
				mono
				rows={4}
				value={organization.sidecar_patterns.join('\n')}
				oninput={(text) => {
					organization.sidecar_patterns = lines(text);
				}}
			/>
			<div class="grid gap-3 border-t border-line pt-4 sm:grid-cols-2">
				<ToggleRow
					label="Windows-compatible names"
					description="Apply reserved-character and device-name rules on every host."
					bind:checked={organization.compatibility.windows_compatible}
				/>
				<ToggleRow
					label="Legacy Windows path limit"
					description="Keep the absolute path within 259 characters."
					bind:checked={organization.compatibility.windows_legacy_path_limit}
				/>
				<ToggleRow
					label="Transliterate non-ASCII letters"
					description="Fold accents and non-Latin characters to ASCII equivalents."
					bind:checked={organization.compatibility.replace_non_ascii}
				/>
				<ToggleRow
					label="Replace spaces with underscores"
					description="Applies after templates are rendered."
					bind:checked={organization.compatibility.replace_spaces_with_underscores}
				/>
				<Field
					label="Invalid-character replacement"
					help="Single safe character used for unsafe path characters."
				>
					{#snippet children(control)}
						<Input
							{...control}
							label="Invalid-character replacement"
							maxlength={1}
							bind:value={
								() => organization.compatibility.separator_replacement ?? '_',
								(value) => {
									organization.compatibility.separator_replacement = value;
								}
							}
						/>
					{/snippet}
				</Field>
				<SelectField
					label="Unicode normalization"
					options={[
						{ value: 'NFC', label: 'NFC' },
						{ value: 'NFKC', label: 'NFKC' }
					]}
					bind:value={organization.compatibility.unicode_normalization}
				/>
				<NumberField
					label="Maximum folder/file length"
					min={1}
					max={255}
					bind:value={organization.compatibility.maximum_component_length}
				/>
				<NumberField
					label="Maximum full path length"
					min={64}
					max={32767}
					bind:value={organization.compatibility.maximum_path_length}
				/>
				<div class="sm:col-span-2">
					<SelectField
						label="Filename extension case"
						options={[
							{ value: 'preserve', label: 'Preserve' },
							{ value: 'lower', label: 'Lowercase' },
							{ value: 'upper', label: 'Uppercase' }
						]}
						bind:value={organization.compatibility.extension_case}
					/>
				</div>
			</div>
		</div>
	</Card>

	<p class="text-xs text-muted">
		New downloads and import-folder drops land using your Import naming script in
		<a class="link link-primary" href={settingsHref('file-naming')}>Settings &gt; Library</a>.
	</p>
</div>
