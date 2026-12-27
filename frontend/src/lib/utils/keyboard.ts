// Shared keyboard shortcut guards and page key-claim lookup.

const TYPING_OR_SCOPED_SELECTOR =
	'input,textarea,select,[contenteditable]:not([contenteditable="false"]),[role="textbox"],[role="combobox"],[role="slider"],[role="spinbutton"],[role="menu"],[role="menubar"],[role="listbox"],[role="tablist"],[role="tree"],[role="grid"],[data-keyboard-scope]';

const SPACE_INTERACTIVE_SELECTOR =
	'button,a[href],summary,[role="button"],[role="tab"],[role="checkbox"],[role="switch"],[role="radio"]';

/** Resolves the innermost event target, including targets inside an open ShadowRoot. */
export function resolveEventTarget(event: Event): EventTarget | null {
	return event.composedPath?.()[0] ?? event.target;
}

function resolveElement(target: EventTarget | null): Element | null {
	return target instanceof Element ? target : target instanceof Node ? target.parentElement : null;
}

function closestAcrossShadow(el: Element | null, selector: string): Element | null {
	for (let cur = el; cur;) {
		const hit = cur.closest(selector);
		if (hit) return hit;
		const root = cur.getRootNode();
		cur = root instanceof ShadowRoot ? root.host : null;
	}
	return null;
}

/** True during IME composition or when any modifier key is held. */
export function hasShortcutModifier(event: KeyboardEvent): boolean {
	return (
		event.isComposing ||
		event.keyCode === 229 ||
		event.altKey ||
		event.ctrlKey ||
		event.metaKey ||
		event.shiftKey
	);
}

/** True when a modal dialog or modal side drawer is currently open. */
export function hasOpenModal(): boolean {
	return (
		typeof document !== 'undefined' &&
		document.querySelector('dialog[open], [aria-modal="true"]') !== null
	);
}

/** True when focus is inside a text/editable control, ARIA widget, or scoped keyboard widget. */
export function isTypingOrScopedTarget(target: EventTarget | null): boolean {
	const el = resolveElement(target);
	return Boolean(
		el &&
		((el instanceof HTMLElement && el.isContentEditable) ||
			closestAcrossShadow(el, TYPING_OR_SCOPED_SELECTOR))
	);
}

/** True when pressing Space activates the focused interactive control itself. */
export function isSpaceInteractiveTarget(target: EventTarget | null): boolean {
	const el = resolveElement(target);
	return Boolean(el && closestAcrossShadow(el, SPACE_INTERACTIVE_SELECTOR));
}

/** True when an active page surface declaratively claims `key` via `data-keyboard-keys`. */
export function isKeyClaimedByPage(key: string): boolean {
	if (typeof document === 'undefined') return false;
	const token = key === ' ' ? 'Space' : key;
	for (const el of document.querySelectorAll<HTMLElement>('[data-keyboard-keys]')) {
		if (el.dataset.keyboardKeys?.split(/\s+/).includes(token)) return true;
	}
	return false;
}
