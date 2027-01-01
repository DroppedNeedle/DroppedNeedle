<script lang="ts">
	import { X } from 'lucide-svelte';
	import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
	import Card from '$lib/ui/Card.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import NumberField from '$lib/ui/NumberField.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import DurationInput from './DurationInput.svelte';
	import LibraryArtistPicker from './LibraryArtistPicker.svelte';
	import LibraryGenrePicker from './LibraryGenrePicker.svelte';
	import {
		AUDIO_HEALTH_RULE_OPTIONS,
		CURATED_SOUND_TAGS,
		defaultRuleForField,
		isAudioHealthRuleValue,
		isCuratedSoundTag,
		MAX_DR,
		MAX_LRA,
		MAX_PLAY_COUNT,
		MAX_PLR,
		MAX_RECENCY_DAYS,
		MAX_TRUE_PEAK,
		MAX_YEAR,
		MIN_DR,
		MIN_LRA,
		MIN_PLR,
		MIN_RECENCY_DAYS,
		MIN_TRUE_PEAK,
		MIN_YEAR,
		type AnyRule,
		type ArtistOption,
		type AudioHealthRuleValue,
		type CuratedSoundTag,
		type DurationOperator,
		type MembershipOperator,
		type NumberRangeOperator,
		type RatingOperator,
		type RecencyOperator,
		type RuleDraftRow,
		type RuleEntity,
		type WindowOperator
	} from '$lib/features/library/state/rules/types';

	interface Props {
		row: RuleDraftRow;
		index: number;
		entity?: RuleEntity;
		canRemove?: boolean;
		removeLockedReason?: string | null;
		artistCache?: Readonly<Record<string, ArtistOption>>;
		error?: string | null;
		allowExtendedTrackFields?: boolean;
		labelPrefix?: string;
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
		allowExtendedTrackFields = false,
		labelPrefix = 'Rule',
		onchange,
		onartistresolved,
		onremove
	}: Props = $props();

	const integrations = useIntegrationStatus();

	const fieldLabels: Record<AnyRule['field'], string> = {
		rating: 'My rating',
		favorite: 'Favourite',
		artist: 'Artist',
		genre: 'Genre',
		year: 'Track year',
		play_count: 'My plays',
		last_played: 'Last played',
		date_added: 'Date added',
		album_artist: 'Album artist',
		artist_taste: 'Artist in my taste',
		duration: 'Duration',
		lossless: 'Lossless',
		sound_tag: 'Sound tag',
		dynamic_range: 'Dynamic range (DR)',
		loudness_range: 'Loudness range (LRA)',
		true_peak: 'True peak',
		plr: 'Peak-to-loudness (PLR)',
		audio_health: 'Audio health'
	};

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
				{ value: 'artist_taste', label: 'Artist in my taste' },
				{ value: 'play_count', label: 'My plays' },
				{ value: 'last_played', label: 'Last played' },
				{ value: 'sound_tag', label: 'Sound tag' },
				{ value: 'dynamic_range', label: 'Dynamic range (DR)' },
				{ value: 'loudness_range', label: 'Loudness range (LRA)' },
				{ value: 'true_peak', label: 'True peak' },
				{ value: 'plr', label: 'Peak-to-loudness (PLR)' },
				{ value: 'audio_health', label: 'Audio health' }
			);
			if (allowExtendedTrackFields) {
				base.push(
					{ value: 'date_added', label: 'Date added' },
					{ value: 'album_artist', label: 'Album artist' },
					{ value: 'duration', label: 'Duration' },
					{ value: 'lossless', label: 'Lossless' }
				);
			}
		}
		if (!base.some((option) => option.value === row.rule.field)) {
			base.push({ value: row.rule.field, label: fieldLabels[row.rule.field] });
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

	const windowOpOptions: { value: WindowOperator; label: string }[] = [
		{ value: 'in_last', label: 'in the last' },
		{ value: 'not_in_last', label: 'not in the last' }
	];

	const durationOpOptions: { value: DurationOperator; label: string }[] = [
		{ value: 'at_least', label: 'at least' },
		{ value: 'at_most', label: 'at most' },
		{ value: 'between', label: 'between' }
	];

	const yesNoOptions: { value: 'yes' | 'no'; label: string }[] = [
		{ value: 'yes', label: 'Yes' },
		{ value: 'no', label: 'No' }
	];

	const soundTagOptions: { value: CuratedSoundTag; label: string }[] = CURATED_SOUND_TAGS.map(
		(tag) => ({ value: tag.value, label: tag.label })
	);

	const audioHealthOptions: { value: AudioHealthRuleValue; label: string }[] =
		AUDIO_HEALTH_RULE_OPTIONS.map((opt) => ({ value: opt.value, label: opt.label }));

	type MasteringNumberField = 'dynamic_range' | 'loudness_range' | 'true_peak' | 'plr';
	const MASTERING_SPECS: Record<
		MasteringNumberField,
		{
			label: string;
			unit: string;
			min: number;
			max: number;
			def: number;
			defMin: number;
			defMax: number;
		}
	> = {
		dynamic_range: {
			label: 'dynamic range',
			unit: 'DR',
			min: MIN_DR,
			max: MAX_DR,
			def: 11,
			defMin: 9,
			defMax: 15
		},
		loudness_range: {
			label: 'loudness range',
			unit: 'LU',
			min: MIN_LRA,
			max: MAX_LRA,
			def: 6,
			defMin: 4,
			defMax: 12
		},
		true_peak: {
			label: 'true peak',
			unit: 'dBTP',
			min: MIN_TRUE_PEAK,
			max: MAX_TRUE_PEAK,
			def: -1,
			defMin: -6,
			defMax: -1
		},
		plr: { label: 'PLR', unit: 'dB', min: MIN_PLR, max: MAX_PLR, def: 12, defMin: 10, defMax: 18 }
	};

	function isMasteringNumberField(field: AnyRule['field']): field is MasteringNumberField {
		return (
			field === 'dynamic_range' ||
			field === 'loudness_range' ||
			field === 'true_peak' ||
			field === 'plr'
		);
	}

	function isMasteringNumberRule(
		rule: AnyRule
	): rule is Extract<AnyRule, { field: MasteringNumberField }> {
		return isMasteringNumberField(rule.field);
	}

	function handleMasteringOpChange(field: MasteringNumberField, nextOp: NumberRangeOperator) {
		if (row.rule.field !== field) return;
		const spec = MASTERING_SPECS[field];
		if (nextOp === 'between') {
			const start = row.rule.min ?? row.rule.value ?? spec.defMin;
			const end = row.rule.max ?? Math.min(spec.max, Math.max(start, spec.defMax));
			onchange({ field, op: 'between', min: start, max: end });
		} else {
			const nextValue = row.rule.value ?? row.rule.min ?? spec.def;
			onchange({ field, op: nextOp, value: nextValue });
		}
	}

	function handleMasteringValueChange(field: MasteringNumberField, value: number | null) {
		if (row.rule.field !== field || row.rule.op === 'between') return;
		onchange({ field, op: row.rule.op, value });
	}

	function handleMasteringMinChange(field: MasteringNumberField, min: number | null) {
		if (row.rule.field !== field || row.rule.op !== 'between') return;
		onchange({ field, op: 'between', min, max: row.rule.max ?? null });
	}

	function handleMasteringMaxChange(field: MasteringNumberField, max: number | null) {
		if (row.rule.field !== field || row.rule.op !== 'between') return;
		onchange({ field, op: 'between', min: row.rule.min ?? null, max });
	}

	function handleAudioHealthChange(raw: string) {
		if (row.rule.field !== 'audio_health' || !isAudioHealthRuleValue(raw)) return;
		onchange({ field: 'audio_health', value: raw });
	}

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

	function handleTasteChange(raw: 'yes' | 'no') {
		onchange({ field: 'artist_taste', op: raw === 'yes' ? 'is' : 'is_not' });
	}

	function handleArtistOpChange(op: MembershipOperator) {
		if (row.rule.field !== 'artist' && row.rule.field !== 'album_artist') return;
		onchange({ field: row.rule.field, op, artist_id: row.rule.artist_id });
	}

	function handleArtistSelect(artist: ArtistOption) {
		if (row.rule.field !== 'artist' && row.rule.field !== 'album_artist') return;
		onartistresolved?.(artist);
		onchange({ field: row.rule.field, op: row.rule.op, artist_id: artist.id });
	}

	function handleArtistClear() {
		if (row.rule.field !== 'artist' && row.rule.field !== 'album_artist') return;
		onchange({ field: row.rule.field, op: row.rule.op, artist_id: '' });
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

	function handleDateAddedOpChange(op: WindowOperator) {
		if (row.rule.field !== 'date_added') return;
		onchange({ field: 'date_added', op, days: row.rule.days });
	}

	function handleDateAddedDaysChange(days: number | null) {
		if (row.rule.field !== 'date_added') return;
		onchange({ field: 'date_added', op: row.rule.op, days: days ?? 0 });
	}

	function handleDurationOpChange(nextOp: DurationOperator) {
		if (row.rule.field !== 'duration') return;
		if (nextOp === 'between') {
			const start = row.rule.min ?? row.rule.value ?? 180;
			const end = row.rule.max ?? Math.max(start, 300);
			onchange({ field: 'duration', op: 'between', min: start, max: end });
		} else {
			const value = row.rule.value ?? row.rule.min ?? (nextOp === 'at_least' ? 180 : 0);
			onchange({ field: 'duration', op: nextOp, value });
		}
	}

	function handleDurationValueChange(value: number | null) {
		if (row.rule.field !== 'duration' || row.rule.op === 'between') return;
		onchange({ field: 'duration', op: row.rule.op, value });
	}

	function handleDurationMinChange(min: number | null) {
		if (row.rule.field !== 'duration' || row.rule.op !== 'between') return;
		onchange({ field: 'duration', op: 'between', min, max: row.rule.max ?? null });
	}

	function handleDurationMaxChange(max: number | null) {
		if (row.rule.field !== 'duration' || row.rule.op !== 'between') return;
		onchange({ field: 'duration', op: 'between', min: row.rule.min ?? null, max });
	}

	function handleLosslessChange(raw: 'yes' | 'no') {
		onchange({ field: 'lossless', value: raw === 'yes' });
	}

	function handleSoundTagOpChange(op: MembershipOperator) {
		if (row.rule.field !== 'sound_tag') return;
		onchange({ field: 'sound_tag', op, value: row.rule.value });
	}

	function handleSoundTagValueChange(raw: string) {
		if (row.rule.field !== 'sound_tag' || !isCuratedSoundTag(raw)) return;
		onchange({ field: 'sound_tag', op: row.rule.op, value: raw });
	}

	const ruleLabel = $derived(`${labelPrefix} ${index + 1}`);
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
			{:else if row.rule.field === 'date_added'}
				<SelectField
					label="{ruleLabel} date added operator"
					bare
					size="sm"
					class="w-full"
					options={windowOpOptions}
					bind:value={
						() => (row.rule.field === 'date_added' ? row.rule.op : 'in_last'),
						handleDateAddedOpChange
					}
				/>
			{:else if row.rule.field === 'album_artist'}
				<SelectField
					label="{ruleLabel} album artist operator"
					bare
					size="sm"
					class="w-full"
					options={membershipOpOptions}
					bind:value={
						() => (row.rule.field === 'album_artist' ? row.rule.op : 'is'), handleArtistOpChange
					}
				/>
			{:else if row.rule.field === 'duration'}
				<SelectField
					label="{ruleLabel} duration operator"
					bare
					size="sm"
					class="w-full"
					options={durationOpOptions}
					bind:value={
						() => (row.rule.field === 'duration' ? row.rule.op : 'at_least'), handleDurationOpChange
					}
				/>
			{:else if row.rule.field === 'lossless' || row.rule.field === 'artist_taste'}
				<div class="flex min-h-8 items-center px-2 text-sm text-muted">is</div>
			{:else if row.rule.field === 'sound_tag'}
				<SelectField
					label="{ruleLabel} sound tag operator"
					bare
					size="sm"
					class="w-full"
					options={membershipOpOptions}
					bind:value={
						() => (row.rule.field === 'sound_tag' ? row.rule.op : 'is'), handleSoundTagOpChange
					}
				/>
			{:else if isMasteringNumberField(row.rule.field)}
				{@const mField = row.rule.field}
				<SelectField
					label="{ruleLabel} {MASTERING_SPECS[mField].label} operator"
					bare
					size="sm"
					class="w-full"
					options={numberRangeOpOptions}
					bind:value={
						() => (row.rule.field === mField ? row.rule.op : 'at_least'),
						(nextOp) => handleMasteringOpChange(mField, nextOp)
					}
				/>
			{:else if row.rule.field === 'audio_health'}
				<div class="flex min-h-8 items-center px-2 text-sm text-muted">is</div>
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
			{:else if row.rule.field === 'artist_taste'}
				<SelectField
					label="{ruleLabel} in my taste value"
					bare
					size="sm"
					class="w-full"
					options={favoriteValueOptions}
					bind:value={
						() => (row.rule.field === 'artist_taste' && row.rule.op === 'is_not' ? 'no' : 'yes'),
						handleTasteChange
					}
				/>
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
			{:else if row.rule.field === 'album_artist'}
				<LibraryArtistPicker
					artistId={row.rule.artist_id}
					selectedArtist={row.rule.artist_id ? (artistCache[row.rule.artist_id] ?? null) : null}
					scope="all"
					countKind="tracks"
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
			{:else if row.rule.field === 'date_added'}
				<NumberField
					label="{ruleLabel} days"
					bare
					nullable
					size="sm"
					min={MIN_RECENCY_DAYS}
					max={MAX_RECENCY_DAYS}
					step={1}
					unit="days"
					placeholder="30"
					{error}
					class="w-full"
					bind:value={
						() => (row.rule.field === 'date_added' ? row.rule.days : null),
						handleDateAddedDaysChange
					}
				/>
			{:else if row.rule.field === 'duration'}
				{#if row.rule.op === 'between'}
					<div class="flex items-start gap-2">
						<DurationInput
							label="{ruleLabel} start length"
							value={row.rule.min ?? null}
							placeholder="3:00"
							{error}
							onchange={handleDurationMinChange}
						/>
						<span class="shrink-0 pt-2 text-xs text-muted">to</span>
						<DurationInput
							label="{ruleLabel} end length"
							value={row.rule.max ?? null}
							placeholder="10:00"
							{error}
							onchange={handleDurationMaxChange}
						/>
					</div>
				{:else}
					<DurationInput
						label="{ruleLabel} length"
						value={row.rule.value ?? null}
						placeholder="3:00"
						{error}
						onchange={handleDurationValueChange}
					/>
				{/if}
			{:else if row.rule.field === 'lossless'}
				<SegmentedChoice
					label="{ruleLabel} lossless value"
					size="sm"
					options={yesNoOptions}
					bind:value={
						() => (row.rule.field === 'lossless' && row.rule.value ? 'yes' : 'no'),
						handleLosslessChange
					}
				/>
			{:else if row.rule.field === 'sound_tag'}
				<SelectField
					label="{ruleLabel} sound tag"
					bare
					size="sm"
					class="w-full"
					options={soundTagOptions}
					bind:value={
						() => (row.rule.field === 'sound_tag' ? row.rule.value : 'mellow'),
						handleSoundTagValueChange
					}
				/>
			{:else if isMasteringNumberRule(row.rule)}
				{@const mRule = row.rule}
				{@const mField = mRule.field}
				{@const spec = MASTERING_SPECS[mField]}
				{#if mRule.op === 'between'}
					<div class="flex items-center gap-2">
						<NumberField
							label="{ruleLabel} minimum {spec.label}"
							bare
							nullable
							size="sm"
							min={spec.min}
							max={spec.max}
							step={1}
							unit={spec.unit}
							placeholder={String(spec.defMin)}
							{error}
							class="min-w-0 flex-1"
							bind:value={
								() => (row.rule.field === mField ? (row.rule.min ?? null) : null),
								(v) => handleMasteringMinChange(mField, v)
							}
						/>
						<span class="shrink-0 text-xs text-muted">to</span>
						<NumberField
							label="{ruleLabel} maximum {spec.label}"
							bare
							nullable
							size="sm"
							min={spec.min}
							max={spec.max}
							step={1}
							unit={spec.unit}
							placeholder={String(spec.defMax)}
							{error}
							class="min-w-0 flex-1"
							bind:value={
								() => (row.rule.field === mField ? (row.rule.max ?? null) : null),
								(v) => handleMasteringMaxChange(mField, v)
							}
						/>
					</div>
				{:else}
					<NumberField
						label="{ruleLabel} {spec.label}"
						bare
						nullable
						size="sm"
						min={spec.min}
						max={spec.max}
						step={1}
						unit={spec.unit}
						placeholder={String(spec.def)}
						{error}
						class="w-full"
						bind:value={
							() => (row.rule.field === mField ? (row.rule.value ?? null) : null),
							(v) => handleMasteringValueChange(mField, v)
						}
					/>
				{/if}
			{:else if row.rule.field === 'audio_health'}
				<SelectField
					label="{ruleLabel} audio health"
					bare
					size="sm"
					class="w-full"
					options={audioHealthOptions}
					bind:value={
						() => (row.rule.field === 'audio_health' ? row.rule.value : 'verified_lossless'),
						handleAudioHealthChange
					}
				/>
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
	{:else if row.rule.field === 'sound_tag' && integrations.current.loaded && !integrations.current.sound_analysis}
		<Card variant="note" padding="sm" class="mt-2 text-xs">
			Sound analysis is turned off on this server. Sound tag rules match tracks once it is enabled.
		</Card>
	{/if}

	{#if error}
		<p class="mt-2 text-xs text-error" role="alert">{error}</p>
	{/if}
</div>
