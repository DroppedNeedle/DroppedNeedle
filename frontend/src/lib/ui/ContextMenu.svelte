<script lang="ts" module>
	let activeMenu: HTMLDetailsElement | null = null;

	function closeAllMenus() {
		if (activeMenu) {
			activeMenu.open = false;
			activeMenu = null;
		}
	}
</script>

<script lang="ts">
	import { ChevronDown, Ellipsis, EllipsisVertical } from 'lucide-svelte';
	import Button, { type KitIcon } from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import type { MenuPoint } from './menuTrigger';
	import { hasShortcutModifier } from '$lib/utils/keyboard';
	import { onDestroy, untrack, type Component, type SvelteComponent } from 'svelte';

	const MENU_WIDTH = 208;
	const ITEM_HEIGHT_EST = 40;
	const MENU_PADDING = 16;
	const VIEWPORT_MARGIN = 8;

	export interface MenuItem {
		label: string;
		// eslint-disable-next-line @typescript-eslint/no-explicit-any -- Svelte framework limitation: icon components have varying prop signatures
		icon: Component<Record<string, any>> | (new (...args: any[]) => SvelteComponent<any>);
		onclick: () => void;
		disabled?: boolean;
		className?: string;
		iconClass?: string;
	}

	interface Props {
		items: MenuItem[];
		position?: 'start' | 'end';
		size?: 'xs' | 'sm' | 'md';
		/** What the button is called; name the row when a list has many. */
		label?: string;
		/**
		 * `button` sits in a row of outlined buttons, at their height. `text`
		 * is a page header's outlined button with words, `textIcon` and a
		 * chevron ("Import"); `label` is then its words. `point` has no
		 * button: the menu is open while `at` is set, at that point (open it
		 * with `menuTrigger`).
		 */
		trigger?: 'icon' | 'button' | 'text' | 'point';
		/** Button surface for `trigger="icon"`: `ghost` (default) or solid `neutral` (for cover overlays). */
		triggerVariant?: 'ghost' | 'neutral';
		/** The icon before a `text` trigger's words. */
		textIcon?: KitIcon;
		/** Where a point menu opens; null is closed. */
		at?: MenuPoint | null;
		/** A point menu asks to close: a pick, Escape, a wheel or swipe, or a press outside it. */
		onclose?: () => void;
	}

	let {
		items,
		position = 'end',
		size = undefined,
		label = 'More actions',
		trigger = 'icon',
		triggerVariant = 'ghost',
		textIcon,
		at = null,
		onclose
	}: Props = $props();
	const uid = $props.id();
	const menuId = `${uid}-m`;
	let detailsEl = $state<HTMLDetailsElement | null>(null);
	let summaryEl = $state<HTMLElement | null>(null);
	let menuEl = $state<HTMLUListElement | null>(null);
	let isOpen = $state(false);
	let menuTop = $state(0);
	let menuLeft = $state(0);
	const pointMode = $derived(trigger === 'point');
	let returnFocus: HTMLElement | null = null;
	let openFocusIntent: 'first' | 'last' | 'container' = 'container';

	onDestroy(() => {
		if (detailsEl && activeMenu === detailsEl) activeMenu = null;
		returnFocus = null;
	});

	// Portal into an enclosing open <dialog> top layer (or document.body), then
	// move focus: keyboard/point open lands on the first or last enabled item;
	// pointer open lands on the menu container so Escape and Arrows work cleanly.
	function mountMenu(node: HTMLElement) {
		const el = detailsEl ?? summaryEl ?? returnFocus ?? node.parentElement;
		const active = document.activeElement;
		const modalHost =
			el?.closest('dialog[open]') ??
			(active instanceof Element ? active.closest('dialog[open]') : null);
		(modalHost ?? document.body).appendChild(node);

		if (pointMode) {
			if (active instanceof HTMLElement && !node.contains(active)) returnFocus = active;
			focusEdge('first', node);
		} else {
			const intent = openFocusIntent;
			openFocusIntent = 'container';
			if (intent === 'first' || intent === 'last') focusEdge(intent, node);
			else focusNoScroll(node);
		}

		return {
			destroy: () => node.remove()
		};
	}

	function computeMenuPosition() {
		const pt = pointMode && at ? { top: at.y, bottom: at.y, left: at.x, right: at.x } : null;
		const rect = pt ?? summaryEl?.getBoundingClientRect();
		if (!rect) return;
		const gap = pt ? 0 : 4;
		const h = items.length * ITEM_HEIGHT_EST + MENU_PADDING;
		const top = rect.bottom + gap;
		menuTop =
			top + h > window.innerHeight - VIEWPORT_MARGIN
				? Math.max(VIEWPORT_MARGIN, rect.top - h - gap)
				: top;
		menuLeft = Math.max(
			VIEWPORT_MARGIN,
			Math.min(
				pt || position === 'start' ? rect.left : rect.right - MENU_WIDTH,
				window.innerWidth - MENU_WIDTH - VIEWPORT_MARGIN
			)
		);
	}

	function enabledItems(node: HTMLElement | null = menuEl): HTMLElement[] {
		return node
			? Array.from(
					node.querySelectorAll<HTMLElement>(
						'[role="menuitem"]:not([disabled],[aria-disabled="true"])'
					)
				)
			: [];
	}

	const focusNoScroll = (el: HTMLElement) => el.focus({ preventScroll: true });

	function focusEdge(edge: 'first' | 'last', node: HTMLElement | null = menuEl) {
		if (!node) return;
		const list = enabledItems(node);
		focusNoScroll((edge === 'last' ? list.at(-1) : list[0]) ?? node);
	}

	function stopKey(e: KeyboardEvent) {
		e.preventDefault();
		e.stopPropagation();
	}

	function closeMenu(restoreFocus: boolean) {
		if (!isOpen && !detailsEl?.open) return;
		openFocusIntent = 'container';
		if (detailsEl) {
			if (activeMenu === detailsEl) activeMenu = null;
			detailsEl.open = false;
		}
		isOpen = false;
		if (pointMode) onclose?.();
		if (restoreFocus) {
			const target = pointMode ? returnFocus : summaryEl;
			if (pointMode) returnFocus = null;
			if (target && document.contains(target)) focusNoScroll(target);
		}
	}

	function onEscapeKey(e: KeyboardEvent) {
		if (e.key !== 'Escape') return;
		stopKey(e);
		closeMenu(true);
	}

	function handleItemClick(item: MenuItem) {
		if (item.disabled) return;
		closeMenu(true);
		item.onclick();
	}

	function handleSummaryKeydown(e: KeyboardEvent) {
		if (hasShortcutModifier(e)) return;
		if (e.key === 'Escape' && (isOpen || detailsEl?.open)) {
			stopKey(e);
			closeMenu(true);
		} else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
			stopKey(e);
			const edge = e.key === 'ArrowUp' ? 'last' : 'first';
			if (isOpen && menuEl) focusEdge(edge);
			else {
				openFocusIntent = edge;
				if (detailsEl) detailsEl.open = true;
			}
		} else if ((e.key === 'Enter' || e.key === ' ') && !detailsEl?.open) {
			openFocusIntent = 'first';
		}
	}

	function handleMenuKeydown(e: KeyboardEvent) {
		if (e.key === 'Escape' || (e.key === 'Tab' && !e.altKey && !e.ctrlKey && !e.metaKey)) {
			stopKey(e);
			closeMenu(true);
			return;
		}
		if (hasShortcutModifier(e)) return;
		if (e.key === 'Home' || e.key === 'End') {
			stopKey(e);
			focusEdge(e.key === 'End' ? 'last' : 'first');
		} else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
			stopKey(e);
			const list = enabledItems();
			if (list.length === 0) return;
			const idx = list.indexOf(document.activeElement as HTMLElement);
			const next =
				e.key === 'ArrowDown'
					? (idx + 1) % list.length
					: (idx < 0 ? list.length - 1 : idx - 1 + list.length) % list.length;
			focusNoScroll(list[next]);
		}
	}

	function handleClickOutside(e: MouseEvent) {
		const target = e.target as Node;
		if (detailsEl?.open && !detailsEl.contains(target) && !menuEl?.contains(target)) {
			closeMenu(false);
		}
	}

	// Where the button sat when the menu opened, so a scroll that leaves it in
	// place (another box scrolling, or the page holding its place while images
	// above it load) keeps the menu open.
	let openedAt: { top: number; left: number } | null = null;

	function handleScroll() {
		if (!detailsEl?.open || !summaryEl) return;
		const rect = summaryEl.getBoundingClientRect();
		const moved =
			!openedAt || Math.abs(rect.top - openedAt.top) > 2 || Math.abs(rect.left - openedAt.left) > 2;
		if (moved) closeMenu(false);
	}

	function handleToggle() {
		const nowOpen = detailsEl?.open ?? false;
		if (nowOpen) {
			if (activeMenu && activeMenu !== detailsEl) {
				activeMenu.open = false;
			}
			activeMenu = detailsEl;
			computeMenuPosition();
			const rect = summaryEl?.getBoundingClientRect();
			openedAt = rect ? { top: rect.top, left: rect.left } : null;
		} else if (activeMenu === detailsEl) {
			activeMenu = null;
		}
		isOpen = nowOpen;
	}

	$effect(() => {
		if (isOpen && !pointMode) {
			document.addEventListener('click', handleClickOutside);
			document.addEventListener('keydown', onEscapeKey, true);
			window.addEventListener('scroll', handleScroll, true);
			return () => {
				document.removeEventListener('click', handleClickOutside);
				document.removeEventListener('keydown', onEscapeKey, true);
				window.removeEventListener('scroll', handleScroll, true);
			};
		}
	});

	// A point has nothing to move with, so scrolling the page closes a point
	// menu. It listens for what a person does to scroll, not for scroll
	// events, which also come from boxes that scroll by themselves.
	$effect(() => {
		if (!pointMode || !at) {
			returnFocus = null;
			return;
		}
		closeAllMenus();
		// the position reads what it writes; only a new point moves it
		untrack(() => {
			computeMenuPosition();
			isOpen = true;
		});
		const close = () => closeMenu(false);
		const outside = (e: Event) => !menuEl?.contains(e.target as Node);
		const onOutside = (e: Event) => {
			if (outside(e)) close();
		};
		// the finger of the long press that opened it may still be down
		let freshTouch = false;
		const touchStart = () => (freshTouch = true);
		const touchMove = (e: TouchEvent) => {
			if (freshTouch && outside(e)) close();
		};
		const passive = { capture: true, passive: true };
		const listeners: Array<
			[EventTarget, string, EventListener, (boolean | AddEventListenerOptions)?]
		> = [
			[document, 'pointerdown', onOutside, true],
			[document, 'keydown', onEscapeKey as EventListener, true],
			[window, 'wheel', onOutside, passive],
			[window, 'touchstart', touchStart, passive],
			[window, 'touchmove', touchMove as EventListener, passive],
			[window, 'resize', close]
		];
		for (const [el, ev, fn, opt] of listeners) el.addEventListener(ev, fn, opt);
		return () => {
			isOpen = false;
			for (const [el, ev, fn, opt] of listeners) el.removeEventListener(ev, fn, opt);
		};
	});

	const stopClick = (e: MouseEvent) => e.stopPropagation();
</script>

{#if !pointMode}
	<details
		bind:this={detailsEl}
		class="dropdown {position === 'start' ? 'dropdown-start' : 'dropdown-end'}"
		ontoggle={handleToggle}
	>
		{#if trigger === 'text'}
			<Button
				id={uid}
				as="summary"
				bind:ref={summaryEl}
				variant="outline"
				size="display"
				icon={textIcon}
				aria-haspopup="menu"
				aria-expanded={isOpen}
				aria-controls={isOpen ? menuId : undefined}
				onclick={stopClick}
				onkeydown={handleSummaryKeydown}
			>
				{label}
				<ChevronDown class="size-4" aria-hidden="true" />
			</Button>
		{:else}
			<IconButton
				id={uid}
				as="summary"
				bind:ref={summaryEl}
				variant={trigger === 'button' ? 'outline' : triggerVariant}
				shape={trigger === 'button' ? 'square' : 'circle'}
				size={trigger === 'button' ? (size ?? 'md') : size === 'xs' ? 'xs' : 'sm'}
				icon={trigger === 'button' ? Ellipsis : EllipsisVertical}
				{label}
				aria-haspopup="menu"
				aria-expanded={isOpen}
				aria-controls={isOpen ? menuId : undefined}
				onclick={stopClick}
				onkeydown={handleSummaryKeydown}
			/>
		{/if}
	</details>
{/if}

{#if isOpen}
	<ul
		id={menuId}
		bind:this={menuEl}
		use:mountMenu
		class="menu w-52 rounded-box border border-edge bg-base-200 p-2 shadow-lg focus:outline-none"
		style:position="fixed"
		style:top="{menuTop}px"
		style:left="{menuLeft}px"
		style:z-index="9999"
		role="menu"
		aria-label={pointMode ? label : undefined}
		aria-labelledby={pointMode ? undefined : uid}
		tabindex="-1"
		onclick={stopClick}
		oncontextmenu={(e: MouseEvent) => e.preventDefault()}
		onkeydown={handleMenuKeydown}
	>
		{#each items as item, i (`item-${i}`)}
			<li role="none">
				<button
					type="button"
					role="menuitem"
					tabindex="-1"
					class="{item.disabled ? 'opacity-50 cursor-not-allowed' : ''} {item.className ?? ''}"
					disabled={item.disabled}
					aria-disabled={item.disabled ? 'true' : undefined}
					onclick={(e: MouseEvent) => {
						e.stopPropagation();
						handleItemClick(item);
					}}
				>
					<item.icon class="h-4 w-4 {item.iconClass ?? ''}" aria-hidden="true" />
					{item.label}
				</button>
			</li>
		{/each}
	</ul>
{/if}
