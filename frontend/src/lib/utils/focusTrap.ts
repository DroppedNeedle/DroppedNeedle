// Visible focusable-element lookup and Tab/Shift+Tab focus trapping for modal drawers.

/** Interactive controls that receive Tab focus inside modal drawers. */
export const FOCUSABLE_SELECTOR =
	':is(button,input:not([type=hidden]),select,textarea,[tabindex]):not([disabled],[tabindex="-1"]),:is(a[href],details>summary:first-of-type):not([tabindex="-1"])';

function isVisibleFocusable(el: HTMLElement): boolean {
	if (el.closest('[hidden],[inert]')) return false;
	const { display, visibility } = getComputedStyle(el);
	return display !== 'none' && visibility !== 'hidden' && el.getClientRects().length > 0;
}

/** Returns visible, non-inert focusable descendants inside `container`. */
export function getFocusableElements(
	container: HTMLElement,
	selector = FOCUSABLE_SELECTOR
): HTMLElement[] {
	return Array.from(container.querySelectorAll<HTMLElement>(selector)).filter(isVisibleFocusable);
}

/** Wraps Tab and Shift+Tab focus within `container`. */
export function trapFocusKeydown(
	event: KeyboardEvent,
	container: HTMLElement,
	selector = FOCUSABLE_SELECTOR
): void {
	if (event.key !== 'Tab' || event.altKey || event.ctrlKey || event.metaKey) return;
	const items = getFocusableElements(container, selector);
	const first = items[0];
	const last = items.at(-1);
	const active = document.activeElement;
	let target: HTMLElement | null = null;
	if (!first || !last) {
		target = container;
	} else if (
		!(active instanceof HTMLElement) ||
		active === container ||
		!container.contains(active)
	) {
		target = event.shiftKey ? last : first;
	} else if (event.shiftKey && active === first) {
		target = last;
	} else if (!event.shiftKey && active === last) {
		target = first;
	}
	if (target) {
		event.preventDefault();
		target.focus();
	}
}
