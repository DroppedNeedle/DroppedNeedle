<!-- One Profile row in its section, for a spec of the row alone, with the props it takes. -->
<script lang="ts">
	import { untrack, type Component } from 'svelte';
	import { createProfileSection } from '$lib/features/settings/components/profileSection.svelte';
	import type { ProfileSectionId } from '$lib/features/settings/state/settingsPages';
	import Toaster from '$lib/ui/Toaster.svelte';

	let {
		section,
		row,
		props = {}
	}: {
		section: ProfileSectionId;
		row: Component<never>;
		props?: Record<string, unknown>;
	} = $props();
	createProfileSection(untrack(() => section));
	// Any row's component; the spec passes the props that row takes.
	const Row = untrack(() => row) as unknown as Component<Record<string, unknown>>;
</script>

<div class="dn-set-rows"><Row {...props} /></div>
<Toaster />
