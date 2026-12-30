<!--
	A row of tabs and the panel they show. The tabs are one tab stop: arrow
	keys, Home and End move between them and show the one reached. Each tab
	may carry an icon before its label, coloured while selected, and a quiet
	count. The panel is named by its tab, so the content passed in reads as
	that tab's. `aside` sits in the row beside the tabs (a list's search and
	sort, which belong to every tab). The `caps` look is a strip of mono
	capitals, the current tab underlined in the title colour (a drawer's
	tabs). The `folder` look is a row of paper divider tabs standing up from
	a paper panel, the current one taller and joined to it, the others
	stepping down (a file's sections, each a taste); `tab` then draws what a
	tab holds in place of its label. `scroll` keeps the tabs on one line
	that scrolls sideways when it is wider than the screen, rather than
	wrapping. `placement="bottom"` renders the panel above the tablist while
	keeping natural ARIA roving and Tab order.
-->
<script lang="ts" module>
	import type { KitIcon } from './Button.svelte';

	export interface TabItem<V extends string = string> {
		id: V;
		label: string;
		/** A lucide icon before the label. */
		icon?: KitIcon;
		/** A quiet count after the label; nothing when absent. */
		count?: number | null;
	}
</script>

<script lang="ts" generics="T extends string">
	import type { Snippet } from 'svelte';

	interface Props {
		tabs: TabItem<T>[];
		selected: T;
		onselect: (id: T) => void;
		/** Names the row for screen readers. */
		label: string;
		/** Keeps the ids of two rows on one page apart. */
		idPrefix: string;
		look?: 'box' | 'border' | 'caps' | 'folder';
		class?: string;
		/** Layout only, for the panel: a drawer's panel fills and scrolls. */
		panelClass?: string;
		aside?: Snippet;
		/** What a tab holds in place of its label: the tab, and whether it is current. */
		tab?: Snippet<[TabItem<T>, boolean]>;
		/** One line of tabs that scrolls sideways instead of wrapping. */
		scroll?: boolean;
		/** Renders the tablist above (`top`, default) or below (`bottom`) the panel. */
		placement?: 'top' | 'bottom';
		children: Snippet;
	}

	let {
		tabs,
		selected,
		onselect,
		label,
		idPrefix,
		look = 'box',
		class: className = '',
		panelClass = '',
		aside,
		tab: tabContent,
		scroll = false,
		placement = 'top',
		children
	}: Props = $props();

	const tabId = (id: string) => `${idPrefix}-tab-${id}`;
	const panelId = $derived(`${idPrefix}-panel`);
	const looks = {
		box: 'tabs tabs-box',
		border: 'tabs tabs-border',
		caps: 'dn-tabs-caps',
		folder: 'dn-tabs-folder scrollbar-hide'
	};
	const tabLooks = { box: 'tab', border: 'tab', caps: 'dn-tab-caps', folder: 'dn-tab-folder' };
	let row = $state<HTMLDivElement | null>(null);
	let fadeLeft = $state(false);
	let fadeRight = $state(false);

	function updateEdgeFade(): void {
		if (!scroll || !row) {
			fadeLeft = false;
			fadeRight = false;
			return;
		}
		const maxScroll = Math.max(0, row.scrollWidth - row.clientWidth);
		fadeLeft = row.scrollLeft > 2;
		fadeRight = maxScroll - row.scrollLeft > 2;
	}

	$effect(() => {
		// Track selected tab AND tab labels/counts so late-loading counts that
		// widen earlier tabs still keep the active tab 100% scrolled into view.
		const activeId = tabId(selected);
		const layoutKey = tabs.map((tab) => `${tab.id}:${tab.label}:${tab.count ?? ''}`).join('|');
		void layoutKey;
		if (!scroll || !row) {
			fadeLeft = false;
			fadeRight = false;
			return;
		}

		const container = row;
		const reveal = (): void => {
			const activeEl = container.querySelector<HTMLElement>(`#${CSS.escape(activeId)}`);
			if (!activeEl) {
				updateEdgeFade();
				return;
			}
			const maxScroll = Math.max(0, container.scrollWidth - container.clientWidth);
			if (maxScroll <= 0) {
				updateEdgeFade();
				return;
			}
			const containerRect = container.getBoundingClientRect();
			const tabRect = activeEl.getBoundingClientRect();
			const room = containerRect.width - tabRect.width;
			if (room <= 2) {
				if (Math.abs(tabRect.left - containerRect.left) > 1) {
					const delta = tabRect.left - containerRect.left;
					container.scrollLeft = Math.min(maxScroll, Math.max(0, container.scrollLeft + delta));
				}
				updateEdgeFade();
				return;
			}
			// Keep at least 48px of the neighbouring tab in view so mouse users can
			// step across a scrollbar-free row, shrinking when the active tab leaves less room.
			const gap = parseFloat(getComputedStyle(container).columnGap) || 0;
			const gutter = Math.min(48 + gap, Math.max(0, Math.floor(room / 2) - 1));
			if (tabRect.right > containerRect.right - gutter) {
				const delta = tabRect.right - containerRect.right + gutter;
				container.scrollLeft = Math.min(maxScroll, container.scrollLeft + delta);
			} else if (tabRect.left < containerRect.left + gutter) {
				const delta = containerRect.left + gutter - tabRect.left;
				container.scrollLeft = Math.max(0, container.scrollLeft - delta);
			}
			updateEdgeFade();
		};

		reveal();
		const observer =
			typeof ResizeObserver !== 'undefined' ? new ResizeObserver(updateEdgeFade) : null;
		observer?.observe(container);
		const frame =
			typeof requestAnimationFrame === 'function' ? requestAnimationFrame(reveal) : null;
		return () => {
			observer?.disconnect();
			if (frame !== null) cancelAnimationFrame(frame);
		};
	});

	function move(event: KeyboardEvent): void {
		const at = tabs.findIndex((tab) => tab.id === selected);
		const last = tabs.length - 1;
		const next =
			event.key === 'ArrowRight' || event.key === 'ArrowDown'
				? at >= last
					? 0
					: at + 1
				: event.key === 'ArrowLeft' || event.key === 'ArrowUp'
					? at <= 0
						? last
						: at - 1
					: event.key === 'Home'
						? 0
						: event.key === 'End'
							? last
							: null;
		if (next === null) return;
		event.preventDefault();
		const tab = tabs[next];
		if (!tab) return;
		onselect(tab.id);
		row?.querySelector<HTMLElement>(`#${CSS.escape(tabId(tab.id))}`)?.focus();
	}
</script>

{#snippet tablist()}
	<div
		bind:this={row}
		role="tablist"
		aria-label={label}
		tabindex="-1"
		class="{looks[look]} {!aside && className.includes('w-full') ? '' : 'w-fit'} max-w-full {scroll
			? 'dn-tabs-scroll flex-nowrap overflow-x-auto'
			: 'flex-wrap'} {aside ? '' : className}"
		class:dn-tabs-fade-left={fadeLeft}
		class:dn-tabs-fade-right={fadeRight}
		onscroll={scroll ? updateEdgeFade : undefined}
		onkeydown={move}
	>
		{#each tabs as tab, at (tab.id)}
			<button
				type="button"
				role="tab"
				id={tabId(tab.id)}
				class="{tabLooks[look]} gap-2 {tab.id === selected ? 'tab-active' : ''}"
				style:--tab-at={look === 'folder' ? at : undefined}
				aria-selected={tab.id === selected}
				aria-controls={panelId}
				tabindex={tab.id === selected ? 0 : -1}
				onclick={() => onselect(tab.id)}
			>
				{#if tabContent}{@render tabContent(tab, tab.id === selected)}{:else}{#if tab.icon}<tab.icon
							class="h-4 w-4"
							aria-hidden="true"
						/>{/if}{tab.label}{#if tab.count != null}&nbsp;<span
							class={[
								'font-mono text-xs tabular-nums',
								look !== 'folder' && !(look === 'box' && tab.id === selected) && 'text-muted'
							]}
						>
							{tab.count.toLocaleString()}
						</span>{/if}{/if}
			</button>
		{/each}
	</div>
{/snippet}

{#snippet tabRow()}
	{#if aside}
		<div class="flex flex-wrap items-center gap-3 {className}">
			{@render tablist()}
			{@render aside()}
		</div>
	{:else}
		{@render tablist()}
	{/if}
{/snippet}

{#snippet tabPanel()}
	<div
		role="tabpanel"
		id={panelId}
		aria-labelledby={tabId(selected)}
		tabindex="-1"
		class={[look === 'folder' ? 'dn-tabs-folder__panel' : '', panelClass]
			.filter(Boolean)
			.join(' ') || undefined}
	>
		{@render children()}
	</div>
{/snippet}

{#if placement === 'bottom'}
	{@render tabPanel()}
	{@render tabRow()}
{:else}
	{@render tabRow()}
	{@render tabPanel()}
{/if}

<style>
	.dn-tabs-scroll > [role='tab'] {
		flex-shrink: 0;
		white-space: nowrap;
	}
	.dn-tabs-scroll.dn-tabs-fade-right {
		mask-image: linear-gradient(to right, black calc(100% - 2rem), transparent);
		-webkit-mask-image: linear-gradient(to right, black calc(100% - 2rem), transparent);
	}
	.dn-tabs-scroll.dn-tabs-fade-left {
		mask-image: linear-gradient(to left, black calc(100% - 2rem), transparent);
		-webkit-mask-image: linear-gradient(to left, black calc(100% - 2rem), transparent);
	}
	.dn-tabs-scroll.dn-tabs-fade-left.dn-tabs-fade-right {
		mask-image: linear-gradient(
			to right,
			transparent,
			black 2rem,
			black calc(100% - 2rem),
			transparent
		);
		-webkit-mask-image: linear-gradient(
			to right,
			transparent,
			black 2rem,
			black calc(100% - 2rem),
			transparent
		);
	}
	.dn-tabs-caps {
		display: flex;
		gap: 1.375rem;
	}
	.dn-tab-caps {
		display: inline-flex;
		align-items: center;
		min-height: 3rem;
		border-block: 3px solid transparent;
		font-family: var(--font-mono);
		font-size: 0.8125rem;
		font-weight: 700;
		letter-spacing: 0.16em;
		text-transform: uppercase;
		color: var(--dn-muted);
		cursor: pointer;
		transition: color 150ms;
	}
	.dn-tab-caps:hover {
		color: var(--color-base-content);
	}
	.dn-tab-caps.tab-active {
		border-bottom-color: var(--dn-title);
		color: var(--color-base-content);
	}
	.dn-tab-caps:focus-visible {
		outline-offset: -2px;
	}
	.dn-tabs-folder {
		display: flex;
		gap: 0.375rem;
	}
	.dn-tab-folder {
		display: flex;
		flex-direction: column;
		align-items: stretch;
		gap: 0.4375rem;
		/* Keep rem inside min() so the CSS minifier does not rewrite * 0.25rem to invalid /4rem. */
		margin-top: calc(0.5rem + min(var(--tab-at, 0) * 0.25rem, 1rem));
		padding: 0.625rem 1rem;
		border-radius: 7px 7px 0 0;
		background-color: color-mix(in oklab, var(--dn-paper) 82%, var(--dn-paper-content));
		color: var(--dn-paper-content);
		text-align: left;
		cursor: pointer;
		transition: background-color 150ms;
	}
	.dn-tab-folder:hover {
		background-color: color-mix(in oklab, var(--dn-paper) 90%, var(--dn-paper-content));
	}
	.dn-tab-folder.tab-active {
		margin-top: 0;
		padding-top: 0.875rem;
		background-color: var(--dn-paper-white);
	}
	.dn-tab-folder:focus-visible {
		outline-offset: -3px;
	}
	.dn-tabs-folder__panel {
		border-radius: 0 7px 7px 7px;
		background-color: var(--dn-paper-white);
		color: var(--dn-paper-content);
		box-shadow: 0 6px 14px rgb(0 0 0 / 0.35);
	}
	:global(:is([data-theme='light'], [data-theme='midnight'])) .dn-tabs-folder {
		position: relative;
		z-index: 1;
		margin-bottom: -1px;
	}
	:global(:is([data-theme='light'], [data-theme='midnight'])) .dn-tabs-folder__panel {
		border: 1px solid var(--dn-paper-border);
		box-shadow: none;
	}
	:global(:is([data-theme='light'], [data-theme='midnight'])) .dn-tab-folder {
		border: 1px solid var(--dn-paper-border);
	}
	:global(:is([data-theme='light'], [data-theme='midnight'])) .dn-tab-folder.tab-active {
		border-bottom-color: var(--dn-paper-white);
	}
	@media (prefers-contrast: more), (forced-colors: active) {
		.dn-tabs-scroll.dn-tabs-fade-left,
		.dn-tabs-scroll.dn-tabs-fade-right {
			mask-image: none;
			-webkit-mask-image: none;
		}
	}
	@media (forced-colors: active) {
		.dn-tab-caps.tab-active {
			border-bottom-color: Highlight;
		}
		.dn-tab-folder,
		.dn-tabs-folder__panel {
			border: 1px solid CanvasText;
		}
		.dn-tab-folder.tab-active,
		:global(:is([data-theme='light'], [data-theme='midnight'])) .dn-tab-folder.tab-active {
			border-color: Highlight;
		}
	}
</style>
