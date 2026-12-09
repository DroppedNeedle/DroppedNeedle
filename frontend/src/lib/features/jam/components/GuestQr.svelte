<!--
	A QR code of `text`, drawn as one SVG path from its modules, dark on light
	whatever the theme, so a phone camera reads it.
-->
<script lang="ts">
	import { encode } from 'uqr';

	interface Props {
		text: string;
		label: string;
	}

	let { text, label }: Props = $props();

	const modules = $derived(encode(text, { ecc: 'M', border: 2 }).data);
	const path = $derived(
		modules.flatMap((row, y) => row.map((on, x) => (on ? `M${x} ${y}h1v1h-1z` : ''))).join('')
	);
</script>

<svg
	viewBox="0 0 {modules.length} {modules.length}"
	role="img"
	aria-label={label}
	shape-rendering="crispEdges"
	class="aspect-square w-full max-w-56 rounded-box bg-white text-black"
>
	<path d={path} fill="currentColor" />
</svg>
