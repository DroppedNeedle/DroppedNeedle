<script lang="ts">
	let { class: className = 'h-6 w-6', twoTone = false }: { class?: string; twoTone?: boolean } =
		$props();
</script>

<svg
	xmlns="http://www.w3.org/2000/svg"
	viewBox="0 0 24 24"
	fill="currentColor"
	class={className}
	aria-hidden="true"
>
	<!-- Split ListenBrainz hexagon: monochrome by default, theme-token two-tone on paper stickers -->
	<path
		class={twoTone ? 'lb-mark-left' : undefined}
		fill-opacity={twoTone ? undefined : 0.72}
		fill-rule="evenodd"
		d="M11.6 1.75 2.9 6.77v10.46l8.7 5.02V1.75ZM8.3 9.25a1.25 1.25 0 1 1 0 2.5 1.25 1.25 0 0 1 0-2.5Zm0 3.75a1.25 1.25 0 1 1 0 2.5 1.25 1.25 0 0 1 0-2.5Z"
	/>
	<path
		class={twoTone ? 'lb-mark-right' : undefined}
		fill-rule="evenodd"
		d="M12.4 1.75 21.1 6.77v10.46l-8.7 5.02V1.75Zm3.3 7.5a1.25 1.25 0 1 0 0 2.5 1.25 1.25 0 0 0 0-2.5Zm0 3.75a1.25 1.25 0 1 0 0 2.5 1.25 1.25 0 0 0 0-2.5Z"
	/>
</svg>

<style>
	.lb-mark-left {
		fill: var(--dn-lb-indigo);
	}
	.lb-mark-right {
		fill: var(--dn-lb-orange);
	}
</style>
