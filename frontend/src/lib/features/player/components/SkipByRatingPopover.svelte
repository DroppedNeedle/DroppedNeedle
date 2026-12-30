<!--
	Skip-by-rating floor control shared by the desktop player bar and the
	mobile Now Playing sheet.
-->
<script lang="ts">
	import { ListFilter, Star } from 'lucide-svelte';
	import { skipByRating } from '$lib/features/player/state/skipByRating.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Popover from '$lib/ui/Popover.svelte';
	import RatingStars from '$lib/ui/RatingStars.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';

	interface Props {
		align?: 'start' | 'end';
		side?: 'below' | 'above';
		buttonClass?: string;
		class?: string;
	}

	let {
		align = 'start',
		side = 'above',
		buttonClass = '',
		class: className = ''
	}: Props = $props();

	const floor = $derived(skipByRating.floor);
	const floorLabel = $derived(
		floor.minStars > 0 ? `Skip by rating: ${floor.minStars} stars and up` : 'Skip by rating'
	);
</script>

{#snippet floorTag()}
	{floor.minStars}<Star
		class="mx-px inline size-[1em] -translate-y-px fill-current align-middle"
		aria-hidden="true"
	/>+
{/snippet}

<Popover
	look="icon"
	{side}
	{align}
	icon={ListFilter}
	label={floorLabel}
	title="Skip by rating"
	tag={floor.minStars > 0 ? floorTag : undefined}
	on={floor.minStars > 0}
	{buttonClass}
	class={className}
>
	{#snippet children(close)}
		<div class="flex flex-wrap items-center gap-x-2 gap-y-1">
			<span class="text-sm font-semibold">Only play</span>
			<RatingStars
				label="Only play"
				groupLabel={floor.minStars > 0
					? `Only play tracks rated ${floor.minStars} stars and up`
					: 'Only play tracks rated: off'}
				min={2}
				value={floor.minStars}
				onchange={(stars) => (stars > 0 ? skipByRating.setMinStars(stars) : skipByRating.turnOff())}
			/>
			<span class="text-sm font-semibold">and up</span>
		</div>
		<ToggleRow
			label="Play unrated"
			bind:checked={() => floor.playUnrated, (value) => skipByRating.setPlayUnrated(value)}
		/>
		<Button
			variant="outline"
			size="sm"
			disabled={floor.minStars === 0}
			onclick={() => {
				skipByRating.turnOff();
				close();
			}}
		>
			Turn off
		</Button>
	{/snippet}
</Popover>
