<!--
	Points an admin at sound analysis while it is off and they keep By ear
	switched on: `note` is a paper note in By ear's place on the page, with
	how long the first pass takes; `footer` a call to action at the foot of
	the page. Nothing at all for anyone else, or while a read loads or fails.
-->
<script lang="ts">
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import HalftoneArt from '$lib/ui/HalftoneArt.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { SOUND_ANALYSIS_SETTINGS, soundAnalysisHint } from '../state/soundAnalysisHint.svelte';

	interface Props {
		look: 'note' | 'footer';
	}

	let { look }: Props = $props();

	const hint = soundAnalysisHint();
	const href = withBasePath(SOUND_ANALYSIS_SETTINGS);
</script>

{#if hint.show}
	{#if look === 'note'}
		<Card variant="paper" padding="md" class="dn-sound-hint">
			<HalftoneArt name="record" fade="left" class="dn-sound-hint__art" />
			<div class="dn-sound-hint__words">
				<p class="dn-sound-hint__kicker">By ear · off</p>
				<h2 class="dn-sound-hint__title">Find songs that sound alike</h2>
				<p class="dn-sound-hint__line">
					Sound analysis reads your library once, in the background.{hint.estimate
						? ` ${hint.estimate}`
						: ''}
				</p>
				<Button variant="paper" size="sm" {href} class="self-start">Open Library settings</Button>
			</div>
		</Card>
	{:else}
		<Card variant="bordered" padding="sm" class="dn-sound-callout border-dashed">
			<div class="dn-sound-callout__row">
				<p class="dn-sound-callout__line">
					Turn on sound analysis for By ear, radio by sound and mixes found by sound.
				</p>
				<Button variant="primary" size="display-sm" {href}>Turn it on</Button>
			</div>
		</Card>
	{/if}
{/if}

<style>
	:global(.dn-sound-hint) {
		position: relative;
		overflow: hidden;
	}
	:global(.dn-sound-hint .dn-sound-hint__art) {
		position: absolute;
		top: -1.75rem;
		right: -1.75rem;
		width: 8rem;
		height: 8rem;
		opacity: 0.5;
	}
	@media (max-width: 40rem) {
		:global(.dn-sound-hint .dn-sound-hint__art) {
			top: -2.5rem;
			right: -2.5rem;
			width: 6rem;
			height: 6rem;
		}
	}
	.dn-sound-hint__words {
		position: relative;
		display: flex;
		flex-direction: column;
		gap: 0.625rem;
	}
	.dn-sound-hint__kicker {
		margin: 0;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 700;
		letter-spacing: 0.18em;
		text-transform: uppercase;
	}
	.dn-sound-hint__title {
		margin: 0;
		font-family: var(--font-display);
		font-weight: 400;
		font-size: 1.625rem;
		line-height: 1.05;
		letter-spacing: 0.01em;
		text-transform: uppercase;
		font-synthesis: none;
	}
	.dn-sound-hint__line {
		margin: 0;
		max-width: 34rem;
		font-size: 0.875rem;
		line-height: 1.45;
	}

	.dn-sound-callout__row {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: center;
		gap: 0.75rem 1.25rem;
	}
	.dn-sound-callout__line {
		margin: 0;
		font-size: 0.875rem;
		text-align: center;
	}
</style>
