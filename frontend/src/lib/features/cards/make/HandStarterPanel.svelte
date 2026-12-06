<!--
	The Write by hand half of a new Code card: three starters, each a card
	that runs as it is, what the chosen one includes in three lines, and
	Start coding, which opens it in the editor.
-->
<script lang="ts">
	import { Code } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import { STARTERS, starterById, type StarterId } from './starters';
	import './codeCard.css';

	interface Props {
		onstart: (starter: StarterId) => void;
	}

	let { onstart }: Props = $props();

	let chosen = $state<StarterId>('blank');
	const starter = $derived(starterById(chosen));
	const options = STARTERS.map((each) => ({ value: each.id, label: each.label }));
</script>

<section class="dn-cc-path" aria-labelledby="dn-cc-hand">
	<h3 class="dn-cc-path__label" id="dn-cc-hand">Write by hand</h3>
	<p class="dn-cc-path__lede">
		Write HTML, CSS and JS beside a live proof, with the dn calls to hand.
	</p>
	<SegmentedChoice label="Starter" size="sm" {options} bind:value={chosen} />
	<ul class="dn-cc-starter" aria-live="polite">
		{#each starter.lines as line (line)}
			<li>{line}</li>
		{/each}
	</ul>
	<div class="dn-cc-path__foot">
		<Button variant="neutral" icon={Code} onclick={() => onstart(chosen)}>Start coding</Button>
	</div>
</section>

<style>
	.dn-cc-starter {
		display: grid;
		gap: 0.375rem;
		margin: 0;
		padding: 0.625rem 0.75rem;
		list-style: none;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-field, 0.5rem);
		background: var(--color-base-200);
		font-family: var(--font-mono);
		font-size: 0.75rem;
	}
	.dn-cc-starter li::before {
		content: '+ ';
		color: var(--dn-muted);
	}
</style>
