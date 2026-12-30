/**
 * Returns true when a mouse click on a list row should activate the row's
 * primary action (navigate or play): plain left-click, not inside an
 * interactive child control, and not finishing a text selection drag.
 */
export function shouldFollowRowClick(event: MouseEvent): boolean {
	if (
		event.defaultPrevented ||
		event.button !== 0 ||
		event.metaKey ||
		event.ctrlKey ||
		event.shiftKey ||
		event.altKey
	) {
		return false;
	}
	const el =
		event.target instanceof Element
			? event.target
			: event.target instanceof Node
				? event.target.parentElement
				: null;
	if (
		el?.closest(
			'a,button,input,select,textarea,summary,label,[role="button"],[role="menu"],[role="menuitem"]'
		)
	) {
		return false;
	}
	if (window.getSelection()?.toString()) return false;
	return true;
}
