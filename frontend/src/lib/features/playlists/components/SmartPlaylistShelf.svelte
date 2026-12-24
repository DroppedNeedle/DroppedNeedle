<!--
	The person's smart playlists on the Playlists page, as rows like the
	page's other lists. With none saved, only the heading and its button
	show.
-->
<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { untrack } from 'svelte';
	import { Plus } from 'lucide-svelte';
	import {
		curatedSoundTagLabel,
		isCuratedSoundTag,
		type CuratedSoundTag,
		type SmartPlaylistSeed
	} from '$lib/features/library/state/rules/types';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SectionHead from '$lib/ui/SectionHead.svelte';
	import { getSmartPlaylistsQuery } from '../queries/smart.svelte';
	import PlaylistRowSkeleton from './PlaylistRowSkeleton.svelte';
	import SmartPlaylistEditor from './SmartPlaylistEditor.svelte';
	import SmartPlaylistRow from './SmartPlaylistRow.svelte';

	const lists = getSmartPlaylistsQuery();
	let creating = $state(false);
	let editorSeed = $state<SmartPlaylistSeed | undefined>(undefined);

	// Deep-link from /sound?tab=tags ("New Smart Playlist"): `?sound_tag=mellow,instrumental`
	// opens the Smart Playlist editor pre-seeded with those Sound tag rules.
	let handledSoundTagsParam = '';
	$effect(() => {
		const raw = page.url.searchParams.get('sound_tag');
		if (!raw || raw === handledSoundTagsParam) return;
		const parsed = raw
			.split(',')
			.map((slug) => slug.trim())
			.filter((slug, index, all): slug is CuratedSoundTag => {
				return isCuratedSoundTag(slug) && all.indexOf(slug) === index;
			})
			.slice(0, 3);
		handledSoundTagsParam = raw;
		const nextUrl = new URL(untrack(() => page.url));
		nextUrl.searchParams.delete('sound_tag');
		void goto(nextUrl, { replaceState: true, noScroll: true, keepFocus: true });
		if (parsed.length === 0) return;
		editorSeed = {
			name: parsed.map((tag) => curatedSoundTagLabel(tag)).join(' + '),
			ruleGroup: {
				match: 'all',
				rules: parsed.map((tag) => ({ field: 'sound_tag', op: 'is', value: tag }))
			},
			artists: {},
			favoritesActive: false,
			hasUnsavedToolbarFilters: false
		};
		creating = true;
	});

	function openFreshEditor() {
		editorSeed = undefined;
		creating = true;
	}

	function closeEditor() {
		creating = false;
		editorSeed = undefined;
	}
</script>

<section aria-label="Smart playlists">
	<SectionHead title="Smart playlists">
		{#snippet chips()}
			{#if lists.data?.length}
				<span class="pl-smart-count">{lists.data.length}</span>
			{/if}
		{/snippet}
		{#snippet actions()}
			<Button
				variant="outline"
				size="sm"
				icon={Plus}
				class="max-sm:hidden"
				onclick={openFreshEditor}
			>
				New smart playlist
			</Button>
			<IconButton
				variant="outline"
				size="sm"
				icon={Plus}
				label="New smart playlist"
				class="sm:hidden"
				onclick={openFreshEditor}
			/>
		{/snippet}
	</SectionHead>
	<QueryBoundary query={lists} what="your smart playlists">
		{#snippet loading()}
			<div class="pl-smart-rows" role="status" aria-label="Loading smart playlists">
				<PlaylistRowSkeleton />
				<PlaylistRowSkeleton />
			</div>
		{/snippet}
		{#snippet children(items)}
			{#if items.length > 0}
				<div class="pl-smart-rows">
					{#each items as playlist (playlist.id)}
						<SmartPlaylistRow {playlist} />
					{/each}
				</div>
			{/if}
		{/snippet}
	</QueryBoundary>
</section>
{#if creating}
	<SmartPlaylistEditor seed={editorSeed} onclose={closeEditor} />
{/if}

<style>
	.pl-smart-count {
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 700;
		letter-spacing: 0.12em;
		color: var(--dn-muted);
	}

	/* the page's row grid: one across a phone, up to four on a wide screen */
	.pl-smart-rows {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 0.375rem 0.75rem;
	}
	@media (min-width: 768px) {
		.pl-smart-rows {
			grid-template-columns: repeat(2, minmax(0, 1fr));
		}
	}
	@media (min-width: 1100px) {
		.pl-smart-rows {
			grid-template-columns: repeat(3, minmax(0, 1fr));
		}
	}
	@media (min-width: 1400px) {
		.pl-smart-rows {
			grid-template-columns: repeat(4, minmax(0, 1fr));
		}
	}
</style>
