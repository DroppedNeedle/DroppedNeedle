<!--
	Customize sheet > Tag rules tab: unmatched/repair/scrubbing card, automation
	& notifications card, artist names & relationship credits card, filterable
	per-field write modes grid, and composed Tagging scripts, Genres, and
	Enrichment sections.
-->
<script lang="ts">
	import { ListFilter } from 'lucide-svelte';

	import type {
		GenreManagementSettings,
		LibraryManagementProfile,
		ManagedFieldInfo,
		ManagementFieldMode,
		ManagementScriptSettings,
		MetadataManagementSettings
	} from '$lib/features/library-management/queries/types';
	import Card from '$lib/ui/Card.svelte';
	import Input from '$lib/ui/Input.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import TextAreaField from '$lib/ui/TextAreaField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import CustomizeEnrichmentSection from './CustomizeEnrichmentSection.svelte';
	import CustomizeGenresSection from './CustomizeGenresSection.svelte';
	import CustomizeTaggingScriptsSection from './CustomizeTaggingScriptsSection.svelte';
	import { lines, toggled } from './managementProfileLists';

	type GenreAliasRow = GenreManagementSettings['aliases'][number];
	type RelationshipType = MetadataManagementSettings['relationships']['types'][number];

	interface Props {
		profile: LibraryManagementProfile;
		taggingScripts: ManagementScriptSettings[];
		editingTaggingScriptId: string;
		managedFields: ManagedFieldInfo[];
		fieldFilter: string;
		aliasRowKey: (alias: object) => number;
		getAliasTargetDraft: (alias: GenreAliasRow) => string;
		setAliasTargetDraft: (alias: GenreAliasRow, raw: string) => void;
		commitAliasTargetDraft: (alias: GenreAliasRow) => void;
		onRemoveAliasTargetDraft: (alias: GenreAliasRow) => void;
		onOpenGenresWorkspace: (event: MouseEvent) => void;
	}

	let {
		profile = $bindable(),
		taggingScripts = $bindable(),
		editingTaggingScriptId = $bindable(''),
		managedFields,
		fieldFilter = $bindable(''),
		aliasRowKey,
		getAliasTargetDraft,
		setAliasTargetDraft,
		commitAliasTargetDraft,
		onRemoveAliasTargetDraft,
		onOpenGenresWorkspace
	}: Props = $props();

	const modeLabels: Record<ManagementFieldMode, string> = {
		disabled: 'Off',
		replace: 'Replace',
		fill_missing: 'Fill missing',
		merge: 'Merge',
		preserve: 'Keep'
	};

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

	const visibleFields = $derived(
		managedFields.filter((field) => {
			const query = fieldFilter.trim().toLowerCase();
			if (!query) return true;
			return field.name.includes(query) || field.label.toLowerCase().includes(query);
		})
	);

	function fieldEntry(name: string) {
		return profile.metadata.fields.find((field) => field.field === name);
	}

	function fieldMode(name: string): ManagementFieldMode {
		if (name === 'genre') return profile.genres.enabled ? profile.genres.mode : 'disabled';
		return fieldEntry(name)?.mode ?? 'disabled';
	}

	function setFieldMode(name: string, mode: ManagementFieldMode): void {
		if (name === 'genre') {
			profile.genres.enabled = mode !== 'disabled';
			if (mode === 'replace' || mode === 'merge' || mode === 'fill_missing') {
				profile.genres.mode = mode;
			}
			return;
		}
		const entry = fieldEntry(name);
		if (entry) {
			entry.mode = mode;
			if (mode !== 'replace') entry.clear_when_canonical_missing = false;
		} else {
			profile.metadata.fields = [
				...profile.metadata.fields,
				{ field: name, mode, clear_when_canonical_missing: false }
			];
		}
	}

	function setFieldClear(name: string, clear: boolean): void {
		const entry = fieldEntry(name);
		if (entry) entry.clear_when_canonical_missing = clear;
	}
</script>

<div class="space-y-5 pt-4">
	<Card as="section" variant="bordered" padding="md">
		<h3 class="text-sm font-semibold">Unmatched albums, tag repair, and scrubbing</h3>
		<div class="mt-3 space-y-4">
			<SelectField
				label="Unmatched albums"
				help="Controls how albums without a MusicBrainz match are handled when organizing."
				options={[
					{ value: 'skip', label: 'Skip unmatched albums' },
					{ value: 'local_tags', label: 'Organize using existing file tags' }
				]}
				bind:value={profile.identity.unmatched_albums}
			/>
			<ToggleRow
				label="Repair tags"
				description="Repairs leading ID3 tags on FLAC, mixed ID3 headers, and duplicate comment blocks after verifying raw audio frames are untouched."
				bind:checked={profile.metadata.normalize_tags}
			/>
			<ToggleRow
				label="Scrub unmanaged tags"
				description="Removes extra tags outside the managed field table. Always protects ratings (POPM), BPM, Mood, InitialKey, and Apple gapless/SoundCheck tags."
				bind:checked={profile.metadata.scrub_unmanaged_tags}
			/>
			{#if profile.metadata.scrub_unmanaged_tags}
				<ToggleRow
					label="Preserve embedded art during scrub"
					description="Keep embedded pictures when scrubbing extra tags."
					bind:checked={profile.metadata.preserve_embedded_art_during_scrub}
				/>
			{/if}
			<TextAreaField
				label="Always preserve tag fields (one per line)"
				help="Tags listed here are never modified or scrubbed."
				mono
				rows={3}
				value={profile.metadata.preserve_fields.join('\n')}
				oninput={(text) => {
					profile.metadata.preserve_fields = lines(text);
				}}
			/>
		</div>
	</Card>

	<Card as="section" variant="bordered" padding="md">
		<h3 class="text-sm font-semibold">Automation and notifications</h3>
		<div class="mt-3 space-y-4">
			<ToggleRow
				label="Automatic exact-edition acceptance"
				description="Accept a proven MusicBrainz edition automatically during identity checks when it is a high-confidence match."
				bind:checked={profile.identity.automatic_edition_acceptance_enabled}
			/>
			<ToggleRow
				label="Send refresh signal for this rule set"
				description="Allow this rule set to notify the media servers enabled under Media server refresh."
				bind:checked={profile.notification.refresh_external_servers}
			/>
		</div>
	</Card>

	<Card as="section" variant="bordered" padding="md">
		<h3 class="text-sm font-semibold">Artist names and relationship credits</h3>
		<div class="mt-3 grid gap-3 sm:grid-cols-2">
			<SelectField
				label="Artist credit style"
				options={[
					{ value: 'credited', label: 'Release credits' },
					{ value: 'canonical', label: 'Standard release names' }
				]}
				bind:value={profile.metadata.artist_credits.standardization}
			/>
			<TextField
				label="Preferred artist locales"
				placeholder="en, en-GB, ja"
				bind:value={
					() => profile.metadata.artist_credits.preferred_locales.join(', '),
					(value) => {
						profile.metadata.artist_credits.preferred_locales = value
							.split(',')
							.map((item) => item.trim())
							.filter(Boolean);
					}
				}
			/>
			<div class="sm:col-span-2">
				<ToggleRow
					label="Translate artist names"
					description="Use primary aliases in your preferred locales when MusicBrainz supplies them."
					bind:checked={profile.metadata.artist_credits.translate_names}
				/>
			</div>
			<div class="sm:col-span-2">
				<ToggleRow
					label="Write relationship credits"
					description="Include composer, performer, producer, and engineering roles from MusicBrainz."
					bind:checked={profile.metadata.relationships.enabled}
				/>
			</div>
			{#if profile.metadata.relationships.enabled}
				<div class="grid gap-2 sm:col-span-2 sm:grid-cols-2">
					{#each relationshipTypes as role (role.value)}
						<div class="rounded-field border border-line px-3 py-2">
							<ToggleRow
								label={role.label}
								bind:checked={
									() => profile.metadata.relationships.types.includes(role.value),
									(on) => {
										profile.metadata.relationships.types = toggled(
											profile.metadata.relationships.types,
											role.value,
											on
										);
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
				<h3 class="text-sm font-semibold">Per-field write modes</h3>
				<p class="mt-0.5 text-xs text-muted">Fine-tune how each individual tag field is handled.</p>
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
								...(fieldMode(field.name) === 'preserve' && !field.modes.includes('preserve')
									? [{ value: 'preserve' as const, label: modeLabels.preserve }]
									: [])
							]}
							bind:value={() => fieldMode(field.name), (mode) => setFieldMode(field.name, mode)}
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

	<CustomizeTaggingScriptsSection
		bind:attachedIds={profile.metadata.tagging_script_ids}
		bind:taggingScripts
		bind:editingScriptId={editingTaggingScriptId}
	/>

	<CustomizeGenresSection
		bind:genres={profile.genres}
		{aliasRowKey}
		{getAliasTargetDraft}
		{setAliasTargetDraft}
		{commitAliasTargetDraft}
		{onRemoveAliasTargetDraft}
		{onOpenGenresWorkspace}
	/>

	<CustomizeEnrichmentSection bind:enrichment={profile.enrichment} />
</div>
