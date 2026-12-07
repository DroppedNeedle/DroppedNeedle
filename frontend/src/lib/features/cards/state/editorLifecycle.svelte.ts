// Shared load, revision-conflict, save, reload, and sheet-bar lifecycle for
// custom card editors (`CodeCardView` and `StudioView`).
import { untrack } from 'svelte';
import { ApiError } from '$lib/api/errors';
import { applyEffects, cardsChanged, houseCardsChanged } from '$lib/queries/effects';
import { authStore } from '$lib/stores/authStore.svelte';
import { GONE_LINE, OPEN_FAILED_LINE, SAVE_CARD, STALE_LINE } from '../make/copy';
import {
	createCreateCardMutation,
	createCreateHouseCardMutation,
	createUpdateCardMutation,
	createUpdateHouseCardMutation,
	getCardQuery,
	getMyCardsQuery,
	type CreateCustomCardRequest,
	type CustomCardDetail,
	type CustomCardKind,
	type CustomCardScope,
	type UpdateCustomCardRequest
} from '../queries/cards.svelte';
import type { SheetBar } from './sheetBar.svelte';

export type CardEditorStage = 'start' | 'opening' | 'live';
export type CardOpenProblem = 'failed' | 'missing' | null;

export interface CardEditorLifecycleOptions {
	getBar: () => SheetBar;
	kind: CustomCardKind;
	draftPrefix: string;
	initialCardId: string | null;
	getScope: () => CustomCardScope;
	getDirty: () => boolean;
	getBlockedLine: () => string;
	getPlaceBlocked: () => string;
	getIdleStatus: () => string;
	getExtraBusy?: () => boolean;
	onSeed: (loaded: CustomCardDetail, first: boolean) => void;
	onSave: () => Promise<void>;
}

function randomPart(): string {
	const bytes = new Uint8Array(6);
	crypto.getRandomValues(bytes);
	return Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');
}

export function createCardEditorLifecycle(options: CardEditorLifecycleOptions) {
	let editing = $state<string | null>(options.initialCardId);
	const draftId = `${options.draftPrefix}-${randomPart()}`;
	let stage = $state<CardEditorStage>(options.initialCardId ? 'opening' : 'start');
	let stale = $state(false);
	let revision = $state(0);
	let seededHash = '';
	let reseed = false;

	const create = createCreateCardMutation();
	const createHouse = createCreateHouseCardMutation();
	const update = createUpdateCardMutation();
	const updateHouse = createUpdateHouseCardMutation();
	const saving = $derived(
		create.isPending || createHouse.isPending || update.isPending || updateHouse.isPending
	);

	const library = getMyCardsQuery(
		() => 'all',
		() => Boolean(editing)
	);
	const summary = $derived(library.data?.items.find((item) => item.id === editing));
	const detail = getCardQuery(
		() => editing,
		() => summary?.content_hash
	);
	const cardScope = $derived<CustomCardScope>(summary?.scope ?? options.getScope());

	/** Why an edit cannot open: the card is gone, or it could not be read. */
	const openProblem = $derived.by((): CardOpenProblem => {
		if (!editing || stage !== 'opening') return null;
		if (library.isError || detail.isError) return 'failed';
		if (library.isSuccess && !summary) return 'missing';
		return null;
	});

	// An edit opens on the card as saved; a reload after a refused save
	// takes the newer copy over what was changed.
	$effect(() => {
		const loaded = detail.data;
		if (!loaded || loaded.definition.kind !== options.kind) return;
		untrack(() => {
			if (loaded.content_hash === seededHash) return;
			if (seededHash && options.getDirty() && !reseed) return;
			const first = seededHash === '';
			seededHash = loaded.content_hash;
			reseed = false;
			stale = false;
			revision = loaded.revision;
			stage = 'live';
			options.onSeed(loaded, first);
		});
	});

	function retryOpen() {
		void library.refetch();
		if (summary) void detail.refetch();
	}

	async function createCard(
		body: CreateCustomCardRequest,
		targetScope: CustomCardScope = options.getScope()
	): Promise<CustomCardDetail> {
		return targetScope === 'house'
			? await createHouse.mutateAsync(body)
			: await create.mutateAsync(body);
	}

	async function updateCard(
		cardId: string,
		body: UpdateCustomCardRequest
	): Promise<CustomCardDetail> {
		return cardScope === 'house'
			? await updateHouse.mutateAsync({ cardId, body })
			: await update.mutateAsync({ cardId, body });
	}

	function markSaved(card: CustomCardDetail) {
		seededHash = card.content_hash;
		revision = card.revision;
	}

	/**
	 * Handles a failed save: marks the editor stale on 409 and returns `null`,
	 * or returns a user-facing error message for non-409 failures.
	 */
	function handleSaveError(error: unknown, fallback: string): string | null {
		if (error instanceof ApiError && error.status === 409) {
			stale = true;
			return null;
		}
		return error instanceof ApiError && error.status < 500 ? error.message : fallback;
	}

	async function reloadCard() {
		reseed = true;
		await applyEffects(
			cardScope === 'house' ? houseCardsChanged() : cardsChanged(authStore.user?.id)
		);
	}

	$effect(() => {
		const scope = options.getScope();
		const placeBlocked = options.getPlaceBlocked();
		const blockedLine = options.getBlockedLine();
		const dirty = options.getDirty();
		const extraBusy = options.getExtraBusy?.() ?? false;
		const bar = options.getBar();

		bar.label = editing
			? SAVE_CARD
			: placeBlocked
				? scope === 'house'
					? 'Save to House cards'
					: 'Save to My cards'
				: scope === 'house'
					? 'Add to house layout'
					: 'Add to Home';
		bar.status = stale
			? STALE_LINE
			: blockedLine && stage === 'live'
				? blockedLine
				: !editing && placeBlocked && stage === 'live'
					? `${placeBlocked} It stays in ${scope === 'house' ? 'House cards' : 'My cards'}.`
					: openProblem === 'missing'
						? GONE_LINE
						: openProblem === 'failed'
							? OPEN_FAILED_LINE
							: options.getIdleStatus();
		bar.disabled =
			stage !== 'live' ||
			Boolean(blockedLine) ||
			saving ||
			extraBusy ||
			stale ||
			Boolean(editing && !dirty);
		bar.busy = saving && !extraBusy;
		bar.quiet = stage !== 'live';
		bar.reload = stale ? reloadCard : null;
		bar.dirty = stage === 'live' && dirty;
		bar.run = options.onSave;
	});

	return {
		draftId,
		get editing() {
			return editing;
		},
		set editing(value: string | null) {
			editing = value;
		},
		get stage() {
			return stage;
		},
		set stage(value: CardEditorStage) {
			stage = value;
		},
		get revision() {
			return revision;
		},
		get summary() {
			return summary;
		},
		get detail() {
			return detail;
		},
		get cardScope() {
			return cardScope;
		},
		get openProblem() {
			return openProblem;
		},
		retryOpen,
		createCard,
		updateCard,
		markSaved,
		handleSaveError
	};
}
