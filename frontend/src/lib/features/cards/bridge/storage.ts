// Host bridge KV storage handler (`dn.storage.*`) backed by
// `/api/v3/custom-cards/{card_id}/state` with per-(user, card) isolation.

import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import { queryClient } from '$lib/queries/QueryClient';
import { applyEffects, cardStateChanged } from '$lib/queries/effects';
import { CardQueryKeyFactory } from '$lib/queries/featureKeys';
import { authStore } from '$lib/stores/authStore.svelte';
import { CardBridgeError } from './errors';

const KEY_RE = /^[A-Za-z0-9_.:-]{1,64}$/;
const ENCODED_DOT_RE = /%2e/i;
const MAX_VALUE_BYTES = 16_384;

function validateKey(key: unknown): string {
	if (
		typeof key !== 'string' ||
		!KEY_RE.test(key) ||
		key === '.' ||
		key === '..' ||
		ENCODED_DOT_RE.test(key)
	) {
		throw new CardBridgeError(
			'failed',
			'Storage keys must be 1 to 64 characters using letters, digits, "_", ".", ":", or "-" (excluding "." and "..").'
		);
	}
	return key;
}

function validateValue(value: unknown): unknown {
	let encoded: string;
	try {
		encoded = JSON.stringify(value ?? null);
	} catch {
		throw new CardBridgeError('failed', 'Storage value must be JSON-serializable.');
	}
	if (new TextEncoder().encode(encoded).length > MAX_VALUE_BYTES) {
		throw new CardBridgeError('too_big', 'Storage value exceeds the 16 KiB per-key limit.');
	}
	return value ?? null;
}

async function loadStateEntries(cardId: string): Promise<Record<string, unknown>> {
	const userId = authStore.user?.id;
	const state = await queryClient.fetchQuery({
		queryKey: CardQueryKeyFactory.state(userId, cardId),
		staleTime: 10_000,
		queryFn: ({ signal: querySignal }) =>
			api.v3.GET(v3('/api/v3/custom-cards/{card_id}/state', { path: { card_id: cardId } }), {
				signal: querySignal
			})
	});
	return (state?.entries ?? {}) as Record<string, unknown>;
}

export async function handleCardStorageRpc(
	cardId: string,
	action: 'get' | 'set' | 'delete' | 'list' | 'clear',
	params: Record<string, unknown>,
	signal?: AbortSignal
): Promise<unknown> {
	const userId = authStore.user?.id;
	switch (action) {
		case 'get': {
			const key = validateKey(params.key);
			const entries = await loadStateEntries(cardId);
			return Object.prototype.hasOwnProperty.call(entries, key) ? entries[key] : null;
		}
		case 'list': {
			const entries = await loadStateEntries(cardId);
			return Object.keys(entries).sort();
		}
		case 'set': {
			const key = validateKey(params.key);
			const value = validateValue(params.value);
			await api.v3.PUT(
				v3('/api/v3/custom-cards/{card_id}/state/{key}', { path: { card_id: cardId, key } }),
				{ value },
				{ signal }
			);
			await applyEffects(cardStateChanged(userId, cardId));
			return undefined;
		}
		case 'delete': {
			const key = validateKey(params.key);
			await api.v3.DELETE(
				v3('/api/v3/custom-cards/{card_id}/state/{key}', { path: { card_id: cardId, key } }),
				undefined,
				{ signal }
			);
			await applyEffects(cardStateChanged(userId, cardId));
			return undefined;
		}
		case 'clear': {
			await api.v3.DELETE(
				v3('/api/v3/custom-cards/{card_id}/state', { path: { card_id: cardId } }),
				undefined,
				{ signal }
			);
			await applyEffects(cardStateChanged(userId, cardId));
			return undefined;
		}
	}
}
