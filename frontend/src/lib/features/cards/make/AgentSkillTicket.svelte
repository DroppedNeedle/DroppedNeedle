<!--
	The With an agent half of a new Code card: three steps on a paper
	ticket, Copy agent skill and Paste, the drop zone, and the skill itself
	folded under "What's in it", word for word, so a person sees it holds
	nothing of theirs before they hand it over.
-->
<script lang="ts">
	import { Check, ClipboardPaste, Copy } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import PasteZone from './PasteZone.svelte';
	import { skillSize } from './agentSkill';
	import './codeCard.css';

	interface Props {
		skill: string;
		oncopy: () => Promise<boolean>;
		onpaste: () => void;
		ontext: (text: string) => void;
		onrefuse: (message: string) => void;
	}

	let { skill, oncopy, onpaste, ontext, onrefuse }: Props = $props();

	let copied = $state(false);
	let fold = $state<HTMLDetailsElement | null>(null);
	const size = $derived(skillSize(skill));

	async function copy() {
		if (await oncopy()) {
			copied = true;
			setTimeout(() => (copied = false), 2000);
		} else if (fold) {
			fold.open = true;
		}
	}

	const STEPS = [
		{ title: 'Copy agent skill', line: 'How cards work here. No personal data.' },
		{ title: 'Ask your agent', line: 'Paste it into your coding agent and say what you want.' },
		{ title: 'Paste it here', line: 'Ctrl+V anywhere here, or drop a .dncard.html file.' }
	];
</script>

<section class="dn-cc-path" aria-labelledby="dn-cc-agent">
	<h3 class="dn-cc-path__label" id="dn-cc-agent">With an agent</h3>
	<Card variant="paper" padding="md">
		<ol class="dn-cc-steps">
			{#each STEPS as step, index (step.title)}
				<li>
					<span class="dn-cc-steps__n" aria-hidden="true">{index + 1}</span>
					<span>
						<span class="dn-cc-steps__title">{step.title}</span>
						<span class="dn-cc-steps__line">{step.line}</span>
					</span>
				</li>
			{/each}
		</ol>
	</Card>
	<PasteZone ontext={(text) => ontext(text)} {onrefuse} />
	<details class="dn-cc-fold" bind:this={fold}>
		<summary>What's in it ({size})</summary>
		<pre>{skill}</pre>
	</details>
	<div class="dn-cc-path__foot">
		<Button variant="neutral" icon={copied ? Check : Copy} onclick={copy}>
			{copied ? 'Copied' : 'Copy agent skill'}
		</Button>
		<Button variant="outline" icon={ClipboardPaste} onclick={onpaste}>Paste</Button>
	</div>
</section>
