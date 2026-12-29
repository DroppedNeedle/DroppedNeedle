<!--
	First-run Home welcome panel: flat PaperPanel with three fanned seeded
	CoverPlaceholder sleeves, Anton title, one plain sentence, kit feature
	chips, and one primary action tailored to admin vs listener.
-->
<script lang="ts">
	import { Download, X } from 'lucide-svelte';
	import { settingsPageHref } from '$lib/features/settings/state/settingsPages';
	import type { ServicePrompt } from '$lib/features/discover/queries/types';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import CoverPlaceholder from '$lib/ui/CoverPlaceholder.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import PaperPanel from '$lib/ui/PaperPanel.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { withBasePath } from '$lib/utils/basePath';

	interface Props {
		prompt: ServicePrompt;
		ondismiss?: () => void;
	}

	let { prompt, ondismiss }: Props = $props();

	const SLEEVES = [
		{ name: 'DroppedNeedle First Run 01', cls: 'welcome-sleeve welcome-sleeve--1' },
		{ name: 'DroppedNeedle First Run 02', cls: 'welcome-sleeve welcome-sleeve--2' },
		{ name: 'DroppedNeedle First Run 03', cls: 'welcome-sleeve welcome-sleeve--3' }
	] as const;
</script>

<PaperPanel>
	<div class="welcome-grid relative p-5 sm:p-6">
		{#if ondismiss}
			<IconButton
				size="sm"
				icon={X}
				label="Dismiss welcome card"
				class="absolute top-2 right-2 min-h-11 min-w-11"
				onclick={ondismiss}
			/>
		{/if}
		<div class="min-w-0">
			<p class="pr-12 font-mono text-xs font-semibold tracking-wider text-muted uppercase">
				First run
			</p>
			<h2 class="mt-1 pr-12 font-display text-3xl leading-none uppercase sm:text-4xl">
				Stock the shelf
			</h2>
			<p class="mt-2 max-w-xl text-sm leading-relaxed">
				{#if authStore.isAdmin}
					Connect a download source or scan your music folder to start requesting, playing, and
					discovering albums.
				{:else}
					Your library is empty so far. Ask an admin to connect a music folder or download source in
					Settings.
				{/if}
			</p>
			{#if prompt.features.length > 0}
				<div class="mt-3 flex flex-wrap gap-1.5">
					{#each prompt.features as feature (feature)}
						<StatusChip tone="neutral">{feature}</StatusChip>
					{/each}
				</div>
			{/if}
			<div class="mt-4 flex flex-wrap items-center gap-2">
				{#if authStore.isAdmin}
					<Button variant="primary" size="md" icon={Download} href={settingsPageHref('sources')}>
						Set up a download source
					</Button>
					<Button variant="outline" size="md" href={withBasePath('/library/management')}>
						Scan music folder
					</Button>
				{:else}
					<Button variant="primary" size="md" href={withBasePath('/discover')}>
						Browse Discover
					</Button>
				{/if}
			</div>
		</div>

		<div class="welcome-fan" aria-hidden="true">
			{#each SLEEVES as sleeve (sleeve.name)}
				<div class={sleeve.cls}>
					<CoverPlaceholder name={sleeve.name} />
				</div>
			{/each}
		</div>
	</div>
</PaperPanel>

<style>
	.welcome-grid {
		display: grid;
		grid-template-columns: minmax(0, 1fr) auto;
		gap: 1.5rem;
		align-items: center;
	}
	.welcome-fan {
		position: relative;
		width: 9.5rem;
		height: 7rem;
		flex: none;
	}
	.welcome-sleeve {
		position: absolute;
		width: 5.25rem;
		height: 5.25rem;
		overflow: hidden;
		border: 1px solid var(--dn-paper-border);
		border-radius: 0.375rem;
	}
	.welcome-sleeve--1 {
		left: 0;
		top: 1.125rem;
		transform: rotate(-7deg);
	}
	.welcome-sleeve--2 {
		left: 2rem;
		top: 0.5rem;
		transform: rotate(2deg);
	}
	.welcome-sleeve--3 {
		left: 4rem;
		top: 1rem;
		transform: rotate(8deg);
	}
	@media (min-width: 541px) {
		.welcome-fan {
			margin-top: 1.75rem;
		}
	}
	@media (max-width: 540px) {
		.welcome-grid {
			grid-template-columns: minmax(0, 1fr);
		}
		.welcome-fan {
			justify-self: start;
		}
	}
</style>
