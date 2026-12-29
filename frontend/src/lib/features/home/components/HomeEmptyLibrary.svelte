<!--
	Home's welcome while the library holds nothing. An admin with a library
	folder starts a scan from here; without one, the button leads to
	Settings > Library to add it. Everyone else gets Search and, when local
	files are on, the server catalog.
-->
<script lang="ts">
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import { Music } from 'lucide-svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
	import { getTargetLibrarySettingsQuery } from '$lib/features/library-management/queries/LibraryPolicyQueries.svelte';
	import { createRequestLibraryRunMutation } from '$lib/features/library-management/queries/LibraryOperationMutations.svelte';
	import Button from '$lib/ui/Button.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';

	const integrations = useIntegrationStatus();
	const localEnabled = $derived(integrations.current.localfiles);
	const settingsQuery = getTargetLibrarySettingsQuery(() => authStore.isAdmin);
	const requestRun = createRequestLibraryRunMutation();
	const settings = $derived(settingsQuery.data);
	const libraryHref = settingsHref('library-folders');

	function startScan(): void {
		if (!settings) return;
		requestRun.mutate({
			kind: 'incremental',
			scope_ids: [],
			expected_policy_revision: settings.policy_revision
		});
	}
</script>

<div class="py-8 sm:py-12">
	<EmptyState
		icon={Music}
		title="Welcome to DroppedNeedle"
		description={authStore.isAdmin
			? 'Your library is empty. Add a library path and start a scan to fill it.'
			: 'Your library is empty. Search for music and add it to your library.'}
	>
		{#snippet actions()}
			{#if authStore.isAdmin}
				{#if !settings}
					<Button variant="primary" href={libraryHref}>Library settings</Button>
				{:else if settings.library_roots.length === 0}
					<Button variant="primary" href={libraryHref}>Add a library folder</Button>
				{:else if !settings.enabled}
					<Button variant="primary" href={libraryHref}>Turn on the library</Button>
				{:else}
					<Button
						variant="primary"
						loading={requestRun.isPending}
						disabled={requestRun.isPending}
						onclick={startScan}
					>
						Start scan
					</Button>
				{/if}
				<Button variant="ghost" href={withBasePath('/library')}>Go to Library</Button>
			{:else}
				<Button variant="primary" href={withBasePath('/search')}>Search</Button>
				{#if localEnabled}
					<Button variant="outline" href={withBasePath('/library/albums?show=server')}>
						On the server
					</Button>
				{/if}
			{/if}
		{/snippet}
	</EmptyState>
</div>
