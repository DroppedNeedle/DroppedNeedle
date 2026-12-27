// The player's keyboard shortcuts.
import { playerStore } from '$lib/features/player/state/player.svelte';
import {
	hasOpenModal,
	hasShortcutModifier,
	isKeyClaimedByPage,
	isSpaceInteractiveTarget,
	isTypingOrScopedTarget,
	resolveEventTarget
} from '$lib/utils/keyboard';

/** Space plays or pauses, the arrows seek by 10 seconds and step the volume by 5. */
export function handlePlayerShortcut(e: KeyboardEvent): void {
	if (e.defaultPrevented || hasShortcutModifier(e)) return;
	if (!playerStore.isPlayerVisible) return;
	if (hasOpenModal() || isKeyClaimedByPage(e.key)) return;
	const target = resolveEventTarget(e);
	if (isTypingOrScopedTarget(target)) return;

	switch (e.key) {
		case ' ':
			if (e.repeat || isSpaceInteractiveTarget(target)) return;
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
