<!--
	Theme-safe 24-hour concentric vinyl-groove SVG dial for Your Listening Clock.
	Uses only semantic CSS variables (zero hardcoded hexes) so Dark, Light and
	Midnight themes all stay crisp and legible.
-->
<script lang="ts">
	import type { TimeSlot } from '../queries/soundQueries.svelte';

	interface Props {
		hourlyPlays: number[];
		currentSlot: TimeSlot;
		timezone: string;
	}

	let { hourlyPlays, currentSlot, timezone }: Props = $props();

	const SLOT_LABEL: Record<TimeSlot, string> = {
		morning: 'Morning',
		afternoon: 'Afternoon',
		evening: 'Evening',
		late_night: 'Late night'
	};

	function slotForHour(hour: number): TimeSlot {
		if (hour >= 5 && hour <= 11) return 'morning';
		if (hour >= 12 && hour <= 16) return 'afternoon';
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
	const activeHour = $derived(focusedHour ?? nowHour);

	const counts = $derived(
		Array.from({ length: 24 }, (_, hour) => Math.max(0, Number(hourlyPlays[hour] ?? 0)))
	);
	const maxPlays = $derived(Math.max(1, ...counts));

	const CX = 150;
	const CY = 150;
	const INNER_R = 46;
	const MAX_BAR_LEN = 66;
	const LABEL_R = 132;
	const POINTER_OUTER = 123;
	const POINTER_INNER = 115;

	function angleForHour(hour: number): number {
		// 00:00 sits at 12 o'clock (-PI/2), moving clockwise 15 degrees per hour.
		return (hour / 24) * Math.PI * 2 - Math.PI / 2;
	}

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
	const readout = $derived.by(() => {
		const h = activeHour;
		const plays = counts[h] ?? 0;
		const slot = SLOT_LABEL[slotForHour(h)];
		const word = plays === 1 ? 'play' : 'plays';
		return `${formatHour(h)} - ${formatHour((h + 1) % 24)} · ${plays.toLocaleString()} ${word} · ${slot}`;
	});
</script>

<div class="dn-clock-wheel">
	<svg
		viewBox="0 0 300 300"
		class="dn-clock-wheel__svg"
		role="group"
		aria-label="24-hour listening clock"
	>
		<!-- Concentric vinyl groove rings -->
		<circle cx={CX} cy={CY} r={INNER_R} class="dn-clock-wheel__ring" />
		<circle cx={CX} cy={CY} r={INNER_R + MAX_BAR_LEN * 0.35} class="dn-clock-wheel__groove" />
		<circle cx={CX} cy={CY} r={INNER_R + MAX_BAR_LEN * 0.7} class="dn-clock-wheel__groove" />
		<circle cx={CX} cy={CY} r={INNER_R + MAX_BAR_LEN} class="dn-clock-wheel__ring" />
		<circle cx={CX} cy={CY} r="10" class="dn-clock-wheel__spindle" />

		<!-- Cardinal hour markers -->
		{#each [0, 6, 12, 18] as cardinal (cardinal)}
			{@const a = angleForHour(cardinal)}
			<text
				x={CX + Math.cos(a) * LABEL_R}
				y={CY + Math.sin(a) * LABEL_R}
				text-anchor="middle"
				dominant-baseline="central"
				class="dn-clock-wheel__cardinal"
			>
				{String(cardinal).padStart(2, '0')}
			</text>
		{/each}

		<!-- 24 interactive radial play bars -->
		{#each counts as count, hour (hour)}
			{@const c = barCoords(hour, count)}
			{@const inCurrentSlot = slotForHour(hour) === currentSlot}
			{@const isSelected = activeHour === hour}
			{@const slotName = SLOT_LABEL[slotForHour(hour)]}
			<g
				role="button"
				tabindex="0"
				aria-label="{formatHour(hour)} to {formatHour((hour + 1) % 24)}, {count} plays, {slotName}"
				aria-pressed={isSelected}
				class="dn-clock-wheel__spoke"
				onmouseenter={() => (focusedHour = hour)}
				onmouseleave={() => (focusedHour = null)}
				onfocus={() => (focusedHour = hour)}
				onblur={() => (focusedHour = null)}
				onclick={() => (focusedHour = focusedHour === hour ? null : hour)}
				onkeydown={(e) => {
					if (e.key === 'Enter' || e.key === ' ') {
						e.preventDefault();
						focusedHour = focusedHour === hour ? null : hour;
					} else if (e.key === 'ArrowRight' || e.key === 'ArrowDown') {
						e.preventDefault();
						focusedHour = (hour + 1) % 24;
					} else if (e.key === 'ArrowLeft' || e.key === 'ArrowUp') {
						e.preventDefault();
						focusedHour = (hour + 23) % 24;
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
					class:is-slot={inCurrentSlot && count > 0}
					class:is-other={!inCurrentSlot && count > 0}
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
		max-width: 18rem;
		height: auto;
		display: block;
		overflow: visible;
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
	.dn-clock-wheel__spindle {
		fill: var(--color-base-200);
		stroke: var(--dn-edge);
		stroke-width: 1.5;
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
	.dn-clock-wheel__bar.is-other {
		stroke: var(--color-primary);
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
