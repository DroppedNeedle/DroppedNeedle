import type { BoardLook } from '$lib/ui/board/layout';
import type { CustomWidgetConfig, CustomWidgetKind } from '../../queries/layouts.svelte';

/** What a custom widget is drawn from: its settings and the space the board gives it. */
export interface CustomWidgetProps<K extends CustomWidgetKind = CustomWidgetKind> {
	config: Extract<CustomWidgetConfig, { widget: K }>;
	look: BoardLook;
	rows: number;
	/** Covers per row, from the board's width. */
	perRow: number;
}
