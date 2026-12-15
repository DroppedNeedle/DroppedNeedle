<script lang="ts">
	import { X } from 'lucide-svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import TrackRuleGenrePicker from '../TrackRuleGenrePicker.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import LibraryArtistPicker from './LibraryArtistPicker.svelte';
	import {
		defaultRuleForField,
		type ArtistOption,
		type MembershipOperator,
		type RatingOperator,
		type RuleDraftRow,
		type RuleEntity,
		type TrackRule
	} from '$lib/features/library/state/rules/types';

	interface Props {
		row: RuleDraftRow;
		index: number;
		entity?: RuleEntity;
		canRemove?: boolean;
		removeLockedReason?: string | null;
		artistCache?: Readonly<Record<string, ArtistOption>>;
		error?: string | null;
		onchange: (next: TrackRule) => void;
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

	const fieldOptions = $derived.by((): { value: TrackRule['field']; label: string }[] => {
		const base: { value: TrackRule['field']; label: string }[] = [
			{ value: 'rating', label: 'My rating' },
			{ value: 'favorite', label: 'Favourite' }
		];
		if (entity !== 'artists') {
			base.push(
				{ value: 'year', label: 'Release year' },
				{ value: 'artist', label: 'Artist' },
				{ value: 'genre', label: 'Genre' }
			);
		}
		if (entity === 'tracks')
			base.push(
				{ value: 'plays', label: 'My plays' },
				{ value: 'last_played', label: 'Last played' }
			);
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

	function handleFieldChange(nextField: TrackRule['field']) {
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

	const ruleLabel = $derived(`Rule ${index + 1}`);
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
			{:else if row.rule.field === 'last_played'}
				<SelectField
					label="{ruleLabel} last played operator"
					bare
					size="sm"
					class="w-full"
					options={[
						{ value: 'within', label: 'within' },
						{ value: 'older_than', label: 'not in the last' }
					]}
					bind:value={
						() => (row.rule.field === 'last_played' ? row.rule.op : 'within'),
						(op) => {
							if (row.rule.field === 'last_played' && (op === 'within' || op === 'older_than'))
								onchange({ ...row.rule, op });
						}
					}
				/>
			{:else if row.rule.field === 'year' || row.rule.field === 'plays'}
				<SelectField
					label="{ruleLabel} {row.rule.field} operator"
					bare
					size="sm"
					class="w-full"
					options={ratingOpOptions.filter((option) => option.value !== 'is_unrated')}
					bind:value={
						() => (row.rule.field === 'year' || row.rule.field === 'plays' ? row.rule.op : 'is'),
						(op) => {
							if (
								(row.rule.field === 'year' || row.rule.field === 'plays') &&
								(op === 'is' || op === 'at_least' || op === 'at_most')
							)
								onchange({ ...row.rule, op });
						}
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
			{/if}
		</div>

		<div class="min-w-0 space-y-1">
			{#if !(row.rule.field === 'rating' && row.rule.op === 'is_unrated')}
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
			{:else if row.rule.field === 'year' || row.rule.field === 'plays' || row.rule.field === 'last_played'}
				<Input
					type="number"
					label={row.rule.field === 'plays'
						? 'Play count'
						: row.rule.field === 'year'
							? 'Release year'
							: 'Days'}
					min={row.rule.field === 'plays' ? 0 : 1}
					max={row.rule.field === 'plays' ? 1000000 : row.rule.field === 'year' ? 9999 : 36500}
					size="sm"
					class="w-full"
					error={Boolean(error)}
					bind:value={
						() =>
							row.rule.field === 'year' ||
							row.rule.field === 'plays' ||
							row.rule.field === 'last_played'
								? row.rule.value
								: 0,
						(value) => {
							if (
								row.rule.field === 'year' ||
								row.rule.field === 'plays' ||
								row.rule.field === 'last_played'
							)
								onchange({ ...row.rule, value: Number(value) });
						}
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
				<TrackRuleGenrePicker
					label="{ruleLabel} genre"
					value={row.rule.value}
					onSelect={handleGenreValueChange}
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
	{/if}

	{#if error}
		<p class="mt-2 text-xs text-error" role="alert">{error}</p>
	{/if}
</div>
