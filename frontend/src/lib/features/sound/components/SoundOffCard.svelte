<!--
	Off state for /sound (Harvey Q2):
	- Admins see a Paper Island setup card linking to Settings -> Library -> Sound analysis.
	- Non-admins navigating directly to /sound see a calm note card.
-->
<script lang="ts">
	import { AudioWaveform, Settings } from 'lucide-svelte';
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';

	interface Props {
		isAdmin: boolean;
		totalTracks: number;
	}

	let { isAdmin, totalTracks }: Props = $props();
</script>

{#if isAdmin}
	<Card variant="paper" padding="lg" as="section" aria-labelledby="sound-off-heading">
		<div class="space-y-4">
			<div class="flex items-center gap-2 font-mono text-xs uppercase tracking-[0.14em]">
				<AudioWaveform class="size-4 text-secondary" aria-hidden="true" />
				<span>Sound engine off</span>
			</div>
			<h2 id="sound-off-heading" class="dn-sound-off__title">Map your library by how it sounds</h2>
			<p class="max-w-2xl text-sm">
				Turn on local sound analysis to unlock the 2D Sound Map, A-to-B Sonic Journeys, the By Ear
				bench, your private Listening Clock, Sound Tags, and Queue DJs. Analysis runs locally on
				your own files and nothing leaves your server.
			</p>
			{#if totalTracks > 0}
				<p class="font-mono text-xs uppercase tracking-[0.1em] tabular-nums">
					{`${totalTracks.toLocaleString()} indexed ${totalTracks === 1 ? 'track' : 'tracks'} ready to analyse`}
				</p>
			{/if}
			<div class="pt-1">
				<Button
					variant="primary"
					size="display-sm"
					icon={Settings}
					href={settingsHref('sound-analysis')}
				>
					Open Library settings
				</Button>
			</div>
		</div>
	</Card>
{:else}
	<Card variant="note" padding="md" as="section" aria-label="Sound analysis off">
		<p class="text-sm">Sound analysis is turned off on this server.</p>
	</Card>
{/if}

<style>
	.dn-sound-off__title {
		margin: 0;
		font-family: var(--font-display);
		font-size: clamp(1.75rem, 3.6vw, 2.75rem);
		line-height: 1;
		letter-spacing: 0.01em;
		text-transform: uppercase;
		color: var(--dn-paper-content);
	}
</style>
