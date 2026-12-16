<!--
	A Settings page's one save bar (settingsPage.svelte.ts), shown only while
	something on the page is unsaved. It pins to the foot of the pane on a
	solid strip of the page's own stock, so no row shows below or around it,
	clear of the phone's bottom bar and the player. It sits in the page's flow
	at the end, so the last row scrolls fully into view above it.
-->
<script lang="ts">
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import type { SettingsPage } from './settingsPage.svelte';

	let { page }: { page: SettingsPage } = $props();
</script>

{#if page.dirty}
	<div class="dn-set-pagebar">
		<SaveBar {...page.bar} />
	</div>
{/if}

<style>
	.dn-set-pagebar {
		position: sticky;
		bottom: var(--ms-bottom-nav-offset, 0px);
		z-index: 20;
		/* the bar inside sits in this strip, not at its own offset */
		--dn-savebar-bottom: 0px;
		padding-block: 0.75rem;
		background-color: var(--color-base-100);
	}
	:global(.droppedneedle-player-visible) .dn-set-pagebar {
		bottom: calc(var(--ms-bottom-nav-offset, 0px) + var(--ms-player-clearance, 0px));
	}
	/* Desktop: the pane scrolls itself and already ends above the player. A
	   sticky element stops short of the pane's bottom padding, so the strip
	   reaches past it to the pane's edge. */
	@media (min-width: 1024px) {
		.dn-set-pagebar,
		:global(.droppedneedle-player-visible) .dn-set-pagebar {
			bottom: calc(-1 * var(--dn-set-pane-pad-bottom, 0px));
			padding-bottom: calc(0.75rem + var(--dn-set-pane-pad-bottom, 0px));
		}
	}
</style>
