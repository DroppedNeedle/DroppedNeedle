<!--
	Buttons: up to two of Play, Shuffle and Open for the item the card is
	about. The card's first Play or Shuffle is its one acid button; every
	other is an outline. A narrow card keeps the first.
-->
<script lang="ts">
	import { Play, Shuffle } from 'lucide-svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import { executePlayerPlay } from '../../bridge/actions';
	import { hidesWhenEmpty, shownButtonsOf, type BlockData } from '../blockData';
	import type { VisualBlock } from '../document';
	import BlockStub from './BlockStub.svelte';

	let { block, data }: { block: VisualBlock; data: BlockData } = $props();

	let busy = $state(false);
	const item = $derived(data.item);
	const shown = $derived(shownButtonsOf(block, item, data.look));
	const acid = $derived(
		data.primary ? shown.find((button) => button === 'play' || button === 'shuffle') : undefined
	);

	async function play(shuffle: boolean) {
		const ref = item?.play;
		if (!ref || busy) return;
		busy = true;
		try {
			await executePlayerPlay(ref, shuffle);
		} catch {
			toastStore.show({ message: `Couldn't play ${item?.title ?? 'this'}.`, type: 'error' });
		} finally {
			busy = false;
		}
	}
</script>

{#if item && shown.length}
	<div class="dn-vc-buttons">
		{#each shown as button (button)}
			{#if button === 'open'}
				<Button
					variant="caps-link"
					size="sm"
					href={data.live ? (item.href ?? undefined) : undefined}
				>
					Open
				</Button>
			{:else}
				<Button
					variant={button === acid ? 'primary' : 'outline'}
					size="sm"
					icon={button === 'play' ? Play : Shuffle}
					disabled={busy}
					onclick={() => void play(button === 'shuffle')}
				>
					{button === 'play' ? 'Play' : 'Shuffle'}
				</Button>
			{/if}
		{/each}
	</div>
{:else if data.editing || (data.source && !hidesWhenEmpty(block))}
	<BlockStub {block} {data} />
{/if}
