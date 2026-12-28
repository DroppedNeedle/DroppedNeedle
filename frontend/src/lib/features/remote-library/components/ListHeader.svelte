<!--
	Shared Controlled Chaos header for a remote media server's browse pages
	(Albums, Artists, Tracks, Activity): brand hairline, round server mark,
	mono caps back link to the server hub, and Anton display title via
	ListPageHeader.
-->
<script lang="ts">
	import type { Snippet } from 'svelte';
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';
	import type { RemoteSourceDescriptor } from '$lib/features/remote-library/queries/remoteSources';
	import { withBasePath } from '$lib/utils/basePath';
	import BrandLine from './BrandLine.svelte';

	interface Props {
		remote: RemoteSourceDescriptor;
		/** What the page lists: "Albums", "Artists", "Tracks", "Activity". */
		kind: string;
		/** Formatted count beside the title (e.g. "42 albums"). */
		count?: string | null;
		/** Optional plain sentence below the title. */
		lede?: string;
		/** Barcode ticket label. */
		ticket?: string;
		/** Optional right-side header actions. */
		actions?: Snippet;
		/** Optional row rendered below the title. */
		below?: Snippet;
	}

	let {
		remote,
		kind,
		count = null,
		lede,
		ticket = 'DN / CC 3.2',
		actions,
		below
	}: Props = $props();

	// Plex's amber takes dark ink; the others light.
	const brandInk = $derived(
		remote.source === 'plex' ? 'var(--dn-action-content)' : 'var(--dn-paper-tile-content)'
	);
</script>

<div
	class="rm-head"
	style:--hub-brand="rgb(var(--brand-{remote.source}))"
	style:--hub-brand-ink={brandInk}
>
	<BrandLine {remote} class="mx-4 sm:mx-6 lg:mx-8" />

	<ListPageHeader
		title="{remote.label} {kind}"
		{count}
		{lede}
		{ticket}
		fitTitle
		backHref={withBasePath(`/library/${remote.source}`)}
		backLabel="Back to {remote.label}"
		backStyle="link"
		{actions}
		{below}
	>
		{#snippet mark()}
			<span class="rm-head__badge" aria-hidden="true">
				<remote.icon class="rm-head__icon" />
			</span>
		{/snippet}
	</ListPageHeader>
</div>

<style>
	.rm-head__badge {
		display: grid;
		place-items: center;
		width: 4.5rem;
		height: 4.5rem;
		margin-top: 1.5rem;
		border: 3px solid color-mix(in oklab, var(--hub-brand) 55%, var(--color-base-100));
		border-radius: 999px;
		background: radial-gradient(
			circle at 35% 30%,
			color-mix(in oklab, var(--hub-brand) 70%, white),
			var(--hub-brand) 70%
		);
		box-shadow:
			0 0 0 4px var(--color-base-100),
			0 0 0 5px color-mix(in oklab, var(--hub-brand) 45%, transparent);
		color: var(--hub-brand-ink);
	}
	.rm-head__badge :global(.rm-head__icon) {
		width: 2.25rem;
		height: 2.25rem;
	}

	@media (max-width: 1399px) {
		.rm-head__badge {
			width: 3.75rem;
			height: 3.75rem;
		}
		.rm-head__badge :global(.rm-head__icon) {
			width: 1.875rem;
			height: 1.875rem;
		}
	}

	@media (max-width: 767px) {
		.rm-head__badge {
			width: 2.75rem;
			height: 2.75rem;
			margin-top: 0;
			border-width: 2px;
			box-shadow: none;
		}
		.rm-head__badge :global(.rm-head__icon) {
			width: 1.5rem;
			height: 1.5rem;
		}
	}

	@media (pointer: coarse) {
		.rm-head :global(.dn-lph__backlink) {
			min-height: 2.75rem;
		}
	}

	@media (prefers-contrast: more) {
		.rm-head__badge {
			background: var(--color-base-100);
			color: var(--color-base-content);
			border-color: currentColor;
		}
	}
</style>
