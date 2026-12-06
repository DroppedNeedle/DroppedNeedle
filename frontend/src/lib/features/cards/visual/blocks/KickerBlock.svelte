<!-- A kicker: a short mono caps label, its own words or a field of its source. -->
<script lang="ts">
	import { kickerText, type BlockData } from '../blockData';
	import type { VisualBlock } from '../document';

	let { block, data }: { block: VisualBlock; data: BlockData } = $props();

	const text = $derived(kickerText(block, data));
</script>

{#if text}
	<p class="dn-vc-kicker">{text}</p>
{/if}
