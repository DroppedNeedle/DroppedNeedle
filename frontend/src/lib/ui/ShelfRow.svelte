<!--
	One row of a WidgetShelf's list: its number in Anton in the title colour
	(left out with `number` null), a 40px cover or a 32px round picture, the
	title in two lines at most and a mono line under it, and a short mono
	fact or a chip at the end. The title is the row's link when `href` is set.
-->
<script lang="ts">
	import type { Snippet } from 'svelte';

	interface Props {
		/** The row's place from 1, or null for a list without numbers. */
		number: number | null;
		title: string;
		href?: string | null;
		/** The mono line under the title: an artist, a count. */
		byline?: string;
		/** A round picture (an artist) rather than a square cover. */
		round?: boolean;
		art: Snippet;
		/** At the row's end: a time, a status chip. */
		aside?: Snippet;
	}

	let { number, title, href = null, byline = '', round = false, art, aside }: Props = $props();
</script>

<li class="dn-shelf-row">
	{#if number !== null}<span class="dn-shelf-row__no" aria-hidden="true">{number}</span>{/if}
	<span class="dn-shelf-row__art" data-round={round ? '' : undefined}>{@render art()}</span>
	<span class="min-w-0 flex-1">
		{#if href}
			<a class="dn-shelf-row__title" {href}>{title}</a>
		{:else}
			<span class="dn-shelf-row__title">{title}</span>
		{/if}
		{#if byline}<span class="dn-shelf-row__by">{byline}</span>{/if}
	</span>
	{#if aside}<span class="dn-shelf-row__aside">{@render aside()}</span>{/if}
</li>

<style>
	.dn-shelf-row {
		display: flex;
		align-items: center;
		gap: 0.75rem;
		min-width: 0;
		max-width: 100%;
		min-height: 3rem;
	}
	.dn-shelf-row__no {
		width: 1.5rem;
		flex-shrink: 0;
		font-family: var(--font-display);
		font-size: 1.375rem;
		line-height: 1;
		text-align: right;
		color: var(--dn-title);
		font-synthesis: none;
	}
	.dn-shelf-row__art {
		position: relative;
		display: block;
		width: 2.5rem;
		height: 2.5rem;
		flex-shrink: 0;
		overflow: hidden;
		border-radius: 0.375rem;
	}
	.dn-shelf-row__art[data-round] {
		width: 2rem;
		height: 2rem;
		margin-inline: 0.25rem;
		border-radius: 9999px;
	}
	.dn-shelf-row__title {
		display: -webkit-box;
		overflow: hidden;
		-webkit-box-orient: vertical;
		-webkit-line-clamp: 2;
		line-clamp: 2;
		font-size: 0.875rem;
		font-weight: 700;
		line-height: 1.25;
		overflow-wrap: anywhere;
	}
	a.dn-shelf-row__title:hover {
		text-decoration: underline;
		text-underline-offset: 3px;
	}
	.dn-shelf-row__by {
		display: block;
		overflow: hidden;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		color: var(--dn-muted);
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.dn-shelf-row__aside {
		flex-shrink: 0;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		color: var(--dn-muted);
	}

	/* a paired quarter on a phone: a little tighter, so the words keep room */
	@container widget (max-width: 15rem) {
		.dn-shelf-row {
			gap: 0.5rem;
		}
		.dn-shelf-row__no {
			width: 1.25rem;
		}
	}
</style>
