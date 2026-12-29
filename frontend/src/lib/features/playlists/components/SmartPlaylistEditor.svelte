<!--
	Unified sheet editor for creating (from /playlists or Tracks) and editing
	(from /playlists/smart/[id]) a saved rule-group smart playlist. Embeds
	RuleGroupEditor directly with zero modal-swapping, live preview count,
	Favourite Tracks auto-seeding, toolbar-filter warning, dirty-close confirm,
	and 409 conflict draft preservation (Reload latest / Save as new).
-->
<script lang="ts">
	import { LoaderCircle, TriangleAlert } from 'lucide-svelte';
	import { untrack } from 'svelte';
	import { ApiError } from '$lib/api/errors';
	import RuleGroupEditor from '$lib/features/library/components/rules/RuleGroupEditor.svelte';
	import { getLibraryTrackMatchCountQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
	import {
		leafCount,
		MAX_TRACK_RULES,
		normalizeRule,
		serializeRuleGroup,
		validateRule,
		type ArtistOption,
		type RuleDraftGroup,
		type RuleDraftRow,
		type RuleMatch,
		type SmartPlaylistSeed,
		type TrackRule,
		type TrackRuleGroup,
		type TrackRuleSubgroup
	} from '$lib/features/library/state/rules/types';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import NumberField from '$lib/ui/NumberField.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { createUuid } from '$lib/utils/uuid';
	import NspImportReport from './NspImportReport.svelte';
	import {
		createSaveSmartPlaylistMutation,
		fetchSmartPlaylist,
		type ListOrder,
		type SmartPlaylist,
		type SmartPlaylistInput,
		type SmartPlaylistSort
	} from '../queries/smart.svelte';

	interface Props {
		playlist?: SmartPlaylist;
		seed?: SmartPlaylistSeed;
		onclose: () => void;
		oncreated?: (playlist: SmartPlaylist) => void;
	}

	let { playlist, seed, onclose, oncreated }: Props = $props();

	const COUNT_DEBOUNCE_MS = 250;
	const MIN_LIMIT = 1;
	const MAX_LIMIT = 10_000;
	const DEFAULT_LIMIT = 50;

	const sortOptions: { value: SmartPlaylistSort; label: string }[] = [
		{ value: 'title', label: 'Title' },
		{ value: 'date_added', label: 'Date added' },
		{ value: 'artist', label: 'Artist' },
		{ value: 'album', label: 'Album' },
		{ value: 'random', label: 'Random' },
		{ value: 'play_count', label: 'Play count' },
		{ value: 'rating', label: 'Rating' },
		{ value: 'last_played', label: 'Last played' },
		{ value: 'dynamic_range', label: 'Dynamic range' }
	];

	const directionOptions: { value: ListOrder; label: string }[] = [
		{ value: 'asc', label: 'Ascending' },
		{ value: 'desc', label: 'Descending' }
	];

	let rowSeq = 0;
	let groupSeq = 0;
	function makeRows(rules: TrackRule[]): RuleDraftRow[] {
		return rules.map((rule) => {
			rowSeq += 1;
			return { id: `sp-rule-${rowSeq}`, rule: { ...rule } };
		});
	}

	function makeGroups(groups: TrackRuleSubgroup[] | undefined): RuleDraftGroup[] {
		return (groups ?? []).map((group) => {
			groupSeq += 1;
			return {
				id: `sp-group-${groupSeq}`,
				match: group.match,
				rows: makeRows(group.rules)
			};
		});
	}

	function artistsFromPlaylist(pl: SmartPlaylist): Record<string, ArtistOption> {
		const out: Record<string, ArtistOption> = {};
		for (const [id, artistName] of Object.entries(pl.artist_names ?? {})) {
			out[id] = { id, name: artistName };
		}
		return out;
	}

	function buildInitialState() {
		if (playlist) {
			return {
				name: playlist.name,
				match: playlist.rule_group.match,
				rows: makeRows(playlist.rule_group.rules),
				groups: makeGroups(playlist.rule_group.groups),
				sort: playlist.sort,
				order: playlist.order,
				limitEnabled: playlist.limit != null,
				limitValue: playlist.limit ?? DEFAULT_LIMIT,
				revision: playlist.revision,
				artists: artistsFromPlaylist(playlist),
				favoritesNotSeeded: false,
				hasUnsavedToolbarFilters: false,
				importReport: undefined
			};
		}
		if (seed) {
			let rules = seed.ruleGroup.rules.map((rule) => ({ ...rule }));
			const groups = makeGroups(seed.ruleGroup.groups);
			let favoritesNotSeeded = false;
			const hasFavorite =
				rules.some((rule) => rule.field === 'favorite') ||
				(seed.ruleGroup.groups ?? []).some((group) =>
					group.rules.some((rule) => rule.field === 'favorite')
				);
			if (seed.favoritesActive && !hasFavorite) {
				if (seed.ruleGroup.match === 'all' && leafCount(seed.ruleGroup) < MAX_TRACK_RULES) {
					rules = [{ field: 'favorite', value: true }, ...rules];
				} else {
					favoritesNotSeeded = true;
				}
			}
			return {
				name: seed.name ?? '',
				match: seed.ruleGroup.match,
				rows: makeRows(rules),
				groups,
				sort: seed.sort ?? ('title' as SmartPlaylistSort),
				order: seed.order ?? ('asc' as ListOrder),
				limitEnabled: seed.limit != null,
				limitValue: seed.limit ?? DEFAULT_LIMIT,
				revision: undefined,
				artists: { ...seed.artists },
				favoritesNotSeeded,
				hasUnsavedToolbarFilters: seed.hasUnsavedToolbarFilters,
				importReport: seed.importReport
			};
		}
		return {
			name: '',
			match: 'all' as RuleMatch,
			rows: makeRows([{ field: 'rating', op: 'at_least', value: 5 }]),
			groups: [] as RuleDraftGroup[],
			sort: 'title' as SmartPlaylistSort,
			order: 'asc' as ListOrder,
			limitEnabled: false,
			limitValue: DEFAULT_LIMIT,
			revision: undefined,
			artists: {} as Record<string, ArtistOption>,
			favoritesNotSeeded: false,
			hasUnsavedToolbarFilters: false,
			importReport: undefined
		};
	}

	const initial = untrack(() => buildInitialState());
	const editId = untrack(() => playlist?.id);
	const editUserId = untrack(() => authStore.user?.id);
	const isEdit = Boolean(editId);
	const importReport = untrack(() => initial.importReport);

	let name = $state(initial.name);
	let match = $state<RuleMatch>(initial.match);
	let rows = $state<RuleDraftRow[]>(initial.rows);
	let groups = $state<RuleDraftGroup[]>(initial.groups);
	let sort = $state<SmartPlaylistSort>(initial.sort);
	let order = $state<ListOrder>(initial.order);
	let limitEnabled = $state(initial.limitEnabled);
	let limitValue = $state<number | null>(initial.limitValue);
	let currentRevision = $state<number | undefined>(initial.revision);
	let artistCache = $state<Record<string, ArtistOption>>(initial.artists);

	let showErrors = $state(false);
	let confirmDiscardOpen = $state(false);
	let conflict = $state(false);
	let reloading = $state(false);
	let reloadError = $state<string | null>(null);
	let savingAsNew = $state(false);
	let saveAsNewError = $state<string | null>(null);

	// One UUID per create payload so retrying after a transient failure never duplicates.
	let createKey = '';
	let createKeyPayload = '';

	function draftSnapshot(): string {
		return JSON.stringify({
			name,
			match,
			rules: rows.map((row) => row.rule),
			groups: groups.map((group) => ({
				match: group.match,
				rules: group.rows.map((row) => row.rule)
			})),
			sort,
			order,
			limitEnabled,
			limitValue: limitEnabled ? limitValue : null
		});
	}

	let openedSnapshot = $state(untrack(() => draftSnapshot()));
	const dirty = $derived(draftSnapshot() !== openedSnapshot);

	const allRows = $derived([...rows, ...groups.flatMap((group) => group.rows)]);
	const totalLeaves = $derived(allRows.length);
	const invalidRuleCount = $derived(
		allRows.reduce((count, row) => count + (validateRule(row.rule) ? 1 : 0), 0)
	);
	const limitError = $derived.by((): string | null => {
		if (!limitEnabled) return null;
		if (
			typeof limitValue !== 'number' ||
			!Number.isInteger(limitValue) ||
			limitValue < MIN_LIMIT ||
			limitValue > MAX_LIMIT
		) {
			return 'Enter a whole number between 1 and 10,000.';
		}
		return null;
	});
	const effectiveLimit = $derived(limitEnabled && limitError === null ? limitValue : null);
	const nameError = $derived(name.trim().length === 0 ? 'Enter a playlist name.' : null);

	const normalizedGroups = $derived<TrackRuleSubgroup[]>(
		groups
			.filter((group) => group.rows.length > 0)
			.map((group) => ({
				match: group.match,
				rules: group.rows.map((row) => normalizeRule(row.rule))
			}))
	);
	const validDraftGroup = $derived<TrackRuleGroup | null>(
		totalLeaves > 0 && invalidRuleCount === 0
			? {
					match,
					rules: rows.map((row) => normalizeRule(row.rule)),
					...(normalizedGroups.length > 0 ? { groups: normalizedGroups } : {})
				}
			: null
	);
	const draftRuleJson = $derived(validDraftGroup ? serializeRuleGroup(validDraftGroup) : null);

	let debouncedRuleGroup = $state<string | null>(null);
	$effect(() => {
		if (!draftRuleJson) {
			debouncedRuleGroup = null;
			return;
		}
		const target = draftRuleJson;
		const timer = setTimeout(() => {
			debouncedRuleGroup = target;
		}, COUNT_DEBOUNCE_MS);
		return () => clearTimeout(timer);
	});

	const countQuery = getLibraryTrackMatchCountQuery(
		() => ({
			limit: 1,
			ruleGroup: debouncedRuleGroup ?? undefined
		}),
		() => Boolean(debouncedRuleGroup)
	);

	const mutation = createSaveSmartPlaylistMutation();
	const busy = $derived(mutation.isPending || reloading);

	function buildValidatedInput(): SmartPlaylistInput | null {
		if (nameError || !validDraftGroup || limitError) {
			showErrors = true;
			return null;
		}
		return {
			name: name.trim(),
			rule_group: validDraftGroup,
			sort,
			order,
			limit: effectiveLimit
		};
	}

	function keyForCreate(input: SmartPlaylistInput): string {
		const serialized = JSON.stringify(input);
		if (serialized !== createKeyPayload) {
			createKey = createUuid();
			createKeyPayload = serialized;
		}
		return createKey;
	}

	function formatSaveError(error: unknown): string {
		if (error instanceof ApiError && [400, 409].includes(error.status)) {
			return error.message;
		}
		return "Couldn't save the playlist.";
	}

	function handleSubmit(event?: SubmitEvent) {
		event?.preventDefault();
		if (busy || !editUserId) return;
		const input = buildValidatedInput();
		if (!input) return;
		conflict = false;
		reloadError = null;
		savingAsNew = false;
		saveAsNewError = null;

		const idempotencyKey = editId ? undefined : keyForCreate(input);
		mutation.mutate(
			{
				id: editId,
				revision: currentRevision,
				idempotencyKey,
				input,
				userId: editUserId
			},
			{
				onSuccess: (saved) => {
					if (!editId) oncreated?.(saved);
					onclose();
				},
				onError: (error) => {
					if (editId && error instanceof ApiError && error.status === 409) {
						conflict = true;
					}
				}
			}
		);
	}

	async function handleReloadLatest() {
		if (!editId || busy) return;
		reloading = true;
		reloadError = null;
		saveAsNewError = null;
		try {
			const fresh = await fetchSmartPlaylist(editId);
			name = fresh.name;
			match = fresh.rule_group.match;
			rows = makeRows(fresh.rule_group.rules);
			groups = makeGroups(fresh.rule_group.groups);
			sort = fresh.sort;
			order = fresh.order;
			limitEnabled = fresh.limit != null;
			limitValue = fresh.limit ?? DEFAULT_LIMIT;
			currentRevision = fresh.revision;
			artistCache = { ...artistCache, ...artistsFromPlaylist(fresh) };
			conflict = false;
			showErrors = false;
			mutation.reset();
			openedSnapshot = draftSnapshot();
		} catch {
			reloadError = "Couldn't load the latest version. Try again.";
		} finally {
			reloading = false;
		}
	}

	function handleSaveAsNew() {
		if (busy || !editUserId) return;
		const input = buildValidatedInput();
		if (!input) return;
		savingAsNew = true;
		reloadError = null;
		saveAsNewError = null;
		const idempotencyKey = keyForCreate(input);
		mutation.mutate(
			{
				idempotencyKey,
				input,
				userId: editUserId
			},
			{
				onSuccess: (saved) => {
					savingAsNew = false;
					oncreated?.(saved);
					onclose();
				},
				onError: (error) => {
					savingAsNew = false;
					saveAsNewError = formatSaveError(error);
				}
			}
		);
	}

	function handleRequestClose() {
		if (busy) return;
		if (dirty) {
			confirmDiscardOpen = true;
			return;
		}
		onclose();
	}

	function discardAndClose() {
		confirmDiscardOpen = false;
		onclose();
	}

	function handleArtistResolved(artist: ArtistOption) {
		artistCache = { ...artistCache, [artist.id]: artist };
	}

	const countText = $derived.by(() => {
		const total = countQuery.data?.total;
		if (total === undefined) return null;
		if (effectiveLimit !== null && total > effectiveLimit) {
			return `${effectiveLimit.toLocaleString()} of ${total.toLocaleString()} matching tracks`;
		}
		return total === 1 ? '1 track matches' : `${total.toLocaleString()} tracks match`;
	});

	const showSeedNotice = $derived(initial.hasUnsavedToolbarFilters || initial.favoritesNotSeeded);
	const saveErrorText = $derived.by(() => {
		if (!mutation.isError || conflict) return null;
		return formatSaveError(mutation.error);
	});
</script>

<Modal
	open
	size="sheet"
	title={isEdit ? 'Edit smart playlist' : 'New smart playlist'}
	description="Updates automatically as your library, ratings, and listening change."
	dismissible={!busy}
	onrequestclose={handleRequestClose}
>
	<form
		id="smart-playlist-editor-form"
		class="h-full space-y-5 overflow-y-auto px-4 py-4 md:px-6 md:py-5"
		onsubmit={handleSubmit}
	>
		{#if showSeedNotice}
			<div
				class="flex items-start gap-2.5 rounded-box border border-warning bg-warning/10 px-3.5 py-2.5 text-sm"
				role="note"
			>
				<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
				<div class="space-y-1">
					{#if initial.hasUnsavedToolbarFilters}
						<p>
							Search, format, and toolbar filters are not saved - only the rules below are saved.
						</p>
					{/if}
					{#if initial.favoritesNotSeeded}
						<p>
							Favourites filter could not be added automatically - only the rules below are saved.
						</p>
					{/if}
				</div>
			</div>
		{/if}

		{#if conflict}
			<div
				class="space-y-2.5 rounded-box border border-warning bg-warning/10 px-3.5 py-3 text-sm"
				role="alert"
			>
				<div class="flex items-start gap-2.5">
					<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
					<p>This playlist was changed on another device. Your draft is still here.</p>
				</div>
				{#if reloadError}
					<p class="text-xs text-error" role="alert">{reloadError}</p>
				{/if}
				{#if saveAsNewError}
					<p class="text-xs text-error" role="alert">{saveAsNewError}</p>
				{/if}
				<div class="flex flex-wrap items-center gap-2">
					<Button
						variant="outline"
						size="sm"
						loading={reloading}
						disabled={mutation.isPending}
						onclick={() => void handleReloadLatest()}
					>
						Reload latest
					</Button>
					<Button
						variant="outline"
						size="sm"
						loading={savingAsNew}
						disabled={busy}
						onclick={handleSaveAsNew}
					>
						Save as new
					</Button>
				</div>
			</div>
		{/if}

		<TextField
			label="Playlist name"
			bind:value={name}
			disabled={busy}
			error={showErrors ? nameError : null}
			required
		/>

		{#if importReport}
			<NspImportReport report={importReport} />
		{/if}

		<div class="space-y-2">
			<h3 class="text-sm font-semibold">Rules</h3>
			<RuleGroupEditor
				entity="tracks"
				bind:match
				bind:rows
				bind:groups
				minRules={1}
				{artistCache}
				{showErrors}
				allowGroups
				allowExtendedTrackFields
				onartistresolved={handleArtistResolved}
			/>
		</div>

		<div class="space-y-4 border-t border-line pt-4">
			<h3 class="text-sm font-semibold">Order and limit</h3>

			<div class="grid grid-cols-1 gap-4 sm:grid-cols-[minmax(0,1fr)_auto] sm:items-end">
				<SelectField
					label="Sort by"
					size="sm"
					options={sortOptions}
					bind:value={sort}
					disabled={busy}
				/>
				{#if sort !== 'random'}
					<div class="space-y-1.5">
						<span class="block text-sm font-medium">Direction</span>
						<div class="flex max-sm:[&>*]:w-full">
							<SegmentedChoice
								label="Direction"
								size="sm"
								options={directionOptions}
								bind:value={order}
								disabled={busy}
							/>
						</div>
					</div>
				{/if}
			</div>

			<div class="space-y-1.5">
				<ToggleRow
					label="Limit number of tracks"
					description="Cap how many matching tracks appear in this playlist."
					bind:checked={limitEnabled}
					disabled={busy}
					reserveControl
				>
					{#snippet control()}
						{#if limitEnabled}
							<NumberField
								bare
								nullable
								size="sm"
								label="Maximum tracks"
								min={MIN_LIMIT}
								max={MAX_LIMIT}
								unit="tracks"
								class="w-40"
								bind:value={limitValue}
								disabled={busy}
								error={showErrors ? limitError : null}
							/>
						{/if}
					{/snippet}
				</ToggleRow>
				{#if showErrors && limitError}
					<p class="text-xs text-error" role="alert">{limitError}</p>
				{/if}
			</div>
		</div>

		{#if saveErrorText}
			<p class="text-sm text-error" role="alert">{saveErrorText}</p>
		{/if}
	</form>

	{#snippet actions()}
		<div class="flex flex-col gap-3 md:flex-row md:items-center md:justify-between">
			<div
				role="status"
				aria-live="polite"
				class="flex min-h-5 min-w-[11rem] items-center gap-1.5 font-mono text-xs tabular-nums text-muted"
			>
				{#if totalLeaves === 0}
					<span>Add at least one rule</span>
				{:else if invalidRuleCount > 0 || (limitEnabled && limitError)}
					<span>Finish highlighted rules</span>
				{:else if countText !== null}
					<span>{countText}</span>
					{#if countQuery.isFetching}
						<LoaderCircle class="size-3.5 animate-spin motion-keep" aria-hidden="true" />
					{/if}
				{:else if countQuery.isError}
					<span>Count unavailable</span>
				{:else}
					<LoaderCircle class="size-3.5 animate-spin motion-keep" aria-hidden="true" />
					<span>Counting tracks...</span>
				{/if}
			</div>

			<div class="flex flex-wrap items-center justify-end gap-2">
				<Button variant="ghost" size="md" disabled={busy} onclick={handleRequestClose}>
					Cancel
				</Button>
				<Button
					type="submit"
					form="smart-playlist-editor-form"
					variant="primary"
					size="md"
					loading={mutation.isPending && !savingAsNew}
					disabled={busy || !name.trim() || totalLeaves === 0}
				>
					{isEdit ? 'Save changes' : 'Create playlist'}
				</Button>
			</div>
		</div>
	{/snippet}
</Modal>

<ConfirmDialog
	bind:open={confirmDiscardOpen}
	title="Discard unsaved playlist changes?"
	message="Your edits to this playlist have not been saved yet."
	tone="danger"
	paper={false}
	focusTitle
	cancelLabel="Keep editing"
	confirmLabel="Discard"
	onconfirm={discardAndClose}
/>
