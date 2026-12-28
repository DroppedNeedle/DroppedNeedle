<!-- The phone's More sheet: the destinations from `navItems` the bottom bar has no room for. -->
<script lang="ts">
	import { page } from '$app/state';
	import Modal from '$lib/ui/Modal.svelte';
	import NavIcon from './NavIcon.svelte';
	import NavItemBadge from './NavItemBadge.svelte';
	import { canSee, navHref, navItems, type NavViewer } from './navItems';
	import { useServiceEntries } from './serviceEntries.svelte';

	interface Props {
		open: boolean;
		currentPath: string;
		viewer: NavViewer;
		updateAvailable: boolean;
		onshortcuts?: () => void;
	}

	let {
		open = $bindable(false),
		currentPath,
		viewer,
		updateAvailable,
		onshortcuts
	}: Props = $props();

	const services = useServiceEntries();

	const items = $derived(
		navItems.filter(
			(item) =>
				item.more && canSee(item, viewer) && (!item.service || services.hasEntry(item.service))
		)
	);
	const tab = $derived(page.url.searchParams.get('tab'));
</script>

<Modal bind:open title="More" size="sm" bottomSheet closeButton>
	<ul class="dn-more menu -mx-4 -mt-2 w-auto gap-0.5">
		{#each items as item (item.id)}
			{@const active = item.more?.active(currentPath, tab) ?? false}
			<li>
				<a
					href={navHref(item, updateAvailable)}
					class:menu-active={active}
					aria-current={active ? 'page' : undefined}
					aria-label={item.label}
					onclick={() => (open = false)}
				>
					<NavIcon {item}>
						{#if item.badge && item.more?.badge !== false}
							<NavItemBadge badge={item.badge} place="more" {updateAvailable} />
						{/if}
					</NavIcon>
					{item.label}
				</a>
			</li>
		{/each}
		{#if onshortcuts}
			<li class="dn-more__sep">
				<button
					type="button"
					class="dn-more__btn"
					onclick={() => {
						open = false;
						onshortcuts();
					}}
				>
					<kbd class="dn-more__kbd" aria-hidden="true">?</kbd>
					Keyboard shortcuts
				</button>
			</li>
		{/if}
	</ul>
</Modal>

<style>
	/* the rail's look: 44px rows, the current one on the action fill */
	.dn-more :global(li > a) {
		min-height: 2.75rem;
		border-radius: 0.5rem;
		font-weight: 600;
	}
	.dn-more :global(li > a.menu-active) {
		background-color: var(--dn-action);
		color: var(--dn-action-content);
		box-shadow: inset 0 0 0 1px var(--dn-action-edge);
	}
	.dn-more__sep {
		margin-top: 0.25rem;
		padding-top: 0.25rem;
		border-top: 1px solid var(--dn-line);
	}
	.dn-more__btn {
		min-height: 2.75rem;
		border-radius: 0.5rem;
		font-weight: 600;
	}
	.dn-more__kbd {
		display: inline-flex;
		align-items: center;
		justify-content: center;
		width: 1.25rem;
		height: 1.25rem;
		flex-shrink: 0;
		border: 1px solid var(--dn-edge);
		border-radius: 0.25rem;
		background: var(--color-base-200);
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		line-height: 1;
	}
</style>
