// Shared typed error class for the Code Card host bridge so every refusal and
// failure maps cleanly to the 6 documented `CardErrorCode` values.

import { ApiError } from '$lib/api/errors';
import type { CardErrorCode, CardRpcErrorPayload } from '../runtime/protocol';

export class CardBridgeError extends Error {
	readonly code: CardErrorCode;

	constructor(code: CardErrorCode, message: string) {
		super(message);
		this.name = 'CardBridgeError';
		this.code = code;
	}
}

export function toCardRpcError(err: unknown): CardRpcErrorPayload {
	if (err instanceof CardBridgeError) {
		return { code: err.code, message: err.message };
	}
	if (err instanceof ApiError) {
		if (err.code === 'CARD_STATE_LIMIT_EXCEEDED' || err.status === 413) {
			return { code: 'too_big', message: err.message };
		}
		if (err.status === 403 || err.status === 404 || err.status === 503) {
			return { code: 'unavailable', message: err.message };
		}
		if (err.status === 429) {
			return { code: 'rate_limited', message: err.message };
		}
		return { code: 'failed', message: err.message };
	}
	if (err instanceof Error) {
		return { code: 'failed', message: err.message || 'Card request failed.' };
	}
	return { code: 'failed', message: 'Card request failed.' };
}
