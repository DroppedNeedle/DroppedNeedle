<!--
	A button that opens a small panel of controls under it, such as a list's
	filters. The panel closes on a click outside it, on Escape (focus goes
	back to the button) and through the `close` its content is given. The
	button says how many settings in the panel are on, and turns primary
	while any is. The panel stays inside the page beside the sidebar and
	inside the window.
	`look="icon"` makes the button an icon alone (`label` is its name), with
	an optional short mono `tag` beside it; `on` fills it. `side="above"`
	opens the panel over the button, for one along the bottom of the window.
	`variant` overrides the trigger button style, `padding="none"` lets list
	panels manage their own inset, `onopen` runs when the panel opens, and
	`onclose` runs whenever it closes, however it closes.
-->
<script lang="ts">
	import type { Snippet } from 'svelte';
	import { ChevronDown } from 'lucide-svelte';
	import Button, { type ButtonSize, type ButtonVariant, type KitIcon } from './Button.svelte';

	interface Props {
		/** The button's text. */
		label: string;
		/** The panel's name, for screen readers. */
		title: string;
		icon?: KitIcon;
		size?: ButtonSize;
		/** Overrides the trigger button variant. */
		variant?: ButtonVariant;
		/** How many settings in the panel are on; shown on the button when above 0. */
		count?: number;
		/** A down arrow after the label, so the button reads as a menu. */
		caret?: boolean;
		/** Which edge of the button the panel lines up with. */
		align?: 'start' | 'end';
		/** Where the panel opens. */
		side?: 'below' | 'above';
		/** An icon button in place of the labelled one. */
		look?: 'button' | 'icon';
		/** A short mono mark beside the icon, in `look="icon"`; `label` stays the name. */
		tag?: Snippet;
		/** Fills the button; by default, while `count` is above 0. */
		on?: boolean;
		/** Panel inset: default padded stack, or none for flush lists. */
		padding?: 'default' | 'none';
		/** Optional preferred panel width in px (default 320). */
		panelWidth?: number;
		/** When true, omit outer bg/border so a child PaperPanel supplies the surface. */
		barePanel?: boolean;
		/** Custom trigger snippet replacing the default Button trigger. */
		trigger?: Snippet<[props: { open: boolean; panelId: string; onclick: () => void }]>;
		/** Extra classes for the trigger button (layout or icon tint). */
		buttonClass?: string;
		/** Extra classes for the trigger button's label span. */
		labelClass?: string;
		/** Called when the panel opens (for lazy-loading panel data). */
		onopen?: () => void;
		/** Called whenever the panel closes, however it closes. */
		onclose?: () => void;
		/** Layout only: width, margin, flex. */
		class?: string;
		children: Snippet<[close: () => void]>;
	}

	let {
		label,
		title,
		icon = undefined,
		size = 'md',
		variant = undefined,
		count = 0,
		caret = false,
		align = 'end',
		side = 'below',
		look = 'button',
		tag = undefined,
		on = undefined,
		padding = 'default',
		panelWidth = 320,
		barePanel = false,
		trigger = undefined,
		buttonClass = '',
		labelClass = '',
		onopen = undefined,
		onclose = undefined,
		class: className = '',
		children
	}: Props = $props();

	const GUTTER = 16;

	let open = $state(false);
	let root: HTMLDivElement | undefined = $state();
	let left = $state(0);
	let width = $state(320);
	const panelId = $props.id();
	const filled = $derived(on ?? count > 0);

	function setOpen(next: boolean): void {
		if (open === next) return;
		open = next;
		if (!next) onclose?.();
	}

	// Shut the panel with focus back on the button, as Escape does.
	function close(): void {
		setOpen(false);
		root?.querySelector<HTMLButtonElement>('button')?.focus();
	}

	// The nearest box that cuts the panel off sideways, such as the page column beside the sidebar.
	function clipper(): Element | null {
		for (let at = root?.parentElement; at; at = at.parentElement)
			if (getComputedStyle(at).overflowX !== 'visible') return at;
		return null;
	}

	// Line the panel up with the button, then keep it inside the box that
	// clips it and inside the window, so none of its controls are cut off.
	function place(): void {
		if (!root) return;
		const box = root.getBoundingClientRect();
		const viewport = document.documentElement.clientWidth;
		const bounds = clipper()?.getBoundingClientRect();
		const start = Math.max(0, bounds?.left ?? 0);
		const end = Math.min(viewport, bounds?.right ?? viewport);
		width = Math.max(0, Math.min(panelWidth, end - start - 2 * GUTTER));
		const wanted = align === 'end' ? box.width - width : 0;
		const least = start + GUTTER - box.left;
		const most = end - GUTTER - width - box.left;
		left = Math.max(least, Math.min(wanted, most));
	}

	function toggle(): void {
		if (!open) {
			place();
			onopen?.();
		}
		setOpen(!open);
	}

	// The panel takes focus when it opens, on its first control.
	function focusFirst(panel: HTMLElement): void {
		const first = panel.querySelector<HTMLElement>(
			'button, input, select, textarea, [href], [tabindex]:not([tabindex="-1"])'
		);
		(first ?? panel).focus();
	}

	// Tabbing out of the button and panel closes it. A click elsewhere is
	// the pointer handler's; focus that lands nowhere (a click on the
	// panel's text) keeps it open.
	function leave(event: FocusEvent): void {
		const next = event.relatedTarget;
		if (next instanceof Node && root && !root.contains(next)) setOpen(false);
	}

	$effect(() => {
		if (!open || !root) return;
		// The count's badge resizes the button and a scrollbar narrows the page
		// column, neither with a window resize; line up again on either.
		const observer = new ResizeObserver(place);
		observer.observe(root);
		const clip = clipper();
		if (clip) observer.observe(clip);
		const away = (event: PointerEvent) => {
			if (root && !root.contains(event.target as Node)) setOpen(false);
		};
		const escape = (event: KeyboardEvent) => {
			if (event.key !== 'Escape') return;
			event.preventDefault();
			event.stopPropagation();
			close();
		};
		document.addEventListener('pointerdown', away);
		document.addEventListener('keydown', escape, true);
		window.addEventListener('resize', place);
		return () => {
			observer.disconnect();
			document.removeEventListener('pointerdown', away);
			document.removeEventListener('keydown', escape, true);
			window.removeEventListener('resize', place);
		};
	});
</script>

<div class="relative {className}" bind:this={root} onfocusout={leave}>
	{#if trigger}
		{@render trigger({ open, panelId, onclick: toggle })}
	{:else if look === 'icon'}
		<Button
			variant={variant ?? (filled ? 'primary' : 'ghost')}
			{icon}
			pill
			class="[&>svg]:size-5 {tag ? '' : 'btn-circle'} {buttonClass}"
			aria-label={label}
			title={label}
			aria-expanded={open}
			aria-haspopup="dialog"
			aria-controls={open ? panelId : undefined}
			onclick={toggle}
		>
			{#if tag}<span class="font-mono text-xs font-bold">{@render tag()}</span>{/if}
		</Button>
	{:else}
		<Button
			variant={variant ?? (filled ? 'primary' : 'outline')}
			{size}
			{icon}
			class="{caret ? 'w-full justify-start' : ''} {buttonClass}"
			aria-expanded={open}
			aria-haspopup="dialog"
			aria-controls={open ? panelId : undefined}
			onclick={toggle}
		>
			{#if labelClass}<span class={labelClass}>{label}</span>{:else}{label}{/if}{#if count > 0}<span
					class="badge badge-sm ml-1"
				>
					{count}
				</span>{/if}{#if caret}<ChevronDown class="ml-auto size-4" aria-hidden="true" />{/if}
		</Button>
	{/if}
	{#if open}
		<div
			id={panelId}
			class="absolute z-40 shadow-xl {barePanel
				? ''
				: 'rounded-box border border-edge bg-base-200'} {padding === 'none' || barePanel
				? 'overflow-hidden p-0'
				: 'space-y-4 p-4'} {side === 'above' ? 'bottom-full mb-2' : 'top-full mt-2'}"
			style:left="{left}px"
			style:width="{width}px"
			role="dialog"
			aria-label={title}
			tabindex="-1"
			use:focusFirst
		>
			{@render children(close)}
		</div>
	{/if}
</div>
