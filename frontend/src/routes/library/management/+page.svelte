<script lang="ts">
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import { FolderCog } from 'lucide-svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { SvelteURL } from 'svelte/reactivity';

	import ActivityTab from '$lib/features/library-management/components/ActivityTab.svelte';
	import AudioHealthTab from '$lib/features/library-management/components/AudioHealthTab.svelte';
	import GenresTab from '$lib/features/library-management/components/GenresTab.svelte';
	import LibraryManagementHeader, {
		type ManagementTabId
	} from '$lib/features/library-management/components/LibraryManagementHeader.svelte';
	import OrganizeTab from '$lib/features/library-management/components/OrganizeTab.svelte';
	import RulesTab from '$lib/features/library-management/components/RulesTab.svelte';
	import { getTargetLibrarySettingsQuery } from '$lib/features/library-management/queries/LibraryPolicyQueries.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';

	const settingsQuery = getTargetLibrarySettingsQuery(() => authStore.isAdmin);
	const roots = $derived(settingsQuery.data?.library_roots ?? []);
	const libraryEnabled = $derived(settingsQuery.data?.enabled ?? true);
	const policyRevision = $derived(settingsQuery.data?.policy_revision ?? '');

	let activePreviewId = $state<string | null>(null);
	// Only an Organize tab on show reports the plan's build, so only then
	// does the header leave its progress strip to it.
	const organizeShown = $derived(settingsQuery.data?.enabled === true);

	function mapTab(raw: string | null, hasRunner: boolean): ManagementTabId {
		if (
			raw === 'organize' ||
			raw === 'rules' ||
			raw === 'genres' ||
			raw === 'activity' ||
			raw === 'audio-health'
		) {
			return raw;
		}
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
		onopenpreview={openPreview}
		previewJobId={organizeShown ? activePreviewId : null}
	/>

	<div class="px-4 sm:px-6 lg:px-8">
		{#if activeTab === 'activity'}
			<ActivityTab onopenpreview={openPreview} />
		{:else if activeTab === 'audio-health'}
			<AudioHealthTab />
		{:else}
			<QueryBoundary query={settingsQuery} what="organization settings">
				{#snippet loading()}
					<div class="space-y-3">
						<div class="skeleton h-32 rounded-box"></div>
						<div class="skeleton h-64 rounded-box"></div>
					</div>
				{/snippet}
				{#snippet children(settings)}
					{#if !settings.enabled}
						<div
							class="flex items-start gap-3 rounded-box border border-warning/45 bg-warning/10 px-4 py-3 text-sm"
							role="status"
						>
							<FolderCog class="mt-0.5 size-5 shrink-0 text-warning" aria-hidden="true" />
							<div class="min-w-0 flex-1">
								<p class="font-medium">The local library is off</p>
								<p class="text-muted">
									{activeTab === 'organize'
										? 'No files change while it is off. Turn it on in'
										: 'Automatic organizing is paused. Turn it on in'}
									<a class="link link-primary" href={settingsHref('library-folders')}> Settings </a>
									{activeTab === 'organize' ? 'to organize files again.' : 'to manage rule sets.'}
								</p>
							</div>
						</div>
					{:else if activeTab === 'organize'}
						<OrganizeTab bind:activePreviewId />
					{:else if activeTab === 'genres'}
						<GenresTab {roots} {policyRevision} />
					{:else}
						<RulesTab {roots} {policyRevision} />
					{/if}
				{/snippet}
			</QueryBoundary>
		{/if}
	</div>
</div>
