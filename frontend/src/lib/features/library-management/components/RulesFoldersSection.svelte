<!--
	Library Management > Rules > Section 1: Folders and automatic organizing.
	Per-root management toggles, placement status, collapsible folder overrides,
	and the Automatic organizing toggle section with per-trigger controls.
-->
<script lang="ts">
	import { ChevronDown } from 'lucide-svelte';

	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import type { LibraryRootSettings } from '$lib/features/library-management/queries/LibraryOperationsTypes';
	import type {
		LibraryManagementProfile,
		LibraryManagementRootAssignment,
		LibraryManagementRootOverrides,
		LibraryManagementSettings,
		ManagementOverviewResponse
	} from '$lib/features/library-management/queries/types';
	import Card from '$lib/ui/Card.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import ToggleSection from '$lib/ui/ToggleSection.svelte';
	import { decideImport, importRulesLine } from './importDecider';
	import LibraryManagementRootPlacement from './LibraryManagementRootPlacement.svelte';
	import {
		activeAutomaticTriggerCount,
		emptyOverrides,
		listNames,
		writesAutomatically,
		type AutomaticTriggers
	} from './managementProfileLists';

	interface Props {
		roots: LibraryRootSettings[];
		draft: LibraryManagementSettings;
		saved: LibraryManagementSettings | undefined;
		activeProfileId: string;
		defaultProfileName: string;
		overviewRoots: ManagementOverviewResponse['roots'];
		staleRootIds: string[];
		activationHealthLoading: boolean;
		assignmentFor: (rootId: string) => LibraryManagementRootAssignment;
		onSetRootManaged: (rootId: string, on: boolean) => void;
		onSetRootAutomatic: (rootId: string, on: boolean) => void;
		onSetAutomaticForRoots: (managedRootIds: string[], on: boolean) => void;
		onUpdateAssignment: (
			rootId: string,
			change: (assignment: LibraryManagementRootAssignment) => LibraryManagementRootAssignment
		) => void;
		onUpdateOverrides: (rootId: string, change: Partial<LibraryManagementRootOverrides>) => void;
		onSetUnmatchedAlbums: (
			profileId: string,
			mode: LibraryManagementProfile['identity']['unmatched_albums']
		) => void;
		onClearMessages: () => void;
	}

	let {
		roots,
		draft,
		saved,
		activeProfileId,
		defaultProfileName,
		overviewRoots,
		staleRootIds,
		activationHealthLoading,
		assignmentFor,
		onSetRootManaged,
		onSetRootAutomatic,
		onSetAutomaticForRoots,
		onUpdateAssignment,
		onUpdateOverrides,
		onSetUnmatchedAlbums,
		onClearMessages
	}: Props = $props();

	type BooleanOverrideKey =
		| 'metadata_enabled'
		| 'genres_enabled'
		| 'embedded_artwork_enabled'
		| 'external_artwork_enabled'
		| 'rename_enabled'
		| 'move_enabled'
		| 'move_sidecars';

	const booleanOverrides: Array<{ key: BooleanOverrideKey; label: string }> = [
		{ key: 'metadata_enabled', label: 'Write tags' },
		{ key: 'genres_enabled', label: 'Genres' },
		{ key: 'embedded_artwork_enabled', label: 'Embed cover art' },
		{ key: 'external_artwork_enabled', label: 'Folder cover' },
		{ key: 'rename_enabled', label: 'Rename files' },
		{ key: 'move_enabled', label: 'Move into folders' },
		{ key: 'move_sidecars', label: 'Move sidecars' }
	];

	const overrideChoices: Array<{ value: '' | 'true' | 'false'; label: string }> = [
		{ value: '', label: 'Inherit rule set' },
		{ value: 'true', label: 'On' },
		{ value: 'false', label: 'Off' }
	];

	function nullableBoolean(value: string): boolean | null {
		return value === '' ? null : value === 'true';
	}

	function setRootMultiDiscMode(
		rootId: string,
		mode: LibraryManagementRootOverrides['multi_disc_naming_mode']
	): void {
		const scripts = draft.naming_scripts;
		const current = assignmentFor(rootId).overrides;
		onUpdateOverrides(rootId, {
			multi_disc_naming_mode: mode,
			multi_disc_naming_script_id:
				mode === 'script' ? (current?.multi_disc_naming_script_id ?? scripts[0]?.id ?? null) : null
		});
	}

	function profileForRoot(rootId: string): LibraryManagementProfile | null {
		const profileId = assignmentFor(rootId).profile_id ?? draft.default_profile_id;
		return draft.profiles.find((profile) => profile.id === profileId) ?? null;
	}

	function setTrigger(rootId: string, key: keyof AutomaticTriggers, on: boolean): void {
		const assignment = assignmentFor(rootId);
		if (
			!on &&
			key !== 'automatic_custom_editions' &&
			activeAutomaticTriggerCount(assignment) <= 1
		) {
			return;
		}
		onClearMessages();
		onUpdateAssignment(rootId, (value) => ({
			...value,
			[key]: on,
			...(key === 'automatic_scan_discovered' && !on ? { automatic_custom_editions: false } : {})
		}));
	}

	const importLines = $derived.by(() => {
		if (!saved || activationHealthLoading || roots.length === 0) return [];
		const lines = roots.map((root) => ({
			id: root.id,
			who: root.label,
			text: importRulesLine(decideImport(root, saved, staleRootIds))
		}));
		return lines.every((line) => line.text === lines[0].text)
			? [{ ...lines[0], id: 'every', who: lines.length === 1 ? lines[0].who : 'Every folder' }]
			: lines;
	});

	const managedRoots = $derived(roots.filter((root) => assignmentFor(root.id).enabled));
	const handsOffRoots = $derived(roots.filter((root) => !assignmentFor(root.id).enabled));
	const automaticRoots = $derived(
		managedRoots.filter((root) => writesAutomatically(assignmentFor(root.id)))
	);
	const automaticOn = $derived(automaticRoots.length > 0);

	const automaticSummary = $derived(
		managedRoots.length === 0 ? 'Off.' : 'Off - organized only when you ask.'
	);

	function triggerPhrase(rootId: string): string {
		const assignment = assignmentFor(rootId);
		const parts: string[] = [];
		if (assignment.automatic_acquisitions) parts.push('new downloads');
		if (assignment.automatic_drop_imports) parts.push('imports');
		if (assignment.automatic_scan_discovered) parts.push('scans');
		return listNames(parts);
	}

	const automaticDescription = $derived.by(() => {
		if (managedRoots.length === 1 && automaticRoots.length === 1) {
			return `On - after ${triggerPhrase(managedRoots[0].id)}.`;
		}
		if (automaticRoots.length === managedRoots.length) {
			return `On for all ${managedRoots.length} folders.`;
		}
		return `On for ${listNames(automaticRoots.map((root) => root.label))}.`;
	});

	const unmatchedProfiles = $derived.by(() => {
		const seen: LibraryManagementProfile[] = [];
		for (const root of automaticRoots) {
			const profile = profileForRoot(root.id);
			if (profile && !seen.some((item) => item.id === profile.id)) seen.push(profile);
		}
		return seen;
	});
</script>

{#snippet triggerRows(root: LibraryRootSettings)}
	{@const assignment = assignmentFor(root.id)}
	{@const triggerCount = activeAutomaticTriggerCount(assignment)}
	<div class="flex flex-col items-start gap-2">
		<ToggleRow
			leading
			label="New downloads"
			disabled={assignment.automatic_acquisitions && triggerCount <= 1}
			bind:checked={
				() => assignment.automatic_acquisitions,
				(on) => setTrigger(root.id, 'automatic_acquisitions', on)
			}
		/>
		<ToggleRow
			leading
			label="Import folder and uploads"
			disabled={assignment.automatic_drop_imports && triggerCount <= 1}
			bind:checked={
				() => assignment.automatic_drop_imports,
				(on) => setTrigger(root.id, 'automatic_drop_imports', on)
			}
		/>
		<ToggleRow
			leading
			label="New scanned albums"
			disabled={assignment.automatic_scan_discovered && triggerCount <= 1}
			bind:checked={
				() => assignment.automatic_scan_discovered,
				(on) => setTrigger(root.id, 'automatic_scan_discovered', on)
			}
		/>
		{#if assignment.automatic_scan_discovered}
			<div class="pl-6">
				<ToggleRow
					leading
					label="Include custom editions"
					bind:checked={
						() => assignment.automatic_custom_editions,
						(on) => setTrigger(root.id, 'automatic_custom_editions', on)
					}
				/>
			</div>
		{/if}
		<p class="-mt-1 h-4 text-xs leading-4 text-muted">
			{triggerCount <= 1 ? 'Keep one trigger on.' : ''}
		</p>
	</div>
{/snippet}

{#snippet unmatchedRows()}
	{#each unmatchedProfiles as profile (profile.id)}
		<ToggleRow
			label="Also organize unmatched albums from local tags"
			description={unmatchedProfiles.length > 1 || profile.id !== activeProfileId
				? `Rule set: ${profile.name}`
				: undefined}
			bind:checked={
				() => profile.identity.unmatched_albums === 'local_tags',
				(on) => {
					onClearMessages();
					onSetUnmatchedAlbums(profile.id, on ? 'local_tags' : 'skip');
				}
			}
		/>
	{/each}
{/snippet}

<section id="rules-folders" class="scroll-mt-20 space-y-3" aria-labelledby="rules-folders-heading">
	<h2
		id="rules-folders-heading"
		class="font-mono text-xs font-semibold tracking-wider text-muted uppercase"
	>
		Folders and automatic organizing
	</h2>

	{#if roots.length === 0}
		<p class="text-sm text-muted">
			No library folders yet. Add one in
			<a class="link link-primary" href={settingsHref('library-folders')}>
				Settings &gt; Library
			</a>.
		</p>
	{:else}
		{#each roots as root (root.id)}
			{@const assignment = assignmentFor(root.id)}
			{@const rootSummary = overviewRoots.find((item) => item.root_id === root.id)}
			<Card as="article" variant="bordered" padding="md" aria-labelledby={`rules-root-${root.id}`}>
				<div class="min-w-0">
					<div class="flex flex-wrap items-baseline gap-x-2 gap-y-0.5">
						<h3 id={`rules-root-${root.id}`} class="font-semibold text-title">
							{root.label}
						</h3>
						<span class="min-w-0 max-w-full truncate font-mono text-xs text-muted">
							{root.path}
						</span>
					</div>
					<p class="mt-0.5 text-xs text-muted">
						{#if rootSummary}
							{rootSummary.organized_albums.toLocaleString()} organized ·
							{rootSummary.waiting_clean_albums.toLocaleString()} to go ·
						{/if}
						<a class="link" href={settingsHref('library-folders')}>Folders are set in Settings</a>
					</p>
				</div>

				<div class="mt-3 border-t border-line pt-3">
					<ToggleRow
						label="Let DroppedNeedle organize this folder"
						bind:checked={() => assignment.enabled, (on) => onSetRootManaged(root.id, on)}
					/>
				</div>

				{#if assignment.enabled}
					<LibraryManagementRootPlacement rootId={root.id} rootLabel={root.label} />
				{/if}

				<details class="group mt-3 rounded-field border border-line">
					<summary
						class="flex cursor-pointer list-none items-center justify-between px-3.5 py-2 text-xs font-medium text-muted"
					>
						<span>
							Folder overrides
							<span class="font-normal">
								- Use a different rule set or naming override for {root.label}
							</span>
						</span>
						<ChevronDown
							class="size-3.5 shrink-0 transition-transform group-open:rotate-180"
							aria-hidden="true"
						/>
					</summary>
					<div class="space-y-3 border-t border-line p-3.5">
						<SelectField
							label={`Rule set for ${root.label}`}
							options={[
								{
									value: '',
									label: `Use default (${defaultProfileName})`
								},
								...draft.profiles.map((profile) => ({
									value: profile.id,
									label: profile.name
								}))
							]}
							bind:value={
								() => assignment.profile_id ?? '',
								(id) =>
									onUpdateAssignment(root.id, (value) => ({
										...value,
										profile_id: id || null
									}))
							}
						/>

						<ToggleRow
							label="Override rule set options for this folder"
							description="Untouched controls continue inheriting the folder's rule set."
							bind:checked={
								() => assignment.overrides !== null,
								(on) =>
									onUpdateAssignment(root.id, (value) => ({
										...value,
										overrides: on ? emptyOverrides() : null
									}))
							}
						/>

						{#if assignment.overrides}
							{@const overrides = assignment.overrides}
							<div class="grid gap-3 pt-1 sm:grid-cols-2 lg:grid-cols-3">
								{#each booleanOverrides as control (control.key)}
									<SelectField
										label={control.label}
										options={overrideChoices}
										bind:value={
											() =>
												overrides[control.key] === null
													? ''
													: (String(overrides[control.key]) as 'true' | 'false'),
											(choice) =>
												onUpdateOverrides(root.id, {
													[control.key]: nullableBoolean(choice)
												})
										}
									/>
								{/each}
								<SelectField
									label="Naming script override"
									options={[
										{ value: '', label: 'Inherit rule set' },
										...draft.naming_scripts.map((script) => ({
											value: script.id,
											label: script.name
										}))
									]}
									bind:value={
										() => overrides.naming_script_id ?? '',
										(id) =>
											onUpdateOverrides(root.id, {
												naming_script_id: id || null
											})
									}
								/>
								<SelectField
									label="Multi-disc naming"
									options={[
										{ value: 'inherit', label: 'Inherit rule set' },
										{ value: 'standard', label: 'Use single-disc script' },
										{ value: 'script', label: 'Use selected script' }
									]}
									bind:value={
										() => overrides.multi_disc_naming_mode,
										(next) => setRootMultiDiscMode(root.id, next)
									}
								/>
								{#if overrides.multi_disc_naming_mode === 'script'}
									<SelectField
										label="Multi-disc script override"
										options={draft.naming_scripts.map((script) => ({
											value: script.id,
											label: script.name
										}))}
										bind:value={
											() => overrides.multi_disc_naming_script_id ?? '',
											(id) =>
												onUpdateOverrides(root.id, {
													multi_disc_naming_script_id: id || null
												})
										}
									/>
								{/if}
							</div>
						{/if}
					</div>
				</details>
			</Card>
		{/each}
	{/if}

	<div id="rules-automatic" class="scroll-mt-20">
		<ToggleSection
			title="Automatic organizing"
			summary={automaticSummary}
			description={automaticDescription}
			disabled={managedRoots.length === 0}
			disabledReason={roots.length > 0
				? 'Turn on a folder above first.'
				: 'Add a library folder in Settings first.'}
			bind:checked={
				() => automaticOn,
				(on) =>
					onSetAutomaticForRoots(
						managedRoots.map((r) => r.id),
						on
					)
			}
		>
			{#snippet status()}
				{#if managedRoots.length > 1 && automaticRoots.length > 0 && automaticRoots.length < managedRoots.length}
					<StatusChip size="xs">
						{automaticRoots.length} of {managedRoots.length} folders
					</StatusChip>
				{/if}
			{/snippet}

			{#if managedRoots.length === 1}
				{@render triggerRows(managedRoots[0])}
			{:else}
				{#each managedRoots as root (root.id)}
					{@const folderAutomatic = writesAutomatically(assignmentFor(root.id))}
					<div class="rounded-field border border-line">
						<div class="px-3.5 py-2.5">
							<ToggleRow
								label={root.label}
								description={root.path}
								disabled={folderAutomatic && automaticRoots.length === 1}
								bind:checked={() => folderAutomatic, (on) => onSetRootAutomatic(root.id, on)}
							/>
						</div>
						{#if folderAutomatic}
							<div class="border-t border-line px-3.5 py-3">
								{@render triggerRows(root)}
							</div>
						{/if}
					</div>
				{/each}
				<p class="-mt-2 h-4 text-xs leading-4 text-muted">
					{automaticRoots.length === 1 ? 'Keep one on, or turn automatic organizing off.' : ''}
				</p>
			{/if}
			{#if unmatchedProfiles.length > 0}
				<div class="space-y-2.5 border-t border-line pt-3">
					{@render unmatchedRows()}
				</div>
			{/if}

			{#if handsOffRoots.length > 0}
				<p class="text-xs text-muted">
					Left alone: {listNames(handsOffRoots.map((root) => root.label))}
				</p>
			{/if}
		</ToggleSection>
		{#if importLines.length > 0}
			<div class="mt-2 space-y-0.5 text-xs text-muted">
				{#each importLines as line (line.id)}
					<p>{line.who}: {line.text}</p>
				{/each}
				<a class="link link-primary" href={settingsHref('on-import')}>Import switches</a>
			</div>
		{/if}
	</div>
</section>
