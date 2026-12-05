<!--
	Quick links: the pages the person opens most, as tiles with an icon and
	a label, every one they picked. Rows says how many rows to spread them
	over, up to three tiles across in the medium look, four in the wide and
	six in the full; the narrow look is a list. A link the viewer may not
	open is left out.
-->
<script lang="ts">
	import SectionHead from '$lib/ui/SectionHead.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import type { BoardLook } from '$lib/ui/board/layout';
	import { shortcutFor, type Shortcut } from '../../state/shortcuts';
	import { customTitle } from '../../state/widgets';
	import type { CustomWidgetProps } from './types';

	let { config, look, rows }: CustomWidgetProps<'shortcuts'> = $props();

	// the most tiles a row holds and still reads
	const MOST: Record<BoardLook, number> = { narrow: 1, medium: 3, wide: 4, full: 6 };
	const links = $derived(
		config.targets.flatMap((target): Shortcut[] => {
			const link = shortcutFor(target, {
				isAdmin: authStore.isAdmin,
				isCurator: authStore.isTrusted
			});
			return link ? [link] : [];
		})
	);
	// Every link the person picked shows: rows says how many rows to spread
	// them over, and a row too full for its width runs on to the next.
	const across = $derived(
		Math.min(MOST[look], Math.max(1, Math.ceil(links.length / Math.max(rows, 1))))
	);
</script>

<section>
	<SectionHead title={customTitle(config)} />
	{#if links.length === 0}
		<p class="text-sm text-muted">None of these links are for you.</p>
	{:else}
		<ul class="dn-links" style:--dn-across={across}>
			{#each links as link (link.target)}
				{@const Icon = link.icon}
				<li>
					<a class="dn-links__tile" href={withBasePath(link.href)}>
						<Icon class="size-5 shrink-0" aria-hidden="true" />
						<span class="min-w-0 truncate">{link.label}</span>
					</a>
				</li>
			{/each}
		</ul>
	{/if}
</section>

<style>
	.dn-links {
		display: grid;
		grid-template-columns: repeat(var(--dn-across, 2), minmax(0, 1fr));
		gap: 0.5rem;
	}
	.dn-links__tile {
		display: flex;
		align-items: center;
		gap: 0.625rem;
		min-height: 2.75rem;
		padding: 0.5rem 0.875rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-field);
		background: var(--color-base-200);
		font-size: 0.9375rem;
		font-weight: 600;
		transition:
			border-color 150ms,
			background-color 150ms;
	}
	.dn-links__tile:hover {
		border-color: var(--dn-action-edge);
		background: var(--color-neutral);
	}
	.dn-links__tile :global(svg) {
		color: var(--color-primary);
	}
</style>
