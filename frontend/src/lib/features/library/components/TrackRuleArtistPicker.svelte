<script lang="ts">
	import { createQuery } from '@tanstack/svelte-query';
	import { Search } from 'lucide-svelte';
	import {
		getLibraryArtistDetailQuery,
		libraryArtistBlockQueryOptions
	} from '$lib/features/library/queries/LibraryQueries.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Input from '$lib/ui/Input.svelte';

	let { value, onSelect }: { value: string; onSelect: (id: string) => void } = $props();

	let typed = $state('');
	let search = $state('');
	let selectedName = $state('');
	const detail = getLibraryArtistDetailQuery(() => value);
	const matches = createQuery(() => ({
		...libraryArtistBlockQueryOptions(authStore.user?.id, { limit: 8, q: search }, 0),
		enabled: !value && !!search
	}));

	$effect(() => {
		const term = typed.trim();
		const timer = setTimeout(() => (search = term), 250);
		return () => clearTimeout(timer);
	});
</script>

{#if value}
	<div class="flex items-center justify-between gap-2 rounded-lg border border-line px-3 py-1">
		<span class="min-w-0 break-words">
			{detail.data?.name ??
				(selectedName || (detail.isError ? 'Artist unavailable' : 'Loading artist…'))}
		</span>
		<Button
			variant="ghost"
			size="sm"
			onclick={() => {
				typed = '';
				search = '';
				selectedName = '';
				onSelect('');
			}}
		>
			Change artist
		</Button>
	</div>
{:else}
	<Input
		bind:value={() => typed, (value) => (typed = String(value ?? ''))}
		type="search"
		label="Search library artists"
		placeholder="Search library artists…"
		maxlength={128}
		icon={Search}
		class="w-full"
	/>
	{#if search && search === typed.trim()}
		{#if matches.isPending}
			<p class="mt-1 text-sm text-muted" role="status">Searching artists…</p>
		{:else if matches.isError}
			<p class="mt-1 text-sm text-error" role="status">Could not load matching artists.</p>
		{:else if !matches.data?.items.length}
			<p class="mt-1 text-sm text-muted" role="status">No artists found.</p>
		{:else}
			<ul class="mt-1 max-h-44 overflow-auto rounded-lg border border-line">
				{#each matches.data.items as artist (artist.id)}
					<li>
						<Button
							variant="ghost"
							size="sm"
							class="w-full justify-start"
							onclick={() => {
								selectedName = artist.name;
								onSelect(artist.id);
							}}
						>
							{artist.name}
							{#if artist.disambiguation}<span class="text-muted">
									({artist.disambiguation})
								</span>{/if}
						</Button>
					</li>
				{/each}
			</ul>
		{/if}
	{/if}
{/if}
