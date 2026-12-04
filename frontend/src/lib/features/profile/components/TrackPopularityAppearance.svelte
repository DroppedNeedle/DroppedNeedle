<!-- Album pages: which popular-track flames they show. Saved on pick. -->
<script lang="ts">
	import { Flame, TriangleAlert } from 'lucide-svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import {
		getMyAppearanceQuery,
		trackPopularityFlames
	} from '$lib/features/profile/queries/appearance.svelte';
	import {
		createFlamesSaver,
		flamesSaveFailed
	} from '$lib/features/profile/state/appearance.svelte';
	import type { TrackPopularityFlames } from '$lib/media/trackPopularity';

	const options: { value: TrackPopularityFlames; label: string }[] = [
		{ value: 'off', label: 'Off' },
		{ value: 'standouts', label: 'Standouts' },
		{ value: 'all', label: 'All flames' }
	];

	const appearance = getMyAppearanceQuery();
	const saveFlames = createFlamesSaver();
	// A pick shows at once; a failed save keeps it on screen with its line.
	let picked = $state<TrackPopularityFlames | null>(null);
	const value = $derived(picked ?? trackPopularityFlames(appearance.data));

	function choose(next: TrackPopularityFlames) {
		picked = next;
		saveFlames(next);
	}
</script>

<p class="pf-group mt-6" aria-hidden="true">Album pages</p>
<div class="space-y-2">
	<div>
		<p class="text-sm font-semibold">Popular tracks</p>
		<p class="text-xs text-muted">Flames from ListenBrainz listener counts.</p>
	</div>
	<SegmentedChoice label="Popular tracks" {options} {value} onchange={choose} />
	<p class="flex min-h-5 flex-wrap gap-x-4 gap-y-1 text-xs text-muted" role="status">
		{#if value === 'off'}
			No flames on album pages.
		{:else}
			<span class="inline-flex items-center gap-1.5">
				<Flame class="size-3.5" aria-hidden="true" />
				Album standout: its most played
			</span>
			{#if value === 'all'}
				<span class="inline-flex items-center gap-1.5">
					<Flame class="size-3.5 text-base-content" fill="currentColor" aria-hidden="true" />
					Widely played: far above the rest of its album
				</span>
			{/if}
		{/if}
	</p>
	{#if flamesSaveFailed()}
		<p class="inline-flex items-center gap-1.5 text-xs text-error" role="alert">
			<TriangleAlert class="size-3.5" aria-hidden="true" />
			Not saved to your account.
		</p>
	{:else}
		<p class="text-xs text-muted">Saved to your account.</p>
	{/if}
</div>
