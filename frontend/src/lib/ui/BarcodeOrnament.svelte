<!--
	A decorative barcode in the current text colour, at most once on a page.
	It encodes nothing and never stands for a real release number, so it is
	hidden from screen readers; it goes under high contrast and on a phone
	unless `keepOnPhone` is set (for a summary ticket).
	`class` sets the height and the colour.
-->
<script lang="ts">
	import { withBasePath } from '$lib/utils/basePath';

	interface Props {
		/** Keep the barcode visible under 480px (e.g. inside a story ticket). */
		keepOnPhone?: boolean;
		class?: string;
	}

	let { keepOnPhone = false, class: className = '' }: Props = $props();

	const url = `url("${withBasePath('/img/barcode.svg')}")`;
</script>

<span
	class="dn-decor dn-barcode {className}"
	data-keep={keepOnPhone || undefined}
	aria-hidden="true"
	style:mask-image={url}
	style:-webkit-mask-image={url}
></span>

<style>
	.dn-barcode {
		display: block;
		aspect-ratio: 480 / 110;
		pointer-events: none;
		background-color: currentColor;
		mask-size: contain;
		mask-repeat: no-repeat;
		-webkit-mask-size: contain;
		-webkit-mask-repeat: no-repeat;
	}

	@media (max-width: 479px) {
		.dn-barcode:not([data-keep]) {
			display: none;
		}
	}
</style>
