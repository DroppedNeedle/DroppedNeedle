<script lang="ts">
	import { settingsPageHref } from '$lib/features/settings/state/settingsPages';
	import { House, Lock, Music, Download, SlidersHorizontal, Users } from 'lucide-svelte';
	import { page } from '$app/state';
	import { replaceState } from '$app/navigation';
	import ServiceErrorState from '$lib/ui/ServiceErrorState.svelte';
	import ServicePromptCard, {
		promptsFor
	} from '$lib/features/discover/components/ServicePromptCard.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import LiveUpdatingBadge from '$lib/ui/LiveUpdatingBadge.svelte';
	import { formatLastUpdated, getGreeting } from '$lib/utils/formatting';
	import { isDismissed } from '$lib/features/discover/state/dismissedPrompts';
	import HomeBuiltinWidget from '$lib/features/home/components/HomeBuiltinWidget.svelte';
	import CustomWidget from '$lib/features/home/components/CustomWidget.svelte';
	import CardSlot from '$lib/features/home/components/CardSlot.svelte';
	import { getHomeQuery } from '$lib/features/home/queries/home.svelte';
	import {
		fetchHouseLayout,
		fetchInheritedLayout,
		getMyLayoutQuery,
		type BuiltinWidgetInfo,
		type EditTarget,
		type PageLayoutResponse,
		type ResolvedBoardItem,
		type ResolvedPageLayoutDocument,
		type SharedPageLayoutResponse
	} from '$lib/features/home/queries/layouts.svelte';
	import {
		BUILTIN_RULES,
		defaultHomeDocument,
		hiddenForRole,
		isCardSpot,
		toHomeItem,
		unavailableText,
		type HomeBoardItem
	} from '$lib/features/home/state/widgets';
	import type { ArrangeStart, HomeArrangeSession } from '$lib/features/home/arrange';
	import { nowPlayingMerged } from '$lib/features/player/state/nowPlayingMerged.svelte';
	import { useDiscoverActivity } from '$lib/features/discover/queries/DiscoverDemand.svelte';
	import Board from '$lib/ui/Board.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import CardTitle from '$lib/ui/CardTitle.svelte';
	import ContextMenu from '$lib/ui/ContextMenu.svelte';
	import LazySection from '$lib/ui/LazySection.svelte';
	import { placeGrid, type BoardItemMeta, type BoardWidgetContext } from '$lib/ui/board/layout';

	type ArrangeModule = typeof import('$lib/features/home/arrange');
	interface Chrome {
		hide(item: HomeBoardItem): void;
		edit(item: HomeBoardItem): void;
		leaveThen(next: () => void): void;
	}

	useDiscoverActivity(() => ({ feature: 'home' }));

	const homeQuery = getHomeQuery();
	const layoutQuery = getMyLayoutQuery('home');
	const layout = $derived(layoutQuery.data);
	const homeData = $derived(homeQuery.data);
	const loading = $derived(homeQuery.isLoading);
	const isUpdating = $derived(homeQuery.isRefetching);
	const lastUpdated = $derived(homeQuery.dataUpdatedAt ? new Date(homeQuery.dataUpdatedAt) : null);
	const playing = $derived(nowPlayingMerged.sessions.length > 0);

	// The board waits for the layout, so nobody sees widgets they hid; a
	// layout that cannot be read falls back to the built-in default.
	const known = $derived(layout !== undefined || layoutQuery.isError);
	const saved = $derived<ResolvedPageLayoutDocument>(layout?.document ?? defaultHomeDocument());
	const savedIds = $derived(new Set(saved.items.map((entry) => entry.id)));

	const targets = $derived(layout?.edit_targets ?? []);
	const canOwn = $derived(targets.includes('own'));
	const canHouse = $derived(targets.includes('house'));

	let arrange = $state<{ module: ArrangeModule; session: HomeArrangeSession } | null>(null);
	let chrome = $state<Chrome | null>(null);
	let opening = $state(false);
	let boardFrame = $state<HTMLElement | null>(null);
	const session = $derived(arrange?.session ?? null);
	const editingHouse = $derived(session?.target === 'house');

	type Readiness = Pick<BoardItemMeta, 'available' | 'unavailableReason' | 'unavailableFix'>;
	const viewer = $derived({ isAdmin: authStore.isAdmin, isCurator: authStore.isTrusted });

	// Whether a widget can show now. One that cannot takes no space in view
	// mode and says why on its slot while arranging.
	function readiness(entry: ResolvedBoardItem): Readiness {
		if (!entry.available) {
			return {
				available: false,
				...unavailableText(entry, entry.unavailable_reason, authStore.isAdmin)
			};
		}
		if (entry.kind === 'custom' || isCardSpot(entry)) return { available: true };
		if (entry.kind !== 'builtin') return { available: false };
		switch (entry.widget) {
			case 'your_music_card':
			case 'import_card':
				return { available: true };
			case 'now_playing_card':
				return playing
					? { available: true }
					: { available: false, unavailableReason: 'Appears here while something is playing' };
			case 'discover_preview_card':
				return homeData?.discover_preview
					? { available: true }
					: { available: false, unavailableReason: 'Shows when your weekly set is out' };
			default:
				// a shelf holds its place while Home first loads
				if (!homeData) return { available: homeQuery.isPending };
				if (homeData.sections.some((section) => section.key === entry.widget)) {
					return { available: true };
				}
				return {
					available: false,
					unavailableReason: savedIds.has(entry.id) ? 'Nothing here yet' : 'Fills in once saved'
				};
		}
	}

	const boardItems = $derived.by((): HomeBoardItem[] => {
		if (session) {
			return session.items.map((item) => ({
				...item,
				...readiness(item.entry),
				...session.chrome(item)
			}));
		}
		// one this viewer's role cannot use is never shown, but holds its cell,
		// so the widget beside it can run into its tracks
		return placeGrid(saved.items).map((entry) => {
			if (hiddenForRole(entry, viewer)) return toHomeItem(entry, false);
			const ready = readiness(entry);
			return toHomeItem(entry, ready.available, ready);
		});
	});
	// the first two shelves are in the first screen: their covers load at once
	const eager = $derived(
		new Set(
			boardItems
				.filter((item) => item.available && item.maxRows > 1)
				.slice(0, 2)
				.map((item) => item.id)
		)
	);
	const showsSomething = $derived(boardItems.some((item) => item.available));
	// a layout of cards only has no shelves to be empty
	const shelvesShown = $derived(
		saved.items.some(
			(entry) =>
				entry.kind === 'builtin' && entry.available && BUILTIN_RULES[entry.widget].maxRows > 1
		)
	);
	// the ticket waits for the layout too, so one turned off is never read
	const showYear = $derived(session ? session.showYear : known && saved.show_year_in_review);

	let servicePrompts = $derived(promptsFor(homeData?.service_prompts || [], authStore.isAdmin));
	let downloadClientConfigured = $derived(homeData?.integration_status?.download_client ?? true);
	let downloadClientPrompt = $derived(servicePrompts.find((p) => p.service === 'download-client'));
	// the welcome card stands in for the prompts until a download source is set
	let welcome = $derived(!downloadClientConfigured && !!downloadClientPrompt);

	const getOtherPrompts = () => {
		return servicePrompts.filter((p) => p.service !== 'download-client' && !isDismissed(p.service));
	};
	let otherPrompts = $derived(getOtherPrompts());

	function handlePromptDismiss(_service: string) {
		otherPrompts = getOtherPrompts();
	}

	// ---- arranging ----

	// Built-ins as this viewer can see them, for a document built here.
	function annotated(
		doc: ResolvedPageLayoutDocument,
		builtins: BuiltinWidgetInfo[]
	): ResolvedPageLayoutDocument {
		return {
			...doc,
			items: doc.items.map((entry) => {
				if (entry.kind !== 'builtin') return entry;
				const info = builtins.find((each) => each.widget === entry.widget);
				return info
					? { ...entry, available: info.available, unavailable_reason: info.unavailable_reason }
					: entry;
			})
		};
	}

	function ownStart(mine: PageLayoutResponse, inherited: ResolvedPageLayoutDocument): ArrangeStart {
		return {
			target: 'own',
			document: mine.document,
			revision: mine.revision,
			hasOwn: mine.has_personal_layout,
			houseCustomized: false,
			inherited,
			builtins: mine.builtins,
			viewer,
			codeCards: {
				policy: mine.code_cards_policy,
				canAuthor: mine.can_author_code_cards,
				cspEnforced: mine.csp_enforced ?? false
			}
		};
	}

	function houseStart(house: SharedPageLayoutResponse): ArrangeStart {
		return {
			target: 'house',
			document: house.document,
			revision: house.revision,
			hasOwn: false,
			houseCustomized: house.is_customized,
			inherited: annotated(defaultHomeDocument(), house.builtins),
			builtins: house.builtins,
			viewer,
			codeCards: {
				policy: house.code_cards_policy,
				canAuthor: house.can_author_code_cards,
				cspEnforced: house.csp_enforced ?? false
			}
		};
	}

	function setParam(value: string | null) {
		const url = new URL(page.url);
		if (value) url.searchParams.set('customise', value);
		else url.searchParams.delete('customise');
		if (url.href !== page.url.href) replaceState(url, {});
	}

	async function enter(target: EditTarget) {
		const mine = layout;
		if (arrange || opening || !mine) return;
		opening = true;
		try {
			// Reset puts back what the board falls back to. With no layout of
			// their own that is what the person sees now; with one, the server
			// says, so a reset is only ever made to the draft.
			const [module, house, inherited] = await Promise.all([
				import('$lib/features/home/arrange'),
				target === 'house' ? fetchHouseLayout('home') : Promise.resolve(null),
				target === 'own' && mine.has_personal_layout
					? fetchInheritedLayout('home')
					: Promise.resolve(null)
			]);
			const start = house
				? houseStart(house)
				: ownStart(mine, inherited?.document ?? mine.document);
			const session = new module.HomeArrangeSession(start);
			setParam(target === 'house' ? 'house' : '1');
			arrange = { module, session };
		} catch {
			toastStore.show({ message: "Couldn't open arranging. Try again.", type: 'error' });
			setParam(null);
		} finally {
			opening = false;
		}
	}

	function leave() {
		setParam(null);
		arrange = null;
		chrome = null;
	}

	function backToMine() {
		if (!chrome) return;
		chrome.leaveThen(() => void enter('own'));
	}

	// `?customise=1` opens arranging where it is allowed (old links to the
	// Home settings land here); `?customise=house` opens the house layout for
	// an admin. Anyone else lands on Home as it is.
	$effect(() => {
		const wanted = page.url.searchParams.get('customise');
		if (!wanted || !layout || arrange || opening) return;
		if (wanted === 'house') {
			if (authStore.isAdmin) void enter('house');
			else setParam(null);
		} else if (canOwn) void enter('own');
		else if (canHouse) void enter('house');
		else setParam(null);
	});

	// arranging stops when the admin's mode takes it away
	$effect(() => {
		if (!session || !layout) return;
		const allowed = session.target === 'house' ? authStore.isAdmin : canOwn;
		if (allowed) return;
		toastStore.show({ message: 'Your admin set the Home layout.', type: 'info' });
		leave();
	});

	const houseLine = $derived(
		layout?.mode === 'force'
			? 'Everyone sees this. Their own layouts are kept.'
			: layout?.mode === 'house_default'
				? 'People without their own layout see this.'
				: 'Nobody sees this until Personalization is set to House default or Force.'
	);
</script>

<svelte:head>
	<title>Home - DroppedNeedle</title>
</svelte:head>

{#snippet homeWidget({ item, look, perRow }: BoardWidgetContext<HomeBoardItem>)}
	<svelte:boundary>
		{#if item.entry.kind === 'builtin'}
			<HomeBuiltinWidget
				widget={item.entry.widget}
				{look}
				rows={item.rows}
				{perRow}
				home={homeData}
				eager={eager.has(item.id)}
			/>
		{:else if item.entry.kind === 'custom'}
			<LazySection minHeight={item.rows > 1 ? '20rem' : '10rem'}>
				<CustomWidget config={item.entry.config} {look} rows={item.rows} {perRow} />
			</LazySection>
		{:else if isCardSpot(item.entry)}
			<CardSlot
				entry={item.entry}
				{look}
				rows={item.rows}
				arranging={session !== null}
				cspEnforced={layout?.csp_enforced ?? false}
			/>
		{/if}

		{#snippet failed(_error, reset)}
			<p class="flex flex-wrap items-center gap-2 text-sm" role="alert">
				Couldn't show {item.title}.
				<Button variant="caps-link" size="xs" onclick={() => reset()}>Retry</Button>
			</p>
		{/snippet}
	</svelte:boundary>
{/snippet}

<div class="min-h-[calc(100vh-200px)]">
	{#if editingHouse}
		<div class="px-4 pt-6 sm:px-6 lg:px-8">
			<Card variant="note" padding="sm">
				<div class="flex flex-wrap items-center gap-3">
					<Users class="size-5 shrink-0" aria-hidden="true" />
					<div class="min-w-0 flex-1">
						<p class="font-semibold">Editing the house layout</p>
						<p class="text-sm text-muted">{houseLine}</p>
					</div>
					{#if canOwn}
						<Button variant="caps-link" size="sm" onclick={backToMine}>Back to my Home</Button>
					{/if}
				</div>
			</Card>
		</div>
	{/if}

	<header
		class="flex flex-col gap-4 px-4 pt-8 pb-6 sm:px-6 sm:pt-10 sm:pb-8 md:flex-row md:items-start md:justify-between lg:px-8"
	>
		<div class="min-w-0">
			<h1 class="greeting font-display text-title">
				<Music class="greeting-note" aria-hidden="true" />
				{getGreeting()}
			</h1>
			{#if showsSomething}
				<p class="mt-3 max-w-xl text-base text-muted">
					Discover music, explore your library, and find new favorites.
				</p>
			{/if}
		</div>
		<div class="flex flex-col gap-4 md:shrink-0 md:flex-row md:items-center md:gap-5 lg:gap-6">
			<div
				class="order-1 flex shrink-0 items-center justify-between gap-4 md:order-2 md:flex-col md:items-end md:pt-2"
			>
				{#if arrange}
					{@const YearSwitch = arrange.module.YearTicketSwitch}
					<YearSwitch session={arrange.session} />
				{:else}
					{#if isUpdating || homeData?.refreshing}
						<LiveUpdatingBadge label="Refreshing" />
					{:else if lastUpdated && !loading}
						<span class="header-meta text-muted">Updated {formatLastUpdated(lastUpdated)}</span>
					{/if}
					{#if canOwn && canHouse}
						<ContextMenu
							trigger="text"
							label="Customise"
							textIcon={SlidersHorizontal}
							items={[
								{ label: 'My Home', icon: House, onclick: () => void enter('own') },
								{ label: 'House layout', icon: Users, onclick: () => void enter('house') }
							]}
						/>
					{:else if canOwn || canHouse}
						<span class="customise ml-auto md:ml-0">
							<Button
								variant="caps-link"
								size="sm"
								icon={SlidersHorizontal}
								loading={opening}
								onclick={() => void enter(canOwn ? 'own' : 'house')}
							>
								Customise
							</Button>
						</span>
					{:else if layout}
						<span class="header-meta ml-auto text-muted md:ml-0">
							<Lock class="size-3.5" aria-hidden="true" />
							Layout set by your admin
						</span>
					{/if}
				{/if}
			</div>
			{#if session}
				{#if showYear}
					<div class="year-slot order-2 md:order-1">
						{#await import('$lib/features/year/components/YearHomeTicket.svelte') then { default: YearHomeTicket }}
							<YearHomeTicket />
						{/await}
					</div>
				{:else}
					<p class="year-ghost order-2 md:order-1">Year ticket hidden</p>
				{/if}
			{:else if showYear}
				{#await import('$lib/features/year/components/YearHomeTicket.svelte') then { default: YearHomeTicket }}
					<YearHomeTicket class="order-2 md:order-1" />
				{/await}
			{/if}
		</div>
	</header>

	<div class="space-y-6 px-4 sm:space-y-8 sm:px-6 lg:px-8">
		{#if !session}
			{#if welcome && downloadClientPrompt}
				<Card
					class="relative overflow-hidden border-2 border-accent/40 bg-linear-to-br from-accent/20 via-accent/10 to-base-200 shadow-xl"
				>
					<div class="flex flex-col items-center gap-2 py-6 text-center stagger-fade-in">
						<Music class="h-16 w-16 mb-4 animate-float text-accent" />
						<CardTitle class="block text-2xl sm:text-4xl lg:text-5xl font-bold mb-2">
							Welcome to <span class="text-primary">DroppedNeedle</span>!
						</CardTitle>
						<p class="text-muted max-w-lg mb-6">
							Connect a download source to fetch your requests. Until then, requests wait.
						</p>
						<div class="flex flex-wrap justify-center gap-2 mb-6">
							{#each downloadClientPrompt.features as feature (feature)}
								<span class="badge badge-accent badge-lg">{feature}</span>
							{/each}
						</div>
						<Button variant="accent" size="lg" icon={Download} href={settingsPageHref('sources')}>
							Set up a download source
						</Button>
					</div>
				</Card>
			{/if}

			{#if otherPrompts.length > 0 && !welcome}
				<div class="space-y-3">
					{#each otherPrompts as prompt, i (`prompt-${i}`)}
						<ServicePromptCard {prompt} ondismiss={handlePromptDismiss} />
					{/each}
				</div>
			{/if}
		{/if}

		{#if known}
			<div bind:this={boardFrame}>
				<Board
					items={boardItems}
					arranging={session !== null}
					label="Home widgets"
					tapeLook={editingHouse ? 'inverse' : 'acid'}
					widget={homeWidget}
					onchange={(items) => session?.arranged(items)}
					onhide={(item) => chrome?.hide(item)}
					onedit={(item) => chrome?.edit(item)}
				/>
			</div>
		{/if}

		{#if !session && homeQuery.error && !homeData}
			<ServiceErrorState error={homeQuery.error} what="Home" onretry={() => homeQuery.refetch()} />
		{/if}

		{#if arrange}
			{@const ArrangeChrome = arrange.module.ArrangeChrome}
			<ArrangeChrome
				bind:this={chrome}
				session={arrange.session}
				board={() => boardFrame}
				onleave={leave}
			/>
		{/if}

		<!-- every shelf off is the person's choice, not an empty library -->
		{#if !session && shelvesShown && !loading && homeData && homeData.sections.length === 0 && servicePrompts.length === 0}
			{#await import('$lib/features/home/components/HomeEmptyLibrary.svelte') then { default: HomeEmptyLibrary }}
				<HomeEmptyLibrary />
			{/await}
		{/if}
	</div>
</div>

<style>
	.greeting {
		display: flex;
		align-items: center;
		gap: 0.75rem;
		font-size: clamp(3.5rem, 18vw, 5.5rem);
		line-height: 0.92;
	}
	.greeting :global(.greeting-note) {
		display: none;
		width: 0.6em;
		height: 0.6em;
		flex-shrink: 0;
	}
	@media (min-width: 768px) {
		.greeting :global(.greeting-note) {
			display: block;
		}
	}

	.header-meta {
		display: inline-flex;
		align-items: center;
		gap: 0.375rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.08em;
		text-transform: uppercase;
	}

	/* the Customise link-button prints in the title colour it sits on */
	.customise {
		color: var(--dn-title);
	}

	/* while arranging, the ticket keeps its place and says whether it shows;
	   out of its season it draws nothing, and neither does its slot */
	.year-slot {
		padding: 0.375rem;
		border: 2px dashed var(--dn-action-edge);
		border-radius: 0.5rem;
	}
	.year-slot:empty {
		display: none;
	}
	.year-ghost {
		display: grid;
		place-items: center;
		min-height: 4rem;
		padding: 0.5rem 1rem;
		border: 2px dashed var(--dn-line);
		border-radius: 0.5rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.12em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
</style>
