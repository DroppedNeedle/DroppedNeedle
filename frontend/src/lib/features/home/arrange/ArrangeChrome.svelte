<!--
	Everything Home shows while it is arranged besides the board itself: the
	pinned Arrange bar (Add widgets, Reset, Cancel, Done), the Add widgets
	sheet, the confirm before changes are dropped, and the guard that asks
	before the page is left with changes. Every change, Reset included, is
	to the draft until Done, and each Undo lives only as long as arranging.
	Done saves the draft the least way that keeps it: a personal board that
	matches what it inherits drops the person's own layout, so they keep
	following the house layout.
-->
<script lang="ts">
	import { ApiError } from '$lib/api/errors';
	import { feedStates, routeStates } from '$lib/features/cards/state/sources';
	import {
		getPluginCardRoutesQuery,
		getViewerCardFeedsQuery
	} from '$lib/features/settings/queries/cardFeeds.svelte';
	import { applyEffects, layoutChanged } from '$lib/queries/effects';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { toastStore } from '$lib/stores/toast';
	import ArrangeBar from '$lib/ui/ArrangeBar.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import UnsavedChangesGuard from '$lib/ui/UnsavedChangesGuard.svelte';
	import { guardUnsaved } from '$lib/ui/settingsSection.svelte';
	import { prefersReducedMotion } from 'svelte/motion';
	import { get } from 'svelte/store';
	import { tick } from 'svelte';
	import {
		createResetHouseLayoutMutation,
		createResetMyLayoutMutation,
		createSaveHouseLayoutMutation,
		createSaveMyLayoutMutation
	} from '../queries/layouts.svelte';
	import { isCardSpot, type HomeBoardItem } from '../state/widgets';
	import type { HomeArrangeSession } from './session.svelte';
	import WidgetGallerySheet from './WidgetGallerySheet.svelte';

	interface Props {
		session: HomeArrangeSession;
		/** The board's frame, to find the place in view and a widget's slot. */
		board: () => HTMLElement | null;
		/** Leaves arranging; the page drops the session. */
		onleave: () => void;
	}

	let { session, board, onleave }: Props = $props();

	const house = $derived(session.target === 'house');

	// what cards may call here, read only while arranging: the sheet's
	// receipts and skill and the board's tapes all go by it
	const codeCardsOn = () => session.codeCards.policy !== 'off';
	const cardRoutes = getPluginCardRoutesQuery(codeCardsOn);
	const cardFeeds = getViewerCardFeedsQuery(codeCardsOn);
	$effect(() => {
		const routes = cardRoutes.data?.routes;
		const feeds = cardFeeds.data?.feeds;
		session.sources =
			codeCardsOn() && routes && feeds
				? { routes: routeStates(routes), feeds: feedStates(feeds) }
				: null;
	});
	const saveMine = createSaveMyLayoutMutation('home');
	const resetMine = createResetMyLayoutMutation('home');
	const saveHouse = createSaveHouseLayoutMutation('home');
	const resetHouse = createResetHouseLayoutMutation('home');
	const saving = $derived(
		saveMine.isPending || resetMine.isPending || saveHouse.isPending || resetHouse.isPending
	);

	let sheetOpen = $state(false);
	let editing = $state<HomeBoardItem | null>(null);
	let confirmingCancel = $state(false);
	// what to do once a confirmed discard has left arranging
	let afterDiscard: (() => void) | null = null;

	guardUnsaved({
		get dirty() {
			return session.dirty;
		},
		discard: () => onleave()
	});

	// An Undo changes the draft, so it does nothing once arranging is over,
	// and the message offering it goes with it.
	let arranging = true;
	let undoMessage: string | null = null;
	$effect(() => () => {
		arranging = false;
		const shown = get(toastStore);
		if (shown?.action && shown.message === undoMessage) toastStore.hide();
	});

	function offerUndo(message: string, undo: () => void) {
		undoMessage = message;
		toastStore.show({
			message,
			type: 'info',
			duration: 6000,
			action: {
				label: 'Undo',
				run: () => {
					if (arranging) undo();
				}
			}
		});
	}

	// ---- the board's slots, in reading order while nothing is carried ----

	function slots(): HTMLElement[] {
		const root = board();
		if (!root) return [];
		return [
			...root.querySelectorAll<HTMLElement>('.dn-board > .dn-widget-slot, .dn-board-slips > li')
		];
	}

	/** The desktop row of the first widget in view; the top row near the page's top. */
	function firstRowInView(): number {
		if (window.scrollY < 160) return 0;
		const at = slots().findIndex((slot) => slot.getBoundingClientRect().bottom > 96);
		const last = session.items.reduce((deepest, item) => Math.max(deepest, item.row ?? 0), -1);
		return at === -1 ? last + 1 : (session.items[at]?.row ?? last + 1);
	}

	function slotOf(id: string): HTMLElement | null {
		const index = session.items.findIndex((item) => item.id === id);
		return index === -1 ? null : (slots()[index] ?? null);
	}

	function slap(slot: HTMLElement) {
		if (prefersReducedMotion.current) return;
		slot.animate(
			[
				{ transform: 'scale(1.06) rotate(-1.5deg)', opacity: 0 },
				{ transform: 'none', opacity: 1 }
			],
			{ duration: 260, easing: 'cubic-bezier(0.34, 1.56, 0.64, 1)' }
		);
	}

	async function find(id: string) {
		sheetOpen = false;
		editing = null;
		await tick();
		const slot = slotOf(id);
		if (!slot) return;
		slot.scrollIntoView({
			block: 'center',
			behavior: prefersReducedMotion.current ? 'auto' : 'smooth'
		});
		const handle = slot.querySelector<HTMLElement>('[data-board-handle]');
		handle?.focus({ preventScroll: true });
		if (handle && !prefersReducedMotion.current) {
			handle.animate(
				[{ transform: 'none' }, { transform: 'scale(1.12) rotate(-3deg)' }, { transform: 'none' }],
				{ duration: 520, easing: 'cubic-bezier(0.34, 1.56, 0.64, 1)' }
			);
		}
	}

	async function closeSheet() {
		sheetOpen = false;
		editing = null;
		const added = session.added;
		session.added = [];
		await tick();
		const placed = added.map(slotOf).filter((slot): slot is HTMLElement => slot !== null);
		placed[0]?.scrollIntoView({
			block: 'nearest',
			behavior: prefersReducedMotion.current ? 'auto' : 'smooth'
		});
		for (const slot of placed) slap(slot);
	}

	// ---- what the board and the bar ask for ----

	/** Hide was pressed on a widget: off the draft, with Undo in the message. */
	export function hide(item: HomeBoardItem) {
		const undo = session.hide(item);
		if (isCardSpot(item.entry)) {
			offerUndo(
				house
					? `${item.title} taken off the house layout. It's in House cards.`
					: `${item.title} taken off Home. It's in My cards.`,
				undo
			);
			return;
		}
		offerUndo(`${item.title} ${item.entry.kind === 'builtin' ? 'hidden' : 'removed'}`, undo);
	}

	/** Edit was pressed on a custom widget or a card's spot: its view, in the sheet. */
	export function edit(item: HomeBoardItem) {
		editing = item;
		sheetOpen = true;
	}

	function reset() {
		offerUndo(house ? 'House layout reset' : 'Home reset', session.reset());
	}

	function failed(error: unknown) {
		if (error instanceof ApiError && error.status === 409) {
			void applyEffects(layoutChanged(authStore.user?.id, 'home'));
			toastStore.show({
				message: 'This layout changed somewhere else. Here is the latest.',
				type: 'info'
			});
			onleave();
			return;
		}
		toastStore.show({
			message:
				error instanceof ApiError && error.status < 500
					? error.message
					: "Couldn't save the layout. Try again.",
			type: 'error'
		});
	}

	async function done() {
		if (!session.dirty) {
			onleave();
			return;
		}
		const document = session.document;
		try {
			if (house) {
				if (session.inheritedNow && session.houseCustomized) await resetHouse.mutateAsync();
				else await saveHouse.mutateAsync({ document, expected_revision: session.revision });
			} else if (session.inheritedNow) {
				if (session.hasOwn) await resetMine.mutateAsync();
			} else {
				await saveMine.mutateAsync({ document, expected_revision: session.revision });
			}
			toastStore.show({
				message: house ? 'House layout saved' : 'Home layout saved',
				type: 'success'
			});
			onleave();
		} catch (error) {
			failed(error);
		}
	}

	function cancel() {
		leaveThen(() => undefined);
	}

	/** Leaves arranging, asking first when there are changes, then runs `next`. */
	export function leaveThen(next: () => void) {
		if (!session.dirty) {
			onleave();
			next();
			return;
		}
		afterDiscard = next;
		confirmingCancel = true;
	}
</script>

<ArrangeBar
	status={house ? 'Arranging the house layout' : 'Arranging Home'}
	changes={session.changes}
	doneLabel={house ? 'Save house layout' : 'Done'}
	{saving}
	onadd={() => {
		editing = null;
		sheetOpen = true;
	}}
	onreset={reset}
	oncancel={cancel}
	ondone={done}
/>

<WidgetGallerySheet
	open={sheetOpen}
	{session}
	isAdmin={authStore.isAdmin}
	{editing}
	{firstRowInView}
	{offerUndo}
	onfind={(id) => void find(id)}
	onclose={() => void closeSheet()}
/>

<ConfirmDialog
	bind:open={confirmingCancel}
	title="Discard your layout changes?"
	confirmLabel="Discard"
	cancelLabel="Keep arranging"
	tone="danger"
	onconfirm={() => {
		const next = afterDiscard;
		afterDiscard = null;
		confirmingCancel = false;
		onleave();
		next?.();
	}}
	oncancel={() => (afterDiscard = null)}
/>

<UnsavedChangesGuard />
