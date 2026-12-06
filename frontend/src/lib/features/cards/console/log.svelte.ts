// Per-card bounded 50-line console ring buffer capturing `dn.log(...)`,
// sandboxed card runtime errors, and host bridge capability/rate-limit refusals.

import { SvelteMap } from 'svelte/reactivity';
import type { CardErrorCode } from '../runtime/protocol';

export const MAX_CARD_LOG_LINES = 50;

export type CardLogLevel = 'log' | 'warn' | 'error';

export interface CardLogEntry {
	id: number;
	at: number;
	level: CardLogLevel;
	message: string;
	stack?: string;
	code?: CardErrorCode;
}

const EMPTY_LINES: readonly CardLogEntry[] = Object.freeze([]);

function createCardConsoleStore() {
	let nextId = 1;
	const buckets = new SvelteMap<string, CardLogEntry[]>();

	function push(
		cardId: string,
		level: CardLogLevel,
		message: string,
		extra?: { stack?: string; code?: CardErrorCode }
	): void {
		const prev = buckets.get(cardId) ?? [];
		const entry: CardLogEntry = {
			id: nextId++,
			at: Date.now(),
			level,
			message,
			stack: extra?.stack,
			code: extra?.code
		};
		const next = prev.length >= MAX_CARD_LOG_LINES ? [...prev.slice(1), entry] : [...prev, entry];
		buckets.set(cardId, next);
	}

	return {
		log(cardId: string, args: readonly string[]): void {
			push(cardId, 'log', args.join(' '));
		},

		warn(cardId: string, message: string, code?: CardErrorCode): void {
			push(cardId, 'warn', message, { code });
		},

		error(cardId: string, message: string, stack?: string, code?: CardErrorCode): void {
			push(cardId, 'error', message, { stack, code });
		},

		lines(cardId: string): readonly CardLogEntry[] {
			return buckets.get(cardId) ?? EMPTY_LINES;
		},

		errorCount(cardId: string): number {
			let count = 0;
			const prefix = `${cardId}:`;
			for (const [key, list] of buckets) {
				if (key !== cardId && !key.startsWith(prefix)) continue;
				for (const entry of list) {
					if (entry.level === 'error') count += 1;
				}
			}
			return count;
		},

		clear(cardId: string): void {
			buckets.delete(cardId);
		},

		clearPrefix(prefix: string): void {
			const colon = `${prefix}:`;
			for (const key of Array.from(buckets.keys())) {
				if (key === prefix || key.startsWith(colon)) buckets.delete(key);
			}
		},

		clearAll(): void {
			buckets.clear();
		}
	};
}

export const cardConsole = createCardConsoleStore();
