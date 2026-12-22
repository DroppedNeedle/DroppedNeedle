<!--
	Modal listing curated, editable genre starter packs from the server.
	Applying a pack edits the draft only; saving still goes through SaveBar.
-->
<script lang="ts">
	import { Sparkles } from 'lucide-svelte';

	import { getLibraryManagementGenreStartersQuery } from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import type { GenreStarterPack } from '$lib/features/library-management/queries/types';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';

	interface Props {
		open: boolean;
		onapply: (pack: GenreStarterPack, mode: 'replace' | 'merge') => void;
	}

	let { open = $bindable(false), onapply }: Props = $props();

	const startersQuery = getLibraryManagementGenreStartersQuery(
		() => authStore.user?.id,
		() => open && authStore.isAdmin
	);

	function casingLabel(casing: GenreStarterPack['casing']): string {
		switch (casing) {
			case 'title_case':
				return 'Title Case';
			case 'preserve_input':
				return 'As typed';
			default:
				return 'MusicBrainz';
		}
	}

	function choose(pack: GenreStarterPack, mode: 'replace' | 'merge'): void {
		onapply(pack, mode);
		open = false;
	}
</script>

<Modal
	bind:open
	size="lg"
	title="Starter packs"
	description="Load a curated starting point into your draft rules, then tailor it to your library."
	icon={Sparkles}
	iconTone="action"
	focusTitle
>
	<div class="space-y-3">
		<QueryBoundary query={startersQuery} what="genre starter packs">
			{#snippet loading()}
				<div class="space-y-3">
					<div class="skeleton h-32 rounded-box"></div>
					<div class="skeleton h-32 rounded-box"></div>
				</div>
			{/snippet}
			{#snippet children(data)}
				{#each data.packs as pack (pack.id)}
					<Card variant="bordered" padding="md">
						<div class="space-y-2.5">
							<div class="flex flex-wrap items-start justify-between gap-2">
								<div class="min-w-0">
									<h3 class="text-sm font-semibold text-title">{pack.name}</h3>
									<p class="mt-0.5 text-xs text-muted">{pack.description}</p>
								</div>
								<div class="flex flex-wrap gap-1.5">
									<StatusChip tone="neutral" size="xs">{casingLabel(pack.casing)}</StatusChip>
									{#if pack.collapse_subgenres}
										<StatusChip tone="info" size="xs">Rollup on</StatusChip>
									{/if}
								</div>
							</div>

							<p class="font-mono text-xs text-muted tabular-nums">
								{pack.aliases.length} mappings<span aria-hidden="true">&nbsp;·&nbsp;</span>{pack
									.denylist.length} blocked<span aria-hidden="true">&nbsp;·&nbsp;</span>max {pack.maximum_count}
							</p>

							{#if pack.aliases.length > 0}
								<div class="flex flex-wrap gap-1.5">
									{#each pack.aliases.slice(0, 4) as rule (rule.source)}
										{@const targets =
											rule.targets && rule.targets.length > 0 ? rule.targets : [rule.target]}
										<StatusChip tone="neutral" size="xs">
											{rule.source} -&gt; {targets.join(', ')}
										</StatusChip>
									{/each}
								</div>
							{/if}

							<div class="flex flex-wrap items-center justify-end gap-2 pt-1">
								<Button variant="outline" size="xs" onclick={() => choose(pack, 'merge')}>
									Merge into rules
								</Button>
								<Button variant="neutral" size="xs" onclick={() => choose(pack, 'replace')}>
									Apply (replace)
								</Button>
							</div>
						</div>
					</Card>
				{/each}
			{/snippet}
		</QueryBoundary>
	</div>

	{#snippet actions()}
		<Button variant="ghost" size="sm" onclick={() => (open = false)}>Close</Button>
	{/snippet}
</Modal>
