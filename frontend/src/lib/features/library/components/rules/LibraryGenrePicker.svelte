<script lang="ts">
	import { Search } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import Input from '$lib/ui/Input.svelte';
	import NameTag from '$lib/ui/NameTag.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import {
		getLibraryGenresQuery,
		type GenreView
	} from '$lib/features/library/queries/LibraryQueries.svelte';

	interface Props {
		value: string;
		countKind?: 'tracks' | 'albums';
		error?: boolean;
		onselect: (genre: string) => void;
		onclear: () => void;
	}

	let { value, countKind = 'tracks', error = false, onselect, onclear }: Props = $props();

	let searchText = $state('');

	const hasValue = $derived(value.trim().length > 0);
	const genresQuery = getLibraryGenresQuery(() => !hasValue);

	function fold(text: string): string {
		return text
			.normalize('NFKD')
			.replace(/\p{Diacritic}/gu, '')
			.toLowerCase();
	}

	const eligibleGenres = $derived.by((): GenreView[] => {
		const items = genresQuery.data ?? [];
		if (countKind === 'albums') {
			return items
				.filter((genre) => genre.album_count > 0)
				.sort(
					(a, b) =>
						b.album_count - a.album_count ||
						a.name.localeCompare(b.name, undefined, { sensitivity: 'base' })
				);
		}
		return items.filter((genre) => genre.track_count > 0);
	});

	const filteredGenres = $derived.by((): GenreView[] => {
		const term = fold(searchText.trim());
		if (!term) return eligibleGenres;
		return eligibleGenres.filter((genre) => fold(genre.name).includes(term));
	});

	function pick(genreName: string) {
		searchText = '';
		onselect(genreName);
	}

	function formatCount(genre: GenreView): string {
		if (countKind === 'albums') {
			return `${genre.album_count.toLocaleString()} ${genre.album_count === 1 ? 'album' : 'albums'}`;
		}
		return `${genre.track_count.toLocaleString()} ${genre.track_count === 1 ? 'track' : 'tracks'}`;
	}
</script>

{#if hasValue}
	<div class="min-w-0">
		<NameTag surface="base" name={value} onremove={onclear} />
	</div>
{:else}
	<div class="min-w-0 space-y-1.5">
		<Input
			icon={Search}
			label="Search genres"
			placeholder="Search genres..."
			size="sm"
			class="w-full"
			{error}
			bind:value={searchText}
		/>
		<div class="overflow-hidden rounded-box border border-line bg-base-100">
			<QueryBoundary query={genresQuery} what="genres" isEmpty={() => eligibleGenres.length === 0}>
				{#snippet loading()}
					<div class="space-y-1 p-2" role="status" aria-label="Loading genres">
						<div class="skeleton h-9 w-full"></div>
						<div class="skeleton h-9 w-full"></div>
					</div>
				{/snippet}
				{#snippet failed(_err, retry)}
					<div class="flex items-center justify-between gap-2 px-3 py-2 text-xs text-error">
						<span>Couldn't load genres.</span>
						<Button variant="outline" size="xs" onclick={retry}>Retry</Button>
					</div>
				{/snippet}
				{#snippet empty()}
					<p class="px-3 py-2.5 text-xs text-muted">No genres in your library yet.</p>
				{/snippet}
				{#if filteredGenres.length === 0}
					<p class="px-3 py-2.5 text-xs text-muted">No matching genres.</p>
				{:else}
					<ul class="max-h-56 divide-y divide-line/60 overflow-y-auto">
						{#each filteredGenres as genre (genre.name)}
							<li>
								<button
									type="button"
									class="flex min-h-11 w-full cursor-pointer items-center justify-between gap-3 px-3 py-1.5 text-left transition-colors hover:bg-base-200 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-focus"
									onclick={() => pick(genre.name)}
								>
									<span class="truncate text-sm font-medium">{genre.name}</span>
									<span class="shrink-0 font-mono text-xs tabular-nums text-muted">
										{formatCount(genre)}
									</span>
								</button>
							</li>
						{/each}
					</ul>
				{/if}
			</QueryBoundary>
		</div>
	</div>
{/if}
