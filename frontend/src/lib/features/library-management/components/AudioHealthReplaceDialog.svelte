<!--
	Bulk Audio Health replacement confirmation on paper stock: exact track and
	grouped album search counts, up to six albums by name, any skipped counts,
	and the recycle-bin and incoming verification consequences. Single-track
	replacements start immediately and never open this dialog.
-->
<script lang="ts">
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import type { ReplaceDialogAlbumRow, ReplaceDialogSkipped } from './audioHealthPresentation';

	interface Props {
		open: boolean;
		trackCount: number;
		albumBreakdown: readonly ReplaceDialogAlbumRow[];
		skippedSummary?: ReplaceDialogSkipped | null;
		onconfirm: () => unknown;
	}

	let {
		open = $bindable(false),
		trackCount,
		albumBreakdown,
		skippedSummary = null,
		onconfirm
	}: Props = $props();

	const visibleAlbums = $derived(albumBreakdown.slice(0, 6));
	const extraAlbums = $derived(Math.max(0, albumBreakdown.length - visibleAlbums.length));

	const skippedParts = $derived.by(() => {
		if (!skippedSummary) return [];
		const parts: string[] = [];
		if (skippedSummary.unmatchedAlbum > 0) {
			const n = skippedSummary.unmatchedAlbum;
			parts.push(`${n} ${n === 1 ? 'unmatched album' : 'unmatched albums'}`);
		}
		if (skippedSummary.missingEdition > 0) {
			const n = skippedSummary.missingEdition;
			parts.push(`${n} ${n === 1 ? 'needs an edition' : 'need an edition'}`);
		}
		if (skippedSummary.unplacedTrack > 0) {
			const n = skippedSummary.unplacedTrack;
			parts.push(`${n} without a track placement`);
		}
		if (skippedSummary.alreadyActive > 0) {
			const n = skippedSummary.alreadyActive;
			parts.push(`${n} already active`);
		}
		return parts;
	});
</script>

<ConfirmDialog
	bind:open
	paper
	tone="warning"
	focusTitle
	title="Search for replacements?"
	confirmLabel="Start replacement search"
	{onconfirm}
>
	<p class="text-sm">
		DroppedNeedle will search your configured download sources for clean copies of the selected
		tracks.
	</p>

	<div
		class="dn-replace-receipt mt-3 rounded-field border border-paper-border p-3 font-mono text-xs tabular-nums"
	>
		<div class="flex justify-between gap-3 border-b border-dashed border-paper-border py-1">
			<strong>Tracks to replace</strong>
			<strong>{trackCount.toLocaleString()}</strong>
		</div>
		<div class="flex justify-between gap-3 border-b border-dashed border-paper-border py-1">
			<strong>Grouped download searches</strong>
			<strong>{albumBreakdown.length.toLocaleString()}</strong>
		</div>
		{#each visibleAlbums as row (row.albumId)}
			<div
				class="flex justify-between gap-3 border-b border-dashed border-paper-border py-1 last:border-b-0"
			>
				<span class="min-w-0 truncate">{row.artistName} - {row.albumTitle}</span>
				<span class="shrink-0">
					{row.trackCount}
					{row.trackCount === 1 ? 'track' : 'tracks'}
				</span>
			</div>
		{/each}
		{#if extraAlbums > 0}
			<p class="pt-1 text-muted">
				and {extraAlbums} more {extraAlbums === 1 ? 'album' : 'albums'}
			</p>
		{/if}
	</div>

	{#if skippedParts.length > 0}
		<div class="mt-3 rounded-field border border-paper-border p-3 text-xs" role="note">
			<p class="font-mono font-semibold tracking-wide text-paper-warning uppercase">Skipped</p>
			<ul class="mt-1 space-y-0.5 font-mono">
				{#each skippedParts as part (part)}
					<li>{part}</li>
				{/each}
			</ul>
		</div>
	{/if}

	<p class="mt-3 text-xs font-semibold text-paper-warning">
		Old files move to your recycle bin when clean replacements land, and can be put back from the
		album page. Incoming files are checked for FLAC MD5 and fake-lossless transcodes before
		replacing yours.
	</p>
</ConfirmDialog>

<style>
	.dn-replace-receipt {
		background-color: var(--dn-paper-white);
	}
</style>
