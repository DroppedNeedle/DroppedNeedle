<!-- One Profile row in its section, for a spec of the row alone. -->
<script lang="ts">
	import { untrack, type Component } from 'svelte';
	import { createProfileSection } from '$lib/features/settings/components/profileSection.svelte';
	import type { ProfileSectionId } from '$lib/features/settings/state/settingsPages';
	import Toaster from '$lib/ui/Toaster.svelte';

	let { section, row: Row }: { section: ProfileSectionId; row: Component } = $props();
	createProfileSection(untrack(() => section));
</script>

<div class="dn-set-rows"><Row /></div>
<Toaster />
