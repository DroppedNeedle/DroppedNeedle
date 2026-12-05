<!--
	Home's drop zone for people who may import: zips or audio files dropped
	or picked here go to the import, with the import history a link away.
	The zone fits the widget it is in.
-->
<script lang="ts">
	import { ArrowRight } from 'lucide-svelte';
	import DropImportZone from '$lib/features/downloads/components/DropImportZone.svelte';
	import { withBasePath } from '$lib/utils/basePath';
</script>

<DropImportZone compact className="h-full">
	{#snippet footer()}
		<a href={withBasePath('/downloads?tab=import')} class="history-link">
			View import history
			<ArrowRight class="size-4" aria-hidden="true" />
		</a>
	{/snippet}
</DropImportZone>

<style>
	.history-link {
		display: inline-flex;
		align-items: center;
		gap: 0.375rem;
		min-height: 2rem;
		border-radius: 0.25rem;
		font-size: 0.875rem;
		font-weight: 700;
		color: var(--dn-title);
	}
	.history-link:hover {
		text-decoration: underline;
		text-underline-offset: 3px;
	}
</style>
