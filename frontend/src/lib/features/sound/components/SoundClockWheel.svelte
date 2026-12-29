<!--
	Theme-safe 24-hour concentric vinyl-groove SVG dial for Your Listening Clock.
	Uses only semantic CSS variables (zero hardcoded hexes), roving tabindex
	(1 Tab stop total), scroll-friendly touch interaction (pan-y, no scroll trap,
	zero double-firing click events), crisp horizontal 12px quadrant callouts,
	unified harmonic plum/neutral spokes, and 45rpm vinyl center label.
-->
<script lang="ts">
	import type { TimeSlot } from '../queries/soundQueries.svelte';

	interface Props {
		hourlyPlays: number[];
		currentSlot: TimeSlot;
		timezone: string;
		highlightedSlot?: TimeSlot | null;
		onhoverslot?: (slot: TimeSlot | null) => void;
		onselectslot?: (slot: TimeSlot) => void;
	}

	let {
		hourlyPlays,
		currentSlot,
		timezone,
		highlightedSlot = null,
		onhoverslot,
		onselectslot
	}: Props = $props();

	const SLOT_LABEL: Record<TimeSlot, string> = {
		morning: 'Morning',
		afternoon: 'Afternoon',
		evening: 'Evening',
		late_night: 'Late night'
	};

	// Inclusive start hour -> exclusive end hour matching server/catalog/src/discover/clock/build.rs
	const SLOT_SPAN: Record<TimeSlot, readonly [number, number]> = {
		morning: [5, 11],
		afternoon: [11, 17],
		evening: [17, 22],
		late_night: [22, 29]
	};
	const BOUNDARY_HOURS = [5, 11, 17, 22] as const;

	// Crisp horizontal 12px quadrant callouts placed in the four outer corners of the plate.
	const QUADRANT_CALLOUTS: readonly {
		slot: TimeSlot;
		label: string;
		x: number;
		y: number;
		anchor: 'start' | 'end';
	}[] = [
		{ slot: 'late_night', label: 'Late night', x: 10, y: 18, anchor: 'start' },
		{ slot: 'morning', label: 'Morning', x: 318, y: 18, anchor: 'end' },
		{ slot: 'evening', label: 'Evening', x: 10, y: 312, anchor: 'start' },
		{ slot: 'afternoon', label: 'Afternoon', x: 318, y: 312, anchor: 'end' }
	];

	function slotForHour(hour: number): TimeSlot {
		if (hour >= 5 && hour <= 10) return 'morning';
		if (hour >= 11 && hour <= 16) return 'afternoon';
		if (hour >= 17 && hour <= 21) return 'evening';
		return 'late_night';
	}

	function currentHourInZone(tz: string): number {
		try {
			const parts = new Intl.DateTimeFormat('en-GB', {
				hour: '2-digit',
				hourCycle: 'h23',
				timeZone: tz
			}).formatToParts(new Date());
			const h = Number(parts.find((p) => p.type === 'hour')?.value);
			if (Number.isInteger(h) && h >= 0 && h <= 23) return h;
		} catch {
			// Fall back to local browser hour if tz string is not recognised by Intl.
		}
		return new Date().getHours();
	}

	const nowHour = $derived(currentHourInZone(timezone));
	let focusedHour = $state<number | null>(null);
	let svgEl = $state<SVGSVGElement | null>(null);
	const spokeEls: Array<SVGGElement | null> = Array.from({ length: 24 }, () => null);

	// Pointer scrub tracking: avoid trapping vertical touch scroll and avoid double-firing click.
	let pointerActive = false;
	let pointerScrubbed = false;
	let downClientX = 0;
	let downClientY = 0;
	let suppressNextSpokeClick = false;

	function bindSpoke(node: SVGGElement, hour: number) {
		spokeEls[hour] = node;
		return {
			destroy() {
				if (spokeEls[hour] === node) spokeEls[hour] = null;
			}
		};
	}

	const activeHour = $derived(focusedHour ?? nowHour);
	const rimSlot = $derived<TimeSlot>(
		highlightedSlot ?? (focusedHour !== null ? slotForHour(focusedHour) : currentSlot)
	);

	const counts = $derived(
		Array.from({ length: 24 }, (_, hour) => Math.max(0, Number(hourlyPlays[hour] ?? 0)))
	);
	const maxPlays = $derived(Math.max(1, ...counts));

	const SVG_SIZE = 328;
	const CX = SVG_SIZE / 2;
	const CY = SVG_SIZE / 2;
	const INNER_R = 44;
	const LABEL_DISC_R = 34;
	const MAX_BAR_LEN = 62;
	const OUTER_R = INNER_R + MAX_BAR_LEN;
	const ARC_R = OUTER_R + 5;
	const BOUNDARY_INNER = OUTER_R - 4;
	const BOUNDARY_OUTER = ARC_R + 7;
	const LABEL_R = 126;
	const POINTER_OUTER = 119;
	const POINTER_INNER = 111;

	function angleForHour(hour: number): number {
		// 00:00 sits at 12 o'clock (-PI/2), moving clockwise 15 degrees per hour.
		return (hour / 24) * Math.PI * 2 - Math.PI / 2;
	}

	const boundaryTicks = BOUNDARY_HOURS.map((hour) => {
		const angle = angleForHour(hour - 0.5);
		const cos = Math.cos(angle);
		const sin = Math.sin(angle);
		return {
			hour,
			x1: CX + cos * BOUNDARY_INNER,
			y1: CY + sin * BOUNDARY_INNER,
			x2: CX + cos * BOUNDARY_OUTER,
			y2: CY + sin * BOUNDARY_OUTER
		};
	});

	function barCoords(hour: number, count: number) {
		const angle = angleForHour(hour);
		const frac = count > 0 ? Math.max(0.14, count / maxPlays) : 0.06;
		const outerR = INNER_R + frac * MAX_BAR_LEN;
		const cos = Math.cos(angle);
		const sin = Math.sin(angle);
		return {
			x1: CX + cos * INNER_R,
			y1: CY + sin * INNER_R,
			x2: CX + cos * outerR,
			y2: CY + sin * outerR,
			hx: CX + cos * (INNER_R + MAX_BAR_LEN * 0.52),
			hy: CY + sin * (INNER_R + MAX_BAR_LEN * 0.52)
		};
	}

	const rimArcPath = $derived.by(() => {
		const [startH, endH] = SLOT_SPAN[rimSlot];
		const a1 = angleForHour(startH - 0.35);
		const a2 = angleForHour(endH - 0.65);
		const x1 = CX + Math.cos(a1) * ARC_R;
		const y1 = CY + Math.sin(a1) * ARC_R;
		const x2 = CX + Math.cos(a2) * ARC_R;
		const y2 = CY + Math.sin(a2) * ARC_R;
		const largeArc = a2 - a1 > Math.PI ? 1 : 0;
		return `M ${x1.toFixed(1)} ${y1.toFixed(1)} A ${ARC_R} ${ARC_R} 0 ${largeArc} 1 ${x2.toFixed(1)} ${y2.toFixed(1)}`;
	});

	const pointerPoints = $derived.by(() => {
		const angle = angleForHour(nowHour);
		const tipX = CX + Math.cos(angle) * POINTER_INNER;
		const tipY = CY + Math.sin(angle) * POINTER_INNER;
		const spread = 0.07;
		const leftX = CX + Math.cos(angle - spread) * POINTER_OUTER;
		const leftY = CY + Math.sin(angle - spread) * POINTER_OUTER;
		const rightX = CX + Math.cos(angle + spread) * POINTER_OUTER;
		const rightY = CY + Math.sin(angle + spread) * POINTER_OUTER;
		return `${tipX.toFixed(1)},${tipY.toFixed(1)} ${leftX.toFixed(1)},${leftY.toFixed(1)} ${rightX.toFixed(1)},${rightY.toFixed(1)}`;
	});

	const formatHour = (h: number) => `${String(h % 24).padStart(2, '0')}:00`;
	const activeCount = $derived(counts[activeHour] ?? 0);
	const readout = $derived.by(() => {
		const h = activeHour;
		const plays = counts[h] ?? 0;
		const slot = SLOT_LABEL[slotForHour(h)];
		const word = plays === 1 ? 'play' : 'plays';
		return `${formatHour(h)} - ${formatHour((h + 1) % 24)} · ${plays.toLocaleString()} ${word} · ${slot}`;
	});

	function setHoverHour(hour: number | null) {
		focusedHour = hour;
		onhoverslot?.(hour === null ? null : slotForHour(hour));
	}

	function moveFocusToHour(nextHour: number) {
		setHoverHour(nextHour);
		spokeEls[nextHour]?.focus();
	}

	function hourFromPointer(event: PointerEvent): number | null {
		if (!svgEl) return null;
		const rect = svgEl.getBoundingClientRect();
		if (rect.width <= 0 || rect.height <= 0) return null;
		const vx = ((event.clientX - rect.left) / rect.width) * SVG_SIZE;
		const vy = ((event.clientY - rect.top) / rect.height) * SVG_SIZE;
		const dx = vx - CX;
		const dy = vy - CY;
		const dist = Math.hypot(dx, dy);
		if (dist < LABEL_DISC_R * 0.65 || dist > 142) return null;
		let angle = Math.atan2(dy, dx) + Math.PI / 2;
		if (angle < 0) angle += Math.PI * 2;
		return Math.round((angle / (Math.PI * 2)) * 24) % 24;
	}

	function handleSvgPointerDown(event: PointerEvent) {
		if (event.pointerType === 'mouse' && event.button !== 0) return;
		const hour = hourFromPointer(event);
		if (hour === null) return;
		pointerActive = true;
		pointerScrubbed = false;
		downClientX = event.clientX;
		downClientY = event.clientY;
		// Do not capture touch on down so vertical page scroll stays native (`touch-action: pan-y`).
		if (event.pointerType !== 'touch') {
			svgEl?.setPointerCapture(event.pointerId);
		}
		setHoverHour(hour);
	}

	function handleSvgPointerMove(event: PointerEvent) {
		if (!pointerActive) return;
		const dx = Math.abs(event.clientX - downClientX);
		const dy = Math.abs(event.clientY - downClientY);
		if (!pointerScrubbed) {
			if (event.pointerType === 'touch' && dy > 10 && dy > dx) {
				// User is scrolling the page vertically; release scrub immediately.
				pointerActive = false;
				return;
			}
			if (dx > 6 || (event.pointerType !== 'touch' && dy > 6)) {
				pointerScrubbed = true;
			}
		}
		if (pointerScrubbed) {
			const hour = hourFromPointer(event);
			if (hour !== null && hour !== focusedHour) {
				setHoverHour(hour);
			}
		}
	}

	function handleSvgPointerUp(event: PointerEvent) {
		if (!pointerActive) return;
		const didScrub = pointerScrubbed;
		pointerActive = false;
		pointerScrubbed = false;
		if (svgEl?.hasPointerCapture(event.pointerId)) {
			svgEl.releasePointerCapture(event.pointerId);
		}
		const hour = hourFromPointer(event) ?? focusedHour;
		if (hour !== null) {
			setHoverHour(hour);
			// Suppress the subsequent synthetic click on the spoke so onselectslot fires exactly once.
			suppressNextSpokeClick = true;
			queueMicrotask(() => {
				suppressNextSpokeClick = false;
			});
			onselectslot?.(slotForHour(hour));
		} else if (didScrub) {
			suppressNextSpokeClick = true;
			queueMicrotask(() => {
				suppressNextSpokeClick = false;
			});
		}
	}

	function handleSvgPointerCancel(event: PointerEvent) {
		pointerActive = false;
		pointerScrubbed = false;
		if (svgEl?.hasPointerCapture(event.pointerId)) {
			svgEl.releasePointerCapture(event.pointerId);
		}
	}
</script>

<div class="dn-clock-wheel">
	<svg
		bind:this={svgEl}
		viewBox="0 0 {SVG_SIZE} {SVG_SIZE}"
		class="dn-clock-wheel__svg"
		role="group"
		aria-label="24-hour listening clock"
		onpointerdown={handleSvgPointerDown}
		onpointermove={handleSvgPointerMove}
		onpointerup={handleSvgPointerUp}
		onpointercancel={handleSvgPointerCancel}
		onmouseleave={() => {
			if (!pointerActive) setHoverHour(null);
		}}
	>
		<!-- Concentric vinyl groove rings -->
		<circle cx={CX} cy={CY} r={INNER_R} class="dn-clock-wheel__ring" />
		<circle cx={CX} cy={CY} r={INNER_R + MAX_BAR_LEN * 0.35} class="dn-clock-wheel__groove" />
		<circle cx={CX} cy={CY} r={INNER_R + MAX_BAR_LEN * 0.7} class="dn-clock-wheel__groove" />
		<circle cx={CX} cy={CY} r={OUTER_R} class="dn-clock-wheel__ring" />

		<!-- Hairline circadian quadrant boundary ticks -->
		{#each boundaryTicks as tick (tick.hour)}
			<line
				x1={tick.x1}
				y1={tick.y1}
				x2={tick.x2}
				y2={tick.y2}
				class="dn-clock-wheel__boundary"
				aria-hidden="true"
			/>
		{/each}

		<!-- Crisp horizontal 12px quadrant callouts -->
		{#each QUADRANT_CALLOUTS as callout (callout.slot)}
			<text
				x={callout.x}
				y={callout.y}
				text-anchor={callout.anchor}
				dominant-baseline="central"
				class="dn-clock-wheel__quadrant"
				class:is-active={rimSlot === callout.slot}
				aria-hidden="true"
			>
				{callout.label}
			</text>
		{/each}

		<!-- Active / hovered circadian slot rim bracket -->
		<path d={rimArcPath} class="dn-clock-wheel__rim-arc" aria-hidden="true" />

		<!-- 45rpm vinyl center label printing focused / current hour + play count -->
		<circle
			cx={CX}
			cy={CY}
			r={LABEL_DISC_R}
			class="dn-clock-wheel__label-disc"
			aria-hidden="true"
		/>
		<circle cx={CX} cy={CY} r="3.5" class="dn-clock-wheel__spindle" aria-hidden="true" />
		<text
			x={CX}
			y={CY - 12}
			text-anchor="middle"
			dominant-baseline="central"
			class="dn-clock-wheel__center-hour"
			aria-hidden="true"
		>
			{formatHour(activeHour)}
		</text>
		<text
			x={CX}
			y={CY + 14}
			text-anchor="middle"
			dominant-baseline="central"
			class="dn-clock-wheel__center-plays"
			aria-hidden="true"
		>
			{activeCount.toLocaleString()}
			{activeCount === 1 ? 'play' : 'plays'}
		</text>

		<!-- Cardinal hour markers -->
		{#each [0, 6, 12, 18] as cardinal (cardinal)}
			{@const a = angleForHour(cardinal)}
			<text
				x={CX + Math.cos(a) * LABEL_R}
				y={CY + Math.sin(a) * LABEL_R}
				text-anchor="middle"
				dominant-baseline="central"
				class="dn-clock-wheel__cardinal"
				aria-hidden="true"
			>
				{String(cardinal).padStart(2, '0')}
			</text>
		{/each}

		<!-- 24 interactive radial play bars (roving tabindex: 1 Tab stop total) -->
		{#each counts as count, hour (hour)}
			{@const c = barCoords(hour, count)}
			{@const slot = slotForHour(hour)}
			{@const inHighlightedSlot = slot === rimSlot}
			{@const isSelected = activeHour === hour}
			{@const slotName = SLOT_LABEL[slot]}
			<g
				use:bindSpoke={hour}
				role="button"
				tabindex={isSelected ? 0 : -1}
				aria-label="{formatHour(hour)} to {formatHour((hour + 1) % 24)}, {count} {count === 1
					? 'play'
					: 'plays'}, {slotName}"
				aria-pressed={isSelected}
				class="dn-clock-wheel__spoke"
				onmouseenter={() => setHoverHour(hour)}
				onfocus={() => setHoverHour(hour)}
				onblur={(e) => {
					if (!(e.relatedTarget instanceof Node && svgEl?.contains(e.relatedTarget))) {
						setHoverHour(null);
					}
				}}
				onclick={() => {
					if (suppressNextSpokeClick) return;
					setHoverHour(hour);
					onselectslot?.(slot);
				}}
				onkeydown={(e) => {
					if (e.key === 'Enter' || e.key === ' ') {
						e.preventDefault();
						setHoverHour(hour);
						onselectslot?.(slot);
					} else if (e.key === 'ArrowRight' || e.key === 'ArrowDown') {
						e.preventDefault();
						moveFocusToHour((activeHour + 1) % 24);
					} else if (e.key === 'ArrowLeft' || e.key === 'ArrowUp') {
						e.preventDefault();
						moveFocusToHour((activeHour + 23) % 24);
					}
				}}
			>
				<circle cx={c.hx} cy={c.hy} r="12" class="dn-clock-wheel__hit" />
				<line
					x1={c.x1}
					y1={c.y1}
					x2={c.x2}
					y2={c.y2}
					class="dn-clock-wheel__bar"
					class:is-slot={inHighlightedSlot && count > 0}
					class:is-other={!inHighlightedSlot && count > 0}
					class:is-zero={count === 0}
					class:is-selected={isSelected}
				/>
			</g>
		{/each}

		<!-- Current local hour outer pointer -->
		<polygon points={pointerPoints} class="dn-clock-wheel__pointer" aria-hidden="true" />
	</svg>

	<p class="dn-clock-wheel__readout" role="status" aria-live="polite">
		{readout}
	</p>
</div>

<style>
	.dn-clock-wheel {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: 0.75rem;
	}
	.dn-clock-wheel__svg {
		width: 100%;
		max-width: 19rem;
		height: auto;
		display: block;
		overflow: visible;
		touch-action: pan-y;
		user-select: none;
	}
	.dn-clock-wheel__ring {
		fill: none;
		stroke: var(--dn-line);
		stroke-width: 1;
	}
	.dn-clock-wheel__groove {
		fill: none;
		stroke: var(--dn-line);
		stroke-width: 1;
		stroke-dasharray: 2 3;
	}
	.dn-clock-wheel__boundary {
		stroke: var(--dn-edge);
		stroke-width: 1;
	}
	.dn-clock-wheel__quadrant {
		font-family: var(--font-mono);
		font-size: 12px;
		font-weight: 600;
		letter-spacing: 0.04em;
		fill: var(--dn-muted);
	}
	.dn-clock-wheel__quadrant.is-active {
		fill: var(--color-secondary);
		font-weight: 700;
	}
	.dn-clock-wheel__rim-arc {
		fill: none;
		stroke: var(--color-secondary);
		stroke-width: 3;
		stroke-linecap: round;
	}
	.dn-clock-wheel__label-disc {
		fill: var(--color-base-100);
		stroke: var(--dn-edge);
		stroke-width: 1;
	}
	.dn-clock-wheel__spindle {
		fill: var(--color-base-200);
		stroke: var(--dn-edge);
		stroke-width: 1;
	}
	.dn-clock-wheel__center-hour {
		font-family: var(--font-mono);
		font-size: 12px;
		font-weight: 700;
		font-variant-numeric: tabular-nums;
		fill: var(--color-base-content);
	}
	.dn-clock-wheel__center-plays {
		font-family: var(--font-mono);
		font-size: 9px;
		font-weight: 600;
		font-variant-numeric: tabular-nums;
		text-transform: uppercase;
		letter-spacing: 0.04em;
		fill: var(--dn-muted);
	}
	.dn-clock-wheel__cardinal {
		font-family: var(--font-mono);
		font-size: 10px;
		font-weight: 700;
		letter-spacing: 0.08em;
		fill: var(--dn-muted);
	}
	.dn-clock-wheel__spoke {
		cursor: pointer;
		outline: none;
	}
	.dn-clock-wheel__hit {
		fill: transparent;
	}
	.dn-clock-wheel__bar {
		stroke-linecap: round;
		stroke-width: 5;
	}
	.dn-clock-wheel__bar.is-slot {
		stroke: var(--color-secondary);
	}
	/* Unified harmonic secondary/neutral spokes - no acid clash */
	.dn-clock-wheel__bar.is-other {
		stroke: color-mix(in oklab, var(--color-secondary) 36%, var(--dn-edge));
	}
	.dn-clock-wheel__bar.is-zero {
		stroke: var(--dn-edge);
		stroke-width: 2;
	}
	.dn-clock-wheel__bar.is-selected {
		stroke-width: 7;
	}
	.dn-clock-wheel__spoke:focus-visible .dn-clock-wheel__bar {
		stroke: var(--color-base-content);
		stroke-width: 7;
	}
	.dn-clock-wheel__pointer {
		fill: var(--color-secondary);
		stroke: var(--color-base-content);
		stroke-width: 1;
	}
	.dn-clock-wheel__readout {
		margin: 0;
		min-height: 1.5rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.04em;
		font-variant-numeric: tabular-nums;
		text-align: center;
		color: var(--color-base-content);
	}
</style>
