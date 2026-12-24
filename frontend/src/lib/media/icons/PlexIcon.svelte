<script lang="ts">
	let { class: className = 'h-6 w-6', style }: { class?: string; style?: string } = $props();
</script>

<svg
	xmlns="http://www.w3.org/2000/svg"
	viewBox="0 0 24 24"
	fill="currentColor"
	class={className}
	{style}
	aria-hidden="true"
>
	<path d="M12 2.25H6.35L12 12 6.35 21.75H12L17.65 12Z" />
</svg>
