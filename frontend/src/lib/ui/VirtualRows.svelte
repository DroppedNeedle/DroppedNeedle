<!--
	A long list drawn by position. The box is as tall as every line, so the
	page's scroll bar shows where you are, and only the lines within half a
	screen of view are mounted. The page scrolls (window scroll). Rows sit by
	the heights they were drawn at, and a row not drawn yet counts the drawn
	rows' mean; a grid line is one pitch, read from the first item drawn.
	`layout="grid"` lays its items out by the caller's grid class and reads
	the number a line from it.
	`layout="rows"` is a table of rows (`aria-rowcount`, `aria-rowindex`); the
	grid a list (`aria-setsize`, `aria-posinset`). The item with focus stays
	mounted, and the arrow keys, Page Up and Down, Home and End move it by
	position.
-->
<script module lang="ts">
	export interface VirtualRange {
		/** The first item mounted and one past the last. */
		start: number;
		end: number;
		/** The first item at the top of the view. */
		top: number;
	}
</script>

<script lang="ts">
	import { tick, type Snippet } from 'svelte';

	interface Props {
		count: number;
		/** One line's height in px until a drawn line gives the real one. */
		pitch: number;
		layout?: 'rows' | 'grid';
		/** The list's accessible name. */
		label: string;
		/** Space a jump keeps clear above its line (the sticky top bar), in px. */
		scrollMargin?: number;
		/** Classes of the box the items sit in: a grid's template, borders. */
		class?: string;
		/** Width of the table when its columns need horizontal scrolling. */
		minWidth?: string;
		/**
		 * The item at a position, or a placeholder: an element marked
		 * `data-placeholder` with `tabindex="-1"`, so focus can wait on it.
		 */
		item: Snippet<[number]>;
		/** A table header row, above the virtualized rows. */
		header?: Snippet;
		onrange?: (range: VirtualRange) => void;
	}

	let {
		count,
		pitch: guessPitch,
		layout = 'rows',
		label,
		scrollMargin = 80,
		class: className = '',
		minWidth,
		item,
		header,
		onrange
	}: Props = $props();

	let box = $state<HTMLDivElement>();
	let inner = $state<HTMLDivElement>();
	let widthProbe = $state<HTMLDivElement>();
	let measured = $state<{ layout: 'rows' | 'grid'; guessPitch: number; pitch: number } | null>(
		null
	);
	let columns = $state(1);
	let rowGap = $state(0);
	let startLine = $state(0);
	let endLine = $state(0);
	let topLine = $state(0);
	let focusIndex = $state<number | null>(null);

	const measuredPitch = $derived(
		measured && measured.layout === layout && measured.guessPitch === guessPitch
			? measured.pitch
			: 0
	);
	const pitch = $derived(measuredPitch || guessPitch);
	const perLine = $derived(layout === 'grid' ? columns : 1);
	const itemHeight = $derived(
		layout === 'grid' && measuredPitch ? `${measuredPitch - rowGap}px` : undefined
	);
	const lines = $derived(Math.ceil(count / perLine));
	const start = $derived(Math.min(count, startLine * perLine));
	const end = $derived(Math.min(count, endLine * perLine));
	const indices = $derived(Array.from({ length: end - start }, (_, i) => start + i));
	// Dense drawn heights (`0` = unmeasured) and reused prefix sums (`tops[i]` =
	// start of row `i`). Allocated only in `rows` mode; `grid` stays O(1).
	let sizes = new Float32Array(0);
	let tops = new Float64Array(1);
	let measuredLimit = 0;
	let drawnCount = 0;
	let drawnTotal = 0;
	let mean = 0;
	let builtLines = -1;
	let builtPitch = -1;
	let nextVersion = 0;
	let version = $state(0);

	function bumpVersion(): void {
		version = ++nextVersion;
	}

	function rowPitch(): number {
		return mean > 0 ? mean : guessPitch;
	}

	function ensureSizes(needed: number): void {
		if (sizes.length >= needed) return;
		const next = new Float32Array(Math.max(needed, sizes.length * 2));
		if (measuredLimit > 0) next.set(sizes.subarray(0, measuredLimit));
		sizes = next;
	}

	function ensureTops(needed: number): void {
		if (tops.length >= needed) return;
		tops = new Float64Array(Math.max(needed, tops.length * 2));
	}

	function rebuildTops(lineCount: number, fallbackPitch: number): void {
		ensureTops(lineCount + 1);
		tops[0] = 0;
		const limit = Math.min(lineCount, measuredLimit);
		let y = 0;
		for (let i = 0; i < limit; i++) {
			y += sizes[i] || fallbackPitch;
			tops[i + 1] = y;
		}
		for (let i = limit; i < lineCount; i++) {
			y += fallbackPitch;
			tops[i + 1] = y;
		}
		builtLines = lineCount;
		builtPitch = fallbackPitch;
	}

	function ensureRowsReady(): void {
		const fallback = rowPitch();
		if (builtLines !== lines || builtPitch !== fallback) {
			rebuildTops(lines, fallback);
		}
	}

	function lineTop(line: number): number {
		if (layout === 'grid') return line * pitch;
		void version;
		ensureRowsReady();
		return tops[Math.max(0, Math.min(line, lines))];
	}

	const totalHeight = $derived(lineTop(lines));
	const startTop = $derived(lineTop(startLine));
	// The item with focus stays in the same element while the window moves
	// away from it, laid where it belongs, so focus is never lost.
	const mounted = $derived(
		focusIndex !== null && focusIndex < count && (focusIndex < start || focusIndex >= end)
			? [...indices, focusIndex]
			: indices
	);

	// The last line starting at or above `y` px into the box.
	function lineAt(y: number): number {
		if (layout === 'grid') {
			return Math.min(lines, Math.max(0, Math.floor(y / pitch)));
		}
		ensureRowsReady();
		let low = 0;
		let high = lines;
		while (low < high) {
			const mid = (low + high + 1) >> 1;
			if (tops[mid] <= y) low = mid;
			else high = mid - 1;
		}
		return low;
	}

	function resetMeasurements(reseed: boolean): void {
		if (measuredLimit > 0) {
			sizes.fill(0, 0, measuredLimit);
			measuredLimit = 0;
		}
		drawnCount = 0;
		drawnTotal = 0;
		if (reseed && layout === 'rows' && inner) {
			const rows = inner.querySelectorAll<HTMLElement>(':scope > [data-index]');
			for (const row of rows) {
				const index = Number(row.dataset.index);
				const size = row.getBoundingClientRect().height;
				if (!size || Number.isNaN(index) || index < 0 || index >= count) continue;
				ensureSizes(count);
				const stored = Math.fround(size);
				if (sizes[index] === 0) drawnCount++;
				drawnTotal += stored - sizes[index];
				sizes[index] = stored;
				if (index + 1 > measuredLimit) measuredLimit = index + 1;
			}
		}
		mean = drawnCount > 0 ? drawnTotal / drawnCount : 0;
		if (layout === 'rows') {
			rebuildTops(lines, rowPitch());
			bumpVersion();
		} else {
			builtLines = -1;
			builtPitch = -1;
		}
	}

	function trimTail(nextCount: number): boolean {
		if (measuredLimit <= nextCount) return false;
		let removed = false;
		for (let i = nextCount; i < measuredLimit; i++) {
			const prev = sizes[i];
			if (prev > 0) {
				drawnTotal -= prev;
				drawnCount--;
				sizes[i] = 0;
				removed = true;
			}
		}
		measuredLimit = nextCount;
		if (drawnCount <= 0) {
			drawnCount = 0;
			drawnTotal = 0;
		}
		if (removed) {
			mean = drawnCount > 0 ? drawnTotal / drawnCount : 0;
		}
		return removed;
	}

	// The lines in view and half a screen either side, from where the box sits now.
	function measure(): void {
		if (!box) return;
		const view = window.innerHeight;
		const into = -box.getBoundingClientRect().top;
		const nextStart = lineAt(into - view / 2);
		startLine = nextStart;
		endLine = Math.min(lines, Math.max(nextStart, lineAt(into + 1.5 * view) + 1));
		topLine = lineAt(into + scrollMargin);
	}

	// A grid's line height and items a line, from what the browser drew: a
	// loaded item's height and the gap, and every item in it keeps that
	// height, so a line still loading does not move the rest.
	function readLayout(): void {
		if (!inner || layout !== 'grid') return;
		const style = getComputedStyle(inner);
		let nextPitch = 0;
		columns = Math.max(1, style.gridTemplateColumns.split(' ').filter(Boolean).length);
		rowGap = parseFloat(style.rowGap) || 0;
		const loaded = inner.querySelector<HTMLElement>(
			':scope > [data-index] > :not([data-placeholder])'
		);
		if (loaded) nextPitch = loaded.getBoundingClientRect().height + rowGap;
		if (
			nextPitch > 0 &&
			(measured?.pitch !== nextPitch ||
				measured.layout !== layout ||
				measured.guessPitch !== guessPitch)
		) {
			measured = { layout, guessPitch, pitch: nextPitch };
		}
	}

	// A row's height as drawn, borders included, kept as it changes. Rows
	// above the view that grow or shrink move the page by the anchor's shift
	// so what is on screen stays put without double-scrolling on shrink.
	const rowSizes = new ResizeObserver((entries) => {
		if (!box || layout !== 'rows') return;
		ensureRowsReady();
		const into = -box.getBoundingClientRect().top;
		const scrollYBefore = window.scrollY;
		let anyRowChanged = false;
		for (const entry of entries) {
			const index = Number((entry.target as HTMLElement).dataset.index);
			const size = entry.borderBoxSize?.[0]?.blockSize ?? entry.contentRect.height;
			// A row just mounted can read 0 before it lays out; its height follows.
			if (!size || Number.isNaN(index) || index < 0 || index >= count) continue;
			const stored = Math.fround(size);
			const prev = index < sizes.length ? sizes[index] : 0;
			if (prev === stored) continue;
			ensureSizes(count);
			if (prev === 0) drawnCount++;
			drawnTotal += stored - prev;
			sizes[index] = stored;
			if (index + 1 > measuredLimit) measuredLimit = index + 1;
			const oldEffective = index < builtLines ? tops[index + 1] - tops[index] : builtPitch;
			if (Math.abs(stored - oldEffective) >= 0.01) anyRowChanged = true;
		}
		if (drawnCount === 0) return;
		const nextMean = drawnTotal / drawnCount;
		if (!anyRowChanged && Math.abs(nextMean - builtPitch) < 0.01) return;

		const anchor = into > 0 ? Math.min(lines, lineAt(into)) : 0;
		const oldTop = tops[anchor];
		mean = nextMean;
		rebuildTops(lines, nextMean);
		const delta = anchor > 0 ? tops[anchor] - oldTop : 0;

		// Apply box height before scrolling so growth has room and shrink clamps
		// before scrollTo restores scrollYBefore + delta, then measure.
		box.style.height = `${tops[lines]}px`;
		if (Math.abs(delta) >= 0.5) {
			window.scrollTo({ top: Math.max(0, scrollYBefore + delta), behavior: 'instant' });
		}
		bumpVersion();
		measure();
	});
	$effect(() => () => rowSizes.disconnect());

	function sized(row: HTMLElement) {
		rowSizes.observe(row);
		return () => rowSizes.unobserve(row);
	}

	let frame = 0;
	function schedule(): void {
		if (frame) return;
		frame = requestAnimationFrame(() => {
			frame = 0;
			measure();
		});
	}

	$effect(() => () => cancelAnimationFrame(frame));

	let prevLayout: 'rows' | 'grid' | null = null;
	let prevGuessPitch: number | null = null;

	// Reset measurements on layout or expected pitch changes, trim tail heights
	// when count shrinks, and move the mounted window to match.
	$effect(() => {
		const nextCount = count;
		const nextLayout = layout;
		const nextGuessPitch = guessPitch;
		void lines;
		void pitch;
		if (prevLayout !== null && (nextLayout !== prevLayout || nextGuessPitch !== prevGuessPitch)) {
			resetMeasurements(true);
			if (nextLayout === 'rows' && box) box.style.height = `${tops[lines]}px`;
		} else if (nextLayout === 'rows') {
			const trimmed = trimTail(nextCount);
			if (trimmed || builtLines !== lines || builtPitch !== rowPitch()) {
				rebuildTops(lines, rowPitch());
				bumpVersion();
				if (trimmed && box) box.style.height = `${tops[lines]}px`;
			}
		}
		prevLayout = nextLayout;
		prevGuessPitch = nextGuessPitch;
		measure();
	});

	$effect(() => {
		if (!widthProbe) return;
		let lastInlineSize = -1;
		const observer = new ResizeObserver((entries) => {
			const entry = entries[entries.length - 1];
			if (!entry) return;
			const inlineSize = entry.borderBoxSize?.[0]?.inlineSize ?? entry.contentRect.width;
			if (lastInlineSize < 0) {
				lastInlineSize = inlineSize;
				readLayout();
				measure();
				return;
			}
			if (Math.abs(inlineSize - lastInlineSize) < 0.5) return;
			lastInlineSize = inlineSize;
			if (layout === 'rows') {
				resetMeasurements(true);
				if (box) box.style.height = `${tops[lines]}px`;
			} else {
				readLayout();
			}
			measure();
		});
		observer.observe(widthProbe);
		return () => observer.disconnect();
	});

	// A grid's drawn items give its pitch, and again when the layout or
	// expected pitch changes.
	$effect(() => {
		void layout;
		void guessPitch;
		if (layout === 'grid' && indices.length > 0) readLayout();
	});

	// Keys move by position, listened to on the list as a whole.
	$effect(() => {
		const list = inner;
		if (!list) return;
		const listen = (event: KeyboardEvent) => void keydown(event);
		list.addEventListener('keydown', listen);
		return () => list.removeEventListener('keydown', listen);
	});

	$effect(() => {
		onrange?.({ start, end, top: Math.min(count ? count - 1 : 0, topLine * perLine) });
	});

	/** Scrolls the list so the line holding `index` sits under the top bar. */
	export function scrollToIndex(index: number): void {
		if (!box) return;
		const line = Math.floor(Math.max(0, Math.min(index, count - 1)) / perLine);
		const top = box.getBoundingClientRect().top + window.scrollY + lineTop(line) - scrollMargin;
		window.scrollTo({ top: Math.max(0, top), behavior: 'instant' });
		measure();
	}

	function itemAt(index: number): HTMLElement | null {
		return inner?.querySelector<HTMLElement>(`:scope > [data-index="${index}"]`) ?? null;
	}

	// An item's main target, or, while it loads, its placeholder.
	function focusTarget(element: HTMLElement): HTMLElement | null {
		return (
			element.querySelector<HTMLElement>(
				'a[href], button:not([disabled]), [tabindex]:not([tabindex="-1"])'
			) ?? element.querySelector<HTMLElement>('[data-placeholder]')
		);
	}

	// The item whose placeholder holds focus: once it loads, its own target
	// takes the focus.
	let loadingFocus: number | null = null;
	$effect(() => {
		const list = inner;
		if (!list) return;
		const observer = new MutationObserver(() => {
			if (loadingFocus === null) return;
			const item = itemAt(loadingFocus);
			const target = item && focusTarget(item);
			if (!target || target.hasAttribute('data-placeholder')) return;
			loadingFocus = null;
			target.focus({ preventScroll: true });
		});
		observer.observe(list, { childList: true, subtree: true });
		return () => observer.disconnect();
	});

	function indexOf(target: EventTarget | null): number | null {
		const element = (target as Element | null)?.closest?.('[data-index]');
		if (!element || !inner?.contains(element)) return null;
		return Number(element.getAttribute('data-index'));
	}

	function focusin(event: FocusEvent): void {
		focusIndex = indexOf(event.target);
		const loading = (event.target as Element | null)?.hasAttribute?.('data-placeholder');
		loadingFocus = loading ? focusIndex : null;
	}

	function focusout(event: FocusEvent): void {
		const to = event.relatedTarget as Node | null;
		if (inner?.contains(to)) return;
		// A placeholder removed as its row loads keeps the place; focus moved
		// elsewhere gives it up.
		if (to === null && loadingFocus !== null) return;
		loadingFocus = null;
		focusIndex = null;
	}

	async function keydown(event: KeyboardEvent): Promise<void> {
		const from = indexOf(event.target);
		if (from === null) return;
		const own = itemAt(from);
		// Only from an item's main target, so a menu inside it keeps its keys.
		if (!own || focusTarget(own) !== event.target) return;
		const effectivePitch = layout === 'rows' ? rowPitch() : pitch;
		const screen = Math.max(1, Math.floor(window.innerHeight / effectivePitch) - 1) * perLine;
		const moves: Record<string, number> = {
			ArrowDown: from + perLine,
			ArrowUp: from - perLine,
			PageDown: from + screen,
			PageUp: from - screen,
			Home: 0,
			End: count - 1,
			...(layout === 'grid' ? { ArrowRight: from + 1, ArrowLeft: from - 1 } : {})
		};
		if (!(event.key in moves)) return;
		event.preventDefault();
		const to = Math.max(0, Math.min(count - 1, moves[event.key]));
		if (to === from) return;
		focusIndex = to;
		const line = Math.floor(to / perLine);
		const boxTop = box?.getBoundingClientRect().top ?? 0;
		if (boxTop + lineTop(line) < scrollMargin || boxTop + lineTop(line + 1) > window.innerHeight) {
			scrollToIndex(to);
		}
		await tick();
		const next = itemAt(to);
		const target = next && focusTarget(next);
		target?.focus({ preventScroll: true });
	}
</script>

<svelte:window onscroll={schedule} onresize={schedule} />

<div
	role={header ? 'table' : undefined}
	aria-label={header ? label : undefined}
	aria-rowcount={header ? count + 1 : undefined}
	style:min-width={minWidth}
>
	{#if header}{@render header()}{/if}
	<div bind:this={box} class="relative" style:height="{totalHeight}px">
		<div bind:this={widthProbe} aria-hidden="true" class="pointer-events-none h-0"></div>
		<div
			bind:this={inner}
			class={className}
			role={layout === 'grid' ? 'list' : header ? 'rowgroup' : 'table'}
			aria-label={header ? undefined : label}
			aria-rowcount={layout === 'rows' && !header ? count : undefined}
			style:transform="translateY({startTop}px)"
			onfocusin={focusin}
			onfocusout={focusout}
		>
			{#each mounted as index (index)}
				{@const kept = index < start || index >= end}
				<div
					data-index={index}
					role={layout === 'rows' ? 'row' : 'listitem'}
					aria-rowindex={layout === 'rows' ? index + (header ? 2 : 1) : undefined}
					aria-setsize={layout === 'grid' ? count : undefined}
					aria-posinset={layout === 'grid' ? index + 1 : undefined}
					class={kept ? 'absolute' : undefined}
					style:top={kept ? `${lineTop(Math.floor(index / perLine)) - startTop}px` : undefined}
					style:left={kept ? `${((index % perLine) * 100) / perLine}%` : undefined}
					style:width={kept ? `${100 / perLine}%` : undefined}
					style:height={itemHeight}
					{@attach layout === 'rows' && sized}
				>
					{@render item(index)}
				</div>
			{/each}
		</div>
	</div>
</div>
