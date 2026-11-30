<!--
	Shown on an empty (0-track) album copy when another live copy of the same
	album exists in the library. Links straight to the live copy and lets an
	admin forget this empty copy when allowed.
-->
<script lang="ts">
	import type { AlbumView } from '$lib/features/library/queries/types';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import { libraryAlbumHref } from '$lib/utils/entityRoutes';
	import { HardDrive, Trash2 } from 'lucide-svelte';

	interface Props {
		copies: AlbumView[];
		canForget: boolean;
		onforget: () => void;
	}

	let { copies, canForget, onforget }: Props = $props();

	function copyLabel(copy: AlbumView): string {
		const tracks = `${copy.track_count} ${copy.track_count === 1 ? 'track' : 'tracks'}`;
		const format = copy.format?.toLowerCase();
		if (!format) return tracks;
		const formatText = format === 'mixed' ? 'Mixed formats' : format.toUpperCase();
		return `${formatText} · ${tracks}`;
	}
</script>

<Card variant="note" padding="md" as="section" class="w-full" aria-label="This copy has no files">
	<div class="flex items-start gap-3">
		<HardDrive class="mt-0.5 size-5 shrink-0 text-action-edge" aria-hidden="true" />
		<div class="flex min-w-0 grow flex-col gap-3">
			<div>
				<p class="text-sm font-semibold">This copy has no files</p>
				<p class="mt-0.5 text-sm text-muted">Your library holds another copy of this album.</p>
			</div>
			<div class="flex flex-wrap items-center gap-2">
				{#each copies as copy (copy.id)}
					<Button variant="outline" size="sm" href={libraryAlbumHref(copy)}>
						Open live copy ({copyLabel(copy)})
					</Button>
				{/each}
				{#if canForget && authStore.isAdmin}
					<Button variant="danger-outline" size="sm" icon={Trash2} onclick={onforget}>
						Forget empty copy
					</Button>
				{/if}
			</div>
		</div>
	</div>
</Card>
