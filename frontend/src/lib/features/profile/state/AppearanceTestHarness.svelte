<script lang="ts">
	import { authStore } from '$lib/stores/authStore.svelte';
	import CustomCssSection from '$lib/features/profile/components/CustomCssSection.svelte';
	import ThemeChooser from '$lib/features/profile/components/ThemeChooser.svelte';
	import TrackPopularityAppearance from '$lib/features/profile/components/TrackPopularityAppearance.svelte';
	import { sidebarStore } from '$lib/stores/sidebar.svelte';
	import { applyAppearance, createSidebarSaver } from './appearance.svelte';

	applyAppearance();
	const saveSidebar = createSidebarSaver();
</script>

<input
	type="checkbox"
	aria-label={sidebarStore.expanded ? 'Collapse sidebar' : 'Expand sidebar'}
	checked={sidebarStore.expanded}
	onchange={(event) => saveSidebar(event.currentTarget.checked)}
/>
<!-- Profile's Appearance rows' bodies, as the rows draw them once opened. -->
<ThemeChooser />
{#key authStore.user?.id}
	{#if authStore.user}
		<TrackPopularityAppearance />
		<CustomCssSection />
	{/if}
{/key}
