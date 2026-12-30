<!--
	The Listening Room deck's platter, record label, ambient cover glow, and
	tonearm. Extracted from Turntable.svelte to keep platter physics and vinyl
	styling cohesive and isolated from transport controls.
-->
<script lang="ts">
	import type { NowPlaying } from '$lib/features/player/playback/types';
	import { coverTint } from '$lib/features/library/components/local/coverTint';
	import { recordLook } from '$lib/features/library/components/local/recordLook.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import { isValidMbid } from '$lib/utils/formatting';

	interface Props {
		nowPlaying: NowPlaying | null;
		isPlaying: boolean;
		reducedMotion?: boolean;
		progressRatio: number;
		dragOver?: boolean;
	}

	let {
		nowPlaying,
		isPlaying,
		reducedMotion = false,
		progressRatio,
		dragOver = false
	}: Props = $props();

	const uid = $props.id();
	const arcId = `dn-deck-arc-${uid}`;

	// The glow and coloured record take the playing cover's colour. Track the
	// cover URL with each tint so the record turns black while the next album's
	// cover loads while the glow holds the previous tint until the new one arrives.
	const coverUrl = $derived(nowPlaying?.coverUrl ?? null);
	let tint = $state.raw<{ url: string; colour: string } | null>(null);
	const recordColoured = $derived(
		recordLook.coloured && coverUrl !== null && tint?.url === coverUrl
	);
	$effect(() => {
		const url = coverUrl;
		if (!url) {
			tint = null;
			return;
		}
		let live = true;
		void coverTint(url).then((colour) => {
			if (live) tint = colour ? { url, colour } : null;
		});
		return () => {
			live = false;
		};
	});

	// The platter runs up to speed and coasts down rather than snapping.
	// Slower than a real 33 so the sleeve on the label stays readable.
	const DEG_PER_S = 100;
	let spinner = $state<HTMLDivElement>();
	let angle = 0;
	let speed = 0;
	$effect(() => {
		const el = spinner;
		const running = isPlaying && !reducedMotion;
		if (!el || reducedMotion) return;
		const target = running ? DEG_PER_S : 0;
		let raf = 0;
		let last = performance.now();
		const tick = (now: number) => {
			const dt = Math.min(0.1, (now - last) / 1000);
			last = now;
			const ease = running ? 2.6 : 1.4;
			speed += (target - speed) * Math.min(1, dt * ease);
			if (!running && speed < 0.5) speed = 0;
			angle = (angle + speed * dt) % 360;
			el.style.rotate = `${angle}deg`;
			if (running || speed > 0) raf = requestAnimationFrame(tick);
		};
		raf = requestAnimationFrame(tick);
		return () => cancelAnimationFrame(raf);
	});

	// The arm rides inward through the track: 13 degrees is the lead-in groove, 28 the run-out.
	const armAngle = $derived(nowPlaying ? 13 + progressRatio * 15 : 0);
	const armState = $derived(!nowPlaying ? 'rest' : isPlaying ? 'play' : 'cue');
</script>

<div class="dn-deck__stage" style:--cover-tint={tint?.colour ?? null}>
	<div class="dn-deck__glow" class:is-on={isPlaying} aria-hidden="true"></div>
	<div class="dn-platter" data-theme="dark">
		<div bind:this={spinner} class="dn-platter__spin">
			<div class="dn-platter__strobe" aria-hidden="true"></div>
			<div class="dn-platter__record" class:is-coloured={recordColoured}>
				<div class="dn-platter__label">
					{#if nowPlaying}
						<AlbumImage
							mbid={isValidMbid(nowPlaying.albumId) ? nowPlaying.albumId : ''}
							remoteUrl={nowPlaying.coverRemoteUrl?.startsWith('http')
								? nowPlaying.coverRemoteUrl
								: null}
							customUrl={nowPlaying.coverUrl}
							alt={nowPlaying.albumName ?? 'Album'}
							size="full"
							requestSize={250}
							responsiveSizes="(max-width: 639px) 40vw, 220px"
							lazy={false}
							rounded="none"
							className="h-full w-full object-cover"
						/>
					{:else}
						<svg class="dn-platter__blank" viewBox="0 0 100 100" aria-hidden="true">
							<defs>
								<path id={arcId} d="M50 50 m-35 0 a35 35 0 1 1 70 0 a35 35 0 1 1 -70 0" />
							</defs>
							<text>
								<textPath href="#{arcId}">DROPPEDNEEDLE · THE LISTENING ROOM ·</textPath>
							</text>
							<circle cx="50" cy="50" r="22" class="dn-platter__blank-ring" />
						</svg>
					{/if}
				</div>
			</div>
		</div>
		<div class="dn-platter__sheen" aria-hidden="true"></div>
		<div class="dn-platter__spindle" aria-hidden="true"></div>
	</div>

	<svg class="dn-arm" data-state={armState} viewBox="0 0 100 100" aria-hidden="true">
		<circle class="dn-arm__rest" cx="92" cy="50" r="2" />
		<rect class="dn-arm__rest" x="91" y="50" width="2" height="6" rx="0.6" />
		<circle class="dn-arm__base" cx="92" cy="8" r="5.6" />
		<circle class="dn-arm__base-ring" cx="92" cy="8" r="3.8" />
		<g class="dn-arm__swing" style:--arm-angle="{armAngle}deg">
			<rect class="dn-arm__weight" x="89" y="-1.5" width="6" height="6.5" rx="1.4" />
			<path class="dn-arm__casing" d="M92 8 L92 58 L89 65" />
			<path class="dn-arm__tube" d="M92 8 L92 58 L89 65" />
			<g transform="translate(88.6 66) rotate(24)">
				<rect class="dn-arm__shell" x="-2.4" y="-2.6" width="4.8" height="7.4" rx="0.9" />
				<path class="dn-arm__lift" d="M2.4 -1.6 l2.8 -1.4" />
			</g>
			<circle class="dn-arm__pivot" cx="92" cy="8" r="2.4" />
		</g>
	</svg>

	{#if dragOver}
		<div class="dn-deck__drop" aria-hidden="true">
			<span>Drop to play</span>
		</div>
	{/if}
</div>

<style>
	.dn-deck__stage {
		grid-area: stage;
		position: relative;
		width: min(100%, 34rem);
		margin-inline: auto;
		aspect-ratio: 1;
	}
	@container deck (min-width: 54rem) {
		.dn-deck__stage {
			width: calc(100% + 2.5rem);
			max-width: 44rem;
			margin-inline: -1.25rem;
			align-self: center;
		}
	}

	.dn-platter,
	.dn-deck__glow,
	.dn-deck__drop {
		position: absolute;
		left: 0;
		top: 8%;
		width: 90%;
		aspect-ratio: 1;
		border-radius: 9999px;
	}

	.dn-deck__glow {
		inset-inline-start: -6%;
		top: 2%;
		width: 100%;
		background: radial-gradient(
			circle,
			color-mix(in oklab, var(--cover-tint, var(--color-primary)) 26%, transparent) 30%,
			transparent 70%
		);
		opacity: 0.35;
		transition: opacity 1.2s ease;
		pointer-events: none;
	}
	.dn-deck__glow.is-on {
		opacity: 1;
	}

	.dn-platter {
		background:
			radial-gradient(circle, transparent 0 94.5%, rgb(0 0 0 / 0.5) 95%, transparent 96%),
			conic-gradient(
				from 30deg,
				transparent 0deg,
				rgb(255 255 255 / 0.14) 40deg,
				transparent 90deg,
				rgb(255 255 255 / 0.06) 200deg,
				transparent 260deg
			),
			radial-gradient(circle, var(--color-base-300) 0 80%, var(--color-neutral) 100%);
		box-shadow:
			0 1.5rem 2.5rem -1rem rgb(0 0 0 / 0.85),
			0 0 0 1px rgb(0 0 0 / 0.6),
			inset 0 0 0 1px rgb(255 255 255 / 0.1);
	}

	.dn-platter__spin {
		position: absolute;
		inset: 0;
		border-radius: inherit;
		will-change: rotate;
	}

	.dn-platter__strobe {
		position: absolute;
		inset: 0.6%;
		border-radius: inherit;
		background: repeating-conic-gradient(
			rgb(255 255 255 / 0.2) 0 0.45deg,
			transparent 0.45deg 2.4deg
		);
		mask: radial-gradient(circle closest-side, transparent 95%, black 95.5% 98.5%, transparent 99%);
		-webkit-mask: radial-gradient(
			circle closest-side,
			transparent 95%,
			black 95.5% 98.5%,
			transparent 99%
		);
	}

	.dn-platter__record {
		container-type: inline-size;
		position: absolute;
		inset: 7%;
		border-radius: inherit;
		background:
			repeating-radial-gradient(
				circle closest-side,
				rgb(255 255 255 / 0.045) 0 0.18cqw,
				transparent 0.18cqw 0.55cqw
			),
			repeating-radial-gradient(
				circle closest-side,
				transparent 0 4.6cqw,
				rgb(0 0 0 / 0.5) 4.6cqw 5cqw,
				transparent 5cqw 8.2cqw
			),
			radial-gradient(
				circle closest-side,
				var(--dn-vinyl) 0 34%,
				color-mix(in oklab, var(--dn-vinyl-groove) 50%, var(--dn-vinyl)) 70%,
				var(--dn-vinyl) 96%,
				var(--dn-vinyl-groove) 99%,
				var(--dn-vinyl) 100%
			);
		box-shadow:
			0 0 0 1px rgb(0 0 0 / 0.7),
			0 0.4rem 1rem rgb(0 0 0 / 0.6);
	}
	@supports (
		color: oklch(
				from black calc(0.16 + min(max(0, c - 0.02), 0.1) * (3 + clamp(0, l - 0.55, 0.36) * 9.5))
					min(max(0, c - 0.02), 0.17) h
			)
	) {
		.dn-platter__record.is-coloured {
			--dn-vinyl: oklch(
				from var(--cover-tint)
					calc(0.16 + min(max(0, c - 0.02), 0.1) * (3 + clamp(0, l - 0.55, 0.36) * 9.5))
					min(max(0, c - 0.02), 0.17) h
			);
			--dn-vinyl-groove: oklch(from var(--dn-vinyl) calc(l + 0.13) calc(c * 0.85) h);
		}
	}

	.dn-platter__label {
		position: absolute;
		inset: 33%;
		overflow: hidden;
		border-radius: 9999px;
		box-shadow:
			0 0 0 0.25cqw rgb(0 0 0 / 0.8),
			0 0 0 0.9cqw color-mix(in oklab, var(--dn-vinyl-groove) 70%, var(--dn-vinyl));
	}
	.dn-platter__blank {
		width: 100%;
		height: 100%;
		background:
			radial-gradient(circle at 35% 30%, rgb(255 255 255 / 0.2), transparent 60%),
			color-mix(in oklab, var(--dn-action) 78%, var(--dn-vinyl-groove));
		rotate: -24deg;
	}
	.dn-platter__blank text {
		fill: color-mix(in oklab, var(--dn-action-content) 75%, transparent);
		font-family: var(--font-mono);
		font-size: 6.6px;
		font-weight: 700;
		letter-spacing: 0.12em;
	}
	.dn-platter__blank-ring {
		fill: none;
		stroke: color-mix(in oklab, var(--dn-action-content) 35%, transparent);
		stroke-width: 0.6;
	}

	.dn-platter__sheen {
		position: absolute;
		inset: 7%;
		border-radius: inherit;
		pointer-events: none;
		background: conic-gradient(
			from 20deg,
			transparent 0deg,
			rgb(255 255 255 / 0.1) 24deg,
			transparent 52deg,
			transparent 196deg,
			rgb(255 255 255 / 0.07) 222deg,
			transparent 252deg
		);
		mask: radial-gradient(circle closest-side, transparent 34%, black 35%);
		-webkit-mask: radial-gradient(circle closest-side, transparent 34%, black 35%);
	}

	.dn-platter__spindle {
		position: absolute;
		left: 50%;
		top: 50%;
		width: 2.2%;
		aspect-ratio: 1;
		translate: -50% -50%;
		border-radius: 9999px;
		background: radial-gradient(
			circle at 35% 30%,
			rgb(255 255 255 / 0.9),
			color-mix(in oklab, var(--color-base-content) 50%, black) 70%
		);
		box-shadow: 0 1px 2px rgb(0 0 0 / 0.8);
	}

	.dn-arm {
		position: absolute;
		inset: 0;
		width: 100%;
		height: 100%;
		overflow: visible;
		pointer-events: none;
		filter: drop-shadow(0 0.35rem 0.35rem rgb(0 0 0 / 0.55));
		transition: filter 0.5s ease;
	}
	.dn-arm[data-state='cue'] {
		filter: drop-shadow(0.4rem 0.9rem 0.5rem rgb(0 0 0 / 0.45));
	}
	.dn-arm__swing {
		transform-origin: 92px 8px;
		transform-box: view-box;
		transform: rotate(0deg);
		transition: transform 1.4s var(--ease-spring);
	}
	.dn-arm[data-state='play'] .dn-arm__swing,
	.dn-arm[data-state='cue'] .dn-arm__swing {
		transform: rotate(var(--arm-angle));
	}
	.dn-arm__base {
		fill: color-mix(in oklab, var(--color-base-content) 22%, var(--panel-metal));
		stroke: rgb(0 0 0 / 0.45);
		stroke-width: 0.4;
	}
	.dn-arm__base-ring {
		fill: var(--dn-vinyl);
		stroke: rgb(255 255 255 / 0.18);
		stroke-width: 0.35;
	}
	.dn-arm__rest {
		fill: color-mix(in oklab, var(--color-base-content) 35%, var(--panel-metal));
	}
	.dn-arm__weight {
		fill: var(--dn-vinyl-groove);
		stroke: rgb(255 255 255 / 0.25);
		stroke-width: 0.35;
	}
	.dn-arm__casing {
		fill: none;
		stroke: var(--dn-vinyl);
		stroke-width: 2.35;
		stroke-linecap: round;
		stroke-linejoin: round;
	}
	.dn-arm__tube {
		fill: none;
		stroke: var(--dn-arm);
		stroke-width: 1.25;
		stroke-linecap: round;
		stroke-linejoin: round;
	}
	.dn-arm__shell {
		fill: var(--dn-vinyl);
		stroke: rgb(255 255 255 / 0.35);
		stroke-width: 0.4;
	}
	.dn-arm__lift {
		fill: none;
		stroke: var(--dn-arm);
		stroke-width: 0.8;
		stroke-linecap: round;
	}
	.dn-arm__pivot {
		fill: var(--dn-action);
	}

	.dn-deck__drop {
		display: grid;
		place-items: center;
		pointer-events: none;
		border: 3px dashed var(--dn-action);
		background: color-mix(in oklab, var(--dn-action) 12%, transparent);
	}
	.dn-deck__drop span {
		padding: 0.5rem 1rem;
		border-radius: 9999px;
		background: var(--dn-action);
		color: var(--dn-action-content);
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 700;
		letter-spacing: 0.16em;
		text-transform: uppercase;
	}

	@media (forced-colors: active) {
		.dn-platter__record.is-coloured {
			--dn-vinyl: inherit;
			--dn-vinyl-groove: inherit;
		}
		.dn-platter,
		.dn-platter__record,
		.dn-platter__label {
			border: 2px solid CanvasText;
		}
		.dn-deck__glow,
		.dn-platter__sheen {
			display: none;
		}
	}
	@media (prefers-contrast: more) {
		.dn-platter__record.is-coloured {
			--dn-vinyl: inherit;
			--dn-vinyl-groove: inherit;
		}
		.dn-deck__glow,
		.dn-platter__sheen,
		.dn-platter__strobe {
			display: none;
		}
	}
</style>
