<!-- Profile > Appearance: the theme cards, album page flames and the person's own CSS. -->
<script lang="ts">
	import { authStore } from '$lib/stores/authStore.svelte';
	import CustomCssSection from './CustomCssSection.svelte';
	import ThemeChooser from './ThemeChooser.svelte';
	import TrackPopularityAppearance from './TrackPopularityAppearance.svelte';
</script>

<ThemeChooser />
{#key authStore.user?.id}
	{#if authStore.user}
		<TrackPopularityAppearance />
		<CustomCssSection />
	{/if}
{/key}
