<!--
	The pages of an area, Settings' or Profile's. Above them, at every width,
	"Search settings": what is typed shows as results in the pane, Enter
	opens the first and Escape clears it. On a desktop: every group at once
	under its mono label, each page a line, the current one an acid pill. On
	a phone: the same groups as a list, each page with its one line, in rows
	a finger can hit. `marks` draws what a page says beside its name, such as
	how many things wait there.
-->
<script lang="ts" module>
	import type { RowIcon } from './blockSearch';

	export interface MenuPage {
		id: string;
		label: string;
		/** What the page is for, in the phone's list. */
		line: string;
		icon?: RowIcon;
	}

	export interface MenuGroup {
		id: string;
		/** Its mono label; a menu of one group needs none. */
		label?: string;
		pages: MenuPage[];
	}
</script>

<script lang="ts">
	import type { Snippet } from 'svelte';
	import { ChevronRight, Search } from 'lucide-svelte';
	import Input from '$lib/ui/Input.svelte';

	interface Props {
		/** The pages this person may open, in menu order. */
		groups: MenuGroup[];
		/** The page open now, if any. */
		active: string | null;
		onselect: (id: string) => void;
		/** The menu's name: "Settings pages", "Profile sections". */
		label: string;
		/** What a page says beside its name. */
		marks?: Snippet<[string]>;
		/** Show the phone's list of pages (not while search results show). */
		list: boolean;
		/** What is typed in "Search settings". */
		query: string;
		/** How many settings match it, for the screen reader's count. */
		matches: number;
		/** Enter in the search box: open the first match. */
		onfirst: () => void;
	}

	let {
		groups,
		active,
		onselect,
		label,
		marks,
		list,
		query = $bindable(),
		matches,
		onfirst
	}: Props = $props();

	// The count is read out once typing pauses, not on every key.
	let announced = $state('');
	let announceTimer: ReturnType<typeof setTimeout> | undefined;

	function announce() {
		clearTimeout(announceTimer);
		announceTimer = setTimeout(() => {
			announced = query.trim() ? `${matches} ${matches === 1 ? 'match' : 'matches'}` : '';
		}, 700);
	}

	function keydown(event: KeyboardEvent) {
		if (event.key === 'Escape' && query) {
			event.preventDefault();
			query = '';
			announce();
		} else if (event.key === 'Enter') {
			event.preventDefault();
			onfirst();
		}
	}
</script>

<div class="dn-rail-find" role="search">
	<Input
		type="search"
		icon={Search}
		label="Search settings"
		placeholder="Search settings"
		class="w-full"
		bind:value={query}
		oninput={announce}
		onkeydown={keydown}
	/>
	<p class="sr-only" role="status">{announced}</p>
</div>

{#if list}
	<nav class="dn-list flex lg:hidden" aria-label={label}>
		{#each groups as group (group.id)}
			<section aria-labelledby={group.label ? `settings-list-${group.id}` : undefined}>
				{#if group.label}
					<h2 class="dn-rail__label" id="settings-list-{group.id}">{group.label}</h2>
				{/if}
				<ul class="dn-list__group">
					{#each group.pages as page (page.id)}
						<li>
							<button type="button" class="dn-list__item" onclick={() => onselect(page.id)}>
								{#if page.icon}<page.icon class="dn-list__icon" aria-hidden="true" />{/if}
								<span class="dn-list__text">
									<span class="dn-list__name">{page.label}</span>
									<span class="dn-list__line">{page.line}</span>
								</span>
								{@render marks?.(page.id)}
								<ChevronRight class="dn-list__chevron" aria-hidden="true" />
							</button>
						</li>
					{/each}
				</ul>
			</section>
		{/each}
	</nav>
{/if}

<nav class="dn-rail hidden lg:flex" aria-label={label}>
	{#each groups as group (group.id)}
		<section
			class="dn-rail__group"
			aria-labelledby={group.label ? `settings-rail-${group.id}` : undefined}
		>
			{#if group.label}
				<h2 class="dn-rail__label" id="settings-rail-{group.id}">{group.label}</h2>
			{/if}
			<ul class="dn-rail__list">
				{#each group.pages as page (page.id)}
					{@const isActive = active === page.id}
					<li>
						<button
							type="button"
							class="dn-rail__item"
							class:is-active={isActive}
							aria-current={isActive ? 'page' : undefined}
							onclick={() => onselect(page.id)}
						>
							{#if page.icon}<page.icon class="dn-rail__icon" aria-hidden="true" />{/if}
							<span class="min-w-0 truncate">{page.label}</span>
							{@render marks?.(page.id)}
						</button>
					</li>
				{/each}
			</ul>
		</section>
	{/each}
</nav>

<style>
	.dn-rail-find {
		margin-bottom: 0.75rem;
	}

	.dn-list {
		flex-direction: column;
		gap: 1rem;
	}
	.dn-list__group {
		overflow: hidden;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-box);
		background-color: var(--color-base-200);
	}
	.dn-list__group > li + li {
		border-top: 1px solid var(--dn-line);
	}
	.dn-list__item {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		width: 100%;
		min-height: 3.25rem;
		padding: 0.5rem 0.875rem;
		text-align: left;
	}
	.dn-list__item:hover {
		background-color: var(--dn-selected);
	}
	.dn-list__item:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: -2px;
	}
	.dn-list__text {
		display: flex;
		flex: 1;
		flex-direction: column;
		min-width: 0;
	}
	.dn-list__name {
		font-size: 1rem;
		color: var(--color-base-content);
	}
	.dn-list__line {
		font-size: 0.8125rem;
		line-height: 1.4;
		color: var(--dn-muted);
	}
	.dn-list__item :global(.dn-list__chevron) {
		flex: none;
		width: 1.125rem;
		height: 1.125rem;
		margin-left: 0.25rem;
		color: var(--dn-muted);
	}
	.dn-list__item :global(.dn-rail__todo),
	.dn-list__item :global(.dn-rail__update) {
		margin-left: 0;
	}
	.dn-list__item :global(.dn-list__icon) {
		flex: none;
		width: 1.25rem;
		height: 1.25rem;
		margin-right: 0.375rem;
		color: var(--dn-title);
	}

	.dn-rail {
		flex-direction: column;
		gap: 0.75rem;
	}

	.dn-rail__label {
		margin-bottom: 0.1875rem;
		padding-inline: 0.75rem;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 600;
		line-height: 1.5;
		letter-spacing: 0.14em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}

	.dn-rail__list {
		display: flex;
		flex-direction: column;
		gap: 0.0625rem;
	}

	.dn-rail__item {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		width: 100%;
		min-height: 2rem;
		padding: 0.25rem 0.75rem;
		border: 1px solid transparent;
		border-radius: 0.5rem;
		font-size: 0.9375rem;
		color: var(--color-base-content);
		text-align: left;
		transition: background-color 120ms;
	}
	.dn-rail__item:hover {
		background-color: var(--dn-selected);
	}
	.dn-rail__item:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: 1px;
	}
	.dn-rail__item.is-active {
		border-color: var(--dn-action-edge);
		background-color: var(--dn-action);
		color: var(--dn-action-content);
		font-weight: 700;
	}

	.dn-rail__item :global(.dn-rail__icon) {
		flex: none;
		width: 1.125rem;
		height: 1.125rem;
		margin-right: 0.1875rem;
		color: var(--dn-muted);
	}
	.dn-rail__item.is-active :global(.dn-rail__icon) {
		color: inherit;
	}

	/* The marks a page passes in. */
	:global(.dn-rail__todo) {
		flex: none;
		margin-left: auto;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 600;
		white-space: nowrap;
		color: var(--color-warning);
	}
	.dn-rail__item.is-active :global(.dn-rail__todo) {
		color: inherit;
	}

	:global(.dn-rail__update) {
		display: inline-flex;
		flex: none;
		align-items: center;
		gap: 0.25rem;
		margin-left: auto;
		padding: 0.125rem 0.5rem;
		border: 1px solid currentColor;
		border-radius: 9999px;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 600;
		letter-spacing: 0.08em;
		text-transform: uppercase;
	}

	@media (forced-colors: active) {
		.dn-rail__item.is-active {
			outline: 2px solid Highlight;
		}
	}
</style>
