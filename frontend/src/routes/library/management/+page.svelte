<script lang="ts">
	import { FolderCog, Settings2 } from 'lucide-svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { SvelteURL } from 'svelte/reactivity';

	import ActivityTab from '$lib/features/library-management/components/ActivityTab.svelte';
	import LibraryManagementHeader, {
		type ManagementTabId
	} from '$lib/features/library-management/components/LibraryManagementHeader.svelte';
	import OrganizeTab from '$lib/features/library-management/components/OrganizeTab.svelte';
	import RulesTab from '$lib/features/library-management/components/RulesTab.svelte';
	import { getTargetLibrarySettingsQuery } from '$lib/features/library-management/queries/LibraryPolicyQueries.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { withBasePath } from '$lib/utils/basePath';

	const settingsQuery = getTargetLibrarySettingsQuery(() => authStore.isAdmin);
	const roots = $derived(settingsQuery.data?.library_roots ?? []);
	const libraryEnabled = $derived(settingsQuery.data?.enabled ?? true);
	const policyRevision = $derived(settingsQuery.data?.policy_revision ?? '');

	let activePreviewId = $state<string | null>(null);
	// Only an Organize tab on show reports the plan's build, so only then
	// does the header leave its progress strip to it.
	const organizeShown = $derived(!settingsQuery.isLoading && libraryEnabled);

	function mapTab(raw: string | null, hasRunner: boolean): ManagementTabId {
		if (raw === 'organize' || raw === 'rules' || raw === 'activity') return raw;
		if (raw === 'automation' || raw === 'profiles') return 'rules';
		if (raw === 'scanning' || raw === 'history') return 'activity';
		if (raw === 'overview' || hasRunner) return 'organize';
		return 'organize';
	}

	const activeTab = $derived<ManagementTabId>(
		mapTab(page.url.searchParams.get('tab'), page.url.searchParams.has('runner'))
	);

	function selectTab(tab: ManagementTabId): void {
		if (tab === activeTab) return;
		const url = new SvelteURL(page.url);
		url.searchParams.set('tab', tab);
		url.searchParams.delete('runner');
		url.hash = '';
		void goto(url, { replaceState: true, noScroll: true, keepFocus: true });
	}

	function openPreview(jobId: string): void {
		activePreviewId = jobId;
		selectTab('organize');
	}
</script>

<svelte:head><title>Library Management - DroppedNeedle</title></svelte:head>

<div class="min-h-[calc(100vh-200px)] space-y-6 pb-16">
	<LibraryManagementHeader
		{activeTab}
		{policyRevision}
		{libraryEnabled}
		hasRoots={roots.length > 0}
		onselecttab={selectTab}
		onopenpreview={openPreview}
		previewJobId={organizeShown ? activePreviewId : null}
	/>

	<main class="px-4 sm:px-6 lg:px-8">
		{#if activeTab === 'organize'}
			{#if settingsQuery.isLoading}
				<div class="skeleton h-64 rounded-box"></div>
			{:else if !libraryEnabled}
				<div class="alert alert-warning">
					<FolderCog class="h-5 w-5" />
					<div class="min-w-0 flex-1">
						<strong>The local library is disabled</strong>
						<p class="text-sm">
							No files are changed while it is off. Turn it on in
							<a class="link link-primary" href={withBasePath('/settings?tab=library')}>
								Settings
							</a> to organize files again.
						</p>
					</div>
				</div>
			{:else}
				<OrganizeTab bind:activePreviewId />
			{/if}
		{:else if activeTab === 'rules'}
			{#if settingsQuery.isLoading}
				<div class="space-y-3">
					<div class="skeleton h-32 rounded-box"></div>
					<div class="skeleton h-64 rounded-box"></div>
				</div>
			{:else if settingsQuery.isError}
				<div class="alert alert-error">Could not load organization settings.</div>
			{:else if !libraryEnabled}
				<div class="alert alert-warning">
					<Settings2 class="h-5 w-5" />
					<div class="min-w-0 flex-1">
						<strong>The local library is disabled</strong>
						<p class="text-sm">
							Automatic organization is paused. Enable the library in
							<a class="link link-primary" href={withBasePath('/settings?tab=library')}>
								Settings
							</a> to manage profiles and rules again.
						</p>
					</div>
				</div>
			{:else}
				<RulesTab {roots} {policyRevision} />
			{/if}
		{:else}
			<ActivityTab onopenpreview={openPreview} />
		{/if}
	</main>
</div>
