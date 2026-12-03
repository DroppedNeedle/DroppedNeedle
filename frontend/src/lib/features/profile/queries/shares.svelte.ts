// The caller's share links: a link anyone can open to a song, an album or
// a playlist, made here and listed in Profile.
import { createQuery } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { createAppMutation, sharesChanged } from '$lib/queries/effects';
import { ConnectAppsQueryKeyFactory } from '$lib/queries/featureKeys';
import { withBasePath } from '$lib/utils/basePath';

export type MyShare = components['schemas']['MyShare'];
export type ShareKind = components['schemas']['ShareKind'];

export const getMySharesQuery = (enabled: () => boolean = () => true) =>
	createQuery(() => ({
		enabled: !!authStore.user?.id && enabled(),
		queryKey: ConnectAppsQueryKeyFactory.shares(authStore.user?.id ?? ''),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/me/shares'), { signal })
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
export function shareUrl(share: MyShare): string {
	return share.url ?? `${window.location.origin}${withBasePath(share.path)}`;
}

/** Hand a link to the device's share sheet, or copy it where there is none. */
export async function sendLink(url: string, title: string): Promise<void> {
	if (typeof navigator.share === 'function') {
		try {
			await navigator.share({ title, url });
			return;
		} catch (error) {
			if (error instanceof DOMException && error.name === 'AbortError') return;
		}
	}
	try {
		await navigator.clipboard.writeText(url);
		toastStore.show({ message: 'Link copied', type: 'success' });
	} catch {
		toastStore.show({ message: `Couldn't copy the link: ${url}`, type: 'error' });
	}
}

/**
 * Share a song, an album or a playlist: make its link and send it. `can`
 * says whether this person may share now; the menus offer it only then.
 */
export function createShareLink() {
	// Only admins and trusted users may share, so nobody else asks.
	const mine = getMySharesQuery(() => authStore.isTrusted);
	const make = createShareLinkMutation();
	return {
		get can(): boolean {
			return mine.data?.can_share === true;
		},
		async share(kind: ShareKind, id: string, title: string): Promise<void> {
			try {
				const made = await make.mutateAsync({ kind, id });
				await sendLink(shareUrl(made), title);
			} catch {
				toastStore.show({ message: "Couldn't make a share link", type: 'error' });
			}
		}
	};
}
