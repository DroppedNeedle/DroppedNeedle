<!--
	What "Search settings" found, shown in place of the open page: a head with
	the count, then one link per setting with where it lives. Each is a real
	link, so it opens in a new tab too; a plain click is handed to `onopen`,
	which opens the page in place and lands on the block.
-->
<script lang="ts">
	import Card from '$lib/ui/Card.svelte';
	import { settingsHref, type SettingsBlockId } from '../state/settingsPages';
	import type { SettingsMatch } from './settingsSearch';
	import SettingsPaneHeader from './SettingsPaneHeader.svelte';

	interface Props {
		query: string;
		matches: SettingsMatch[];
		onopen: (block: SettingsBlockId) => void;
	}

	let { query, matches, onopen }: Props = $props();

	function open(event: MouseEvent, block: SettingsBlockId) {
		// a new tab or window keeps the browser's own handling
		if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) {
			return;
		}
		event.preventDefault();
		onopen(block);
	}
</script>

<section class="flex flex-col gap-4" aria-label="Search results">
	<SettingsPaneHeader
		title="Search"
		description="{matches.length} {matches.length === 1 ? 'match' : 'matches'}"
	/>
	{#if matches.length > 0}
		<ul class="flex flex-col gap-2">
			{#each matches as match, index (index)}
				<li>
					<Card
						variant="bordered"
						padding="sm"
						href={settingsHref(match.block)}
						onclick={(event: MouseEvent) => open(event, match.block)}
					>
						<span class="dn-set-result">
							<span class="font-semibold">{match.label}</span>
							<span class="dn-set-result__where">{match.where}</span>
						</span>
					</Card>
				</li>
			{/each}
		</ul>
	{:else}
		<p class="text-sm text-muted">No setting matches "{query.trim()}".</p>
	{/if}
</section>

<style>
	.dn-set-result {
		display: flex;
		flex-wrap: wrap;
		align-items: baseline;
		gap: 0.125rem 0.75rem;
		min-height: 1.25rem;
	}
	.dn-set-result__where {
		font-family: var(--font-mono);
		font-size: 0.8125rem;
		color: var(--dn-muted);
	}
</style>
