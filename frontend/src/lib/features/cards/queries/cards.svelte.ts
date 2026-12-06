// Reusable custom cards (personal and shared house library), per-user KV
// state, portable export/import, and admin custom-card policy & usage queries.
import { createQuery } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { setQueryDataWithPersister } from '$lib/queries/QueryClient';
import {
	cardStateChanged,
	cardsChanged,
	createAppMutation,
	houseCardsChanged,
	personalizationChanged
} from '$lib/queries/effects';
import { CardQueryKeyFactory } from '$lib/queries/featureKeys';
import { authStore } from '$lib/stores/authStore.svelte';

type Schemas = components['schemas'];
export type CardListScope = Schemas['CardListScope'];
export type CustomCardScope = Schemas['CustomCardScope'];
export type CustomCardKind = Schemas['CustomCardKind'];
export type CardStock = Schemas['CardStock'];
export type CreateCardSource = Schemas['CreateCardSource'];
export type CustomCardSource = Schemas['CustomCardSource'];
export type CardCapabilities = Schemas['CardCapabilities'];
export type CardAction = Schemas['CardAction'];
export type CardPluginCapability = Schemas['CardPluginCapability'];
export type CardSettingKind = Schemas['CardSettingKind'];
export type CardSettingSpec = Schemas['CardSettingSpec'];
export type CardSettingValue = Schemas['CardSettingValue'];
export type VisualBandRatio = Schemas['VisualBandRatio'];
export type VisualBreakpoint = Schemas['VisualBreakpoint'];
export type VisualBlockKind = Schemas['VisualBlockKind'];
export type CustomBlockCode = Schemas['CustomBlockCode'];
export type VisualSource = Schemas['VisualSource'];
export type VisualBlock = Schemas['VisualBlock'];
export type VisualColumn = Schemas['VisualColumn'];
export type VisualBand = Schemas['VisualBand'];
export type VisualCardDefinition = Schemas['VisualCardDefinition'];
export type CardDefinition = Schemas['CardDefinition'];
export type CustomCardLimits = Schemas['CustomCardLimits'];
export type CustomCardSummary = Schemas['CustomCardSummary'];
export type CustomCardListResponse = Schemas['CustomCardListResponse'];
export type CustomCardDetail = Schemas['CustomCardDetail'];
export type CreateCustomCardRequest = Schemas['CreateCustomCardRequest'];
export type UpdateCustomCardRequest = Schemas['UpdateCustomCardRequest'];
export type DuplicateCustomCardRequest = Schemas['DuplicateCustomCardRequest'];
export type ExportCustomCardResponse = Schemas['ExportCustomCardResponse'];
export type ImportCustomCardRequest = Schemas['ImportCustomCardRequest'];
export type CustomCardUsageResponse = Schemas['CustomCardUsageResponse'];
export type CardStateResponse = Schemas['CardStateResponse'];
export type SetCardStateRequest = Schemas['SetCardStateRequest'];
export type SetCardStateResponse = Schemas['SetCardStateResponse'];
export type CodeCardsPolicy = Schemas['CodeCardsPolicy'];
export type CustomCards = Schemas['CustomCards'];

const userId = () => authStore.user?.id;

const cardEndpoint = (cardId: string) =>
	v3('/api/v3/custom-cards/{card_id}', { path: { card_id: cardId } });

const houseCardEndpoint = (cardId: string) =>
	v3('/api/v3/admin/custom-cards/{card_id}', { path: { card_id: cardId } });

const cardStateEndpoint = (cardId: string) =>
	v3('/api/v3/custom-cards/{card_id}/state', { path: { card_id: cardId } });

const cardStateKeyEndpoint = (cardId: string, key: string) =>
	v3('/api/v3/custom-cards/{card_id}/state/{key}', { path: { card_id: cardId, key } });

/** List the caller's personal cards and/or shared house cards (omits definitions). */
export const getMyCardsQuery = (
	getScope: () => CardListScope = () => 'all',
	getEnabled: () => boolean = () => true
) =>
	createQuery(() => {
		const scope = getScope();
		const uid = userId();
		return {
			queryKey: CardQueryKeyFactory.list(uid, scope),
			enabled: Boolean(uid) && getEnabled(),
			queryFn: ({ signal }) =>
				api.v3.GET(v3('/api/v3/custom-cards', { query: { scope } }), { signal })
		};
	});

/**
 * Fetch one card's full definition keyed by its immutable `content_hash`.
 * Because any edit to metadata or definition changes `content_hash`, cached
 * responses stay fresh indefinitely until the board references a new hash.
 */
export const getCardQuery = (
	getId: () => string | null | undefined,
	getHash: () => string | null | undefined
) =>
	createQuery(() => {
		const id = getId() ?? '';
		const hash = getHash() ?? '';
		const uid = userId();
		return {
			queryKey: CardQueryKeyFactory.detail(uid, id, hash),
			enabled: Boolean(uid && id && hash),
			staleTime: Infinity,
			queryFn: ({ signal }) => api.v3.GET(cardEndpoint(id), { signal })
		};
	});

/** Read all caller-private KV state entries for one card. */
export const getCardStateQuery = (
	getCardId: () => string | null | undefined,
	getEnabled: () => boolean = () => true
) =>
	createQuery(() => {
		const id = getCardId() ?? '';
		const uid = userId();
		return {
			queryKey: CardQueryKeyFactory.state(uid, id),
			enabled: Boolean(uid && id) && getEnabled(),
			queryFn: ({ signal }) => api.v3.GET(cardStateEndpoint(id), { signal })
		};
	});

/** Read the admin custom cards policy section (`GET /api/v3/settings/custom-cards`). */
export const getCustomCardsSettingsQuery = (getEnabled: () => boolean) =>
	createQuery(() => ({
		queryKey: CardQueryKeyFactory.settings(),
		enabled: getEnabled(),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/settings/custom-cards'), { signal })
	}));

/** Read admin custom card and code-card spot counts across the server. */
export const getCustomCardUsageQuery = (getEnabled: () => boolean) =>
	createQuery(() => ({
		queryKey: CardQueryKeyFactory.usage(),
		enabled: getEnabled(),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/admin/custom-cards/usage'), { signal })
	}));

/** Download a portable `.dncard.html` or `.dncard.json` export for one card. */
export const exportCard = (cardId: string, signal?: AbortSignal) =>
	api.v3.GET(v3('/api/v3/custom-cards/{card_id}/export', { path: { card_id: cardId } }), {
		signal
	});

const keepCardDetail = (card: CustomCardDetail) =>
	setQueryDataWithPersister(CardQueryKeyFactory.detail(userId(), card.id, card.content_hash), card);

export const createCreateCardMutation = () =>
	createAppMutation(() => ({
		mutationFn: (body: CreateCustomCardRequest) => api.v3.POST(v3('/api/v3/custom-cards'), body),
		onSuccess: keepCardDetail,
		effects: () => [cardsChanged(userId())]
	}));

export const createUpdateCardMutation = () =>
	createAppMutation(() => ({
		mutationFn: ({ cardId, body }: { cardId: string; body: UpdateCustomCardRequest }) =>
			api.v3.PUT(cardEndpoint(cardId), body),
		onSuccess: keepCardDetail,
		effects: () => [cardsChanged(userId())]
	}));

export const createDeleteCardMutation = () =>
	createAppMutation(() => ({
		mutationFn: (cardId: string) => api.v3.DELETE(cardEndpoint(cardId)),
		effects: () => [cardsChanged(userId())]
	}));

export const createDuplicateCardMutation = () =>
	createAppMutation(() => ({
		mutationFn: ({ cardId, body = {} }: { cardId: string; body?: DuplicateCustomCardRequest }) =>
			api.v3.POST(
				v3('/api/v3/custom-cards/{card_id}/duplicate', { path: { card_id: cardId } }),
				body
			),
		onSuccess: keepCardDetail,
		effects: () => [cardsChanged(userId())]
	}));

export const createImportCardMutation = () =>
	createAppMutation(() => ({
		mutationFn: (body: ImportCustomCardRequest) =>
			api.v3.POST(v3('/api/v3/custom-cards/import'), body),
		onSuccess: keepCardDetail,
		effects: () => [cardsChanged(userId())]
	}));

export const createCreateHouseCardMutation = () =>
	createAppMutation(() => ({
		mutationFn: (body: CreateCustomCardRequest) =>
			api.v3.POST(v3('/api/v3/admin/custom-cards'), body),
		onSuccess: keepCardDetail,
		effects: () => [houseCardsChanged()]
	}));

export const createUpdateHouseCardMutation = () =>
	createAppMutation(() => ({
		mutationFn: ({ cardId, body }: { cardId: string; body: UpdateCustomCardRequest }) =>
			api.v3.PUT(houseCardEndpoint(cardId), body),
		onSuccess: keepCardDetail,
		effects: () => [houseCardsChanged()]
	}));

export const createDeleteHouseCardMutation = () =>
	createAppMutation(() => ({
		mutationFn: (cardId: string) => api.v3.DELETE(houseCardEndpoint(cardId)),
		effects: () => [houseCardsChanged()]
	}));

export const createCloneCardToHouseMutation = () =>
	createAppMutation(() => ({
		mutationFn: ({ cardId, body = {} }: { cardId: string; body?: DuplicateCustomCardRequest }) =>
			api.v3.POST(
				v3('/api/v3/admin/custom-cards/{card_id}/clone-to-house', { path: { card_id: cardId } }),
				body
			),
		onSuccess: keepCardDetail,
		effects: () => [houseCardsChanged()]
	}));

export const createSetCardStateKeyMutation = () =>
	createAppMutation(() => ({
		mutationFn: ({ cardId, key, value }: { cardId: string; key: string; value: unknown }) =>
			api.v3.PUT(cardStateKeyEndpoint(cardId, key), { value } satisfies SetCardStateRequest),
		effects: (_data, { cardId }) => [cardStateChanged(userId(), cardId)]
	}));

export const createDeleteCardStateKeyMutation = () =>
	createAppMutation(() => ({
		mutationFn: ({ cardId, key }: { cardId: string; key: string }) =>
			api.v3.DELETE(cardStateKeyEndpoint(cardId, key)),
		effects: (_data, { cardId }) => [cardStateChanged(userId(), cardId)]
	}));

export const createClearCardStateMutation = () =>
	createAppMutation(() => ({
		mutationFn: (cardId: string) => api.v3.DELETE(cardStateEndpoint(cardId)),
		effects: (_data, cardId) => [cardStateChanged(userId(), cardId)]
	}));

export const createSaveCustomCardsSettingsMutation = () =>
	createAppMutation(() => ({
		mutationFn: (body: CustomCards) => api.v3.PUT(v3('/api/v3/settings/custom-cards'), body),
		onSuccess: (saved: CustomCards) =>
			setQueryDataWithPersister(CardQueryKeyFactory.settings(), saved),
		effects: () => [personalizationChanged()]
	}));
