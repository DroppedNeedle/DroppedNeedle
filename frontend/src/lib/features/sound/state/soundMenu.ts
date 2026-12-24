import { goto } from '$app/navigation';
import { AudioWaveform, Route } from 'lucide-svelte';
import { readIntegrationStatus } from '$lib/features/home/queries/home.svelte';
import type { MenuItem } from '$lib/ui/ContextMenu.svelte';
import { withBasePath } from '$lib/utils/basePath';

/**
 * Sound Hub context-menu actions for any playable local library track.
 * Shown only while sound analysis is enabled on the server.
 */
export function soundTrackMenuItems(
	localTrackId: string | null | undefined,
	soundEnabled: boolean = readIntegrationStatus()?.sound_analysis === true
): MenuItem[] {
	if (!soundEnabled || !localTrackId) return [];
	const encoded = encodeURIComponent(localTrackId);
	return [
		{
			label: 'Sounds like this',
			icon: AudioWaveform,
			onclick: () => void goto(withBasePath(`/sound?tab=bench&seed=${encoded}`))
		},
		{
			label: 'Sonic journey from here',
			icon: Route,
			onclick: () => void goto(withBasePath(`/sound?tab=journey&from=${encoded}`))
		}
	];
}
