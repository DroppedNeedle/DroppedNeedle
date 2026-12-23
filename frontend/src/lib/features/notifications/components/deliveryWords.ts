/**
 * Plain-English labels and tones for notification delivery states, shared by
 * Settings > Services and Profile > Linked accounts.
 */

export type DeliveryErrorCode =
	| 'auth_refused'
	| 'endpoint_gone'
	| 'address_wrong'
	| 'blocked_address'
	| 'page_answer'
	| 'payload_refused'
	| 'rate_limited'
	| 'unreachable'
	| 'secret_unreadable'
	| 'server_changed'
	| 'auto_disabled';

export type NotificationKind = 'ntfy' | 'discord' | 'webhook';

export type StatusTone = 'success' | 'warning' | 'neutral' | 'error';

export interface TargetHealthLike {
	enabled: boolean;
	last_sent_at?: number | null;
	last_error_code?: DeliveryErrorCode | null;
	last_error_at?: number | null;
	consecutive_failures?: number;
}

const ERROR_LINES: Record<DeliveryErrorCode, string> = {
	auth_refused: 'Credentials were refused by the destination.',
	endpoint_gone: 'The destination returned 404 or 410 and was paused.',
	address_wrong: 'The address returned a redirect or could not be used.',
	blocked_address: 'The address is blocked by network policy.',
	page_answer: 'The destination returned a web page instead of an API response.',
	payload_refused: 'The destination refused the notification payload.',
	rate_limited: 'The destination is rate-limiting deliveries.',
	unreachable: 'Could not reach the destination.',
	secret_unreadable: 'Saved credentials could not be read. Save them again.',
	server_changed: 'Paused because the admin changed the ntfy server.',
	auto_disabled: 'Paused after repeated delivery failures.'
};

/** Short human-readable sentence for a delivery error code. */
export function describeDeliveryError(code: DeliveryErrorCode | null | undefined): string | null {
	return code ? ERROR_LINES[code] : null;
}

/** Whether a configured target needs user or admin attention. */
export function targetNeedsAttention(target: TargetHealthLike): boolean {
	if (target.last_error_code === 'secret_unreadable') return true;
	if (!target.enabled && target.last_error_code != null) return true;
	if (target.enabled && target.last_error_code != null) {
		const sent = target.last_sent_at ?? 0;
		const errAt = target.last_error_at ?? 0;
		return errAt >= sent;
	}
	return false;
}

const REFUSED_CODES: ReadonlySet<DeliveryErrorCode> = new Set([
	'auth_refused',
	'address_wrong',
	'blocked_address',
	'page_answer',
	'payload_refused'
]);

/** Status chip for one configured target. */
export function targetStatusChip(target: TargetHealthLike): { label: string; tone: StatusTone } {
	if (target.last_error_code === 'secret_unreadable') {
		return { label: 'Needs you', tone: 'warning' };
	}
	if (!target.enabled) {
		if (target.last_error_code != null) {
			return { label: 'Paused', tone: 'warning' };
		}
		return { label: 'Off', tone: 'neutral' };
	}
	if (targetNeedsAttention(target)) {
		if (target.last_error_code && REFUSED_CODES.has(target.last_error_code)) {
			return { label: 'Refused', tone: 'warning' };
		}
		return { label: 'Retrying', tone: 'warning' };
	}
	return { label: 'On', tone: 'success' };
}

/** Channel label for tables and folded summaries. */
export function kindLabel(kind: NotificationKind): string {
	switch (kind) {
		case 'ntfy':
			return 'ntfy';
		case 'discord':
			return 'Discord';
		case 'webhook':
			return 'Webhook';
	}
}

/** Compact relative time from a Unix timestamp in seconds. */
export function formatLastSent(seconds: number | null | undefined): string {
	if (seconds == null) return 'Never';
	const minutes = Math.floor((Date.now() / 1000 - seconds) / 60);
	if (minutes < 1) return 'just now';
	if (minutes < 60) return `${minutes} min ago`;
	const hours = Math.floor(minutes / 60);
	if (hours < 24) return `${hours} h ago`;
	return `${Math.floor(hours / 24)} d ago`;
}

/** Origin key (scheme://host:port) for comparing whether the ntfy host changed. */
export function ntfyOriginKey(raw: string): string | null {
	const trimmed = raw.trim();
	if (!trimmed) return null;
	try {
		const url = new URL(trimmed);
		return url.origin.toLowerCase();
	} catch {
		return trimmed.toLowerCase();
	}
}

/** Host label for folded Settings summaries (strips scheme and trailing slash). */
export function displayHost(raw: string | null | undefined): string | null {
	const trimmed = raw?.trim();
	if (!trimmed) return null;
	try {
		return new URL(trimmed).host;
	} catch {
		return trimmed.replace(/^https?:\/\//i, '').replace(/\/+$/, '');
	}
}
