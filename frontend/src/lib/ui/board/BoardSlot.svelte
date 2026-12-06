<!--
	One view-mode slot on a Board. Provides a per-slot collapse callback via
	context so a widget whose content collapses completely (such as a Studio
	card whose blocks all hide while empty) stays mounted for live updates
	while the Board recompacts visible rows with zero ghost row-gap.
-->
<script lang="ts" module>
	import { getContext, setContext } from 'svelte';

	const SLOT_COLLAPSE = Symbol('dn-board-slot-collapse');

	export type BoardSlotCollapseSetter = (collapsed: boolean) => void;

	export function setBoardSlotCollapse(setter: BoardSlotCollapseSetter): void {
		setContext(SLOT_COLLAPSE, setter);
	}

	export function useBoardSlotCollapse(): BoardSlotCollapseSetter | null {
		return getContext<BoardSlotCollapseSetter | undefined>(SLOT_COLLAPSE) ?? null;
	}
</script>

<script lang="ts">
	import type { Snippet } from 'svelte';
	import type { BoardLook } from './layout';

	interface Props {
		collapsed?: boolean;
		look: BoardLook;
		col?: number;
		span?: number;
		displayRow?: number;
		oncollapse: BoardSlotCollapseSetter;
		children: Snippet;
	}

	let { collapsed = false, look, col, span, displayRow, oncollapse, children }: Props = $props();

	setBoardSlotCollapse((next) => oncollapse(next));
</script>

<div
	class="dn-widget-slot"
	class:is-collapsed={collapsed}
	hidden={collapsed}
	aria-hidden={collapsed ? 'true' : undefined}
	data-look={collapsed ? undefined : look}
	style:grid-column={collapsed || col === undefined || span === undefined
		? undefined
		: `${col + 1} / span ${span}`}
	style:grid-row={collapsed || displayRow === undefined ? undefined : displayRow + 1}
>
	<div class="dn-widget-body">
		{@render children()}
	</div>
</div>
