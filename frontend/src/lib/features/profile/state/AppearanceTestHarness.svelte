<script lang="ts">
	import AppearanceCard from '$lib/features/profile/components/AppearanceCard.svelte';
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
<AppearanceCard />
