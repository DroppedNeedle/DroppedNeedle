<!--
	Fine-tuning sheet for a Library Management rule set: Naming (scripts, ordered
	conditional PathRules, sidecars, compatibility), Tag rules (per-field modes,
	unmatched policy, tag healing, scrubbing, credits, tagging scripts, genres,
	lyrics, ReplayGain), and Artwork (formats, sizes, archive cover, patterns).
-->
<script module lang="ts">
	export type CustomizeTabId = 'naming' | 'tags' | 'artwork';
</script>

<script lang="ts">
	import {
		ArrowDown,
		ArrowUp,
		Copy,
		ListFilter,
		Plus,
		SlidersHorizontal,
		Trash2
	} from 'lucide-svelte';

	import type {
		ArtworkManagementSettings,
		GenreManagementSettings,
		LibraryManagementProfile,
		ManagedFieldInfo,
		ManagementFieldMode,
		ManagementScriptSettings,
		MetadataManagementSettings,
		PathRule
	} from '$lib/features/library-management/queries/types';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import Field from '$lib/ui/Field.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import NumberField from '$lib/ui/NumberField.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import Tabs, { type TabItem } from '$lib/ui/Tabs.svelte';
	import TextAreaField from '$lib/ui/TextAreaField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { createUuid } from '$lib/utils/uuid';
	import ScriptWorkbench from './ScriptWorkbench.svelte';
	import { lines, toggled } from './managementProfileLists';
	import {
		applyPresetToProfile,
		hydrateProfile,
		isKnownPresetOrigin
	} from './managementSettingsDraft.svelte';

	interface Props {
		open: boolean;
		initialTab?: CustomizeTabId;
		profile: LibraryManagementProfile;
		namingScripts: ManagementScriptSettings[];
		taggingScripts: ManagementScriptSettings[];
		managedFields: ManagedFieldInfo[];
		onapply: (next: {
			profile: LibraryManagementProfile;
			namingScripts: ManagementScriptSettings[];
			taggingScripts: ManagementScriptSettings[];
		}) => void;
	}

	let {
		open = $bindable(false),
		initialTab = 'naming',
		profile,
		namingScripts,
		taggingScripts,
		managedFields,
		onapply
	}: Props = $props();

	let activeTab = $state<CustomizeTabId>('naming');
	let draftProfile = $state<LibraryManagementProfile | null>(null);
	let draftNamingScripts = $state<ManagementScriptSettings[]>([]);
	let draftTaggingScripts = $state<ManagementScriptSettings[]>([]);
	let initialSnapshot = $state('');
	let discardConfirmOpen = $state(false);
	let editingNamingScriptId = $state('');
	let editingTaggingScriptId = $state('');
	let fieldFilter = $state('');

	const PATH_RULE_CONDITION_HELP = 'Uses naming script expressions, e.g. equals(compilation, "1").';
	const PATH_RULE_CONDITION_PLACEHOLDER = 'equals(compilation, "1")';
	let newRulePreset = $state('compilation');

	const tabs: TabItem<CustomizeTabId>[] = [
		{ id: 'naming', label: 'Naming' },
		{ id: 'tags', label: 'Tag rules' },
		{ id: 'artwork', label: 'Artwork' }
	];

	const pathRuleStarters: Record<string, { label: string; condition: string; template: string }> = {
		compilation: {
			label: 'Compilations',
			condition: 'equals(compilation, "1")',
			template:
				'Compilations/{album}{conditional(is_empty(year), "", concat(" (", year, ")"))}/{track:02d} - {artist} - {title}.{ext}'
		},
		soundtrack: {
			label: 'Soundtracks',
			condition: 'contains(release_type, "soundtrack")',
			template:
				'Soundtracks/{album}{conditional(is_empty(year), "", concat(" (", year, ")"))}/{track:02d} - {title}.{ext}'
		},
		multi_disc: {
			label: 'Multi-disc albums',
			condition: 'not(equals(total_discs, "1"))',
			template:
				'{albumartist}/{album}{conditional(is_empty(year), "", concat(" (", year, ")"))}/Disc {disc:02d}/{track:02d} - {title}.{ext}'
		},
		live: {
			label: 'Live albums',
			condition: 'contains(release_type, "live")',
			template:
				'{albumartist}/Live/{album}{conditional(is_empty(year), "", concat(" (", year, ")"))}/{track:02d} - {title}.{ext}'
		},
		custom: {
			label: 'Custom rule',
			condition: 'not(is_empty(album))',
			template:
				'{albumartist}/{album}{conditional(is_empty(year), "", concat(" (", year, ")"))}/{track:02d} - {title}.{ext}'
		}
	};

	const modeLabels: Record<ManagementFieldMode, string> = {
		disabled: 'Off',
		replace: 'Replace',
		fill_missing: 'Fill missing',
		merge: 'Merge',
		preserve: 'Keep'
	};

	type RelationshipType = MetadataManagementSettings['relationships']['types'][number];
	type GenreSource = GenreManagementSettings['sources'][number];

	const relationshipTypes: Array<{ value: RelationshipType; label: string }> = [
		{ value: 'composer', label: 'Composer' },
		{ value: 'lyricist', label: 'Lyricist' },
		{ value: 'conductor', label: 'Conductor' },
		{ value: 'performer', label: 'Performer' },
		{ value: 'arranger', label: 'Arranger' },
		{ value: 'remixer', label: 'Remixer' },
		{ value: 'producer', label: 'Producer' },
		{ value: 'other', label: 'Other roles (engineer, mixer, DJ-mixer, writer, director)' }
	];

	const genreSources: Array<{ value: GenreSource; label: string }> = [
		{ value: 'musicbrainz', label: 'MusicBrainz' },
		{ value: 'listenbrainz', label: 'ListenBrainz' },
		{ value: 'existing_local', label: 'Existing local tags' }
	];

	const artworkFormats: Array<{
		value: ArtworkManagementSettings['embedded_format'];
		label: string;
	}> = [
		{ value: 'original', label: 'Original' },
		{ value: 'jpeg', label: 'JPEG' },
		{ value: 'png', label: 'PNG' },
		{ value: 'webp', label: 'WebP' }
	];

	const aliasRowIds = new WeakMap<object, number>();
	let nextAliasRowId = 0;
	function aliasRowKey(alias: object): number {
		let id = aliasRowIds.get(alias);
		if (id === undefined) {
			id = nextAliasRowId++;
			aliasRowIds.set(alias, id);
		}
		return id;
	}

	let wasOpen = false;
	$effect(() => {
		if (open && !wasOpen) {
			wasOpen = true;
			activeTab = initialTab;
			fieldFilter = '';
			const clonedProfile = hydrateProfile(
				structuredClone($state.snapshot(profile) as LibraryManagementProfile)
			);
			const clonedNaming = structuredClone(
				$state.snapshot(namingScripts) as ManagementScriptSettings[]
			);
			const clonedTagging = structuredClone(
				$state.snapshot(taggingScripts) as ManagementScriptSettings[]
			);
			draftProfile = clonedProfile;
			draftNamingScripts = clonedNaming;
			draftTaggingScripts = clonedTagging;
			initialSnapshot = JSON.stringify({
				profile: clonedProfile,
				namingScripts: clonedNaming,
				taggingScripts: clonedTagging
			});
			discardConfirmOpen = false;
			editingNamingScriptId =
				clonedProfile.organization.naming_script_id || draftNamingScripts[0]?.id || '';
			editingTaggingScriptId =
				clonedProfile.metadata.tagging_script_ids[0] || draftTaggingScripts[0]?.id || '';
		} else if (!open && wasOpen) {
			wasOpen = false;
			discardConfirmOpen = false;
		}
	});

	const sheetDirty = $derived(
		Boolean(
			draftProfile &&
			initialSnapshot &&
			JSON.stringify({
				profile: $state.snapshot(draftProfile),
				namingScripts: $state.snapshot(draftNamingScripts),
				taggingScripts: $state.snapshot(draftTaggingScripts)
			}) !== initialSnapshot
		)
	);

	function requestClose(): void {
		if (sheetDirty) {
			discardConfirmOpen = true;
		} else {
			open = false;
		}
	}

	function confirmDiscard(): void {
		discardConfirmOpen = false;
		open = false;
	}

	const namingScriptOptions = $derived(
		draftNamingScripts.map((script) => ({ value: script.id, label: script.name }))
	);
	const currentNamingScript = $derived(
		draftNamingScripts.find((script) => script.id === editingNamingScriptId) ?? null
	);
	const currentTaggingScript = $derived(
		draftTaggingScripts.find((script) => script.id === editingTaggingScriptId) ?? null
	);
	const taggingAttached = $derived(
		Boolean(
			draftProfile &&
			editingTaggingScriptId &&
			draftProfile.metadata.tagging_script_ids.includes(editingTaggingScriptId)
		)
	);

	const visibleFields = $derived(
		managedFields.filter((field) => {
			const query = fieldFilter.trim().toLowerCase();
			if (!query) return true;
			return field.name.includes(query) || field.label.toLowerCase().includes(query);
		})
	);

	const canResetDefaults = $derived(
		Boolean(draftProfile && isKnownPresetOrigin(draftProfile.preset_origin))
	);

	const validationError = $derived.by((): string | null => {
		if (!draftProfile) return null;
		if (draftNamingScripts.some((script) => !script.name.trim())) {
			return 'Give every naming script a name before applying.';
		}
		if (draftTaggingScripts.some((script) => !script.name.trim())) {
			return 'Give every tagging script a name before applying.';
		}
		const rules = draftProfile.organization.path_rules ?? [];
		if (
			rules.some((rule) => !rule.label.trim() || !rule.condition.trim() || !rule.template.trim())
		) {
			return 'Fill in label, condition, and destination template for every path rule.';
		}
		if (draftProfile.genres.aliases.some((alias) => !alias.source.trim() || !alias.target.trim())) {
			return 'Fill in both sides of every genre alias, or remove blank rows.';
		}
		return null;
	});

	function updateNamingScript(
		patch: Partial<Pick<ManagementScriptSettings, 'name' | 'source'>>
	): void {
		if (!currentNamingScript) return;
		draftNamingScripts = draftNamingScripts.map((script) =>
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
		draftNamingScripts = [...draftNamingScripts, created];
		editingNamingScriptId = created.id;
	}

	function updateTaggingScript(
		patch: Partial<Pick<ManagementScriptSettings, 'name' | 'source'>>
	): void {
		if (!currentTaggingScript) return;
		draftTaggingScripts = draftTaggingScripts.map((script) =>
			script.id === currentTaggingScript.id ? { ...script, ...patch } : script
		);
	}

	function addTaggingScript(duplicate: boolean): void {
		const source =
			duplicate && currentTaggingScript ? currentTaggingScript.source : 'set title = title(title)';
		const created: ManagementScriptSettings = {
			id: createUuid(),
			name:
				duplicate && currentTaggingScript
					? `${currentTaggingScript.name} copy`
					: 'New tagging script',
			source,
			revision: '',
			preset_origin: null,
			preset_version: null
		};
		draftTaggingScripts = [...draftTaggingScripts, created];
		editingTaggingScriptId = created.id;
	}

	function toggleTaggingAttached(): void {
		if (!draftProfile || !currentTaggingScript) return;
		const ids = draftProfile.metadata.tagging_script_ids;
		draftProfile.metadata.tagging_script_ids = ids.includes(currentTaggingScript.id)
			? ids.filter((id) => id !== currentTaggingScript.id)
			: [...ids, currentTaggingScript.id];
	}

	function moveTaggingAttached(direction: -1 | 1): void {
		if (!draftProfile || !editingTaggingScriptId) return;
		const ids = [...draftProfile.metadata.tagging_script_ids];
		const index = ids.indexOf(editingTaggingScriptId);
		const target = index + direction;
		if (index < 0 || target < 0 || target >= ids.length) return;
		[ids[index], ids[target]] = [ids[target], ids[index]];
		draftProfile.metadata.tagging_script_ids = ids;
	}

	function addPathRule(): void {
		if (!draftProfile) return;
		const starter = pathRuleStarters[newRulePreset] ?? pathRuleStarters.custom;
		const nextRule: PathRule = {
			id: createUuid(),
			label: starter.label,
			condition: starter.condition,
			template: starter.template
		};
		draftProfile.organization.path_rules = [
			...(draftProfile.organization.path_rules ?? []),
			nextRule
		];
	}

	function movePathRule(index: number, direction: -1 | 1): void {
		if (!draftProfile) return;
		const list = [...(draftProfile.organization.path_rules ?? [])];
		const target = index + direction;
		if (target < 0 || target >= list.length) return;
		[list[index], list[target]] = [list[target], list[index]];
		draftProfile.organization.path_rules = list;
	}

	function removePathRule(id: string): void {
		if (!draftProfile) return;
		draftProfile.organization.path_rules = (draftProfile.organization.path_rules ?? []).filter(
			(rule) => rule.id !== id
		);
	}

	function fieldEntry(name: string) {
		return draftProfile?.metadata.fields.find((field) => field.field === name);
	}

	function fieldMode(name: string): ManagementFieldMode {
		if (!draftProfile) return 'disabled';
		if (name === 'genre')
			return draftProfile.genres.enabled ? draftProfile.genres.mode : 'disabled';
		return fieldEntry(name)?.mode ?? 'disabled';
	}

	function setFieldMode(name: string, mode: ManagementFieldMode): void {
		if (!draftProfile) return;
		if (name === 'genre') {
			draftProfile.genres.enabled = mode !== 'disabled';
			if (mode === 'replace' || mode === 'merge' || mode === 'fill_missing') {
				draftProfile.genres.mode = mode;
			}
			return;
		}
		const entry = fieldEntry(name);
		if (entry) {
			entry.mode = mode;
			if (mode !== 'replace') entry.clear_when_canonical_missing = false;
		} else {
			draftProfile.metadata.fields = [
				...draftProfile.metadata.fields,
				{ field: name, mode, clear_when_canonical_missing: false }
			];
		}
	}

	function setFieldClear(name: string, clear: boolean): void {
		const entry = fieldEntry(name);
		if (entry) entry.clear_when_canonical_missing = clear;
	}

	function resetDefaults(): void {
		if (!draftProfile || !isKnownPresetOrigin(draftProfile.preset_origin)) return;
		applyPresetToProfile(draftProfile, draftProfile.preset_origin, draftNamingScripts);
	}

	function handleApply(): void {
		if (!draftProfile || validationError) return;
		onapply({
			profile: structuredClone($state.snapshot(draftProfile) as LibraryManagementProfile),
			namingScripts: structuredClone(
				$state.snapshot(draftNamingScripts) as ManagementScriptSettings[]
			),
			taggingScripts: structuredClone(
				$state.snapshot(draftTaggingScripts) as ManagementScriptSettings[]
			)
		});
		open = false;
	}
</script>

<Modal
	bind:open
	size="sheet"
	title="Customize rules"
	description={draftProfile
		? `Fine-tune naming templates, tag rules, and artwork options for ${draftProfile.name}.`
		: 'Fine-tune naming templates, tag rules, and artwork options.'}
	icon={SlidersHorizontal}
	iconTone="action"
	focusTitle
	onrequestclose={requestClose}
>
	{#if draftProfile}
		<div class="h-full space-y-5 overflow-y-auto p-4 sm:p-6">
			<Tabs
				{tabs}
				selected={activeTab}
				onselect={(next) => (activeTab = next)}
				label="Customize rule sections"
				idPrefix="rules-customize"
				look="border"
			>
				{#if activeTab === 'naming'}
					<div class="space-y-5 pt-4">
						<Card as="section" variant="bordered" padding="md">
							<h3 class="text-sm font-semibold text-title">Default naming scripts</h3>
							<p class="mt-0.5 text-xs text-muted">
								Used when no conditional path rule matches. Multi-disc albums use the multi-disc
								script when set.
							</p>
							<div class="mt-3 grid gap-3 sm:grid-cols-2">
								<SelectField
									label="Single-disc naming script"
									options={namingScriptOptions}
									bind:value={draftProfile.organization.naming_script_id}
								/>
								<SelectField
									label="Multi-disc naming script"
									options={[
										{ value: '', label: 'Use the single-disc script' },
										...namingScriptOptions
									]}
									bind:value={
										() => draftProfile?.organization.multi_disc_naming_script_id ?? '',
										(id) => {
											if (draftProfile)
												draftProfile.organization.multi_disc_naming_script_id = id || null;
										}
									}
								/>
							</div>

							<div class="mt-4 space-y-3 border-t border-base-content/10 pt-4">
								<div class="flex flex-col gap-2 sm:flex-row sm:items-end">
									<div class="min-w-0 flex-1">
										<SelectField
											label="Edit naming script"
											options={namingScriptOptions}
											bind:value={editingNamingScriptId}
										/>
									</div>
									<div class="flex shrink-0 items-center gap-2">
										<Button
											variant="outline"
											size="sm"
											icon={Plus}
											onclick={() => addNamingScript(false)}
										>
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
										bind:value={
											() => currentNamingScript.name, (name) => updateNamingScript({ name })
										}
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
							<div class="flex flex-wrap items-start justify-between gap-3">
								<div>
									<h3 class="text-sm font-semibold text-title">Conditional path rules</h3>
									<p class="mt-0.5 text-xs text-muted">
										Checked from top to bottom before the default naming scripts. The first matching
										rule decides the path.
									</p>
								</div>
								<div class="flex flex-wrap items-center gap-2">
									<SelectField
										bare
										size="sm"
										label="Starter path rule"
										options={[
											{ value: 'compilation', label: 'Compilation' },
											{ value: 'soundtrack', label: 'Soundtrack' },
											{ value: 'multi_disc', label: 'Multi-disc' },
											{ value: 'live', label: 'Live album' },
											{ value: 'custom', label: 'Custom rule' }
										]}
										bind:value={newRulePreset}
									/>
									<Button variant="outline" size="sm" icon={Plus} onclick={addPathRule}>
										Add path rule
									</Button>
								</div>
							</div>

							{#if (draftProfile.organization.path_rules ?? []).length === 0}
								<p
									class="mt-3 rounded-field border border-line bg-base-200/40 p-3 text-xs text-muted"
								>
									No conditional path rules yet. Every album uses the default naming scripts above.
								</p>
							{:else}
								<div class="mt-3 space-y-3">
									{#each draftProfile.organization.path_rules ?? [] as rule, index (rule.id)}
										<div class="space-y-3 rounded-box border border-line bg-base-200/35 p-3">
											<div class="flex flex-wrap items-center justify-between gap-2">
												<span class="font-mono text-xs font-semibold text-muted">
													Rule {index + 1}
												</span>
												<div class="flex items-center gap-1">
													<IconButton
														size="xs"
														shape="square"
														icon={ArrowUp}
														label={`Move ${rule.label || `rule ${index + 1}`} up`}
														disabled={index === 0}
														onclick={() => movePathRule(index, -1)}
													/>
													<IconButton
														size="xs"
														shape="square"
														icon={ArrowDown}
														label={`Move ${rule.label || `rule ${index + 1}`} down`}
														disabled={index ===
															(draftProfile.organization.path_rules?.length ?? 1) - 1}
														onclick={() => movePathRule(index, 1)}
													/>
													<IconButton
														variant="danger-ghost"
														size="xs"
														shape="square"
														icon={Trash2}
														label={`Delete ${rule.label || `rule ${index + 1}`}`}
														onclick={() => removePathRule(rule.id)}
													/>
												</div>
											</div>
											<div class="grid gap-3 sm:grid-cols-2">
												<TextField
													label="Rule label"
													placeholder="e.g. Compilations"
													error={rule.label.trim() ? null : 'Required'}
													bind:value={rule.label}
												/>
												<TextField
													label="Condition expression"
													help={PATH_RULE_CONDITION_HELP}
													placeholder={PATH_RULE_CONDITION_PLACEHOLDER}
													error={rule.condition.trim() ? null : 'Required'}
													bind:value={rule.condition}
												/>
											</div>
											<TextField
												label="Destination template"
												placeholder="Compilations/{'{album}'}/{'{track:02d}'} - {'{title}'}.{'{ext}'}"
												error={rule.template.trim() ? null : 'Required'}
												bind:value={rule.template}
											/>
										</div>
									{/each}
								</div>
							{/if}
						</Card>

						<Card as="section" variant="bordered" padding="md">
							<h3 class="text-sm font-semibold text-title">Sidecars and path compatibility</h3>
							<div class="mt-3 space-y-4">
								<ToggleRow
									label="Move sidecar files with albums"
									description="Moves matching cover images, cue sheets, rip logs, and lyrics files."
									bind:checked={draftProfile.organization.move_sidecars}
								/>
								<TextAreaField
									label="Sidecar filename patterns (one per line)"
									mono
									rows={4}
									value={draftProfile.organization.sidecar_patterns.join('\n')}
									oninput={(text) => {
										if (draftProfile) draftProfile.organization.sidecar_patterns = lines(text);
									}}
								/>
								<div class="grid gap-3 border-t border-base-content/10 pt-4 sm:grid-cols-2">
									<ToggleRow
										label="Windows-compatible names"
										description="Apply reserved-character and device-name rules on every host."
										bind:checked={draftProfile.organization.compatibility.windows_compatible}
									/>
									<ToggleRow
										label="Legacy Windows path limit"
										description="Keep the absolute path within 259 characters."
										bind:checked={draftProfile.organization.compatibility.windows_legacy_path_limit}
									/>
									<ToggleRow
										label="Transliterate non-ASCII letters"
										description="Fold accents and non-Latin characters to ASCII equivalents."
										bind:checked={draftProfile.organization.compatibility.replace_non_ascii}
									/>
									<ToggleRow
										label="Replace spaces with underscores"
										description="Applies after templates are rendered."
										bind:checked={
											draftProfile.organization.compatibility.replace_spaces_with_underscores
										}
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
													() =>
														draftProfile?.organization.compatibility.separator_replacement ?? '_',
													(value) => {
														if (draftProfile) {
															draftProfile.organization.compatibility.separator_replacement = value;
														}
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
										bind:value={draftProfile.organization.compatibility.unicode_normalization}
									/>
									<NumberField
										label="Maximum folder/file length"
										min={1}
										max={255}
										bind:value={draftProfile.organization.compatibility.maximum_component_length}
									/>
									<NumberField
										label="Maximum full path length"
										min={64}
										max={32767}
										bind:value={draftProfile.organization.compatibility.maximum_path_length}
									/>
									<div class="sm:col-span-2">
										<SelectField
											label="Filename extension case"
											options={[
												{ value: 'preserve', label: 'Preserve' },
												{ value: 'lower', label: 'Lowercase' },
												{ value: 'upper', label: 'Uppercase' }
											]}
											bind:value={draftProfile.organization.compatibility.extension_case}
										/>
									</div>
								</div>
							</div>
						</Card>

						<p class="text-xs text-muted">
							New downloads and import-folder drops land using your Import naming script in
							<a class="link link-primary" href={withBasePath('/settings?tab=library')}>
								Settings &gt; Library
							</a>.
						</p>
					</div>
				{:else if activeTab === 'tags'}
					<div class="space-y-5 pt-4">
						<Card as="section" variant="bordered" padding="md">
							<h3 class="text-sm font-semibold text-title">
								Unmatched albums, healing, and scrubbing
							</h3>
							<div class="mt-3 space-y-4">
								<SelectField
									label="Unmatched albums"
									help="Controls how albums without a MusicBrainz match are handled when organizing."
									options={[
										{ value: 'skip', label: 'Skip unmatched albums' },
										{ value: 'local_tags', label: 'Organize using existing file tags' }
									]}
									bind:value={draftProfile.identity.unmatched_albums}
								/>
								<ToggleRow
									label="Normalize / heal damaged tags"
									description="Repairs leading ID3 tags on FLAC, mixed ID3 headers, and duplicate comment blocks after verifying raw audio frames are untouched."
									bind:checked={draftProfile.metadata.normalize_tags}
								/>
								<ToggleRow
									label="Scrub unmanaged tags"
									description="Removes extra tags outside the managed field table. Always protects ratings (POPM), BPM, Mood, InitialKey, and Apple gapless/SoundCheck tags."
									bind:checked={draftProfile.metadata.scrub_unmanaged_tags}
								/>
								{#if draftProfile.metadata.scrub_unmanaged_tags}
									<ToggleRow
										label="Preserve embedded art during scrub"
										description="Keep embedded pictures when scrubbing extra tags."
										bind:checked={draftProfile.metadata.preserve_embedded_art_during_scrub}
									/>
								{/if}
								<TextAreaField
									label="Always preserve tag fields (one per line)"
									help="Tags listed here are never modified or scrubbed."
									mono
									rows={3}
									value={draftProfile.metadata.preserve_fields.join('\n')}
									oninput={(text) => {
										if (draftProfile) draftProfile.metadata.preserve_fields = lines(text);
									}}
								/>
							</div>
						</Card>

						<Card as="section" variant="bordered" padding="md">
							<h3 class="text-sm font-semibold text-title">Automation and notifications</h3>
							<div class="mt-3 space-y-4">
								<ToggleRow
									label="Automatic exact-edition acceptance"
									description="Accept a proven MusicBrainz edition automatically during identity checks when it is a high-confidence match."
									bind:checked={draftProfile.identity.automatic_edition_acceptance_enabled}
								/>
								<ToggleRow
									label="Send refresh signal for this rule set"
									description="Allow this rule set to notify the media servers enabled under Media server refresh."
									bind:checked={draftProfile.notification.refresh_external_servers}
								/>
							</div>
						</Card>

						<Card as="section" variant="bordered" padding="md">
							<h3 class="text-sm font-semibold text-title">
								Artist names and relationship credits
							</h3>
							<div class="mt-3 grid gap-3 sm:grid-cols-2">
								<SelectField
									label="Artist credit style"
									options={[
										{ value: 'credited', label: 'Release credits' },
										{ value: 'canonical', label: 'Standard release names' }
									]}
									bind:value={draftProfile.metadata.artist_credits.standardization}
								/>
								<TextField
									label="Preferred artist locales"
									placeholder="en, en-GB, ja"
									bind:value={
										() => draftProfile?.metadata.artist_credits.preferred_locales.join(', ') ?? '',
										(value) => {
											if (draftProfile) {
												draftProfile.metadata.artist_credits.preferred_locales = value
													.split(',')
													.map((item) => item.trim())
													.filter(Boolean);
											}
										}
									}
								/>
								<div class="sm:col-span-2">
									<ToggleRow
										label="Translate artist names"
										description="Use primary aliases in your preferred locales when MusicBrainz supplies them."
										bind:checked={draftProfile.metadata.artist_credits.translate_names}
									/>
								</div>
								<div class="sm:col-span-2">
									<ToggleRow
										label="Write relationship credits"
										description="Include composer, performer, producer, and engineering roles from MusicBrainz."
										bind:checked={draftProfile.metadata.relationships.enabled}
									/>
								</div>
								{#if draftProfile.metadata.relationships.enabled}
									<div class="grid gap-2 sm:col-span-2 sm:grid-cols-2">
										{#each relationshipTypes as role (role.value)}
											<div class="rounded-field border border-line px-3 py-2">
												<ToggleRow
													label={role.label}
													bind:checked={
														() =>
															Boolean(
																draftProfile?.metadata.relationships.types.includes(role.value)
															),
														(on) => {
															if (draftProfile) {
																draftProfile.metadata.relationships.types = toggled(
																	draftProfile.metadata.relationships.types,
																	role.value,
																	on
																);
															}
														}
													}
												/>
											</div>
										{/each}
									</div>
								{/if}
							</div>
						</Card>

						<Card as="section" variant="bordered" padding="md">
							<div class="flex flex-wrap items-center justify-between gap-2">
								<div>
									<h3 class="text-sm font-semibold text-title">Per-field write modes</h3>
									<p class="mt-0.5 text-xs text-muted">
										Fine-tune how each individual tag field is handled.
									</p>
								</div>
								<div class="w-full sm:w-56">
									<Input
										size="sm"
										icon={ListFilter}
										label="Filter managed fields"
										placeholder="Filter fields..."
										bind:value={fieldFilter}
									/>
								</div>
							</div>
							<div class="mt-3 grid gap-2 sm:grid-cols-2" aria-label="Per-field tag modes">
								{#each visibleFields as field (field.name)}
									{@const entry = fieldEntry(field.name)}
									<div
										class="flex items-center justify-between gap-2 rounded-field border border-line bg-base-100 px-3 py-2"
									>
										<div class="min-w-0 flex-1">
											<p class="truncate text-xs font-medium text-title">{field.label}</p>
											<p class="truncate text-[11px] text-muted">
												{field.source ? field.source : 'Script or local override'}
											</p>
										</div>
										<div class="flex shrink-0 items-center gap-2">
											<SelectField
												bare
												size="sm"
												label={`Mode for ${field.label}`}
												options={[
													...field.modes.map((mode) => ({ value: mode, label: modeLabels[mode] })),
													...(fieldMode(field.name) === 'preserve' &&
													!field.modes.includes('preserve')
														? [{ value: 'preserve' as const, label: modeLabels.preserve }]
														: [])
												]}
												bind:value={
													() => fieldMode(field.name), (mode) => setFieldMode(field.name, mode)
												}
											/>
											{#if field.clearable && entry?.mode === 'replace'}
												<ToggleRow
													bare
													label={`Clear ${field.label} when release has no value`}
													bind:checked={
														() => entry.clear_when_canonical_missing,
														(clear) => setFieldClear(field.name, clear)
													}
												/>
											{/if}
										</div>
									</div>
								{/each}
							</div>
						</Card>

						<Card as="section" variant="bordered" padding="md">
							<h3 class="text-sm font-semibold text-title">Tagging scripts</h3>
							<p class="mt-0.5 text-xs text-muted">
								Run in order after this rule set's fields are computed. Changes metadata, never
								paths.
							</p>
							<div class="mt-3 space-y-3">
								<div class="flex flex-col gap-2 sm:flex-row sm:items-end">
									<div class="min-w-0 flex-1">
										<SelectField
											label="Edit tagging script"
											options={draftTaggingScripts.map((script) => ({
												value: script.id,
												label: script.name
											}))}
											bind:value={editingTaggingScriptId}
										/>
									</div>
									<div class="flex shrink-0 items-center gap-2">
										<Button
											variant="outline"
											size="sm"
											icon={Plus}
											onclick={() => addTaggingScript(false)}
										>
											New
										</Button>
										<Button
											variant="outline"
											size="sm"
											icon={Copy}
											disabled={!currentTaggingScript}
											onclick={() => addTaggingScript(true)}
										>
											Duplicate
										</Button>
									</div>
								</div>
								{#if currentTaggingScript}
									<div class="flex flex-wrap items-center justify-between gap-2">
										<Button
											variant="outline"
											size="xs"
											onclick={toggleTaggingAttached}
											aria-pressed={taggingAttached}
										>
											{taggingAttached ? 'Attached to this rule set' : 'Attach to this rule set'}
										</Button>
										{#if taggingAttached}
											<div class="flex items-center gap-1">
												<IconButton
													size="xs"
													shape="square"
													icon={ArrowUp}
													label="Run script earlier"
													disabled={draftProfile.metadata.tagging_script_ids.indexOf(
														editingTaggingScriptId
													) === 0}
													onclick={() => moveTaggingAttached(-1)}
												/>
												<IconButton
													size="xs"
													shape="square"
													icon={ArrowDown}
													label="Run script later"
													disabled={draftProfile.metadata.tagging_script_ids.indexOf(
														editingTaggingScriptId
													) ===
														draftProfile.metadata.tagging_script_ids.length - 1}
													onclick={() => moveTaggingAttached(1)}
												/>
											</div>
										{/if}
									</div>
									<TextField
										label="Tagging script name"
										error={currentTaggingScript.name.trim() ? null : 'The script needs a name.'}
										bind:value={
											() => currentTaggingScript.name, (name) => updateTaggingScript({ name })
										}
									/>
									{#key currentTaggingScript.id}
										<ScriptWorkbench
											kind="tagging"
											label="Tagging script source"
											rows={5}
											value={currentTaggingScript.source}
											oninput={(source) => updateTaggingScript({ source })}
										/>
									{/key}
								{:else}
									<p class="rounded-field border border-line bg-base-200/40 p-3 text-xs text-muted">
										No tagging scripts yet. Create one to transform tag values during organization.
									</p>
								{/if}
							</div>
						</Card>

						<Card as="section" variant="bordered" padding="md">
							<h3 class="text-sm font-semibold text-title">Genres</h3>
							<div class="mt-3 grid gap-3 sm:grid-cols-2">
								<div class="grid gap-2 sm:col-span-2 sm:grid-cols-3">
									{#each genreSources as source (source.value)}
										<div class="rounded-field border border-line px-3 py-2">
											<ToggleRow
												label={source.label}
												bind:checked={
													() => Boolean(draftProfile?.genres.sources.includes(source.value)),
													(on) => {
														if (draftProfile) {
															draftProfile.genres.sources = toggled(
																draftProfile.genres.sources,
																source.value,
																on
															);
														}
													}
												}
											/>
										</div>
									{/each}
								</div>
								<SelectField
									label="Genre behavior"
									options={[
										{ value: 'fill_missing', label: 'Fill missing' },
										{ value: 'merge', label: 'Merge' },
										{ value: 'replace', label: 'Replace' }
									]}
									bind:value={draftProfile.genres.mode}
								/>
								<NumberField
									label="Maximum genres"
									min={1}
									max={50}
									bind:value={draftProfile.genres.maximum_count}
								/>
								<NumberField
									label="MusicBrainz minimum votes"
									min={0}
									bind:value={draftProfile.genres.musicbrainz_minimum_count}
								/>
								<NumberField
									label="ListenBrainz minimum votes"
									min={0}
									bind:value={draftProfile.genres.listenbrainz_minimum_count}
								/>
								<ToggleRow
									label="Curated ListenBrainz tags only"
									bind:checked={draftProfile.genres.listenbrainz_curated_only}
								/>
								<ToggleRow
									label="Canonicalize genre names"
									bind:checked={draftProfile.genres.canonicalize}
								/>
								<div class="sm:col-span-2">
									<ToggleRow
										label="Primary genre only on constrained formats"
										bind:checked={draftProfile.genres.write_primary_only_for_constrained_formats}
									/>
								</div>
								<TextAreaField
									label="Genre allowlist (one per line)"
									rows={3}
									value={draftProfile.genres.allowlist.join('\n')}
									oninput={(text) => {
										if (draftProfile) draftProfile.genres.allowlist = lines(text);
									}}
								/>
								<TextAreaField
									label="Genre denylist (one per line)"
									rows={3}
									value={draftProfile.genres.denylist.join('\n')}
									oninput={(text) => {
										if (draftProfile) draftProfile.genres.denylist = lines(text);
									}}
								/>
								<div class="sm:col-span-2">
									<TextAreaField
										label="Preferred genre casing (one per line)"
										rows={2}
										value={draftProfile.genres.preferred_casing.join('\n')}
										oninput={(text) => {
											if (draftProfile) draftProfile.genres.preferred_casing = lines(text);
										}}
									/>
								</div>
								<div class="space-y-2 sm:col-span-2">
									<div class="flex items-center justify-between">
										<strong class="text-xs font-semibold text-title">Genre aliases</strong>
										<Button
											variant="ghost"
											size="xs"
											icon={Plus}
											onclick={() => {
												if (draftProfile) {
													draftProfile.genres.aliases = [
														...draftProfile.genres.aliases,
														{ source: '', target: '' }
													];
												}
											}}
										>
											Add alias
										</Button>
									</div>
									{#each draftProfile.genres.aliases as alias, index (aliasRowKey(alias))}
										<div class="grid grid-cols-[1fr_auto_1fr_auto] items-center gap-2">
											<Input
												size="sm"
												label={`Genre alias source ${index + 1}`}
												bind:value={alias.source}
											/>
											<span class="text-xs text-muted" aria-hidden="true">-&gt;</span>
											<Input
												size="sm"
												label={`Genre alias target ${index + 1}`}
												bind:value={alias.target}
											/>
											<IconButton
												variant="danger-ghost"
												size="xs"
												shape="square"
												icon={Trash2}
												label={`Remove genre alias ${index + 1}`}
												onclick={() => {
													if (draftProfile) {
														draftProfile.genres.aliases = draftProfile.genres.aliases.filter(
															(_, valueIndex) => valueIndex !== index
														);
													}
												}}
											/>
										</div>
									{/each}
								</div>
							</div>
						</Card>

						<Card as="section" variant="bordered" padding="md">
							<h3 class="text-sm font-semibold text-title">Lyrics and ReplayGain</h3>
							<div class="mt-3 grid gap-4 sm:grid-cols-2">
								<div class="space-y-3">
									<ToggleRow
										label="Write plain lyrics"
										bind:checked={draftProfile.enrichment.lyrics.write_plain}
									/>
									<ToggleRow
										label="Write synced lyrics (.lrc)"
										bind:checked={draftProfile.enrichment.lyrics.write_synced}
									/>
									<ToggleRow
										label="Preserve existing lyrics"
										bind:checked={draftProfile.enrichment.lyrics.preserve_existing}
									/>
									<ToggleRow
										label="Require lyrics"
										description="Hold the album if LRCLIB has no exact match."
										bind:checked={draftProfile.enrichment.lyrics.required}
									/>
								</div>
								<div class="space-y-3">
									<SelectField
										label="ReplayGain mode"
										options={[
											{ value: 'preserve', label: 'Preserve' },
											{ value: 'fill_missing', label: 'Fill missing' },
											{ value: 'replace', label: 'Replace' }
										]}
										bind:value={draftProfile.enrichment.replaygain.mode}
									/>
									<ToggleRow
										label="Album-aware loudness"
										description="Write both track and album gain/peak tags."
										bind:checked={draftProfile.enrichment.replaygain.album_aware}
									/>
									<ToggleRow
										label="Require ReplayGain"
										description="Hold the album if loudness cannot be measured."
										bind:checked={draftProfile.enrichment.replaygain.required}
									/>
								</div>
							</div>
						</Card>
					</div>
				{:else}
					<div class="space-y-5 pt-4">
						<Card as="section" variant="bordered" padding="md">
							<h3 class="text-sm font-semibold text-title">Artwork format and sizing</h3>
							<p class="mt-0.5 text-xs text-muted">
								Set maximum size to 0 to keep the original image dimensions.
							</p>
							<div class="mt-3 grid gap-3 sm:grid-cols-2">
								<SelectField
									label="Embedded cover format"
									options={artworkFormats}
									bind:value={draftProfile.artwork.embedded_format}
								/>
								<NumberField
									label="Embedded maximum size (px)"
									min={0}
									max={20000}
									bind:value={draftProfile.artwork.embedded_maximum_size}
								/>
								<SelectField
									label="Folder cover format"
									options={artworkFormats}
									bind:value={draftProfile.artwork.external_format}
								/>
								<NumberField
									label="Folder cover maximum size (px)"
									min={0}
									max={20000}
									bind:value={draftProfile.artwork.external_maximum_size}
								/>
							</div>
							<div class="mt-4 space-y-3 border-t border-base-content/10 pt-4">
								<ToggleRow
									label="Never replace with smaller artwork"
									description="Keep existing artwork when the candidate has lower resolution."
									bind:checked={draftProfile.artwork.never_replace_with_smaller}
								/>
								<ToggleRow
									label="Use edition's archive cover"
									description="Use Cover Art Archive's front cover for the accepted MusicBrainz edition (works with embedded or folder cover). Any replaced cover.jpg goes to the recycle bin."
									disabled={!draftProfile.artwork.embedded_enabled &&
										!draftProfile.artwork.external_enabled}
									bind:checked={
										() => draftProfile?.artwork.use_edition_cover ?? false,
										(on) => {
											if (draftProfile) draftProfile.artwork.use_edition_cover = on;
										}
									}
								/>
								<TextAreaField
									label="Local cover filename patterns (one per line)"
									help="Existing files matching these patterns count as an album cover."
									mono
									rows={4}
									value={draftProfile.artwork.local_file_patterns.join('\n')}
									oninput={(text) => {
										if (draftProfile) draftProfile.artwork.local_file_patterns = lines(text);
									}}
								/>
							</div>
						</Card>
					</div>
				{/if}
			</Tabs>
		</div>
	{/if}

	{#snippet actions()}
		<div class="flex w-full flex-col gap-2">
			{#if validationError}
				<p class="text-xs text-error" role="alert">{validationError}</p>
			{/if}
			<div class="flex flex-wrap items-center justify-end gap-2">
				{#if canResetDefaults}
					<Button variant="ghost" size="sm" class="mr-auto" onclick={resetDefaults}>
						Reset to preset
					</Button>
				{/if}
				<Button variant="ghost" size="sm" onclick={requestClose}>Cancel</Button>
				<Button
					variant="primary"
					size="sm"
					disabled={Boolean(validationError)}
					onclick={handleApply}
				>
					Apply changes
				</Button>
			</div>
		</div>
	{/snippet}
</Modal>

<ConfirmDialog
	bind:open={discardConfirmOpen}
	title="Discard your rule changes?"
	message="Your unsaved edits to scripts, path rules, and options in this sheet will be lost."
	confirmLabel="Discard changes"
	cancelLabel="Keep editing"
	onconfirm={confirmDiscard}
/>
