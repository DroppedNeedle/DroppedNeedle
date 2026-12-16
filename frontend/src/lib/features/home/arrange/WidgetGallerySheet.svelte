<!--
	The Add widgets sheet: Home's widgets in groups as index cards (Add,
	Show for a hidden one, On Home with Find it, or why it cannot show and
	where that is put right), the year ticket's switch, and the custom
	widgets: the ready-made kinds to make and the ones on this board with
	Edit and Delete, a Studio card and a Code card to make from scratch, and
	the card library (My cards, and the house's). Make, Edit, Place and
	Import a card push a view into the same sheet, one dialog deep, with
	Back to widgets; the card views load only when first opened. Everything changes the draft
	only; a new widget lands at the first place in view.
-->
<script lang="ts">
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import { Check, Code, LayoutPanelTop, Pencil, Plus, Trash2, Upload } from 'lucide-svelte';
	import { ApiError } from '$lib/api/errors';
	import { SheetBar } from '$lib/features/cards/state/sheetBar.svelte';
	import {
		createCloneCardToHouseMutation,
		getMyCardsQuery,
		type CardSettingValue,
		type CustomCardDetail,
		type CustomCardSummary
	} from '$lib/features/cards/queries/cards.svelte';
	import { getAdminCardFeedsQuery } from '$lib/features/settings/queries/cardFeeds.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import Tabs from '$lib/ui/Tabs.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { fly } from '$lib/ui/motion';
	import type { BoardWidth } from '$lib/ui/board/layout';
	import { withBasePath } from '$lib/utils/basePath';
	import type { BuiltinHomeWidget, CustomWidgetKind } from '../queries/layouts.svelte';
	import {
		BUILTIN_RULES,
		CUSTOM_RULES,
		MAX_CUSTOM_WIDGETS,
		MAX_WIDGETS,
		customTitle,
		isCardSpot,
		type HomeBoardItem
	} from '../state/widgets';
	import {
		BUILTIN_GALLERY,
		CARD_TITLES,
		CUSTOM_GALLERY,
		CUSTOM_KINDS,
		GALLERY_GROUPS,
		WIDTH_SHORT,
		ejectedLine,
		startingConfig,
		type GalleryGroup
	} from './catalog';
	import { MAX_CODE_SPOTS, type HomeArrangeSession, type PlaceableCard } from './session.svelte';
	import WidgetBuilder, { type BuilderDraft } from './WidgetBuilder.svelte';

	/** A card as Place and the spot view need it. */
	type SheetCard = PlaceableCard & Pick<CustomCardSummary, 'default_width' | 'default_rows'>;

	/** A view pushed over the gallery for a card. */
	type CardView =
		| { kind: 'code'; cardId: string | null; opened?: string }
		| { kind: 'studio'; cardId: string | null }
		| { kind: 'place'; card: SheetCard }
		| { kind: 'spot'; card: SheetCard; spot: HomeBoardItem }
		| { kind: 'import' };

	interface Props {
		open: boolean;
		session: HomeArrangeSession;
		isAdmin: boolean;
		/** A custom widget to edit: the sheet opens on its builder. */
		editing: HomeBoardItem | null;
		/** Where a new widget goes: the desktop row of the first widget in view. */
		firstRowInView: () => number;
		/** Says what changed with an Undo that lasts as long as arranging. */
		offerUndo: (message: string, undo: () => void) => void;
		/** Shows a widget already on the board. */
		onfind: (id: string) => void;
		onclose: () => void;
	}

	let { open, session, isAdmin, editing, firstRowInView, offerUndo, onfind, onclose }: Props =
		$props();

	const house = $derived(session.target === 'house');
	let group = $state<GalleryGroup>('music');
	let status = $state('');
	let draft = $state<BuilderDraft | null>(null);
	let editingId = $state<string | null>(null);
	// opened from a widget's own Edit: Cancel closes the sheet
	let direct = $state(false);
	let cardView = $state<CardView | null>(null);
	let bar = $state(new SheetBar());

	$effect(() => {
		if (!open) {
			draft = null;
			editingId = null;
			direct = false;
			cardView = null;
			leaving = null;
			placeError = '';
			return;
		}
		draft = null;
		editingId = null;
		cardView = null;
		direct = false;
		if (editing && editing.entry.kind === 'custom') {
			draft = { config: editing.entry.config, width: editing.width, rows: editing.rows };
			editingId = editing.id;
			direct = true;
		} else if (editing && isCardSpot(editing.entry)) {
			const entry = editing.entry;
			if (session.spotHasSettings(entry)) {
				push({ kind: 'spot', card: spotCard(editing), spot: editing });
			} else {
				push(editView(entry.card_kind ?? 'code', entry.card_id));
			}
			direct = true;
		}
		status = '';
	});

	const full = $derived(session.total >= MAX_WIDGETS);
	const capped = $derived(session.customCount >= MAX_CUSTOM_WIDGETS);
	const customs = $derived(session.items.filter((item) => item.entry.kind === 'custom'));

	// ---- cards ----

	const codeCards = $derived(session.codeCards);
	const cloneToHouse = createCloneCardToHouseMutation();
	let cloning = $state(false);
	let placeError = $state('');
	const cardRoutes = $derived(session.sources?.routes ?? []);
	const cardFeeds = $derived(session.sources?.feeds ?? []);
	// which feeds members may not read, for what a house card's members go without
	const adminFeeds = getAdminCardFeedsQuery(() => open && isAdmin && house);
	const library = getMyCardsQuery(
		() => 'all',
		() => open && group === 'custom'
	);
	const ownedCards = $derived(
		(library.data?.items ?? []).filter((card) => card.scope === (house ? 'house' : 'personal'))
	);
	const cardLimit = $derived(
		house ? (library.data?.limits.max_house ?? 20) : (library.data?.limits.max_personal ?? 20)
	);
	const codeSpots = $derived(session.codeCardSpotCount);
	const boardName = $derived(house ? 'the house layout' : 'this Home');
	const boardFull = $derived(
		capped
			? `${MAX_CUSTOM_WIDGETS} of ${MAX_CUSTOM_WIDGETS} custom widgets. Take one off first.`
			: full
				? `${house ? 'The house layout' : 'Home'} holds ${MAX_WIDGETS} widgets. Hide one to add another.`
				: ''
	);
	const codeSpotsFull = $derived(
		codeSpots >= MAX_CODE_SPOTS
			? `${MAX_CODE_SPOTS} of ${MAX_CODE_SPOTS} code cards on ${boardName}. Take one off first.`
			: ''
	);
	// Code card is offered to whoever the policy lets make one; an admin
	// sees it locked while code cards are off, everyone else not at all
	const codeOffered = $derived(codeCards.canAuthor || (isAdmin && codeCards.policy === 'off'));
	// a full board still takes a new card into the library, so only the
	// policy and a full library stop Make
	const libraryFull = $derived(
		library.data && ownedCards.length >= cardLimit
			? `${cardLimit} of ${cardLimit} cards. Delete one to make another.`
			: ''
	);
	const codeMakeBlocked = $derived(
		codeCards.policy === 'off' ? 'Code cards are off.' : libraryFull
	);
	// work not saved in a card's view: leaving it asks first
	let leaving = $state<(() => void) | null>(null);

	function leaveCard(next: () => void) {
		if (cardView && bar.dirty) leaving = next;
		else next();
	}
	const houseCardIds = $derived(
		new Set(session.inherited.items.flatMap((entry) => (isCardSpot(entry) ? [entry.card_id] : [])))
	);

	/** The view that edits a card of a kind. */
	function editView(kind: CustomCardSummary['kind'], cardId: string): CardView {
		return kind === 'visual' ? { kind: 'studio', cardId } : { kind: 'code', cardId };
	}

	function push(view: CardView) {
		bar = new SheetBar();
		cardView = view;
		draft = null;
		placeError = '';
	}

	function spotCard(item: HomeBoardItem): SheetCard {
		const entry = isCardSpot(item.entry) ? item.entry : null;
		return {
			id: entry?.card_id ?? '',
			kind: entry?.card_kind ?? 'code',
			scope: entry?.card_scope ?? 'personal',
			title: item.title,
			stock: entry?.card_stock ?? 'plain',
			content_hash: entry?.card_hash ?? '',
			capabilities: entry?.card_capabilities ?? {},
			default_width: item.width,
			default_rows: item.rows
		};
	}

	function placeBlockedFor(card: PlaceableCard): string {
		if ((card.kind === 'code' || card.capabilities.has_custom_code === true) && codeSpotsFull) {
			return codeSpotsFull;
		}
		return boardFull;
	}

	const placedWhere = $derived(house ? 'placed on the house layout' : 'added to Home');

	async function placeNow(
		card: SheetCard,
		choice: { settings: Record<string, CardSettingValue>; width: BoardWidth; rows: number }
	) {
		// set before any await, so a second press finds it already set
		if (cloning) return;
		placeError = '';
		let placed: PlaceableCard = card;
		if (house && card.scope === 'personal') {
			cloning = true;
			try {
				placed = await cloneToHouse.mutateAsync({ cardId: card.id });
			} catch (error) {
				placeError = refused(error, "Couldn't make the house copy. Try again.");
				status = placeError;
				return;
			} finally {
				cloning = false;
			}
		}
		session.addCard(placed, choice.width, choice.rows, firstRowInView(), choice.settings);
		status = `${card.title} ${placedWhere}`;
		onclose();
	}

	function placeCard(card: SheetCard) {
		if ((card.capabilities.settings?.length ?? 0) > 0) {
			push({ kind: 'place', card });
			return;
		}
		void placeNow(card, {
			settings: {},
			width: card.default_width,
			rows: card.default_rows
		});
	}

	function refused(error: unknown, fallback: string): string {
		return error instanceof ApiError && error.status < 500 ? error.message : fallback;
	}

	/** A Code card was saved from its editor. */
	function cardSaved(card: CustomCardDetail, made: boolean) {
		if (!made) {
			session.refreshCard(card);
			status = `${card.title} saved`;
			back();
			return;
		}
		const blocked = placeBlockedFor(card);
		if (blocked) {
			status = `${card.title} saved to ${house ? 'House cards' : 'My cards'}`;
			back();
			group = 'custom';
			return;
		}
		placeCard(card);
	}

	/** Open as code made a Code card from a Studio card: its editor opens on it. */
	function cardEjected(code: CustomCardDetail, studio: CustomCardDetail, made: boolean) {
		if (!made) session.refreshCard(studio);
		const line = ejectedLine(studio.title, house, made);
		status = line;
		push({ kind: 'code', cardId: code.id, opened: line });
	}

	function cardKept(card: CustomCardDetail) {
		status = `${card.title} is in My cards`;
		back();
		group = 'custom';
	}

	function cardDeleted(card: CustomCardSummary) {
		const removed = session.removeCardById(card.id);
		status = removed
			? `${card.title} deleted and taken off ${house ? 'the house layout' : 'Home'}`
			: `${card.title} deleted`;
	}

	function spotSaved(
		item: HomeBoardItem,
		choice: { settings: Record<string, CardSettingValue>; width: BoardWidth; rows: number }
	) {
		session.updateCardSettings(item.id, choice.settings, {
			width: choice.width,
			rows: choice.rows
		});
		status = `${item.title} spot saved`;
		back();
	}
	const tabs = $derived(
		GALLERY_GROUPS.map((each) => ({
			id: each.id,
			label: each.label,
			count: each.id === 'custom' ? session.customCount : null
		}))
	);

	function onBoard(widget: BuiltinHomeWidget): HomeBoardItem | undefined {
		return session.items.find(
			(item) => item.entry.kind === 'builtin' && item.entry.widget === widget
		);
	}

	const info = (widget: BuiltinHomeWidget) =>
		session.builtins.find((each) => each.widget === widget);

	// A built-in this viewer's role cannot use is not offered at all.
	const offered = (widget: BuiltinHomeWidget) =>
		info(widget)?.unavailable_reason !== 'role' &&
		(widget !== 'import_card' || authStore.isTrusted);

	function needs(widget: BuiltinHomeWidget): { chip: string; line: string; fix?: string } | null {
		const known = info(widget);
		if (!known || known.available || known.unavailable_reason !== 'service') return null;
		if (known.requires === 'listenbrainz') {
			return {
				chip: 'Needs ListenBrainz',
				line: 'Link ListenBrainz in',
				fix: withBasePath('/profile#scrobbling')
			};
		}
		return { chip: 'Needs a library', line: 'An admin adds the library in Settings.' };
	}

	const widths = (allowed: readonly BoardWidth[], maxRows: number) =>
		`${allowed.map((width) => WIDTH_SHORT[width]).join(' · ')} · ${maxRows > 1 ? `1-${maxRows} rows` : '1 row'}`;

	function add(widget: BuiltinHomeWidget) {
		session.showBuiltin(widget, firstRowInView());
		status = `${BUILTIN_RULES[widget].title} added`;
	}

	function make(kind: CustomWidgetKind) {
		const rule = CUSTOM_RULES[kind];
		draft = { config: startingConfig(kind), width: rule.defaultWidth, rows: 1 };
		editingId = null;
		direct = false;
	}

	function edit(item: HomeBoardItem) {
		if (item.entry.kind !== 'custom') return;
		draft = { config: item.entry.config, width: item.width, rows: item.rows };
		editingId = item.id;
		direct = false;
	}

	function remove(item: HomeBoardItem) {
		offerUndo(`${item.title} deleted`, session.removeCustom(item.id));
	}

	function back() {
		if (direct) onclose();
		draft = null;
		editingId = null;
		cardView = null;
	}

	function why(next: BuilderDraft): string {
		const config = next.config;
		switch (config.widget) {
			case 'playlist_shelf':
				return config.playlist_ids.length ? '' : 'Pick at least one playlist.';
			case 'smart_playlist_shelf':
				if (house) return 'Personal smart lists stay on your own Home.';
				return config.smart_playlist_ids.length ? '' : 'Pick at least one smart playlist.';
			case 'artist_spotlight':
				return config.artist_id ? '' : 'Pick an artist.';
			case 'genre_spotlight':
				return config.genre ? '' : 'Pick a genre.';
			case 'shortcuts':
				return config.targets.length >= 2 ? '' : 'Pick at least two links.';
			case 'stat_ticket':
				return config.metrics.length ? '' : 'Pick at least one figure.';
			default:
				return '';
		}
	}

	const reason = $derived(draft ? why(draft) : '');

	function keep() {
		if (!draft || reason) return;
		const title = customTitle(draft.config);
		if (editingId) {
			session.editCustom(editingId, draft.config, draft.width, draft.rows);
			status = `${title} saved`;
		} else {
			session.addCustom(draft.config, draft.width, draft.rows, firstRowInView());
			status = `${title} added`;
		}
		if (direct) {
			onclose();
			return;
		}
		draft = null;
		editingId = null;
		group = 'custom';
	}

	function deleteEditing() {
		const item = session.items.find((each) => each.id === editingId);
		if (item) remove(item);
		back();
	}

	const fullSheet = $derived(cardView?.kind === 'studio' || cardView?.kind === 'code');

	const title = $derived.by(() => {
		if (draft) {
			return `${editingId ? 'Edit' : 'New'} ${CUSTOM_RULES[draft.config.widget].title.toLowerCase()}`;
		}
		if (cardView?.kind === 'code') return cardView.cardId ? CARD_TITLES.edit : CARD_TITLES.new;
		if (cardView?.kind === 'studio') {
			return cardView.cardId ? CARD_TITLES.studioEdit : CARD_TITLES.studioNew;
		}
		if (cardView?.kind === 'spot') return CARD_TITLES.spot;
		return 'Add widgets';
	});
</script>

{#snippet builtinCard(widget: BuiltinHomeWidget)}
	{@const rule = BUILTIN_RULES[widget]}
	{@const placed = onBoard(widget)}
	{@const need = needs(widget)}
	{@const isNew = info(widget)?.is_new}
	<Card variant="index" size="sm" as="article">
		<div class="dn-gallery__head">
			<h3 class="dn-gallery__title">{rule.title}</h3>
			{#if isNew}<StatusChip size="xs">New</StatusChip>{/if}
		</div>
		<p class="dn-gallery__line">{BUILTIN_GALLERY[widget].line}</p>
		<p class="dn-gallery__meta">{widths(rule.allowedWidths, rule.maxRows)}</p>
		<div class="dn-gallery__foot">
			{#if placed}
				<StatusChip size="xs" icon={Check}>On Home</StatusChip>
				<Button variant="caps-link" size="xs" onclick={() => onfind(placed.id)}>Find it</Button>
			{:else if need}
				<span class="dn-gallery__why">
					<StatusChip size="xs">{need.chip}</StatusChip>
					{need.line}{#if need.fix}&nbsp;<a class="underline" href={need.fix}>Profile</a>{/if}
				</span>
				<Button variant="paper" size="sm" icon={Plus} disabled>Add</Button>
			{:else}
				{#if session.hidden.includes(widget)}
					<StatusChip size="xs">Hidden</StatusChip>
				{:else}
					<span></span>
				{/if}
				<Button variant="paper" size="sm" icon={Plus} disabled={full} onclick={() => add(widget)}>
					{session.hidden.includes(widget) ? 'Show' : 'Add'}
				</Button>
			{/if}
		</div>
	</Card>
{/snippet}

{#snippet loadingView()}
	<div class="dn-gallery__loading" aria-busy="true" aria-label="Loading"></div>
{/snippet}

{#snippet failedView()}
	<p class="flex flex-wrap items-center gap-2 text-sm" role="alert">
		Couldn't open this. Close the sheet and try again.
	</p>
{/snippet}

<Modal {open} {title} size={fullSheet ? 'full' : 'sheet'} onrequestclose={() => leaveCard(onclose)}>
	<div
		class={[
			'h-full overflow-y-auto p-4 md:p-6',
			fullSheet && 'lg:flex lg:flex-col lg:overflow-hidden lg:p-5'
		]}
	>
		{#if !open}
			<!-- a closed sheet holds no builder or lists, so nothing in it reads -->
		{:else if draft}
			<div in:fly={{ x: 24, duration: 180 }}>
				{#if !direct}
					<Button variant="caps" size="sm" class="mb-4" onclick={back}>Back to widgets</Button>
				{/if}
				<WidgetBuilder bind:draft {house} why={reason} />
			</div>
		{:else if cardView}
			<div
				class={fullSheet ? 'flex min-h-0 min-w-0 flex-1 flex-col' : ''}
				in:fly={{ x: 24, duration: 180 }}
			>
				{#if !direct}
					<div class="mb-3 shrink-0">
						<Button variant="caps" size="sm" onclick={() => leaveCard(back)}>
							Back to widgets
						</Button>
					</div>
				{/if}
				{#if cardView.kind === 'code'}
					{@const view = cardView}
					{#await import('$lib/features/cards/make/CodeCardView.svelte')}
						{@render loadingView()}
					{:then { default: CodeCardView }}
						<CodeCardView
							{bar}
							cardId={view.cardId}
							scope={house ? 'house' : 'personal'}
							spots={view.cardId ? session.cardSpots(view.cardId) : 0}
							placeBlocked={view.cardId ? '' : codeSpotsFull || boardFull}
							cspEnforced={codeCards.cspEnforced}
							pluginRoutes={cardRoutes}
							namedFeeds={cardFeeds}
							opened={view.opened}
							onsaved={cardSaved}
						/>
					{:catch}
						{@render failedView()}
					{/await}
				{:else if cardView.kind === 'studio'}
					{@const view = cardView}
					{#await import('$lib/features/cards/studio/StudioView.svelte')}
						{@render loadingView()}
					{:then { default: StudioView }}
						<StudioView
							{bar}
							cardId={view.cardId}
							scope={house ? 'house' : 'personal'}
							spots={view.cardId ? session.cardSpots(view.cardId) : 0}
							placeBlocked={view.cardId ? '' : boardFull}
							codePlaceBlocked={view.cardId ? '' : codeSpotsFull || boardFull}
							codeOn={codeCards.canAuthor && codeCards.policy !== 'off'}
							cspEnforced={codeCards.cspEnforced}
							pluginRoutes={cardRoutes}
							namedFeeds={cardFeeds}
							onsaved={cardSaved}
							onejected={cardEjected}
						/>
					{:catch}
						{@render failedView()}
					{/await}
				{:else if cardView.kind === 'place' || cardView.kind === 'spot'}
					{@const view = cardView}
					{#await import('$lib/features/cards/library/PlaceCard.svelte')}
						{@render loadingView()}
					{:then { default: PlaceCard }}
						<PlaceCard
							{bar}
							card={view.card}
							spots={session.cardSpots(view.card.id)}
							{house}
							{codeSpots}
							cspEnforced={codeCards.cspEnforced}
							busy={cloning}
							error={placeError}
							pluginRoutes={cardRoutes}
							adminFeeds={adminFeeds.data?.feeds ?? []}
							spot={view.kind === 'spot' && isCardSpot(view.spot.entry)
								? {
										settings: view.spot.entry.settings ?? {},
										width: view.spot.width,
										rows: view.spot.rows
									}
								: null}
							onplace={(choice) =>
								view.kind === 'spot'
									? spotSaved(view.spot, choice)
									: void placeNow(view.card, choice)}
						/>
						{#if view.kind === 'spot' && session.canEditCard(view.spot.entry)}
							<Button
								variant="outline"
								size="sm"
								class="mt-4"
								icon={Code}
								onclick={() => push(editView(view.card.kind, view.card.id))}
							>
								Edit the card
							</Button>
						{/if}
					{:catch}
						{@render failedView()}
					{/await}
				{:else if cardView.kind === 'import'}
					{#await import('$lib/features/cards/library/ImportCard.svelte')}
						{@render loadingView()}
					{:then { default: ImportCard }}
						<ImportCard
							{bar}
							{isAdmin}
							{codeCards}
							cspEnforced={codeCards.cspEnforced}
							pluginRoutes={cardRoutes}
							namedFeeds={cardFeeds}
							onkept={cardKept}
						/>
					{:catch}
						{@render failedView()}
					{/await}
				{/if}
			</div>
		{:else}
			<Tabs
				{tabs}
				selected={group}
				onselect={(next) => (group = next)}
				label="Widget groups"
				idPrefix="widget-gallery"
				scroll
			>
				{#if group === 'custom'}
					<div class="space-y-6 pt-4">
						<div class="dn-gallery__top">
							<p class="dn-gallery__cap">
								{session.customCount} of {MAX_CUSTOM_WIDGETS} custom widgets on {house
									? 'the house layout'
									: 'this Home'}
							</p>
							<Button
								variant="outline"
								size="sm"
								icon={Upload}
								onclick={() => push({ kind: 'import' })}
							>
								Import a card
							</Button>
						</div>
						{#if capped}
							<p class="text-sm">12 of 12 custom widgets. Delete one to make another.</p>
						{:else if full}
							<p class="text-sm">Home holds 30 widgets. Hide one to add another.</p>
						{/if}
						<section class="space-y-3">
							<h3 class="text-sm font-semibold">Ready-made</h3>
							<div class="dn-gallery__grid">
								{#each CUSTOM_KINDS.filter((kind) => kind !== 'admin_downloads' || isAdmin) as kind (kind)}
									{@const rule = CUSTOM_RULES[kind]}
									{@const personal = house && kind === 'smart_playlist_shelf'}
									<Card variant="index" size="sm" as="article">
										<h3 class="dn-gallery__title">{rule.title}</h3>
										<p class="dn-gallery__line">{CUSTOM_GALLERY[kind]}</p>
										<p class="dn-gallery__meta">{widths(rule.allowedWidths, rule.maxRows)}</p>
										<div class="dn-gallery__foot">
											{#if personal}
												<span class="dn-gallery__why">
													Personal smart lists stay on your own Home.
												</span>
											{:else}
												<span></span>
											{/if}
											<Button
												variant="paper"
												size="sm"
												icon={Plus}
												disabled={personal || capped || full}
												onclick={() => make(kind)}
											>
												Make
											</Button>
										</div>
									</Card>
								{/each}
							</div>
							<h4 class="pt-2 text-sm font-semibold">On this Home</h4>
							<div>
								{#each customs as item (item.id)}
									<div class="dn-gallery__mine">
										<span class="min-w-0 flex-1">
											<span class="block truncate font-semibold">{item.title}</span>
											<span class="dn-gallery__meta">
												{item.entry.kind === 'custom'
													? CUSTOM_RULES[item.entry.config.widget].title
													: ''}<span aria-hidden="true">&nbsp;·&nbsp;</span>{WIDTH_SHORT[
													item.width
												]}
											</span>
										</span>
										<Button variant="outline" size="sm" icon={Pencil} onclick={() => edit(item)}>
											Edit
										</Button>
										<IconButton
											variant="ghost"
											icon={Trash2}
											label="Delete {item.title}"
											onclick={() => remove(item)}
										/>
									</div>
								{:else}
									<p class="text-sm text-muted">None yet. Make one above.</p>
								{/each}
							</div>
						</section>
						<section class="space-y-3">
							<h3 class="text-sm font-semibold">From scratch</h3>
							<div class="dn-gallery__grid">
								<Card variant="index" size="sm" as="article">
									<h3 class="dn-gallery__title">Card Studio</h3>
									<p class="dn-gallery__line">
										Build a card from blocks: covers, headlines, figures and shelves. No code.
									</p>
									<p class="dn-gallery__meta">1/4 - Full · 1-3 rows</p>
									<div class="dn-gallery__foot">
										{#if libraryFull}
											<span class="dn-gallery__why">{libraryFull}</span>
										{:else}
											<span></span>
										{/if}
										<Button
											variant="paper"
											size="sm"
											icon={LayoutPanelTop}
											disabled={Boolean(libraryFull)}
											aria-label="Make a Studio card"
											onclick={() => push({ kind: 'studio', cardId: null })}
										>
											Make
										</Button>
									</div>
								</Card>
								{#if codeOffered}
									<Card variant="index" size="sm" as="article">
										<h3 class="dn-gallery__title">Code card</h3>
										<p class="dn-gallery__line">
											Paste a card your coding agent made, or write one yourself.
										</p>
										<p class="dn-gallery__meta">1/4 - Full · 1-3 rows</p>
										<div class="dn-gallery__foot">
											{#if codeCards.policy === 'off'}
												<span class="dn-gallery__why">
													Code cards are off.&nbsp;<a
														class="underline"
														href={settingsHref('code-cards')}
													>
														Settings
													</a>
												</span>
											{:else if codeMakeBlocked}
												<span class="dn-gallery__why">{codeMakeBlocked}</span>
											{:else}
												<span></span>
											{/if}
											<Button
												variant="paper"
												size="sm"
												icon={Plus}
												disabled={Boolean(codeMakeBlocked)}
												aria-label="Make a Code card"
												onclick={() => push({ kind: 'code', cardId: null })}
											>
												Make
											</Button>
										</div>
									</Card>
								{/if}
							</div>
						</section>
						{#await import('$lib/features/cards/library/MyCards.svelte')}
							{@render loadingView()}
						{:then { default: MyCards }}
							<MyCards
								{house}
								{isAdmin}
								{codeCards}
								spotsOf={(cardId) => session.cardSpots(cardId)}
								{codeSpots}
								{boardFull}
								{houseCardIds}
								placing={cloning}
								onplace={placeCard}
								onedit={(card) => push(editView(card.kind, card.id))}
								ondeleted={cardDeleted}
							/>
						{:catch}
							{@render failedView()}
						{/await}
					</div>
				{:else}
					<div class="space-y-4 pt-4">
						{#if group === 'music'}
							<ToggleRow
								label="Year ticket"
								description="Your year in review, pinned in the header when it is ready."
								bind:checked={() => session.showYear, (show: boolean) => session.setYear(show)}
							/>
						{/if}
						<div class="dn-gallery__grid">
							{#each (Object.keys(BUILTIN_GALLERY) as BuiltinHomeWidget[]).filter((widget) => BUILTIN_GALLERY[widget].group === group && offered(widget)) as widget (widget)}
								{@render builtinCard(widget)}
							{/each}
						</div>
					</div>
				{/if}
			</Tabs>
		{/if}
	</div>

	{#snippet actions()}
		{#if draft}
			<div class="flex flex-wrap items-center justify-between gap-2">
				{#if editingId}
					<Button variant="danger-ghost" size="sm" icon={Trash2} onclick={deleteEditing}>
						Delete widget
					</Button>
				{:else}
					<span></span>
				{/if}
				<div class="flex flex-wrap items-center justify-end gap-2">
					<span class="text-sm text-muted" role="status">{reason}</span>
					<Button variant="ghost" onclick={back}>Cancel</Button>
					<Button variant="primary" disabled={reason !== ''} onclick={keep}>
						{editingId ? 'Save widget' : house ? 'Add to house layout' : 'Add to Home'}
					</Button>
				</div>
			</div>
		{:else if cardView}
			<div class="dn-gallery__bar">
				<span class="dn-gallery__status" role="status">{bar.status}</span>
				<div class="flex flex-wrap items-center justify-end gap-2">
					{#if bar.reload}
						<Button variant="outline" onclick={() => bar.reload?.()}>Reload</Button>
					{/if}
					<Button variant="ghost" onclick={() => leaveCard(back)}>Cancel</Button>
					<Button
						variant={bar.quiet ? 'neutral' : 'primary'}
						disabled={bar.disabled}
						loading={bar.busy}
						onclick={() => bar.run()}
					>
						{bar.label}
					</Button>
				</div>
			</div>
		{:else}
			<div class="flex items-center justify-between gap-3">
				<span class="text-sm text-muted" role="status">{status}</span>
				<Button variant="primary" onclick={onclose}>Done</Button>
			</div>
		{/if}
	{/snippet}
</Modal>

<ConfirmDialog
	bind:open={
		() => leaving !== null,
		(shown: boolean) => {
			if (!shown) leaving = null;
		}
	}
	title="Discard this card?"
	message={cardView?.kind === 'studio' ? "Its changes aren't saved." : "Its code isn't saved."}
	confirmLabel="Discard"
	cancelLabel="Keep editing"
	tone="danger"
	onconfirm={() => {
		const next = leaving;
		leaving = null;
		next?.();
	}}
/>

<style>
	.dn-gallery__grid {
		display: grid;
		gap: 1rem;
	}
	@media (min-width: 768px) {
		.dn-gallery__grid {
			grid-template-columns: repeat(2, minmax(0, 1fr));
		}
	}
	.dn-gallery__head {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem;
	}
	/* the card's own paper ink: a small heading in a dialog otherwise takes
	   the page's text colour, which is light on this paper in a dark theme */
	.dn-gallery__title {
		font-family: var(--font-sans);
		font-size: 0.875rem;
		font-weight: 700;
		line-height: 1.3;
		letter-spacing: normal;
		text-transform: none;
		color: var(--dn-paper-content);
	}
	.dn-gallery__line {
		margin-top: 0.375rem;
		font-size: 0.875rem;
	}
	.dn-gallery__meta {
		margin-top: 0.25rem;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		letter-spacing: 0.1em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-gallery__foot {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 0.75rem;
		margin-top: 0.875rem;
	}
	.dn-gallery__why {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.375rem;
		font-size: 0.8125rem;
	}
	.dn-gallery__cap {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.14em;
		text-transform: uppercase;
	}
	.dn-gallery__top {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem 1rem;
	}
	.dn-gallery__loading {
		min-height: 12rem;
	}
	.dn-gallery__bar {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem 0.75rem;
	}
	.dn-gallery__status {
		flex: 1 1 14rem;
		min-height: 1.25rem;
		font-size: 0.875rem;
		color: var(--dn-muted);
	}
	.dn-gallery__mine {
		display: flex;
		align-items: center;
		gap: 0.75rem;
		min-height: 3rem;
		padding-block: 0.375rem;
		border-bottom: 1px solid var(--dn-line);
	}
</style>
