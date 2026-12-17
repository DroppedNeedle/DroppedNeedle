<!--
	The open Profile section's rows, under its paper head on the Profile page.
-->
<script lang="ts">
	import type { ProfileSectionId } from '$lib/features/settings/state/settingsPages';
	import ProfileAccount from './ProfileAccount.svelte';
	import ProfileAppearance from './ProfileAppearance.svelte';
	import ProfileApps from './ProfileApps.svelte';
	import ProfileHomeDiscover from './ProfileHomeDiscover.svelte';
	import ProfileLinkedAccounts from './ProfileLinkedAccounts.svelte';
	import ProfileMusic from './ProfileMusic.svelte';
	import ProfileScrobbling from './ProfileScrobbling.svelte';

	let { section }: { section: ProfileSectionId } = $props();
</script>

{#if section === 'account'}
	<ProfileAccount />
{:else if section === 'appearance'}
	<ProfileAppearance />
{:else if section === 'discover'}
	<ProfileHomeDiscover />
{:else if section === 'scrobbling'}
	<ProfileScrobbling />
{:else if section === 'accounts'}
	<ProfileLinkedAccounts />
{:else if section === 'apps'}
	<ProfileApps />
{:else}
	<ProfileMusic />
{/if}
