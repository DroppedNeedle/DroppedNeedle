<!--
	A page a person arranges: its widgets placed freely on a grid of quarter,
	half, three-quarter and full widths. On a desktop (four tracks from
	1280px) each widget sits at its own column and row, gaps beside it kept;
	a tablet (two tracks from 768px) and a phone (two half-tracks, quarters
	paired) read those rows top to bottom, left to right. Nothing stretches
	to fill a row. Content sets the height. In view mode it draws no boxes:
	each widget is exactly what `widget` draws, inside a body that is a named
	container (`widget`), handed its look and its covers per row. A widget
	that is not `available` takes no space, and a row with nothing to show
	closes up. `arranging` loads BoardEditor on first use, so a board in view
	mode carries none of the editor. The board never keeps a layout of its
	own; it hands each change to `onchange` (every widget placed), a hide to
	`onhide`, and Edit on a custom widget to `onedit`.
-->
<script lang="ts" generics="T extends BoardItemMeta">
	import type { Component, Snippet } from 'svelte';
	import { MediaQuery, SvelteSet } from 'svelte/reactivity';
	import Button from './Button.svelte';
	import BoardSlot from './board/BoardSlot.svelte';
	import {
		DESKTOP_MIN_PX,
		TABLET_MIN_PX,
		coversAcross,
		packBoard,
		perRowFor,
		tracksFor,
		type BoardBreakpoint,
		type BoardItemMeta,
		type BoardWidgetContext
	} from './board/layout';
	import './board/board.css';

	interface Props {
		items: readonly T[];
		/** Draws one widget, for the look it was handed. */
		widget: Snippet<[BoardWidgetContext<T>]>;
		arranging?: boolean;
		/** The board's name while arranging, such as "Home widgets". */
		label: string;
		/** `inverse` tapes for a shared layout, so it looks unlike a person's own. */
		tapeLook?: 'acid' | 'inverse';
		/** A move or a resize, with the whole list as it now is. */
		onchange?: (items: T[]) => void;
		/** Hide was pressed; the caller takes it off and offers Undo. */
		onhide?: (item: T, index: number) => void;
		/** Edit was pressed on a custom widget. */
		onedit?: (item: T) => void;
		/** Layout only. */
		class?: string;
	}

	let {
		items,
		widget,
		arranging = false,
		label,
		tapeLook = 'acid',
		onchange,
		onhide,
		onedit,
		class: className = ''
	}: Props = $props();

	interface EditorProps {
		items: readonly T[];
		widget: Snippet<[BoardWidgetContext<T>]>;
		breakpoint: BoardBreakpoint;
		across: number;
		label: string;
		tapeLook: 'acid' | 'inverse';
		onchange?: (items: T[]) => void;
		onhide?: (item: T, index: number) => void;
		onedit?: (item: T) => void;
	}

	const desktop = new MediaQuery(`min-width: ${DESKTOP_MIN_PX}px`);
	const tablet = new MediaQuery(`min-width: ${TABLET_MIN_PX}px`);
	const breakpoint: BoardBreakpoint = $derived(
		desktop.current ? 'desktop' : tablet.current ? 'tablet' : 'phone'
	);
	const tracks = $derived(tracksFor(breakpoint));
	const collapsed = new SvelteSet<string>();

	function setCollapsed(id: string, isCollapsed: boolean) {
		if (isCollapsed) collapsed.add(id);
		else collapsed.delete(id);
	}

	$effect(() => {
		const ids = new Set(items.map((item) => item.id));
		for (const id of [...collapsed]) {
			if (!ids.has(id)) collapsed.delete(id);
		}
	});

	const availableSlots = $derived(packBoard(items, breakpoint, false));
	const packedById = $derived.by(() => {
		if (collapsed.size === 0) {
			return new Map(availableSlots.map((entry) => [entry.item.id, entry]));
		}
		const effective = items.map((item) =>
			collapsed.has(item.id) ? { ...item, available: false } : item
		);
		return new Map(packBoard(effective, breakpoint, false).map((entry) => [entry.item.id, entry]));
	});

	let frame = $state<HTMLDivElement | null>(null);
	// Covers across the board, 3 to 7. Only a change of that number reaches
	// the widgets, never each pixel the board grows or shrinks by.
	let across = $state(3);

	$effect(() => {
		const el = frame;
		if (!el) return;
		const remPx = parseFloat(getComputedStyle(document.documentElement).fontSize) || 16;
		across = coversAcross(el.clientWidth, remPx);
		const observer = new ResizeObserver(([entry]) => {
			const width = entry.contentBoxSize?.[0]?.inlineSize ?? entry.contentRect.width;
			across = coversAcross(width, remPx);
		});
		observer.observe(el);
		return () => observer.disconnect();
	});

	let Editor = $state<Component<EditorProps> | null>(null);
	let editorFailed = $state(false);
	let attempt = $state(0);

	$effect(() => {
		void attempt;
		if (!arranging || Editor) return;
		let gone = false;
		editorFailed = false;
		import('./board/BoardEditor.svelte')
			.then((module) => {
				if (!gone) Editor = module.default as unknown as Component<EditorProps>;
			})
			.catch(() => {
				if (!gone) editorFailed = true;
			});
		return () => {
			gone = true;
		};
	});
</script>

<div class="dn-board-frame {className}" bind:this={frame}>
	{#if arranging && Editor}
		<Editor
			{items}
			{widget}
			{breakpoint}
			{across}
			{label}
			{tapeLook}
			{onchange}
			{onhide}
			{onedit}
		/>
	{:else}
		{#if arranging && editorFailed}
			<p class="mb-4 flex flex-wrap items-center gap-2 text-sm" role="alert">
				Couldn't open arranging.
				<Button variant="caps-link" size="xs" onclick={() => (attempt += 1)}>Try again</Button>
			</p>
		{/if}
		<div class="dn-board">
			{#each availableSlots as base (base.item.id)}
				{@const entry = packedById.get(base.item.id)}
				{@const slot = entry ?? base}
				<BoardSlot
					collapsed={!entry}
					look={slot.look}
					col={entry?.col}
					span={entry?.span}
					displayRow={entry?.displayRow}
					oncollapse={(isCollapsed) => setCollapsed(base.item.id, isCollapsed)}
				>
					{@render widget({
						item: base.item,
						look: slot.look,
						perRow: perRowFor(across, slot.span, tracks),
						arranging: false
					})}
				</BoardSlot>
			{/each}
		</div>
	{/if}
</div>
