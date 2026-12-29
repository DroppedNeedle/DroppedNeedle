<!-- Up to a few genres as neutral mono pills, each linking to its genre page. -->
<script lang="ts">
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { withBasePath } from '$lib/utils/basePath';

	let { genres }: { genres: string[] } = $props();
</script>

{#if genres.length > 0}
	<div class="flex max-w-full flex-wrap items-center gap-1.5 pointer-coarse:gap-y-4">
		{#each genres as genre (genre)}
			<a
				href={withBasePath(`/genre?name=${encodeURIComponent(genre)}`)}
				class="group inline-flex min-w-0 max-w-full items-center rounded-full focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus pointer-coarse:-my-2 pointer-coarse:min-h-11"
			>
				<StatusChip
					size="xs"
					class="min-w-0 max-w-full font-mono transition-colors group-hover:border-primary group-hover:text-primary"
				>
					<span class="min-w-0 truncate">{genre}</span>
				</StatusChip>
			</a>
		{/each}
	</div>
{/if}
