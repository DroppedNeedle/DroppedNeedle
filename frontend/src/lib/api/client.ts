import { getApiUrl } from '$lib/api/api-utils';
import { UPGRADE_PATH } from '$lib/constants';
import { withoutBasePath } from '$lib/utils/basePath';
import { browser } from '$app/environment';
import { authStore } from '$lib/stores/authStore.svelte';
import { providerUnavailableMessage } from '$lib/utils/serviceError';
import { clearUserSessionState } from '$lib/utils/userSessionCleanup';
import { loadPage } from '$lib/utils/fullPageLoad';
import { createV3Client, type V3Client } from './v3/client';
import {
	ApiError,
	SessionExpiredError,
	TransportError,
	type TransportErrorCode,
	withErrorRef
} from './errors';

export interface RequestOptions extends Omit<RequestInit, 'method' | 'body'> {
	signal?: AbortSignal;
	raw?: boolean;
	cache?: RequestCache;
	timeoutMs?: number;
}

export interface UploadOptions {
	signal?: AbortSignal;
	/** Called as the body goes out: bytes sent so far and the total. */
	onProgress?: (sent: number, total: number) => void;
	/** Give up when no bytes have gone out for this long while sending. */
	stallMs?: number;
}

/** Detects HTML error pages returned by reverse proxies (nginx, Cloudflare, Traefik). */
const HTML_ERROR_BODY = /^\s*<(?:!doctype|html|head|body)\b/i;

async function handleResponse<T = void>(res: Response): Promise<T> {
	if (!res.ok) {
		const text = await res.text().catch(() => '');
		let message = text || `Request failed with status ${res.status}`;
		let code = '';
		let details: unknown = null;
		let parsedJson = false;
		try {
			const parsed = JSON.parse(text);
			if (typeof parsed?.error?.message === 'string' && parsed.error.message.trim().length > 0) {
				message = parsed.error.message;
				code = typeof parsed.error.code === 'string' ? parsed.error.code : '';
				details = parsed.error.details ?? null;
				parsedJson = true;
			} else if (typeof parsed?.detail === 'string' && parsed.detail.trim().length > 0) {
				message = parsed.detail;
				parsedJson = true;
			}
		} catch {
			// non-JSON error body
		}
		const isHtml =
			res.headers.get('content-type')?.toLowerCase().includes('text/html') === true ||
			HTML_ERROR_BODY.test(text);
		if (!parsedJson && (res.status >= 500 || isHtml)) {
			message = `The server returned an unexpected error (HTTP ${res.status}).`;
		}
		// Session expired mid-use: hard redirect so layout re-initialises cleanly.
		// Only the session gate's own 401 ends the session; any other 401, such
		// as one a plugin route relays, is an ordinary error.
		if (res.status === 401 && code === 'UNAUTHORIZED' && browser && authStore.isAuthenticated) {
			await clearUserSessionState().catch(() => undefined);
			loadPage('/login');
			throw new SessionExpiredError();
		}
		// The server restarted on v2 data: only the upgrade page answers now.
		if (
			code === 'UPGRADE_REQUIRED' &&
			browser &&
			!withoutBasePath(window.location.pathname).startsWith(UPGRADE_PATH)
		) {
			loadPage(UPGRADE_PATH);
		}
		const error = new ApiError(res.status, message, code, details);
		// Every toast that shows an error's message names the service that is down,
		// and an internal error's message ends with the ref an admin can look up.
		error.message =
			providerUnavailableMessage(error) ??
			(error.errorRef ? withErrorRef(message, error.errorRef) : message);
		throw error;
	}

	if (res.status === 204 || res.headers.get('content-length') === '0') {
		return undefined as T;
	}

	const text = await res.text().catch(() => '');
	if (text.trim() === '') {
		return undefined as T;
	}

	try {
		return JSON.parse(text) as T;
	} catch {
		throw new ApiError(res.status, 'Failed to parse response JSON');
	}
}

type FetchFn = typeof fetch;

interface ApiClient {
	head(url: string, opts?: RequestOptions): Promise<Response>;
	/** GET answering the raw Response, for binary bodies (downloads, images). */
	raw(url: string, opts?: RequestOptions): Promise<Response>;
	/** A multipart POST that can report progress. */
	upload<T = unknown>(url: string, body: FormData, opts?: UploadOptions): Promise<T>;
	/** Typed v3 client over the generated contract. */
	v3: V3Client;
}

function transportPath(url: string): string {
	try {
		return new URL(url, 'http://droppedneedle.invalid').pathname;
	} catch {
		return url.split('?', 1)[0] ?? url;
	}
}

/**
 * The one request pipeline: timeout/abort mapping, session-cookie fetch, and
 * the ApiError taxonomy. The typed v3 client and the head and raw methods run
 * through here, and uploads share its response handling and transport errors,
 * so their failure behavior cannot drift apart.
 */
export async function executeRequest<T>(
	fetchFn: FetchFn,
	method: string,
	url: string,
	body?: unknown,
	opts?: RequestOptions
): Promise<T> {
	const { raw, timeoutMs, signal, ...fetchOpts } = opts ?? {};
	// credentials: 'include' sends the httpOnly session cookie cross-origin (dev proxy)
	const deadlineSignal = timeoutMs ? AbortSignal.timeout(timeoutMs) : undefined;
	const requestSignal =
		signal && deadlineSignal
			? AbortSignal.any([signal, deadlineSignal])
			: (signal ?? deadlineSignal);
	const init: RequestInit = {
		method,
		credentials: 'include',
		...fetchOpts,
		signal: requestSignal
	};

	if (body !== undefined && body !== null) {
		if (body instanceof FormData) {
			// Do not set Content-Type, the browser sets multipart/form-data with boundary automatically
			init.body = body;
		} else {
			const headers = new Headers(init.headers as HeadersInit | undefined);
			headers.set('Content-Type', 'application/json');
			init.headers = headers;
			init.body = JSON.stringify(body);
		}
	}

	const requestUrl = getApiUrl(url);

	let res: Response;
	try {
		res = await fetchFn(requestUrl, init);
	} catch (cause) {
		const timedOut = deadlineSignal?.aborted === true && signal?.aborted !== true;
		const aborted =
			!timedOut &&
			((cause instanceof DOMException && cause.name === 'AbortError') ||
				requestSignal?.aborted === true);
		throw new TransportError(
			timedOut ? 'TRANSPORT_TIMEOUT' : aborted ? 'TRANSPORT_ABORTED' : 'TRANSPORT_NETWORK',
			method,
			transportPath(url)
		);
	}

	if (raw) return res as unknown as T;
	return handleResponse<T>(res);
}

/**
 * A multipart POST over XMLHttpRequest, the one browser API that reports
 * bytes sent. With `stallMs`, an upload that sends nothing for that long is
 * aborted as `TRANSPORT_STALLED`; once every byte is out, the wait for the
 * answer has no limit. The answer goes through `handleResponse`.
 */
function sendUpload<T>(url: string, body: FormData, opts: UploadOptions = {}): Promise<T> {
	const { signal, onProgress, stallMs } = opts;
	const path = transportPath(url);
	return new Promise<Response>((resolve, reject) => {
		const xhr = new XMLHttpRequest();
		let stalled = false;
		let timer: ReturnType<typeof setTimeout> | undefined;
		const watch = () => {
			clearTimeout(timer);
			if (stallMs)
				timer = setTimeout(() => {
					stalled = true;
					xhr.abort();
				}, stallMs);
		};
		const cancel = () => xhr.abort();
		const settle = () => {
			clearTimeout(timer);
			signal?.removeEventListener('abort', cancel);
		};
		const fail = (code: TransportErrorCode) => {
			settle();
			reject(new TransportError(code, 'POST', path));
		};
		xhr.open('POST', getApiUrl(url));
		xhr.withCredentials = true;
		xhr.upload.onprogress = (event) => {
			watch();
			onProgress?.(event.loaded, event.total);
		};
		xhr.upload.onload = () => clearTimeout(timer);
		xhr.onload = () => {
			settle();
			if (xhr.status < 200) return reject(new TransportError('TRANSPORT_NETWORK', 'POST', path));
			const empty = xhr.status === 204 || xhr.status === 205 || xhr.status === 304;
			const contentType = xhr.getResponseHeader?.('content-type');
			const headers = contentType ? { 'content-type': contentType } : undefined;
			resolve(new Response(empty ? null : xhr.responseText, { status: xhr.status, headers }));
		};
		xhr.onerror = () => fail('TRANSPORT_NETWORK');
		xhr.ontimeout = () => fail('TRANSPORT_TIMEOUT');
		xhr.onabort = () => fail(stalled ? 'TRANSPORT_STALLED' : 'TRANSPORT_ABORTED');
		if (signal?.aborted) return fail('TRANSPORT_ABORTED');
		signal?.addEventListener('abort', cancel, { once: true });
		watch();
		xhr.send(body);
	}).then((res) => handleResponse<T>(res));
}

function createClient(fetchFn: FetchFn): ApiClient {
	return {
		head: (url: string, opts?: RequestOptions) =>
			executeRequest<Response>(fetchFn, 'HEAD', url, undefined, { ...opts, raw: true }),
		raw: (url: string, opts?: RequestOptions) =>
			executeRequest<Response>(fetchFn, 'GET', url, undefined, { ...opts, raw: true }),
		upload: <T = unknown>(url: string, body: FormData, opts?: UploadOptions) =>
			sendUpload<T>(url, body, opts),
		v3: createV3Client(fetchFn)
	};
}

// One client. A request stops only on its own signal: TanStack's for a query,
// the caller's for anything else. Navigation never cancels one.
export const api = createClient((...args) => globalThis.fetch(...args));
