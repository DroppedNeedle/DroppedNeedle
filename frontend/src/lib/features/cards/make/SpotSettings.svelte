<!--
	One spot's settings, as its card declares them (six at most): a text,
	a number, a switch, a choice, or an artist, genre or playlist from the
	library. Each starts at the card's default. On the house layout only
	public playlists are offered. Each artist setting has its own search.
-->
<script lang="ts">
	import { getPlaylistListV3Query } from '$lib/features/playlists/queries/PlaylistV3Queries.svelte';
	import { getLibraryGenresQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
	import NumberField from '$lib/ui/NumberField.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import type { CardSettingSpec, CardSettingValue } from '../queries/cards.svelte';
	import { resolveCardSettings } from '../runtime/manifest';
	import SpotArtistField from './SpotArtistField.svelte';
	import { cleanSpotSettings } from './spotValues';

	interface Props {
		specs: readonly CardSettingSpec[];
		values: Record<string, CardSettingValue>;
		/** Placing on the house layout: everyone sees the spot. */
		house: boolean;
	}

	let { specs, values = $bindable(), house }: Props = $props();

	const has = (kind: CardSettingSpec['type']) => specs.some((spec) => spec.type === kind);
	const resolved = $derived(resolveCardSettings(specs, values));

	const genres = getLibraryGenresQuery(() => has('genre'));
	const playlists = getPlaylistListV3Query(() => has('playlist'));

	const genreOptions = $derived([
		{ value: '', label: genres.isPending ? 'Loading genres' : 'Pick a genre' },
		...(genres.data ?? []).map((genre) => ({ value: genre.name, label: genre.name }))
	]);
	const playlistOptions = $derived([
		{ value: '', label: playlists.isPending ? 'Loading playlists' : 'Pick a playlist' },
		...(playlists.data ?? []).flatMap((playlist) =>
			!playlist.is_redacted && 'name' in playlist && (!house || playlist.is_public)
				? [{ value: playlist.id, label: playlist.name }]
				: []
		)
	]);

	function set(id: string, value: CardSettingValue) {
		values = { ...values, [id]: value };
	}

	// a cleared or part-typed number falls back to the card's default
	function setNumber(spec: CardSettingSpec, next: number) {
		const rest = { ...values };
		delete rest[spec.id];
		const kept = cleanSpotSettings([spec], { [spec.id]: next });
		values = { ...rest, ...kept };
	}

	const text = (id: string) => String(resolved[id] ?? '');
</script>

<div class="dn-spot-settings">
	{#each specs as spec (spec.id)}
		{#if spec.type === 'text'}
			<TextField
				label={spec.label}
				bind:value={
					() => text(spec.id), (next: string) => set(spec.id, next.slice(0, spec.max_length ?? 140))
				}
			/>
		{:else if spec.type === 'number'}
			<NumberField
				label={spec.label}
				min={spec.min ?? undefined}
				max={spec.max ?? undefined}
				bind:value={() => Number(resolved[spec.id] ?? 0), (next: number) => setNumber(spec, next)}
			/>
		{:else if spec.type === 'switch'}
			<ToggleRow
				label={spec.label}
				bind:checked={() => resolved[spec.id] === true, (next: boolean) => set(spec.id, next)}
			/>
		{:else if spec.type === 'choice'}
			<SelectField
				label={spec.label}
				options={(spec.options ?? []).map((option) => ({ value: option, label: option }))}
				bind:value={() => text(spec.id), (next: string) => set(spec.id, next)}
			/>
		{:else if spec.type === 'artist'}
			<SpotArtistField
				label={spec.label}
				value={text(spec.id)}
				onchange={(next) => set(spec.id, next)}
			/>
		{:else if spec.type === 'genre'}
			<SelectField
				label={spec.label}
				options={genreOptions}
				bind:value={() => text(spec.id), (next: string) => set(spec.id, next)}
			/>
		{:else if spec.type === 'playlist'}
			<SelectField
				label={spec.label}
				options={playlistOptions}
				help={house ? 'Public playlists only on the house layout.' : undefined}
				bind:value={() => text(spec.id), (next: string) => set(spec.id, next)}
			/>
		{/if}
	{/each}
</div>

<style>
	.dn-spot-settings {
		display: grid;
		gap: 0.75rem;
		min-width: 0;
	}
</style>
