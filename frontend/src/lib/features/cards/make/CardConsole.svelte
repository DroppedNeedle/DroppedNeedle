<!--
	A card's Console: its last 50 lines, newest last. Errors from the card,
	refusals from the bridge with their reason, and its own dn.log lines,
	each with its time and a word for what it is. Clear empties it; Copy
	errors for agent puts the errors, the refusals and the code on the
	clipboard.
-->
<script lang="ts">
	import { Copy, Eraser } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import { cardConsole, type CardLogEntry } from '../console/log.svelte';

	interface Props {
		/** The card's Console key. */
		cardId: string;
		oncopy: () => void;
	}

	let { cardId, oncopy }: Props = $props();

	const lines = $derived(cardConsole.lines(cardId));
	// errors and refusals, the lines worth handing to an agent
	const problems = $derived(lines.filter((line) => line.level !== 'log').length);

	const WORDS: Record<CardLogEntry['level'], string> = {
		log: 'Log',
		warn: 'Refused',
		error: 'Error'
	};

	function time(at: number): string {
		const date = new Date(at);
		return [date.getHours(), date.getMinutes(), date.getSeconds()]
			.map((part) => String(part).padStart(2, '0'))
			.join(':');
	}
</script>

<div class="dn-console">
	<ol class="dn-console__tray" aria-label="Console">
		{#each lines as line (line.id)}
			<li class="dn-console__line" data-level={line.level}>
				<span class="dn-console__time">{time(line.at)}</span>
				<span class="dn-console__word">{WORDS[line.level]}</span>
				<span class="dn-console__text">{line.message}</span>
			</li>
		{:else}
			<li class="dn-console__empty">No errors yet.</li>
		{/each}
	</ol>
	<div class="dn-console__acts">
		<Button
			variant="ghost"
			size="sm"
			icon={Eraser}
			disabled={lines.length === 0}
			onclick={() => cardConsole.clear(cardId)}
		>
			Clear
		</Button>
		<Button variant="outline" size="sm" icon={Copy} disabled={problems === 0} onclick={oncopy}>
			Copy errors for agent
		</Button>
	</div>
</div>

<style>
	.dn-console {
		display: grid;
		gap: 0.5rem;
		min-width: 0;
	}
	.dn-console__tray {
		display: grid;
		gap: 0.25rem;
		align-content: start;
		min-height: 10rem;
		max-height: 20rem;
		margin: 0;
		padding: 0.625rem 0.75rem;
		overflow: auto;
		list-style: none;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-field, 0.5rem);
		background: var(--color-base-100);
		font-family: var(--font-mono);
		font-size: 0.75rem;
		line-height: 1.45;
	}
	.dn-console__line {
		display: grid;
		grid-template-columns: auto auto minmax(0, 1fr);
		gap: 0.625rem;
	}
	.dn-console__time {
		font-variant-numeric: tabular-nums;
		color: var(--dn-muted);
	}
	.dn-console__word {
		min-width: 4.5rem;
		font-weight: 700;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-console__text {
		overflow-wrap: anywhere;
		white-space: pre-wrap;
	}
	.dn-console__line[data-level='error'] .dn-console__word,
	.dn-console__line[data-level='error'] .dn-console__text {
		color: var(--color-error);
	}
	.dn-console__line[data-level='warn'] .dn-console__word {
		color: var(--color-base-content);
	}
	.dn-console__empty {
		color: var(--dn-muted);
	}
	.dn-console__acts {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem;
	}
</style>
