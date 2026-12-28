<script lang="ts">
	import { Search, X, ArrowDown } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import { count } from '$lib/utils/formatting';

	interface Props {
		searchQuery: string;
		onSearchInput?: () => void;
		placeholder?: string;
		ariaLabel?: string;
		sortOptions?: { value: string; label: string }[];
		sortBy?: string;
		onSortChange?: (value: string) => void;
		sortOrder?: string;
		onToggleSortOrder?: () => void;
		ascValue?: string;
		genres?: string[];
		selectedGenre?: string;
		onGenreChange?: (value: string) => void;
		moods?: string[];
		selectedMood?: string;
		onMoodChange?: (value: string) => void;
		moodLabel?: string;
		decades?: string[];
		selectedDecade?: string;
		onDecadeChange?: (value: string) => void;
		tags?: string[];
		selectedTag?: string;
		onTagChange?: (value: string) => void;
		resultCount?: number | null;
		loading?: boolean;
	}

	let {
		searchQuery = $bindable(),
		onSearchInput,
		placeholder = 'Search albums',
		ariaLabel = 'Search albums',
		sortOptions,
		sortBy,
		onSortChange,
		sortOrder,
		onToggleSortOrder,
		ascValue = 'asc',
		genres,
		selectedGenre,
		onGenreChange,
		moods,
		selectedMood,
		onMoodChange,
		moodLabel = 'Mood',
		decades,
		selectedDecade,
		onDecadeChange,
		tags,
		selectedTag,
		onTagChange,
		resultCount,
		loading = false
	}: Props = $props();

	let isSearching = $derived(searchQuery.trim().length > 0);
	let hasSortControls = $derived(sortOptions && sortOptions.length > 0);
	let hasGenreFilter = $derived(genres && genres.length > 0);
	let hasMoodFilter = $derived(moods && moods.length > 0);
	let hasDecadeChips = $derived(decades && decades.length > 0);
	let hasTagChips = $derived(tags && tags.length > 0);
	let hasSecondRow = $derived(
		hasSortControls || hasGenreFilter || hasMoodFilter || resultCount != null
	);
	let isAscending = $derived(sortOrder === ascValue);

	const genreOptions = $derived([
		{ value: '', label: 'All genres' },
		...(genres ?? []).map((genre) => ({ value: genre, label: genre }))
	]);
	const moodOptions = $derived([
		{ value: '', label: `All ${moodLabel.toLowerCase()}s` },
		...(moods ?? []).map((mood) => ({ value: mood, label: mood }))
	]);

	function clearSearch(): void {
		searchQuery = '';
		onSearchInput?.();
	}
</script>

<div class="mb-6">
	<div class="lfb-search relative">
		<Input
			icon={Search}
			label={ariaLabel}
			{placeholder}
			class="w-full pr-12"
			bind:value={searchQuery}
			oninput={() => onSearchInput?.()}
		/>
		{#if isSearching}
			<IconButton
				size="sm"
				icon={X}
				label="Clear search"
				class="lfb-clear absolute right-2 top-1/2 -translate-y-1/2"
				onclick={clearSearch}
			/>
		{/if}
	</div>

	{#if hasSecondRow}
		<div class="lfb-controls mt-3 flex flex-wrap items-center gap-2.5">
			{#if hasSortControls}
				<SelectField
					bare
					size="sm"
					label="Sort by"
					class="max-w-full"
					options={sortOptions!}
					bind:value={() => sortBy ?? sortOptions![0]?.value ?? '', (next) => onSortChange?.(next)}
				/>
				<IconButton
					variant="neutral"
					size="sm"
					icon={ArrowDown}
					label={isAscending ? 'Switch to descending sort' : 'Switch to ascending sort'}
					class={isAscending ? '' : '[&_svg]:rotate-180'}
					onclick={() => onToggleSortOrder?.()}
				/>
			{/if}

			{#if hasGenreFilter}
				<SelectField
					bare
					size="sm"
					label="Filter by genre"
					class="max-w-full"
					options={genreOptions}
					bind:value={() => selectedGenre ?? '', (next) => onGenreChange?.(next)}
				/>
			{/if}

			{#if hasMoodFilter}
				<SelectField
					bare
					size="sm"
					label="Filter by {moodLabel.toLowerCase()}"
					class="max-w-full"
					options={moodOptions}
					bind:value={() => selectedMood ?? '', (next) => onMoodChange?.(next)}
				/>
			{/if}

			{#if resultCount != null && !loading}
				<span class="font-mono text-xs tracking-wider text-muted uppercase tabular-nums">
					{count(resultCount, 'result', 'results')}
				</span>
			{/if}
		</div>
	{/if}

	{#if hasDecadeChips}
		<div class="flex flex-wrap gap-2 mt-3" role="group" aria-label="Filter by decade">
			{@render chip('All', selectedDecade === '', () => onDecadeChange?.(''))}
			{#each decades! as decade (decade)}
				{@render chip(decade, selectedDecade === decade, () => onDecadeChange?.(decade))}
			{/each}
		</div>
	{/if}

	{#if hasTagChips}
		<div class="flex flex-wrap gap-2 mt-3" role="group" aria-label="Filter by tag">
			{@render chip('All tags', selectedTag === '', () => onTagChange?.(''))}
			{#each tags! as tag (tag)}
				{@render chip(tag, selectedTag === tag, () => onTagChange?.(tag))}
			{/each}
		</div>
	{/if}
</div>

{#snippet chip(text: string, selected: boolean, onclick: () => void)}
	<Button
		variant={selected ? 'primary' : 'neutral'}
		size="xs"
		pill
		aria-pressed={selected}
		class="lfb-chip"
		{onclick}
	>
		{text}
	</Button>
{/snippet}

<style>
	@media (pointer: coarse) {
		.lfb-search :global(.input) {
			--size: 2.75rem;
			min-height: 2.75rem;
			padding-right: 3.5rem;
		}
		.lfb-search :global(.lfb-clear),
		.lfb-controls :global(.btn) {
			--size: 2.75rem;
			min-width: 2.75rem;
			min-height: 2.75rem;
		}
		.lfb-controls :global(.select) {
			--size: 2.75rem;
			min-height: 2.75rem;
		}
		:global(.lfb-chip) {
			--size: 2.75rem;
			min-height: 2.75rem;
			padding-inline: 0.875rem;
		}
	}
</style>
