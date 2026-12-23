<!-- Test harness providing the Profile 'accounts' SettingsRow context for NotificationsRow. -->
<script lang="ts">
	import { createProfileSection } from '$lib/features/settings/components/profileSection.svelte';
	import Toaster from '$lib/ui/Toaster.svelte';
	import NotificationsRow from './NotificationsRow.svelte';

	createProfileSection('accounts');
</script>

<div class="dn-set-rows"><NotificationsRow /></div>
<Toaster />
