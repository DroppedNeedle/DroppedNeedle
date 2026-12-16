<script lang="ts">
	import { page } from '$app/state';
	import { goto, replaceState } from '$app/navigation';
	import { ChevronLeft, CircleArrowUp } from 'lucide-svelte';
	import { MediaQuery } from 'svelte/reactivity';
	import SettingsSearchResults from '$lib/features/settings/components/SettingsSearchResults.svelte';
	import SettingsTabContent from '$lib/features/settings/components/SettingsTabContent.svelte';
	import { landOn, stopLanding } from '$lib/features/settings/components/settingsLanding';
	import { createSettingsNeeds } from '$lib/features/settings/components/settingsNeeds.svelte';
	import { searchSettings } from '$lib/features/settings/components/settingsSearch';
	import {
		SETTINGS_BLOCKS,
		SETTINGS_GROUPS,
		SETTINGS_PAGES,
		isSettingsBlock,
		profileHref,
		settingsHref,
		settingsPageHref,
		settingsTarget,
		type BlockId,
		type SettingsGroupId,
		type SettingsPageId
	} from '$lib/features/settings/state/settingsPages';
	import { SETTINGS_PAGE_CODE } from '$lib/features/settings/components/settingsTabs';
	import { getUpdateCheckQuery } from '$lib/shell/version.svelte';
	import Button from '$lib/ui/Button.svelte';
	import FritEdge from '$lib/ui/FritEdge.svelte';
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';
	import SettingsRail from '$lib/features/settings/components/SettingsRail.svelte';
	import '$lib/features/settings/components/settings.css';
	import UnsavedChangesGuard from '$lib/ui/UnsavedChangesGuard.svelte';
	import { confirmLeave, hasUnsavedSettings } from '$lib/ui/settingsSection.svelte';
	import { withBasePath } from '$lib/utils/basePath';

	// Only admins reach this page: `+page.ts` sends everyone else to Profile.
	const updateCheckQuery = getUpdateCheckQuery();
	const updateAvailable = $derived(updateCheckQuery.data?.update_available ?? false);
	const todo = createSettingsNeeds();
	const pages = Object.keys(SETTINGS_PAGES) as SettingsPageId[];
	const groups = (Object.keys(SETTINGS_GROUPS) as SettingsGroupId[]).map((id) => ({
		id,
		label: SETTINGS_GROUPS[id],
		pages: pages
			.filter((page) => SETTINGS_PAGES[page].group === id)
			.map((page) => ({
				id: page,
				label: SETTINGS_PAGES[page].label,
				line: SETTINGS_PAGE_CODE[page].line
			}))
	}));

	const phone = new MediaQuery('max-width: 1023px');
	const target = $derived(settingsTarget(page.url.searchParams.get('tab'), page.url.hash.slice(1)));
	// A phone opens on the list of pages until one is chosen; never while an
	// edit is unsaved, so turning the phone or resizing keeps it in view.
	const atList = $derived(phone.current && !target && !hasUnsavedSettings());

	let activeTab = $state<SettingsPageId>(
		settingsTarget(page.url.searchParams.get('tab'), page.url.hash.slice(1))?.page ?? pages[0]
	);
	let query = $state('');
	const searching = $derived(query.trim().length > 0);
	const matches = $derived(searchSettings(query, true));

	// From the phone's list a page is its own history entry, so Back returns to the list.
	function openFromList(href: string) {
		query = '';
		void goto(href, { state: { fromList: true } });
	}

	function selectTab(id: SettingsPageId) {
		if (atList) return openFromList(settingsPageHref(id));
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
	function openBlock(block: BlockId) {
		// a block on Profile is another page
		if (!isSettingsBlock(block)) return confirmLeave(() => void goto(profileHref(block)));
		if (atList) return openFromList(settingsHref(block));
		const go = () => {
			query = '';
			activeTab = SETTINGS_BLOCKS[block];
			replaceState(settingsHref(block), {});
			landOn(block);
		};
		if (SETTINGS_BLOCKS[block] === activeTab) go();
		else confirmLeave(go);
	}

	// Back to the list: the step back when the page came from it, else the list
	// in place of this page. Either asks first while an edit is unsaved.
	function backToList() {
		if (page.state.fromList) history.back();
		else void goto(withBasePath('/settings'), { replaceState: true });
	}

	// A link into Settings, from another page or this one, opens its page and
	// lands on its block.
	$effect(() => {
		const next = target;
		if (!next) return;
		activeTab = next.page;
		if (next.block) {
			query = '';
			landOn(next.block);
		}
	});
</script>

<svelte:head><title>Settings - DroppedNeedle</title></svelte:head>

{#snippet marks(id: string)}
	{@const waiting = todo(id as SettingsPageId)}
	{#if waiting > 0}<span class="dn-rail__todo">{waiting} to do</span>{/if}
	{#if id === 'about' && updateAvailable}
		<span class="dn-rail__update">
			<CircleArrowUp class="size-3" aria-hidden="true" />
			Update
		</span>
	{/if}
{/snippet}

<div class="dn-settings flex min-h-screen flex-col lg:h-full lg:min-h-0">
	<!-- Desktop is an app-style two-pane layout inside the shell's locked
	     viewport column: the page itself doesn't scroll; the rail and the
	     content pane each scroll on their own. A phone shows the list of pages,
	     or one page with the way back to the list. -->
	<div class="dn-settings__head lg:shrink-0">
		<FritEdge place="top-left" class="dn-settings__frit" />
		<FritEdge place="top-right" class="dn-settings__frit" />
		<ListPageHeader
			title="Settings"
			lede="What applies to everyone on this server."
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
			class:max-lg:hidden={!atList}
		>
			<SettingsRail
				{groups}
				active={activeTab}
				onselect={(id) => selectTab(id as SettingsPageId)}
				label="Settings pages"
				{marks}
				list={!searching}
				bind:query
				matches={matches.length}
				onfirst={() => matches[0] && openBlock(matches[0].block)}
			/>
		</aside>

		<main
			class="dn-set-pane min-w-0 flex-1 lg:min-h-0 lg:overflow-y-auto lg:pb-8"
			class:max-lg:hidden={atList && !searching}
		>
			{#if !atList}
				<div class="mb-4 lg:hidden">
					<Button variant="ghost" size="sm" icon={ChevronLeft} onclick={backToList}>
						All settings
					</Button>
				</div>
			{/if}
			{#if searching}
				<SettingsSearchResults {query} {matches} onopen={openBlock} />
			{/if}
			<div class="dn-set-pane__page" hidden={searching}>
				{#if !atList}
					<SettingsTabContent tab={activeTab} isAdmin />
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
