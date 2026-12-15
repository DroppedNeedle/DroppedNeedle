<script lang="ts">
	import { getLibraryGenresQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
	import Input from '$lib/ui/Input.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';

	let {
		value,
		onSelect,
		label = 'Genre'
	}: { label?: string; value: string; onSelect: (name: string) => void } = $props();
	let search = $state('');
	const genres = getLibraryGenresQuery();
	const items = $derived(genres.data ?? []);

	function searchText(text: string): string {
		return text.normalize('NFKD').replace(/\p{M}/gu, '').toLowerCase().trim().replace(/\s+/g, ' ');
	}

	const selected = $derived(
		items.find(({ name }) => searchText(name) === searchText(value))?.name ?? value
	);
	const needle = $derived(searchText(search));
	const matches = $derived(
		items.filter(({ name }) => name === selected || searchText(name).includes(needle))
	);
	const options = $derived([
		{ value: '', label: 'Choose a genre' },
		...(selected && !items.some(({ name }) => name === selected)
			? [{ value: selected, label: selected }]
			: []),
		...matches.map(({ name, track_count }) => ({
			value: name,
			label: `${name} · ${track_count} ${track_count === 1 ? 'track' : 'tracks'}`
		}))
	]);
</script>

<div class="grid gap-2">
	<Input
		label="Search library genres for {label}"
		type="search"
		bind:value={search}
		class="w-full"
	/>
	<SelectField {label} size="sm" {options} bind:value={() => selected, onSelect} />
	{#if genres.isError}
		<p class="text-sm text-error" role="status">Could not load library genres.</p>
	{:else if genres.isPending}
		<p class="text-sm text-muted" role="status">Loading genres…</p>
	{:else if !matches.some(({ name }) => searchText(name).includes(needle))}
		<p class="text-sm text-muted" role="status">No genres found.</p>
	{/if}
</div>
