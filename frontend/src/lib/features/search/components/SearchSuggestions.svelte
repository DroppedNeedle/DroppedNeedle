<script lang="ts">
	import PlaceMark from '$lib/features/album/components/PlaceMark.svelte';
	import { ClipboardPaste, Search } from 'lucide-svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import ArtistImage from '$lib/media/ArtistImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import type { SearchRemoteStatus, SuggestResult } from '$lib/features/search/queries/types';
	import { getSearchSuggestionsV3Query } from '$lib/features/search/queries/SearchV3Queries.svelte';
	import {
		imageMbid,
		isLocalOnlyRow,
		toSuggestResultsV1
	} from '$lib/features/search/queries/SearchV3Adapters';

	interface Props {
		query: string;
		onSearch: () => void;
		onSelect: (result: SuggestResult) => void;
		placeholder?: string;
		inputClass?: string;
		autofocus?: boolean;
		id?: string;
	}

	let {
		query = $bindable(),
		onSearch,
		onSelect,
		placeholder = 'Search...',
		inputClass = '',
		autofocus = false,
		id = 'suggest'
	}: Props = $props();

	const listboxId = $derived(`${id}-listbox`);

	let showDropdown = $state(false);
	let activeIndex = $state(-1);
	let debounceTimeout: ReturnType<typeof setTimeout>;
	let rootRef: HTMLDivElement;
	let debouncedQuery = $state('');
	let queryEnabled = $state(false);

	// The v3 suggest endpoint already merges the local catalog across buckets,
	// best first, so one call replaces the old remote-plus-two-local fan-out.
	// Track rows drop in the adapter, so over-fetch to keep five artist/album
	// rows in the dropdown.
	const SUGGEST_FETCH_LIMIT = 10;
	const SUGGEST_DISPLAY_LIMIT = 5;

	const suggestQuery = getSearchSuggestionsV3Query(
		() => debouncedQuery,
		() => queryEnabled,
		SUGGEST_FETCH_LIMIT
	);

	let suggestions = $derived(
		toSuggestResultsV1(suggestQuery.data?.results ?? []).slice(0, SUGGEST_DISPLAY_LIMIT)
	);
	let remoteStatus: SearchRemoteStatus = $derived(
		suggestQuery.isError ? 'error' : (suggestQuery.data?.status ?? 'ok')
	);
	let waitingForDebounce = $derived(
		showDropdown && query.trim().length >= 2 && debouncedQuery !== query.trim()
	);
	let loading = $derived(waitingForDebounce || (queryEnabled && suggestQuery.isFetching));
	const dropdownVisible = $derived(
		showDropdown && (suggestions.length > 0 || loading || remoteStatus !== 'ok')
	);
	const hasListbox = $derived(dropdownVisible && suggestions.length > 0);

	const activeDescendant = $derived(
		activeIndex >= 0 && activeIndex < suggestions.length ? `${id}-option-${activeIndex}` : undefined
	);

	function handleInput() {
		clearTimeout(debounceTimeout);
		queryEnabled = false;
		debouncedQuery = '';
		activeIndex = -1;

		const trimmed = query.trim();
		if (trimmed.length < 2) {
			showDropdown = false;
			return;
		}

		showDropdown = true;

		// Two-character queries stay local-only on the server; wait slightly longer
		// once remote MusicBrainz suggestions kick in at 3+ characters.
		const delayMs = trimmed.length >= 3 ? 425 : 200;
		debounceTimeout = setTimeout(() => {
			debouncedQuery = trimmed;
			queryEnabled = true;
		}, delayMs);
	}

	function closeDropdown() {
		showDropdown = false;
		queryEnabled = false;
		debouncedQuery = '';
		activeIndex = -1;
	}

	function handleSubmit(e: SubmitEvent) {
		e.preventDefault();
		closeDropdown();
		onSearch();
	}

	function handleSelect(result: SuggestResult) {
		closeDropdown();
		onSelect(result);
	}

	function handleViewAll() {
		closeDropdown();
		onSearch();
	}

	// A song link shared from another app searches as that song.
	const canPaste = typeof navigator !== 'undefined' && !!navigator.clipboard?.readText;

	async function pasteAndSearch() {
		let text: string;
		try {
			text = (await navigator.clipboard.readText()).trim();
		} catch {
			// The browser refused to read the clipboard: there is nothing to paste.
			return;
		}
		if (!text) return;
		query = text;
		closeDropdown();
		onSearch();
	}

	function handleKeydown(e: KeyboardEvent) {
		if (e.key === 'Escape') {
			if (showDropdown) {
				e.preventDefault();
				e.stopPropagation();
				showDropdown = false;
				queryEnabled = false;
				debouncedQuery = '';
				activeIndex = -1;
			}
			return;
		}

		if (!showDropdown || suggestions.length === 0) return;

		switch (e.key) {
			case 'ArrowDown':
				e.preventDefault();
				activeIndex = activeIndex < suggestions.length - 1 ? activeIndex + 1 : 0;
				break;
			case 'ArrowUp':
				e.preventDefault();
				activeIndex = activeIndex > 0 ? activeIndex - 1 : suggestions.length - 1;
				break;
			case 'Home':
				if (activeIndex >= 0) {
					e.preventDefault();
					activeIndex = 0;
				}
				break;
			case 'End':
				if (activeIndex >= 0) {
					e.preventDefault();
					activeIndex = suggestions.length - 1;
				}
				break;
			case 'Enter':
				if (activeIndex >= 0 && activeIndex < suggestions.length) {
					e.preventDefault();
					handleSelect(suggestions[activeIndex]);
				}
				break;
		}
	}

	function handleFocusOut(e: FocusEvent) {
		if (rootRef && !rootRef.contains(e.relatedTarget as Node)) {
			showDropdown = false;
		}
	}

	$effect(() => {
		if (!showDropdown) return;
		const handlePointerDown = (e: PointerEvent) => {
			if (rootRef && !rootRef.contains(e.target as Node)) {
				showDropdown = false;
			}
		};
		document.addEventListener('pointerdown', handlePointerDown);
		return () => document.removeEventListener('pointerdown', handlePointerDown);
	});

	$effect(() => {
		return () => {
			clearTimeout(debounceTimeout);
		};
	});
</script>

<div bind:this={rootRef} class="relative w-full" onfocusout={handleFocusOut}>
	<form onsubmit={handleSubmit}>
		<div class="relative">
			<Input
				type="search"
				label="Search"
				icon={Search}
				{placeholder}
				bind:value={query}
				oninput={handleInput}
				onkeydown={handleKeydown}
				class="w-full {inputClass}"
				autocomplete="off"
				role="combobox"
				aria-expanded={dropdownVisible}
				aria-haspopup="listbox"
				aria-autocomplete="list"
				aria-controls={hasListbox ? listboxId : undefined}
				aria-activedescendant={activeDescendant}
				{autofocus}
			/>
			{#if loading}
				<span
					class="loading loading-spinner loading-sm pointer-events-none absolute right-3 top-1/2 -translate-y-1/2"
					aria-hidden="true"
				></span>
			{:else if canPaste && !query}
				<IconButton
					label="Paste a song link and search"
					icon={ClipboardPaste}
					size="sm"
					class="absolute right-1 top-1/2 -translate-y-1/2"
					onclick={pasteAndSearch}
				/>
			{/if}
		</div>
	</form>

	{#if dropdownVisible}
		<div
			class="absolute top-full left-0 right-0 z-60 mt-1 overflow-hidden rounded-box border border-edge bg-base-200 shadow-xl"
		>
			{#if hasListbox}
				<ul role="listbox" id={listboxId} aria-label="Search suggestions" class="space-y-0.5 p-1.5">
					{#each suggestions as result, i (result.musicbrainz_id)}
						<li
							role="option"
							id="{id}-option-{i}"
							aria-selected={i === activeIndex}
							class="flex cursor-pointer items-center gap-3 rounded-field border px-2.5 py-2 transition-colors {i ===
							activeIndex
								? 'border-action-edge bg-selected ring-1 ring-action-edge'
								: 'border-transparent hover:bg-base-300'}"
							onclick={() => handleSelect(result)}
							onkeydown={(e) => {
								if (e.key === 'Enter' || e.key === ' ') handleSelect(result);
							}}
							tabindex="-1"
						>
							{#if result.type === 'artist'}
								<ArtistImage
									mbid={imageMbid(result)}
									alt={result.title}
									size="full"
									requestSize={250}
									lazy={false}
									rounded="full"
									available={!isLocalOnlyRow(result)}
									className="w-10 h-10"
								/>
							{:else}
								<AlbumImage
									mbid={imageMbid(result)}
									alt={result.title}
									size="full"
									requestSize={250}
									lazy={false}
									rounded="sm"
									available={!isLocalOnlyRow(result)}
									retryOnError={false}
									className="w-10 h-10"
								/>
							{/if}
							<div class="flex-1 min-w-0">
								<div class="font-medium truncate">{result.title}</div>
								<div class="text-sm text-muted truncate">
									{#if result.type === 'album' && result.artist}
										{result.artist}
									{:else if result.type === 'artist'}
										Artist
									{/if}
									{#if result.year}
										&middot; {result.year}
									{/if}
									{#if result.disambiguation}
										({result.disambiguation})
									{/if}
								</div>
							</div>
							<div class="flex shrink-0 items-center gap-1.5">
								{#if result.type === 'album' && result.place && result.place !== 'yours'}
									<PlaceMark place={result.place} />
								{:else if result.in_library}
									<StatusChip tone="action" size="xs">In library</StatusChip>
								{/if}
								{#if result.requested}
									<StatusChip tone="info" size="xs">Requested</StatusChip>
								{/if}
							</div>
						</li>
					{/each}
				</ul>
			{/if}

			{#if loading && suggestions.length === 0}
				<div class="flex justify-center p-4" role="status" aria-busy="true">
					<span class="loading loading-spinner loading-md" aria-hidden="true"></span>
					<span class="sr-only">Loading suggestions</span>
				</div>
			{/if}

			{#if suggestions.length > 0 || (!loading && remoteStatus !== 'ok')}
				<div>
					{#if suggestions.length > 0}
						<div class="border-t border-line p-3 text-center">
							<button
								type="button"
								class="text-sm link link-hover text-muted"
								onclick={handleViewAll}
							>
								View all results
							</button>
						</div>
					{/if}

					{#if !loading && remoteStatus !== 'ok'}
						<div class="flex items-center justify-between gap-3 border-t border-line p-3 text-sm">
							<span>
								{remoteStatus === 'timeout'
									? 'Suggestions took too long.'
									: 'Some suggestions are unavailable.'}
							</span>
							<Button size="xs" onclick={() => suggestQuery.refetch()}>Retry</Button>
						</div>
					{/if}
				</div>
			{/if}
		</div>
	{/if}
</div>
