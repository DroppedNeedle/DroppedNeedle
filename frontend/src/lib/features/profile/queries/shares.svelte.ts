// The caller's share links: a link anyone can open to a song, an album or
// a playlist, made here and listed in Profile.
import { createQuery } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { ApiError } from '$lib/api/errors';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { createAppMutation, sharesChanged } from '$lib/queries/effects';
import { ConnectAppsQueryKeyFactory } from '$lib/queries/featureKeys';
import { STALE_SLOW } from '$lib/queries/staleTime';
import { withBasePath } from '$lib/utils/basePath';

export type MyShare = components['schemas']['MyShare'];
export type ShareKind = components['schemas']['ShareKind'];

/** A share's name, or what it is when it has none. */
export const shareTitle = (share: Pick<MyShare, 'title'>) => share.title || 'Shared songs';

/** An unambiguous date for share links, e.g. "1 Mar 2027". */
export function formatShareDate(ms: number): string {
	return new Intl.DateTimeFormat(undefined, {
		day: 'numeric',
		month: 'short',
		year: 'numeric'
	}).format(ms);
}

// Read by every album and playlist page for `can_share`; a new link, a
// deleted one or a change to the Connect Apps settings refreshes it.
export const getMySharesQuery = (enabled: () => boolean = () => true) =>
	createQuery(() => ({
		enabled: !!authStore.user?.id && enabled(),
		queryKey: ConnectAppsQueryKeyFactory.shares(authStore.user?.id ?? ''),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/me/shares'), { signal }),
		staleTime: STALE_SLOW
	}));

const ownShares = () => [sharesChanged(authStore.user?.id ?? '')];

export function createShareLinkMutation() {
	return createAppMutation(() => ({
		mutationFn: (what: { kind: ShareKind; id: string }) =>
			api.v3.POST(v3('/api/v3/me/shares'), what),
		effects: ownShares
	}));
}

export function createDeleteShareMutation() {
	return createAppMutation(() => ({
		mutationFn: (shareId: number) =>
			api.v3.DELETE(v3('/api/v3/me/shares/{share_id}', { path: { share_id: shareId } })),
		effects: ownShares
	}));
}

/** A share's whole link: the server's stated address, else this page's. */
export function shareUrl(share: Pick<MyShare, 'url' | 'path'>): string {
	return share.url ?? `${window.location.origin}${withBasePath(share.path)}`;
}

/** Whether this device has a share sheet. */
export const hasShareSheet = () => typeof navigator.share === 'function';

/** Copy a link, and say whether it worked. */
export async function copyLink(url: string, options?: { silent?: boolean }): Promise<boolean> {
	try {
		await navigator.clipboard.writeText(url);
		if (!options?.silent) {
			toastStore.show({ message: 'Link copied', type: 'success' });
		}
		return true;
	} catch {
		toastStore.show({ message: "Couldn't copy the link", type: 'error' });
		return false;
	}
}

/**
 * Hand a link to the device's share sheet, or copy it where there is none.
 * Call it straight from a tap: a phone opens neither after a wait.
 */
export async function sendLink(url: string, title: string): Promise<void> {
	if (hasShareSheet()) {
		try {
			await navigator.share({ title, url });
			return;
		} catch (error) {
			if (error instanceof DOMException && error.name === 'AbortError') return;
		}
	}
	await copyLink(url);
}

/** A link just made, waiting for a tap to send or copy it. */
export interface ReadyLink {
	url: string;
	title: string;
	expiresAt: number;
}

/**
 * Share a song, an album or a playlist: make its link, then hold it for
 * `ShareLinkModal`, whose buttons send or copy it from a fresh tap. `can`
 * says whether this person may share now; the menus offer it only then.
 */
export function createShareLink() {
	// Only admins and trusted users may share, so nobody else asks.
	const mine = getMySharesQuery(() => authStore.isTrusted);
	const make = createShareLinkMutation();
	let ready = $state<ReadyLink | null>(null);
	return {
		get can(): boolean {
			return mine.data?.can_share === true;
		},
		get ready(): ReadyLink | null {
			return ready;
		},
		dismiss() {
			ready = null;
		},
		async share(kind: ShareKind, id: string): Promise<void> {
			if (make.isPending) return;
			try {
				const made = await make.mutateAsync({ kind, id });
				ready = { url: shareUrl(made), title: shareTitle(made), expiresAt: made.expires_at };
			} catch (error) {
				const refused = error instanceof ApiError && error.status < 500;
				toastStore.show({
					message: refused ? error.message : "Couldn't make a share link",
					type: 'error'
				});
			}
		}
	};
}

export type ShareLink = ReturnType<typeof createShareLink>;
