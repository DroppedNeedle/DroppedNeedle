<!--
	The Settings pages. Above them, at every width, "Search settings": what
	is typed shows as results in the pane, Enter opens the first and Escape
	clears it. On a desktop: every group at once under its mono label, each
	page a line, the current one an acid pill. A page that needs the person
	says how many things wait there; About says when an update is out. Below
	that width: one dropdown that lists every page.
-->
<script lang="ts">
	import { CircleArrowUp, Search, Settings } from 'lucide-svelte';
	import Input from '$lib/ui/Input.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import {
		SETTINGS_GROUPS,
		SETTINGS_PAGES,
		type SettingsGroupId,
		type SettingsPageId
	} from '../state/settingsPages';

	interface Props {
		/** The pages this person may open, in rail order. */
		pages: SettingsPageId[];
		active: SettingsPageId;
		onselect: (id: SettingsPageId) => void;
		/** How many things on the page wait on the person. */
		todo: (id: SettingsPageId) => number;
		updateAvailable: boolean;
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
		query = $bindable(),
		matches,
		onfirst
	}: Props = $props();

	// Bumped when a pick is refused (unsaved changes kept), so the dropdown shows the current page again.
	let pickKey = $state(0);
	// The count is read out once typing pauses, not on every key.
	let announced = $state('');
	let announceTimer: ReturnType<typeof setTimeout> | undefined;

	const groups = $derived(
		(Object.keys(SETTINGS_GROUPS) as SettingsGroupId[])
			.map((id) => ({ id, pages: pages.filter((page) => SETTINGS_PAGES[page].group === id) }))
			.filter((group) => group.pages.length > 0)
	);

	function pick(id: SettingsPageId) {
		onselect(id);
		if (id !== active) pickKey += 1;
	}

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

	const pickerOptions = $derived(
		groups.flatMap((group) =>
			group.pages.map((id) => ({
				value: id,
				label: SETTINGS_PAGES[id].label,
				group: SETTINGS_GROUPS[group.id]
			}))
		)
	);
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

<div class="dn-rail-pick lg:hidden">
	<Settings class="dn-rail-pick__icon size-4" aria-hidden="true" />
	{#key pickKey}
		<SelectField
			label="Settings page"
			bare
			class="dn-rail-pick__select"
			bind:value={() => active, (next) => pick(next as SettingsPageId)}
			options={pickerOptions}
		/>
	{/key}
</div>

<nav class="dn-rail hidden lg:flex" aria-label="Settings pages">
	{#each groups as group (group.id)}
		<section class="dn-rail__group" aria-labelledby="settings-rail-{group.id}">
			<h2 class="dn-rail__label" id="settings-rail-{group.id}">{SETTINGS_GROUPS[group.id]}</h2>
			<ul class="dn-rail__list">
				{#each group.pages as id (id)}
					{@const isActive = active === id}
					{@const waiting = todo(id)}
					<li>
						<button
							type="button"
							class="dn-rail__item"
							class:is-active={isActive}
							aria-current={isActive ? 'page' : undefined}
							onclick={() => pick(id)}
						>
							<span class="min-w-0 truncate">{SETTINGS_PAGES[id].label}</span>
							{#if waiting > 0}
								<span class="dn-rail__todo">{waiting} to do</span>
							{/if}
							{#if id === 'about' && updateAvailable}
								<span class="dn-rail__update">
									<CircleArrowUp class="size-3" aria-hidden="true" />
									Update
								</span>
							{/if}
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

	.dn-rail-pick {
		position: relative;
	}
	.dn-rail-pick :global(.dn-rail-pick__icon) {
		position: absolute;
		top: 50%;
		left: 0.875rem;
		z-index: 1;
		translate: 0 -50%;
		color: var(--dn-title);
		pointer-events: none;
	}
	.dn-rail-pick :global(.dn-rail-pick__select) {
		width: 100%;
		padding-left: 2.5rem;
		font-weight: 600;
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
