import { writable } from 'svelte/store';
import { ApiError, SessionExpiredError, splitErrorRef, withErrorRef } from '$lib/api/errors';
import { providerUnavailableMessage } from '$lib/utils/serviceError';

const TOAST_MS = 3000;
/** Long enough to read it and press its button, or to copy an error's ref. */
const LONG_TOAST_MS = 10000;

/** One button on a toast. The toast closes when it runs. */
export interface ToastAction {
	label: string;
	run: () => unknown;
}

/** Optional overrides for `toastStore.fromError`. */
export interface ErrorToastOptions {
	title?: string;
	duration?: number;
	/**
	 * Explicit safe message for domain-specific error codes (such as CSS or
	 * upload hints). Still suppresses SessionExpiredError, prefers
	 * providerUnavailableMessage, and keeps any 5xx errorRef.
	 */
	message?: string;
}

interface Toast {
	message: string;
	/** Bold words before the message. */
	title?: string;
	type: 'success' | 'error' | 'info' | 'warning';
	duration?: number;
	/** One button beside the message, such as Undo. */
	action?: ToastAction;
	/**
	 * A further question after the action and up to three answers to it, as
	 * in "Undo, or was it: Know it already, Not now".
	 */
	choices?: { ask: string; actions: ToastAction[] };
	/** The ref an error message ends with; the store takes it out of the message. */
	ref?: string;
}

/**
 * Closed list of backend 5xx `Unavailable` codes (server/kernel/src/error.rs)
 * that carry fixed user-facing sentences rather than internal diagnostics.
 * `PROVIDER_UNAVAILABLE` is handled ahead of this via `providerUnavailableMessage`.
 */
const SAFE_5XX_CODES: ReadonlySet<string> = new Set([
	'SERVER_BUSY',
	'REMOTE_UNAVAILABLE',
	'UPSTREAM_REFUSED',
	'UPSTREAM_RATE_LIMITED',
	'UPSTREAM_ERROR',
	'UPSTREAM_UNREADABLE',
	'UPGRADE_REQUIRED',
	'DISK_FULL',
	'CARD_FEED_UNAVAILABLE'
]);

function appendErrorRef(message: string, errorRef: string | null): string {
	if (!errorRef || splitErrorRef(message).ref) return message;
	return withErrorRef(message, errorRef);
}

/**
 * Extracts a safe, user-facing sentence from an error without leaking raw
 * internal or JS exception text. Preserves provider outage guidance, 4xx
 * server messages, and closed-list safe 5xx `Unavailable` messages; falls
 * back otherwise.
 */
export function safeErrorMessage(error: unknown, fallback: string): string {
	const providerDown = providerUnavailableMessage(error);
	if (providerDown) return providerDown;
	if (error instanceof ApiError) {
		const message = error.message.trim();
		if (
			(error.status >= 400 && error.status < 500) ||
			(error.status >= 500 && SAFE_5XX_CODES.has(error.code))
		) {
			return message || fallback;
		}
	}
	return fallback;
}

function resolveErrorMessage(error: unknown, fallback: string, override?: string): string {
	const providerDown = providerUnavailableMessage(error);
	if (providerDown) return providerDown;
	if (error instanceof ApiError) {
		const base = override || safeErrorMessage(error, fallback);
		return appendErrorRef(base, error.errorRef);
	}
	return override || fallback;
}

function createToastStore() {
	const { subscribe, set } = writable<Toast | null>(null);
	let timer: ReturnType<typeof setTimeout> | null = null;

	function clearTimer(): void {
		if (timer) clearTimeout(timer);
		timer = null;
	}

	function show(toast: Toast): void {
		const { text, ref } =
			toast.type === 'error' ? splitErrorRef(toast.message) : { text: toast.message, ref: null };
		const duration = ref
			? Math.max(toast.duration ?? 0, LONG_TOAST_MS)
			: (toast.duration ?? (toast.action ? LONG_TOAST_MS : TOAST_MS));
		clearTimer();
		set({ ...toast, message: text, ref: ref ?? undefined });
		timer = setTimeout(() => {
			timer = null;
			set(null);
		}, duration);
	}

	const store = {
		subscribe,
		show,
		notify: (message: string, type: Toast['type'] = 'info') => store.show({ message, type }),
		notifyWithUndo: (message: string, undo: () => unknown, type: Toast['type'] = 'info') =>
			store.show({ message, type, action: { label: 'Undo', run: undo } }),
		fromError: (error: unknown, fallback: string, options?: ErrorToastOptions): void => {
			if (error instanceof SessionExpiredError) return;
			const toast: Toast = {
				message: resolveErrorMessage(error, fallback, options?.message),
				type: 'error'
			};
			if (options?.title !== undefined) toast.title = options.title;
			if (options?.duration !== undefined) toast.duration = options.duration;
			store.show(toast);
		},
		hide: () => {
			clearTimer();
			set(null);
		}
	};

	return store;
}

export const toastStore = createToastStore();
