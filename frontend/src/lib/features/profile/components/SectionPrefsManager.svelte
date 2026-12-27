<!--
	One person's sections for a page, Discover's or the sidebar's: a switch
	each, grouped, and one for all, whose line says when a change saved.
	Each change saves at once, for this person only. The sidebar's switches
	are named by their service alone; Discover's say what each section is. The bodies of the
	Discover sections and Sidebar rows on Profile.
-->
<script lang="ts">
	import { onDestroy } from 'svelte';
	import { readonlyMap } from '$lib/utils/collections';
	import { ExternalLink } from 'lucide-svelte';
	import type {
		SectionPage,
		SectionPrefItem
	} from '$lib/features/settings/queries/section-prefs.svelte';
	import {
		getSectionPrefsQuery,
		saveSectionPrefs
	} from '$lib/features/settings/queries/section-prefs.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import {
		profileHref,
		type SettingsBlockId,
		settingsHref
	} from '$lib/features/settings/state/settingsPages';

	let { page }: { page: SectionPage } = $props();

	const prefsQuery = getSectionPrefsQuery();

	// local working copy so toggles apply instantly; server state re-syncs it
	let sections = $state<SectionPrefItem[]>([]);
	let loadedFor = '';
	let saveTimer: ReturnType<typeof setTimeout> | null = null;
	let saving = $state(false);
	let savedFlash = $state(false);
	let savedFlashTimer: ReturnType<typeof setTimeout> | null = null;

	$effect(() => {
		const serverSections = prefsQuery.data?.pages?.[page];
		// adopt server state on first load / page switch, but never mid-edit
		if (serverSections && loadedFor !== page && !saveTimer && !saving) {
			sections = serverSections.map((s) => ({ ...s }));
			loadedFor = page;
		}
	});

	const zones = $derived.by(() => {
		// group across the WHOLE list (not consecutive runs): a zone appearing twice
		// would duplicate the {#each} key and crash the page
		const grouped: { zone: string; items: SectionPrefItem[] }[] = [];
		const byZone = readonlyMap<string, { zone: string; items: SectionPrefItem[] }>();
		for (const s of sections) {
			let group = byZone.get(s.zone);
			if (!group) {
				group = { zone: s.zone, items: [] };
				byZone.set(s.zone, group);
				grouped.push(group);
			}
			group.items.push(s);
		}
		return grouped;
	});

	// a switch that cannot be used here counts in neither number, as on Home
	const usable = $derived(sections.filter((s) => s.available));
	const enabledCount = $derived(usable.filter((s) => s.enabled).length);
	const allOn = $derived(usable.length > 0 && enabledCount === usable.length);

	function scheduleSave() {
		if (saveTimer) clearTimeout(saveTimer);
		saveTimer = setTimeout(() => void flushSave(), 400);
	}

	async function flushSave() {
		saveTimer = null;
		saving = true;
		try {
			await saveSectionPrefs({
				page,
				sections: sections.map((s) => ({ key: s.key, enabled: s.enabled }))
			});
			savedFlash = true;
			if (savedFlashTimer) clearTimeout(savedFlashTimer);
			savedFlashTimer = setTimeout(() => (savedFlash = false), 1500);
		} catch (error) {
			toastStore.fromError(error, "Couldn't save your section settings");
			// revert to server truth
			loadedFor = '';
			await prefsQuery.refetch();
		} finally {
			saving = false;
		}
	}

	function toggleSection(key: string) {
		sections = sections.map((s) => (s.key === key ? { ...s, enabled: !s.enabled } : s));
		scheduleSave();
	}

	function toggleAll(enabled: boolean) {
		sections = sections.map((s) => ({ ...s, enabled }));
		scheduleSave();
	}

	// Where in Settings each requirement is switched on or set up.
	const REQUIRED: Record<string, SettingsBlockId> = {
		listenbrainz: 'listenbrainz',
		library: 'library-folders',
		sound_analysis: 'sound-analysis'
	};
	const settingsFor = (requires: string | null | undefined) =>
		requires && Object.hasOwn(REQUIRED, requires) ? settingsHref(REQUIRED[requires]) : null;

	// Scrobble accounts are each user's own, on /profile. Anything else is
	// an admin's settings tab, so a member is told to ask instead.
	function connectLink(requires: string): { href: string; label: string } | null {
		if (requires === 'listenbrainz') {
			return { href: profileHref('my-listenbrainz'), label: 'Connect ListenBrainz' };
		}
		const href = authStore.isAdmin ? settingsFor(requires) : null;
		return href ? { href, label: 'Open settings' } : null;
	}

	onDestroy(() => {
		if (saveTimer) {
			clearTimeout(saveTimer);
			void flushSave();
		}
		if (savedFlashTimer) clearTimeout(savedFlashTimer);
	});
</script>

<div class="flex flex-col gap-3">
	<p class="sr-only" role="status">{saving ? 'Saving' : savedFlash ? 'Saved' : ''}</p>
	{#if prefsQuery.isLoading && sections.length === 0}
		<div
			class="skeleton h-40 w-full rounded-box"
			role="status"
			aria-busy="true"
			aria-label="Loading"
		></div>
	{:else if prefsQuery.isError && sections.length === 0}
		<div class="alert alert-error mt-4">
			<span>Couldn't load your section settings.</span>
			<Button size="sm" onclick={() => prefsQuery.refetch()}>Retry</Button>
		</div>
	{:else if sections.length > 0}
		<ToggleRow
			label={page === 'sidebar' ? 'All services' : 'All sections'}
			description={saving
				? 'Saving...'
				: savedFlash
					? 'Saved'
					: `${enabledCount} of ${usable.length} ${page === 'sidebar' ? 'services' : 'sections'} shown`}
			bind:checked={() => allOn, () => toggleAll(!allOn)}
		/>

		<div class="mt-2 space-y-5">
			{#each zones as group (group.zone)}
				<div>
					<h3 class="mb-1 px-1 text-xs font-semibold uppercase tracking-widest text-muted">
						{group.zone}
					</h3>
					<div class="divide-y divide-line border-t border-line">
						{#each group.items as section (section.key)}
							<div class="py-3">
								<div class={section.available ? undefined : 'text-muted'}>
									<ToggleRow
										label={section.title}
										description={page === 'sidebar' ? undefined : section.description}
										bind:checked={() => section.enabled, () => toggleSection(section.key)}
										disabled={!section.available}
									/>
								</div>
								{#if !section.available && section.turned_off}
									{@const href = authStore.isAdmin ? settingsFor(section.requires) : null}
									<p class="mt-1 text-xs text-muted">
										Turned off.
										{#if href}
											<a {href} class="link link-primary inline-flex items-center gap-1">
												Settings
												<ExternalLink class="h-3 w-3" aria-hidden="true" />
											</a>
										{/if}
									</p>
								{:else if !section.available && section.requires}
									{@const link = connectLink(section.requires)}
									{#if link}
										<a
											href={link.href}
											class="link link-primary mt-1 inline-flex items-center gap-1 text-xs"
										>
											{link.label}
											<ExternalLink class="h-3 w-3" aria-hidden="true" />
										</a>
									{:else}
										<p class="mt-1 text-xs text-muted">Ask an admin to set this up.</p>
									{/if}
								{/if}
							</div>
						{/each}
					</div>
				</div>
			{/each}
		</div>
	{/if}
</div>
