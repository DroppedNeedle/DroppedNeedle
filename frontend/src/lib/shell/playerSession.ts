// The player's keyboard shortcuts.
import { playerStore } from '$lib/features/player/state/player.svelte';

/** Space plays or pauses, the arrows seek by 10 seconds and step the volume by 5. */
export function handlePlayerShortcut(e: KeyboardEvent): void {
	const tag = (e.target as HTMLElement)?.tagName;
	if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return;
	if (!playerStore.isPlayerVisible) return;

	switch (e.key) {
		case ' ':
			e.preventDefault();
			playerStore.togglePlay();
			break;
		case 'ArrowRight':
			e.preventDefault();
			playerStore.seekTo(Math.min(playerStore.progress + 10, playerStore.duration));
			break;
		case 'ArrowLeft':
			e.preventDefault();
			playerStore.seekTo(Math.max(playerStore.progress - 10, 0));
			break;
		case 'ArrowUp':
			e.preventDefault();
			playerStore.setVolume(playerStore.volume + 5);
			break;
		case 'ArrowDown':
			e.preventDefault();
			playerStore.setVolume(playerStore.volume - 5);
			break;
	}
}
