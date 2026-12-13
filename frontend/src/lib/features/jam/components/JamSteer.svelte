<!--
	Previous, Next and seek for the Jam: asks the host's playing device and
	tells only the presser if nothing answers within 5 s.
-->
<script lang="ts">
	import { onDestroy, tick } from 'svelte';
	import { SkipBack, SkipForward } from 'lucide-svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import { formatDurationSec } from '$lib/utils/formatting';
	import { askJamSteer, sayJamFailed, type JamSteerAsk } from '../queries/jam.svelte';
	import type { Jam } from '../state/copy';
	import type { Place } from '../state/line';

	interface Props {
		jam: Jam;
		place: Place;
		duration: number | null | undefined;
		locked: boolean;
		hasPrevious: boolean;
		hasNext: boolean;
		onnoanswer: (missed: boolean) => void;
	}

	let { jam, place, duration, locked, hasPrevious, hasNext, onnoanswer }: Props = $props();

	const WAIT_MS = 5_000;
	const NO_ANSWER_MS = 10_000;

	type Press = {
		does: JamSteerAsk['does'];
		spot: number | null;
		askedAt: number | null;
		rev: number;
		missed: { song: number; at: number } | null;
	};

	let press = $state.raw<Press | null>(null);
	let scrub = $state.raw<{ song: number; at: number } | null>(null);
	let focused: HTMLElement | null = null;
	let timer: ReturnType<typeof setTimeout> | undefined;

	const max = $derived(duration && duration > 0 ? duration : 0);
	const busy = $derived(!!press && !press.missed);
	const dragging = $derived(!locked && scrub?.song === jam.playing.song_id ? scrub.at : null);
	const shown = $derived(dragging ?? (busy ? press?.spot : null) ?? place.at);
	const pct = $derived(max > 0 ? Math.min(100, Math.max(0, (shown / max) * 100)) : 0);

	function restoreFocus() {
		const target = focused;
		focused = null;
		if (!target) return;
		tick().then(() => {
			const active = document.activeElement;
			const dropped =
				!active || active === document.body || active === target.closest('[role="dialog"]');
			if (target.isConnected && !target.hasAttribute('disabled') && dropped) {
				target.focus({ preventScroll: true });
			}
		});
	}

	function clear(restore = false) {
		clearTimeout(timer);
		timer = undefined;
		const wasMissed = !!press?.missed;
		press = null;
		if (wasMissed) onnoanswer(false);
		if (restore) restoreFocus();
		else focused = null;
	}

	function send(does: JamSteerAsk['does'], target: EventTarget | null, spot?: number) {
		if (locked || busy) return;
		clear();
		focused = target instanceof HTMLElement && document.activeElement === target ? target : null;
		const token: Press = {
			does,
			spot: spot ?? null,
			askedAt: null,
			rev: jam.revision,
			missed: null
		};
		press = token;
		timer = setTimeout(() => {
			if (!press || press.missed) return;
			press = {
				...press,
				rev: Math.max(jam.revision, press.rev),
				missed: { song: jam.playing.song_id, at: jam.playing.at_ms }
			};
			restoreFocus();
			onnoanswer(true);
			timer = setTimeout(clear, NO_ANSWER_MS);
		}, WAIT_MS);
		const ask: JamSteerAsk =
			spot === undefined
				? { does, song_id: jam.playing.song_id }
				: { does, song_id: jam.playing.song_id, position_ms: Math.round(spot * 1000) };
		void askJamSteer(ask).then(
			(answer) => {
				if (press !== token) return;
				const askedAt = answer.playing.asked?.at_ms ?? null;
				if (askedAt === null) clear(true);
				else press = { ...token, askedAt, rev: answer.revision };
			},
			(error) => {
				if (press !== token) return;
				clear(true);
				sayJamFailed(error, "Couldn't reach the Jam");
			}
		);
	}

	$effect(() => {
		if (!press) return;
		const answered =
			press.askedAt != null &&
			jam.revision >= press.rev &&
			jam.playing.asked?.at_ms !== press.askedAt;
		if (locked || answered) clear(busy && !locked);
		else if (
			press.missed &&
			(jam.playing.song_id !== press.missed.song || jam.playing.at_ms !== press.missed.at)
		) {
			clear();
		}
	});

	onDestroy(clear);
</script>

<div class="border-t border-line px-4 py-2 max-md:py-1">
	<div class="flex items-center gap-1">
		<IconButton
			size="sm"
			icon={SkipBack}
			label="Previous"
			class="-ml-2 max-md:size-11 [&_svg]:fill-current"
			loading={busy && press?.does === 'previous'}
			disabled={locked || busy || !hasPrevious}
			onclick={(e) => send('previous', e.currentTarget)}
		/>
		<IconButton
			size="sm"
			icon={SkipForward}
			label="Next"
			class="max-md:size-11 [&_svg]:fill-current"
			loading={busy && press?.does === 'next'}
			disabled={locked || busy || !hasNext}
			onclick={(e) => send('next', e.currentTarget)}
		/>
		<span class="w-10 shrink-0 text-right font-mono text-xs text-muted tabular-nums">
			{formatDurationSec(shown, '0:00')}
		</span>
		<input
			type="range"
			class="dn-range dn-range-seek min-w-0 flex-1"
			style:--fill="{pct}%"
			min="0"
			{max}
			step="1"
			value={shown}
			disabled={locked || busy || !max}
			aria-label="Seek"
			aria-valuetext={max
				? `${formatDurationSec(shown, '0:00')} of ${formatDurationSec(max, '0:00')}`
				: undefined}
			oninput={(e) => (scrub = { song: jam.playing.song_id, at: Number(e.currentTarget.value) })}
			onpointercancel={() => (scrub = null)}
			onblur={() => (scrub = null)}
			onchange={(e) => {
				const was = scrub;
				const at = Number(e.currentTarget.value);
				scrub = null;
				if (!locked && !busy && max && (!was || was.song === jam.playing.song_id)) {
					send('seek', e.currentTarget, at);
				}
			}}
		/>
		<span class="w-10 shrink-0 font-mono text-xs text-muted tabular-nums">
			{max ? formatDurationSec(max, '0:00') : '--:--'}
		</span>
	</div>
</div>
