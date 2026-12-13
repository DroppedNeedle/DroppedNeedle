<!--
	Draws a QR code as plain Svelte SVG elements using `uqr`, loaded on demand
	only when the host opens the Guest link sheet. No HTML strings, no data URIs,
	and always black modules on a white quiet zone of 4 at error-correction level L.
-->
<script lang="ts">
	import { encode } from 'uqr';

	let { text }: { text: string } = $props();

	const matrix = $derived.by(() => {
		if (!text) return null;
		const { size, data } = encode(text, { ecc: 'L', border: 4 });
		const path = data
			.flatMap((row, y) => row.map((on, x) => (on ? `M${x} ${y}h1v1h-1z` : '')))
			.join('');
		return { size, path };
	});
</script>

{#if matrix}
	<svg
		class="code-square"
		viewBox="0 0 {matrix.size} {matrix.size}"
		role="img"
		aria-label="QR code for the guest link"
		shape-rendering="crispEdges"
	>
		<path d={matrix.path} />
	</svg>
{/if}

<style>
	/* A phone's camera wants dark on white, whatever the theme. */
	.code-square {
		width: 12.5rem;
		height: 12.5rem;
		flex: none;
		border: 1px solid var(--dn-line);
		border-radius: 0.375rem;
		background: white;
		fill: black;
	}
</style>
