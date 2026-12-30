import type { Component, Snippet } from 'svelte';

import type LibraryActivityStrip from '$lib/features/library-management/components/LibraryActivityStrip.svelte';
import type { PlaylistModalHandle } from '$lib/features/playlists/state/playlistModal.svelte';
import type SearchDialog from '$lib/features/search/components/SearchDialog.svelte';
import type MoreNavSheet from '$lib/shell/MoreNavSheet.svelte';
import type ShortcutCheatSheetModal from '$lib/shell/ShortcutCheatSheetModal.svelte';
import type VersionOverlays from '$lib/shell/VersionOverlays.svelte';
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

export async function loadShortcutCheatSheetModal(): Promise<typeof ShortcutCheatSheetModal> {
	return (await import('$lib/shell/ShortcutCheatSheetModal.svelte')).default;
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

export async function loadCacheSyncIndicator(): Promise<Component> {
	return (await import('$lib/shell/CacheSyncIndicator.svelte')).default;
}

export async function loadBatchDownloadIndicator(): Promise<Component> {
	return (await import('$lib/shell/BatchDownloadIndicator.svelte')).default;
}

export async function loadLibraryActivityStrip(): Promise<typeof LibraryActivityStrip> {
	return (await import('$lib/features/library-management/components/LibraryActivityStrip.svelte'))
		.default;
}

export async function loadVersionOverlays(): Promise<typeof VersionOverlays> {
	return (await import('$lib/shell/VersionOverlays.svelte')).default;
}

export async function loadSpeakerFeed(): Promise<Component> {
	return (await import('$lib/features/speakers/components/SpeakerFeed.svelte')).default;
}

export function loadLockScreen() {
	return import('$lib/shell/lockScreen');
}
