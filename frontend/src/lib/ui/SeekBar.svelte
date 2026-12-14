<!--
	A seek bar (`dn-range dn-range-seek`) whose drag counts only for the play
	or song (`trackKey`) it began on: moving the thumb previews the spot through
	`position()`, releasing fires `onseek` once, and without a positive
	`duration` (or while disabled) the control stays off and drops any in-flight
	drag. `class` is for layout only.
-->
<script lang="ts">
	import { untrack } from 'svelte';
	import { formatDurationSec } from '$lib/utils/formatting';

	interface Props {
		/** Identifies the current play or song; a drag started under another key is ignored on release. */
		trackKey: string | number;
		/** Current playback position in seconds. */
		value: number;
		/** Track length in seconds; non-positive disables seeking. */
		duration: number;
		disabled?: boolean;
		title?: string | null;
		step?: number | 'any';
		onseek: (seconds: number, target: HTMLInputElement) => void;
		/** Layout only: width, margin, flex. */
		class?: string;
	}

	let {
		trackKey,
		value,
		duration,
		disabled = false,
		title = undefined,
		step = 'any',
		onseek,
		class: className = ''
	}: Props = $props();

	// A drag moves only the thumb; the seek happens once, on release, so a
	// conversion starts one new pipe per drag rather than one per step. The
	// drag value stays until `change` reads it (pointerup comes first) and
	// counts only for the key it began on: the song may end under a held drag.
	let scrub = $state.raw<{ key: string | number; at: number } | null>(null);
	const max = $derived(duration > 0 ? duration : 0);
	const blocked = $derived(disabled || !max);
	const dragged = $derived(!blocked && scrub?.key === trackKey ? scrub.at : null);
	const display = $derived(dragged ?? value);
	const pct = $derived(max > 0 ? Math.min(100, Math.max(0, (display / max) * 100)) : 0);

	// A disabled input drops release/blur events, so clear any held drag when the bar
	// goes off or moves to another song rather than reviving it later.
	$effect(() => {
		const key = trackKey;
		if (blocked || untrack(() => scrub !== null && scrub.key !== key)) {
			scrub = null;
		}
	});

	/** Reactive position in seconds: the dragged spot while scrubbing, else `value`. */
	export function position(): number {
		return display;
	}

	function handleInput(e: Event): void {
		scrub = { key: trackKey, at: Number((e.currentTarget as HTMLInputElement).value) };
	}

	function handleChange(e: Event): void {
		const target = e.currentTarget as HTMLInputElement;
		const mine = dragged !== null;
		scrub = null;
		if (mine && !blocked) onseek(Number(target.value), target);
	}
</script>

<input
	type="range"
	class="dn-range dn-range-seek {className}"
	style:--fill="{pct}%"
	min="0"
	max={max || 1}
	{step}
	value={max ? display : 0}
	disabled={blocked}
	title={title ?? undefined}
	aria-label="Seek"
	aria-valuetext={max
		? `${formatDurationSec(display, '0:00')} of ${formatDurationSec(max, '0:00')}`
		: undefined}
	oninput={handleInput}
	onchange={handleChange}
	onpointercancel={() => (scrub = null)}
	onblur={() => (scrub = null)}
/>
