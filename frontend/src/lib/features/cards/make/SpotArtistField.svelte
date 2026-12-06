<!--
	One artist setting of a spot: a search over the library's album artists
	and the pick. Each artist setting has its own search, and the artist it
	holds stays listed whatever is typed.
-->
<script lang="ts">
	import { Search } from 'lucide-svelte';
	import { getLibraryArtistDetailQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
	import { getArtistChoicesQuery } from '$lib/features/home/queries/widgetData.svelte';
	import Input from '$lib/ui/Input.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';

	interface Props {
		label: string;
		/** The artist's id, or nothing. */
		value: string;
		/** The artist picked, with their name as listed. */
		onchange: (artistId: string, name: string) => void;
	}

	let { label, value, onchange }: Props = $props();

	let search = $state('');
	let query = $state('');
	$effect(() => {
		const typed = search;
		const timer = setTimeout(() => (query = typed), 250);
		return () => clearTimeout(timer);
	});
	const artists = getArtistChoicesQuery(
		() => query,
		() => true
	);
	const chosen = getLibraryArtistDetailQuery(() => value);
	const options = $derived.by(() => {
		const listed = (artists.data ?? []).map((artist) => ({ value: artist.id, label: artist.name }));
		const held = chosen.data;
		const kept =
			held && value && !listed.some((option) => option.value === value)
				? [{ value, label: held.name }]
				: [];
		return [
			{ value: '', label: artists.isPending ? 'Loading artists' : 'Pick an artist' },
			...kept,
			...listed
		];
	});
</script>

<div class="dn-spot-artist">
	<Input
		label="Find an artist for {label}"
		icon={Search}
		placeholder="Find an artist"
		bind:value={search}
	/>
	<SelectField
		{label}
		{options}
		help="From your library."
		bind:value={
			() => value,
			(next: string) => onchange(next, options.find((option) => option.value === next)?.label ?? '')
		}
	/>
</div>

<style>
	.dn-spot-artist {
		display: grid;
		gap: 0.5rem;
	}
</style>
