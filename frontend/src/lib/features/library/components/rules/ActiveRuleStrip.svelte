<script lang="ts">
	import ArtistImage from '$lib/media/ArtistImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import NameTag from '$lib/ui/NameTag.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { formatRule } from '$lib/features/library/state/rules/summary';
	import type { ArtistOption, TrackRuleGroup } from '$lib/features/library/state/rules/types';

	interface Props {
		group: TrackRuleGroup;
		artistCache?: Readonly<Record<string, ArtistOption>>;
		onedit: () => void;
		onremove: (index: number) => void;
		onclear: () => void;
		onSaveSmartPlaylist?: () => void;
	}

	let { group, artistCache = {}, onedit, onremove, onclear, onSaveSmartPlaylist }: Props = $props();

	const artistNames = $derived.by(() => {
		const out: Record<string, string> = {};
		for (const [id, artist] of Object.entries(artistCache)) {
			out[id] = artist.name;
		}
		return out;
	});
</script>

<div
	class="mb-4 flex flex-col gap-2.5 rounded-box border border-line bg-base-200 px-3 py-2 sm:flex-row sm:flex-wrap sm:items-center sm:justify-between"
	aria-label="Active smart filters"
>
	<div class="flex min-w-0 flex-wrap items-center gap-2">
		<StatusChip tone="neutral" size="sm">
			{group.match === 'any' ? 'Match any' : 'Match all'}
		</StatusChip>
		{#each group.rules as rule, index (`${rule.field}-${index}`)}
			{@const label = formatRule(rule, artistNames)}
			{#if rule.field === 'artist'}
				{@const artist = artistCache[rule.artist_id]}
				<NameTag surface="base" name={label} onremove={() => onremove(index)}>
					{#snippet picture()}
						<ArtistImage
							mbid={artist?.artist_mbid ?? ''}
							localId={artist?.id ?? rule.artist_id}
							artMissing={artist?.art_missing ?? true}
							alt={artist?.name ?? rule.artist_id}
							size="xs"
							className="h-7 w-7"
						/>
					{/snippet}
				</NameTag>
			{:else}
				<NameTag surface="base" name={label} onremove={() => onremove(index)} />
			{/if}
		{/each}
	</div>

	<div
		class="flex shrink-0 flex-wrap items-center gap-2 border-t border-line pt-2 sm:border-t-0 sm:pt-0"
	>
		<Button variant="outline" size="sm" onclick={onedit}>Edit</Button>
		{#if onSaveSmartPlaylist}
			<Button variant="outline" size="sm" onclick={onSaveSmartPlaylist}>
				Save as smart playlist
			</Button>
		{/if}
		<Button variant="ghost" size="sm" onclick={onclear}>Clear</Button>
	</div>
</div>
