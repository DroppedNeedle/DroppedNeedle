import type { Component, Snippet } from 'svelte';

import type { PlaylistModalHandle } from '$lib/features/playlists/state/playlistModal.svelte';
import type SearchDialog from '$lib/features/search/components/SearchDialog.svelte';
import type MoreNavSheet from '$lib/shell/MoreNavSheet.svelte';
import type WhatsNewModal from '$lib/shell/WhatsNewModal.svelte';

export async function loadAuthenticatedAppShell(): Promise<Component<{ children: Snippet }>> {
	return (await import('$lib/shell/AuthenticatedAppShell.svelte')).default;
}

export async function loadPlayer(): Promise<Component> {
	return (await import('$lib/features/player/components/Player.svelte')).default;
}

export async function loadPreviewWidget(): Promise<Component> {
	return (await import('$lib/features/discover/components/PreviewWidget.svelte')).default;
}

export async function loadJamDrawer(): Promise<Component> {
	return (await import('$lib/features/jam/components/JamDrawer.svelte')).default;
}

export async function loadSearchDialog(): Promise<typeof SearchDialog> {
	return (await import('$lib/features/search/components/SearchDialog.svelte')).default;
}

export async function loadMoreNavSheet(): Promise<typeof MoreNavSheet> {
	return (await import('$lib/shell/MoreNavSheet.svelte')).default;
}

export async function loadPlaylistModal(): Promise<
	Component<Record<string, never>, PlaylistModalHandle>
> {
	return (await import('$lib/features/playlists/components/AddToPlaylistModal.svelte')).default;
}

// What's New brings the markdown renderer and sanitizer, so it loads only
// when there are notes to show.
export async function loadWhatsNewModal(): Promise<typeof WhatsNewModal> {
	return (await import('$lib/shell/WhatsNewModal.svelte')).default;
}

export async function loadDiscographyModal(): Promise<Component> {
	return (await import('$lib/features/downloads/components/DiscographyDownloadModal.svelte'))
		.default;
}
