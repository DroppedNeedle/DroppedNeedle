<script lang="ts">
	import { goto } from '$app/navigation';
	import { Check, ChevronDown, ListPlus, RotateCcw, ShieldAlert } from 'lucide-svelte';

	import MixedUndoSheet from '$lib/features/library-management/components/MixedUndoSheet.svelte';
	import {
		createLibraryManagementTagEditMutation,
		createUndoLibraryManagementOperationMutation
	} from '$lib/features/library-management/queries/LibraryManagementMutations.svelte';
	import { rememberLibraryManagementPreviewToken } from '$lib/features/library-management/queries/LibraryManagementPreviewTokens';
	import {
		fetchLibraryManagementOperation,
		getLibraryManagementTagEditorQuery
	} from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import type {
		LibraryManagementTagEditMode,
		LibraryManagementTagEditValue,
		LibraryManagementTagEditorField,
		LibraryManagementUndoBlockedBundle,
		LibraryManagementUndoCleanBundle
	} from '$lib/features/library-management/queries/types';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import type { TrackView } from '$lib/features/library/queries/types';
	import { withBasePath } from '$lib/utils/basePath';
	import { createUuid } from '$lib/utils/uuid';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import Input from '$lib/ui/Input.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import TextAreaField from '$lib/ui/TextAreaField.svelte';

	const BOOLEAN_OPTIONS = [
		{ value: '', label: 'Not set' },
		{ value: 'true', label: 'Yes' },
		{ value: 'false', label: 'No' }
	];

	interface Props {
		track: TrackView;
		open: boolean;
		/** Real local track count for the owning album when known by the caller. */
		albumTrackCount?: number | null;
	}

	let { track, open = $bindable(false), albumTrackCount = null }: Props = $props();
	let mode = $state<LibraryManagementTagEditMode>('save_override');
	let drafts = $state<Record<string, string>>({});
	let originals = $state<Record<string, string>>({});
	let resetFields = $state<string[]>([]);
	let advancedSearch = $state('');
	let seededTrackRevision: number | null = null;
	let localError = $state('');
	let confirmDiscardOpen = $state(false);
	let diffSlipOpen = $state(false);

	let mixedUndoOpen = $state(false);
	let mixedUndoTarget = $state<{ jobId: string; revision: number } | null>(null);
	let mixedBlocked = $state.raw<LibraryManagementUndoBlockedBundle[]>([]);
	let mixedClean = $state.raw<LibraryManagementUndoCleanBundle[]>([]);

	const contextQuery = getLibraryManagementTagEditorQuery(
		() => authStore.user?.id,
		() => track.id,
		() => open && authStore.isAdmin
	);
	const saveEdit = createLibraryManagementTagEditMutation();
	const undoOperation = createUndoLibraryManagementOperationMutation();
	const context = $derived(contextQuery.data);
	const pending = $derived(saveEdit.isPending);
	const canEdit = $derived(Boolean(context && (context.accepted_identity || context.local_tags)));
	const canResetCanonical = $derived(Boolean(context?.accepted_identity));
	const commonNames = new Set([
		'title',
		'artist',
		'album',
		'album_artist',
		'date',
		'genre',
		'track_number',
		'total_tracks',
		'disc_number',
		'total_discs'
	]);
	const commonFields = $derived(
		context?.fields.filter((field) => commonNames.has(field.field_name)) ?? []
	);
	const advancedFields = $derived(
		(context?.fields ?? []).filter(
			(field) =>
				!commonNames.has(field.field_name) &&
				(!advancedSearch.trim() ||
					fieldLabel(field.field_name).toLowerCase().includes(advancedSearch.trim().toLowerCase()))
		)
	);
	const overriddenFields = $derived(context?.fields.filter((field) => field.override_id) ?? []);
	const changedFields = $derived(
		(context?.fields ?? []).filter(
			(field) => drafts[field.field_name] !== originals[field.field_name]
		)
	);
	const albumExpansion = $derived(
		mode === 'reset_canonical'
			? overriddenFields.some(
					(field) => field.scope === 'album' && resetFields.includes(field.field_name)
				)
			: changedFields.some((field) => field.scope === 'album')
	);
	const selectionCount = $derived(
		mode === 'reset_canonical' ? resetFields.length : changedFields.length
	);
	const hasChanges = $derived(changedFields.length > 0 || resetFields.length > 0);
	const affectedTrackCount = $derived.by((): number | null => {
		if (selectionCount === 0) return null;
		if (!albumExpansion) return 1;
		return typeof albumTrackCount === 'number' && albumTrackCount > 0 ? albumTrackCount : null;
	});

	interface TagDiffEntry {
		fieldName: string;
		label: string;
		before: string;
		after: string;
	}

	function formatDiffValue(raw: string | undefined, cardinality: string): string {
		if (!raw) return '(empty)';
		if (cardinality === 'ordered_strings') {
			const parts = raw
				.split('\n')
				.map((value) => value.trim())
				.filter(Boolean);
			return parts.length > 0 ? parts.join(', ') : '(empty)';
		}
		const trimmed = raw.trim();
		if (!trimmed) return '(empty)';
		if (cardinality === 'boolean') return trimmed === 'true' ? 'Yes' : 'No';
		return trimmed;
	}

	const activeDiffEntries = $derived.by((): TagDiffEntry[] => {
		if (!context) return [];
		if (mode === 'reset_canonical') {
			return context.fields
				.filter((field) => resetFields.includes(field.field_name))
				.map((field) => ({
					fieldName: field.field_name,
					label: fieldLabel(field.field_name),
					before: formatDiffValue(originals[field.field_name], field.cardinality),
					after: 'MusicBrainz value'
				}));
		}
		return changedFields.map((field) => ({
			fieldName: field.field_name,
			label: fieldLabel(field.field_name),
			before: formatDiffValue(originals[field.field_name], field.cardinality),
			after: formatDiffValue(drafts[field.field_name], field.cardinality)
		}));
	});

	const diffSummaryLabel = $derived.by((): string => {
		const count = activeDiffEntries.length;
		if (count === 0) return '';
		const actionPart =
			mode === 'reset_canonical'
				? `${count} ${count === 1 ? 'override' : 'overrides'} reset`
				: `${count} ${count === 1 ? 'tag' : 'tags'} changed`;
		if (!albumExpansion) return `${actionPart} on 1 track`;
		if (affectedTrackCount !== null) {
			return `${actionPart} on ${affectedTrackCount.toLocaleString()} ${affectedTrackCount === 1 ? 'file' : 'files'}`;
		}
		return `${actionPart} across this album`;
	});

	function requestClose() {
		if (pending) return;
		if (hasChanges) {
			confirmDiscardOpen = true;
			return;
		}
		open = false;
	}

	function discardAndClose() {
		confirmDiscardOpen = false;
		drafts = { ...originals };
		resetFields = [];
		mode = 'save_override';
		advancedSearch = '';
		localError = '';
		diffSlipOpen = false;
		open = false;
	}

	$effect(() => {
		if (!context || context.track_revision === seededTrackRevision) return;
		const next = Object.fromEntries(
			context.fields.map((field) => [field.field_name, formatValue(field)])
		);
		drafts = { ...next };
		originals = next;
		resetFields = [];
		mode = 'save_override';
		localError = '';
		diffSlipOpen = false;
		seededTrackRevision = context.track_revision;
	});

	function fieldLabel(name: string): string {
		return name
			.split('_')
			.map((part) => (part === 'id' ? 'ID' : part.charAt(0).toUpperCase() + part.slice(1)))
			.join(' ')
			.replace('Musicbrainz', 'MusicBrainz')
			.replace('Isrc', 'ISRC')
			.replace('Asin', 'ASIN');
	}

	function fieldHint(field: LibraryManagementTagEditorField): string | null {
		const isAlbum = field.scope === 'album';
		const isMulti = field.cardinality === 'ordered_strings';
		if (isAlbum && isMulti) return 'Applies to all tracks · One per line';
		if (isAlbum) return 'Applies to all tracks on this album';
		if (isMulti) return 'One per line';
		return null;
	}

	function formatValue(field: LibraryManagementTagEditorField): string {
		if (Array.isArray(field.current_value)) return field.current_value.join('\n');
		if (field.current_value === null) return '';
		return String(field.current_value);
	}

	function parsedValue(field: LibraryManagementTagEditorField): LibraryManagementTagEditValue {
		const raw = drafts[field.field_name] ?? '';
		if (field.cardinality === 'ordered_strings') {
			return raw
				.split('\n')
				.map((value) => value.trim())
				.filter(Boolean);
		}
		if (!raw.trim()) return null;
		if (field.cardinality === 'integer') return Number(raw);
		if (field.cardinality === 'boolean') return raw === 'true';
		return raw.trim();
	}

	function chooseMode(value: LibraryManagementTagEditMode) {
		mode = value;
		localError = '';
	}

	function toggleReset(fieldName: string) {
		resetFields = resetFields.includes(fieldName)
			? resetFields.filter((value) => value !== fieldName)
			: [...resetFields, fieldName];
	}

	async function waitForCompletedTagEdit(jobId: string) {
		const deadline = Date.now() + 15_000;
		let detail = await fetchLibraryManagementOperation(jobId);
		while (['queued', 'running'].includes(detail.state) && Date.now() < deadline) {
			await new Promise((resolve) => setTimeout(resolve, 400));
			detail = await fetchLibraryManagementOperation(jobId);
		}
		return detail;
	}

	async function undoTagEdit(jobId: string): Promise<void> {
		try {
			const live = await waitForCompletedTagEdit(jobId);
			if (['queued', 'running'].includes(live.state)) {
				toastStore.show({
					message: 'Tag edit is still finishing. You can undo it from Activity once it completes.',
					type: 'info'
				});
				return;
			}
			if (live.succeeded_count <= 0) {
				toastStore.show({ message: 'No file changes to undo.', type: 'info' });
				return;
			}
			const undoResult = await undoOperation.mutateAsync({
				jobId,
				request: {
					expected_operation_row_revision: live.operation_row_revision,
					idempotency_key: createUuid(),
					mode: 'direct'
				}
			});
			if (undoResult.status === 'needs_review') {
				mixedUndoTarget = { jobId, revision: live.operation_row_revision };
				mixedBlocked = undoResult.blocked_bundles;
				mixedClean = undoResult.clean_bundles;
				mixedUndoOpen = true;
			} else if (undoResult.status === 'preview') {
				rememberLibraryManagementPreviewToken(undoResult.job_id, undoResult.preview_token);
				await goto(
					withBasePath(`/library/management/previews/${encodeURIComponent(undoResult.job_id)}`)
				);
			}
		} catch (error) {
			toastStore.fromError(error, 'Could not undo tag changes.');
		}
	}

	async function confirmMixedUndo(cleanOrdinals: number[]): Promise<void> {
		if (!mixedUndoTarget || !cleanOrdinals.length) return;
		try {
			await undoOperation.mutateAsync({
				jobId: mixedUndoTarget.jobId,
				request: {
					expected_operation_row_revision: mixedUndoTarget.revision,
					idempotency_key: createUuid(),
					mode: 'direct',
					bundle_ordinals: cleanOrdinals
				}
			});
			mixedUndoOpen = false;
			mixedUndoTarget = null;
		} catch (error) {
			toastStore.fromError(error, 'Could not undo tag changes.');
		}
	}

	async function save() {
		if (!context || !canEdit) return;
		const selected =
			mode === 'reset_canonical'
				? context.fields.filter((field) => resetFields.includes(field.field_name))
				: changedFields;
		if (!selected.length) {
			localError =
				mode === 'reset_canonical'
					? 'Select at least one local override to reset.'
					: 'Change at least one field before saving.';
			return;
		}
		localError = '';
		try {
			const result = await saveEdit.mutateAsync({
				local_track_id: context.local_track_id,
				mode,
				expected_settings_revision: context.settings_revision,
				expected_policy_revision: context.policy_revision,
				fields: selected.map((field) => ({
					field_name: field.field_name,
					...(mode === 'reset_canonical' ? {} : { value: parsedValue(field) })
				})),
				apply_immediately: true,
				idempotency_key: createUuid()
			});
			open = false;
			const savedJobId = result.job_id;
			toastStore.show({
				message: `Saving ${selected.length} tag ${selected.length === 1 ? 'change' : 'changes'}.`,
				type: 'success',
				duration: 8000,
				action: savedJobId
					? {
							label: 'Undo',
							run: () => void undoTagEdit(savedJobId)
						}
					: undefined
			});
		} catch (error) {
			localError = error instanceof Error ? error.message : 'Could not save tag changes.';
		}
	}
</script>

<Modal
	bind:open
	size="sheet"
	title="Edit tags for {track.title}"
	description="Changes write to the audio file. You can undo them from Activity."
	focusTitle
	dismissible={!pending}
	onrequestclose={requestClose}
>
	<div class="p-4 md:h-full md:overflow-y-auto md:p-6">
		<QueryBoundary query={contextQuery} what="the file's current metadata">
			{#snippet loading()}
				<div class="grid gap-3">
					<div class="skeleton h-20 w-full"></div>
					<div class="skeleton h-72 w-full"></div>
				</div>
			{/snippet}
			{#snippet children(loadedContext)}
				{#if !canEdit}
					<div class="alert alert-warning mb-4">
						<ShieldAlert class="h-5 w-5" aria-hidden="true" />
						<span>
							Tags cannot be edited for this file right now ({loadedContext.identity_reason
								?.replaceAll('_', ' ')
								.toLowerCase() ?? 'unavailable'}).
						</span>
					</div>
				{:else if loadedContext.local_tags && !loadedContext.accepted_identity}
					<div class="alert alert-info mb-4 text-sm">
						<span>
							Editing this file's local tags directly. Match the album to a MusicBrainz edition if
							you want MusicBrainz values later.
						</span>
					</div>
				{/if}

				<section aria-labelledby="tag-save-behavior">
					<h3
						id="tag-save-behavior"
						class="font-mono text-xs font-semibold tracking-wider text-muted uppercase"
					>
						Choose future behavior
					</h3>
					<div
						class="management-tag-modes mt-2"
						class:management-tag-modes--two={!canResetCanonical}
					>
						<button
							type="button"
							class:active={mode === 'save_override'}
							aria-pressed={mode === 'save_override'}
							onclick={() => chooseMode('save_override')}
						>
							<Check class="h-4 w-4" aria-hidden="true" />
							<span>
								<strong>Save as local override</strong><small>
									Recommended. Future management preserves your value.
								</small>
							</span>
						</button>
						<button
							type="button"
							class:active={mode === 'write_once'}
							aria-pressed={mode === 'write_once'}
							onclick={() => chooseMode('write_once')}
						>
							<ListPlus class="h-4 w-4" aria-hidden="true" />
							<span>
								<strong>Write once</strong><small>
									A later organize run may replace this value.
								</small>
							</span>
						</button>
						{#if canResetCanonical}
							<button
								type="button"
								class:active={mode === 'reset_canonical'}
								aria-pressed={mode === 'reset_canonical'}
								onclick={() => chooseMode('reset_canonical')}
							>
								<RotateCcw class="h-4 w-4" aria-hidden="true" />
								<span>
									<strong>Reset to MusicBrainz values</strong><small>
										Remove selected overrides and restore MusicBrainz values.
									</small>
								</span>
							</button>
						{/if}
					</div>
				</section>

				{#if mode === 'reset_canonical' && canResetCanonical}
					<section class="mt-5" aria-labelledby="tag-reset-fields">
						<h3
							id="tag-reset-fields"
							class="font-mono text-xs font-semibold tracking-wider text-muted uppercase"
						>
							Select overrides to reset
						</h3>
						{#if overriddenFields.length}
							<div class="mt-2 grid gap-2 sm:grid-cols-2">
								{#each overriddenFields as field (field.field_name)}
									<label
										class="flex cursor-pointer items-start gap-2.5 rounded-box border border-line bg-base-200/40 p-3 text-sm"
									>
										<input
											type="checkbox"
											class="checkbox checkbox-sm mt-0.5"
											checked={resetFields.includes(field.field_name)}
											onchange={() => toggleReset(field.field_name)}
										/>
										<span class="grid gap-0.5">
											<strong>{fieldLabel(field.field_name)}</strong><small
												class="text-xs text-muted"
											>
												{field.scope === 'album'
													? 'Applies to all tracks on this album'
													: 'This track only'}
											</small>
										</span>
									</label>
								{/each}
							</div>
						{:else}
							<p class="mt-2 rounded-box bg-base-200/50 p-4 text-sm text-muted">
								This track has no local overrides to reset.
							</p>
						{/if}
					</section>
				{:else}
					<section class="mt-5" aria-labelledby="tag-core-fields">
						<div class="flex items-end justify-between gap-3">
							<div>
								<h3
									id="tag-core-fields"
									class="font-mono text-xs font-semibold tracking-wider text-muted uppercase"
								>
									Core tags
								</h3>
								<p class="mt-0.5 text-xs text-muted">Artists and genres use one value per line.</p>
							</div>
							<span class="badge badge-ghost badge-sm">{changedFields.length} changed</span>
						</div>
						<div class="management-tag-fields mt-3">
							{#each commonFields as field (field.field_name)}
								{@render fieldControl(field)}
							{/each}
						</div>
					</section>

					<details class="management-disclosure mt-5">
						<summary><span>Advanced managed fields</span><ChevronDown class="h-4 w-4" /></summary>
						<div class="p-4">
							<label class="grid gap-1 text-sm">
								<span>Find a field</span>
								<Input
									size="sm"
									label="Find a field"
									bind:value={advancedSearch}
									placeholder="Composer, ISRC, sort name…"
								/>
							</label>
							<div class="management-tag-fields mt-3">
								{#each advancedFields as field (field.field_name)}
									{@render fieldControl(field)}
								{/each}
							</div>
						</div>
					</details>
				{/if}

				{#if albumExpansion}
					<div class="alert alert-info mt-4 text-sm">
						Album-level fields apply to every track in this album.
					</div>
				{/if}
				{#if localError}<div class="alert alert-error mt-4 text-sm">{localError}</div>{/if}
			{/snippet}
		</QueryBoundary>
	</div>
	{#snippet actions()}
		{#if activeDiffEntries.length > 0}
			<div
				class="mb-3 rounded-field border border-line bg-base-300 px-3 py-2 text-xs"
				aria-label="Pending tag changes"
			>
				<div class="flex flex-wrap items-center justify-between gap-2">
					<p class="font-mono font-medium text-base-content tabular-nums">
						{diffSummaryLabel}
					</p>
					<button
						type="button"
						class="inline-flex min-h-11 items-center gap-1 rounded px-2 py-1 font-mono text-xs text-primary hover:underline focus-visible:outline-2 focus-visible:outline-focus sm:min-h-7"
						aria-expanded={diffSlipOpen}
						onclick={() => (diffSlipOpen = !diffSlipOpen)}
					>
						<span>{diffSlipOpen ? 'Hide diff' : 'Review diff'}</span>
						<ChevronDown
							class="size-3.5 transition-transform {diffSlipOpen ? 'rotate-180' : ''}"
							aria-hidden="true"
						/>
					</button>
				</div>
				{#if diffSlipOpen}
					<ul
						class="mt-2 max-h-36 space-y-1 overflow-y-auto border-t border-line pt-2 font-mono text-xs tabular-nums"
					>
						{#each activeDiffEntries as entry (entry.fieldName)}
							<li class="break-words [overflow-wrap:anywhere]">
								<span class="font-semibold text-base-content">{entry.label}:</span>
								<span class="text-muted"> {entry.before}</span>
								<span class="text-muted"> -&gt; </span>
								<span class="font-medium text-title">{entry.after}</span>
							</li>
						{/each}
					</ul>
				{/if}
			</div>
		{/if}
		<div class="flex flex-wrap items-center justify-between gap-2">
			<p class="text-xs text-muted">
				Using {context?.profile_name ?? 'your library'} format compatibility rules.
			</p>
			<div class="ml-auto flex gap-2">
				<Button variant="ghost" disabled={pending} onclick={requestClose}>Cancel</Button>
				<Button
					variant="warning"
					loading={pending}
					disabled={!canEdit || selectionCount === 0}
					onclick={save}
				>
					Save {selectionCount || ''}
					{selectionCount === 1 ? 'change' : 'changes'}
				</Button>
			</div>
		</div>
	{/snippet}
</Modal>

<ConfirmDialog
	bind:open={confirmDiscardOpen}
	title="Discard unsaved tag edits?"
	message="Your unsaved changes to this track's tags will be lost."
	confirmLabel="Discard"
	cancelLabel="Keep editing"
	tone="danger"
	onconfirm={discardAndClose}
/>

<MixedUndoSheet
	bind:open={mixedUndoOpen}
	blockedBundles={mixedBlocked}
	cleanBundles={mixedClean}
	pending={undoOperation.isPending}
	onconfirm={confirmMixedUndo}
/>

{#snippet fieldControl(field: LibraryManagementTagEditorField)}
	{@const hint = fieldHint(field)}
	{@const label = fieldLabel(field.field_name)}
	<div
		class="management-tag-field"
		class:changed={drafts[field.field_name] !== originals[field.field_name]}
	>
		{#if field.cardinality === 'ordered_strings'}
			<div class="col-span-2">
				<TextAreaField
					{label}
					help={hint ?? undefined}
					rows={3}
					bind:value={() => drafts[field.field_name] ?? '', (v) => (drafts[field.field_name] = v)}
				>
					{#snippet aside()}
						{#if field.override_id}
							<StatusChip tone="warning" size="xs">Local override</StatusChip>
						{/if}
					{/snippet}
				</TextAreaField>
			</div>
		{:else}
			<span>
				<strong>{label}</strong>
				{#if hint}<small>{hint}</small>{/if}
			</span>
			{#if field.override_id}
				<StatusChip tone="warning" size="xs">Local override</StatusChip>
			{/if}
			{#if field.cardinality === 'boolean'}
				<SelectField
					bare
					size="sm"
					{label}
					options={BOOLEAN_OPTIONS}
					class="col-span-2 w-full"
					bind:value={() => drafts[field.field_name] ?? '', (v) => (drafts[field.field_name] = v)}
				/>
			{:else}
				<Input
					type={field.cardinality === 'integer' ? 'number' : 'text'}
					min={field.cardinality === 'integer' ? 0 : undefined}
					size="sm"
					{label}
					class="col-span-2 w-full"
					bind:value={
						() => drafts[field.field_name] ?? '',
						(v) => (drafts[field.field_name] = String(v ?? ''))
					}
				/>
			{/if}
		{/if}
	</div>
{/snippet}

<style>
	.management-tag-modes {
		display: grid;
		grid-template-columns: repeat(3, minmax(0, 1fr));
		gap: 0.55rem;
	}

	.management-tag-modes--two {
		grid-template-columns: repeat(2, minmax(0, 1fr));
	}

	.management-tag-modes > button {
		display: flex;
		align-items: flex-start;
		gap: 0.55rem;
		min-width: 0;
		padding: 0.8rem;
		text-align: left;
		border: 1px solid var(--dn-line);
		border-radius: 0.8rem;
		background: color-mix(in oklab, var(--color-base-100) 88%, var(--color-base-200));
		transition:
			border-color 150ms,
			background-color 150ms;
	}

	.management-tag-modes > button.active {
		border-color: color-mix(in oklab, var(--color-primary) 55%, transparent);
		background: color-mix(in oklab, var(--color-primary) 10%, var(--color-base-100));
		box-shadow: inset 0 0 0 1px color-mix(in oklab, var(--color-primary) 15%, transparent);
	}

	.management-tag-modes > button > :global(svg) {
		margin-top: 0.12rem;
		flex: none;
		color: var(--dn-muted);
	}

	.management-tag-modes > button.active > :global(svg) {
		color: var(--color-primary);
	}

	.management-tag-modes span,
	.management-tag-field > span:first-child {
		display: grid;
		gap: 0.1rem;
	}

	.management-tag-modes small,
	.management-tag-field small {
		color: var(--dn-muted);
		font-size: 0.75rem;
		font-weight: 400;
	}

	.management-tag-fields {
		display: grid;
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: 0.65rem;
	}

	.management-tag-field {
		display: grid;
		grid-template-columns: minmax(0, 1fr) auto;
		gap: 0.45rem;
		align-content: start;
		padding: 0.75rem;
		border: 1px solid var(--dn-line);
		border-radius: 0.75rem;
		background: color-mix(in oklab, var(--color-base-100) 90%, var(--color-base-200));
	}

	.management-tag-field.changed {
		border-color: color-mix(in oklab, var(--color-management-changed) 50%, transparent);
		background: color-mix(in oklab, var(--color-management-changed) 6%, var(--color-base-100));
	}

	.management-disclosure {
		overflow: hidden;
		border: 1px solid var(--dn-line);
		border-radius: 0.85rem;
		background: color-mix(in oklab, var(--color-base-200) 42%, transparent);
	}

	.management-disclosure > summary {
		display: flex;
		align-items: center;
		justify-content: space-between;
		padding: 0.85rem 1rem;
		list-style: none;
		cursor: pointer;
	}

	.management-disclosure > summary::-webkit-details-marker {
		display: none;
	}

	.management-disclosure[open] > summary :global(svg) {
		transform: rotate(180deg);
	}

	@media (max-width: 639px) {
		.management-tag-modes,
		.management-tag-fields {
			grid-template-columns: 1fr;
		}
	}
</style>
