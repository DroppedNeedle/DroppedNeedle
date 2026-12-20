<!--
	A page's section strip: one link per section, an acid underline on the
	one in view, held under the top bar while the page scrolls. The links
	jump (they are not tabs that swap content). On a narrow screen the strip
	scrolls sideways and keeps the current link in view. A section's own
	`scroll-margin-top` should clear the top bar and this strip
	(`scroll-mt-32`). `pills` marks the current link as a filled acid pill
	in place of the underline; `actions` holds a page's own controls at the
	strip's right end (they stay in view while the links scroll).
-->
<script lang="ts" module>
	export interface JumpSection {
		id: string;
		label: string;
	}
</script>

<script lang="ts">
	import type { Snippet } from 'svelte';
	import { browser } from '$app/environment';

	interface Props {
		sections: JumpSection[];
		/** The strip's name, for screen readers. */
		label?: string;
		/** How the current link is marked. */
		look?: 'underline' | 'pills';
		/** Controls at the right end of the strip. */
		actions?: Snippet;
		/** Layout only: margin. */
		class?: string;
	}

	let {
		sections,
		label = 'Page sections',
		look = 'underline',
		actions,
		class: className = ''
	}: Props = $props();

	let current = $state('');
	let strip = $state<HTMLElement | null>(null);

	const TOP = 160; // just under the top bar and this strip

	// The section whose top most recently passed the line. Over the last
	// screen of scrolling the line slides down to the viewport bottom, so
	// short sections at the end each get a turn and the last wins at the bottom.
	function inView(list: JumpSection[]): string {
		if (!browser || list.length === 0) return '';
		const span = window.innerHeight - TOP;
		const max = document.documentElement.scrollHeight - window.innerHeight;
		const ramp = Math.min(span, max);
		const left = max - window.scrollY;
		const line = ramp > 0 && left < ramp ? TOP + span * (1 - left / ramp) : TOP;
		let found = list[0].id;
		let best = -Infinity;
		for (const section of list) {
			const top = document.getElementById(section.id)?.getBoundingClientRect().top;
			if (top !== undefined && top <= line && top > best) {
				best = top;
				found = section.id;
			}
		}
		return found;
	}

	// A clicked link holds the highlight until its scroll goes quiet.
	let held = false;
	let settle = 0;
	function hold() {
		held = true;
		window.clearTimeout(settle);
		settle = window.setTimeout(() => (held = false), 150);
	}

	$effect(() => {
		const list = sections;
		if (!browser || list.length === 0) {
			current = '';
			return;
		}
		let frame = 0;
		const update = () => {
			frame = 0;
			if (!held) current = inView(list);
		};
		const schedule = () => {
			if (held) hold();
			else if (!frame) frame = requestAnimationFrame(update);
		};
		const timer = window.setTimeout(update, 0);
		window.addEventListener('scroll', schedule, { passive: true });
		window.addEventListener('resize', schedule);
		return () => {
			window.clearTimeout(timer);
			if (frame) cancelAnimationFrame(frame);
			window.removeEventListener('scroll', schedule);
			window.removeEventListener('resize', schedule);
		};
	});

	// Keep the current link in view when the strip scrolls sideways.
	$effect(() => {
		if (!strip || !current) return;
		const link = strip.querySelector<HTMLElement>(`[data-section="${CSS.escape(current)}"]`);
		if (!link) return;
		const left = link.offsetLeft - strip.clientWidth / 2 + link.clientWidth / 2;
		strip.scrollTo({ left, behavior: 'auto' });
	});

	function jump(event: MouseEvent, id: string) {
		const element = document.getElementById(id);
		if (!element) return;
		event.preventDefault();
		const still = matchMedia('(prefers-reduced-motion: reduce)').matches;
		element.scrollIntoView({ behavior: still ? 'auto' : 'smooth', block: 'start' });
		history.replaceState(history.state, '', `#${id}`);
		current = id;
		hold();
	}
</script>

{#if sections.length > 1 || actions}
	<nav class="dn-jump {className}" class:dn-jump--pills={look === 'pills'} aria-label={label}>
		<div class="dn-jump__row">
			<ul class="dn-jump__list" bind:this={strip}>
				{#each sections as section (section.id)}
					<li>
						<a
							href={`#${section.id}`}
							data-section={section.id}
							class="dn-jump__link"
							aria-current={current === section.id ? 'true' : undefined}
							onclick={(event) => jump(event, section.id)}
						>
							{section.label}
						</a>
					</li>
				{/each}
			</ul>
			{#if actions}
				<div class="dn-jump__actions">{@render actions()}</div>
			{/if}
		</div>
	</nav>
{/if}

<style>
	.dn-jump {
		position: sticky;
		top: calc(4rem + var(--ms-safe-top));
		z-index: 40;
		background-color: var(--color-base-100);
		border-bottom: 1px solid var(--dn-line);
	}
	@media (min-width: 768px) {
		.dn-jump {
			top: 4rem;
		}
		.dn-jump__row {
			padding-inline: 1.5rem;
		}
	}
	@media (min-width: 1024px) {
		.dn-jump__row {
			padding-inline: 2rem;
		}
	}

	/* the links line up with the page's 80rem column */
	.dn-jump__row {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		max-width: 80rem;
		margin: 0 auto;
		padding-inline: 1rem;
	}
	.dn-jump__list {
		display: flex;
		flex: 1 1 auto;
		min-width: 0;
		gap: 0.25rem;
		overflow-x: auto;
		scrollbar-width: none;
		overscroll-behavior-x: contain;
	}
	.dn-jump__list::-webkit-scrollbar {
		display: none;
	}

	.dn-jump__link {
		position: relative;
		display: block;
		padding: 0.875rem 1rem 0.8125rem;
		font-size: 0.9375rem;
		font-weight: 600;
		white-space: nowrap;
		color: var(--dn-muted);
		transition: color 150ms;
	}
	.dn-jump__link:hover {
		color: var(--color-base-content);
	}
	.dn-jump__link:focus-visible {
		outline-offset: -2px;
	}
	.dn-jump__link[aria-current='true'] {
		color: var(--dn-title);
	}
	.dn-jump__link[aria-current='true']::after {
		content: '';
		position: absolute;
		inset: auto 0 -1px;
		height: 3px;
		background-color: var(--dn-title);
	}
	li:first-child .dn-jump__link {
		padding-left: 0.25rem;
	}
	li:first-child .dn-jump__link[aria-current='true']::after {
		left: 0;
	}

	.dn-jump__actions {
		display: flex;
		flex: none;
		align-items: center;
		gap: 0.25rem;
	}

	/* pills: the current link filled acid, the rest quiet */
	.dn-jump--pills .dn-jump__list {
		align-items: center;
		padding-block: 0.5rem;
	}
	.dn-jump--pills .dn-jump__link,
	.dn-jump--pills li:first-child .dn-jump__link {
		padding: 0.375rem 0.875rem;
		border-radius: 9999px;
		font-size: 0.875rem;
	}
	.dn-jump--pills .dn-jump__link[aria-current='true'] {
		background-color: var(--dn-action);
		color: var(--dn-action-content);
		box-shadow: inset 0 0 0 1px var(--dn-action-edge);
	}
	.dn-jump--pills .dn-jump__link[aria-current='true']::after {
		content: none;
	}

	@media (forced-colors: active) {
		.dn-jump__link[aria-current='true'] {
			text-decoration: underline;
		}
	}
</style>
