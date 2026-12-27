<!--
	The one place to see and change a library album's edition: the editions
	on the left, the selected one compared with the files on the right, and
	after a choice what happens next. It closes only when the person closes
	it. On a phone the list and the detail are two steps of one sheet.
	With `request`, for an album the library does not hold, it picks the
	edition a request gets: the same list, and the selected edition's tracks.
	Opened from another page (Check albums, a held download), its closing
	button says where it goes back to.
-->
<script lang="ts">
	import { onDestroy } from 'svelte';
	import type { AlbumView } from '$lib/features/library/queries/types';
	import { editionSheet, type EditionRequestPick } from './editionSheetState.svelte';
	import EditionCopyView from './EditionCopyView.svelte';
	import EditionRequestView from './EditionRequestView.svelte';

	interface Props {
		open: boolean;
		/** The album's library copies; the first is the one the page shows. */
		copies: AlbumView[];
		/** The release group the page shows, empty on a local album's page. */
		groupMbid: string;
		/** `movedTo` is the release group a choice moved the album to, if it did. */
		onclose?: (movedTo: string | null) => void;
		/** Pick the edition to request instead, for an album with no copies. */
		request?: EditionRequestPick;
		/** Names the closing button when the sheet was opened from another page. */
		backLabel?: string | null;
		/** A person settled the edition: confirmed it or chose one. */
		onsettled?: () => void;
		/** Fired when an immediate join retires the open copy into a surviving copy. */
		oncopychange?: (survivorAlbumId: string) => void;
		/** Opens the manual Merge dialog for admins from a blocked-join callout. */
		onmerge?: () => void;
		/** Opens the single-album Organize modal for admins from Next steps on a manual folder. */
		onorganizefiles?: (albumId: string) => void;
		/** Optional escape hatch for preview/review flows: keep the files' own tags and just file them. */
		onUseLocalTags?: () => Promise<void> | void;
	}

	let {
		open = $bindable(false),
		copies,
		groupMbid,
		onclose,
		request,
		backLabel = null,
		onsettled,
		oncopychange,
		onmerge,
		onorganizefiles,
		onUseLocalTags
	}: Props = $props();

	$effect(() => {
		editionSheet.open = open;
	});
	onDestroy(() => {
		if (open) editionSheet.open = false;
	});
</script>

{#if request}
	<EditionRequestView bind:open {groupMbid} {request} {onclose} />
{:else}
	<EditionCopyView
		bind:open
		{copies}
		{groupMbid}
		{onclose}
		{backLabel}
		{onsettled}
		{oncopychange}
		{onmerge}
		{onorganizefiles}
		{onUseLocalTags}
	/>
{/if}
