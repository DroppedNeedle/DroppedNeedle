<script lang="ts">
	import IconButton from '$lib/ui/IconButton.svelte';
	import { ChevronLeft, ChevronRight } from 'lucide-svelte';

	interface Props {
		/** Zero-based. */
		page: number;
		pages: number;
		ongo: (page: number) => void;
	}

	let { page, pages, ongo }: Props = $props();
</script>

{#if pages > 1}
	<nav class="rm-pager mt-8 flex items-center justify-center gap-3" aria-label="Pagination">
		<IconButton
			variant="neutral"
			size="sm"
			icon={ChevronLeft}
			disabled={page === 0}
			onclick={() => ongo(page - 1)}
			label="Previous page"
		/>
		<span class="font-mono text-sm text-muted tabular-nums">
			Page {page + 1} of {pages}
		</span>
		<IconButton
			variant="neutral"
			size="sm"
			icon={ChevronRight}
			disabled={page >= pages - 1}
			onclick={() => ongo(page + 1)}
			label="Next page"
		/>
	</nav>
{/if}

<style>
	@media (pointer: coarse) {
		.rm-pager :global(.btn) {
			--size: 2.75rem;
			min-width: 2.75rem;
			min-height: 2.75rem;
		}
	}
</style>
