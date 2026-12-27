<script lang="ts">
	import { profileHref } from '$lib/features/settings/state/settingsPages';
	import { page } from '$app/state';
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';
	import LibraryDashboard from '$lib/features/library/components/LibraryDashboard.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import Button from '$lib/ui/Button.svelte';
	import { Headphones, SlidersHorizontal, Waypoints } from 'lucide-svelte';

	const CONNECT_APPS_HREF = profileHref('my-app-passwords');

	const musicBrainzCallbackFailed = $derived(
		page.url.searchParams.get('musicbrainz') === 'callback-error'
	);
</script>

<svelte:head><title>Library - DroppedNeedle</title></svelte:head>

<div class="min-h-[calc(100vh-200px)]">
	<ListPageHeader title="Library" ticket="DN / CC 3.2">
		{#snippet actions()}
			<Button
				variant="primary"
				size="display"
				href={withBasePath('/library/local')}
				icon={Headphones}
			>
				Listen
			</Button>
			<Button variant="outline" size="display" href={CONNECT_APPS_HREF} icon={Waypoints}>
				Connect Apps
			</Button>
			{#if authStore.isAdmin}
				<Button
					variant="outline"
					size="display"
					href={withBasePath('/library/management')}
					icon={SlidersHorizontal}
				>
					Manage library
				</Button>
			{/if}
		{/snippet}
	</ListPageHeader>
	<div class="space-y-5 px-4 pb-8 sm:px-6 lg:px-8">
		{#if musicBrainzCallbackFailed}
			<div class="alert alert-warning" role="alert">
				<p>
					MusicBrainz couldn't return you to the contribution. Reopen it and paste the submitted
					release URL to verify it.
				</p>
			</div>
		{/if}
		<LibraryDashboard />
	</div>
</div>
