<script lang="ts">
	import { page } from '$app/state';
	import { goto, replaceState } from '$app/navigation';
	import SettingsSearchResults from '$lib/features/settings/components/SettingsSearchResults.svelte';
	import SettingsTabContent from '$lib/features/settings/components/SettingsTabContent.svelte';
	import { landOn, stopLanding } from '$lib/features/settings/components/settingsLanding';
	import { createSettingsNeeds } from '$lib/features/settings/components/settingsNeeds.svelte';
	import { searchSettings } from '$lib/features/settings/components/settingsSearch';
	import {
		SETTINGS_BLOCKS,
		SETTINGS_PAGES,
		canOpenSettingsPage,
		settingsHref,
		settingsPageHref,
		settingsTarget,
		type SettingsBlockId,
		type SettingsPageId,
		type SettingsTarget
	} from '$lib/features/settings/state/settingsPages';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { getUpdateCheckQuery } from '$lib/shell/version.svelte';
	import FritEdge from '$lib/ui/FritEdge.svelte';
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';
	import SettingsRail from '$lib/features/settings/components/SettingsRail.svelte';
	import '$lib/features/settings/components/settings.css';
	import UnsavedChangesGuard from '$lib/ui/UnsavedChangesGuard.svelte';
	import { confirmLeave } from '$lib/ui/settingsSection.svelte';
	import { withBasePath } from '$lib/utils/basePath';

	const updateCheckQuery = getUpdateCheckQuery();
	const updateAvailable = $derived(updateCheckQuery.data?.update_available ?? false);
	const todo = createSettingsNeeds();

	const pages = (Object.keys(SETTINGS_PAGES) as SettingsPageId[]).filter((id) =>
		canOpenSettingsPage(id, authStore.isAdmin)
	);

	// Where an address leads, when this person may open it: a block in its
	// hash, else its tab, an old tab id leading where its things are now.
	function targetOf(url: URL): SettingsTarget | null {
		const target = settingsTarget(url.searchParams.get('tab'), url.hash.slice(1));
		return target && pages.includes(target.page) ? target : null;
	}

	let activeTab = $state(targetOf(page.url)?.page ?? pages[0]);
	let query = $state('');
	const searching = $derived(query.trim().length > 0);
	const matches = $derived(searchSettings(query, authStore.isAdmin));

	function selectTab(id: SettingsPageId) {
		if (id === activeTab) {
			query = '';
			return;
		}
		confirmLeave(() => {
			stopLanding();
			query = '';
			activeTab = id;
			replaceState(settingsPageHref(id), {});
		});
	}

	// The open page stays mounted under the results, so its edits stay too;
	// only a block on another page asks first.
	function openBlock(block: SettingsBlockId) {
		const go = () => {
			query = '';
			activeTab = SETTINGS_BLOCKS[block];
			replaceState(settingsHref(block), {});
			landOn(block);
		};
		if (SETTINGS_BLOCKS[block] === activeTab) go();
		else confirmLeave(go);
	}

	// A link into Settings, from another page or this one, opens its page and
	// lands on its block.
	$effect(() => {
		const url = page.url;
		const target = targetOf(url);
		if (!target) return;
		activeTab = target.page;
		if (target.block) {
			query = '';
			landOn(target.block);
		}
	});

	// Home's layout is arranged on Home now: an old link to its tab opens it there.
	$effect(() => {
		if (page.url.searchParams.get('tab') === 'home') {
			void goto(withBasePath('/?customise=1'), { replaceState: true });
		}
	});
</script>

<svelte:head><title>Settings - DroppedNeedle</title></svelte:head>

<div class="dn-settings flex min-h-screen flex-col lg:h-full lg:min-h-0">
	<!-- Desktop is an app-style two-pane layout inside the shell's locked
	     viewport column: the page itself doesn't scroll; the rail and the
	     content pane each scroll on their own. Below that, the search and the
	     sections dropdown sit over the pane in normal page flow. -->
	<div class="dn-settings__head lg:shrink-0">
		<FritEdge place="top-left" class="dn-settings__frit" />
		<FritEdge place="top-right" class="dn-settings__frit" />
		<ListPageHeader
			title="Settings"
			lede="Manage your preferences and app settings."
			ticket="DN / CC 3.2"
			compact
		/>
	</div>

	<div
		class="flex flex-col gap-6 px-4 pb-6 sm:px-6 lg:min-h-0 lg:flex-1 lg:flex-row lg:px-8 lg:pb-0"
	>
		<!-- the margin and padding keep the search box's focus ring inside the scroll edge -->
		<aside
			class="w-full lg:-mx-1 lg:-mt-1 lg:w-64 lg:shrink-0 lg:min-h-0 lg:overflow-y-auto lg:px-1 lg:pt-1 lg:pb-6"
		>
			<SettingsRail
				{pages}
				active={activeTab}
				onselect={selectTab}
				{todo}
				{updateAvailable}
				bind:query
				matches={matches.length}
				onfirst={() => matches[0] && openBlock(matches[0].block)}
			/>
		</aside>

		<main class="dn-set-pane min-w-0 flex-1 lg:min-h-0 lg:overflow-y-auto lg:pb-8">
			{#if searching}
				<SettingsSearchResults {query} {matches} onopen={openBlock} />
			{/if}
			<div class="dn-set-pane__page" hidden={searching}>
				<!-- an old link to the Home tab is on its way to Home: open no tab for it -->
				{#if page.url.searchParams.get('tab') !== 'home'}
					<SettingsTabContent tab={activeTab} isAdmin={authStore.isAdmin} />
				{/if}
			</div>
		</main>
	</div>
</div>

<UnsavedChangesGuard />

<style>
	.dn-settings__head {
		position: relative;
		isolation: isolate;
	}
	.dn-settings__head :global(.dn-settings__frit) {
		z-index: -1;
	}
</style>
