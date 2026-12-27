<script lang="ts">
	import type { LibraryManagementPlanItem } from '$lib/features/library-management/queries/types';
	import { isTagLayoutOnlyChange, managementPlanTitle } from './LibraryManagementDisplay';

	interface Props {
		albumTitle: string;
		items: LibraryManagementPlanItem[];
		artworkLabel: (item: LibraryManagementPlanItem) => string;
		onselecttrack: (item: LibraryManagementPlanItem) => void;
	}

	let { albumTitle, items, artworkLabel, onselecttrack }: Props = $props();

	let showAllTracks = $state(false);
	const visibleItems = $derived(showAllTracks ? items : items.slice(0, 4));

	function basenameOf(path: string | null | undefined): string {
		if (!path) return '';
		const idx = path.lastIndexOf('/');
		return idx >= 0 ? path.slice(idx + 1) : path;
	}

	function tagPills(
		item: LibraryManagementPlanItem
	): Array<{ label: string; kind: 'clear' | 'add' | 'set' }> {
		const raw = item.diff?.field_mutations;
		if (!Array.isArray(raw)) return [];
		return raw.slice(0, 4).map((entry) => {
			const rec = entry as { name?: string; operation?: string; before?: unknown };
			const rawName = String(rec.name ?? 'tag').replaceAll('_', ' ');
			const label = rawName.charAt(0).toUpperCase() + rawName.slice(1);
			const op = String(rec.operation ?? 'set');
			const kind =
				op === 'clear' || op === 'remove'
					? 'clear'
					: op === 'add' || rec.before === null || rec.before === undefined
						? 'add'
						: 'set';
			return { label, kind };
		});
	}
</script>

<div class="border-t border-line bg-base-200/30 px-4 py-3">
	<div class="overflow-x-auto rounded-box border border-line bg-base-100">
		<table class="w-full text-left text-xs" aria-label="{albumTitle} file changes">
			<thead class="border-b border-line font-mono text-[0.68rem] text-muted uppercase">
				<tr>
					<th class="px-3 py-2">Was</th>
					<th class="px-3 py-2">Now</th>
					<th class="px-3 py-2">Tags</th>
					<th class="px-3 py-2">Art</th>
				</tr>
			</thead>
			<tbody class="divide-y divide-base-content/5">
				{#each visibleItems as item (item.ordinal)}
					{@const pills = tagPills(item)}
					{@const trackLabel = basenameOf(item.source_relative_path) || managementPlanTitle(item)}
					<tr
						class="cursor-pointer transition-colors hover:bg-base-200/50 focus-visible:outline-2 focus-visible:outline-focus"
						role="button"
						tabindex="0"
						aria-label="Inspect file changes for {trackLabel}"
						onclick={() => onselecttrack(item)}
						onkeydown={(event) => {
							if (event.key === 'Enter' || event.key === ' ') {
								event.preventDefault();
								onselecttrack(item);
							}
						}}
					>
						<td class="max-w-[14rem] truncate px-3 py-2 font-mono text-muted">
							{trackLabel}
						</td>
						<td class="max-w-[14rem] truncate px-3 py-2 font-mono text-title">
							{basenameOf(item.destination_relative_path) ||
								basenameOf(item.source_relative_path) ||
								'Unchanged'}
						</td>
						<td class="px-3 py-2">
							{#if pills.length > 0}
								<div class="flex flex-wrap gap-1">
									{#each pills as pill, idx (`${pill.label}-${idx}`)}
										<span
											class="rounded border px-1.5 py-0.5 font-mono text-[0.65rem] {pill.kind ===
											'clear'
												? 'border-warning/35 bg-warning/10 text-warning'
												: pill.kind === 'add'
													? 'border-success/35 bg-success/10 text-success'
													: 'border-info/35 bg-info/10 text-info'}"
										>
											{pill.kind === 'clear' ? '-' : pill.kind === 'add' ? '+' : '~'}{pill.label}
										</span>
									{/each}
								</div>
							{:else}
								<span class="text-muted">{isTagLayoutOnlyChange(item) ? 'Layout' : '-'}</span>
							{/if}
						</td>
						<td class="whitespace-nowrap px-3 py-2 text-muted">
							{artworkLabel(item)}
						</td>
					</tr>
				{/each}
			</tbody>
		</table>
	</div>
	<div class="mt-2 flex flex-wrap items-center justify-between gap-2 text-xs text-muted">
		<div>
			{#if items.length > 4}
				<button
					type="button"
					class="font-medium text-primary hover:underline"
					aria-expanded={showAllTracks}
					onclick={() => (showAllTracks = !showAllTracks)}
				>
					{showAllTracks
						? 'Show fewer tracks'
						: `Showing 4 of ${items.length} tracks (Show all ${items.length})`}
				</button>
			{:else}
				<span>{items.length} {items.length === 1 ? 'track' : 'tracks'}</span>
			{/if}
		</div>
		<span>Select a track to see every change</span>
	</div>
</div>
