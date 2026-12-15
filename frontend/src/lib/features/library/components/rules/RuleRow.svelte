<script lang="ts">
	import { X } from 'lucide-svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import NumberField from '$lib/ui/NumberField.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import LibraryArtistPicker from './LibraryArtistPicker.svelte';
	import LibraryGenrePicker from './LibraryGenrePicker.svelte';
	import {
		defaultRuleForField,
		MAX_PLAY_COUNT,
		MAX_RECENCY_DAYS,
		MAX_YEAR,
		MIN_RECENCY_DAYS,
		MIN_YEAR,
		type AnyRule,
		type ArtistOption,
		type MembershipOperator,
		type NumberRangeOperator,
		type RatingOperator,
		type RecencyOperator,
		type RuleDraftRow,
		type RuleEntity
	} from '$lib/features/library/state/rules/types';

	interface Props {
		row: RuleDraftRow;
		index: number;
		entity?: RuleEntity;
		canRemove?: boolean;
		removeLockedReason?: string | null;
		artistCache?: Readonly<Record<string, ArtistOption>>;
		error?: string | null;
		onchange: (next: AnyRule) => void;
		onartistresolved?: (artist: ArtistOption) => void;
		onremove: () => void;
	}

	let {
		row,
		index,
		entity = 'tracks',
		canRemove = true,
		removeLockedReason = null,
		artistCache = {},
		error = null,
		onchange,
		onartistresolved,
		onremove
	}: Props = $props();

	const fieldOptions = $derived.by((): { value: AnyRule['field']; label: string }[] => {
		const base: { value: AnyRule['field']; label: string }[] = [
			{ value: 'rating', label: 'My rating' },
			{ value: 'favorite', label: 'Favourite' }
		];
		if (entity !== 'artists') {
			base.push(
				{ value: 'artist', label: 'Artist' },
				{ value: 'genre', label: 'Genre' },
				{ value: 'year', label: entity === 'albums' ? 'Release year' : 'Track year' }
			);
		}
		if (entity === 'tracks') {
			base.push(
				{ value: 'play_count', label: 'My plays' },
				{ value: 'last_played', label: 'Last played' }
			);
		}
		return base;
	});

	const ratingOpOptions: { value: RatingOperator; label: string }[] = [
		{ value: 'at_least', label: 'is at least' },
		{ value: 'is', label: 'is' },
		{ value: 'at_most', label: 'is at most' },
		{ value: 'is_unrated', label: 'is unrated' }
	];

	const ratingStarOptions: { value: string; label: string }[] = [
		{ value: '1', label: '1 star' },
		{ value: '2', label: '2 stars' },
		{ value: '3', label: '3 stars' },
		{ value: '4', label: '4 stars' },
		{ value: '5', label: '5 stars' }
	];

	const membershipOpOptions: { value: MembershipOperator; label: string }[] = [
		{ value: 'is', label: 'is' },
		{ value: 'is_not', label: 'is not' }
	];

	const favoriteValueOptions: { value: 'yes' | 'no'; label: string }[] = [
		{ value: 'yes', label: 'Yes' },
		{ value: 'no', label: 'No' }
	];

	const numberRangeOpOptions: { value: NumberRangeOperator; label: string }[] = [
		{ value: 'is', label: 'is' },
		{ value: 'at_least', label: 'at least' },
		{ value: 'at_most', label: 'at most' },
		{ value: 'between', label: 'between' }
	];

	const recencyOpOptions: { value: RecencyOperator; label: string }[] = [
		{ value: 'in_last', label: 'in the last' },
		{ value: 'not_in_last', label: 'not in the last' },
		{ value: 'never', label: 'never' }
	];

	function handleFieldChange(nextField: AnyRule['field']) {
		if (nextField === row.rule.field) return;
		onchange(defaultRuleForField(nextField));
	}

	function handleRatingOpChange(nextOp: RatingOperator) {
		if (row.rule.field !== 'rating') return;
		if (nextOp === 'is_unrated') {
			onchange({ field: 'rating', op: 'is_unrated' });
		} else {
			onchange({ field: 'rating', op: nextOp, value: row.rule.value ?? 4 });
		}
	}

	function handleRatingValueChange(raw: string) {
		if (row.rule.field !== 'rating' || row.rule.op === 'is_unrated') return;
		const parsed = Number(raw);
		if (Number.isInteger(parsed) && parsed >= 1 && parsed <= 5) {
			onchange({ field: 'rating', op: row.rule.op, value: parsed });
		}
	}

	function handleFavoriteChange(raw: 'yes' | 'no') {
		onchange({ field: 'favorite', value: raw === 'yes' });
	}

	function handleArtistOpChange(op: MembershipOperator) {
		if (row.rule.field !== 'artist') return;
		onchange({ field: 'artist', op, artist_id: row.rule.artist_id });
	}

	function handleArtistSelect(artist: ArtistOption) {
		if (row.rule.field !== 'artist') return;
		onartistresolved?.(artist);
		onchange({ field: 'artist', op: row.rule.op, artist_id: artist.id });
	}

	function handleArtistClear() {
		if (row.rule.field !== 'artist') return;
		onchange({ field: 'artist', op: row.rule.op, artist_id: '' });
	}

	function handleGenreOpChange(op: MembershipOperator) {
		if (row.rule.field !== 'genre') return;
		onchange({ field: 'genre', op, value: row.rule.value });
	}

	function handleGenreValueChange(value: string) {
		if (row.rule.field !== 'genre') return;
		onchange({ field: 'genre', op: row.rule.op, value });
	}

	function handleYearOpChange(nextOp: NumberRangeOperator) {
		if (row.rule.field !== 'year') return;
		if (nextOp === 'between') {
			const start = row.rule.min ?? row.rule.value ?? 1990;
			const end = row.rule.max ?? Math.min(MAX_YEAR, Math.max(start, 1999));
			onchange({ field: 'year', op: 'between', min: start, max: end });
		} else {
			const nextValue = row.rule.value ?? row.rule.min ?? 2000;
			onchange({ field: 'year', op: nextOp, value: nextValue });
		}
	}

	function handleYearValueChange(value: number | null) {
		if (row.rule.field !== 'year' || row.rule.op === 'between') return;
		onchange({ field: 'year', op: row.rule.op, value });
	}

	function handleYearMinChange(min: number | null) {
		if (row.rule.field !== 'year' || row.rule.op !== 'between') return;
		onchange({ field: 'year', op: 'between', min, max: row.rule.max ?? null });
	}

	function handleYearMaxChange(max: number | null) {
		if (row.rule.field !== 'year' || row.rule.op !== 'between') return;
		onchange({ field: 'year', op: 'between', min: row.rule.min ?? null, max });
	}

	function handlePlayCountOpChange(nextOp: NumberRangeOperator) {
		if (row.rule.field !== 'play_count') return;
		if (nextOp === 'between') {
			const start = row.rule.min ?? row.rule.value ?? 1;
			const end = row.rule.max ?? Math.min(MAX_PLAY_COUNT, Math.max(start, 10));
			onchange({ field: 'play_count', op: 'between', min: start, max: end });
		} else {
			const base = row.rule.value ?? row.rule.min ?? (nextOp === 'at_least' ? 1 : 0);
			const nextValue = nextOp === 'at_least' ? Math.max(1, base) : base;
			onchange({ field: 'play_count', op: nextOp, value: nextValue });
		}
	}

	function handlePlayCountValueChange(value: number | null) {
		if (row.rule.field !== 'play_count' || row.rule.op === 'between') return;
		onchange({ field: 'play_count', op: row.rule.op, value });
	}

	function handlePlayCountMinChange(min: number | null) {
		if (row.rule.field !== 'play_count' || row.rule.op !== 'between') return;
		onchange({ field: 'play_count', op: 'between', min, max: row.rule.max ?? null });
	}

	function handlePlayCountMaxChange(max: number | null) {
		if (row.rule.field !== 'play_count' || row.rule.op !== 'between') return;
		onchange({ field: 'play_count', op: 'between', min: row.rule.min ?? null, max });
	}

	function handleLastPlayedOpChange(nextOp: RecencyOperator) {
		if (row.rule.field !== 'last_played') return;
		if (nextOp === 'never') {
			onchange({ field: 'last_played', op: 'never' });
		} else {
			onchange({ field: 'last_played', op: nextOp, days: row.rule.days ?? 90 });
		}
	}

	function handleLastPlayedDaysChange(days: number | null) {
		if (row.rule.field !== 'last_played' || row.rule.op === 'never') return;
		onchange({ field: 'last_played', op: row.rule.op, days });
	}

	const ruleLabel = $derived(`Rule ${index + 1}`);
	const hasValueControl = $derived(
		!(row.rule.field === 'rating' && row.rule.op === 'is_unrated') &&
			!(row.rule.field === 'last_played' && row.rule.op === 'never')
	);
</script>

<div class="rounded-box border border-line bg-base-200 p-3">
	<div class="mb-2 flex items-center justify-between md:hidden">
		<span class="font-mono text-xs font-medium text-muted uppercase">{ruleLabel}</span>
		<IconButton
			icon={X}
			size="sm"
			variant="ghost"
			label="Remove {ruleLabel}"
			locked={!canRemove ? (removeLockedReason ?? 'At least one rule is required.') : null}
			class="min-h-11 min-w-11"
			onclick={onremove}
		/>
	</div>

	<div
		class="grid grid-cols-1 gap-2.5 md:grid-cols-[9.5rem_10rem_minmax(0,1fr)_auto] md:items-start"
	>
		<div class="min-w-0 space-y-1">
			<span class="block text-xs font-medium text-muted md:hidden">Field</span>
			<SelectField
				label="{ruleLabel} field"
				bare
				size="sm"
				class="w-full"
				options={fieldOptions}
				bind:value={() => row.rule.field, handleFieldChange}
			/>
		</div>

		<div class="min-w-0 space-y-1">
			<span class="block text-xs font-medium text-muted md:hidden">Condition</span>
			{#if row.rule.field === 'rating'}
				<SelectField
					label="{ruleLabel} rating operator"
					bare
					size="sm"
					class="w-full"
					options={ratingOpOptions}
					bind:value={
						() => (row.rule.field === 'rating' ? row.rule.op : 'at_least'), handleRatingOpChange
					}
				/>
			{:else if row.rule.field === 'favorite'}
				<div class="flex min-h-8 items-center px-2 text-sm text-muted">is</div>
			{:else if row.rule.field === 'artist'}
				<SelectField
					label="{ruleLabel} artist operator"
					bare
					size="sm"
					class="w-full"
					options={membershipOpOptions}
					bind:value={
						() => (row.rule.field === 'artist' ? row.rule.op : 'is'), handleArtistOpChange
					}
				/>
			{:else if row.rule.field === 'genre'}
				<SelectField
					label="{ruleLabel} genre operator"
					bare
					size="sm"
					class="w-full"
					options={membershipOpOptions}
					bind:value={() => (row.rule.field === 'genre' ? row.rule.op : 'is'), handleGenreOpChange}
				/>
			{:else if row.rule.field === 'year'}
				<SelectField
					label="{ruleLabel} year operator"
					bare
					size="sm"
					class="w-full"
					options={numberRangeOpOptions}
					bind:value={
						() => (row.rule.field === 'year' ? row.rule.op : 'at_least'), handleYearOpChange
					}
				/>
			{:else if row.rule.field === 'play_count'}
				<SelectField
					label="{ruleLabel} play count operator"
					bare
					size="sm"
					class="w-full"
					options={numberRangeOpOptions}
					bind:value={
						() => (row.rule.field === 'play_count' ? row.rule.op : 'at_least'),
						handlePlayCountOpChange
					}
				/>
			{:else if row.rule.field === 'last_played'}
				<SelectField
					label="{ruleLabel} last played operator"
					bare
					size="sm"
					class="w-full"
					options={recencyOpOptions}
					bind:value={
						() => (row.rule.field === 'last_played' ? row.rule.op : 'not_in_last'),
						handleLastPlayedOpChange
					}
				/>
			{/if}
		</div>

		<div class="min-w-0 space-y-1">
			{#if hasValueControl}
				<span class="block text-xs font-medium text-muted md:hidden">Value</span>
			{/if}
			{#if row.rule.field === 'rating'}
				{#if row.rule.op !== 'is_unrated'}
					<SelectField
						label="{ruleLabel} star rating"
						bare
						size="sm"
						class="w-full"
						options={ratingStarOptions}
						bind:value={
							() => String(row.rule.field === 'rating' ? (row.rule.value ?? 4) : 4),
							handleRatingValueChange
						}
					/>
				{/if}
			{:else if row.rule.field === 'favorite'}
				<SelectField
					label="{ruleLabel} favourite value"
					bare
					size="sm"
					class="w-full"
					options={favoriteValueOptions}
					bind:value={
						() => (row.rule.field === 'favorite' && row.rule.value ? 'yes' : 'no'),
						handleFavoriteChange
					}
				/>
			{:else if row.rule.field === 'artist'}
				<LibraryArtistPicker
					artistId={row.rule.artist_id}
					selectedArtist={row.rule.artist_id ? (artistCache[row.rule.artist_id] ?? null) : null}
					scope={entity === 'albums' ? 'album_artists' : 'all'}
					countKind={entity === 'albums' ? 'albums' : 'tracks'}
					error={Boolean(error)}
					onselect={handleArtistSelect}
					onclear={handleArtistClear}
				/>
			{:else if row.rule.field === 'genre'}
				<LibraryGenrePicker
					value={row.rule.value}
					countKind={entity === 'albums' ? 'albums' : 'tracks'}
					error={Boolean(error)}
					onselect={handleGenreValueChange}
					onclear={() => handleGenreValueChange('')}
				/>
			{:else if row.rule.field === 'year'}
				{#if row.rule.op === 'between'}
					<div class="flex items-center gap-2">
						<NumberField
							label="{ruleLabel} start year"
							bare
							nullable
							size="sm"
							min={MIN_YEAR}
							max={MAX_YEAR}
							step={1}
							placeholder="1990"
							{error}
							class="min-w-0 flex-1"
							bind:value={
								() => (row.rule.field === 'year' ? (row.rule.min ?? null) : null),
								handleYearMinChange
							}
						/>
						<span class="shrink-0 text-xs text-muted">to</span>
						<NumberField
							label="{ruleLabel} end year"
							bare
							nullable
							size="sm"
							min={MIN_YEAR}
							max={MAX_YEAR}
							step={1}
							placeholder="1999"
							{error}
							class="min-w-0 flex-1"
							bind:value={
								() => (row.rule.field === 'year' ? (row.rule.max ?? null) : null),
								handleYearMaxChange
							}
						/>
					</div>
				{:else}
					<NumberField
						label="{ruleLabel} {entity === 'albums' ? 'release year' : 'track year'}"
						bare
						nullable
						size="sm"
						min={MIN_YEAR}
						max={MAX_YEAR}
						step={1}
						placeholder="2000"
						{error}
						class="w-full"
						bind:value={
							() => (row.rule.field === 'year' ? (row.rule.value ?? null) : null),
							handleYearValueChange
						}
					/>
				{/if}
			{:else if row.rule.field === 'play_count'}
				{#if row.rule.op === 'between'}
					<div class="flex items-center gap-2">
						<NumberField
							label="{ruleLabel} minimum plays"
							bare
							nullable
							size="sm"
							min={0}
							max={MAX_PLAY_COUNT}
							step={1}
							unit="plays"
							placeholder="1"
							{error}
							class="min-w-0 flex-1"
							bind:value={
								() => (row.rule.field === 'play_count' ? (row.rule.min ?? null) : null),
								handlePlayCountMinChange
							}
						/>
						<span class="shrink-0 text-xs text-muted">to</span>
						<NumberField
							label="{ruleLabel} maximum plays"
							bare
							nullable
							size="sm"
							min={0}
							max={MAX_PLAY_COUNT}
							step={1}
							unit="plays"
							placeholder="10"
							{error}
							class="min-w-0 flex-1"
							bind:value={
								() => (row.rule.field === 'play_count' ? (row.rule.max ?? null) : null),
								handlePlayCountMaxChange
							}
						/>
					</div>
				{:else}
					<NumberField
						label="{ruleLabel} play count"
						bare
						nullable
						size="sm"
						min={row.rule.op === 'at_least' ? 1 : 0}
						max={MAX_PLAY_COUNT}
						step={1}
						unit="plays"
						placeholder={row.rule.op === 'at_least' ? '1' : '0'}
						{error}
						class="w-full"
						bind:value={
							() => (row.rule.field === 'play_count' ? (row.rule.value ?? null) : null),
							handlePlayCountValueChange
						}
					/>
				{/if}
			{:else if row.rule.field === 'last_played'}
				{#if row.rule.op !== 'never'}
					<NumberField
						label="{ruleLabel} days"
						bare
						nullable
						size="sm"
						min={MIN_RECENCY_DAYS}
						max={MAX_RECENCY_DAYS}
						step={1}
						unit="days"
						placeholder="90"
						{error}
						class="w-full"
						bind:value={
							() => (row.rule.field === 'last_played' ? (row.rule.days ?? null) : null),
							handleLastPlayedDaysChange
						}
					/>
				{/if}
			{/if}
		</div>

		<div class="hidden md:flex md:items-start md:justify-end">
			<IconButton
				icon={X}
				size="sm"
				variant="ghost"
				label="Remove {ruleLabel}"
				locked={!canRemove ? (removeLockedReason ?? 'At least one rule is required.') : null}
				class="min-h-11 min-w-11"
				onclick={onremove}
			/>
		</div>
	</div>

	{#if row.rule.field === 'genre' && row.rule.op === 'is_not'}
		<p class="mt-2 text-xs text-muted">
			Includes untagged {entity === 'albums' ? 'albums' : 'tracks'}.
		</p>
	{:else if row.rule.field === 'last_played' && row.rule.op === 'not_in_last'}
		<p class="mt-2 text-xs text-muted">Includes never-played tracks.</p>
	{/if}

	{#if error}
		<p class="mt-2 text-xs text-error" role="alert">{error}</p>
	{/if}
</div>
