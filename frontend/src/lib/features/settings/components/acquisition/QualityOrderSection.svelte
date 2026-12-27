<script lang="ts">
	import {
		ChevronDown,
		ChevronUp,
		Disc3,
		GripVertical,
		Music2,
		Pencil,
		Trash2,
		X
	} from 'lucide-svelte';

	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import NumberField from '$lib/ui/NumberField.svelte';
	import RadioCards from '$lib/ui/RadioCards.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';

	import {
		FLAC_OPTIONS,
		MP3_OPTIONS,
		PRESETS,
		PRESET_KEYS,
		moveRecipeEntry,
		presetMatches,
		recipeEntryLabel,
		recipeEntrySummary,
		recipeFingerprint,
		recipeProblem,
		recipeSummary,
		recipeWithIds,
		standardEntryDuplicate,
		standardRecipeEntry,
		validateRecipeEntry,
		type PresetKey,
		type QualityRecipeEntry,
		type QualityRecipeQuality,
		type RecipeDraftEntry,
		type RecipeMigrationStatus
	} from './qualityRecipeModel';

	type FlacQuality = 'cd' | '24_48' | '24_96' | '24_192' | 'hi_res' | 'custom';
	type Mp3Quality = 'below_192' | '192_255' | '256_319' | '320_plus' | 'custom';

	const FORMAT_ICONS = { flac: Disc3, mp3: Music2 } as const;
	const FORMAT_CHOICES: { value: 'flac' | 'mp3'; label: string }[] = [
		{ value: 'flac', label: 'FLAC' },
		{ value: 'mp3', label: 'MP3' }
	];

	interface Props {
		qualityRecipe: RecipeDraftEntry[];
		baseline?: string | null;
		baselineRecipe?: readonly QualityRecipeEntry[];
		migrationStatus?: RecipeMigrationStatus | null;
		migrationMessage?: string | null;
		saving?: boolean;
		/** Why the server refused the order, if it did. */
		refused?: string | null;
	}

	let {
		qualityRecipe = $bindable(),
		baseline = null,
		baselineRecipe = [],
		migrationStatus = null,
		migrationMessage = null,
		saving = false,
		refused = null
	}: Props = $props();

	let addFormat = $state<'flac' | 'mp3'>('flac');
	let flacQuality = $state<FlacQuality>('cd');
	let mp3Quality = $state<Mp3Quality>('320_plus');
	let customFlacBitDepth = $state<number | null>(null);
	let customFlacSampleRate = $state<number | null>(null);
	let customMp3Min = $state<number | null>(null);
	let customMp3Max = $state<number | null>(null);
	let editingId = $state<string | null>(null);
	let pendingPresetKey = $state<PresetKey | null>(null);
	let presetConfirmOpen = $state(false);
	let dragId = $state<string | null>(null);
	let focusId = $state<string | null>(null);
	let recipeSequence = $state(0);
	// The custom-step form; editing a step opens it.
	let addOpen = $state(false);

	const currentFingerprint = $derived(recipeFingerprint(qualityRecipe));
	const dirty = $derived(baseline !== null && currentFingerprint !== baseline);
	const selectedPreset = $derived(
		PRESET_KEYS.find((key) => presetMatches(qualityRecipe, PRESETS[key]))
	);
	const savedPreset = $derived.by(() => {
		if (baseline === null) return undefined;
		return PRESET_KEYS.find(
			(key) => recipeFingerprint(baselineRecipe) === recipeFingerprint(PRESETS[key].recipe)
		);
	});
	const pendingPresetLabel = $derived(pendingPresetKey ? PRESETS[pendingPresetKey].label : '');
	const summary = $derived(recipeSummary(qualityRecipe));
	const migrationAlert = $derived(migrationStatus === 'invalid');
	const problem = $derived(recipeProblem(qualityRecipe));
	const flacCandidate = $derived.by((): QualityRecipeEntry => {
		if (flacQuality === 'custom') {
			return {
				format: 'flac',
				quality: 'custom',
				bit_depth: customFlacBitDepth ?? Number.NaN,
				sample_rate_hz: customFlacSampleRate ?? Number.NaN
			};
		}
		return standardRecipeEntry('flac', flacQuality);
	});
	const mp3Candidate = $derived.by((): QualityRecipeEntry => {
		if (mp3Quality === 'custom') {
			return {
				format: 'mp3',
				quality: 'custom',
				min_bitrate_kbps: customMp3Min ?? Number.NaN,
				max_bitrate_kbps: customMp3Max ?? Number.NaN
			};
		}
		return standardRecipeEntry('mp3', mp3Quality);
	});
	const flacFormError = $derived(
		validateRecipeEntry(flacCandidate, qualityRecipe, editingId ?? undefined)
	);
	const mp3FormError = $derived(
		validateRecipeEntry(mp3Candidate, qualityRecipe, editingId ?? undefined)
	);
	const activeError = $derived(addFormat === 'flac' ? flacFormError : mp3FormError);
	const isUpdatingActive = $derived(editingId !== null);

	const flacOptions = $derived([
		...FLAC_OPTIONS.map((option) => {
			const position = duplicatePosition('flac', option.quality);
			return {
				value: option.quality as FlacQuality,
				label: option.label,
				description: position ? `Already at position ${position}` : option.detail
			};
		}),
		{
			value: 'custom' as const,
			label: 'Custom',
			description: 'Exact bit depth and sample rate'
		}
	]);

	const mp3Options = $derived([
		...MP3_OPTIONS.map((option) => {
			const position = duplicatePosition('mp3', option.quality);
			return {
				value: option.quality as Mp3Quality,
				label: `${option.label} kbps`,
				description: position ? `Already at position ${position}` : option.detail
			};
		}),
		{
			value: 'custom' as const,
			label: 'Custom',
			description: 'Inclusive minimum and maximum'
		}
	]);

	$effect(() => {
		const id = focusId;
		if (!id) return;
		queueMicrotask(() => {
			document.querySelector<HTMLButtonElement>(`[data-recipe-handle="${id}"]`)?.focus();
			focusId = null;
		});
	});

	function requestPreset(key: PresetKey) {
		if (!dirty && !migrationAlert) {
			applyPreset(key);
			return;
		}
		pendingPresetKey = key;
		presetConfirmOpen = true;
	}

	function applyPreset(key: PresetKey) {
		const preset = PRESETS[key];
		qualityRecipe = recipeWithIds(preset.recipe);
		editingId = null;
		resetForm();
	}

	function confirmPreset() {
		if (pendingPresetKey) applyPreset(pendingPresetKey);
		pendingPresetKey = null;
	}

	function resetForm() {
		flacQuality = 'cd';
		mp3Quality = '320_plus';
		customFlacBitDepth = null;
		customFlacSampleRate = null;
		customMp3Min = null;
		customMp3Max = null;
	}

	function beginEdit(entry: RecipeDraftEntry) {
		editingId = entry.id;
		addFormat = entry.format;
		addOpen = true;
		if (entry.format === 'flac') {
			flacQuality = entry.quality as FlacQuality;
			if (entry.quality === 'custom') {
				customFlacBitDepth = entry.bit_depth ?? null;
				customFlacSampleRate = entry.sample_rate_hz ?? null;
			}
		} else {
			mp3Quality = entry.quality as Mp3Quality;
			if (entry.quality === 'custom') {
				customMp3Min = entry.min_bitrate_kbps ?? null;
				customMp3Max = entry.max_bitrate_kbps ?? null;
			}
		}
		focusId = entry.id;
	}

	function cancelEdit() {
		editingId = null;
		resetForm();
	}

	function allocateId() {
		let candidate = '';
		do {
			recipeSequence += 1;
			candidate = `recipe-${recipeSequence}`;
		} while (qualityRecipe.some((entry) => entry.id === candidate));
		return candidate;
	}

	function saveEntry(format: 'flac' | 'mp3') {
		const candidate = format === 'flac' ? flacCandidate : mp3Candidate;
		const error = format === 'flac' ? flacFormError : mp3FormError;
		const shouldUpdate = editingId !== null;
		if (error || saving) return;
		if (shouldUpdate) {
			const id = editingId;
			qualityRecipe = qualityRecipe.map((entry) =>
				entry.id === id ? { ...candidate, id } : entry
			);
			editingId = null;
			resetForm();
			focusId = id;
			return;
		}
		const id = allocateId();
		qualityRecipe = [...qualityRecipe, { ...candidate, id }];
		resetForm();
		focusId = id;
	}

	function move(index: number, delta: -1 | 1) {
		const target = index + delta;
		if (target < 0 || target >= qualityRecipe.length || saving) return;
		const id = qualityRecipe[index].id;
		qualityRecipe = moveRecipeEntry(qualityRecipe, index, target);
		focusId = id;
	}

	function onDrop(targetIndex: number) {
		if (!dragId || saving) return;
		const sourceIndex = qualityRecipe.findIndex((entry) => entry.id === dragId);
		if (sourceIndex < 0 || sourceIndex === targetIndex) {
			dragId = null;
			return;
		}
		qualityRecipe = moveRecipeEntry(qualityRecipe, sourceIndex, targetIndex);
		focusId = dragId;
		dragId = null;
	}

	function remove(index: number) {
		if (qualityRecipe.length <= 1 || saving) return;
		const removedId = qualityRecipe[index]?.id;
		const next = qualityRecipe.filter((_, candidateIndex) => candidateIndex !== index);
		qualityRecipe = next;
		if (editingId === removedId) {
			editingId = null;
		}
		const focusEntry = next[Math.min(index, next.length - 1)];
		if (focusEntry) focusId = focusEntry.id;
	}

	function duplicatePosition(
		format: QualityRecipeEntry['format'],
		quality: QualityRecipeQuality
	): number | null {
		const duplicate = standardEntryDuplicate(
			{ format, quality },
			qualityRecipe,
			editingId ?? undefined
		);
		if (!duplicate) return null;
		return qualityRecipe.indexOf(duplicate) + 1;
	}

	function addHelpText(format: 'flac' | 'mp3', error: string | null): string {
		if (error) return error;
		return format === 'flac'
			? 'Adds this FLAC detail at the end.'
			: 'Adds this MP3 range at the end.';
	}
</script>

<div class="flex min-w-0 flex-col gap-5" data-motion="quality-recipe">
	<p class="sr-only" role="status" aria-live="polite">{summary}</p>

	{#if migrationAlert}
		<Card variant="note" tone="warning" padding="sm">
			<div class="text-sm" role="alert">
				<p class="font-semibold">Review your saved quality order</p>
				<p class="mt-1">
					{migrationMessage || 'It stays as it is until you pick a preset to replace it.'}
				</p>
			</div>
		</Card>
	{/if}

	<fieldset class="fieldset min-w-0">
		<legend class="fieldset-legend">Presets</legend>
		<div class="grid gap-2.5 sm:grid-cols-2" role="group" aria-label="Quality presets">
			{#each PRESET_KEYS as key (key)}
				{@const preset = PRESETS[key]}
				<Button
					variant="outline"
					active={selectedPreset === key}
					aria-pressed={selectedPreset === key}
					class="h-auto min-h-16 items-start justify-between gap-3 px-3.5 py-2.5 text-start font-normal"
					data-preset={key}
					aria-label={`Apply ${preset.label} preset`}
					onclick={() => requestPreset(key)}
				>
					<span class="min-w-0">
						<span class="block font-medium text-base-content">{preset.label}</span>
						<span class="mt-0.5 block text-xs leading-4 text-muted">
							{preset.descriptor}
						</span>
					</span>
					<span class="flex shrink-0 flex-col items-end gap-1">
						{#if savedPreset === key}
							<StatusChip size="xs" tone="action">Current</StatusChip>
						{:else if selectedPreset === key}
							<StatusChip size="xs" tone="neutral">Selected</StatusChip>
						{/if}
					</span>
				</Button>
			{/each}
		</div>
	</fieldset>

	<section class="border-t border-line pt-4" aria-label="Quality order">
		<div class="mb-3 flex flex-wrap items-end justify-between gap-2">
			<div>
				<h4 class="font-semibold">Try in this order</h4>
				<p class="text-sm text-muted">
					Soulseek prefers earlier entries when copies are equally complete. Anything not listed
					here is only downloaded if you pick it.
				</p>
			</div>
			<span class="font-mono text-xs uppercase tracking-[0.12em] text-muted">
				First to last resort
			</span>
		</div>

		{#if qualityRecipe.length}
			<ol
				class="divide-y divide-line rounded-box border border-line bg-base-100"
				aria-label="Quality order entries"
			>
				{#each qualityRecipe as entry, index (entry.id)}
					{@const Icon = FORMAT_ICONS[entry.format]}
					<li
						class="quality-recipe-row min-w-0 px-3 py-2.5 transition-[transform,opacity] duration-150 ease-out motion-reduce:transition-none"
						data-recipe-id={entry.id}
						role="listitem"
						ondragover={(event) => event.preventDefault()}
						ondrop={() => onDrop(index)}
					>
						<div class="flex min-w-0 flex-wrap items-center gap-2.5">
							<span
								class="w-6 shrink-0 text-right font-mono text-xs font-semibold tabular-nums text-muted"
								aria-hidden="true"
							>
								{index + 1}.
							</span>
							<IconButton
								label={`Drag to reorder ${recipeEntrySummary(entry)}`}
								icon={GripVertical}
								shape="square"
								class="cursor-grab active:cursor-grabbing"
								data-recipe-handle={entry.id}
								draggable="true"
								ondragstart={() => (dragId = entry.id)}
								ondragend={() => (dragId = null)}
								onkeydown={(event) => {
									if (event.key === 'ArrowUp') {
										event.preventDefault();
										move(index, -1);
									} else if (event.key === 'ArrowDown') {
										event.preventDefault();
										move(index, 1);
									}
								}}
							/>
							<span
								class="grid size-8 shrink-0 place-items-center rounded-lg bg-base-200 text-muted"
								aria-hidden="true"
							>
								<Icon class="size-4" />
							</span>
							<div class="min-w-0 flex-1 basis-40">
								<div class="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-0.5">
									<span
										class="font-mono text-xs font-semibold uppercase tracking-[0.1em] text-muted"
									>
										{entry.format}
									</span>
									<span class="break-words text-sm font-medium">{recipeEntryLabel(entry)}</span>
								</div>
								{#if entry.format === 'mp3' && entry.quality === 'custom'}
									<p class="text-xs text-muted">Inclusive range</p>
								{:else if entry.format === 'flac' && entry.quality === 'custom'}
									<p class="text-xs text-muted">Exact detail match</p>
								{/if}
							</div>
							<div class="flex shrink-0 flex-wrap items-center gap-1">
								<IconButton
									label={`Move ${recipeEntrySummary(entry)} up`}
									icon={ChevronUp}
									size="sm"
									shape="square"
									disabled={saving || index === 0}
									onclick={() => move(index, -1)}
								/>
								<IconButton
									label={`Move ${recipeEntrySummary(entry)} down`}
									icon={ChevronDown}
									size="sm"
									shape="square"
									disabled={saving || index === qualityRecipe.length - 1}
									onclick={() => move(index, 1)}
								/>
								<Button
									variant="ghost"
									size="sm"
									icon={Pencil}
									aria-label={`Edit ${recipeEntrySummary(entry)}`}
									disabled={saving}
									onclick={() => beginEdit(entry)}
								>
									<span class="hidden sm:inline">Edit</span>
								</Button>
								<IconButton
									label={`Remove ${recipeEntrySummary(entry)}`}
									icon={Trash2}
									variant="danger-ghost"
									size="sm"
									shape="square"
									disabled={saving || qualityRecipe.length === 1}
									onclick={() => remove(index)}
								/>
							</div>
						</div>
					</li>
				{/each}
			</ol>
		{:else}
			<div
				class="rounded-box border border-dashed border-warning bg-base-100 p-4 text-sm text-muted"
			>
				No valid entries yet. Choose a preset or add at least one format below.
			</div>
		{/if}
	</section>

	<details class="dn-set-details" bind:open={addOpen}>
		<summary>{editingId ? 'Edit a step' : 'Add a custom step'}</summary>
		<div class="flex min-w-0 flex-col gap-4 pt-2">
			<div class="flex flex-wrap items-center justify-between gap-2">
				<SegmentedChoice
					label="Step format"
					size="sm"
					options={FORMAT_CHOICES}
					bind:value={addFormat}
				/>
				{#if editingId}
					<Button variant="ghost" size="sm" icon={X} onclick={cancelEdit}>Cancel edit</Button>
				{/if}
			</div>

			{#if addFormat === 'flac'}
				<RadioCards
					label="FLAC quality"
					class="sm:grid-cols-2"
					options={flacOptions}
					bind:value={flacQuality}
				/>
				{#if flacQuality === 'custom'}
					<div class="grid min-w-0 gap-3 sm:grid-cols-2">
						<NumberField
							label="Bit depth"
							size="sm"
							nullable
							min={1}
							max={64}
							step={1}
							placeholder="1-64"
							bind:value={customFlacBitDepth}
						/>
						<NumberField
							label="Sample rate (Hz)"
							size="sm"
							nullable
							min={8000}
							max={768000}
							step={1}
							placeholder="8000-768000"
							bind:value={customFlacSampleRate}
						/>
					</div>
				{/if}
			{:else}
				<RadioCards
					label="MP3 quality"
					class="sm:grid-cols-2"
					options={mp3Options}
					bind:value={mp3Quality}
				/>
				{#if mp3Quality === 'custom'}
					<div class="grid min-w-0 gap-3 sm:grid-cols-2">
						<NumberField
							label="Minimum (kbps)"
							size="sm"
							nullable
							min={16}
							max={2048}
							step={1}
							placeholder="16-2048"
							bind:value={customMp3Min}
						/>
						<NumberField
							label="Maximum (kbps)"
							size="sm"
							nullable
							min={16}
							max={2048}
							step={1}
							placeholder="16-2048"
							bind:value={customMp3Max}
						/>
					</div>
				{/if}
			{/if}

			<div class="flex flex-wrap items-center justify-between gap-2 border-t border-line pt-3">
				<p
					class="text-xs leading-4 {activeError ? 'text-error' : 'text-muted'}"
					role={activeError ? 'alert' : undefined}
				>
					{#if activeError}
						{activeError}
					{:else if editingId}
						The step keeps its place in the order.
					{:else}
						{addHelpText(addFormat, null)}
					{/if}
				</p>
				<Button
					variant="outline"
					size="sm"
					disabled={saving || activeError !== null}
					aria-label={isUpdatingActive
						? `Update ${addFormat.toUpperCase()} step`
						: `Add ${addFormat.toUpperCase()} step`}
					onclick={() => saveEntry(addFormat)}
				>
					{isUpdatingActive ? 'Update step' : 'Add step'}
				</Button>
			</div>
		</div>
	</details>
	{#if problem || refused}
		<p class="text-sm text-error" role="alert">{problem ?? refused}</p>
	{/if}

	<ConfirmDialog
		bind:open={presetConfirmOpen}
		title="Replace this quality order?"
		confirmLabel="Apply preset"
		onconfirm={confirmPreset}
	>
		<p class="text-sm text-muted">
			You have unsaved quality order changes. Applying <strong>{pendingPresetLabel}</strong> replaces
			the current order and quality entries.
		</p>
	</ConfirmDialog>
</div>
