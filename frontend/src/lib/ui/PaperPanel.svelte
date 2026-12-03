<!--
	The paper island: the one large paper shape on a page (an album's track
	list). In dark it is cream stock with dark ink, in light paper-white with
	a visible edge, in midnight dark stock with light ink. Inside, the sheet's
	theme applies, so every control in it is already measured for that stock.
	No texture, ever. `head` is the panel's top band (a source's name and its
	Play All), ruled off from the rest, and `foot` its bottom line, which
	stays in view while `scrollBody` scrolls the rest.
-->
<script lang="ts">
	import type { Snippet } from 'svelte';
	import { themeStore } from '$lib/stores/theme.svelte';

	interface Props {
		head?: Snippet;
		foot?: Snippet;
		/** Layout only: margin, width, max-height. */
		class?: string;
		/** Keep the sheet framed and scroll the body inside when max-height constrains it. */
		scrollBody?: boolean;
		children: Snippet;
	}

	let { head, foot, class: className = '', scrollBody = false, children }: Props = $props();
</script>

<div class="dn-paper {className}" class:dn-paper--scroll={scrollBody}>
	<div class="dn-paper__sheet" data-theme={themeStore.paper}>
		{#if head}
			<div class="dn-paper__head">{@render head()}</div>
		{/if}
		{#if scrollBody}
			<div class="dn-paper__body">{@render children()}</div>
		{:else}
			{@render children()}
		{/if}
		{#if foot}
			<div class="dn-paper__foot">{@render foot()}</div>
		{/if}
	</div>
</div>

<style>
	/* Read the page theme's paper here, before the sheet switches to its own theme. */
	.dn-paper {
		--paper-bg: var(--dn-paper);
		--paper-edge: var(--dn-paper-border);
	}

	.dn-paper--scroll {
		display: flex;
		flex-direction: column;
	}

	.dn-paper__sheet {
		overflow: hidden;
		border: 1px solid var(--paper-edge);
		border-radius: var(--radius-box);
		background-color: var(--paper-bg);
		color: var(--dn-paper-content);
	}

	.dn-paper--scroll > .dn-paper__sheet {
		display: flex;
		flex-direction: column;
		min-height: 0;
		max-height: inherit;
	}

	.dn-paper__head {
		border-bottom: 1px solid var(--dn-paper-border);
	}
	.dn-paper__foot {
		border-top: 1px solid var(--dn-paper-border);
	}
	.dn-paper--scroll :is(.dn-paper__head, .dn-paper__foot) {
		flex: none;
	}
	.dn-paper__head > :global(* + *) {
		border-top: 1px solid var(--dn-paper-border);
	}

	.dn-paper__body {
		min-height: 0;
		flex: 1;
		overflow-y: auto;
		scrollbar-gutter: stable;
		padding-bottom: 0.25rem;
		scroll-padding-bottom: 1rem;
	}
</style>
