<!--
	The setup guide: what the server found on its network and in its mounted
	folders, in three steps. It only suggests. Each suggestion opens the form
	Settings shows with what was found filled in, and only that form's Save
	writes. It stores nothing: a step is done once its settings are saved.
-->
<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { Flag, HardDriveDownload, Music } from 'lucide-svelte';
	import { getSetupFoundQuery } from '$lib/features/settings/queries/setupFound.svelte';
	import Button from '$lib/ui/Button.svelte';
	import PageShell from '$lib/ui/PageShell.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import { confirmLeave } from '$lib/ui/settingsSection.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import Tabs, { type TabItem } from '$lib/ui/Tabs.svelte';
	import UnsavedChangesGuard from '$lib/ui/UnsavedChangesGuard.svelte';
	import SetupDownloadsStep from './SetupDownloadsStep.svelte';
	import SetupFinishStep from './SetupFinishStep.svelte';
	import SetupMusicStep from './SetupMusicStep.svelte';
	import { useSetupProgress } from './setupProgress.svelte';
	import type { SetupStep } from './steps';

	const found = getSetupFoundQuery();
	const progress = useSetupProgress();

	const order: SetupStep[] = ['music', 'downloads', 'finish'];

	function parseStep(value: string | null): SetupStep {
		return value === 'downloads' || value === 'finish' ? value : 'music';
	}

	let step = $state<SetupStep>(parseStep(page.url.searchParams.get('step')));

	function goToStep(next: SetupStep) {
		if (next === step) return;
		confirmLeave(() => {
			step = next;
			if (page.url.protocol === 'http:' || page.url.protocol === 'https:') {
				const url = new URL(page.url);
				if (next === 'music') url.searchParams.delete('step');
				else url.searchParams.set('step', next);
				void goto(url, { replaceState: true, noScroll: true, keepFocus: true });
			}
		});
	}

	const steps: TabItem<SetupStep>[] = [
		{ id: 'music', label: 'Music', icon: Music },
		{ id: 'downloads', label: 'Downloads', icon: HardDriveDownload },
		{ id: 'finish', label: 'Finish', icon: Flag }
	];
	const nextStep = $derived(order[order.indexOf(step) + 1]);
	const stepDone = $derived(
		step === 'music'
			? progress.current.library
			: step === 'downloads'
				? progress.current.downloads
				: false
	);
</script>

<svelte:head><title>Setup guide - DroppedNeedle</title></svelte:head>

<PageShell
	title="Setup guide"
	subtitle="What DroppedNeedle found on this server. Nothing changes until you save a form."
	width="narrow"
>
	<Tabs tabs={steps} selected={step} onselect={goToStep} label="Setup steps" idPrefix="setup">
		<div class="space-y-4 pt-4">
			{#if stepDone}
				<StatusChip tone="success">Done</StatusChip>
			{/if}
			<QueryBoundary query={found} what="what the server found">
				{#snippet loading()}
					<div class="space-y-3" role="status" aria-busy="true" aria-label="Looking around">
						<div class="skeleton h-24 rounded-box"></div>
						<div class="skeleton h-24 rounded-box"></div>
					</div>
				{/snippet}
				{#snippet children(data)}
					{#if step === 'music'}
						<SetupMusicStep
							folders={data.folders}
							look={data.folder_look}
							acoustidSet={progress.current.acoustid}
							librarySet={progress.current.library}
						/>
					{:else if step === 'downloads'}
						<SetupDownloadsStep
							services={data.services}
							folders={data.folders}
							done={progress.current}
							usenetClientSet={progress.current.usenetClient}
							sourceSet={progress.current.downloads}
						/>
					{:else}
						<SetupFinishStep
							services={data.services}
							progress={progress.current}
							ongoto={goToStep}
						/>
					{/if}
				{/snippet}
			</QueryBoundary>
			{#if nextStep}
				<div class="flex justify-end pt-2">
					<Button variant="outline" onclick={() => goToStep(nextStep)}>
						Next: {steps.find((item) => item.id === nextStep)?.label}
					</Button>
				</div>
			{/if}
		</div>
	</Tabs>
</PageShell>

<UnsavedChangesGuard />
