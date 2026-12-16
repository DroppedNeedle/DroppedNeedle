<!--
	The Settings pages. Above them, at every width, "Search settings": what
	is typed shows as results in the pane, Enter opens the first and Escape
	clears it. On a desktop: every group at once under its mono label, each
	page a line, the current one an acid pill. On a phone: the same groups
	as a list, each page with its one line, in rows a finger can hit. A page
	that needs the person says how many things wait there; About says when an
	update is out.
-->
<script lang="ts">
	import { ChevronRight, CircleArrowUp, Search } from 'lucide-svelte';
	import Input from '$lib/ui/Input.svelte';
	import {
		SETTINGS_GROUPS,
		SETTINGS_PAGES,
		type SettingsGroupId,
		type SettingsPageId
	} from '../state/settingsPages';
	import { SETTINGS_PAGE_CODE } from './settingsTabs';

	interface Props {
		/** The pages this person may open, in rail order. */
		pages: SettingsPageId[];
		active: SettingsPageId;
		onselect: (id: SettingsPageId) => void;
		/** How many things on the page wait on the person. */
		todo: (id: SettingsPageId) => number;
		updateAvailable: boolean;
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
		pages,
		active,
		onselect,
		todo,
		updateAvailable,
		list,
		query = $bindable(),
		matches,
		onfirst
	}: Props = $props();

	// The count is read out once typing pauses, not on every key.
	let announced = $state('');
	let announceTimer: ReturnType<typeof setTimeout> | undefined;

	const groups = $derived(
		(Object.keys(SETTINGS_GROUPS) as SettingsGroupId[])
			.map((id) => ({ id, pages: pages.filter((page) => SETTINGS_PAGES[page].group === id) }))
			.filter((group) => group.pages.length > 0)
	);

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

{#snippet marks(id: SettingsPageId)}
	{@const waiting = todo(id)}
	{#if waiting > 0}<span class="dn-rail__todo">{waiting} to do</span>{/if}
	{#if id === 'about' && updateAvailable}
		<span class="dn-rail__update">
			<CircleArrowUp class="size-3" aria-hidden="true" />
			Update
		</span>
	{/if}
{/snippet}

{#if list}
	<nav class="dn-list flex lg:hidden" aria-label="Settings pages">
		{#each groups as group (group.id)}
			<section aria-labelledby="settings-list-{group.id}">
				<h2 class="dn-rail__label" id="settings-list-{group.id}">{SETTINGS_GROUPS[group.id]}</h2>
				<ul class="dn-list__group">
					{#each group.pages as id (id)}
						<li>
							<button type="button" class="dn-list__item" onclick={() => onselect(id)}>
								<span class="dn-list__text">
									<span class="dn-list__name">{SETTINGS_PAGES[id].label}</span>
									<span class="dn-list__line">{SETTINGS_PAGE_CODE[id].line}</span>
								</span>
								{@render marks(id)}
								<ChevronRight class="dn-list__chevron" aria-hidden="true" />
							</button>
						</li>
					{/each}
				</ul>
			</section>
		{/each}
	</nav>
{/if}

<nav class="dn-rail hidden lg:flex" aria-label="Settings pages">
	{#each groups as group (group.id)}
		<section class="dn-rail__group" aria-labelledby="settings-rail-{group.id}">
			<h2 class="dn-rail__label" id="settings-rail-{group.id}">{SETTINGS_GROUPS[group.id]}</h2>
			<ul class="dn-rail__list">
				{#each group.pages as id (id)}
					{@const isActive = active === id}
					<li>
						<button
							type="button"
							class="dn-rail__item"
							class:is-active={isActive}
							aria-current={isActive ? 'page' : undefined}
							onclick={() => onselect(id)}
						>
							<span class="min-w-0 truncate">{SETTINGS_PAGES[id].label}</span>
							{@render marks(id)}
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
	.dn-list__item .dn-rail__todo,
	.dn-list__item .dn-rail__update {
		margin-left: 0;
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

	.dn-rail__todo {
		flex: none;
		margin-left: auto;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 600;
		white-space: nowrap;
		color: var(--color-warning);
	}
	.dn-rail__item.is-active .dn-rail__todo {
		color: inherit;
	}

	.dn-rail__update {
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
