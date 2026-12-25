<script lang="ts">
	import type { ChartSection } from '$lib/features/discover/queries/types';
	import { provideAlbumCardAccess } from '$lib/features/album/queries/albumCardAccess.svelte';
	import HomeSection from './HomeSection.svelte';

	provideAlbumCardAccess();

	let { section }: { section: ChartSection } = $props();
</script>

<HomeSection {section} madeFrom="discover_shelf" />
