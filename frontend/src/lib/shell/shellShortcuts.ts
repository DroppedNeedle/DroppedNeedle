// Global shell keyboard shortcuts (Command Slip, `?` reference, and `g` chords).
// Kept separate from playback shortcuts so Home never bundles player keymap code
// until the lazy-loaded Player mounts.
import { canSee, navItems, type NavViewer } from '$lib/shell/navItems';
import { withBasePath } from '$lib/utils/basePath';
import {
	GO_TO_CHORDS,
	type GoToChordController,
	hasNonShiftModifier,
	hasOpenDialog,
	hasOpenModal,
	hasShortcutModifier,
	isKeyClaimedByPage,
	isTypingOrScopedTarget,
	resolveEventTarget
} from '$lib/utils/keyboard';

const isShortcutBlocked = (e: KeyboardEvent): boolean =>
	e.defaultPrevented || hasOpenDialog() || isTypingOrScopedTarget(resolveEventTarget(e));

/**
 * Matches global Command Slip shortcuts:
 * - Cmd/Ctrl+K toggles the slip (works inside inputs unless another modal is open).
 * - Bare `/` opens the slip when not typing in a field or inside an open dialog.
 */
export function matchCommandSlipShortcut(
	e: KeyboardEvent,
	isOpen: boolean
): 'toggle' | 'open' | null {
	if (e.defaultPrevented || e.isComposing || e.keyCode === 229 || e.repeat) return null;
	if ((e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === 'k') {
		return !isOpen && hasOpenModal() ? null : 'toggle';
	}
	return e.key === '/' &&
		!hasShortcutModifier(e) &&
		!isKeyClaimedByPage('/') &&
		!isShortcutBlocked(e)
		? 'open'
		: null;
}

/**
 * Matches `?` to open or close the printed keyboard shortcut reference.
 * Allows toggling closed while the reference itself is open, while still
 * pausing inside inputs, scoped widgets, and other dialogs.
 */
export function matchShortcutSheetToggle(e: KeyboardEvent, isOpen: boolean): boolean {
	if (e.defaultPrevented || e.repeat || hasNonShiftModifier(e) || e.key !== '?') return false;
	if (isTypingOrScopedTarget(resolveEventTarget(e))) return false;
	return isOpen || (!hasOpenDialog() && !isKeyClaimedByPage('?'));
}

/**
 * Resolves the second key of a `g` chord against `navItems.ts` visibility rules.
 * Returns the base-path-prefixed destination, or null when hidden or unknown.
 */
export function resolveGoToHref(key: string, viewer: NavViewer): string | null {
	const navId = Object.hasOwn(GO_TO_CHORDS, key) ? GO_TO_CHORDS[key] : '';
	const item = navId ? navItems.find((entry) => entry.id === navId) : null;
	return item?.href && canSee(item, viewer) ? withBasePath(item.href) : null;
}

/** Handles arming and resolving `g <key>` navigation chords. Returns href, 'handled', or null. */
export function handleGoToChordKey(
	e: KeyboardEvent,
	chord: GoToChordController,
	viewer: NavViewer
): string | null {
	if (chord.active) {
		if (['Shift', 'Control', 'Alt', 'Meta'].includes(e.key)) return 'handled';
		if (isShortcutBlocked(e)) {
			chord.clear();
			return null;
		}
		chord.clear();
		e.stopImmediatePropagation();
		if (e.key === 'Escape') {
			e.preventDefault();
			return 'handled';
		}
		if (hasShortcutModifier(e)) return 'handled';
		const href = resolveGoToHref(e.key, viewer);
		e.preventDefault();
		return href ?? 'handled';
	}
	if (
		e.key !== 'g' ||
		e.repeat ||
		hasShortcutModifier(e) ||
		isKeyClaimedByPage('g') ||
		isShortcutBlocked(e)
	) {
		return null;
	}
	e.preventDefault();
	e.stopImmediatePropagation();
	chord.arm();
	return 'handled';
}
