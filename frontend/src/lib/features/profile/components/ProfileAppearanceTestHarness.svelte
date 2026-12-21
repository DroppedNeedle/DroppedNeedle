<script lang="ts">
	import { applyAppearance } from '$lib/features/profile/state/appearance.svelte';
	import Toaster from '$lib/ui/Toaster.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import CssThemesSection from './CssThemesSection.svelte';
	import CustomCssSection from './CustomCssSection.svelte';
	import ThemeChooser from './ThemeChooser.svelte';
	import TrackPopularityAppearance from './TrackPopularityAppearance.svelte';

	applyAppearance();
</script>

<!-- Profile's Appearance rows' bodies, as the rows draw them once opened. -->
<ThemeChooser />
{#key authStore.user?.id}
	{#if authStore.user}
		<TrackPopularityAppearance />
		<CustomCssSection />
		<CssThemesSection />
	{/if}
{/key}
<Toaster />
