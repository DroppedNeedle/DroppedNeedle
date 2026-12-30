<!--
	Profile: what applies to one person, one section at a time. The header
	stays at the top. On a desktop a sticky menu sits beside the open section
	and the page scrolls as a page; your year opens the Account section. Below
	1024px Profile opens on the list of sections, with your year above it, and
	a section opened from it has "All of Profile" at the top and Back returns
	to the list. Choices save at once; what a person types has its own Save in
	its row.
-->
<script lang="ts">
	import { ChevronLeft, CircleAlert, LogOut, RefreshCw, Settings } from 'lucide-svelte';
	import { onMount } from 'svelte';
	import { MediaQuery } from 'svelte/reactivity';
	import { page } from '$app/state';
	import { goto, replaceState } from '$app/navigation';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { withBasePath } from '$lib/utils/basePath';
	import { logout } from '$lib/utils/logout';
	import { getProfileQuery } from '$lib/features/profile/queries/profile.svelte';
	import { refreshConnections } from '$lib/features/profile/queries/ConnectionsMutations.svelte';
	import ProfileHeader from '$lib/features/profile/components/ProfileHeader.svelte';
	import ProfileSectionBody from '$lib/features/profile/components/ProfileSectionBody.svelte';
	import YearReviewCard from '$lib/features/year/components/YearReviewCard.svelte';
	import SettingsPaneHeader from '$lib/features/settings/components/SettingsPaneHeader.svelte';
	import SettingsRail from '$lib/features/settings/components/SettingsRail.svelte';
	import SettingsSearchResults from '$lib/features/settings/components/SettingsSearchResults.svelte';
	import { landOn, stopLanding } from '$lib/features/settings/components/settingsLanding';
	import { findSettings, type SearchArea } from '$lib/features/settings/components/blockSearch';
	import {
		PROFILE_AREA,
		PROFILE_SECTION_CODE
	} from '$lib/features/settings/components/profileSearch';
	import {
		PROFILE_BLOCKS,
		PROFILE_SECTIONS,
		isProfileBlock,
		profileHref,
		profileTarget,
		settingsHref,
		type BlockId,
		type ProfileSectionId
	} from '$lib/features/settings/state/settingsPages';
	import '$lib/features/settings/components/settings.css';
	import '$lib/features/profile/components/profile.css';
	import Button from '$lib/ui/Button.svelte';
	import UnsavedChangesGuard from '$lib/ui/UnsavedChangesGuard.svelte';
	import { confirmLeave, hasUnsavedSettings } from '$lib/ui/settingsSection.svelte';

	const profileQuery = getProfileQuery(() => authStore.user?.id ?? '');
	const profile = $derived(profileQuery.data);

	const sections = Object.keys(PROFILE_SECTIONS) as ProfileSectionId[];
	const groups = [
		{
			id: 'profile',
			pages: sections.map((id) => ({
				id,
				label: PROFILE_SECTIONS[id].label,
				line: PROFILE_SECTION_CODE[id].line,
				icon: PROFILE_SECTION_CODE[id].icon
			}))
		}
	];

	const phone = new MediaQuery('max-width: 1023px');
	const target = $derived(profileTarget(page.url.hash.slice(1)));
	// A phone opens on the list of sections until one is chosen; never while
	// an edit is unsaved, so turning the phone or resizing keeps it in view.
	const atList = $derived(phone.current && !target && !hasUnsavedSettings());

	let active = $state<ProfileSectionId>(
		profileTarget(page.url.hash.slice(1))?.section ?? 'account'
	);
	let query = $state('');
	const searching = $derived(query.trim().length > 0);
	// An admin finds Settings' rows too. Their words load the first time an
	// admin searches; a member never loads them.
	let settingsArea = $state.raw<SearchArea | null>(null);
	$effect(() => {
		if (!searching || !authStore.isAdmin || settingsArea) return;
		void import('$lib/features/settings/components/settingsSearch').then(
			(words) => (settingsArea = words.settingsArea(true))
		);
	});
	const matches = $derived(
		findSettings(query, settingsArea ? [PROFILE_AREA, settingsArea] : [PROFILE_AREA])
	);
	let pane = $state<HTMLElement | null>(null);

	// A section picked lower down the page starts at its top.
	function showTop() {
		if (pane && pane.getBoundingClientRect().top < 0) pane.scrollIntoView({ block: 'start' });
	}

	// From the phone's list a section is its own history entry, so Back returns to the list.
	function openFromList(href: string) {
		query = '';
		void goto(href, { state: { fromList: true } });
	}

	function selectSection(id: string) {
		const section = id as ProfileSectionId;
		if (atList) return openFromList(profileHref(section));
		if (section === active) {
			query = '';
			return;
		}
		confirmLeave(() => {
			stopLanding();
			query = '';
			active = section;
			replaceState(profileHref(section), {});
			showTop();
		});
	}

	// The open section stays mounted under the results, so its edits stay
	// too; only a block in another section asks first.
	function openBlock(block: BlockId) {
		// a block in Settings is another page
		if (!isProfileBlock(block)) return confirmLeave(() => void goto(settingsHref(block)));
		if (atList) return openFromList(profileHref(block));
		const go = () => {
			query = '';
			active = PROFILE_BLOCKS[block];
			replaceState(profileHref(block), {});
			landOn(block);
		};
		if (PROFILE_BLOCKS[block] === active) go();
		else confirmLeave(go);
	}

	// Back to the list: the step back when the section came from it, else the
	// list in place of this section. Either asks first while an edit is unsaved.
	function backToList() {
		if (page.state.fromList) history.back();
		else void goto(withBasePath('/profile'), { replaceState: true });
	}

	// A link into Profile, from another page or this one, old addresses
	// included, opens its section and lands on its row.
	$effect(() => {
		const next = target;
		if (!next) return;
		active = next.section;
		if (next.block) {
			query = '';
			landOn(next.block);
		}
	});

	// Spotify and Sonos send the person back here once they have approved a
	// link, or not.
	onMount(() => {
		const sonos = page.url.searchParams.get('sonos');
		if (sonos === 'connected' || sonos === 'error') {
			if (sonos === 'connected') {
				toastStore.show({ message: 'Sonos connected successfully', type: 'success' });
				void refreshConnections();
			} else {
				toastStore.show({ message: 'Sonos connection failed. Please try again.', type: 'error' });
			}
			void goto(profileHref('my-sonos'), { replaceState: true, noScroll: true, keepFocus: true });
			return;
		}
		const spotify = page.url.searchParams.get('spotify');
		if (spotify !== 'connected' && spotify !== 'error') return;
		if (spotify === 'connected') {
			toastStore.show({ message: 'Spotify connected successfully', type: 'success' });
			void refreshConnections();
		} else {
			toastStore.show({ message: 'Spotify connection failed. Please try again.', type: 'error' });
		}
		void goto(profileHref('my-spotify'), { replaceState: true, noScroll: true, keepFocus: true });
	});
</script>

<svelte:head>
	<title>Profile - DroppedNeedle</title>
</svelte:head>

<div class="pf-page">
	{#if profileQuery.isPending}
		<div class="flex items-center gap-7 px-8 pt-6 pb-7">
			<div class="skeleton size-36 shrink-0 rounded-full"></div>
			<div class="flex flex-col gap-3">
				<div class="skeleton h-4 w-40"></div>
				<div class="skeleton h-20 w-96 max-w-[60vw]"></div>
			</div>
		</div>
	{:else if profile}
		<div class:max-lg:hidden={!atList}>
			<ProfileHeader {profile} />
		</div>
	{:else if profileQuery.isError}
		<div class="flex flex-col items-center gap-4 py-16 text-center">
			<CircleAlert class="size-10 text-muted" />
			<p class="text-muted">Failed to load profile</p>
			<Button
				variant="primary"
				size="display-sm"
				icon={RefreshCw}
				onclick={() => void profileQuery.refetch()}
			>
				Try Again
			</Button>
		</div>
	{/if}

	{#if profile}
		<div class="pf-layout">
			<aside class="pf-menu" class:max-lg:hidden={!atList}>
				{#if atList && !searching}
					<div class="mb-4 lg:hidden"><YearReviewCard /></div>
				{/if}
				<SettingsRail
					{groups}
					{active}
					onselect={selectSection}
					label="Profile sections"
					list={!searching}
					bind:query
					matches={matches.length}
					onfirst={() => matches[0] && openBlock(matches[0].block)}
				/>
				<!-- the hide sits on a wrapper: the foot's own display would beat it -->
				<div class:max-lg:hidden={!atList || searching}>
					<div class="pf-foot">
						{#if authStore.isAdmin}
							<Button variant="outline" size="sm" icon={Settings} href={withBasePath('/settings')}>
								Open Settings
							</Button>
						{/if}
						<Button variant="danger-outline" size="sm" icon={LogOut} onclick={() => void logout()}>
							Sign out
						</Button>
					</div>
				</div>
			</aside>

			<div class="pf-pane min-w-0" class:max-lg:hidden={atList && !searching} bind:this={pane}>
				<div class="dn-set-pane">
					{#if !atList}
						<div class="lg:hidden">
							<Button variant="ghost" size="sm" icon={ChevronLeft} onclick={backToList}>
								All of Profile
							</Button>
						</div>
					{/if}
					{#if searching}
						<SettingsSearchResults {query} {matches} onopen={openBlock} />
					{/if}
					<div class="dn-set-pane__page" hidden={searching}>
						{#if !atList}
							{#if active === 'account'}
								<div class="max-lg:hidden"><YearReviewCard /></div>
							{/if}
							<SettingsPaneHeader
								title={PROFILE_SECTIONS[active].label}
								description={PROFILE_SECTION_CODE[active].line}
							/>
							{#key active}
								<ProfileSectionBody section={active} />
							{/key}
						{/if}
					</div>
				</div>
			</div>
		</div>
	{/if}
</div>

<UnsavedChangesGuard />

<style>
	.pf-page {
		min-height: 100vh;
		padding-bottom: 3rem;
	}

	.pf-layout {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 1.5rem;
		max-width: 92rem;
		padding: 1rem 1rem 0;
	}
	@media (min-width: 640px) {
		.pf-layout {
			padding-inline: 1.5rem;
		}
	}
	@media (min-width: 1024px) {
		.pf-layout {
			grid-template-columns: 15rem minmax(0, 1fr);
			gap: 2rem;
			padding: 0.5rem 2rem 0;
			align-items: start;
		}
		/* the menu stays in view under the top bar while the section scrolls */
		.pf-menu {
			position: sticky;
			top: calc(4rem + 1.5rem);
		}
	}

	/* The page scrolls, not the pane: a block a link lands on, and the pane's
	   top, clear the top bar, and a row's own save pins clear of the player. */
	.pf-pane {
		--dn-savebar-bottom: initial;
		scroll-margin-top: 5.5rem;
	}
	.pf-pane :global([data-settings-block]) {
		scroll-margin-top: 5.5rem;
	}

	.pf-foot {
		display: flex;
		flex-wrap: wrap;
		gap: 0.625rem;
		margin-top: 1.25rem;
	}
</style>
