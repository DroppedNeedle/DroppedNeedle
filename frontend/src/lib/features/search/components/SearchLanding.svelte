<!--
	Expressive empty landing for /search (and empty search buckets): an on-page
	search bar claiming bare `/` without interfering with Cmd/Ctrl+K quick jump,
	per-user recent searches (only shown when real history exists), a catalogue
	index explaining what search accepts, and direct links into Library, Discover,
	Following, and Playlists.
-->
<script lang="ts">
	import { goto } from '$app/navigation';
	import {
		ArrowUpRight,
		ClipboardPaste,
		Clock,
		Compass,
		Disc3,
		FingerprintPattern,
		Library,
		Link2,
		ListMusic,
		Search,
		Users,
		X
	} from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import { recentSearches } from '$lib/features/search/state/recentSearches.svelte';
	import { isLinkQuery } from '$lib/features/search/components/searchStatus';
	import { withBasePath } from '$lib/utils/basePath';
	import {
		hasOpenDialog,
		hasShortcutModifier,
		isTypingOrScopedTarget,
		resolveEventTarget
	} from '$lib/utils/keyboard';

	interface Props {
		bucket?: 'all' | 'artists' | 'albums' | 'tracks' | 'labels';
	}

	let { bucket = 'all' }: Props = $props();

	let query = $state('');
	let inputEl = $state<HTMLInputElement | null>(null);
	let activeHint = $state<string | null>(null);

	const canPaste = typeof navigator !== 'undefined' && Boolean(navigator.clipboard?.readText);

	const acceptedEntries = [
		{
			id: 'catalog',
			icon: Disc3,
			title: 'Artists, albums, songs and labels',
			detail: 'Search your library and MusicBrainz together.',
			placeholder: 'Type an artist, album, song or label'
		},
		{
			id: 'mbid',
			icon: FingerprintPattern,
			title: 'MusicBrainz IDs',
			detail: 'Paste a release, release-group, or artist MBID.',
			placeholder: 'Paste a MusicBrainz ID (UUID)'
		},
		{
			id: 'links',
			icon: Link2,
			title: 'Music links',
			detail: 'Paste a Spotify, MusicBrainz, ListenBrainz, or YouTube link.',
			placeholder: 'Paste a Spotify, MusicBrainz, ListenBrainz, or YouTube URL'
		}
	] as const;

	const quickRoutes = [
		{
			href: '/library',
			icon: Library,
			title: 'Library',
			detail: 'Albums, artists, and tracks you already hold.'
		},
		{
			href: '/discover',
			icon: Compass,
			title: 'Discover',
			detail: 'Weekly picks, new releases, and sound matches.'
		},
		{
			href: '/following',
			icon: Users,
			title: 'Following',
			detail: 'Artists you follow and upcoming releases.'
		},
		{
			href: '/playlists',
			icon: ListMusic,
			title: 'Playlists',
			detail: 'Made for you, smart mixes, and saved lists.'
		}
	] as const;

	const currentPlaceholder = $derived(
		acceptedEntries.find((entry) => entry.id === activeHint)?.placeholder ??
			'Search artists, albums, songs, labels, MBID, or paste a link'
	);

	function targetHref(term: string): string {
		const path = bucket === 'all' || isLinkQuery(term) ? '/search' : `/search/${bucket}`;
		return withBasePath(`${path}?q=${encodeURIComponent(term)}`);
	}

	function submitSearch(raw: string): void {
		const trimmed = raw.trim();
		if (!trimmed) {
			inputEl?.focus();
			return;
		}
		recentSearches.record(trimmed);
		void goto(targetHref(trimmed));
	}

	function handleSubmit(e: SubmitEvent): void {
		e.preventDefault();
		submitSearch(query);
	}

	function focusSearchInput(hintId?: string): void {
		if (hintId) activeHint = hintId;
		inputEl?.focus();
	}

	async function pasteAndSearch(): Promise<void> {
		let text: string;
		try {
			text = (await navigator.clipboard.readText()).trim();
		} catch {
			return;
		}
		if (!text) return;
		query = text;
		submitSearch(text);
	}

	function handleWindowKeydown(e: KeyboardEvent): void {
		if (
			e.defaultPrevented ||
			e.repeat ||
			e.key !== '/' ||
			hasShortcutModifier(e) ||
			hasOpenDialog() ||
			isTypingOrScopedTarget(resolveEventTarget(e))
		) {
			return;
		}
		e.preventDefault();
		inputEl?.focus();
		inputEl?.select();
	}
</script>

<svelte:window onkeydown={handleWindowKeydown} />

<div class="space-y-6 pt-4" data-keyboard-keys="/">
	<section
		aria-label="Search catalog"
		class="rounded-box border border-line bg-base-200 p-4 sm:p-5"
	>
		<form class="flex flex-col gap-3 sm:flex-row sm:items-center" onsubmit={handleSubmit}>
			<div class="relative min-w-0 flex-1">
				<Input
					bind:ref={inputEl}
					bind:value={query}
					type="search"
					icon={Search}
					label="Search artists, albums, songs, labels, MBID, or link"
					placeholder={currentPlaceholder}
					autocomplete="off"
					spellcheck="false"
					class="min-h-11 w-full {canPaste && !query ? 'pr-12' : ''}"
				/>
				{#if canPaste && !query}
					<IconButton
						label="Paste a link and search"
						icon={ClipboardPaste}
						size="sm"
						shape="square"
						class="absolute top-1/2 right-1.5 -translate-y-1/2 max-sm:min-h-11 max-sm:min-w-11"
						onclick={pasteAndSearch}
					/>
				{/if}
			</div>
			<Button type="submit" variant="primary" size="display-sm" class="min-h-11 shrink-0 sm:px-6">
				Search
			</Button>
		</form>
		<p class="mt-2.5 font-mono text-xs tracking-wide text-muted">
			Press / to focus search - Cmd/Ctrl+K for quick jump
		</p>
	</section>

	{#if recentSearches.items.length > 0}
		<section
			aria-label="Recent searches"
			class="rounded-box border border-line bg-base-200 p-4 sm:p-5"
		>
			<div class="mb-3 flex items-center justify-between gap-3">
				<div class="flex items-center gap-2">
					<Clock class="size-4 shrink-0 text-muted" aria-hidden="true" />
					<h2 class="font-mono text-xs font-semibold tracking-[0.18em] text-muted uppercase">
						Recent searches
					</h2>
				</div>
				<Button
					variant="ghost"
					size="xs"
					class="min-h-11 px-3 sm:min-h-8"
					onclick={() => recentSearches.clear()}
				>
					Clear recent
				</Button>
			</div>
			<ul class="flex flex-wrap gap-2">
				{#each recentSearches.items as term (term)}
					<li
						class="flex max-w-full items-center overflow-hidden rounded-full border border-edge bg-base-100"
					>
						<button
							type="button"
							class="flex min-h-11 min-w-0 cursor-pointer items-center gap-2 py-2 pr-2 pl-3.5 text-left text-sm font-medium text-base-content transition-colors hover:bg-neutral focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-focus sm:min-h-9"
							onclick={() => submitSearch(term)}
						>
							<span class="truncate">{term}</span>
						</button>
						<button
							type="button"
							class="grid min-h-11 min-w-11 shrink-0 cursor-pointer place-items-center border-l border-line text-muted transition-colors hover:bg-neutral hover:text-base-content focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-focus sm:min-h-9 sm:min-w-9"
							aria-label="Remove {term} from recent searches"
							onclick={() => recentSearches.remove(term)}
						>
							<X class="size-3.5" aria-hidden="true" />
						</button>
					</li>
				{/each}
			</ul>
		</section>
	{/if}

	<div class="grid gap-5 lg:grid-cols-[minmax(0,1.15fr)_minmax(0,0.85fr)]">
		<section
			aria-labelledby="search-catalogue-index"
			class="rounded-box border border-line bg-base-200 p-5 sm:p-6"
		>
			<p class="font-mono text-xs font-semibold tracking-[0.2em] text-muted uppercase">
				Catalogue index
			</p>
			<h2
				id="search-catalogue-index"
				class="mt-1 font-display text-2xl leading-none text-title uppercase"
			>
				What you can search
			</h2>
			<div class="mt-4 grid gap-2.5">
				{#each acceptedEntries as entry (entry.id)}
					{@const EntryIcon = entry.icon}
					<button
						type="button"
						class="flex min-h-11 w-full cursor-pointer items-start gap-3 rounded-field border p-3.5 text-left transition-colors hover:bg-neutral focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus {activeHint ===
						entry.id
							? 'border-action-edge bg-selected'
							: 'border-line bg-base-100'}"
						onclick={() => focusSearchInput(entry.id)}
					>
						<span
							class="mt-0.5 grid size-9 shrink-0 place-items-center rounded-field border border-line bg-base-200 text-primary"
							aria-hidden="true"
						>
							<EntryIcon class="size-4" />
						</span>
						<span class="min-w-0 flex-1">
							<span class="block text-sm font-semibold text-base-content">{entry.title}</span>
							<span class="mt-0.5 block text-sm text-muted">{entry.detail}</span>
						</span>
					</button>
				{/each}
			</div>
		</section>

		<section
			aria-labelledby="search-quick-ways"
			class="rounded-box border border-line bg-base-200 p-5 sm:p-6"
		>
			<p class="font-mono text-xs font-semibold tracking-[0.2em] text-muted uppercase">Browse</p>
			<h2
				id="search-quick-ways"
				class="mt-1 font-display text-2xl leading-none text-title uppercase"
			>
				Quick ways in
			</h2>
			<nav aria-label="Quick ways in" class="mt-4 grid gap-2.5">
				{#each quickRoutes as route (route.href)}
					{@const RouteIcon = route.icon}
					<a
						href={withBasePath(route.href)}
						class="group flex min-h-11 items-center gap-3 rounded-field border border-line bg-base-100 p-3.5 transition-colors hover:bg-neutral focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus"
					>
						<span
							class="grid size-9 shrink-0 place-items-center rounded-field border border-line bg-base-200 text-primary"
							aria-hidden="true"
						>
							<RouteIcon class="size-4" />
						</span>
						<span class="min-w-0 flex-1">
							<span class="block text-sm font-semibold text-base-content">{route.title}</span>
							<span class="mt-0.5 block text-sm text-muted">{route.detail}</span>
						</span>
						<ArrowUpRight
							class="size-4 shrink-0 text-muted transition-colors group-hover:text-base-content"
							aria-hidden="true"
						/>
					</a>
				{/each}
			</nav>
		</section>
	</div>
</div>
