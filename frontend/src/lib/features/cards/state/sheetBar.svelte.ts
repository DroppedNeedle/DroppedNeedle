// The action bar a push view inside the Add widgets sheet fills: its one
// status line and its one main button. The sheet draws the bar; the view
// sets what it says and what its button does.

export class SheetBar {
	/** One quiet line, read by screen readers as it changes. */
	status = $state('');
	label = $state('');
	disabled = $state(true);
	busy = $state(false);
	/** Not ready to press yet: the button sits in neutral, not acid. */
	quiet = $state(false);
	/** Unsaved work that leaving the view would drop, so the sheet asks first. */
	dirty = $state(false);
	/** Shown beside the main button: an outline Reload for a card changed elsewhere. */
	reload = $state<(() => unknown) | null>(null);
	run: () => unknown = () => undefined;
}
