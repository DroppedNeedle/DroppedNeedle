<!--
	The Studio as the Add widgets sheet holds it, for browser specs: its
	bar's status line, Reload and main button under the view.
-->
<script lang="ts">
	import Button from '$lib/ui/Button.svelte';
	import type { CustomCardDetail, CustomCardScope } from '../queries/cards.svelte';
	import { SheetBar } from '../state/sheetBar.svelte';
	import StudioView from './StudioView.svelte';

	interface Props {
		cardId?: string | null;
		scope?: CustomCardScope;
		codeOn?: boolean;
		onsaved: (card: CustomCardDetail, made: boolean) => void;
		onejected: (code: CustomCardDetail, studio: CustomCardDetail, made: boolean) => void;
	}

	let { cardId = null, scope = 'personal', codeOn = true, onsaved, onejected }: Props = $props();

	const bar = new SheetBar();
</script>

<StudioView {bar} {cardId} {scope} {codeOn} {onsaved} {onejected} />
<p role="status" aria-label="Sheet status">{bar.status}</p>
{#if bar.reload}
	<Button variant="outline" onclick={() => bar.reload?.()}>Reload</Button>
{/if}
<Button variant="primary" disabled={bar.disabled} onclick={() => bar.run()}>{bar.label}</Button>
